//! Persisted OCR settings stored in the shared Peji config file.
//!
//! The config file is TOML:
//!
//! ```toml
//! [ocr]
//! enabled = true
//! current_plan = "pp-ocrv6-tiny"
//! installed_plans = ["pp-ocrv6-tiny"]
//! ```

use std::path::Path;

use serde::{Deserialize, Serialize};

use super::{OcrError, storage::write_atomic};

/// OCR-related settings persisted alongside future app configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OcrSettings {
    /// Master OCR switch. Defaults to off.
    pub enabled: bool,
    /// Currently selected OCR scheme id, if any.
    pub current_plan: Option<String>,
    /// Schemes that were downloaded and verified on disk.
    pub installed_plans: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct ConfigFile {
    ocr: OcrSettings,
}

impl OcrSettings {
    /// Load OCR settings from `path`. A missing or empty file yields defaults.
    pub fn load_from(path: &Path) -> Result<Self, OcrError> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(error) => {
                return Err(OcrError::Io {
                    path: path.to_path_buf(),
                    message: error.to_string(),
                });
            }
        };
        if text.trim().is_empty() {
            return Ok(Self::default());
        }
        let normalized = crate::config::normalize_command_aliases(&text);
        let parsed: ConfigFile = toml::from_str(&normalized).map_err(|error| {
            OcrError::Config(format!("failed to parse '{}': {error}", path.display()))
        })?;
        Ok(parsed.ocr)
    }

    /// Persist OCR settings atomically (temp file + fsync + rename).
    ///
    /// The shared `config.toml` may also contain `[keybindings]`, `[commands]`
    /// and `[metadata]`; those sections are preserved verbatim so toggling OCR
    /// never wipes user configuration.
    pub fn save_to(&self, path: &Path) -> Result<(), OcrError> {
        let mut table = match std::fs::read_to_string(path) {
            Ok(text) if !text.trim().is_empty() => {
                let normalized = crate::config::normalize_command_aliases(&text);
                toml::from_str::<toml::Table>(&normalized).map_err(|error| {
                    OcrError::Config(format!("failed to parse '{}': {error}", path.display()))
                })?
            }
            _ => toml::Table::new(),
        };
        let ocr = toml::Value::try_from(self.clone())
            .map_err(|error| OcrError::Config(format!("failed to serialize settings: {error}")))?;
        table.insert("ocr".to_string(), ocr);
        let text = toml::to_string_pretty(&table)
            .map_err(|error| OcrError::Config(format!("failed to serialize settings: {error}")))?;
        write_atomic(path, text.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "peji-ocr-settings-test-{}-{id}-{label}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn missing_file_defaults_to_ocr_off() {
        let dir = TempDir::new("missing");
        let settings = OcrSettings::load_from(&dir.path.join("config.toml"))
            .expect("missing config should use defaults");
        assert!(!settings.enabled);
        assert_eq!(settings.current_plan, None);
        assert!(settings.installed_plans.is_empty());
    }

    #[test]
    fn settings_roundtrip_through_toml_config() {
        let dir = TempDir::new("roundtrip");
        let path = dir.path.join("nested").join("config.toml");
        let settings = OcrSettings {
            enabled: true,
            current_plan: Some("pp-ocrv6-tiny".to_string()),
            installed_plans: vec![
                "pp-ocrv6-tiny".to_string(),
                "pp-ocrv5-multilingual".to_string(),
            ],
        };
        settings.save_to(&path).expect("save settings");
        let text = std::fs::read_to_string(&path).expect("read saved config");
        assert!(text.contains("[ocr]"));
        assert!(text.contains("enabled = true"));
        assert!(text.contains("pp-ocrv6-tiny"));

        let loaded = OcrSettings::load_from(&path).expect("load settings");
        assert_eq!(loaded, settings);
    }

    #[test]
    fn save_preserves_keybindings_and_other_sections() {
        let dir = TempDir::new("preserve");
        let path = dir.path.join("config.toml");
        std::fs::write(
            &path,
            "[keybindings]\nnext_file = \"n\"\n\n[metadata]\nbackup = false\n",
        )
        .expect("write initial config");
        let settings = OcrSettings {
            enabled: true,
            current_plan: None,
            installed_plans: Vec::new(),
        };
        settings.save_to(&path).expect("save settings");
        let text = std::fs::read_to_string(&path).expect("read config");
        assert!(text.contains("[keybindings]"), "text: {text}");
        assert!(text.contains("next_file = \"n\""), "text: {text}");
        assert!(text.contains("[metadata]"), "text: {text}");
        assert!(text.contains("backup = false"), "text: {text}");
        assert!(text.contains("[ocr]"), "text: {text}");
        let loaded = OcrSettings::load_from(&path).expect("load settings");
        assert!(loaded.enabled);
    }

    #[test]
    fn invalid_toml_reports_clear_error() {
        let dir = TempDir::new("invalid");
        let path = dir.path.join("config.toml");
        std::fs::write(&path, "[ocr\nenabled = nope").expect("write invalid config");
        let error = OcrSettings::load_from(&path).unwrap_err();
        assert!(matches!(error, OcrError::Config(_)));
        assert!(error.to_string().contains("failed to parse"));
    }
}
