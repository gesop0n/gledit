use std::path::{Path, PathBuf};

/// Parsed launch target from CLI arguments (`zed` / Vim compatible, ADR-0007).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchTarget {
    Empty,
    File {
        path: PathBuf,
        /// 1-based line number if specified.
        line: Option<usize>,
        /// 1-based column number if specified.
        column: Option<usize>,
    },
    Directory(PathBuf),
}

/// Parses CLI arguments (excluding `argv[0]`) into a [`LaunchTarget`].
///
/// Supported forms:
/// - `gle`
/// - `gle <path>`
/// - `gle <path>:<line>`
/// - `gle <path>:<line>:<col>`
/// - `gle --goto <path>:<line>:<col>`
/// - `gle +<line> <path>`
pub fn parse_launch_args<I, S>(args: I) -> LaunchTarget
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut plus_line: Option<usize> = None;
    let mut raw_target: Option<String> = None;

    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        let s = arg.as_ref();
        if s == "--goto" || s == "-g" {
            if let Some(next) = iter.next() {
                raw_target = Some(next.as_ref().to_string());
            }
            continue;
        }
        if let Some(rest) = s.strip_prefix('+')
            && let Ok(line) = rest.parse::<usize>()
            && line > 0
        {
            plus_line = Some(line);
            continue;
        }
        if raw_target.is_none() {
            raw_target = Some(s.to_string());
        }
    }

    let Some(raw) = raw_target else {
        return LaunchTarget::Empty;
    };

    let (path, parsed_line, parsed_col) = split_path_line_col(&raw);
    let line = parsed_line.or(plus_line);

    if line.is_none() && parsed_col.is_none() && path.is_dir() {
        return LaunchTarget::Directory(path);
    }

    LaunchTarget::File {
        path,
        line,
        column: parsed_col,
    }
}

fn split_path_line_col(raw: &str) -> (PathBuf, Option<usize>, Option<usize>) {
    // If the exact string already exists on disk (e.g. a filename containing `:`), prefer it as-is.
    if Path::new(raw).exists() {
        return (PathBuf::from(raw), None, None);
    }

    if let Some((prefix, last)) = raw.rsplit_once(':')
        && let Ok(n1) = last.parse::<usize>()
        && n1 > 0
        && !prefix.is_empty()
    {
        if let Some((path_part, mid)) = prefix.rsplit_once(':')
            && let Ok(n2) = mid.parse::<usize>()
            && n2 > 0
            && !path_part.is_empty()
        {
            return (PathBuf::from(path_part), Some(n2), Some(n1));
        }
        return (PathBuf::from(prefix), Some(n1), None);
    }

    (PathBuf::from(raw), None, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_empty_path_line_col_goto_and_plus_line() {
        assert_eq!(parse_launch_args::<_, &str>([]), LaunchTarget::Empty);
        assert_eq!(
            parse_launch_args(["src/main.rs"]),
            LaunchTarget::File {
                path: PathBuf::from("src/main.rs"),
                line: None,
                column: None,
            }
        );
        assert_eq!(
            parse_launch_args(["src/main.rs:42"]),
            LaunchTarget::File {
                path: PathBuf::from("src/main.rs"),
                line: Some(42),
                column: None,
            }
        );
        assert_eq!(
            parse_launch_args(["src/main.rs:42:7"]),
            LaunchTarget::File {
                path: PathBuf::from("src/main.rs"),
                line: Some(42),
                column: Some(7),
            }
        );
        assert_eq!(
            parse_launch_args(["--goto", "src/main.rs:10:3"]),
            LaunchTarget::File {
                path: PathBuf::from("src/main.rs"),
                line: Some(10),
                column: Some(3),
            }
        );
        assert_eq!(
            parse_launch_args(["+15", "src/main.rs"]),
            LaunchTarget::File {
                path: PathBuf::from("src/main.rs"),
                line: Some(15),
                column: None,
            }
        );
    }

    #[test]
    fn detects_existing_directory() {
        let dir = std::env::temp_dir();
        assert_eq!(
            parse_launch_args([dir.to_string_lossy().as_ref()]),
            LaunchTarget::Directory(dir)
        );
    }
}
