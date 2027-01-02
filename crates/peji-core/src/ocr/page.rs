//! Whole-page OCR tiling, coordinate mapping, overlap deduplication and
//! text-layer priority rules. No UI or model download dependencies live here.

use core_types::{Affine2D, DocPoint, DocRect, DocSize, TextDirection, TextSpan};

use super::{OcrError, OcrImageRegion};

/// Default detector tile overlap divisor: `limit_side_len / 8` (120 px for
/// PP-OCR's 960 px limit).
const TILE_OVERLAP_DIVISOR: u32 = 8;

/// One pixel-space tile cut from the page image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OcrTile {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl OcrTile {
    pub fn x1(self) -> u32 {
        self.x.saturating_add(self.width)
    }

    pub fn y1(self) -> u32 {
        self.y.saturating_add(self.height)
    }
}

/// Stage reported while whole-page OCR runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OcrPageStage {
    Detecting,
    Recognizing,
}

/// Progress snapshot for one whole-page OCR job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OcrPageProgress {
    pub stage: OcrPageStage,
    pub completed: usize,
    pub total: usize,
}

/// Whether the current document should run whole-page OCR.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageOcrDecision {
    Eligible,
    HasNativeTextLayer,
    SvgUnsupported,
}

/// Native vector text layers always win over OCR; raster pages and scanned
/// PDF pages without a text layer are eligible.
pub fn page_ocr_decision(
    is_svg: bool,
    is_pdf: bool,
    has_native_text_layer: bool,
) -> PageOcrDecision {
    if (is_svg || is_pdf) && has_native_text_layer {
        return PageOcrDecision::HasNativeTextLayer;
    }
    if is_svg {
        return PageOcrDecision::SvgUnsupported;
    }
    PageOcrDecision::Eligible
}

/// A detected text-line box in image pixel coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OcrLineBox {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub score: f32,
}

impl OcrLineBox {
    pub fn width(self) -> f32 {
        (self.x1 - self.x0).max(0.0)
    }

    pub fn height(self) -> f32 {
        (self.y1 - self.y0).max(0.0)
    }

    pub fn center_y(self) -> f32 {
        (self.y0 + self.y1) * 0.5
    }

    pub fn clamped(self, image_width: u32, image_height: u32) -> Self {
        let max_x = image_width as f32;
        let max_y = image_height as f32;
        Self {
            x0: self.x0.clamp(0.0, max_x),
            y0: self.y0.clamp(0.0, max_y),
            x1: self.x1.clamp(0.0, max_x),
            y1: self.y1.clamp(0.0, max_y),
            score: self.score,
        }
    }
}

/// Split an image into detector-sized tiles with an overlap band so text lines
/// crossing tile boundaries are seen by both neighbours.
pub fn plan_ocr_tiles(width: u32, height: u32, max_side: usize) -> Vec<OcrTile> {
    if width == 0 || height == 0 {
        return Vec::new();
    }
    let tile = u32::try_from(max_side)
        .unwrap_or(u32::MAX)
        .clamp(32, u32::MAX);
    let overlap = (tile / TILE_OVERLAP_DIVISOR)
        .max(1)
        .min((tile / 2).max(1));
    let x_ranges = axis_ranges(width, tile, overlap);
    let y_ranges = axis_ranges(height, tile, overlap);
    let mut tiles = Vec::with_capacity(x_ranges.len() * y_ranges.len());
    for (y, y_end) in &y_ranges {
        for (x, x_end) in &x_ranges {
            tiles.push(OcrTile {
                x: *x,
                y: *y,
                width: x_end - x,
                height: y_end - y,
            });
        }
    }
    tiles
}

fn axis_ranges(length: u32, tile: u32, overlap: u32) -> Vec<(u32, u32)> {
    if length == 0 {
        return Vec::new();
    }
    if length <= tile {
        return vec![(0, length)];
    }
    let stride = tile.saturating_sub(overlap).max(1);
    let mut starts = vec![0_u32];
    let mut next = stride;
    while next.saturating_add(tile) < length {
        starts.push(next);
        next = next.saturating_add(stride);
    }
    let last = length - tile;
    if starts.last().copied() != Some(last) {
        starts.push(last);
    }
    starts
        .into_iter()
        .map(|start| (start, start.saturating_add(tile).min(length)))
        .collect()
}

