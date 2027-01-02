//! Model directory layout, status determination and atomic file helpers.
//!
//! Layout: `<models_root>/<scheme id>/` contains verified model files plus
//! small marker files:
//! * `.peji-ready` — written only after every model file passed SHA-256 and
//!   size verification.
//! * `.peji-checksum-failed` — written when verification fails.
//! * `*.part` — temporary download files; never treated as installed.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use super::{OcrError, OcrPlan};

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

const READY_MARKER: &str = ".peji-ready";
const CHECKSUM_FAILED_MARKER: &str = ".peji-checksum-failed";
pub(crate) const PART_SUFFIX: &str = ".part";

/// Installed state of one OCR scheme.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OcrPlanStatus {
    NotDownloaded,
    Downloading {
        downloaded_bytes: u64,
        total_bytes: u64,
    },
    Ready,
    ChecksumFailed,
}

impl OcrPlanStatus {
    pub fn label(&self) -> String {
        match self {
            Self::NotDownloaded => "not downloaded".to_string(),
            Self::Downloading {
                downloaded_bytes,
                total_bytes,
            } => {
                let percent = (*downloaded_bytes)
                    .min(*total_bytes)
                    .saturating_mul(100)
                    .checked_div(*total_bytes)
                    .unwrap_or(0) as u32;
                format!(
                    "downloading {percent}% ({}/{})",
                    format_size(*downloaded_bytes),
                    format_size(*total_bytes)
                )
            }
            Self::Ready => "ready".to_string(),
            Self::ChecksumFailed => "checksum failed".to_string(),
        }
    }

    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready)
    }
}

/// Directory for one scheme: `<models_root>/<scheme id>/`.
pub fn plan_directory(models_root: &Path, plan: &OcrPlan) -> PathBuf {
    models_root.join(&plan.id)
}

/// Determine the on-disk status of one scheme. This probes the scheme
/// directory; callers must not invoke it while OCR is disabled.
pub fn determine_plan_status(models_root: &Path, plan: &OcrPlan) -> OcrPlanStatus {
    let dir = plan_directory(models_root, plan);
    if dir.join(READY_MARKER).is_file() {
        let intact = plan.files.iter().all(|file| {
            fs::metadata(dir.join(&file.file_name))
                .is_ok_and(|metadata| metadata.is_file() && metadata.len() == file.size_bytes)
        });
        return if intact {
            OcrPlanStatus::Ready
        } else {
            OcrPlanStatus::ChecksumFailed
        };
    }
    if dir.join(CHECKSUM_FAILED_MARKER).is_file() {
        return OcrPlanStatus::ChecksumFailed;
    }
    OcrPlanStatus::NotDownloaded
}

pub(crate) fn write_ready_marker(dir: &Path, plan: &OcrPlan) -> Result<(), OcrError> {
    let mut content = format!("scheme={}\n", plan.id);
    for file in &plan.files {
        content.push_str(&format!(
            "{} sha256={} size={}\n",
            file.file_name, file.sha256, file.size_bytes
        ));
    }
    write_atomic(&dir.join(READY_MARKER), content.as_bytes())
}

pub(crate) fn write_checksum_failed_marker(dir: &Path, reason: &str) -> Result<(), OcrError> {
    write_atomic(
        &dir.join(CHECKSUM_FAILED_MARKER),
        format!("{reason}\n").as_bytes(),
    )
}

pub(crate) fn clear_markers(dir: &Path) {
    let _ = fs::remove_file(dir.join(READY_MARKER));
    let _ = fs::remove_file(dir.join(CHECKSUM_FAILED_MARKER));
}

pub(crate) fn cleanup_part_files(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(PART_SUFFIX))
        {
            let _ = fs::remove_file(path);
        }
    }
}

