//! OCR backend trait and a deterministic fake backend used by tests.

use std::fmt;
use std::path::PathBuf;

use core_types::{Affine2D, DocPoint, DocRect, TextDirection, TextSpan};

/// Errors produced by OCR backend calls, scheme management, downloads and
/// settings persistence. Messages are user-facing and actionable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OcrError {
    Disabled,
    UnknownPlan(String),
    InvalidInput(String),
    Backend(String),
    Config(String),
    Io {
        path: PathBuf,
        message: String,
    },
    Network {
        url: String,
        message: String,
    },
    HttpStatus {
        url: String,
        status: u16,
    },
    ChecksumMismatch {
        file: String,
        expected: String,
        actual: String,
    },
    SizeMismatch {
        file: String,
        expected: u64,
        actual: u64,
    },
    AlreadyDownloading(String),
    PlanUnavailable {
        plan: String,
        reason: String,
    },
    Cancelled(String),
    PageCancelled,
    ModelNotReady(String),
}

impl fmt::Display for OcrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Disabled => {
                write!(f, "OCR is disabled; run /ocr on before using OCR commands")
            }
            Self::UnknownPlan(name) => {
                write!(
                    f,
                    "unknown OCR scheme '{name}'; run /ocr list to see available schemes"
                )
            }
            Self::InvalidInput(message) => write!(f, "invalid OCR input: {message}"),
            Self::Backend(message) => write!(f, "OCR backend failed: {message}"),
            Self::Config(message) => write!(f, "OCR configuration error: {message}"),
            Self::Io { path, message } => {
                write!(f, "OCR file error at '{}': {message}", path.display())
            }
            Self::Network { url, message } => {
                write!(f, "failed to download '{url}': {message}")
            }
            Self::HttpStatus { url, status } => {
                write!(f, "failed to download '{url}': HTTP status {status}")
            }
            Self::ChecksumMismatch {
                file,
                expected,
                actual,
            } => write!(
                f,
                "checksum mismatch for '{file}': expected SHA-256 {expected}, got {actual}"
            ),
            Self::SizeMismatch {
                file,
                expected,
                actual,
            } => write!(
                f,
                "size mismatch for '{file}': expected {expected} bytes, got {actual}"
            ),
            Self::AlreadyDownloading(plan) => {
                write!(f, "OCR scheme '{plan}' is already downloading")
            }
            Self::PlanUnavailable { plan, reason } => {
                write!(f, "OCR scheme '{plan}' is not available: {reason}")
            }
            Self::Cancelled(plan) => write!(f, "OCR download cancelled for scheme '{plan}'"),
            Self::PageCancelled => write!(f, "OCR page recognition cancelled"),
            Self::ModelNotReady(message) => write!(f, "OCR model is not ready: {message}"),
        }
    }
}

impl std::error::Error for OcrError {}

/// Pixel buffer for one image region passed to an [`OcrBackend`].
///
/// `rgba` must be tightly packed row-major RGBA8 (`width * height * 4` bytes)
/// with the origin at the region's top-left corner.
#[derive(Debug, Clone, Copy)]
pub struct OcrImageRegion<'a> {
    pub width: u32,
    pub height: u32,
    pub rgba: &'a [u8],
}

impl OcrImageRegion<'_> {
    /// Expected byte length for `width * height` RGBA8 pixels.
    pub fn expected_len(&self) -> Option<usize> {
        usize::try_from(self.width)
            .ok()?
            .checked_mul(usize::try_from(self.height).ok()?)?
            .checked_mul(4)
    }

    pub fn validate(&self) -> Result<(), OcrError> {
        let expected = self.expected_len().ok_or_else(|| {
            OcrError::InvalidInput("image region dimensions overflow".to_string())
        })?;
        if self.rgba.len() != expected {
            return Err(OcrError::InvalidInput(format!(
                "expected {expected} RGBA bytes for {}x{}, got {}",
                self.width,
                self.height,
                self.rgba.len()
            )));
        }
        Ok(())
    }
}

/// Pluggable OCR backend contract.
///
/// **Coordinate convention:** the backend receives a region-local pixel buffer
/// and returns [`TextSpan`]s whose `bbox`, `polygon` and `text` are in
/// **region-local pixel coordinates** (origin at the region's top-left, X
/// right, Y down, one unit per pixel). The caller is responsible for mapping
/// those boxes into `DocSpace` (adding the region's document origin/scale and
/// attaching the active `doc_to_view` matrix). Backends must never assume
/// document or screen coordinates.
///
/// `TextSpan::confidence` is a `0.0..=1.0` score; `TextSpan::direction` is the
/// estimated reading direction inside the region.
pub trait OcrBackend: Send + Sync {
    /// Stable backend identifier (for diagnostics/tests).
    fn id(&self) -> &str;

