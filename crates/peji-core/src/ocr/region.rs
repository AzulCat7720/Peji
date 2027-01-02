//! Region cropping and region-local -> `DocSpace` coordinate conversion for
//! OCR results.

use core_types::{Affine2D, DocPoint, DocRect, DocSize, TextSpan};

use super::OcrError;

/// Pixel buffer cropped from a document image for one OCR request.
#[derive(Debug, Clone)]
pub struct CroppedOcrRegion {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// `DocSpace` coordinate of the crop's top-left pixel.
    pub origin: DocPoint,
    /// `DocSpace` units per crop pixel along X/Y.
    pub scale_x: f64,
    pub scale_y: f64,
    /// Actual `DocSpace` rectangle covered by the crop.
    pub selection_rect: DocRect,
}

/// Crop the intersection of `selection` (`DocSpace`) with the document from a
/// raster image of `image_width` x `image_height` pixels covering `doc_size`.
///
/// Returns `Ok(None)` for empty/out-of-bounds selections.
pub fn crop_doc_region(
    rgba: &[u8],
    image_width: u32,
    image_height: u32,
    doc_size: DocSize,
    selection: DocRect,
) -> Result<Option<CroppedOcrRegion>, OcrError> {
    if image_width == 0 || image_height == 0 {
        return Ok(None);
    }
    let expected = (image_width as usize)
        .checked_mul(image_height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| OcrError::InvalidInput("image dimensions overflow".to_string()))?;
    if rgba.len() != expected {
        return Err(OcrError::InvalidInput(format!(
            "expected {expected} RGBA bytes for {image_width}x{image_height}, got {}",
            rgba.len()
        )));
    }
    if !doc_size.width.is_finite()
        || !doc_size.height.is_finite()
        || doc_size.width <= 0.0
        || doc_size.height <= 0.0
    {
        return Err(OcrError::InvalidInput(
            "document size must be positive and finite".to_string(),
        ));
    }
    if !selection.x.is_finite()
        || !selection.y.is_finite()
        || !selection.width.is_finite()
        || !selection.height.is_finite()
        || selection.width <= 0.0
        || selection.height <= 0.0
    {
        return Ok(None);
    }

    let doc_x0 = selection.x.clamp(0.0, doc_size.width);
    let doc_y0 = selection.y.clamp(0.0, doc_size.height);
    let doc_x1 = (selection.x + selection.width).clamp(0.0, doc_size.width);
    let doc_y1 = (selection.y + selection.height).clamp(0.0, doc_size.height);
    if doc_x1 <= doc_x0 || doc_y1 <= doc_y0 {
        return Ok(None);
    }

    let px_per_doc_x = f64::from(image_width) / doc_size.width;
    let px_per_doc_y = f64::from(image_height) / doc_size.height;
    let max_x = f64::from(image_width.saturating_sub(1));
    let max_y = f64::from(image_height.saturating_sub(1));
    let px0 = (doc_x0 * px_per_doc_x).floor().clamp(0.0, max_x) as u32;
    let py0 = (doc_y0 * px_per_doc_y).floor().clamp(0.0, max_y) as u32;
    let px1 = ((doc_x1 * px_per_doc_x).ceil() as u32).clamp(px0 + 1, image_width);
    let py1 = ((doc_y1 * px_per_doc_y).ceil() as u32).clamp(py0 + 1, image_height);

    let crop_w = px1 - px0;
    let crop_h = py1 - py0;
    let mut out = Vec::with_capacity(crop_w as usize * crop_h as usize * 4);
    for y in py0..py1 {
        let row_start = ((y * image_width + px0) * 4) as usize;
        let row_end = row_start + crop_w as usize * 4;
        out.extend_from_slice(&rgba[row_start..row_end]);
    }

    let scale_x = doc_size.width / f64::from(image_width);
    let scale_y = doc_size.height / f64::from(image_height);
    let origin = DocPoint::new(f64::from(px0) * scale_x, f64::from(py0) * scale_y);
    let selection_rect = DocRect::new(
        origin.x,
        origin.y,
        f64::from(crop_w) * scale_x,
        f64::from(crop_h) * scale_y,
    );
    Ok(Some(CroppedOcrRegion {
        width: crop_w,
        height: crop_h,
        rgba: out,
        origin,
        scale_x,
        scale_y,
        selection_rect,
    }))
}

