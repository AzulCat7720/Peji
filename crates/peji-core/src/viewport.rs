//! Viewport state machine: zoom, pan, rotation and fit-to-window.
//!
//! All transforms map `DocSpace` (original document pixels, top-left origin)
//! into view-local coordinates (top-left origin of the viewport) through a
//! `DocToViewMatrix`. The UI shell must not perform any viewport math itself.

use core_types::{Affine2D, Command, DocSize, DocToViewMatrix, ViewPoint};

/// Minimum allowed zoom scale.
pub const MIN_SCALE: f64 = 0.05;
/// Maximum allowed zoom scale.
pub const MAX_SCALE: f64 = 32.0;

/// Supported quarter-turn rotation, clockwise in screen coordinates (Y down).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Rotation {
    #[default]
    Deg0,
    Deg90,
    Deg180,
    Deg270,
}

impl Rotation {
    /// Rotation in degrees: one of 0, 90, 180, 270.
    pub const fn degrees(self) -> f64 {
        match self {
            Self::Deg0 => 0.0,
            Self::Deg90 => 90.0,
            Self::Deg180 => 180.0,
            Self::Deg270 => 270.0,
        }
    }

    /// Rotation in radians.
    pub const fn radians(self) -> f64 {
        match self {
            Self::Deg0 => 0.0,
            Self::Deg90 => std::f64::consts::FRAC_PI_2,
            Self::Deg180 => std::f64::consts::PI,
            Self::Deg270 => 3.0 * std::f64::consts::FRAC_PI_2,
        }
    }

    const fn steps(self) -> u8 {
        match self {
            Self::Deg0 => 0,
            Self::Deg90 => 1,
            Self::Deg180 => 2,
            Self::Deg270 => 3,
        }
    }

    const fn from_steps(steps: u8) -> Self {
        match steps % 4 {
            0 => Self::Deg0,
            1 => Self::Deg90,
            2 => Self::Deg180,
            _ => Self::Deg270,
        }
    }

    /// Size of a `doc_size` image after applying this rotation.
    pub const fn rotated_size(self, doc_size: DocSize) -> DocSize {
        match self {
            Self::Deg0 | Self::Deg180 => doc_size,
            Self::Deg90 | Self::Deg270 => DocSize::new(doc_size.height, doc_size.width),
        }
    }

    /// Rotate clockwise by `degrees`, snapped to the nearest 90-degree step.
    ///
    /// Returns `None` for non-finite input.
    pub fn rotated_clockwise(self, degrees: f64) -> Option<Self> {
        if !degrees.is_finite() {
            return None;
        }
        let quarter_turns = (degrees / 90.0).round() as i64;
        let steps = (i64::from(self.steps()) + quarter_turns).rem_euclid(4) as u8;
        Some(Self::from_steps(steps))
    }

    /// Exact rotation transform mapping `doc_size` corners into a bounding box
    /// anchored at `(0, 0)` with size `self.rotated_size(doc_size)`.
    fn to_affine(self, doc_size: DocSize) -> Affine2D {
        let w = doc_size.width;
        let h = doc_size.height;
        match self {
            Self::Deg0 => Affine2D::identity(),
            Self::Deg90 => Affine2D {
                m11: 0.0,
                m12: 1.0,
                m21: -1.0,
                m22: 0.0,
                tx: h,
                ty: 0.0,
            },
            Self::Deg180 => Affine2D {
                m11: -1.0,
                m12: 0.0,
                m21: 0.0,
                m22: -1.0,
                tx: w,
                ty: h,
            },
            Self::Deg270 => Affine2D {
                m11: 0.0,
                m12: -1.0,
                m21: 1.0,
                m22: 0.0,
                tx: 0.0,
                ty: w,
            },
        }
    }
}

/// An axis-aligned rectangle in view-local coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ViewRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl ViewRect {
    pub const fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }
}

/// Result of evaluating the viewport for a document and view size.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewportOutput {
    /// Affine matrix mapping `DocSpace` to view-local coordinates.
    pub doc_to_view: DocToViewMatrix,
    /// Axis-aligned rectangle occupied by the rotated image in view-local
    /// coordinates.
    pub draw_rect: ViewRect,
    /// Effective clamped zoom scale.
    pub scale: f64,
    /// Current quarter-turn rotation.
    pub rotation: Rotation,
}

