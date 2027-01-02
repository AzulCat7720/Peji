//! Static SVG/SVGZ loading and rasterization backed by `resvg`/`usvg`.
//!
//! Design notes:
//!
//! * **Background work.** Parsing happens on the loader worker thread and the
//!   resulting [`SvgDocument`] is kept behind an `Arc`. Its parsed `usvg::Tree`
//!   can be moved to another worker thread for high-resolution re-rendering
//!   without blocking the UI.
//! * **Resolution strategy.** [`plan_render`] converts a target scale
//!   (device pixels per `DocSpace` unit) into concrete raster dimensions. The
//!   UI re-renders upward at the zoomed resolution after zoom input settles
//!   (debounced), so zoomed vector edges stay sharp instead of magnifying a
//!   low-resolution bitmap. See `PejiApp::update_svg_rerender` in `main.rs`.
//! * **Memory guard.** Rasterization is clamped to
//!   [`MAX_SVG_RENDER_PIXELS`] pixels and [`MAX_SVG_DIMENSION`] pixels per side.
//!   When clamping occurs the render still succeeds and carries a friendly
//!   notice, rather than trying to allocate an unbounded pixmap.
//! * **Fonts.** `usvg` text is resolved through `fontdb`. We inject the system
//!   CJK font already discovered by `platform/` instead of bundling a font
//!   file or scanning every system font.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use core_types::{DocSize, TextSpan};
use resvg::tiny_skia;
use resvg::usvg;

use crate::image_source::DecodedImage;
use crate::platform::{self, SystemFont};
use crate::render_plan::{RenderPlan, plan_render};
use crate::svg_text::{SvgTextLayer, extract_svg_text};

/// Default initial rasterization scale: one device pixel per `DocSpace` unit.
pub const INITIAL_SVG_SCALE: f64 = 1.0;

/// Returns `true` for `.svg`/`.svgz` paths, ignoring ASCII case.
pub fn is_svg_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("svg") || extension.eq_ignore_ascii_case("svgz")
        })
}

/// A parsed SVG document whose rasterization can be requested at any scale.
pub struct SvgDocument {
    tree: Arc<usvg::Tree>,
    size: DocSize,
    text_layer: SvgTextLayer,
}

impl SvgDocument {
    /// Logical document size in `DocSpace` (the SVG viewport size in px at 96 DPI).
    pub fn size(&self) -> DocSize {
        self.size
    }

    /// Selectable text spans extracted from the parsed layout in `DocSpace`.
    pub fn text_spans(&self) -> &[TextSpan] {
        &self.text_layer.spans
    }

    /// Whether the SVG contains any `<text>` element at all.
    pub fn has_text_nodes(&self) -> bool {
        self.text_layer.has_text_nodes
    }

    /// Whether some text was skipped because it is not reliably selectable.
    pub fn has_unselectable_text(&self) -> bool {
        self.text_layer.has_unselectable_text
    }
}

/// A rasterized SVG frame in unmultiplied RGBA8, row-major from top to bottom.
pub struct SvgRender {
    pub image: DecodedImage,
    /// Friendly message when the request had to be clamped to the safety cap.
    pub notice: Option<String>,
}

/// Human-readable SVG failures that can be shown directly in the UI.
#[derive(Debug)]
pub enum SvgError {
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
    Render {
        reason: String,
    },
}

impl SvgError {
    fn with_path(self, path: &Path) -> Self {
        match self {
            Self::Invalid { reason, .. } => Self::Invalid {
                path: Some(path.to_path_buf()),
                reason,
            },
            other => other,
        }
    }
}

impl std::fmt::Display for SvgError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(path) => write!(f, "SVG file not found: {}", path.display()),
            Self::Io { path, source } => {
                write!(f, "Unable to read SVG '{}': {source}", path.display())
            }
            Self::Empty(path) => write!(f, "SVG file '{}' is empty", path.display()),
            Self::Invalid {
                path: Some(path),
                reason,
            } => write!(
                f,
                "Unable to open SVG '{}': not a valid SVG ({reason})",
                path.display()
            ),
            Self::Invalid { path: None, reason } => {
                write!(f, "Unable to open SVG: not a valid SVG ({reason})")
            }
            Self::Render { reason } => write!(f, "Unable to render SVG: {reason}"),
        }
    }
}

