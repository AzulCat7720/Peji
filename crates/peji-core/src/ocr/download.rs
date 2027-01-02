//! Streaming model download + SHA-256 verification.
//!
//! Every file is written to `<file>.part`, hashed while streaming, verified
//! against the manifest digest and size, and only then atomically renamed into
//! place. Any failure removes every temporary file so no half-downloaded model
//! is ever marked ready.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};

use super::{
    OcrError, OcrPlan,
    storage::{
        PART_SUFFIX, cleanup_part_files, clear_markers, plan_directory,
        write_checksum_failed_marker, write_ready_marker,
    },
};

const READ_CHUNK_SIZE: usize = 32 * 1024;

/// Download progress for one scheme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OcrDownloadProgress {
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
}

impl OcrDownloadProgress {
    pub fn fraction(&self) -> f32 {
        if self.total_bytes == 0 {
            0.0
        } else {
            (self.downloaded_bytes.min(self.total_bytes) as f32) / (self.total_bytes as f32)
        }
    }
}

/// Download every file of `plan` into `<models_root>/<plan.id>/`, verify each
/// SHA-256/size, atomically rename verified files into place, and finally write
/// the ready marker. Blocks the calling thread; the service runs this on a
/// background worker and forwards [`OcrDownloadProgress`] updates.
pub fn download_and_install_plan(
    models_root: &Path,
    plan: &OcrPlan,
    progress: &mut dyn FnMut(OcrDownloadProgress),
) -> Result<(), OcrError> {
    download_and_install_plan_cancellable(models_root, plan, progress, &|| false)
}

/// Same as [`download_and_install_plan`], but polls `cancelled` between chunks
/// and aborts cleanly (temporary files removed, no checksum-failed marker).
pub fn download_and_install_plan_cancellable(
    models_root: &Path,
    plan: &OcrPlan,
    progress: &mut dyn FnMut(OcrDownloadProgress),
    cancelled: &dyn Fn() -> bool,
) -> Result<(), OcrError> {
    let total_bytes = plan.total_size_bytes();
    let dir = plan_directory(models_root, plan);
    fs::create_dir_all(&dir).map_err(|error| OcrError::Io {
        path: dir.clone(),
        message: error.to_string(),
    })?;
    cleanup_part_files(&dir);
    clear_markers(&dir);
    progress(OcrDownloadProgress {
        downloaded_bytes: 0,
        total_bytes,
    });

    let mut downloaded_total = 0_u64;
    let result = (|| -> Result<(), OcrError> {
        for file in &plan.files {
            if cancelled() {
                return Err(OcrError::Cancelled(plan.id.clone()));
            }
            let part_path = dir.join(format!("{}{}", file.file_name, PART_SUFFIX));
            let on_chunk = &mut |chunk_bytes: u64| {
                downloaded_total = downloaded_total.saturating_add(chunk_bytes);
                progress(OcrDownloadProgress {
                    downloaded_bytes: downloaded_total.min(total_bytes),
                    total_bytes,
                });
            };
            let (size, actual_sha) =
                match download_url_to_file(&file.url, &part_path, on_chunk, cancelled) {
                    Ok(result) => result,
                    Err(OcrError::Cancelled(_)) => {
                        let _ = fs::remove_file(&part_path);
                        return Err(OcrError::Cancelled(plan.id.clone()));
                    }
                    Err(error) => {
                        let _ = fs::remove_file(&part_path);
                        return Err(error);
                    }
                };

            if size != file.size_bytes {
                let _ = fs::remove_file(&part_path);
                cleanup_part_files(&dir);
                let error = OcrError::SizeMismatch {
                    file: file.file_name.clone(),
                    expected: file.size_bytes,
                    actual: size,
                };
                write_checksum_failed_marker(&dir, &error.to_string())?;
                return Err(error);
            }
            if !file.sha256.eq_ignore_ascii_case(&actual_sha) {
                let _ = fs::remove_file(&part_path);
                cleanup_part_files(&dir);
                let error = OcrError::ChecksumMismatch {
                    file: file.file_name.clone(),
                    expected: file.sha256.clone(),
                    actual: actual_sha,
                };
                write_checksum_failed_marker(&dir, &error.to_string())?;
                return Err(error);
            }
            if cancelled() {
                let _ = fs::remove_file(&part_path);
                return Err(OcrError::Cancelled(plan.id.clone()));
            }
        }

        // All files passed verification: move them into place atomically.
        for file in &plan.files {
            let part_path = dir.join(format!("{}{}", file.file_name, PART_SUFFIX));
            let final_path = dir.join(&file.file_name);
            if final_path.exists() {
                fs::remove_file(&final_path).map_err(|error| OcrError::Io {
                    path: final_path.clone(),
                    message: error.to_string(),
                })?;
            }
            fs::rename(&part_path, &final_path).map_err(|error| OcrError::Io {
                path: final_path,
                message: error.to_string(),
            })?;
        }
        write_ready_marker(&dir, plan)?;
        let _ = fs::remove_file(dir.join(".peji-checksum-failed"));
        Ok(())
    })();

    if result.is_err() {
        cleanup_part_files(&dir);
    }
    result
}

