use std::path::Path;

use super::{SystemFont, read_font_file};

/// Common macOS system locations for CJK-capable fonts.
///
/// `PingFang.ttc` (苹方) and `STHeiti Medium/Light.ttc` (华文黑体) ship with
/// macOS; `Hiragino Sans GB` and `Songti` cover older or supplemental installs.
/// `/Library/Fonts/` entries cover common user-installed CJK fonts. As with the
/// Linux/Windows lists, face index 0 is used unless a collection's Simplified
/// Chinese face sits at a known non-zero index (Noto Sans CJK SC is index 2).
const CANDIDATES: &[(&str, u32)] = &[
    ("/System/Library/Fonts/PingFang.ttc", 0),
    ("/System/Library/Fonts/Hiragino Sans GB.ttc", 0),
    ("/System/Library/Fonts/STHeiti Medium.ttc", 0),
    ("/System/Library/Fonts/STHeiti Light.ttc", 0),
    ("/System/Library/Fonts/Supplemental/Songti.ttc", 0),
    ("/Library/Fonts/Arial Unicode.ttf", 0),
    ("/Library/Fonts/NotoSansCJK-Regular.ttc", 2),
    ("/Library/Fonts/NotoSansCJKsc-Regular.otf", 0),
    ("/Library/Fonts/SourceHanSansSC-Regular.otf", 0),
];

pub(crate) fn load_system_cjk_font() -> Option<SystemFont> {
    for &(path, index) in CANDIDATES {
        if let Some(font) = read_font_file(Path::new(path), index) {
            return Some(font);
        }
    }
    None
}
