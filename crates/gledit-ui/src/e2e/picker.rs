use std::path::{Path, PathBuf};
use std::time::Duration;

use gledit_core::{Overlay, ThemeColor, Workspace};
use gpui::{AppContext as _, Modifiers, Rgba};

use super::harness::{E2eHarness, load_mock_go_server, temp_dir, write_mock_server};

pub(super) const GREP_SCENARIOS: &[(&str, fn())] =
    &[("e2e_project_grep_picker", e2e_project_grep_picker)];

pub(super) const DIAGNOSTICS_SCENARIOS: &[(&str, fn())] = &[
    ("e2e_diagnostics_picker", e2e_diagnostics_picker),
    (
        "e2e_picker_unified_diagnostics",
        e2e_picker_unified_diagnostics,
    ),
    (
        "e2e_picker_keeps_overridden_colors",
        e2e_picker_keeps_overridden_colors,
    ),
    ("e2e_picker_fade_out", e2e_picker_fade_out),
];

const SOURCE: &str = "package main\n\nfunc main() {\n\thelper(x)\n\ty := 1\n}\n";

fn e2e_project_grep_picker() {
    let temp = temp_dir("grep");
    std::fs::create_dir_all(temp.join("src")).expect("create temp project");
    std::fs::write(
        temp.join("README.md"),
        "# gledit\n\nFind the Needle here.\n",
    )
    .expect("write README.md");
    std::fs::write(
        temp.join("src/main.rs"),
        "fn main() {\n    let needle = 1;\n\tprintln!(\"針は {needle} です\");\n}\n",
    )
    .expect("write main.rs");

    let mut workspace = Workspace::new_in_directory(&temp);
    workspace.open_path(&temp.join("README.md"), None, None);
    let mut harness = E2eHarness::open(workspace, 760.0, 420.0);
    harness.press_key("l", Some("l"), Modifiers::none());
    harness.press_key("l", Some("l"), Modifiers::none());

    harness.press_key("space", Some(" "), Modifiers::none());
    harness.press_key("/", Some("/"), Modifiers::none());
    harness.type_text("needle");
    let grep_state = |harness: &E2eHarness| {
        harness.cx.read_entity(&harness.view, |view, _| {
            let picker = view.workspace.picker().expect("grep picker");
            (
                view.workspace.overlay(),
                picker.query,
                picker.filtering,
                picker.matched,
            )
        })
    };
    // 走査はデバウンスするため、時計を進めるまで結果は出ない。
    assert_eq!(
        grep_state(&harness),
        (Some(Overlay::GrepPicker), "needle".to_string(), true, 0)
    );
    harness.cx.advance_clock(Duration::from_millis(150));
    harness.settle();
    assert_eq!(
        grep_state(&harness),
        (Some(Overlay::GrepPicker), "needle".to_string(), false, 3)
    );
    harness.capture("21_grep_picker");

    // 3件目は、タブと日本語の後ろにある。
    harness.press_key("n", None, Modifiers::control());
    harness.press_key("n", None, Modifiers::control());
    harness.press_key("enter", None, Modifiers::none());
    let active_file = |harness: &E2eHarness| {
        harness.cx.read_entity(&harness.view, |view, _| {
            let file = view.workspace.file().expect("a file is open");
            file.path
                .file_name()
                .expect("file name")
                .to_string_lossy()
                .into_owned()
        })
    };
    assert_eq!(active_file(&harness), "main.rs");
    let column = "\tprintln!(\"針は {".len();
    assert_eq!(harness.cursor(), (2, column));

    harness.press_key("o", None, Modifiers::control());
    assert_eq!(active_file(&harness), "README.md");
    assert_eq!(harness.cursor(), (0, 2));
    let _ = std::fs::remove_dir_all(&temp);
}

