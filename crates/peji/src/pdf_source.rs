//! PDF loading and page rasterization backed by the external PDFium library.
//!
//! PDFium is discovered at runtime through [`ToolResolver`] (next to the
//! executable, then system search paths). The library is never bundled in the
//! repository and loading never panics: missing libraries, encrypted files and
//! corrupt files all return friendly [`PdfError`] values.
//!
//! Rendering follows the same strategy as SVG: parse/open on a worker thread,
//! rasterize at the zoomed target resolution with the shared pixel budget in
//! [`crate::render_plan`], and re-render asynchronously after zoom debounce.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use core_types::{DocSize, TextSpan};
use pdfium_render::prelude::{
    PdfDocument, PdfRenderConfig, Pdfium, PdfiumError, PdfiumInternalError, Pixels,
};
use peji_core::pdf_char_to_text_span;

use crate::image_source::DecodedImage;
use crate::platform;
use crate::render_plan::plan_render;
use crate::tool_resolver::{ToolResolver, missing_pdfium_message};

/// Default initial rasterization scale: one device pixel per PDF point.
pub const INITIAL_PDF_SCALE: f64 = 1.0;

static PDFIUM_ENGINE: OnceLock<Pdfium> = OnceLock::new();
static PDFIUM_ENGINE_LOCK: Mutex<()> = Mutex::new(());

/// Returns `true` for `.pdf` paths, ignoring ASCII case.
pub fn is_pdf_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("pdf"))
}

/// An opened PDF document with cached page sizes in PDF points (`DocSpace` units).
pub struct PdfSource {
    document: PdfDocument<'static>,
    page_sizes: Vec<DocSize>,
}

impl PdfSource {
    /// Total number of pages (always at least 1 for a successfully opened PDF).
    pub fn page_count(&self) -> usize {
        self.page_sizes.len()
    }
}

/// A rasterized PDF page in unmultiplied RGBA8, row-major from top to bottom.
pub struct PdfRender {
    pub image: DecodedImage,
    /// Logical size of the rendered page in PDF points.
    pub size: DocSize,
    /// Friendly message when the request had to be clamped to the safety cap.
    pub notice: Option<String>,
}

/// Human-readable PDF failures that can be shown directly in the UI.
#[derive(Debug)]
pub enum PdfError {
    NotFound(PathBuf),
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    Empty(PathBuf),
    Invalid {
        path: Option<PathBuf>,
        reason: String,
    },
    MissingLibrary {
        message: String,
    },
    LibraryLoad {
        path: PathBuf,
        reason: String,
    },
    Encrypted(PathBuf),
    Render {
        reason: String,
    },
}

impl std::fmt::Display for PdfError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(path) => write!(f, "PDF file not found: {}", path.display()),
            Self::Io { path, source } => {
                write!(f, "Unable to read PDF '{}': {source}", path.display())
            }
            Self::Empty(path) => write!(f, "PDF file '{}' is empty", path.display()),
            Self::Invalid {
                path: Some(path),
                reason,
            } => write!(
                f,
                "Unable to open PDF '{}': not a valid PDF ({reason})",
                path.display()
            ),
            Self::Invalid { path: None, reason } => {
                write!(f, "Unable to open PDF: not a valid PDF ({reason})")
            }
            Self::MissingLibrary { message } => write!(f, "{message}"),
            Self::LibraryLoad { path, reason } => write!(
                f,
                "Unable to load the PDFium library found at '{}': {reason}",
                path.display()
            ),
            Self::Encrypted(path) => write!(
                f,
                "PDF '{}' is encrypted or password-protected; password input is not supported yet.",
                path.display()
            ),
            Self::Render { reason } => write!(f, "Unable to render PDF: {reason}"),
        }
    }
}

impl std::error::Error for PdfError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// Read, validate, and open a PDF document, then rasterize its first page.
pub fn load_pdf_document(
    path: &Path,
    initial_scale: f64,
) -> Result<(Arc<PdfSource>, PdfRender), PdfError> {
    let source = load_pdf_source(path)?;
    let render = render_pdf_page(&source, 1, initial_scale)?;
    Ok((source, render))
}

