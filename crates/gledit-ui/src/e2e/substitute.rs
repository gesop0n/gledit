use gledit_core::{BackgroundKind, Workspace};

use super::harness::E2eHarness;

pub(super) const SCENARIOS: &[(&str, fn())] = &[("e2e_substitute_confirm", e2e_substitute_confirm)];

fn e2e_substitute_confirm() {
    let text = "let needle = 1;\nlet other = needle + needle;\n// 日本語の needle\n";
    let mut harness = E2eHarness::open(Workspace::from_text(text), 640.0, 300.0);

    harness.command("%s/needle/thread/gc");

    assert_eq!(
        harness.status_path().as_deref(),
        Some("Replace with 'thread'? (y/n/a/q) [1/4]")
    );
    assert_eq!(
        harness.highlights(BackgroundKind::ActiveSearchMatch),
        [(0, 4..10)]
    );
    assert_eq!(harness.highlights(BackgroundKind::SearchMatch).len(), 3);
    let confirming = harness.capture("71_substitute_confirm");

    // 答えのキーは、IMEの入力欄へ渡らない。
    harness.type_text("yny");
    assert_eq!(harness.text(), text);
    assert_eq!(
        harness.status_path().as_deref(),
        Some("Replace with 'thread'? (y/n/a/q) [4/4]")
    );
    harness.type_text("q");

    assert_eq!(
        harness.text(),
        "let thread = 1;\nlet other = needle + thread;\n// 日本語の needle\n"
    );
    assert_eq!(harness.status(), "2 substitutions on 2 lines");
    assert_eq!(harness.status_path(), None);
    assert!(harness.highlights(BackgroundKind::SearchMatch).is_empty());
    let applied = harness.capture("72_substitute_applied");
    // 確認中の候補の背景は、適用した後に消える。
    assert_ne!(
        harness.cell_color(&confirming, 0, 9),
        harness.cell_color(&applied, 0, 9)
    );
    harness.type_text("u");
    assert_eq!(harness.text(), text);

    // 幅が足りなくても、置換後の文字列を省略して、答えのキーと番号を残す。
    let mut narrow = E2eHarness::open(Workspace::from_text("a"), 420.0, 200.0);
    narrow.command(&format!("s/a/{}end/c", "long replacement ".repeat(8)));
    let prompt = narrow.status_path().expect("a fitted prompt");
    assert!(prompt.starts_with("Replace with '…"), "{prompt}");
    assert!(prompt.ends_with("end'? (y/n/a/q) [1/1]"), "{prompt}");
}