/// `<Space>d` の一覧が開いている全文書の診断を描画し、幅の狭いウィンドウでもメッセージを残す。
fn e2e_diagnostics_picker() {
    let temp = temp_dir("diagnostics_picker");
    let nested = "internal/persistence/repository/user_account_repository.go";
    std::fs::create_dir_all(temp.join("internal/persistence/repository"))
        .expect("create temp project");
    let temp = temp.canonicalize().expect("canonical temp project");
    std::fs::write(temp.join("go.mod"), "module example\n").expect("write go.mod");
    std::fs::write(temp.join("main.go"), SOURCE).expect("write main.go");
    std::fs::write(temp.join(nested), SOURCE).expect("write the nested file");
    let mock = write_mock_server(&temp);
    let log = temp.join("received.log");
    write_diagnostics(&temp);

    let mut workspace = Workspace::new_in_directory(&temp);
    load_mock_go_server(&mut workspace, &mock, &log);
    workspace.open_path(&temp.join("main.go"), None, None);
    let mut harness = E2eHarness::launch(workspace, true, 760.0, 360.0, None);
    harness.cx.allow_parking();
    harness.command(&format!("e {nested}"));
    harness.command("e main.go");
    wait_for_diagnostics(&mut harness, 2);

    let listed = |harness: &E2eHarness| {
        harness.cx.read_entity(&harness.view, |view, _| {
            let overlay = view.workspace.overlay();
            let total = view.workspace.picker().map(|state| state.total);
            (overlay, total)
        })
    };
    open_diagnostics(&mut harness);
    assert_eq!(
        listed(&harness),
        (Some(Overlay::DiagnosticsPicker), Some(8))
    );
    let image = harness.capture("69_diagnostics_picker");
    let theme = harness.theme();
    // 幅760pxではパネルが中央の640pxになる。行の先頭の重要度の文字だけを調べる。
    let severity_column = (73.0, 97.0, 82.0, 300.0);
    for color in SEVERITY_COLORS {
        assert!(harness.region_paints(&image, severity_column, theme.color(color)));
    }

    harness.type_text("repository helper");
    harness.press_key("enter", None, Modifiers::none());
    assert_eq!(listed(&harness), (None, None));
    assert_eq!(harness.cursor(), (3, 1));
    let active = harness.cx.read_entity(&harness.view, |view, _| {
        view.workspace.file().map(|file| file.path.clone())
    });
    assert_eq!(active, Some(temp.join(nested)));
    harness.press_key("o", None, Modifiers::control());
    assert_eq!(harness.cursor(), (0, 0));

    harness.resize(420.0, 360.0);
    open_diagnostics(&mut harness);
    harness.capture("70_diagnostics_picker_narrow");
    // 長いパスの2行目でも、メッセージの一致した文字がパネル内に描かれる。パスは `helper` に
    // 一致しないため、強調の色はメッセージだけに付く。
    harness.type_text("helper");
    let image = harness.capture("70_diagnostics_picker_narrow_filtered");
    let second_row = (45.0, 119.0, 400.0, 141.0);
    assert!(harness.region_paints(&image, second_row, theme.color(ThemeColor::PickerMatch)));

    let _ = std::fs::remove_dir_all(&temp);
}

