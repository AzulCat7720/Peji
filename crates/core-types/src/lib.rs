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

/// Unified command bus slots for keyboard, pointer, `:` command bar, and future
/// remote control. Mouse, shortcuts, and command parsing all translate into
/// this enum.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Command {
    Zoom { factor: f64 },
    FitToWindow,
    Rotate { degrees: f64 },
    Pan { dx: f64, dy: f64 },
    Previous,
    Next,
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
}
