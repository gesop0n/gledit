//! macOSの `.app` バンドルからの起動。

use std::os::unix::process::CommandExt;
use std::process::Command;

/// Nixパッケージの `gle` は、バンドル内の実行ファイルへのシンボリックリンクである。リンク経由の
/// 起動ではmacOSがバンドル識別子を認識しないため、実体のパスで起動し直す。成功すると戻らない。
pub(crate) fn relaunch_from_bundle() {
    let Ok(invoked) = std::env::current_exe() else {
        return;
    };
    let Ok(executable) = invoked.canonicalize() else {
        return;
    };
    let bundled = executable
        .parent()
        .is_some_and(|directory| directory.ends_with("Contents/MacOS"));
    if bundled && executable != invoked {
        let err = Command::new(executable)
            .args(std::env::args_os().skip(1))
            .exec();
        eprintln!("gle: failed to start from the app bundle: {err}");
    }
}
