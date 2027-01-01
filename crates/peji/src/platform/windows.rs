use std::path::PathBuf;

use super::{SystemFont, read_font_file};

/// Common CJK-capable fonts shipped with Windows (Microsoft YaHei, SimSun,
/// SimHei, DengXian).
const CANDIDATES: &[(&str, u32)] = &[
    ("msyh.ttc", 0),
    ("msyh.ttf", 0),
    ("simsun.ttc", 0),
    ("simhei.ttf", 0),
    ("Deng.ttf", 0),
];

fn windows_font_dir() -> PathBuf {
    let root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("C:\\Windows"));
    root.join("Fonts")
}

pub(crate) fn load_system_cjk_font() -> Option<SystemFont> {
    let font_dir = windows_font_dir();
    for &(file_name, index) in CANDIDATES {
        if let Some(font) = read_font_file(&font_dir.join(file_name), index) {
            return Some(font);
        }
    }
    None
}