/// Viewport state: zoom scale, pan offset (view pixels), and rotation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Viewport {
    scale: f64,
    pan: ViewPoint,
    rotation: Rotation,
}

impl Default for Viewport {
    fn default() -> Self {
        Self::new()
    }
}

impl Viewport {
    /// Create a viewport at 1:1 scale, centered, unrotated.
    pub fn new() -> Self {
        Self {
            scale: 1.0,
            pan: ViewPoint::default(),
            rotation: Rotation::Deg0,
        }
    }

    pub const fn scale(&self) -> f64 {
        self.scale
    }

    pub const fn pan(&self) -> ViewPoint {
        self.pan
    }

    pub const fn rotation(&self) -> Rotation {
        self.rotation
    }

    /// Fit the document into the view, preserving aspect ratio and centering.
    /// The fit scale is clamped to [`MIN_SCALE`]..=[`MAX_SCALE`].
    ///
    /// Returns `false` for degenerate or non-finite sizes.
    pub fn fit(&mut self, doc_size: DocSize, view_size: DocSize) -> bool {
        if !is_valid_size(doc_size) || !is_valid_size(view_size) {
            return false;
        }
        let rotated = self.rotation.rotated_size(doc_size);
        let fit_scale = (view_size.width / rotated.width).min(view_size.height / rotated.height);
        if !fit_scale.is_finite() || fit_scale <= 0.0 {
            return false;
        }
        self.scale = fit_scale.clamp(MIN_SCALE, MAX_SCALE);
        self.pan = ViewPoint::default();
        true
    }

    /// Reset zoom to 1:1 actual size, centered in the view. Rotation is kept.
    pub fn actual_size(&mut self) {
        self.scale = 1.0;
        self.pan = ViewPoint::default();
    }

    /// Set an absolute zoom scale, centered in the view. Rotation is kept.
    /// The scale is clamped to [`MIN_SCALE`]..=[`MAX_SCALE`].
    ///
    /// Returns `false` for non-finite or non-positive scales.
    pub fn zoom_to(&mut self, scale: f64) -> bool {
        if !scale.is_finite() || scale <= 0.0 {
            return false;
        }
        self.scale = scale.clamp(MIN_SCALE, MAX_SCALE);
        self.pan = ViewPoint::default();
        true
    }

    /// Multiply the current scale by `factor`, keeping the view-local point
    /// `anchor` fixed over the same document point.
    ///
    /// Returns `false` for invalid input (non-positive/non-finite factor, anchor
    /// or view size).
    pub fn zoom_at(&mut self, factor: f64, anchor: ViewPoint, view_size: DocSize) -> bool {
        if !factor.is_finite()
            || factor <= 0.0
            || !anchor.x.is_finite()
            || !anchor.y.is_finite()
            || !is_valid_size(view_size)
        {
            return false;
        }

        let new_scale = (self.scale * factor).clamp(MIN_SCALE, MAX_SCALE);
        let ratio = new_scale / self.scale;
        let center = ViewPoint::new(view_size.width / 2.0, view_size.height / 2.0);

        let from_center_x = anchor.x - center.x - self.pan.x;
        let from_center_y = anchor.y - center.y - self.pan.y;
        self.pan = ViewPoint::new(
            anchor.x - center.x - from_center_x * ratio,
            anchor.y - center.y - from_center_y * ratio,
        );
        self.scale = new_scale;
        true
    }

    /// Translate the image by a delta in view pixels.
    pub fn pan_by(&mut self, dx: f64, dy: f64) -> bool {
        if !dx.is_finite() || !dy.is_finite() {
            return false;
        }
        self.pan = ViewPoint::new(self.pan.x + dx, self.pan.y + dy);
        true
    }

    /// Rotate clockwise by `degrees`, snapped to the nearest 90-degree step.
    ///
    /// The image center and scale are kept; call [`Self::fit`] afterwards to
    /// refit the rotated bounds into the view.
    pub fn rotate(&mut self, degrees: f64) -> bool {
        let Some(rotation) = self.rotation.rotated_clockwise(degrees) else {
            return false;
        };
        self.rotation = rotation;
        true
    }

