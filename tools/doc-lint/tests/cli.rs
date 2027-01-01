mod common;

use std::process::{Command, Output};

use common::{BODY, BODY_LINE, Repo};

fn run(repo: &Repo, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_doc-lint"))
        .current_dir(repo.root())
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn clean_repository_exits_with_zero_and_prints_nothing() {
    let repo = Repo::new();
    repo.adr("0001", "提案中");

    let output = run(&repo, &[]);

    assert_eq!(output.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&output.stdout), "");
}

#[test]
fn diagnostics_are_printed_with_path_line_and_rule() {
    let repo = Repo::new();
    let adr = repo.adr("0001", "採用");
    repo.replace(&adr, BODY, "手元");
    let root = repo.root().to_str().unwrap();

    for args in [
        vec!["--root", root, "--all-style"],
        vec!["--", adr.as_str()],
    ] {
        let output = run(&repo, &args);

        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            format!("{adr}:{BODY_LINE}: [style-forbidden-words] 避ける表現「手元」を言い換える\n"),
        );
    }
}

#[test]
fn unusable_arguments_exit_with_two() {
    let repo = Repo::new();

    for args in [
        &["--unknown"][..],
        &["--root"],
        &["--root", "missing"],
        &["docs/adr/0009-none.md"],
    ] {
        assert_eq!(run(&repo, args).status.code(), Some(2), "{args:?}");
    }
}