/// ピッカーの見出し帯、選択行の左端の線、下部の操作ヒントと、4段階の重要度の色を、両方の
/// プリセットで描画する。控えめな色の文字と重要度の文字は、WCAG AAの4.5:1以上で読める。
fn e2e_picker_unified_diagnostics() {
    for (preset, name) in [
        ("catppuccin-mocha", "79_picker_unified_diagnostics"),
        ("catppuccin-latte", "79_picker_unified_diagnostics_latte"),
    ] {
        let (temp, mut harness) = open_every_severity(&format!("[theme]\npreset = '{preset}'\n"));
        open_diagnostics(&mut harness);
        let image = harness.capture(name);
        let theme = harness.theme();
        let exactly = |x, y, color| harness.is_exactly(&image, x, y, theme.color(color));

        // パネルは x=60..700。見出し帯は y=33..61、検索欄は y=65..93、4件の行は y=97..185。
        assert!(exactly(400.0, 36.0, ThemeColor::PopupHeaderBackground));
        assert!(exactly(400.0, 60.5, ThemeColor::PopupBorder));
        assert!(exactly(400.0, 95.0, ThemeColor::PopupBackground));
        // 選択している1行目だけに、左端の2pxの線がある。
        for x in [61.5, 62.5] {
            assert!(exactly(x, 108.0, ThemeColor::PaneAccent));
            assert!(exactly(x, 130.0, ThemeColor::PopupBackground));
        }
        assert!(exactly(64.0, 108.0, ThemeColor::SelectedRow));
        // 下部の上端の線は y=189。
        assert!(exactly(400.0, 189.5, ThemeColor::PopupBorder));

        let header = rgb(theme.color(ThemeColor::PopupHeaderBackground));
        let panel = rgb(theme.color(ThemeColor::PopupBackground));
        let selected = rgb(theme.color(ThemeColor::SelectedRow));
        for (area, background) in [(HEADER_COUNT, header), (FOOTER_HINTS, panel)] {
            let ratio = contrast(ink(&harness, &image, area, background), background);
            assert!(ratio >= 4.5, "{preset} {area:?}: {ratio}");
        }

        // 行は重要度の順に並ぶ。選択行が移っても読めるように、両方の背景で比べる。
        for (row, color) in SEVERITY_COLORS.into_iter().enumerate() {
            let background = if row == 0 { selected } else { panel };
            let letter = ink(&harness, &image, severity_letter(row), background);
            for background in [panel, selected] {
                let ratio = contrast(letter, background);
                assert!(ratio >= 4.5, "{preset} {color:?}: {ratio}");
            }
            // 暗くする場合も色相は保つ。Mochaはプリセットの色のままにする。
            let original = rgb(theme.color(color));
            assert!(is_shade_of(letter, original), "{preset} {letter:?}");
            if preset == "catppuccin-mocha" {
                assert!(
                    paints_exactly(&harness, &image, severity_letter(row), theme.color(color)),
                    "{color:?}"
                );
            }
        }

        // 一致した文字と変換中の文字は、プリセットの黄色では読めないLatteで暗くする。
        harness.type_text("e");
        harness.compose("へんかん");
        let image = harness.capture(&format!("{name}_match_preedit"));
        let marked = harness.candidate_bounds();
        let preedit = (
            f32::from(marked.left()),
            f32::from(marked.top()),
            f32::from(marked.right()),
            f32::from(marked.bottom()),
        );
        let field = rgb(theme.color(ThemeColor::StatusBackground));
        let ratio = contrast(ink(&harness, &image, preedit, field), field);
        assert!(ratio >= 4.5, "{preset} preedit: {ratio}");
        // 選択行の一致文字は、描いた画素どうしの比でも4.5:1以上になる。1行目の `undefined` の
        // `e` は、重要度の3列と `main.go:4  und` の後ろにある。
        let (_, font_size, _, cell_width) = harness.metrics();
        let cell = cell_width * crate::COMMAND_FONT_SIZE_PX / font_size;
        let left = 73.0 + 17.0 * cell;
        // 隣の本文の色の文字を含めないように、セルの内側だけを調べる。
        let matched = (left + 1.0, 97.0, left + cell - 1.0, 119.0);
        let background = harness.pixel(&image, 690.0, 108.0);
        let letter = ink(&harness, &image, matched, background);
        let original = rgb(theme.color(ThemeColor::PickerMatch));
        assert!(is_shade_of(letter, original), "{preset} {letter:?}");
        let ratio = contrast(letter, background);
        assert!(
            ratio >= 4.5,
            "{preset} match {letter:?} on {background:?}: {ratio}"
        );
        // 4件の行にプリセットの黄色を描くのは、Mochaだけ。
        let rows = (60.0, 97.0, 700.0, 185.0);
        assert_eq!(
            harness.region_paints(&image, rows, theme.color(ThemeColor::PickerMatch)),
            preset == "catppuccin-mocha",
            "{preset}"
        );
        harness.cancel_composition();
        harness.press_key("backspace", None, Modifiers::none());

        harness.type_text("zzz");
        let image = harness.capture("79_picker_no_matches");
        let notice = (73.0, 97.0, 200.0, 119.0);
        let ratio = contrast(ink(&harness, &image, notice, panel), panel);
        assert!(ratio >= 4.5, "{preset} notice: {ratio}");
        let _ = std::fs::remove_dir_all(&temp);
    }
}

