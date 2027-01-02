//! Minimal shared contracts for Peji.
//!
//! This crate intentionally has no UI or heavy backend dependencies. It only
//! defines the coordinate contract (`DocSpace`), text span shape, command
//! slots, and capability flags shared across crates.

/// A point in `DocSpace`, the single source-of-truth document coordinate space.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct DocPoint {
    pub x: f64,
    pub y: f64,
}

impl DocPoint {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}

/// A point in view/screen coordinate space.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ViewPoint {
    pub x: f64,
    pub y: f64,
}

impl ViewPoint {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}

/// An axis-aligned rectangle in `DocSpace`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct DocRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl DocRect {
    pub const fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }
}

/// An axis-aligned size in `DocSpace` (for raster images, pixel dimensions).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct DocSize {
    pub width: f64,
    pub height: f64,
}

impl DocSize {
    pub const fn new(width: f64, height: f64) -> Self {
        Self { width, height }
    }
}

/// A 2D affine transform using the column-vector convention:
///
/// ```text
/// x' = m11 * x + m21 * y + tx
/// y' = m12 * x + m22 * y + ty
/// ```
///
/// The same type is used for `doc_to_view` and other coordinate mappings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Affine2D {
    pub m11: f64,
    pub m12: f64,
    pub m21: f64,
    pub m22: f64,
    pub tx: f64,
    pub ty: f64,
}

impl Default for Affine2D {
    fn default() -> Self {
        Self::identity()
    }
}

impl Affine2D {
    pub const fn identity() -> Self {
        Self {
            m11: 1.0,
            m12: 0.0,
            m21: 0.0,
            m22: 1.0,
            tx: 0.0,
            ty: 0.0,
        }
    }

    pub const fn translation(tx: f64, ty: f64) -> Self {
        Self {
            m11: 1.0,
            m12: 0.0,
            m21: 0.0,
            m22: 1.0,
            tx,
            ty,
        }
    }

    pub const fn scale(sx: f64, sy: f64) -> Self {
        Self {
            m11: sx,
            m12: 0.0,
            m21: 0.0,
            m22: sy,
            tx: 0.0,
            ty: 0.0,
        }
    }

    pub fn rotation(radians: f64) -> Self {
        let (sin, cos) = radians.sin_cos();
        Self {
            m11: cos,
            m12: sin,
            m21: -sin,
            m22: cos,
            tx: 0.0,
            ty: 0.0,
        }
    }

    /// Compose two affine transforms: `self` is applied first, then `other`.
    pub fn then(self, other: Self) -> Self {
        Self {
            m11: other.m11 * self.m11 + other.m21 * self.m12,
            m12: other.m12 * self.m11 + other.m22 * self.m12,
            m21: other.m11 * self.m21 + other.m21 * self.m22,
            m22: other.m12 * self.m21 + other.m22 * self.m22,
            tx: other.m11 * self.tx + other.m21 * self.ty + other.tx,
            ty: other.m12 * self.tx + other.m22 * self.ty + other.ty,
        }
    }

    /// Transform a point from `DocSpace` into view space via `doc_to_view`.
    pub fn doc_to_view(&self, point: DocPoint) -> ViewPoint {
        ViewPoint {
            x: self.m11 * point.x + self.m21 * point.y + self.tx,
            y: self.m12 * point.x + self.m22 * point.y + self.ty,
        }
    }
}

/// The affine matrix mapping `DocSpace` coordinates to view coordinates.
pub type DocToViewMatrix = Affine2D;

/// Result of uniformly fitting a document into a view rectangle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FitToView {
    /// Uniform scale factor applied to document coordinates.
    pub scale: f64,
    /// Transform mapping `DocSpace` into view coordinates, centered in the view.
    pub doc_to_view: DocToViewMatrix,
}

