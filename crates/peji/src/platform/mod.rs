//! Platform-specific runtime resource discovery.
//!
//! All OS-specific filesystem locations live in this module and are selected
//! at compile time so the rest of the UI crate stays platform-agnostic.

use std::path::Path;

/// Raw SFNT font bytes plus the face index inside a TrueType/OpenType collection.
pub(crate) struct SystemFont {
    pub bytes: Vec<u8>,
    pub index: u32,
}

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(target_os = "linux")]
pub(crate) use linux::load_system_cjk_font;

#[cfg(target_os = "macos")]
pub(crate) use macos::load_system_cjk_font;

#[cfg(target_os = "windows")]
pub(crate) use windows::load_system_cjk_font;

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
pub(crate) fn load_system_cjk_font() -> Option<SystemFont> {
    None
}

/// Platform config directory for Peji (not created until a setting is saved).
///
/// * Linux: `$XDG_CONFIG_HOME/peji` or `$HOME/.config/peji`
/// * macOS: `$HOME/Library/Application Support/peji`
/// * Windows: `%APPDATA%\\peji`
#[cfg(target_os = "linux")]
pub(crate) fn config_dir() -> Option<std::path::PathBuf> {
    linux::config_dir()
}

#[cfg(target_os = "macos")]
pub(crate) fn config_dir() -> Option<std::path::PathBuf> {
    macos::config_dir()
}

#[cfg(target_os = "windows")]
pub(crate) fn config_dir() -> Option<std::path::PathBuf> {
    windows::config_dir()
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
pub(crate) fn config_dir() -> Option<std::path::PathBuf> {
    None
}

/// Shared Peji config file (`<config_dir>/config.toml`).
pub(crate) fn config_file() -> Option<std::path::PathBuf> {
    Some(config_dir()?.join("config.toml"))
}

/// Persistent command history file (`<config_dir>/history`).
pub(crate) fn history_file() -> Option<std::path::PathBuf> {
    Some(config_dir()?.join("history"))
}

/// Shared config file and OCR model root for the current platform.
pub(crate) fn ocr_paths() -> Option<peji_core::OcrPaths> {
    let dir = config_dir()?;
    Some(peji_core::OcrPaths {
        config_file: dir.join("config.toml"),
        models_root: dir.join("ocr"),
    })
}

/// Platform file name for the external PDFium dynamic library.
#[cfg(target_os = "linux")]
pub(crate) const PDFIUM_LIBRARY_FILENAME: &str = "libpdfium.so";

#[cfg(target_os = "macos")]
pub(crate) const PDFIUM_LIBRARY_FILENAME: &str = "libpdfium.dylib";

#[cfg(target_os = "windows")]
pub(crate) const PDFIUM_LIBRARY_FILENAME: &str = "pdfium.dll";

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
pub(crate) const PDFIUM_LIBRARY_FILENAME: &str = "pdfium";

#[cfg(target_os = "linux")]
pub(crate) use linux::pdfium_system_search_dirs;

#[cfg(target_os = "macos")]
pub(crate) use macos::pdfium_system_search_dirs;

#[cfg(target_os = "windows")]
pub(crate) use windows::pdfium_system_search_dirs;

/// Fallback system search directories for unsupported targets.
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
pub(crate) fn pdfium_system_search_dirs() -> Vec<std::path::PathBuf> {
    std::env::var_os("PATH")
        .map(|value| std::env::split_paths(&value).collect())
        .unwrap_or_default()
}

/// Read one font candidate, skipping missing, empty, or obviously invalid files.
fn read_font_file(path: &Path, index: u32) -> Option<SystemFont> {
    let bytes = std::fs::read(path).ok()?;
    if !looks_like_sfnt(&bytes, index) {
        return None;
    }
    Some(SystemFont { bytes, index })
}

fn looks_like_sfnt(bytes: &[u8], index: u32) -> bool {
    if bytes.len() < 12 {
        return false;
    }
    match &bytes[..4] {
        b"ttcf" => {
            let num_fonts = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
            if index >= num_fonts {
                return false;
            }
            let offset_pos = 12usize.saturating_add((index as usize).saturating_mul(4));
            if offset_pos + 4 > bytes.len() {
                return false;
            }
            let table_offset = u32::from_be_bytes([
                bytes[offset_pos],
                bytes[offset_pos + 1],
                bytes[offset_pos + 2],
                bytes[offset_pos + 3],
            ]) as usize;
            table_offset
                .checked_add(12)
                .is_some_and(|end| end <= bytes.len())
        }
        b"\x00\x01\x00\x00" | b"OTTO" | b"true" => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_font_candidate_returns_none() {
        let path = std::env::temp_dir().join("peji-definitely-missing-cjk-font.ttf");
        assert!(read_font_file(&path, 0).is_none());
    }

    #[test]
    fn rejects_non_sfnt_bytes() {
        assert!(!looks_like_sfnt(b"", 0));
        assert!(!looks_like_sfnt(b"not a font file", 0));
        assert!(!looks_like_sfnt(b"\x00\x01\x00\x00", 0));
    }

    #[test]
    fn validates_collection_face_index_bounds() {
        // Minimal TTC header claiming two fonts, each with a table directory
        // offset far enough into the buffer to be structurally plausible.
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"ttcf");
        bytes.extend_from_slice(&[0, 1, 0, 0]);
        bytes.extend_from_slice(&2u32.to_be_bytes());
        bytes.extend_from_slice(&20u32.to_be_bytes()); // font 0
        bytes.extend_from_slice(&20u32.to_be_bytes()); // font 1
        bytes.resize(32, 0);

        assert!(looks_like_sfnt(&bytes, 0));
        assert!(looks_like_sfnt(&bytes, 1));
        assert!(!looks_like_sfnt(&bytes, 2));
    }
}