impl std::error::Error for SvgError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// Convert a desired pixels-per-doc-unit scale into a bounded SVG pixel size.
pub fn plan_svg_render(doc_size: DocSize, desired_scale: f64) -> Result<RenderPlan, SvgError> {
    plan_render(doc_size, desired_scale).map_err(|error| match error {
        crate::render_plan::RenderPlanError::InvalidSize { width, height } => SvgError::Invalid {
            path: None,
            reason: format!("invalid SVG size {width} x {height}"),
        },
        crate::render_plan::RenderPlanError::SizeTooLarge => SvgError::Invalid {
            path: None,
            reason: "SVG size is too large".to_string(),
        },
        crate::render_plan::RenderPlanError::InvalidScale(scale) => SvgError::Render {
            reason: format!("invalid render scale {scale}"),
        },
    })
}

/// Read, decompress (SVGZ) and parse an SVG file, then rasterize its initial frame.
pub fn load_svg_document(
    path: &Path,
    initial_scale: f64,
) -> Result<(Arc<SvgDocument>, SvgRender), SvgError> {
    let path_buf = path.to_path_buf();
    let data = match std::fs::read(path) {
        Ok(data) => data,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => {
            return Err(SvgError::NotFound(path_buf));
        }
        Err(source) => {
            return Err(SvgError::Io {
                path: path_buf,
                source,
            });
        }
    };
    if data.is_empty() {
        return Err(SvgError::Empty(path_buf));
    }

    let resources_dir = std::fs::canonicalize(path)
        .ok()
        .and_then(|canonical| canonical.parent().map(Path::to_path_buf))
        .or_else(|| {
            path.parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .map(Path::to_path_buf)
        });

    let tree =
        parse_svg_data(&data, resources_dir.as_deref()).map_err(|error| error.with_path(path))?;
    let size = DocSize::new(
        f64::from(tree.size().width()),
        f64::from(tree.size().height()),
    );
    let text_layer = extract_svg_text(&tree);
    let document = Arc::new(SvgDocument {
        tree: Arc::new(tree),
        size,
        text_layer,
    });
    let render = render_svg_document(&document, initial_scale)?;
    Ok((document, render))
}

/// Parse SVG or gzip-compressed SVGZ bytes into a `usvg` tree.
fn parse_svg_data(data: &[u8], resources_dir: Option<&Path>) -> Result<usvg::Tree, SvgError> {
    if data.is_empty() {
        return Err(SvgError::Invalid {
            path: None,
            reason: "file is empty".to_string(),
        });
    }

    let (font_resolver, default_family) = build_font_resolver();
    let mut options = usvg::Options {
        resources_dir: resources_dir.map(Path::to_path_buf),
        ..usvg::Options::default()
    };
    if let Some(family) = default_family {
        options.font_family = family;
    }
    let resolvers = usvg::Resolvers {
        font: &font_resolver,
        ..usvg::Resolvers::default()
    };

    usvg::Tree::from_data(data, &options, &resolvers).map_err(|error| SvgError::Invalid {
        path: None,
        reason: error.to_string(),
    })
}

/// Build a fontdb-backed resolver containing the detected system CJK font.
///
/// `fontdb`'s generic families are pointed at the loaded face so SVGs using
/// `sans-serif`/`serif`/`monospace` or missing `font-family` still resolve to a
/// usable font even though we do not load every installed system font.
fn build_font_resolver() -> (usvg::FontdbResolver, Option<String>) {
    let mut database = usvg::fontdb::Database::new();
    let mut default_family = None;

    if let Some(font) = cached_system_cjk_font() {
        let preferred_index = font.index;
        database.load_font_data(font.bytes.clone());
        let family = database
            .faces()
            .find(|face| face.index == preferred_index)
            .or_else(|| database.faces().next())
            .and_then(|face| face.families.first())
            .map(|(name, _)| name.clone());
        if let Some(family) = family {
            database.set_serif_family(family.clone());
            database.set_sans_serif_family(family.clone());
            database.set_cursive_family(family.clone());
            database.set_fantasy_family(family.clone());
            database.set_monospace_family(family.clone());
            default_family = Some(family);
        }
    }

    (usvg::FontdbResolver::new(move || database), default_family)
}