/// Open a PDF and render a first-page thumbnail bounded by `max_size` px.
pub fn render_pdf_thumbnail(path: &Path, max_size: u32) -> Result<DecodedImage, PdfError> {
    if max_size == 0 {
        return Err(PdfError::Render {
            reason: "invalid thumbnail size 0".to_string(),
        });
    }
    let source = load_pdf_source(path)?;
    let size = source.page_sizes.first().copied().ok_or_else(|| PdfError::Render {
        reason: "PDF has no pages".to_string(),
    })?;
    let scale = f64::from(max_size) / size.width.max(size.height);
    let render = render_pdf_page(&source, 1, scale.max(0.01))?;
    Ok(render.image)
}

/// Read and open a PDF document without rasterizing a page.
pub(crate) fn load_pdf_source(path: &Path) -> Result<Arc<PdfSource>, PdfError> {
    let path_buf = path.to_path_buf();
    let data = match std::fs::read(path) {
        Ok(data) => data,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => {
            return Err(PdfError::NotFound(path_buf));
        }
        Err(source) => {
            return Err(PdfError::Io {
                path: path_buf,
                source,
            });
        }
    };
    validate_pdf_bytes(&path_buf, &data)?;

    let engine = pdfium_engine()?;
    let document = engine
        .load_pdf_from_byte_vec(data, None)
        .map_err(|error| classify_pdfium_load_error(&path_buf, error))?;

    let page_count = document.pages().len();
    if page_count <= 0 {
        return Err(PdfError::Invalid {
            path: Some(path_buf),
            reason: "PDF contains no pages".to_string(),
        });
    }

    let mut page_sizes = Vec::with_capacity(page_count as usize);
    for index in 0..page_count {
        let rect = document.pages().page_size(index).map_err(|error| {
            PdfError::Render {
                reason: format!("unable to read page {}: {error}", index + 1),
            }
        })?;
        let width = f64::from(rect.width().value.abs());
        let height = f64::from(rect.height().value.abs());
        if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
            return Err(PdfError::Invalid {
                path: Some(path_buf),
                reason: format!("page {} has an invalid size", index + 1),
            });
        }
        page_sizes.push(DocSize::new(width, height));
    }

    Ok(Arc::new(PdfSource {
        document,
        page_sizes,
    }))
}

/// Cheap structural pre-validation so empty/disguised/truncated files fail with
/// clear errors before touching PDFium (and without requiring the library).
pub(crate) fn validate_pdf_bytes(path: &Path, data: &[u8]) -> Result<(), PdfError> {
    if data.is_empty() {
        return Err(PdfError::Empty(path.to_path_buf()));
    }
    let header_window = &data[..data.len().min(1024)];
    if !header_window.windows(5).any(|chunk| chunk == b"%PDF-") {
        return Err(PdfError::Invalid {
            path: Some(path.to_path_buf()),
            reason: "missing %PDF- header".to_string(),
        });
    }
    if !data.windows(5).any(|chunk| chunk == b"%%EOF") {
        return Err(PdfError::Invalid {
            path: Some(path.to_path_buf()),
            reason: "missing %%EOF marker (file may be truncated)".to_string(),
        });
    }
    Ok(())
}

/// Map PDFium load errors into user-facing categories.
pub(crate) fn classify_pdfium_load_error(path: &Path, error: PdfiumError) -> PdfError {
    match error {
        PdfiumError::PdfiumLibraryInternalError(PdfiumInternalError::PasswordError)
        | PdfiumError::PdfiumLibraryInternalError(PdfiumInternalError::SecurityError) => {
            PdfError::Encrypted(path.to_path_buf())
        }
        PdfiumError::PdfiumLibraryInternalError(PdfiumInternalError::FormatError)
        | PdfiumError::PdfiumLibraryInternalError(PdfiumInternalError::FileError)
        | PdfiumError::PdfiumLibraryInternalError(PdfiumInternalError::PageError) => {
            PdfError::Invalid {
                path: Some(path.to_path_buf()),
                reason: "file is corrupt or not a valid PDF".to_string(),
            }
        }
        other => PdfError::Invalid {
            path: Some(path.to_path_buf()),
            reason: format!("PDFium could not open the file ({other})"),
        },
    }
}