/// Compute a uniform scale-and-center transform that fits a document of
/// `doc_size` into a view of `view_width` x `view_height` without distortion.
///
/// Degenerate inputs (zero, negative, or non-finite dimensions) yield a zero
/// scale and an identity transform instead of NaN values.
pub fn fit_to_view(doc_size: DocSize, view_width: f64, view_height: f64) -> FitToView {
    let valid = doc_size.width > 0.0
        && doc_size.height > 0.0
        && view_width > 0.0
        && view_height > 0.0
        && doc_size.width.is_finite()
        && doc_size.height.is_finite()
        && view_width.is_finite()
        && view_height.is_finite();

    if !valid {
        return FitToView {
            scale: 0.0,
            doc_to_view: DocToViewMatrix::identity(),
        };
    }

    let scale = (view_width / doc_size.width).min(view_height / doc_size.height);
    let scaled_width = doc_size.width * scale;
    let scaled_height = doc_size.height * scale;
    let tx = (view_width - scaled_width) / 2.0;
    let ty = (view_height - scaled_height) / 2.0;

    FitToView {
        scale,
        doc_to_view: DocToViewMatrix::scale(scale, scale).then(Affine2D::translation(tx, ty)),
    }
}

/// Text orientation in `DocSpace`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextDirection {
    #[default]
    Ltr,
    Rtl,
    Vertical,
}

/// A unit of selectable text produced by vector extraction or OCR.
#[derive(Debug, Clone, PartialEq)]
pub struct TextSpan {
    pub text: String,
    pub bbox: DocRect,
    pub polygon: Vec<DocPoint>,
    pub matrix: DocToViewMatrix,
    pub direction: TextDirection,
    pub confidence: f32,
}

/// Unified command bus slots for keyboard, pointer, `/` command bar, and future
/// remote control. Mouse, shortcuts, and command parsing all translate into
/// this enum.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Command {
    /// Multiply the current view scale by `factor` while keeping `anchor`
    /// (in view coordinates) fixed, e.g. under the mouse cursor.
    Zoom {
        factor: f64,
        anchor: ViewPoint,
    },
    /// Reset zoom to 1:1 actual size.
    ActualSize,
    /// Set an absolute zoom scale (clamped by the viewport), centered in the view.
    ZoomTo {
        scale: f64,
    },
    FitToWindow,
    /// Rotate clockwise by `degrees`, snapped to 90-degree steps.
    Rotate {
        degrees: f64,
    },
    /// Pan by a delta in view coordinates.
    Pan {
        dx: f64,
        dy: f64,
    },
    Previous,
    Next,
    /// Advance to the next page in a multi-page document, or to the next
    /// document when already at the last page / not a multi-page document.
    NextPage,
    /// Move to the previous page in a multi-page document, or to the previous
    /// document when already at the first page / not a multi-page document.
    PreviousPage,
    /// Jump to an absolute 1-based page number. Backends clamp out-of-range
    /// values to the valid page range.
    GoToPage {
        page: usize,
    },
    /// Copy the current text selection to the clipboard. No-op (with a subtle
    /// status hint) when nothing is selected.
    CopySelection,
    /// Cancel the current text selection.
    ClearSelection,
    /// Update a mouse drag text selection in `DocSpace`.
    SelectText {
        anchor: DocPoint,
        cursor: DocPoint,
    },
    Quit,
}