/// Cache the system font probe result so switching between SVG files does not
/// re-read the font file from disk on every parse.
fn cached_system_cjk_font() -> Option<Arc<SystemFont>> {
    static CACHE: OnceLock<Option<Arc<SystemFont>>> = OnceLock::new();
    CACHE
        .get_or_init(|| platform::load_system_cjk_font().map(Arc::new))
        .clone()
}

/// Rasterize embedded SVG bytes (such as the bundled logo/icon) to a fixed
/// pixel size. Used for the window icon and the About panel without touching
/// the filesystem at runtime.
pub fn rasterize_svg_bytes(
    bytes: &[u8],
    width: u32,
    height: u32,
) -> Result<DecodedImage, SvgError> {
    if width == 0 || height == 0 {
        return Err(SvgError::Render {
            reason: format!("invalid target size {width} x {height}"),
        });
    }
    let tree = parse_svg_data(bytes, None)?;
    let tree_size = tree.size();
    if tree_size.width() <= 0.0 || tree_size.height() <= 0.0 {
        return Err(SvgError::Invalid {
            path: None,
            reason: "invalid SVG size".to_string(),
        });
    }
    let mut pixmap =
        tiny_skia::Pixmap::new(width, height).ok_or_else(|| SvgError::Render {
            reason: format!("could not allocate {width} x {height} pixel buffer"),
        })?;
    let scale_x = width as f32 / tree_size.width();
    let scale_y = height as f32 / tree_size.height();
    let transform = tiny_skia::Transform::from_scale(scale_x, scale_y);
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    Ok(DecodedImage {
        width,
        height,
        rgba: pixmap.take_demultiplied(),
    })
}

/// Parse and render an SVG/SVGZ file into a bounded thumbnail, preserving
/// aspect ratio without rasterizing the full-size document first.
pub fn render_svg_thumbnail(path: &Path, max_size: u32) -> Result<DecodedImage, SvgError> {
    if max_size == 0 {
        return Err(SvgError::Render {
            reason: "invalid thumbnail size 0".to_string(),
        });
    }
    let path_buf = path.to_path_buf();
    let data = match std::fs::read(path) {
        Ok(data) => data,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => {
            return Err(SvgError::NotFound(path_buf));
        }
        Err(source) => {
            return Err(SvgError::Io {
                path: path_buf,
                source,
            });
        }
    };
    if data.is_empty() {
        return Err(SvgError::Empty(path_buf));
    }
    let resources_dir = std::fs::canonicalize(path)
        .ok()
        .and_then(|canonical| canonical.parent().map(Path::to_path_buf))
        .or_else(|| {
            path.parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .map(Path::to_path_buf)
        });
    let tree = parse_svg_data(&data, resources_dir.as_deref()).map_err(|error| error.with_path(path))?;
    let tree_size = tree.size();
    if tree_size.width() <= 0.0 || tree_size.height() <= 0.0 {
        return Err(SvgError::Invalid {
            path: None,
            reason: "invalid SVG size".to_string(),
        }
        .with_path(path));
    }
    let scale = max_size as f32 / tree_size.width().max(tree_size.height());
    let width = ((tree_size.width() * scale).ceil() as u32).max(1).min(max_size);
    let height = ((tree_size.height() * scale).ceil() as u32).max(1).min(max_size);
    let mut pixmap = tiny_skia::Pixmap::new(width, height).ok_or_else(|| SvgError::Render {
        reason: format!("could not allocate {width} x {height} pixel buffer"),
    })?;
    let transform = tiny_skia::Transform::from_scale(
        width as f32 / tree_size.width(),
        height as f32 / tree_size.height(),
    );
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    Ok(DecodedImage {
        width,
        height,
        rgba: pixmap.take_demultiplied(),
    })
}

