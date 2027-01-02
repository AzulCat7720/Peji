//! Shared pixel-budget planning for zoomable vector/document renderers.
//!
//! SVG and PDF both rasterize on demand at the zoomed target resolution. This
//! module owns the safety caps and the clamping math so both backends share the
//! same behaviour and friendly limit notice.

use core_types::DocSize;

/// Safety cap on the number of rasterized pixels for one frame (64 MiB at
/// RGBA8). A 1000x1000 document still re-renders at 400% (4000x4000) exactly.
pub const MAX_RENDER_PIXELS: u64 = 16_000_000;

/// Safety cap on either raster dimension, kept within common GPU texture limits.
pub const MAX_RENDER_DIMENSION: u32 = 8_192;

/// Concrete raster size and effective scale for one render request.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RenderPlan {
    pub width: u32,
    pub height: u32,
    pub scale: f64,
    pub clamped: bool,
}

impl RenderPlan {
    /// Friendly UI notice when the pixel safety cap forced a smaller render.
    pub fn notice(&self, subject: &str) -> Option<String> {
        self.clamped.then(|| {
            format!(
                "{subject} rendering capped at {} x {} px (safety limit: {} px per side, {:.0} MP total); fine detail may be reduced at this zoom.",
                self.width,
                self.height,
                MAX_RENDER_DIMENSION,
                MAX_RENDER_PIXELS as f64 / 1_000_000.0
            )
        })
    }
}

/// Why a render plan could not be produced.
#[derive(Debug, Clone, PartialEq)]
pub enum RenderPlanError {
    InvalidSize { width: f64, height: f64 },
    SizeTooLarge,
    InvalidScale(f64),
}

impl std::fmt::Display for RenderPlanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidSize { width, height } => {
                write!(f, "invalid document size {width} x {height}")
            }
            Self::SizeTooLarge => write!(f, "document size is too large"),
            Self::InvalidScale(scale) => write!(f, "invalid render scale {scale}"),
        }
    }
}

impl std::error::Error for RenderPlanError {}

/// Convert a desired pixels-per-doc-unit scale into a bounded pixel size.
///
/// Requests that exceed [`MAX_RENDER_PIXELS`] or [`MAX_RENDER_DIMENSION`] are
/// scaled down proportionally instead of allocating an unbounded buffer.
pub fn plan_render(doc_size: DocSize, desired_scale: f64) -> Result<RenderPlan, RenderPlanError> {
    if !doc_size.width.is_finite()
        || !doc_size.height.is_finite()
        || doc_size.width <= 0.0
        || doc_size.height <= 0.0
    {
        return Err(RenderPlanError::InvalidSize {
            width: doc_size.width,
            height: doc_size.height,
        });
    }
    if !desired_scale.is_finite() || desired_scale <= 0.0 {
        return Err(RenderPlanError::InvalidScale(desired_scale));
    }

    let area = doc_size.width * doc_size.height;
    if !area.is_finite() || area <= 0.0 {
        return Err(RenderPlanError::SizeTooLarge);
    }

    let desired_width = doc_size.width * desired_scale;
    let desired_height = doc_size.height * desired_scale;
    let desired_pixels = desired_width.ceil() * desired_height.ceil();
    let exceeds = !desired_pixels.is_finite()
        || desired_pixels > MAX_RENDER_PIXELS as f64
        || desired_width.ceil() > MAX_RENDER_DIMENSION as f64
        || desired_height.ceil() > MAX_RENDER_DIMENSION as f64;

    if !exceeds {
        let width = desired_width.ceil().max(1.0) as u32;
        let height = desired_height.ceil().max(1.0) as u32;
        return Ok(RenderPlan {
            width,
            height,
            scale: desired_scale,
            clamped: false,
        });
    }

    let max_scale_by_pixels = (MAX_RENDER_PIXELS as f64 / area).sqrt();
    let max_scale_by_dimension = MAX_RENDER_DIMENSION as f64 / doc_size.width.max(doc_size.height);
    let scale = desired_scale
        .min(max_scale_by_pixels)
        .min(max_scale_by_dimension);
    let width = (doc_size.width * scale)
        .floor()
        .clamp(1.0, MAX_RENDER_DIMENSION as f64) as u32;
    let height = (doc_size.height * scale)
        .floor()
        .clamp(1.0, MAX_RENDER_DIMENSION as f64) as u32;

    Ok(RenderPlan {
        width,
        height,
        scale,
        clamped: true,
    })
}