/// Merge duplicate / clipped detections from overlapping tiles into one box
/// per text line. Boxes merge when they overlap vertically by at least half of
/// the smaller box height and overlap or nearly touch horizontally.
pub fn merge_line_boxes(boxes: Vec<OcrLineBox>) -> Vec<OcrLineBox> {
    let mut boxes: Vec<OcrLineBox> = boxes
        .into_iter()
        .filter(|bbox| {
            bbox.x0.is_finite()
                && bbox.y0.is_finite()
                && bbox.x1.is_finite()
                && bbox.y1.is_finite()
                && bbox.x1 > bbox.x0
                && bbox.y1 > bbox.y0
        })
        .collect();
    loop {
        let mut merged = false;
        'search: for left in 0..boxes.len() {
            for right in (left + 1)..boxes.len() {
                if should_merge(&boxes[left], &boxes[right]) {
                    let a = boxes[left];
                    let b = boxes[right];
                    boxes[left] = OcrLineBox {
                        x0: a.x0.min(b.x0),
                        y0: a.y0.min(b.y0),
                        x1: a.x1.max(b.x1),
                        y1: a.y1.max(b.y1),
                        score: a.score.max(b.score),
                    };
                    boxes.remove(right);
                    merged = true;
                    break 'search;
                }
            }
        }
        if !merged {
            break;
        }
    }
    boxes.sort_by(|a, b| {
        a.center_y()
            .total_cmp(&b.center_y())
            .then_with(|| a.x0.total_cmp(&b.x0))
    });
    boxes
}

fn should_merge(a: &OcrLineBox, b: &OcrLineBox) -> bool {
    let min_height = a.height().min(b.height()).max(1.0);
    let vertical_overlap = (a.y1.min(b.y1) - a.y0.max(b.y0)).max(0.0);
    if vertical_overlap < min_height * 0.5 {
        return false;
    }
    let horizontal_gap = (a.x0.max(b.x0) - a.x1.min(b.x1)).max(0.0);
    horizontal_gap <= min_height * 0.5
}

/// Map a pixel-space line box into `DocSpace`.
pub fn pixel_box_to_doc_rect(
    bbox: OcrLineBox,
    image_width: u32,
    image_height: u32,
    doc_size: DocSize,
) -> DocRect {
    if image_width == 0 || image_height == 0 {
        return DocRect::default();
    }
    let scale_x = doc_size.width / f64::from(image_width);
    let scale_y = doc_size.height / f64::from(image_height);
    DocRect::new(
        f64::from(bbox.x0) * scale_x,
        f64::from(bbox.y0) * scale_y,
        f64::from(bbox.width()) * scale_x,
        f64::from(bbox.height()) * scale_y,
    )
}

