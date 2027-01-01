//! アプリ全体のキーバインドと、macOSのメニューバー（ADR-0006、ADR-0029）。

use gpui::{App, KeyBinding, Menu, MenuItem};

use crate::{CopySelection, OpenFileDialog, OpenFilePicker, OpenFolderDialog, Paste, Quit, Save};

/// キーバインドとメニューバーを登録する。メニューの項目に表示するキーはキーバインドから
/// 決まるため、先にキーバインドを登録する。
pub(crate) fn install(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-s", Save, Some("Gledit")),
        KeyBinding::new("cmd-c", CopySelection, Some("Gledit")),
        KeyBinding::new("cmd-v", Paste, Some("Gledit")),
        KeyBinding::new("cmd-p", OpenFilePicker, Some("Gledit")),
        KeyBinding::new("cmd-o", OpenFileDialog, Some("Gledit")),
        KeyBinding::new("cmd-shift-o", OpenFolderDialog, Some("Gledit")),
    ]);
    cx.set_menus([
        Menu::new("Gledit").items([MenuItem::action("Quit Gledit", Quit)]),
        Menu::new("File").items([
            MenuItem::action("Open File…", OpenFileDialog),
            MenuItem::action("Open Folder…", OpenFolderDialog),
            MenuItem::action("Save", Save),
        ]),
    ]);
}