/// Rasterize one 1-based page at `desired_scale` pixels per PDF point.
pub fn render_pdf_page(
    source: &PdfSource,
    page_number: usize,
    desired_scale: f64,
) -> Result<PdfRender, PdfError> {
    let page_index = page_number
        .checked_sub(1)
        .ok_or_else(|| PdfError::Render {
            reason: "page numbers are 1-based".to_string(),
        })?;
    let size = source
        .page_sizes
        .get(page_index)
        .copied()
        .ok_or_else(|| PdfError::Render {
            reason: format!("page {page_number} is out of range"),
        })?;

    let plan = plan_render(size, desired_scale).map_err(|error| PdfError::Render {
        reason: error.to_string(),
    })?;

    let page = source
        .document
        .pages()
        .get(page_index as i32)
        .map_err(|error| PdfError::Render {
            reason: format!("unable to load page {page_number}: {error}"),
        })?;
    let width = i32::try_from(plan.width).map_err(|_| PdfError::Render {
        reason: format!("page width {} exceeds the PDFium bitmap limit", plan.width),
    })?;
    let height = i32::try_from(plan.height).map_err(|_| PdfError::Render {
        reason: format!("page height {} exceeds the PDFium bitmap limit", plan.height),
    })?;
    let config = PdfRenderConfig::new().set_target_size(width as Pixels, height as Pixels);
    let bitmap = page
        .render_with_config(&config)
        .map_err(|error| PdfError::Render {
            reason: format!("page {page_number} could not be rasterized ({error})"),
        })?;

    let bitmap_width = u32::try_from(bitmap.width()).map_err(|_| PdfError::Render {
        reason: "PDFium returned an invalid bitmap width".to_string(),
    })?;
    let bitmap_height = u32::try_from(bitmap.height()).map_err(|_| PdfError::Render {
        reason: "PDFium returned an invalid bitmap height".to_string(),
    })?;
    let rgba = bitmap.as_rgba_bytes();
    let expected_len = (bitmap_width as usize)
        .checked_mul(bitmap_height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| PdfError::Render {
            reason: "PDF bitmap dimensions overflowed".to_string(),
        })?;
    if rgba.len() != expected_len {
        return Err(PdfError::Render {
            reason: format!(
                "PDFium returned {} bytes for a {bitmap_width} x {bitmap_height} bitmap",
                rgba.len()
            ),
        });
    }

    Ok(PdfRender {
        image: DecodedImage {
            width: bitmap_width,
            height: bitmap_height,
            rgba,
        },
        size,
        notice: plan.notice("PDF"),
    })
}

/// Extract the page's selectable text as character [`TextSpan`]s in `DocSpace`.
///
/// PDFium char boxes use bottom-left-origin page coordinates; conversion to
/// Peji's top-left `DocSpace` is performed by `peji-core`. Whitespace glyphs
/// are skipped because reading-order text assembly infers spaces/newlines from
/// geometry (and avoids inserting spaces between CJK characters).
pub fn extract_pdf_page_text(
    source: &PdfSource,
    page_number: usize,
) -> Result<Vec<TextSpan>, PdfError> {
    let page_index = page_number
        .checked_sub(1)
        .ok_or_else(|| PdfError::Render {
            reason: "page numbers are 1-based".to_string(),
        })?;
    let size = source
        .page_sizes
        .get(page_index)
        .copied()
        .ok_or_else(|| PdfError::Render {
            reason: format!("page {page_number} is out of range"),
        })?;

    let page = source
        .document
        .pages()
        .get(page_index as i32)
        .map_err(|error| PdfError::Render {
            reason: format!("unable to load page {page_number}: {error}"),
        })?;
    let text = page.text().map_err(|error| PdfError::Render {
        reason: format!("unable to read text on page {page_number}: {error}"),
    })?;

    let mut spans = Vec::with_capacity(text.len().max(0) as usize);
    for ch in text.chars().iter() {
        let Some(c) = ch.unicode_char() else {
            continue;
        };
        if c == '\0' || c == '\u{feff}' || c.is_whitespace() {
            continue;
        }
        let bounds = match ch.tight_bounds().or_else(|_| ch.loose_bounds()) {
            Ok(bounds) => bounds,
            Err(_) => continue,
        };
        if let Some(span) = pdf_char_to_text_span(
            c,
            f64::from(bounds.left().value),
            f64::from(bounds.bottom().value),
            f64::from(bounds.right().value),
            f64::from(bounds.top().value),
            size.height,
        ) {
            spans.push(span);
        }
    }
    Ok(spans)
}