/// Capability declarations used by backends and future feature-gated modules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Capability {
    RasterView,
    VectorView,
    VectorNativeText,
    LiveSurface,
    Ocr,
    MetadataRead,
    MetadataWrite,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_maps_point_to_itself() {
        let matrix = Affine2D::identity();
        let view = matrix.doc_to_view(DocPoint::new(12.0, -4.5));
        assert_eq!(view, ViewPoint::new(12.0, -4.5));
    }

    #[test]
    fn translation_maps_doc_point_to_view() {
        let matrix = Affine2D::translation(100.0, -20.0);
        let view = matrix.doc_to_view(DocPoint::new(5.0, 3.0));
        assert_eq!(view, ViewPoint::new(105.0, -17.0));
    }

    #[test]
    fn compose_scale_then_translation() {
        let doc_to_view = Affine2D::scale(2.0, 3.0).then(Affine2D::translation(10.0, 20.0));
        let view = doc_to_view.doc_to_view(DocPoint::new(4.0, 5.0));
        assert_eq!(view, ViewPoint::new(18.0, 35.0));
    }

    #[test]
    fn rotation_quarter_turn_maps_x_axis_to_y_axis() {
        let doc_to_view = Affine2D::rotation(std::f64::consts::FRAC_PI_2);
        let view = doc_to_view.doc_to_view(DocPoint::new(1.0, 0.0));
        assert!((view.x - 0.0).abs() < 1e-10);
        assert!((view.y - 1.0).abs() < 1e-10);
    }

    #[test]
    fn fit_wide_image_into_square_view_scales_by_width_and_centers() {
        let fit = fit_to_view(DocSize::new(200.0, 100.0), 100.0, 100.0);
        assert!((fit.scale - 0.5).abs() < 1e-10);

        let top_left = fit.doc_to_view.doc_to_view(DocPoint::new(0.0, 0.0));
        let bottom_right = fit.doc_to_view.doc_to_view(DocPoint::new(200.0, 100.0));
        assert!((top_left.x - 0.0).abs() < 1e-10);
        assert!((top_left.y - 25.0).abs() < 1e-10);
        assert!((bottom_right.x - 100.0).abs() < 1e-10);
        assert!((bottom_right.y - 75.0).abs() < 1e-10);
    }

    #[test]
    fn fit_tall_image_into_square_view_scales_by_height_and_centers() {
        let fit = fit_to_view(DocSize::new(100.0, 200.0), 100.0, 100.0);
        assert!((fit.scale - 0.5).abs() < 1e-10);

        let top_left = fit.doc_to_view.doc_to_view(DocPoint::new(0.0, 0.0));
        let bottom_right = fit.doc_to_view.doc_to_view(DocPoint::new(100.0, 200.0));
        assert!((top_left.x - 25.0).abs() < 1e-10);
        assert!((top_left.y - 0.0).abs() < 1e-10);
        assert!((bottom_right.x - 75.0).abs() < 1e-10);
        assert!((bottom_right.y - 100.0).abs() < 1e-10);
    }

    #[test]
    fn fit_small_image_upscales_uniformly_and_keeps_aspect_ratio() {
        let fit = fit_to_view(DocSize::new(200.0, 100.0), 800.0, 800.0);
        assert!((fit.scale - 4.0).abs() < 1e-10);

        let top_left = fit.doc_to_view.doc_to_view(DocPoint::new(0.0, 0.0));
        let bottom_right = fit.doc_to_view.doc_to_view(DocPoint::new(200.0, 100.0));
        let rendered_width = bottom_right.x - top_left.x;
        let rendered_height = bottom_right.y - top_left.y;
        assert!((rendered_width - 800.0).abs() < 1e-10);
        assert!((rendered_height - 400.0).abs() < 1e-10);
        assert!((rendered_width / rendered_height - 2.0).abs() < 1e-10);
        assert!((top_left.y - 200.0).abs() < 1e-10);
    }

    #[test]
    fn fit_centers_document_center_at_view_center() {
        let fit = fit_to_view(DocSize::new(300.0, 150.0), 640.0, 480.0);
        let center = fit.doc_to_view.doc_to_view(DocPoint::new(150.0, 75.0));
        assert!((center.x - 320.0).abs() < 1e-10);
        assert!((center.y - 240.0).abs() < 1e-10);
    }

    #[test]
    fn fit_degenerate_sizes_do_not_produce_nan() {
        for (doc, view_w, view_h) in [
            (DocSize::new(0.0, 100.0), 100.0, 100.0),
            (DocSize::new(100.0, 0.0), 100.0, 100.0),
            (DocSize::new(100.0, 100.0), 0.0, 100.0),
            (DocSize::new(100.0, 100.0), 100.0, -1.0),
            (DocSize::new(f64::NAN, 100.0), 100.0, 100.0),
        ] {
            let fit = fit_to_view(doc, view_w, view_h);
            assert_eq!(fit.scale, 0.0);
            let point = fit.doc_to_view.doc_to_view(DocPoint::new(10.0, 20.0));
            assert!(point.x.is_finite());
            assert!(point.y.is_finite());
        }
    }
}
