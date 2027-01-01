//! ファイル種別のアイコンと、バイナリに内蔵するSVG（ADR-0042）。

use std::borrow::Cow;

use gledit_core::{FILE_TREE_ICON_SIZE, FileTreeRowKind, ThemeColor};
use gpui::{
    App, AssetSource, Bounds, Hsla, Pixels, Point, Result, SharedString, TransformationMatrix,
    Window, point, px, size,
};

use crate::theme::Theme;

macro_rules! assets {
    ($($file:literal),* $(,)?) => {
        &[$((
            concat!("icons/material/", $file),
            include_bytes!(concat!("../assets/icons/material/", $file)).as_slice(),
        )),*]
    };
}

/// バイナリに内蔵するアセット。配布するバイナリにライセンスの表記も含めるため、`LICENSE` も
/// 内蔵する。
const ASSETS: &[(&str, &[u8])] = assets![
    "LICENSE",
    "cpp.svg",
    "css.svg",
    "docker.svg",
    "file.svg",
    "folder.svg",
    "folder_open.svg",
    "git.svg",
    "go.svg",
    "html.svg",
    "image.svg",
    "javascript.svg",
    "json.svg",
    "lock.svg",
    "makefile.svg",
    "markdown.svg",
    "nix.svg",
    "python.svg",
    "rust.svg",
    "shell.svg",
    "toml.svg",
    "typescript.svg",
    "yaml.svg",
];

/// [`ASSETS`] をGPUIへ渡す。
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(ASSETS
            .iter()
            .find(|(name, _)| *name == path)
            .map(|&(_, bytes)| Cow::Borrowed(bytes)))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(ASSETS
            .iter()
            .filter(|(name, _)| name.starts_with(path))
            .map(|&(name, _)| name.into())
            .collect())
    }
}

/// 描くアイコンのアセットのパスと、色。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Icon {
    pub path: &'static str,
    pub color: ThemeColor,
}

macro_rules! material {
    ($name:literal, $color:ident) => {
        Icon {
            path: concat!("icons/material/", $name, ".svg"),
            color: ThemeColor::$color,
        }
    };
}

/// アイコンの絵柄の組。ファイルツリーとGitビューで共有する。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum IconPack {
    #[default]
    Material,
}

impl IconPack {
    /// `name` の行のアイコン。ディレクトリは展開の状態で、ファイルは名前と拡張子で決める。
    pub fn icon(self, name: &str, kind: FileTreeRowKind) -> Icon {
        match self {
            Self::Material => match kind {
                // 名前のGit状態の色と紛らわしくならないように、ディレクトリは無彩色に寄せる。
                FileTreeRowKind::Directory { expanded: true } => material!("folder_open", Comment),
                FileTreeRowKind::Directory { expanded: false } => material!("folder", Comment),
                FileTreeRowKind::File => material_file(&name.to_ascii_lowercase()),
            },
        }
    }
}

/// 小文字にしたファイル名 `name` のアイコン。名前全体で決まるものは、拡張子より優先する。
fn material_file(name: &str) -> Icon {
    match name {
        "go.mod" | "go.sum" => return material!("go", Operator),
        ".gitignore" | ".gitmodules" | ".gitattributes" => return material!("git", Number),
        "dockerfile" | "docker-compose.yml" => return material!("docker", Function),
        "makefile" => return material!("makefile", Number),
        _ => {}
    }
    let extension = name.rsplit_once('.').map_or("", |(_, extension)| extension);
    match extension {
        "rs" => material!("rust", Number),
        "go" => material!("go", Operator),
        "c" | "h" | "cc" | "cpp" | "hpp" => material!("cpp", Function),
        "nix" => material!("nix", Function),
        "toml" => material!("toml", Punctuation),
        "json" => material!("json", Type),
        "yml" | "yaml" => material!("yaml", Keyword),
        "md" => material!("markdown", Operator),
        "sh" | "zsh" | "bash" => material!("shell", String),
        "ts" | "tsx" => material!("typescript", Function),
        "js" | "jsx" => material!("javascript", Type),
        "py" => material!("python", Type),
        "html" => material!("html", Number),
        "css" => material!("css", Keyword),
        "lock" => material!("lock", Type),
        "png" | "jpg" | "svg" | "webp" => material!("image", String),
        _ => material!("file", Comment),
    }
}

/// 描画する位置を決めたアイコン。
#[derive(Clone)]
pub struct PlacedIcon {
    bounds: Bounds<Pixels>,
    path: &'static str,
    color: Hsla,
}

impl PlacedIcon {
    /// 左端を `origin` にして、`origin` を上端とする高さ `line_height` の行の上下中央に置く。
    /// 低い行では、行に収まる大きさに縮める。
    pub fn new(icon: Icon, origin: Point<Pixels>, line_height: Pixels, theme: &Theme) -> Self {
        let slot = px(FILE_TREE_ICON_SIZE);
        let side = slot.min(line_height);
        let origin = point(
            origin.x + (slot - side) / 2.0,
            origin.y + (line_height - side) / 2.0,
        );
        Self {
            bounds: Bounds::new(origin, size(side, side)),
            path: icon.path,
            color: theme.color(icon.color).into(),
        }
    }

    pub fn paint(&self, window: &mut Window, cx: &App) {
        if let Err(err) = window.paint_svg(
            self.bounds,
            self.path.into(),
            None,
            TransformationMatrix::unit(),
            self.color,
            cx,
        ) {
            eprintln!("gle: icon paint error: {err:#}");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui::SvgRenderer;

    use super::*;

    fn file_icon(name: &str) -> &'static str {
        IconPack::Material.icon(name, FileTreeRowKind::File).path
    }

    #[test]
    fn a_whole_file_name_is_preferred_over_its_extension_regardless_of_case() {
        for (name, icon) in [
            ("main.rs", "rust"),
            ("README.MD", "markdown"),
            ("Cargo.toml", "toml"),
            ("Cargo.lock", "lock"),
            ("go.sum", "go"),
            ("docker-compose.yml", "docker"),
            ("ci.yml", "yaml"),
            ("Dockerfile", "docker"),
            ("Makefile", "makefile"),
            (".gitignore", "git"),
            ("rs", "file"),
            ("notes.txt", "file"),
        ] {
            assert_eq!(
                file_icon(name),
                format!("icons/material/{icon}.svg"),
                "{name}"
            );
        }
    }

    #[test]
    fn every_supported_row_has_an_embedded_icon_that_draws_something() {
        let renderer = SvgRenderer::new(Arc::new(Assets));
        let files =
            "a.rs a.go go.mod a.c a.h a.cc a.cpp a.hpp a.nix a.toml a.json a.yml a.yaml a.md \
                     a.sh a.zsh a.bash a.ts a.tsx a.js a.jsx a.py a.html a.css .gitignore \
                     .gitmodules .gitattributes a.lock Dockerfile docker-compose.yml Makefile \
                     a.png a.jpg a.svg a.webp LICENSE"
                .split_whitespace()
                .map(|name| (name, FileTreeRowKind::File));
        let directories =
            [true, false].map(|expanded| ("src", FileTreeRowKind::Directory { expanded }));

        for (name, kind) in files.chain(directories) {
            let path = IconPack::Material.icon(name, kind).path;
            let bytes = Assets.load(path).unwrap().expect(path);

            let image = renderer
                .render_single_frame(&bytes, 1.0)
                .unwrap_or_else(|err| panic!("{path}: {err}"));

            let pixels = image.as_bytes(0).unwrap();
            assert!(pixels.chunks(4).any(|pixel| pixel[3] > 0), "{path}");
        }
    }
}
