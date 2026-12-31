//! 設定ファイルの場所と読み込み（ADR-0018）。内容の解析は `gledit-core` が行う。

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use gledit_core::{ConfigFileResult, Workspace, config_path};

/// 環境変数から決まる設定ファイルのパス。
pub(crate) fn path_from_env() -> Option<PathBuf> {
    config_path(|name| std::env::var_os(name))
        .map(|path| std::path::absolute(&path).unwrap_or(path))
}

/// `path` の内容を読む。ファイルがなければ `Ok(None)`。Home Managerが配置するような
/// シンボリックリンクは、たどって読む。
pub(crate) fn read(path: &Path) -> ConfigFileResult {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(format!("{}: {err}", path.display())),
    }
}

/// 起動時の設定を反映し、`:reload-config` で読むファイルを記録する。
pub(crate) fn load_at_startup(workspace: &mut Workspace, path: Option<PathBuf>) {
    if let Some(path) = &path {
        workspace.load_startup_config(read(path));
    }
    workspace.set_config_path(path);
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_read_only_symlink_is_followed_and_a_missing_file_is_not_an_error() {
        let dir = std::env::temp_dir().join(format!("gledit-config-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp directory");
        let target = dir.join("store.toml");
        let link = dir.join("config.toml");
        std::fs::write(&target, "[editor]\n").expect("write the target");
        let mut permissions = std::fs::metadata(&target)
            .expect("read permissions")
            .permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&target, permissions).expect("make the target read-only");
        std::os::unix::fs::symlink(&target, &link).expect("link the config");

        assert_eq!(read(&link), Ok(Some("[editor]\n".to_string())));
        assert_eq!(read(&dir.join("missing.toml")), Ok(None));
        let unreadable = read(&dir).expect_err("a directory is not a config file");
        assert!(
            unreadable.starts_with(&dir.display().to_string()),
            "{unreadable}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