fn download_url_to_file(
    url: &str,
    dest: &Path,
    on_chunk: &mut dyn FnMut(u64),
    cancelled: &dyn Fn() -> bool,
) -> Result<(u64, String), OcrError> {
    if let Some(local_path) = url.strip_prefix("file://") {
        let file = File::open(local_path).map_err(|error| OcrError::Io {
            path: PathBuf::from(local_path),
            message: error.to_string(),
        })?;
        return copy_stream_to_part(file, dest, local_path, false, on_chunk, cancelled);
    }
    if url.starts_with("http://") || url.starts_with("https://") {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(15))
            .timeout_read(Duration::from_secs(30))
            .build();
        let response = agent.get(url).call().map_err(|error| match error {
            ureq::Error::Status(status, _) => OcrError::HttpStatus {
                url: url.to_string(),
                status,
            },
            ureq::Error::Transport(transport) => OcrError::Network {
                url: url.to_string(),
                message: transport.to_string(),
            },
        })?;
        return copy_stream_to_part(
            response.into_reader(),
            dest,
            url,
            true,
            on_chunk,
            cancelled,
        );
    }
    Err(OcrError::Config(format!(
        "unsupported OCR download URL '{url}' (expected http://, https:// or file://)"
    )))
}

fn copy_stream_to_part(
    mut reader: impl Read,
    dest: &Path,
    source: &str,
    source_is_network: bool,
    on_chunk: &mut dyn FnMut(u64),
    cancelled: &dyn Fn() -> bool,
) -> Result<(u64, String), OcrError> {
    let mut file = File::create(dest).map_err(|error| OcrError::Io {
        path: dest.to_path_buf(),
        message: error.to_string(),
    })?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; READ_CHUNK_SIZE];
    let mut total = 0_u64;

    loop {
        if cancelled() {
            let _ = fs::remove_file(dest);
            return Err(OcrError::Cancelled(source.to_string()));
        }
        let read = match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) => {
                let _ = fs::remove_file(dest);
                return Err(if source_is_network {
                    OcrError::Network {
                        url: source.to_string(),
                        message: error.to_string(),
                    }
                } else {
                    OcrError::Io {
                        path: PathBuf::from(source),
                        message: error.to_string(),
                    }
                });
            }
        };
        hasher.update(&buffer[..read]);
        file.write_all(&buffer[..read]).map_err(|error| {
            let _ = fs::remove_file(dest);
            OcrError::Io {
                path: dest.to_path_buf(),
                message: error.to_string(),
            }
        })?;
        total = total.saturating_add(read as u64);
        on_chunk(read as u64);
    }

    file.sync_all().map_err(|error| OcrError::Io {
        path: dest.to_path_buf(),
        message: error.to_string(),
    })?;
    let digest = hasher.finalize();
    let mut actual_sha = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut actual_sha, "{byte:02x}");
    }
    Ok((total, actual_sha))
}

