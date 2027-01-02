//! PDF coordinate conversion into the unified `DocSpace`.
//!
//! PDFium reports page coordinates with the origin at the bottom-left and Y
//! increasing upward. Peji's `DocSpace` uses a top-left origin with Y increasing
//! downward. All conversion lives here so UI code never hardcodes Y flips.

use core_types::{Affine2D, DocPoint, DocRect, TextDirection, TextSpan};

/// Convert a point from PDF page space (points, bottom-left origin) into `DocSpace`.
pub fn pdf_point_to_doc_point(x: f64, y: f64, page_height: f64) -> DocPoint {
    DocPoint::new(x, page_height - y)
}

/// Convert a PDFium character/word rectangle into a `DocRect` in `DocSpace`.
///
/// PDFium returns `left`, `bottom`, `right`, `top` in bottom-left origin page
/// coordinates; `DocSpace` uses the top-left origin, so the rectangle's Y is
/// flipped around `page_height`.
pub fn pdf_rect_to_doc_rect(
    left: f64,
    bottom: f64,
    right: f64,
    top: f64,
    page_height: f64,
) -> DocRect {
    if !left.is_finite()
        || !bottom.is_finite()
        || !right.is_finite()
        || !top.is_finite()
        || !page_height.is_finite()
    {
        return DocRect::default();
    }
    let x0 = left.min(right);
    let x1 = left.max(right);
    let y0 = bottom.min(top);
    let y1 = bottom.max(top);
    DocRect::new(
        x0,
        page_height - y1,
        (x1 - x0).max(0.0),
        (y1 - y0).max(0.0),
    )
}

/// Build a [`TextSpan`] in `DocSpace` from a PDFium text box (points).
pub fn pdf_text_span(
    text: impl Into<String>,
    left: f64,
    bottom: f64,
    right: f64,
    top: f64,
    page_height: f64,
) -> Option<TextSpan> {
    if !left.is_finite()
        || !bottom.is_finite()
        || !right.is_finite()
        || !top.is_finite()
        || !page_height.is_finite()
        || page_height <= 0.0
    {
        return None;
    }
    let bbox = pdf_rect_to_doc_rect(left, bottom, right, top, page_height);
    if bbox.width <= 0.0 || bbox.height <= 0.0 {
        return None;
    }
    let polygon = vec![
        DocPoint::new(bbox.x, bbox.y),
        DocPoint::new(bbox.x + bbox.width, bbox.y),
        DocPoint::new(bbox.x + bbox.width, bbox.y + bbox.height),
        DocPoint::new(bbox.x, bbox.y + bbox.height),
    ];
    Some(TextSpan {
        text: text.into(),
        bbox,
        polygon,
        // Bbox and polygon are already in DocSpace; the active viewport's
        // doc_to_view matrix is applied by the UI overlay/hit-testing pipeline.
        matrix: Affine2D::identity(),
        direction: TextDirection::Ltr,
        confidence: 1.0,
    })
}

/// Convenience wrapper for one PDFium character.
pub fn pdf_char_to_text_span(
    ch: char,
    left: f64,
    bottom: f64,
    right: f64,
    top: f64,
    page_height: f64,
) -> Option<TextSpan> {
    pdf_text_span(ch.to_string(), left, bottom, right, top, page_height)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_close(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() < 1e-9,
            "expected {expected}, got {actual}"
        );
    }

    #[test]
    fn pdf_point_conversion_flips_y_axis() {
        let doc = pdf_point_to_doc_point(10.0, 700.0, 792.0);
        assert_close(doc.x, 10.0);
        assert_close(doc.y, 92.0);

        let bottom_left = pdf_point_to_doc_point(0.0, 0.0, 792.0);
        assert_eq!(bottom_left, DocPoint::new(0.0, 792.0));
    }

    #[test]
    fn pdf_rect_conversion_flips_y_axis_and_preserves_size() {
        let rect = pdf_rect_to_doc_rect(72.0, 680.0, 300.0, 720.0, 792.0);
        assert_close(rect.x, 72.0);
        assert_close(rect.y, 72.0);
        assert_close(rect.width, 228.0);
        assert_close(rect.height, 40.0);

        let normalized = pdf_rect_to_doc_rect(300.0, 720.0, 72.0, 680.0, 792.0);
        assert_eq!(normalized, rect);
    }

    #[test]
    fn pdf_char_span_is_in_docspace_with_consistent_polygon() {
        let span = pdf_char_to_text_span('中', 10.0, 700.0, 22.0, 712.0, 792.0)
            .expect("valid character box should produce a span");
        assert_eq!(span.text, "中");
        assert_eq!(span.bbox, DocRect::new(10.0, 80.0, 12.0, 12.0));
        assert_eq!(span.polygon.len(), 4);
        assert_eq!(span.polygon[0], DocPoint::new(10.0, 80.0));
        assert_eq!(span.polygon[1], DocPoint::new(22.0, 80.0));
        assert_eq!(span.polygon[2], DocPoint::new(22.0, 92.0));
        assert_eq!(span.polygon[3], DocPoint::new(10.0, 92.0));
        assert_eq!(span.matrix, Affine2D::identity());
        assert_eq!(span.direction, TextDirection::Ltr);
        assert_close(f64::from(span.confidence), 1.0);
    }

    #[test]
    fn invalid_rect_does_not_produce_a_span() {
        assert!(pdf_char_to_text_span('x', 10.0, 10.0, 10.0, 20.0, 792.0).is_none());
        assert!(pdf_char_to_text_span('x', f64::NAN, 0.0, 1.0, 1.0, 792.0).is_none());
        assert!(pdf_char_to_text_span('x', 0.0, 0.0, 1.0, 1.0, 0.0).is_none());
    }
}
