use std::path::{Path, PathBuf};

use super::{SystemFont, read_font_file};

/// Linux config directory: `$XDG_CONFIG_HOME/peji` or `$HOME/.config/peji`.
pub(crate) fn config_dir() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(xdg).join("peji"));
    }
    std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map(|home| PathBuf::from(home).join(".config").join("peji"))
}

/// Common Linux system font locations for CJK-capable fonts.
///
/// Noto Sans CJK `.ttc` collections contain JP/KR/SC/TC/HK faces in that
/// order; index 2 selects the Simplified Chinese face.
const CANDIDATES: &[(&str, u32)] = &[
    ("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc", 2),
    ("/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc", 2),
    (
        "/usr/share/fonts/google-noto-sans-cjk-fonts/NotoSansCJK-Regular.ttc",
        2,
    ),
    ("/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc", 2),
    ("/usr/share/fonts/noto-cjk/NotoSansCJKsc-Regular.otf", 0),
    (
        "/usr/share/fonts/opentype/noto/NotoSansCJKsc-Regular.otf",
        0,
    ),
    (
        "/usr/share/fonts/google-noto-sans-cjk-fonts/NotoSansCJKsc-Regular.otf",
        0,
    ),
    ("/usr/share/fonts/truetype/wqy/wqy-microhei.ttc", 0),
    (
        "/usr/share/fonts/wenquanyi/wqy-microhei/wqy-microhei.ttc",
        0,
    ),
    (
        "/usr/share/fonts/google-droid-sans-fonts/DroidSansFallbackFull.ttf",
        0,
    ),
    (
        "/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf",
        0,
    ),
];

pub(crate) fn load_system_cjk_font() -> Option<SystemFont> {
    for &(path, index) in CANDIDATES {
        if let Some(font) = read_font_file(Path::new(path), index) {
            return Some(font);
        }
    }
    None
}

/// System library search directories for finding an installed `libpdfium.so`.
pub(crate) fn pdfium_system_search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for variable in ["LD_LIBRARY_PATH", "PATH"] {
        if let Some(value) = std::env::var_os(variable) {
            dirs.extend(std::env::split_paths(&value));
        }
    }
    for path in [
        "/usr/local/lib",
        "/usr/lib",
        "/usr/lib64",
        "/lib",
        "/lib64",
        "/usr/lib/x86_64-linux-gnu",
        "/usr/lib/aarch64-linux-gnu",
    ] {
        dirs.push(PathBuf::from(path));
    }
    dirs
}