#[cfg(test)]
fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ocr::{
        OcrModelFile, OcrPipelineSpec, OcrPlanStatus, OcrRecognizerSpec, OcrRegistry,
        determine_plan_status, plan_directory,
    };
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread::{self, JoinHandle};

    static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "peji-ocr-download-test-{}-{id}-{label}",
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

    fn spawn_http_server(
        status_line: &'static str,
        body: Vec<u8>,
        requests: usize,
    ) -> (String, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind test HTTP server");
        let address = listener.local_addr().expect("local addr");
        let handle = thread::spawn(move || {
            for _ in 0..requests {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let mut request = [0_u8; 1024];
                let _ = stream.read(&mut request);
                let header = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&body);
                let _ = stream.flush();
            }
        });
        (format!("http://{address}/model.bin"), handle)
    }

    fn plan_for(url: String, content: &[u8], sha256: String) -> OcrPlan {
        OcrPlan {
            id: "test-plan".to_string(),
            name: "Test Plan".to_string(),
            languages: vec!["en".to_string()],
            files: vec![OcrModelFile {
                file_name: "model.bin".to_string(),
                url,
                sha256,
                size_bytes: content.len() as u64,
            }],
            pipeline: OcrPipelineSpec::ppocr_default(
                "model.bin",
                vec![OcrRecognizerSpec::ppocr_default("model.bin", "model.bin")],
            ),
            unavailable_reason: None,
        }
    }

    #[test]
    fn download_reports_progress_verifies_sha_and_marks_ready() {
        let root = TempDir::new("success");
        let content: Vec<u8> = (0..64 * 1024).map(|value| (value % 251) as u8).collect();
        let (url, handle) = spawn_http_server("200 OK", content.clone(), 1);
        let plan = plan_for(url, &content, sha256_hex(&content));

        let mut updates = Vec::new();
        download_and_install_plan(&root.path, &plan, &mut |progress| updates.push(progress))
            .expect("download should succeed");
        handle.join().expect("test server thread");

        assert!(updates.len() > 1, "expected incremental progress updates");
        assert!(
            updates
                .windows(2)
                .all(|pair| pair[0].downloaded_bytes <= pair[1].downloaded_bytes)
        );
        let last = updates.last().copied().expect("progress update");
        assert_eq!(last.downloaded_bytes, content.len() as u64);
        assert_eq!(last.total_bytes, content.len() as u64);
        assert!((last.fraction() - 1.0).abs() < 1e-6);

        let dir = plan_directory(&root.path, &plan);
        assert_eq!(std::fs::read(dir.join("model.bin")).unwrap(), content);
        assert!(!dir.join("model.bin.part").exists());
        assert_eq!(
            determine_plan_status(&root.path, &plan),
            OcrPlanStatus::Ready
        );
    }

    #[test]
    fn checksum_mismatch_rejects_ready_and_leaves_no_partial_files() {
        let root = TempDir::new("checksum-mismatch");
        let content = b"not the expected model bytes".to_vec();
        let (url, handle) = spawn_http_server("200 OK", content.clone(), 1);
        let plan = plan_for(url, &content, "0".repeat(64));

        let error = download_and_install_plan(&root.path, &plan, &mut |_| {})
            .expect_err("wrong checksum must fail");
        handle.join().expect("test server thread");
        assert!(matches!(error, OcrError::ChecksumMismatch { .. }));
        assert!(error.to_string().contains("checksum mismatch"));

        let dir = plan_directory(&root.path, &plan);
        assert!(!dir.join("model.bin").exists());
        assert!(!dir.join("model.bin.part").exists());
        assert_eq!(
            determine_plan_status(&root.path, &plan),
            OcrPlanStatus::ChecksumFailed
        );
    }

    #[test]
    fn http_failure_reports_error_and_leaves_no_partial_files() {
        let root = TempDir::new("http-404");
        let content = b"missing".to_vec();
        let (url, handle) = spawn_http_server("404 Not Found", content.clone(), 1);
        let plan = plan_for(url, &content, sha256_hex(&content));

        let error = download_and_install_plan(&root.path, &plan, &mut |_| {})
            .expect_err("HTTP 404 must fail");
        handle.join().expect("test server thread");
        assert!(matches!(error, OcrError::HttpStatus { status: 404, .. }));

        let dir = plan_directory(&root.path, &plan);
        assert!(!dir.join("model.bin").exists());
        assert!(!dir.join("model.bin.part").exists());
        assert_eq!(
            determine_plan_status(&root.path, &plan),
            OcrPlanStatus::NotDownloaded
        );
    }

    #[test]
    fn local_file_url_download_works_with_progress_and_checksum() {
        let root = TempDir::new("file-url");
        let content = b"local model fixture bytes".to_vec();
        let source = root.path.join("source.bin");
        std::fs::write(&source, &content).expect("write local source");
        let url = format!("file://{}", source.display());
        let plan = plan_for(url, &content, sha256_hex(&content));

        let mut updates = Vec::new();
        download_and_install_plan(&root.path, &plan, &mut |progress| updates.push(progress))
            .expect("file URL download should succeed");
        assert_eq!(
            updates.last().unwrap().downloaded_bytes,
            content.len() as u64
        );
        let dir = plan_directory(&root.path, &plan);
        assert_eq!(std::fs::read(dir.join("model.bin")).unwrap(), content);
        assert_eq!(
            determine_plan_status(&root.path, &plan),
            OcrPlanStatus::Ready
        );

        let registry = OcrRegistry::from_plans(vec![plan]).expect("valid test registry");
        assert_eq!(registry.plans().len(), 1);
    }
}
