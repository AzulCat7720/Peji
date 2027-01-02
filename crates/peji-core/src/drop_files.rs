//! Pure drag-and-drop path resolution: pick the first supported file or the
//! first supported image inside a dropped directory.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use crate::playlist::{Playlist, is_tier1_path};

/// Result of resolving one or more dropped paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DroppedOpen {
    pub path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DropError {
    NoPaths,
    NotFound(PathBuf),
    DirectoryUnreadable(PathBuf),
    UnsupportedFile(PathBuf),
    NoSupportedImage(PathBuf),
}

impl fmt::Display for DropError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoPaths => write!(f, "没有可打开的文件"),
            Self::NotFound(path) => write!(f, "路径不存在：{}", path.display()),
            Self::DirectoryUnreadable(path) => {
                write!(f, "无法读取文件夹：{}", path.display())
            }
            Self::UnsupportedFile(path) => {
                write!(f, "不支持的文件类型：{}", display_name(path))
            }
            Self::NoSupportedImage(path) => {
                write!(f, "文件夹中没有支持的图片：{}", path.display())
            }
        }
    }
}

impl std::error::Error for DropError {}

fn display_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// Resolve dropped paths. When several files are dropped only the first path
/// is considered. A supported file opens directly; a directory resolves to its
/// naturally sorted first Tier 1 image.
pub fn resolve_dropped_paths(paths: &[PathBuf]) -> Result<DroppedOpen, DropError> {
    let first = paths.first().ok_or(DropError::NoPaths)?;
    let metadata = fs::metadata(first).map_err(|_| DropError::NotFound(first.clone()))?;
    if metadata.is_dir() {
        let entries = fs::read_dir(first).map_err(|_| DropError::DirectoryUnreadable(first.clone()))?;
        let files = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.is_file());
        let playlist = Playlist::new(files, None);
        let path = playlist
            .current_path()
            .ok_or_else(|| DropError::NoSupportedImage(first.clone()))?
            .to_path_buf();
        Ok(DroppedOpen { path })
    } else if metadata.is_file() {
        if is_tier1_path(first) {
            Ok(DroppedOpen {
                path: first.clone(),
            })
        } else {
            Err(DropError::UnsupportedFile(first.clone()))
        }
    } else {
        Err(DropError::NotFound(first.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_ID: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "peji-drop-test-{}-{id}-{label}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }

        fn file(&self, name: &str) -> PathBuf {
            let path = self.path.join(name);
            fs::write(&path, b"x").expect("write fixture");
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn supported_file_opens_and_unsupported_file_is_rejected() {
        let dir = TempDir::new("file");
        let png = dir.file("photo.PNG");
        let txt = dir.file("notes.txt");
        assert_eq!(
            resolve_dropped_paths(std::slice::from_ref(&png)),
            Ok(DroppedOpen { path: png.clone() })
        );
        let error = resolve_dropped_paths(std::slice::from_ref(&txt)).unwrap_err();
        assert!(matches!(error, DropError::UnsupportedFile(_)));
        assert!(error.to_string().contains("notes.txt"), "error: {error}");
    }

    #[test]
    fn multiple_files_use_only_the_first_dropped_path() {
        let dir = TempDir::new("multi");
        let first = dir.file("b.svg");
        let second = dir.file("a.png");
        let resolved = resolve_dropped_paths(&[first.clone(), second]).expect("resolve first");
        assert_eq!(resolved.path, first);
    }

    #[test]
    fn dropped_directory_picks_naturally_sorted_first_supported_image() {
        let dir = TempDir::new("folder");
        dir.file("ignore.txt");
        dir.file("img10.png");
        let first = dir.file("img2.svg");
        dir.file("img3.jpg");
        let resolved =
            resolve_dropped_paths(std::slice::from_ref(&dir.path)).expect("resolve directory");
        assert_eq!(resolved.path, first);
    }

    #[test]
    fn directory_without_supported_images_reports_clear_error() {
        let dir = TempDir::new("empty-folder");
        dir.file("readme.md");
        let error = resolve_dropped_paths(std::slice::from_ref(&dir.path)).unwrap_err();
        assert!(matches!(error, DropError::NoSupportedImage(_)));
        assert!(error.to_string().contains("没有支持的图片"), "error: {error}");
        assert_eq!(resolve_dropped_paths(&[]), Err(DropError::NoPaths));
    }
}
