//! 幅の狭いウィンドウでの、診断の行の省略（ADR-0034）。

use gledit_core::{DiagnosticSeverity, PickerDiagnostic, PickerRow};

use super::fit_diagnostic_row;

/// `location  message` の行。`marked` の文字を、一致した文字にする。
fn row(location: &str, message: &str, marked: &[&str]) -> PickerRow {
    let label = format!("{location}  {message}");
    let highlights = marked
        .iter()
        .flat_map(|part| {
            let start = label[..label.find(part).expect("the marked text")]
                .chars()
                .count();
            start..start + part.chars().count()
        })
        .collect();
    PickerRow {
        label,
        highlights,
        selected: false,
        dirty: false,
        external_conflict: false,
        deleted: false,
        diagnostic: Some(PickerDiagnostic {
            severity: DiagnosticSeverity::Error,
            location_chars: location.chars().count(),
        }),
        location_suffix_chars: None,
    }
}

fn highlighted(row: &PickerRow) -> String {
    row.highlights
        .iter()
        .filter_map(|&position| row.label.chars().nth(position))
        .collect()
}

const PATH: &str = "internal/persistence/repository/user_repository.go:12";

#[test]
fn a_long_location_gives_half_of_a_narrow_row_to_a_long_message() {
    let message = "cannot use the value of type string as int in this assignment";

    let fitted = fit_diagnostic_row(row(PATH, message, &["repository.go", "cannot"]), 48);

    let (location, rest) = fitted.label.split_once("  ").expect("two parts");
    assert!(location.starts_with('…'), "{location}");
    assert!(location.ends_with("repository.go:12"), "{location}");
    assert_eq!(location.chars().count(), 24);
    assert_eq!(rest, message);
    assert_eq!(highlighted(&fitted), "repository.gocannot");
    let diagnostic = fitted.diagnostic.expect("a diagnostic row");
    assert_eq!(diagnostic.location_chars, 24);
}

#[test]
fn a_short_message_leaves_the_rest_of_the_row_to_the_location() {
    let fitted = fit_diagnostic_row(row(PATH, "unused", &["unused"]), 48);

    assert_eq!(fitted.label.chars().count(), 48);
    assert!(fitted.label.ends_with(".go:12  unused"), "{}", fitted.label);
    assert_eq!(highlighted(&fitted), "unused");
}

#[test]
fn a_location_that_fits_in_half_of_the_row_is_not_shortened() {
    let original = row("main.go:4", &"長いメッセージ".repeat(10), &["main"]);

    let fitted = fit_diagnostic_row(original.clone(), 48);

    assert_eq!(fitted, original);
}