/// Rasterize an already parsed SVG document at `desired_scale` pixels per doc unit.
pub fn render_svg_document(
    document: &SvgDocument,
    desired_scale: f64,
) -> Result<SvgRender, SvgError> {
    let plan = plan_svg_render(document.size, desired_scale)?;
    let mut pixmap =
        tiny_skia::Pixmap::new(plan.width, plan.height).ok_or_else(|| SvgError::Render {
            reason: format!(
                "could not allocate {} x {} pixel buffer",
                plan.width, plan.height
            ),
        })?;

    let tree_size = document.tree.size();
    let scale_x = plan.width as f32 / tree_size.width();
    let scale_y = plan.height as f32 / tree_size.height();
    let transform = tiny_skia::Transform::from_scale(scale_x, scale_y);
    resvg::render(&document.tree, transform, &mut pixmap.as_mut());

    Ok(SvgRender {
        image: DecodedImage {
            width: plan.width,
            height: plan.height,
            rgba: pixmap.take_demultiplied(),
        },
        notice: plan.notice("SVG"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render_plan::{MAX_RENDER_DIMENSION, MAX_RENDER_PIXELS};
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

    struct TempSvg {
        path: PathBuf,
    }

    impl TempSvg {
        fn new(extension: &str, bytes: &[u8]) -> Self {
            let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "peji-svg-test-{}-{id}.{extension}",
                std::process::id()
            ));
            std::fs::write(&path, bytes).expect("write SVG fixture");
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempSvg {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    fn tiny_rect_svg(width: u32, height: u32) -> String {
        format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 100 50"><rect width="100" height="50" fill="#ff0000"/></svg>"##
        )
    }

    #[test]
    fn parses_svg_size_and_renders_at_logical_resolution() {
        let svg = tiny_rect_svg(240, 120);
        let fixture = TempSvg::new("svg", svg.as_bytes());

        let (document, render) =
            load_svg_document(fixture.path(), INITIAL_SVG_SCALE).expect("valid SVG should load");

        assert_eq!(document.size(), DocSize::new(240.0, 120.0));
        assert_eq!((render.image.width, render.image.height), (240, 120));
        assert_eq!(render.image.rgba.len(), 240 * 120 * 4);
        assert!(render.notice.is_none());
    }

    #[test]
    fn parses_explicit_width_height_with_viewbox_scaling() {
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="480" height="240" viewBox="0 0 120 60"><rect width="120" height="60" fill="blue"/></svg>"#;
        let tree = parse_svg_data(svg.as_bytes(), None).expect("SVG should parse");
        assert_eq!(tree.size().width(), 480.0);
        assert_eq!(tree.size().height(), 240.0);
    }

    #[test]
    fn decompresses_svgz_and_renders() {
        let svg = tiny_rect_svg(80, 40);
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder
            .write_all(svg.as_bytes())
            .expect("gzip write should succeed");
        let compressed = encoder.finish().expect("gzip finish should succeed");
        let fixture = TempSvg::new("svgz", &compressed);

        let (document, render) =
            load_svg_document(fixture.path(), INITIAL_SVG_SCALE).expect("valid SVGZ should load");

        assert_eq!(document.size(), DocSize::new(80.0, 40.0));
        assert_eq!((render.image.width, render.image.height), (80, 40));
    }

    #[test]
    fn empty_corrupt_and_disguised_files_report_fatal_errors_not_panics() {
        let empty = TempSvg::new("svg", b"");
        let error = load_svg_document(empty.path(), 1.0)
            .err()
            .expect("empty file should fail");
        assert!(matches!(error, SvgError::Empty(_)));
        assert!(error.to_string().contains("empty"));

        let truncated = TempSvg::new("svg", b"<svg xmlns=\"http://www.w3.org/2000/svg\"><rect");
        let error = load_svg_document(truncated.path(), 1.0)
            .err()
            .expect("truncated SVG should fail");
        assert!(matches!(error, SvgError::Invalid { .. }));
        assert!(error.to_string().contains("not a valid SVG"));

        let fake_png = TempSvg::new("svg", b"\x89PNG\r\n\x1a\nnot an svg");
        let error = load_svg_document(fake_png.path(), 1.0)
            .err()
            .expect("disguised SVG should fail");
        assert!(matches!(error, SvgError::Invalid { .. }));
        assert!(error.to_string().contains("not a valid SVG"));

        let corrupt_gzip = TempSvg::new("svgz", b"\x1f\x8b\x08\x00broken-gzip");
        let error = load_svg_document(corrupt_gzip.path(), 1.0)
            .err()
            .expect("corrupt gzip should fail");
        assert!(matches!(error, SvgError::Invalid { .. }));
        assert!(error.to_string().contains("not a valid SVG"));
    }

    #[test]
    fn oversized_render_requests_are_clamped_to_safety_limits() {
        let plan = plan_svg_render(DocSize::new(100_000.0, 100_000.0), 1.0)
            .expect("huge SVG size should still produce a plan");
        assert!(plan.clamped);
        assert!(plan.width <= MAX_RENDER_DIMENSION);
        assert!(plan.height <= MAX_RENDER_DIMENSION);
        assert!(u64::from(plan.width) * u64::from(plan.height) <= MAX_RENDER_PIXELS);
        let notice = plan
            .notice("SVG")
            .expect("clamped plan should carry a notice");
        assert!(notice.contains("capped"));

        let zoomed = plan_svg_render(DocSize::new(1000.0, 1000.0), 1_000_000.0)
            .expect("extreme zoom should still produce a plan");
        assert!(zoomed.clamped);
        assert!(u64::from(zoomed.width) * u64::from(zoomed.height) <= MAX_RENDER_PIXELS);
        assert!(zoomed.notice("SVG").is_some());

        let normal = plan_svg_render(DocSize::new(100.0, 50.0), 2.0).expect("normal plan");
        assert!(!normal.clamped);
        assert_eq!((normal.width, normal.height), (200, 100));
        assert!(normal.notice("SVG").is_none());

        assert!(plan_svg_render(DocSize::new(0.0, 10.0), 1.0).is_err());
        assert!(plan_svg_render(DocSize::new(10.0, 10.0), 0.0).is_err());
        assert!(plan_svg_render(DocSize::new(10.0, 10.0), f64::NAN).is_err());
    }

    #[test]
    fn rasterization_clamps_to_limits_and_returns_notice() {
        let svg = tiny_rect_svg(1000, 1);
        let fixture = TempSvg::new("svg", svg.as_bytes());
        let (document, _) =
            load_svg_document(fixture.path(), INITIAL_SVG_SCALE).expect("valid SVG should load");

        let render = render_svg_document(&document, 1_000_000.0)
            .expect("oversized scale should clamp instead of failing");
        assert!(render.image.width <= MAX_RENDER_DIMENSION);
        assert!(render.image.height <= MAX_RENDER_DIMENSION);
        assert!(
            u64::from(render.image.width) * u64::from(render.image.height) <= MAX_RENDER_PIXELS
        );
        assert_eq!(render.image.rgba.len() as u64, {
            u64::from(render.image.width) * u64::from(render.image.height) * 4
        });
        assert!(render.notice.is_some());
    }

    #[test]
    fn rasterizes_embedded_svg_bytes_to_requested_size() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10" viewBox="0 0 20 10"><rect width="20" height="10" fill="#2096A5"/></svg>"##;
        let image = rasterize_svg_bytes(svg, 64, 64).expect("embedded SVG should rasterize");
        assert_eq!((image.width, image.height), (64, 64));
        assert_eq!(image.rgba.len(), 64 * 64 * 4);
        assert!(image.rgba.as_chunks::<4>().0.iter().any(|pixel| pixel[3] > 0));
        assert!(rasterize_svg_bytes(svg, 0, 64).is_err());
    }

    #[test]
    fn detects_svg_svgz_extensions_case_insensitively() {
        assert!(is_svg_path(Path::new("a.svg")));
        assert!(is_svg_path(Path::new("a.SVGZ")));
        assert!(!is_svg_path(Path::new("a.png")));
        assert!(!is_svg_path(Path::new("svg")));
    }

    #[test]
    fn chinese_svg_text_is_selectable_without_inserting_spaces_when_font_available() {
        if platform::load_system_cjk_font().is_none() {
            return;
        }
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="300" height="80">
            <text x="10" y="40" font-size="24">你好世界</text>
        </svg>"#;
        let fixture = TempSvg::new("svg", svg.as_bytes());
        let (document, _) = load_svg_document(fixture.path(), INITIAL_SVG_SCALE)
            .expect("SVG with Chinese text should load");

        assert!(document.has_text_nodes());
        assert!(!document.text_spans().is_empty());
        let mut selection = peji_core::TextSelection::new();
        selection.set_spans(document.text_spans().to_vec());
        selection.select_box(
            core_types::DocPoint::new(-1000.0, -1000.0),
            core_types::DocPoint::new(1000.0, 1000.0),
        );
        assert_eq!(selection.selected_text(), "你好世界");
    }
}