/// Write a file via sibling temp file + `sync_all` + rename so readers never
/// observe a partial file.
pub(crate) fn write_atomic(path: &Path, data: &[u8]) -> Result<(), OcrError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| OcrError::Io {
            path: parent.to_path_buf(),
            message: error.to_string(),
        })?;
    }
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file");
    let temp_id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
    let temp_path =
        path.with_file_name(format!(".{file_name}.tmp-{}-{temp_id}", std::process::id()));
    {
        let mut file = fs::File::create(&temp_path).map_err(|error| OcrError::Io {
            path: temp_path.clone(),
            message: error.to_string(),
        })?;
        file.write_all(data).map_err(|error| OcrError::Io {
            path: temp_path.clone(),
            message: error.to_string(),
        })?;
        file.sync_all().map_err(|error| OcrError::Io {
            path: temp_path.clone(),
            message: error.to_string(),
        })?;
    }
    if let Err(error) = fs::rename(&temp_path, path) {
        // Windows cannot rename over an existing destination with std::fs.
        if path.exists() {
            if let Err(remove_error) = fs::remove_file(path) {
                let _ = fs::remove_file(&temp_path);
                return Err(OcrError::Io {
                    path: path.to_path_buf(),
                    message: format!(
                        "replace failed ({error}); also failed to remove old file: {remove_error}"
                    ),
                });
            }
            fs::rename(&temp_path, path).map_err(|rename_error| OcrError::Io {
                path: path.to_path_buf(),
                message: rename_error.to_string(),
            })?;
        } else {
            let _ = fs::remove_file(&temp_path);
            return Err(OcrError::Io {
                path: path.to_path_buf(),
                message: error.to_string(),
            });
        }
    }
    Ok(())
}

pub(crate) fn format_size(bytes: u64) -> String {
    const KB: f64 = 1_000.0;
    const MB: f64 = 1_000_000.0;
    const GB: f64 = 1_000_000_000.0;
    let value = bytes as f64;
    if value >= GB {
        format!("{:.1} GB", value / GB)
    } else if value >= MB {
        format!("{:.1} MB", value / MB)
    } else if value >= KB {
        format!("{:.1} KB", value / KB)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ocr::builtin_ocr_plans;
    use std::sync::atomic::AtomicU64;

    static TEST_TEMP_ID: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let id = TEST_TEMP_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "peji-ocr-storage-test-{}-{id}-{label}",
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

    fn tiny_plan() -> OcrPlan {
        let mut plan = builtin_ocr_plans().remove(0);
        plan.id = "tiny".to_string();
        plan.files = vec![super::super::OcrModelFile {
            file_name: "det.onnx".to_string(),
            url: "https://example.invalid/det.onnx".to_string(),
            sha256: "0".repeat(64),
            size_bytes: 4,
        }];
        plan
    }

    #[test]
    fn status_reports_not_downloaded_then_ready_then_corrupt() {
        let root = TempDir::new("status");
        let plan = tiny_plan();
        assert_eq!(
            determine_plan_status(&root.path, &plan),
            OcrPlanStatus::NotDownloaded
        );

        let dir = plan_directory(&root.path, &plan);
        std::fs::create_dir_all(&dir).expect("create plan dir");
        std::fs::write(dir.join("det.onnx"), b"data").expect("write model");
        assert_eq!(
            determine_plan_status(&root.path, &plan),
            OcrPlanStatus::NotDownloaded,
            "files without the ready marker are not ready"
        );

        write_ready_marker(&dir, &plan).expect("write ready marker");
        assert_eq!(
            determine_plan_status(&root.path, &plan),
            OcrPlanStatus::Ready
        );

        std::fs::write(dir.join("det.onnx"), b"bad").expect("corrupt model size");
        assert_eq!(
            determine_plan_status(&root.path, &plan),
            OcrPlanStatus::ChecksumFailed
        );
    }

    #[test]
    fn checksum_failed_marker_is_reported() {
        let root = TempDir::new("failed");
        let plan = tiny_plan();
        let dir = plan_directory(&root.path, &plan);
        std::fs::create_dir_all(&dir).expect("create plan dir");
        write_checksum_failed_marker(&dir, "checksum mismatch").expect("write failure marker");
        assert_eq!(
            determine_plan_status(&root.path, &plan),
            OcrPlanStatus::ChecksumFailed
        );
    }

    #[test]
    fn cleanup_part_files_removes_only_temporary_files() {
        let root = TempDir::new("parts");
        let dir = plan_directory(&root.path, &tiny_plan());
        std::fs::create_dir_all(&dir).expect("create plan dir");
        std::fs::write(dir.join("det.onnx.part"), b"partial").expect("write part");
        std::fs::write(dir.join("det.onnx"), b"final").expect("write final");
        cleanup_part_files(&dir);
        assert!(!dir.join("det.onnx.part").exists());
        assert!(dir.join("det.onnx").exists());
    }
}