/// 利用者が指定した色は、明暗差が小さくてもそのまま使う。
fn e2e_picker_keeps_overridden_colors() {
    let (temp, mut harness) = open_every_severity(
        "[theme]\npreset = 'catppuccin-latte'\n\n\
         [theme.colors]\ngutter_foreground = '#b0a080'\ndiagnostic_warning = '#ff80c0'\n",
    );
    open_diagnostics(&mut harness);
    let image = harness.capture("79_picker_overridden_colors");
    let theme = harness.theme();
    for (area, color) in [
        (HEADER_COUNT, ThemeColor::GutterForeground),
        (FOOTER_HINTS, ThemeColor::GutterForeground),
        (severity_letter(1), ThemeColor::DiagnosticWarning),
    ] {
        assert!(
            paints_exactly(&harness, &image, area, theme.color(color)),
            "{color:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&temp);
}

/// モーションを有効にすると、閉じたピッカーは最後の表示のまま薄くなって消える。長い検索語は、
/// 横スクロールした位置を保つ。
fn e2e_picker_fade_out() {
    let (temp, mut harness) = open_every_severity("");
    let editor = harness.capture("79_picker_fade_editor");
    let open_tabs = |harness: &mut E2eHarness| {
        harness.press_key("space", Some(" "), Modifiers::none());
        harness.press_key("b", Some("b"), Modifiers::none());
    };
    let escape = |harness: &mut E2eHarness| harness.press_key("escape", None, Modifiers::none());
    open_tabs(&mut harness);
    let tabs = harness.capture("79_picker_fade_tabs");
    escape(&mut harness);
    harness.cx.update(|app| app.set_reduce_motion(false));

    open_diagnostics(&mut harness);
    // 検索欄に収まらない長さで、先頭と末尾を見分けられる検索語。
    harness.type_text(&format!("head{}tail", "-".repeat(100)));
    let open = harness.capture("79_picker_fade_open");
    escape(&mut harness);
    let closed = harness.capture("79_picker_fade_closed_0ms");
    // 候補がないパネルは y=32..150。角丸の外は下の本文が透けるため、内側を比べる。
    let inside = (68.0, 40.0, 692.0, 142.0);
    assert!(same_pixels(&harness, &open, &closed, inside));

    harness.cx.advance_clock(Duration::from_millis(15));
    let fading = harness.capture("79_picker_fade_closed_15ms");
    assert!(!same_pixels(&harness, &fading, &open, inside));
    assert!(!same_pixels(&harness, &fading, &editor, inside));

    // 消えている途中で開き直すと、新しいピッカーだけを不透明に描く。
    open_tabs(&mut harness);
    let reopened = harness.capture("79_picker_fade_reopened");
    assert!(same_pixels(&harness, &reopened, &tabs, inside));

    escape(&mut harness);
    harness.cx.advance_clock(Duration::from_millis(150));
    let faded = harness.capture("79_picker_fade_closed_150ms");
    let picker = (40.0, 24.0, 720.0, 240.0);
    assert!(same_pixels(&harness, &faded, &editor, picker));

    // 「視差効果を減らす」が有効なら、閉じるとすぐに消える。
    harness.cx.update(|app| app.set_reduce_motion(true));
    open_tabs(&mut harness);
    escape(&mut harness);
    let reduced = harness.capture("79_picker_fade_reduced_motion");
    assert!(same_pixels(&harness, &reduced, &editor, picker));
    let _ = std::fs::remove_dir_all(&temp);
}

type Area = (f32, f32, f32, f32);

/// 760px幅のウィンドウで、見出し帯の右端の件数を描く領域。
const HEADER_COUNT: Area = (640.0, 36.0, 690.0, 58.0);
/// 4件の診断を並べた場合の、下部の操作ヒントを描く領域。
const FOOTER_HINTS: Area = (73.0, 192.0, 330.0, 213.0);

/// `row` 行目の先頭の、重要度の文字を描く領域。
fn severity_letter(row: usize) -> Area {
    let top = 97.0 + 22.0 * row as f32;
    (73.0, top, 82.0, top + 22.0)
}

/// 4段階の診断を1件ずつ持つ `main.go` を、`theme` の設定で開く。
fn open_every_severity(theme: &str) -> (PathBuf, E2eHarness) {
    let temp = temp_dir("picker_unified");
    let temp = temp.canonicalize().expect("canonical temp project");
    std::fs::write(temp.join("go.mod"), "module example\n").expect("write go.mod");
    std::fs::write(temp.join("main.go"), SOURCE).expect("write main.go");
    let mock = write_mock_server(&temp);
    let log = temp.join("received.log");
    write_diagnostics(&temp);
    let mut workspace = Workspace::new_in_directory(&temp);
    workspace.load_startup_config(Ok(Some(format!(
        "{theme}\n[languages.go]\nlsp = {{ program = 'sh', args = ['{}', '{}'] }}\n",
        mock.display(),
        log.display()
    ))));
    workspace.open_path(&temp.join("main.go"), None, None);
    let mut harness = E2eHarness::launch(workspace, true, 760.0, 420.0, None);
    harness.cx.allow_parking();
    wait_for_diagnostics(&mut harness, 1);
    (temp, harness)
}

/// 重要度の高い順の色。
const SEVERITY_COLORS: [ThemeColor; 4] = [
    ThemeColor::DiagnosticError,
    ThemeColor::DiagnosticWarning,
    ThemeColor::DiagnosticInfo,
    ThemeColor::DiagnosticHint,
];

/// 模擬サーバーが `didOpen` のたびに通知する診断を置く。4段階の重要度を1件ずつ持つ。
fn write_diagnostics(directory: &Path) {
    let diagnostics = [
        (3, 1, "undefined: helper"),
        (
            4,
            2,
            "declared and not used: y is never read after this assignment",
        ),
        (2, 3, "main could be simplified"),
        (0, 4, "package comment is missing"),
    ]
    .map(|(line, severity, message)| {
        let position = |character| format!(r#"{{"line":{line},"character":{character}}}"#);
        format!(
            r#"{{"range":{{"start":{},"end":{}}},"severity":{severity},"message":"{message}"}}"#,
            position(1),
            position(2)
        )
    });
    std::fs::write(
        directory.join("received.log.diagnostics"),
        format!("[{}]", diagnostics.join(",")),
    )
    .expect("write the diagnostics");
}

/// `documents` 件の文書の診断が届くまで待つ。
fn wait_for_diagnostics(harness: &mut E2eHarness, documents: u64) {
    let published = |harness: &E2eHarness| {
        harness.cx.read_entity(&harness.view, |view, _| {
            view.workspace.diagnostics_revision()
        })
    };
    // サーバーの出力は別のスレッドから届くため、実時間で待つ。
    for _ in 0..1000 {
        if published(harness) == documents {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
        harness.cx.advance_clock(crate::LSP_EVENT_YIELD);
        harness.settle();
    }
    assert_eq!(published(harness), documents, "{}", harness.status());
}

fn open_diagnostics(harness: &mut E2eHarness) {
    harness.press_key("space", Some(" "), Modifiers::none());
    harness.press_key("d", Some("d"), Modifiers::none());
}

/// 撮影した画像の領域に、丸めの差を除いて `color` の画素があるか。Mochaの `DiagnosticInfo` と
/// `DiagnosticHint` は近い色のため、[`E2eHarness::region_paints`] では区別できない。
fn paints_exactly(
    harness: &E2eHarness,
    image: &(u32, u32, Vec<u8>),
    area: Area,
    color: Rgba,
) -> bool {
    points(area).any(|(x, y)| harness.is_exactly(image, x, y, color))
}

/// 領域を0.5px刻みで走査する位置。
fn points((left, top, right, bottom): Area) -> impl Iterator<Item = (f32, f32)> {
    let step = 0.5;
    let count = move |from: f32, to: f32| ((to - from) / step).floor() as usize;
    (0..count(top, bottom)).flat_map(move |row| {
        (0..count(left, right))
            .map(move |column| (left + column as f32 * step, top + row as f32 * step))
    })
}

/// 撮影した画像の領域で、`background` との明暗差が最も大きい画素の色。文字の中心の画素には、
/// 文字の色がそのまま現れる。
fn ink(
    harness: &E2eHarness,
    image: &(u32, u32, Vec<u8>),
    area: Area,
    background: [u8; 3],
) -> [u8; 3] {
    points(area)
        .map(|(x, y)| harness.pixel(image, x, y))
        .max_by(|&a, &b| contrast(a, background).total_cmp(&contrast(b, background)))
        .expect("a non-empty area")
}

/// 不透明な2色の明暗差の比（WCAG 2.x）。
fn contrast(a: [u8; 3], b: [u8; 3]) -> f32 {
    let luminance = |color: [u8; 3]| {
        let [r, g, b] = color.map(|channel| {
            let channel = f32::from(channel) / 255.0;
            if channel <= 0.04045 {
                channel / 12.92
            } else {
                ((channel + 0.055) / 1.055).powf(2.4)
            }
        });
        0.2126 * r + 0.7152 * g + 0.0722 * b
    };
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn rgb(color: Rgba) -> [u8; 3] {
    [color.r, color.g, color.b].map(|channel| (channel * 255.0).round() as u8)
}

/// `color` が、`original` の各成分を同じ割合で暗くした色か。
fn is_shade_of(color: [u8; 3], original: [u8; 3]) -> bool {
    let total = |color: [u8; 3]| color.into_iter().map(f32::from).sum::<f32>();
    let ratio = total(color) / total(original);
    ratio <= 1.01
        && color.into_iter().zip(original).all(|(channel, original)| {
            (f32::from(channel) - f32::from(original) * ratio).abs() <= 3.0
        })
}

/// 2枚の画像の領域が、同じ画素か。
fn same_pixels(
    harness: &E2eHarness,
    a: &(u32, u32, Vec<u8>),
    b: &(u32, u32, Vec<u8>),
    area: Area,
) -> bool {
    points(area).all(|(x, y)| harness.pixel(a, x, y) == harness.pixel(b, x, y))
}
