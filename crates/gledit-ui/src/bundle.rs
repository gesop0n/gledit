//! macOSの `.app` バンドルからの起動。

use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;

use crate::command_env::CLI_LAUNCH_VAR;

/// Nixパッケージの `gle` は、バンドル内の実行ファイルへのシンボリックリンクである。リンク経由の
/// 起動ではmacOSがバンドル識別子を認識しないため、実体のパスで起動し直す。成功すると戻らない。
pub(crate) fn relaunch_from_bundle() {
    let Ok(invoked) = std::env::current_exe() else {
        return;
    };
    let Ok(executable) = invoked.canonicalize() else {
        return;
    };
    let Some(from_cli) = relaunch_plan(&invoked, &executable) else {
        return;
    };
    let mut command = Command::new(executable);
    command.args(std::env::args_os().skip(1));
    if from_cli {
        command.env(CLI_LAUNCH_VAR, "1");
    }
    let err = command.exec();
    eprintln!("gle: failed to start from the app bundle: {err}");
}

/// `invoked` で呼び出されて実体が `executable` の場合に、実体で起動し直すなら、CLIからの起動か
/// を返す。バンドル内のパスを呼び出すのは、Finderがシンボリックリンクを経由してアプリを開いた
/// 場合があるため、CLIからの起動とはみなさない。
fn relaunch_plan(invoked: &Path, executable: &Path) -> Option<bool> {
    let bundled = |path: &Path| {
        path.parent()
            .is_some_and(|directory| directory.ends_with("Contents/MacOS"))
    };
    (bundled(executable) && executable != invoked).then(|| !bundled(invoked))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_link_outside_the_bundle_counts_as_a_cli_launch() {
        let real = Path::new("/nix/store/x/Applications/Gledit.app/Contents/MacOS/gle");
        let cli = Path::new("/Users/u/.nix-profile/bin/gle");
        let app = Path::new("/Users/u/Applications/Gledit.app/Contents/MacOS/gle");

        assert_eq!(relaunch_plan(cli, real), Some(true));
        assert_eq!(relaunch_plan(app, real), Some(false));
        assert_eq!(relaunch_plan(real, real), None);
        assert_eq!(relaunch_plan(cli, Path::new("/tmp/target/debug/gle")), None);
    }
}