    /// Run OCR on one region and return region-local text spans.
    fn recognize(&self, region: &OcrImageRegion<'_>) -> Result<Vec<TextSpan>, OcrError>;
}

/// Drop empty spans and spans below the confidence threshold.
pub fn filter_spans_by_confidence(spans: Vec<TextSpan>, min_confidence: f32) -> Vec<TextSpan> {
    spans
        .into_iter()
        .filter(|span| {
            !span.text.trim().is_empty()
                && span.confidence.is_finite()
                && span.confidence >= min_confidence
        })
        .collect()
}

/// Deterministic fake backend used by tests and skeleton integration until a
/// real OCR engine lands in the next slice. It validates the input region and
/// returns one fixed text span covering the region in region-local coordinates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeOcrBackend {
    text: String,
}

impl FakeOcrBackend {
    pub fn new(text: impl Into<String>) -> Self {
        Self { text: text.into() }
    }

    pub fn text(&self) -> &str {
        &self.text
    }
}

impl Default for FakeOcrBackend {
    fn default() -> Self {
        Self::new("FAKE OCR TEXT")
    }
}

impl OcrBackend for FakeOcrBackend {
    fn id(&self) -> &str {
        "fake"
    }

    fn recognize(&self, region: &OcrImageRegion<'_>) -> Result<Vec<TextSpan>, OcrError> {
        region.validate()?;
        if region.width == 0 || region.height == 0 || self.text.is_empty() {
            return Ok(Vec::new());
        }
        let width = f64::from(region.width);
        let height = f64::from(region.height);
        let bbox = DocRect::new(0.0, 0.0, width, height);
        let polygon = vec![
            DocPoint::new(0.0, 0.0),
            DocPoint::new(width, 0.0),
            DocPoint::new(width, height),
            DocPoint::new(0.0, height),
        ];
        Ok(vec![TextSpan {
            text: self.text.clone(),
            bbox,
            polygon,
            matrix: Affine2D::identity(),
            direction: TextDirection::Ltr,
            confidence: 1.0,
        }])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fake_backend_returns_fixed_text_in_region_local_coordinates() {
        let pixels = vec![255_u8; 4 * 2 * 4];
        let region = OcrImageRegion {
            width: 4,
            height: 2,
            rgba: &pixels,
        };
        let backend = FakeOcrBackend::new("fixed words");
        let spans = backend
            .recognize(&region)
            .expect("valid region should work");
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].text, "fixed words");
        assert_eq!(spans[0].bbox, DocRect::new(0.0, 0.0, 4.0, 2.0));
        assert_eq!(spans[0].polygon.len(), 4);
        assert_eq!(spans[0].matrix, Affine2D::identity());
        assert_eq!(spans[0].confidence, 1.0);
        assert_eq!(backend.id(), "fake");
    }

    #[test]
    fn fake_backend_rejects_mismatched_pixel_length() {
        let pixels = vec![0_u8; 3];
        let region = OcrImageRegion {
            width: 2,
            height: 2,
            rgba: &pixels,
        };
        let backend = FakeOcrBackend::default();
        let error = backend.recognize(&region).unwrap_err();
        assert!(matches!(error, OcrError::InvalidInput(_)));
        assert!(error.to_string().contains("RGBA"));
    }

    #[test]
    fn zero_sized_region_returns_no_spans() {
        let region = OcrImageRegion {
            width: 0,
            height: 0,
            rgba: &[],
        };
        assert!(
            FakeOcrBackend::default()
                .recognize(&region)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn confidence_filter_drops_low_confidence_and_empty_spans() {
        let low = TextSpan {
            text: "low".to_string(),
            bbox: DocRect::new(0.0, 0.0, 10.0, 10.0),
            polygon: Vec::new(),
            matrix: Affine2D::identity(),
            direction: TextDirection::Ltr,
            confidence: 0.49,
        };
        let high = TextSpan {
            text: "high".to_string(),
            bbox: DocRect::new(0.0, 0.0, 10.0, 10.0),
            polygon: Vec::new(),
            matrix: Affine2D::identity(),
            direction: TextDirection::Ltr,
            confidence: 0.75,
        };
        let empty = TextSpan {
            text: "   ".to_string(),
            bbox: DocRect::new(0.0, 0.0, 10.0, 10.0),
            polygon: Vec::new(),
            matrix: Affine2D::identity(),
            direction: TextDirection::Ltr,
            confidence: 1.0,
        };
        let kept = filter_spans_by_confidence(vec![low, high, empty], 0.5);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].text, "high");
    }
}