/// Full tiled whole-page OCR pipeline. Detection and recognition are supplied
/// as callbacks so the orchestration, coordinate mapping, overlap merging,
/// progress reporting and cancellation are testable without model downloads.
#[allow(clippy::too_many_arguments)]
pub fn recognize_page_with<D, R>(
    region: &OcrImageRegion<'_>,
    doc_size: DocSize,
    detector_limit_side_len: usize,
    progress: &mut dyn FnMut(OcrPageProgress),
    cancelled: &dyn Fn() -> bool,
    mut detect: D,
    mut recognize: R,
) -> Result<Vec<TextSpan>, OcrError>
where
    D: FnMut(OcrTile, &OcrImageRegion<'_>) -> Result<Vec<OcrLineBox>, OcrError>,
    R: FnMut(&OcrImageRegion<'_>, OcrLineBox) -> Result<Option<(String, f32)>, OcrError>,
{
    region.validate()?;
    if region.width == 0 || region.height == 0 {
        return Ok(Vec::new());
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

    let tiles = plan_ocr_tiles(region.width, region.height, detector_limit_side_len);
    if tiles.is_empty() {
        return Ok(Vec::new());
    }

    let mut raw_boxes = Vec::new();
    let total_tiles = tiles.len();
    for (index, tile) in tiles.iter().copied().enumerate() {
        if cancelled() {
            return Err(OcrError::PageCancelled);
        }
        let tile_boxes = if tile.x == 0
            && tile.y == 0
            && tile.width == region.width
            && tile.height == region.height
        {
            detect(tile, region)?
        } else {
            let tile_rgba = crop_tile_rgba(region, tile);
            let tile_region = OcrImageRegion {
                width: tile.width,
                height: tile.height,
                rgba: &tile_rgba,
            };
            detect(tile, &tile_region)?
        };
        for bbox in tile_boxes {
            raw_boxes.push(OcrLineBox {
                x0: bbox.x0 + tile.x as f32,
                y0: bbox.y0 + tile.y as f32,
                x1: bbox.x1 + tile.x as f32,
                y1: bbox.y1 + tile.y as f32,
                score: bbox.score,
            });
        }
        progress(OcrPageProgress {
            stage: OcrPageStage::Detecting,
            completed: index + 1,
            total: total_tiles,
        });
    }

    let boxes: Vec<OcrLineBox> = merge_line_boxes(raw_boxes)
        .into_iter()
        .map(|bbox| bbox.clamped(region.width, region.height))
        .filter(|bbox| bbox.x1 > bbox.x0 && bbox.y1 > bbox.y0)
        .collect();
    if boxes.is_empty() {
        return Ok(Vec::new());
    }

    let total_lines = boxes.len();
    let mut spans = Vec::new();
    for (index, line) in boxes.into_iter().enumerate() {
        if cancelled() {
            return Err(OcrError::PageCancelled);
        }
        if let Some((text, confidence)) = recognize(region, line)?
            && !text.trim().is_empty()
        {
            let rect = pixel_box_to_doc_rect(line, region.width, region.height, doc_size);
            let polygon = vec![
                DocPoint::new(rect.x, rect.y),
                DocPoint::new(rect.x + rect.width, rect.y),
                DocPoint::new(rect.x + rect.width, rect.y + rect.height),
                DocPoint::new(rect.x, rect.y + rect.height),
            ];
            spans.push(TextSpan {
                text,
                bbox: rect,
                polygon,
                matrix: Affine2D::identity(),
                direction: TextDirection::Ltr,
                confidence,
            });
        }
        progress(OcrPageProgress {
            stage: OcrPageStage::Recognizing,
            completed: index + 1,
            total: total_lines,
        });
    }
    Ok(spans)
}

fn crop_tile_rgba(region: &OcrImageRegion<'_>, tile: OcrTile) -> Vec<u8> {
    let src_w = region.width as usize;
    let tile_w = tile.width as usize;
    let tile_h = tile.height as usize;
    let mut out = Vec::with_capacity(tile_w.saturating_mul(tile_h).saturating_mul(4));
    for row in 0..tile_h {
        let start = ((tile.y as usize + row) * src_w + tile.x as usize) * 4;
        let end = start + tile_w * 4;
        if let Some(bytes) = region.rgba.get(start..end) {
            out.extend_from_slice(bytes);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(x0: f32, y0: f32, x1: f32, y1: f32) -> OcrLineBox {
        OcrLineBox {
            x0,
            y0,
            x1,
            y1,
            score: 0.9,
        }
    }

    #[test]
    fn tile_plan_covers_page_with_overlap_and_respects_limit() {
        let tiles = plan_ocr_tiles(2000, 1500, 960);
        assert!(tiles.len() > 1);
        for tile in &tiles {
            assert!(tile.width <= 960, "{tile:?}");
            assert!(tile.height <= 960, "{tile:?}");
            assert!(tile.x + tile.width <= 2000);
            assert!(tile.y + tile.height <= 1500);
        }
        // Every page pixel is covered by at least one tile.
        for y in [0, 400, 749, 1499] {
            for x in [0, 500, 999, 1999] {
                assert!(
                    tiles.iter().any(|t| {
                        x >= t.x && x < t.x + t.width && y >= t.y && y < t.y + t.height
                    }),
                    "pixel ({x},{y}) not covered"
                );
            }
        }
        // Adjacent tiles on each axis overlap when the page exceeds one tile.
        let xs: Vec<_> = tiles.iter().map(|t| (t.x, t.x + t.width)).collect();
        assert!(xs.windows(2).any(|pair| pair[1].0 < pair[0].1));

        let single = plan_ocr_tiles(800, 600, 960);
        assert_eq!(
            single,
            vec![OcrTile {
                x: 0,
                y: 0,
                width: 800,
                height: 600
            }]
        );
        assert!(plan_ocr_tiles(0, 100, 960).is_empty());
    }

    #[test]
    fn overlap_duplicates_and_clipped_fragments_merge_on_one_line() {
        let merged = merge_line_boxes(vec![
            line(10.0, 10.0, 100.0, 30.0),
            line(80.0, 11.0, 180.0, 31.0), // duplicate / clipped fragment from next tile
            line(10.0, 80.0, 90.0, 100.0), // different line stays separate
            line(500.0, 10.0, 560.0, 30.0), // far column on first line stays separate
        ]);
        assert_eq!(merged.len(), 3);
        assert!(merged.iter().any(|b| {
            (b.x0 - 10.0).abs() < 1e-3
                && (b.x1 - 180.0).abs() < 1e-3
                && (b.y0 - 10.0).abs() < 1e-3
        }));
    }

    #[test]
    fn tiled_pipeline_maps_coordinates_and_deduplicates_overlap() {
        // 200x64 with limit 128 -> two horizontal tiles overlapping at x=72..128.
        let rgba = vec![255_u8; 200 * 64 * 4];
        let region = OcrImageRegion {
            width: 200,
            height: 64,
            rgba: &rgba,
        };
        let mut progress = Vec::new();
        let mut recognize_calls = 0;
        let spans = recognize_page_with(
            &region,
            DocSize::new(400.0, 128.0), // 2x doc scale
            128,
            &mut |update| progress.push(update),
            &|| false,
            |tile, _tile_region| {
                if tile.x == 0 {
                    Ok(vec![line(80.0, 10.0, 126.0, 30.0)])
                } else {
                    Ok(vec![line(0.0, 10.0, 60.0, 30.0)])
                }
            },
            |_full_region, bbox| {
                recognize_calls += 1;
                assert!((bbox.x0 - 72.0).abs() < 1e-3, "bbox: {bbox:?}");
                assert!((bbox.x1 - 132.0).abs() < 1e-3, "bbox: {bbox:?}");
                Ok(Some(("合并行".to_string(), 0.95)))
            },
        )
        .expect("page recognition should succeed");
        assert_eq!(recognize_calls, 1, "overlapping boxes must be deduplicated");
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].text, "合并行");
        let bbox = spans[0].bbox;
        assert!((bbox.x - 144.0).abs() < 1e-3, "bbox: {bbox:?}");
        assert!((bbox.width - 120.0).abs() < 1e-3, "bbox: {bbox:?}");
        assert!((bbox.height - 40.0).abs() < 1e-3, "bbox: {bbox:?}");
        assert_eq!(
            progress.first(),
            Some(&OcrPageProgress {
                stage: OcrPageStage::Detecting,
                completed: 1,
                total: 2
            })
        );
        assert_eq!(
            progress.last(),
            Some(&OcrPageProgress {
                stage: OcrPageStage::Recognizing,
                completed: 1,
                total: 1
            })
        );
    }

    #[test]
    fn tiled_pipeline_cancels_between_tiles() {
        let rgba = vec![255_u8; 200 * 64 * 4];
        let region = OcrImageRegion {
            width: 200,
            height: 64,
            rgba: &rgba,
        };
        let cancelled = std::cell::Cell::new(false);
        let mut progress_calls = 0;
        let error = recognize_page_with(
            &region,
            DocSize::new(200.0, 64.0),
            128,
            &mut |update| {
                progress_calls += 1;
                if update.stage == OcrPageStage::Detecting && update.completed == 1 {
                    cancelled.set(true);
                }
            },
            &|| cancelled.get(),
            |_tile, _region| Ok(Vec::new()),
            |_region, _bbox| Ok(None),
        )
        .expect_err("cancelled page OCR must stop");
        assert!(matches!(error, OcrError::PageCancelled));
        assert_eq!(progress_calls, 1);
    }

    #[test]
    fn native_text_layers_take_priority_over_ocr() {
        assert_eq!(
            page_ocr_decision(false, false, false),
            PageOcrDecision::Eligible
        );
        assert_eq!(
            page_ocr_decision(false, true, false),
            PageOcrDecision::Eligible
        );
        assert_eq!(
            page_ocr_decision(false, true, true),
            PageOcrDecision::HasNativeTextLayer
        );
        assert_eq!(
            page_ocr_decision(true, false, true),
            PageOcrDecision::HasNativeTextLayer
        );
        assert_eq!(
            page_ocr_decision(true, false, false),
            PageOcrDecision::SvgUnsupported
        );
    }
}
