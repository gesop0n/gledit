//! 外部フォーマッタの実行（ADR-0014）。

use std::io::{ErrorKind, Write};
use std::process::{Command, Stdio};

use gledit_core::FormatterSpec;

use crate::command_env::CommandEnv;

/// `input` を標準入力へ渡して `spec` を実行し、標準出力をそのまま返す。失敗した場合は、
/// ステータスバーに表示する1行の説明を返す。終了まで呼び出し元のスレッドを止めるため、
/// UIスレッドの外で呼ぶ。
pub(crate) fn run(env: &CommandEnv, spec: &FormatterSpec, input: &str) -> Result<String, String> {
    let program = &spec.program;
    let mut command = Command::new(program);
    env.apply(&mut command);
    let mut child = command
        .args(&spec.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| match err.kind() {
            ErrorKind::NotFound => format!("{program} not found in PATH"),
            _ => format!("Failed to run {program}: {err}"),
        })?;
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let (output, sent) = std::thread::scope(|scope| {
        // 入力を読み切る前に出力するフォーマッタでは、書き込みと読み出しを同時に進めないと
        // パイプが詰まって互いに待ち続けるため、別スレッドで送る。
        let sender = scope.spawn(move || stdin.write_all(input.as_bytes()));
        (child.wait_with_output(), sender.join())
    });
    let output = output.map_err(|err| format!("Failed to run {program}: {err}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(
            match stderr.lines().map(str::trim).find(|line| !line.is_empty()) {
                Some(line) => format!("{program}: {line}"),
                None => format!("{program} failed ({})", output.status),
            },
        );
    }
    // 途中までしか送れていない本文の整形結果を反映すると、残りが消える。
    if !matches!(sent, Ok(Ok(()))) {
        return Err(format!("Failed to send the buffer to {program}"));
    }
    String::from_utf8(output.stdout).map_err(|_| format!("{program} returned invalid UTF-8"))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn spec(program: &str, args: &[&str]) -> FormatterSpec {
        FormatterSpec {
            program: program.to_string(),
            args: args.iter().map(ToString::to_string).collect(),
        }
    }

    #[test]
    fn input_larger_than_the_pipe_buffer_is_returned_without_deadlocking() {
        let input = format!("{}\n", "x".repeat(99)).repeat(20_000);

        assert_eq!(
            run(&CommandEnv::inherit(), &spec("cat", &[]), &input),
            Ok(input.clone())
        );
    }

    #[test]
    fn a_formatter_that_cannot_run_or_fails_reports_one_line() {
        let missing = spec("gledit-missing-formatter", &[]);
        let failing = spec("sh", &["-c", "echo boom >&2; echo more >&2; exit 2"]);

        let env = CommandEnv::inherit();
        assert_eq!(
            run(&env, &missing, "x"),
            Err("gledit-missing-formatter not found in PATH".to_string())
        );
        assert_eq!(run(&env, &failing, "x"), Err("sh: boom".to_string()));
    }
}