    /// Apply a viewport-related [`Command`]. Non-viewport commands are ignored
    /// and return `false`.
    pub fn apply_command(
        &mut self,
        command: Command,
        doc_size: DocSize,
        view_size: DocSize,
    ) -> bool {
        match command {
            Command::Zoom { factor, anchor } => self.zoom_at(factor, anchor, view_size),
            Command::ActualSize => {
                self.actual_size();
                true
            }
            Command::ZoomTo { scale } => self.zoom_to(scale),
            Command::FitToWindow => self.fit(doc_size, view_size),
            Command::Rotate { degrees } => self.rotate(degrees),
            Command::Pan { dx, dy } => self.pan_by(dx, dy),
            Command::Previous
            | Command::Next
            | Command::NextPage
            | Command::PreviousPage
            | Command::GoToPage { .. }
            | Command::CopySelection
            | Command::ClearSelection
            | Command::SelectText { .. }
            | Command::Quit => false,
        }
    }

    /// Evaluate the viewport for concrete document and view sizes.
    pub fn output(&self, doc_size: DocSize, view_size: DocSize) -> ViewportOutput {
        if !is_valid_size(doc_size) || !is_valid_size(view_size) {
            return ViewportOutput {
                doc_to_view: DocToViewMatrix::identity(),
                draw_rect: ViewRect::default(),
                scale: self.scale,
                rotation: self.rotation,
            };
        }

        let rotated = self.rotation.rotated_size(doc_size);
        let width = rotated.width * self.scale;
        let height = rotated.height * self.scale;
        let tx = view_size.width / 2.0 + self.pan.x - width / 2.0;
        let ty = view_size.height / 2.0 + self.pan.y - height / 2.0;

        let doc_to_view = self
            .rotation
            .to_affine(doc_size)
            .then(Affine2D::scale(self.scale, self.scale))
            .then(Affine2D::translation(tx, ty));

        ViewportOutput {
            doc_to_view,
            draw_rect: ViewRect::new(tx, ty, width, height),
            scale: self.scale,
            rotation: self.rotation,
        }
    }
}