/// Bind to the resolved PDFium library once and keep a process-wide engine.
fn pdfium_engine() -> Result<&'static Pdfium, PdfError> {
    if let Some(engine) = PDFIUM_ENGINE.get() {
        return Ok(engine);
    }

    let _guard = PDFIUM_ENGINE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(engine) = PDFIUM_ENGINE.get() {
        return Ok(engine);
    }

    let resolver = ToolResolver::for_pdfium();
    let file_name = platform::PDFIUM_LIBRARY_FILENAME;
    let Some(path) = resolver.resolve(file_name) else {
        return Err(PdfError::MissingLibrary {
            message: missing_pdfium_message(&resolver),
        });
    };
    let bindings = match Pdfium::bind_to_library(&path) {
        Ok(bindings) => bindings,
        Err(error) => {
            return Err(PdfError::LibraryLoad {
                path,
                reason: error.to_string(),
            });
        }
    };
    let engine = Pdfium::new(bindings);
    let _ = PDFIUM_ENGINE.set(engine);
    PDFIUM_ENGINE.get().ok_or_else(|| PdfError::LibraryLoad {
        path: PathBuf::new(),
        reason: "PDFium engine initialization failed".to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

    struct TempPdf {
        path: PathBuf,
    }

    impl TempPdf {
        fn new(extension: &str, bytes: &[u8]) -> Self {
            let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "peji-pdf-test-{}-{id}.{extension}",
                std::process::id()
            ));
            std::fs::write(&path, bytes).expect("write PDF fixture");
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempPdf {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    #[test]
    fn detects_pdf_extension_case_insensitively() {
        assert!(is_pdf_path(Path::new("a.pdf")));
        assert!(is_pdf_path(Path::new("A.PDF")));
        assert!(!is_pdf_path(Path::new("a.svg")));
        assert!(!is_pdf_path(Path::new("pdf")));
    }

    #[test]
    fn empty_corrupt_and_disguised_pdf_files_report_friendly_errors_without_pdfium() {
        let empty = TempPdf::new("pdf", b"");
        let error = load_pdf_document(empty.path(), 1.0)
            .err()
            .expect("empty PDF should fail");
        assert!(matches!(error, PdfError::Empty(_)));
        assert!(error.to_string().contains("empty"));

        let fake_png = TempPdf::new("pdf", b"\x89PNG\r\n\x1a\nnot a pdf");
        let error = load_pdf_document(fake_png.path(), 1.0)
            .err()
            .expect("disguised PDF should fail");
        assert!(matches!(error, PdfError::Invalid { .. }));
        assert!(error.to_string().contains("not a valid PDF"));

        let truncated = TempPdf::new("pdf", b"%PDF-1.7\n1 0 obj\n<< /Type /Catalog >>");
        let error = load_pdf_document(truncated.path(), 1.0)
            .err()
            .expect("truncated PDF should fail");
        assert!(matches!(error, PdfError::Invalid { .. }));
        assert!(error.to_string().contains("not a valid PDF"));
        assert!(error.to_string().contains("%%EOF"));
    }

    #[test]
    fn password_error_is_reported_as_encrypted_pdf() {
        let error = classify_pdfium_load_error(
            Path::new("secret.pdf"),
            PdfiumError::PdfiumLibraryInternalError(PdfiumInternalError::PasswordError),
        );
        assert!(matches!(error, PdfError::Encrypted(_)));
        let message = error.to_string();
        assert!(message.contains("encrypted"));
        assert!(message.contains("password"));
    }
}