/// Convert region-local OCR [`TextSpan`]s into `DocSpace`.
///
/// `origin` is the `DocSpace` point of the region's top-left pixel and
/// `scale_x`/`scale_y` are `DocSpace` units per region pixel. The returned
/// spans keep `matrix = identity` like PDF/SVG spans; the UI overlay applies
/// the viewport's active `doc_to_view` matrix.
pub fn map_region_spans_to_doc_space(
    spans: Vec<TextSpan>,
    origin: DocPoint,
    scale_x: f64,
    scale_y: f64,
) -> Vec<TextSpan> {
    let map_point =
        |point: DocPoint| DocPoint::new(origin.x + point.x * scale_x, origin.y + point.y * scale_y);
    spans
        .into_iter()
        .map(|mut span| {
            let corners = [
                DocPoint::new(span.bbox.x, span.bbox.y),
                DocPoint::new(span.bbox.x + span.bbox.width, span.bbox.y),
                DocPoint::new(
                    span.bbox.x + span.bbox.width,
                    span.bbox.y + span.bbox.height,
                ),
                DocPoint::new(span.bbox.x, span.bbox.y + span.bbox.height),
            ];
            let mapped: Vec<DocPoint> = corners.into_iter().map(map_point).collect();
            let min_x = mapped
                .iter()
                .map(|point| point.x)
                .fold(f64::INFINITY, f64::min);
            let max_x = mapped
                .iter()
                .map(|point| point.x)
                .fold(f64::NEG_INFINITY, f64::max);
            let min_y = mapped
                .iter()
                .map(|point| point.y)
                .fold(f64::INFINITY, f64::min);
            let max_y = mapped
                .iter()
                .map(|point| point.y)
                .fold(f64::NEG_INFINITY, f64::max);
            span.bbox = DocRect::new(
                min_x.min(max_x),
                min_y.min(max_y),
                (max_x - min_x).abs(),
                (max_y - min_y).abs(),
            );
            if span.polygon.is_empty() {
                span.polygon = mapped;
            } else {
                span.polygon = span.polygon.into_iter().map(map_point).collect();
            }
            span.matrix = Affine2D::identity();
            span
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_types::TextDirection;

    fn sample_span() -> TextSpan {
        TextSpan {
            text: "Hi".to_string(),
            bbox: DocRect::new(10.0, 20.0, 30.0, 15.0),
            polygon: vec![
                DocPoint::new(10.0, 20.0),
                DocPoint::new(40.0, 20.0),
                DocPoint::new(40.0, 35.0),
                DocPoint::new(10.0, 35.0),
            ],
            matrix: Affine2D::identity(),
            direction: TextDirection::Ltr,
            confidence: 0.9,
        }
    }

    #[test]
    fn region_spans_map_to_docspace_with_origin_and_scale() {
        let mapped = map_region_spans_to_doc_space(
            vec![sample_span()],
            DocPoint::new(100.0, 50.0),
            2.0,
            3.0,
        );
        assert_eq!(mapped.len(), 1);
        let span = &mapped[0];
        assert_eq!(span.text, "Hi");
        assert_eq!(span.bbox, DocRect::new(120.0, 110.0, 60.0, 45.0));
        assert_eq!(span.polygon[0], DocPoint::new(120.0, 110.0));
        assert_eq!(span.polygon[2], DocPoint::new(180.0, 155.0));
        assert_eq!(span.matrix, Affine2D::identity());
        assert_eq!(span.confidence, 0.9);
    }

    #[test]
    fn crop_doc_region_returns_mapping_and_clamps_to_document() {
        let mut rgba = vec![0_u8; 4 * 4 * 4];
        for y in 0..4u32 {
            for x in 0..4u32 {
                let idx = ((y * 4 + x) * 4) as usize;
                rgba[idx] = (x * 50) as u8;
                rgba[idx + 1] = (y * 60) as u8;
                rgba[idx + 2] = 7;
                rgba[idx + 3] = 255;
            }
        }
        let crop = crop_doc_region(
            &rgba,
            4,
            4,
            DocSize::new(40.0, 20.0),
            DocRect::new(-5.0, 5.0, 25.0, 10.0),
        )
        .unwrap()
        .expect("overlapping selection should crop");
        assert_eq!((crop.width, crop.height), (2, 2));
        assert_eq!(crop.rgba.len(), 2 * 2 * 4);
        assert_eq!(crop.origin, DocPoint::new(0.0, 5.0));
        assert_eq!(crop.scale_x, 10.0);
        assert_eq!(crop.scale_y, 5.0);
        assert_eq!(crop.selection_rect, DocRect::new(0.0, 5.0, 20.0, 10.0));

        let empty = crop_doc_region(
            &rgba,
            4,
            4,
            DocSize::new(40.0, 20.0),
            DocRect::new(50.0, 50.0, 10.0, 10.0),
        )
        .unwrap();
        assert!(empty.is_none());
    }

    #[test]
    fn crop_rejects_invalid_pixel_buffer() {
        let error = crop_doc_region(
            &[0, 1, 2],
            2,
            2,
            DocSize::new(10.0, 10.0),
            DocRect::new(0.0, 0.0, 5.0, 5.0),
        )
        .unwrap_err();
        assert!(matches!(error, OcrError::InvalidInput(_)));
    }
}