fn is_valid_size(size: DocSize) -> bool {
    size.width > 0.0 && size.height > 0.0 && size.width.is_finite() && size.height.is_finite()
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_types::DocPoint;

    fn assert_close(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() < 1e-9,
            "expected {expected}, got {actual}"
        );
    }

    fn assert_rect_close(rect: ViewRect, expected: ViewRect) {
        assert_close(rect.x, expected.x);
        assert_close(rect.y, expected.y);
        assert_close(rect.width, expected.width);
        assert_close(rect.height, expected.height);
    }

    #[test]
    fn fit_wide_image_into_square_window() {
        let mut vp = Viewport::new();
        assert!(vp.fit(DocSize::new(200.0, 100.0), DocSize::new(100.0, 100.0)));
        assert_close(vp.scale(), 0.5);
        let out = vp.output(DocSize::new(200.0, 100.0), DocSize::new(100.0, 100.0));
        assert_rect_close(out.draw_rect, ViewRect::new(0.0, 25.0, 100.0, 50.0));
    }

    #[test]
    fn fit_tall_image_into_square_window() {
        let mut vp = Viewport::new();
        assert!(vp.fit(DocSize::new(100.0, 200.0), DocSize::new(100.0, 100.0)));
        assert_close(vp.scale(), 0.5);
        let out = vp.output(DocSize::new(100.0, 200.0), DocSize::new(100.0, 100.0));
        assert_rect_close(out.draw_rect, ViewRect::new(25.0, 0.0, 50.0, 100.0));
    }

    #[test]
    fn fit_small_image_into_larger_window_upscales() {
        let mut vp = Viewport::new();
        assert!(vp.fit(DocSize::new(100.0, 50.0), DocSize::new(400.0, 400.0)));
        assert_close(vp.scale(), 4.0);
        let out = vp.output(DocSize::new(100.0, 50.0), DocSize::new(400.0, 400.0));
        assert_rect_close(out.draw_rect, ViewRect::new(0.0, 100.0, 400.0, 200.0));
    }

    #[test]
    fn fit_large_image_into_smaller_window_downsizes() {
        let mut vp = Viewport::new();
        assert!(vp.fit(DocSize::new(2000.0, 1000.0), DocSize::new(800.0, 600.0)));
        assert_close(vp.scale(), 0.4);
        let out = vp.output(DocSize::new(2000.0, 1000.0), DocSize::new(800.0, 600.0));
        assert_rect_close(out.draw_rect, ViewRect::new(0.0, 100.0, 800.0, 400.0));
    }

    #[test]
    fn zoom_at_cursor_keeps_document_point_under_cursor() {
        let doc_size = DocSize::new(400.0, 300.0);
        let view_size = DocSize::new(800.0, 600.0);
        let mut vp = Viewport::new();
        assert!(vp.fit(doc_size, view_size));

        let doc_point = DocPoint::new(123.0, 87.0);
        let before = vp.output(doc_size, view_size);
        let anchor = before.doc_to_view.doc_to_view(doc_point);

        assert!(vp.zoom_at(2.5, anchor, view_size));

        let after = vp.output(doc_size, view_size);
        let mapped = after.doc_to_view.doc_to_view(doc_point);
        assert_close(mapped.x, anchor.x);
        assert_close(mapped.y, anchor.y);
    }

    #[test]
    fn zoom_at_cursor_stays_anchored_after_rotation_and_pan() {
        let doc_size = DocSize::new(400.0, 300.0);
        let view_size = DocSize::new(800.0, 600.0);
        let mut vp = Viewport::new();
        assert!(vp.fit(doc_size, view_size));
        assert!(vp.rotate(90.0));
        assert!(vp.fit(doc_size, view_size));
        assert!(vp.pan_by(37.0, -21.0));

        let doc_point = DocPoint::new(310.0, 42.0);
        let anchor = vp
            .output(doc_size, view_size)
            .doc_to_view
            .doc_to_view(doc_point);
        assert!(vp.zoom_at(0.5, anchor, view_size));

        let mapped = vp
            .output(doc_size, view_size)
            .doc_to_view
            .doc_to_view(doc_point);
        assert_close(mapped.x, anchor.x);
        assert_close(mapped.y, anchor.y);
    }

    #[test]
    fn zoom_scale_is_clamped_to_bounds() {
        let view_size = DocSize::new(100.0, 100.0);
        let mut vp = Viewport::new();
        let center = ViewPoint::new(50.0, 50.0);

        assert!(vp.zoom_at(1_000_000.0, center, view_size));
        assert_close(vp.scale(), MAX_SCALE);
        assert!(vp.zoom_at(2.0, center, view_size));
        assert_close(vp.scale(), MAX_SCALE);

        assert!(vp.zoom_at(1e-9, center, view_size));
        assert_close(vp.scale(), MIN_SCALE);
        assert!(vp.zoom_at(0.1, center, view_size));
        assert_close(vp.scale(), MIN_SCALE);
    }

    #[test]
    fn fit_scale_is_clamped_to_bounds() {
        let view_size = DocSize::new(100.0, 100.0);
        let mut vp = Viewport::new();
        assert!(vp.fit(DocSize::new(100_000.0, 100_000.0), view_size));
        assert_close(vp.scale(), MIN_SCALE);

        let large_view = DocSize::new(100_000.0, 100_000.0);
        assert!(vp.fit(DocSize::new(1.0, 1.0), large_view));
        assert_close(vp.scale(), MAX_SCALE);
    }

    #[test]
    fn rotate_90_swaps_dimensions_and_refits() {
        let doc_size = DocSize::new(200.0, 100.0);
        let view_size = DocSize::new(400.0, 100.0);
        let mut vp = Viewport::new();
        assert!(vp.fit(doc_size, view_size));
        let before = vp.output(doc_size, view_size);
        assert_close(before.draw_rect.width, 200.0);
        assert_close(before.draw_rect.height, 100.0);

        assert!(vp.rotate(90.0));
        assert_eq!(vp.rotation(), Rotation::Deg90);
        assert_eq!(
            Rotation::Deg90.rotated_size(doc_size),
            DocSize::new(100.0, 200.0)
        );

        // Mapping the doc corners reflects a 90-degree clockwise turn.
        let out = vp.output(doc_size, view_size);
        let top_left = out.doc_to_view.doc_to_view(DocPoint::new(0.0, 0.0));
        let top_right = out
            .doc_to_view
            .doc_to_view(DocPoint::new(doc_size.width, 0.0));
        assert_close(top_left.x, 250.0);
        assert_close(top_left.y, -50.0);
        assert_close(top_right.x, 250.0);
        assert_close(top_right.y, 150.0);

        // Fit recalculates from the swapped dimensions.
        assert!(vp.fit(doc_size, view_size));
        assert_close(vp.scale(), 0.5);
        let after = vp.output(doc_size, view_size);
        assert_rect_close(after.draw_rect, ViewRect::new(175.0, 0.0, 50.0, 100.0));
    }

    #[test]
    fn rotate_cycles_through_quarter_turns() {
        let mut vp = Viewport::new();
        for expected in [
            Rotation::Deg90,
            Rotation::Deg180,
            Rotation::Deg270,
            Rotation::Deg0,
        ] {
            assert!(vp.rotate(90.0));
            assert_eq!(vp.rotation(), expected);
        }
        assert!(vp.rotate(-90.0));
        assert_eq!(vp.rotation(), Rotation::Deg270);
    }

    #[test]
    fn actual_size_resets_scale_and_pan_but_keeps_rotation() {
        let doc_size = DocSize::new(200.0, 100.0);
        let view_size = DocSize::new(400.0, 400.0);
        let mut vp = Viewport::new();
        assert!(vp.fit(doc_size, view_size));
        assert!(vp.pan_by(10.0, 20.0));
        assert!(vp.rotate(90.0));
        vp.actual_size();

        assert_close(vp.scale(), 1.0);
        assert_eq!(vp.pan(), ViewPoint::default());
        assert_eq!(vp.rotation(), Rotation::Deg90);

        let out = vp.output(doc_size, view_size);
        assert_rect_close(out.draw_rect, ViewRect::new(150.0, 100.0, 100.0, 200.0));
    }

    #[test]
    fn commands_drive_the_viewport() {
        let doc_size = DocSize::new(400.0, 200.0);
        let view_size = DocSize::new(400.0, 200.0);
        let mut vp = Viewport::new();

        assert!(vp.apply_command(Command::FitToWindow, doc_size, view_size));
        assert_close(vp.scale(), 1.0);

        let anchor = ViewPoint::new(100.0, 100.0);
        assert!(vp.apply_command(
            Command::Zoom {
                factor: 2.0,
                anchor,
            },
            doc_size,
            view_size
        ));
        assert_close(vp.scale(), 2.0);

        let pan_before = vp.pan();
        assert!(vp.apply_command(Command::Pan { dx: 15.0, dy: -5.0 }, doc_size, view_size));
        assert_close(vp.pan().x, pan_before.x + 15.0);
        assert_close(vp.pan().y, pan_before.y - 5.0);

        assert!(vp.apply_command(Command::Rotate { degrees: 90.0 }, doc_size, view_size));
        assert_eq!(vp.rotation(), Rotation::Deg90);

        assert!(vp.apply_command(Command::ActualSize, doc_size, view_size));
        assert_close(vp.scale(), 1.0);
        assert_eq!(vp.pan(), ViewPoint::default());

        assert!(!vp.apply_command(Command::Quit, doc_size, view_size));
    }

    #[test]
    fn zoom_to_sets_absolute_scale_centers_and_clamps() {
        let doc_size = DocSize::new(400.0, 200.0);
        let view_size = DocSize::new(800.0, 600.0);
        let mut vp = Viewport::new();
        assert!(vp.fit(doc_size, view_size));
        assert!(vp.pan_by(30.0, -12.0));

        assert!(vp.apply_command(Command::ZoomTo { scale: 2.4 }, doc_size, view_size));
        assert_close(vp.scale(), 2.4);
        assert_eq!(vp.pan(), ViewPoint::default());

        assert!(vp.zoom_to(1_000.0));
        assert_close(vp.scale(), MAX_SCALE);
        assert!(!vp.zoom_to(0.0));
        assert!(!vp.zoom_to(f64::NAN));
    }

    #[test]
    fn degenerate_sizes_do_not_produce_nan() {
        let mut vp = Viewport::new();
        assert!(!vp.fit(DocSize::new(0.0, 100.0), DocSize::new(100.0, 100.0)));
        assert!(!vp.fit(DocSize::new(100.0, 100.0), DocSize::new(0.0, 100.0)));
        assert!(!vp.zoom_at(2.0, ViewPoint::new(1.0, 1.0), DocSize::new(f64::NAN, 100.0)));

        let out = vp.output(DocSize::new(f64::NAN, 100.0), DocSize::new(100.0, 100.0));
        assert_eq!(out.draw_rect, ViewRect::default());
        assert_eq!(out.doc_to_view, Affine2D::identity());
    }
}
