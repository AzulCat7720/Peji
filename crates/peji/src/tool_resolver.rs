//! Resolves external tool dynamic libraries in a deterministic order.
//!
//! PDFium is an external runtime dependency and is never bundled in the
//! repository. Probing order: next to the running executable, then platform
//! system library / PATH directories, then a friendly actionable error.

use std::path::{Path, PathBuf};

use crate::platform;

/// PDFium build expected by `pdfium-render`'s `pdfium_latest` bindings.
pub const PDFIUM_BUILD: &str = "8179";

/// Official prebuilt PDFium binaries source recommended in error messages/docs.
pub const PDFIUM_DOWNLOAD_URL: &str = "https://github.com/bblanchon/pdfium-binaries/releases";

/// Search plan for one external library file name.
#[derive(Debug, Clone)]
pub(crate) struct ToolResolver {
    executable_dir: Option<PathBuf>,
    system_dirs: Vec<PathBuf>,
}

impl ToolResolver {
    /// Build the runtime resolver for PDFium on the current platform.
    pub(crate) fn for_pdfium() -> Self {
        let executable_dir = std::env::current_exe()
            .ok()
            .and_then(|path| path.parent().map(Path::to_path_buf));
        Self::with_paths(executable_dir, platform::pdfium_system_search_dirs())
    }

    pub(crate) fn with_paths(executable_dir: Option<PathBuf>, system_dirs: Vec<PathBuf>) -> Self {
        Self {
            executable_dir,
            system_dirs,
        }
    }

    /// Probe the executable directory first, then each system directory.
    pub(crate) fn resolve(&self, file_name: &str) -> Option<PathBuf> {
        self.candidates(file_name)
            .into_iter()
            .find(|candidate| candidate.is_file())
    }

    /// Ordered candidate paths considered for `file_name`.
    pub(crate) fn candidates(&self, file_name: &str) -> Vec<PathBuf> {
        let mut candidates = Vec::new();
        if let Some(dir) = &self.executable_dir {
            candidates.push(dir.join(file_name));
        }
        candidates.extend(
            self.system_dirs
                .iter()
                .map(|dir| dir.join(file_name)),
        );
        candidates
    }

    pub(crate) fn executable_dir(&self) -> Option<&Path> {
        self.executable_dir.as_deref()
    }
}

/// Friendly message shown when the PDFium dynamic library cannot be found.
pub(crate) fn missing_pdfium_message(resolver: &ToolResolver) -> String {
    let file_name = platform::PDFIUM_LIBRARY_FILENAME;
    let executable_target = match resolver.executable_dir() {
        Some(dir) => format!("next to the executable ({})", dir.join(file_name).display()),
        None => format!("next to the executable (as {file_name})"),
    };
    format!(
        "PDF viewing requires the external PDFium library ({file_name}), but it was not found {executable_target} or in system library paths.\n\
         Download PDFium build {PDFIUM_BUILD} from {PDFIUM_DOWNLOAD_URL} and place {file_name} next to the peji executable (or install it in a system library directory / PATH), then restart Peji."
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "peji-resolver-test-{}-{id}-{label}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn probes_executable_dir_then_system_dirs_in_order() {
        let root = TempDir::new("order");
        let exe_dir = root.path().join("exe");
        let sys_first = root.path().join("sys-first");
        let sys_second = root.path().join("sys-second");
        for dir in [&exe_dir, &sys_first, &sys_second] {
            std::fs::create_dir_all(dir).expect("create search dir");
        }
        let file_name = platform::PDFIUM_LIBRARY_FILENAME;

        let resolver = ToolResolver::with_paths(
            Some(exe_dir.clone()),
            vec![sys_first.clone(), sys_second.clone()],
        );

        std::fs::write(exe_dir.join(file_name), b"fake").expect("write exe dir library");
        std::fs::write(sys_first.join(file_name), b"fake").expect("write first system library");
        std::fs::write(sys_second.join(file_name), b"fake").expect("write second system library");
        assert_eq!(resolver.resolve(file_name), Some(exe_dir.join(file_name)));

        std::fs::remove_file(exe_dir.join(file_name)).expect("remove exe dir library");
        assert_eq!(
            resolver.resolve(file_name),
            Some(sys_first.join(file_name))
        );

        std::fs::remove_file(sys_first.join(file_name)).expect("remove first system library");
        assert_eq!(
            resolver.resolve(file_name),
            Some(sys_second.join(file_name))
        );

        std::fs::remove_file(sys_second.join(file_name)).expect("remove second system library");
        assert_eq!(resolver.resolve(file_name), None);
    }

    #[test]
    fn ignores_directories_named_like_the_library() {
        let root = TempDir::new("dir-conflict");
        let exe_dir = root.path().join("exe");
        let file_name = platform::PDFIUM_LIBRARY_FILENAME;
        std::fs::create_dir_all(exe_dir.join(file_name)).expect("create conflicting directory");

        let resolver = ToolResolver::with_paths(Some(exe_dir), Vec::new());
        assert_eq!(resolver.resolve(file_name), None);
    }

    #[test]
    fn missing_library_message_explains_download_and_placement() {
        let root = TempDir::new("missing-message");
        let resolver = ToolResolver::with_paths(Some(root.path().to_path_buf()), Vec::new());
        let message = missing_pdfium_message(&resolver);

        assert!(message.contains(platform::PDFIUM_LIBRARY_FILENAME));
        assert!(message.contains(PDFIUM_BUILD));
        assert!(message.contains(PDFIUM_DOWNLOAD_URL));
        assert!(message.contains("next to"));
        assert!(message.contains("restart"));
    }
}
