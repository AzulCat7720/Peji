//! PP-OCRv6 Tiny inference backend (detection + recognition) on pure-Rust RTen.
//!
//! The official PaddlePaddle ONNX exports are loaded directly with `rten`.
//! Pre/post-processing follows the model metadata (`inference.yml`):
//! * Detection: BGR, ImageNet mean/std, max side 960 rounded to 32 px, DB
//!   probability map threshold 0.2, box threshold 0.4, unclip ratio 1.4.
//! * Recognition: BGR height 48, `(x/255 - 0.5)/0.5`, CTC greedy decode over
//!   the 6,906 classes (blank + 6,904 dict chars + space).
//!
//! All returned boxes/text use **region-local pixel coordinates** as required
//! by [`OcrBackend`]; callers map them into `DocSpace`.

use std::collections::VecDeque;
use std::fs;
use std::path::Path;

use core_types::{DocPoint, DocRect, TextDirection, TextSpan};
use rten::{Model, ValueView};

use super::{
    OcrBackend, OcrError, OcrImageRegion, OcrPlan, backend::filter_spans_by_confidence,
    storage::plan_directory,
};

/// Default minimum average character confidence for emitted OCR spans.
pub const DEFAULT_OCR_CONFIDENCE_THRESHOLD: f32 = 0.5;

const DET_LIMIT_SIDE_LEN: usize = 960;
const DET_MEAN: [f32; 3] = [0.485, 0.456, 0.406];
const DET_STD: [f32; 3] = [0.229, 0.224, 0.225];
const DET_THRESH: f32 = 0.2;
const DET_BOX_THRESH: f32 = 0.4;
const DET_UNCLIP_RATIO: f32 = 1.4;
const DET_MIN_COMPONENT_PIXELS: usize = 4;

const REC_HEIGHT: usize = 48;
const REC_MAX_WIDTH: usize = 3200;

/// One detected text-line box in region-local pixel coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
struct DetectionBox {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    score: f32,
}

/// Pure-Rust PP-OCRv6 Tiny backend (Chinese + English).
pub struct PpOcrBackend {
    det: Model,
    rec: Model,
    dictionary: Vec<String>,
    min_confidence: f32,
    id: String,
}

impl PpOcrBackend {
    /// Load the scheme's `det.onnx`, `rec.onnx` and dictionary file from
    /// `<models_root>/<plan.id>/`.
    pub fn load(plan: &OcrPlan, models_root: &Path, min_confidence: f32) -> Result<Self, OcrError> {
        let dir = plan_directory(models_root, plan);
        let det_path = find_plan_file(plan, &dir, "det.onnx", "det")?;
        let rec_path = find_plan_file(plan, &dir, "rec.onnx", "rec")?;
        let dict_path = find_plan_file(plan, &dir, "dict.yml", "dict")?;
        Self::load_from_paths(
            plan.id.clone(),
            &det_path,
            &rec_path,
            &dict_path,
            min_confidence,
        )
    }

    /// Load explicit model/dictionary paths (also used by local tests).
    pub fn load_from_paths(
        id: impl Into<String>,
        det_path: &Path,
        rec_path: &Path,
        dict_path: &Path,
        min_confidence: f32,
    ) -> Result<Self, OcrError> {
        let det = Model::load_file(det_path).map_err(|error| {
            OcrError::Backend(format!(
                "failed to load detection ONNX '{}': {error}",
                det_path.display()
            ))
        })?;
        let rec = Model::load_file(rec_path).map_err(|error| {
            OcrError::Backend(format!(
                "failed to load recognition ONNX '{}': {error}",
                rec_path.display()
            ))
        })?;
        let dict_text = fs::read_to_string(dict_path).map_err(|error| OcrError::Io {
            path: dict_path.to_path_buf(),
            message: error.to_string(),
        })?;
        let dictionary = parse_character_dict(&dict_text);
        if dictionary.is_empty() {
            return Err(OcrError::Backend(format!(
                "OCR dictionary '{}' is empty",
                dict_path.display()
            )));
        }
        if det.input_ids().is_empty()
            || det.output_ids().is_empty()
            || rec.input_ids().is_empty()
            || rec.output_ids().is_empty()
        {
            return Err(OcrError::Backend(format!(
                "OCR model '{}' has no input/output nodes",
                det_path.display()
            )));
        }
        Ok(Self {
            det,
            rec,
            dictionary,
            min_confidence,
            id: id.into(),
        })
    }

    pub fn min_confidence(&self) -> f32 {
        self.min_confidence
    }

    fn detect_boxes(&self, region: &OcrImageRegion<'_>) -> Result<Vec<DetectionBox>, OcrError> {
        let prepared = preprocess_detection(region);
        let input = ValueView::from_shape([1, 3, prepared.height, prepared.width], &prepared.data)
            .map_err(|error| {
                OcrError::Backend(format!("invalid detection input shape: {error}"))
            })?;
        let [output] = self
            .det
            .run_n(
                vec![(self.det.input_ids()[0], input.into())],
                [self.det.output_ids()[0]],
                None,
            )
            .map_err(|error| OcrError::Backend(format!("detection inference failed: {error}")))?;
        let (shape, data): ([usize; 4], Vec<f32>) = output
            .into_shape_vec::<f32, 4>()
            .map_err(|error| OcrError::Backend(format!("unexpected detection output: {error}")))?;
        let map_h = shape[2];
        let map_w = shape[3];
        if map_h == 0 || map_w == 0 || data.len() != map_h * map_w {
            return Err(OcrError::Backend(format!(
                "unexpected detection map shape {shape:?}"
            )));
        }
        Ok(decode_detection_boxes(
            &data,
            map_w,
            map_h,
            region.width,
            region.height,
        ))
    }

    fn recognize_box(
        &self,
        region: &OcrImageRegion<'_>,
        bbox: &DetectionBox,
    ) -> Result<Option<(String, f32)>, OcrError> {
        let Some(prepared) = preprocess_recognition(region, bbox) else {
            return Ok(None);
        };
        let input = ValueView::from_shape([1, 3, REC_HEIGHT, prepared.width], &prepared.data)
            .map_err(|error| {
                OcrError::Backend(format!("invalid recognition input shape: {error}"))
            })?;
        let [output] = self
            .rec
            .run_n(
                vec![(self.rec.input_ids()[0], input.into())],
                [self.rec.output_ids()[0]],
                None,
            )
            .map_err(|error| OcrError::Backend(format!("recognition inference failed: {error}")))?;
        let (shape, data): ([usize; 3], Vec<f32>) =
            output.into_shape_vec::<f32, 3>().map_err(|error| {
                OcrError::Backend(format!("unexpected recognition output: {error}"))
            })?;
        let (steps, classes) = (shape[1], shape[2]);
        if steps == 0 || classes == 0 || data.len() != steps * classes {
            return Err(OcrError::Backend(format!(
                "unexpected recognition output shape {shape:?}"
            )));
        }
        Ok(decode_ctc(&data, steps, classes, &self.dictionary))
    }
}

impl OcrBackend for PpOcrBackend {
    fn id(&self) -> &str {
        &self.id
    }

    fn recognize(&self, region: &OcrImageRegion<'_>) -> Result<Vec<TextSpan>, OcrError> {
        region.validate()?;
        if region.width == 0 || region.height == 0 {
            return Ok(Vec::new());
        }
        let boxes = self.detect_boxes(region)?;
        if boxes.is_empty() {
            return Ok(Vec::new());
        }

        let mut spans = Vec::new();
        for bbox in boxes {
            let Some((text, confidence)) = self.recognize_box(region, &bbox)? else {
                continue;
            };
            let width = f64::from(bbox.x1 - bbox.x0);
            let height = f64::from(bbox.y1 - bbox.y0);
            if width <= 0.0 || height <= 0.0 {
                continue;
            }
            let x = f64::from(bbox.x0);
            let y = f64::from(bbox.y0);
            let rect = DocRect::new(x, y, width, height);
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
                matrix: core_types::Affine2D::identity(),
                direction: TextDirection::Ltr,
                confidence,
            });
        }
        Ok(filter_spans_by_confidence(spans, self.min_confidence))
    }
}

fn find_plan_file(
    plan: &OcrPlan,
    dir: &Path,
    preferred_name: &str,
    keyword: &str,
) -> Result<std::path::PathBuf, OcrError> {
    let file = plan
        .files
        .iter()
        .find(|file| file.file_name == preferred_name)
        .or_else(|| {
            plan.files
                .iter()
                .find(|file| file.file_name.to_ascii_lowercase().contains(keyword))
        })
        .ok_or_else(|| {
            OcrError::Config(format!(
                "OCR scheme '{}' is missing a '{keyword}' model file",
                plan.id
            ))
        })?;
    Ok(dir.join(&file.file_name))
}

/// Parse a PaddleOCR dictionary file.
///
/// Supports both the official `inference.yml` (extracts `PostProcess
/// .character_dict` list entries) and plain one-character-per-line `.txt`.
pub fn parse_character_dict(content: &str) -> Vec<String> {
    let lines: Vec<&str> = content.lines().collect();
    if let Some(start) = lines
        .iter()
        .position(|line| line.trim_start().starts_with("character_dict:"))
    {
        let mut out = Vec::new();
        for line in &lines[start + 1..] {
            let Some(item) = line.strip_prefix("  - ") else {
                break;
            };
            out.push(parse_yaml_scalar(item));
        }
        return out;
    }
    lines.into_iter().map(str::to_string).collect()
}

fn parse_yaml_scalar(raw: &str) -> String {
    let value = raw.trim();
    if value.len() >= 2 && value.starts_with('\'') && value.ends_with('\'') {
        value[1..value.len() - 1].replace("''", "'")
    } else if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
        value[1..value.len() - 1]
            .replace("\\\"", "\"")
            .replace("\\\\", "\\")
    } else {
        value.to_string()
    }
}

struct PreparedInput {
    data: Vec<f32>,
    width: usize,
    height: usize,
}

fn preprocess_detection(region: &OcrImageRegion<'_>) -> PreparedInput {
    let src_w = region.width as usize;
    let src_h = region.height as usize;
    let ratio = (DET_LIMIT_SIDE_LEN as f32 / src_w.max(src_h) as f32).min(1.0);
    let target_w = (((src_w as f32 * ratio) / 32.0).round() as usize * 32).max(32);
    let target_h = (((src_h as f32 * ratio) / 32.0).round() as usize * 32).max(32);
    let resized = resize_rgba_bilinear(region.rgba, src_w, src_h, target_w, target_h);
    let plane = target_w * target_h;
    let mut data = vec![0.0_f32; plane * 3];
    let (b_plane, rest) = data.split_at_mut(plane);
    let (g_plane, r_plane) = rest.split_at_mut(plane);
    for i in 0..plane {
        let px = i * 4;
        let alpha = f32::from(resized[px + 3]) / 255.0;
        let r = f32::from(resized[px]) * alpha + 255.0 * (1.0 - alpha);
        let g = f32::from(resized[px + 1]) * alpha + 255.0 * (1.0 - alpha);
        let b = f32::from(resized[px + 2]) * alpha + 255.0 * (1.0 - alpha);
        b_plane[i] = (b / 255.0 - DET_MEAN[0]) / DET_STD[0];
        g_plane[i] = (g / 255.0 - DET_MEAN[1]) / DET_STD[1];
        r_plane[i] = (r / 255.0 - DET_MEAN[2]) / DET_STD[2];
    }
    PreparedInput {
        data,
        width: target_w,
        height: target_h,
    }
}

fn preprocess_recognition(
    region: &OcrImageRegion<'_>,
    bbox: &DetectionBox,
) -> Option<PreparedInput> {
    let src_w = region.width as usize;
    let src_h = region.height as usize;
    let x0 = (bbox.x0.floor() as usize).min(src_w.saturating_sub(1));
    let y0 = (bbox.y0.floor() as usize).min(src_h.saturating_sub(1));
    let x1 = (bbox.x1.ceil() as usize).clamp(x0 + 1, src_w);
    let y1 = (bbox.y1.ceil() as usize).clamp(y0 + 1, src_h);
    let crop_w = x1 - x0;
    let crop_h = y1 - y0;
    if crop_w == 0 || crop_h == 0 {
        return None;
    }
    let ratio = crop_w as f32 / crop_h as f32;
    let target_w = ((REC_HEIGHT as f32 * ratio).ceil() as usize).clamp(8, REC_MAX_WIDTH);
    let mut crop = vec![0_u8; crop_w * crop_h * 4];
    for y in 0..crop_h {
        let src_start = ((y0 + y) * src_w + x0) * 4;
        let dst_start = y * crop_w * 4;
        crop[dst_start..dst_start + crop_w * 4]
            .copy_from_slice(&region.rgba[src_start..src_start + crop_w * 4]);
    }
    let resized = resize_rgba_bilinear(&crop, crop_w, crop_h, target_w, REC_HEIGHT);
    let plane = target_w * REC_HEIGHT;
    let mut data = vec![0.0_f32; plane * 3];
    let (b_plane, rest) = data.split_at_mut(plane);
    let (g_plane, r_plane) = rest.split_at_mut(plane);
    for i in 0..plane {
        let px = i * 4;
        let alpha = f32::from(resized[px + 3]) / 255.0;
        let r = f32::from(resized[px]) * alpha + 255.0 * (1.0 - alpha);
        let g = f32::from(resized[px + 1]) * alpha + 255.0 * (1.0 - alpha);
        let b = f32::from(resized[px + 2]) * alpha + 255.0 * (1.0 - alpha);
        b_plane[i] = (b / 255.0 - 0.5) / 0.5;
        g_plane[i] = (g / 255.0 - 0.5) / 0.5;
        r_plane[i] = (r / 255.0 - 0.5) / 0.5;
    }
    Some(PreparedInput {
        data,
        width: target_w,
        height: REC_HEIGHT,
    })
}

fn resize_rgba_bilinear(
    rgba: &[u8],
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
) -> Vec<u8> {
    let mut out = vec![0_u8; dst_w * dst_h * 4];
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return out;
    }
    let scale_x = src_w as f32 / dst_w as f32;
    let scale_y = src_h as f32 / dst_h as f32;
    for y in 0..dst_h {
        let fy = ((y as f32 + 0.5) * scale_y - 0.5).clamp(0.0, (src_h - 1) as f32);
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(src_h - 1);
        let wy = fy - y0 as f32;
        for x in 0..dst_w {
            let fx = ((x as f32 + 0.5) * scale_x - 0.5).clamp(0.0, (src_w - 1) as f32);
            let x0 = fx.floor() as usize;
            let x1 = (x0 + 1).min(src_w - 1);
            let wx = fx - x0 as f32;
            let dst = (y * dst_w + x) * 4;
            for c in 0..4 {
                let p00 = f32::from(rgba[(y0 * src_w + x0) * 4 + c]);
                let p10 = f32::from(rgba[(y0 * src_w + x1) * 4 + c]);
                let p01 = f32::from(rgba[(y1 * src_w + x0) * 4 + c]);
                let p11 = f32::from(rgba[(y1 * src_w + x1) * 4 + c]);
                let value =
                    (p00 * (1.0 - wx) + p10 * wx) * (1.0 - wy) + (p01 * (1.0 - wx) + p11 * wx) * wy;
                out[dst + c] = value.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

fn decode_detection_boxes(
    map: &[f32],
    map_w: usize,
    map_h: usize,
    region_w: u32,
    region_h: u32,
) -> Vec<DetectionBox> {
    if map_w == 0 || map_h == 0 || map.len() != map_w * map_h {
        return Vec::new();
    }
    let mut mask = vec![false; map_w * map_h];
    for (idx, value) in map.iter().enumerate() {
        mask[idx] = *value > DET_THRESH;
    }
    let mut visited = vec![false; map_w * map_h];
    let mut boxes = Vec::new();
    for y0 in 0..map_h {
        for x0 in 0..map_w {
            let idx = y0 * map_w + x0;
            if visited[idx] || !mask[idx] {
                continue;
            }
            let mut queue = VecDeque::new();
            queue.push_back((x0, y0));
            visited[idx] = true;
            let (mut min_x, mut max_x, mut min_y, mut max_y) = (x0, x0, y0, y0);
            let mut sum = 0.0_f32;
            let mut count = 0_usize;
            while let Some((x, y)) = queue.pop_front() {
                sum += map[y * map_w + x];
                count += 1;
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_y = min_y.min(y);
                max_y = max_y.max(y);
                let neighbors = [
                    (x.wrapping_sub(1), y),
                    (x + 1, y),
                    (x, y.wrapping_sub(1)),
                    (x, y + 1),
                ];
                for (nx, ny) in neighbors {
                    if nx < map_w && ny < map_h {
                        let nidx = ny * map_w + nx;
                        if !visited[nidx] && mask[nidx] {
                            visited[nidx] = true;
                            queue.push_back((nx, ny));
                        }
                    }
                }
            }
            if count < DET_MIN_COMPONENT_PIXELS {
                continue;
            }
            let avg_score = sum / count as f32;
            if avg_score < DET_BOX_THRESH {
                continue;
            }
            let rect_w = (max_x - min_x + 1) as f32;
            let rect_h = (max_y - min_y + 1) as f32;
            let perimeter = (2.0 * (rect_w + rect_h)).max(1.0);
            let distance = (rect_w * rect_h * DET_UNCLIP_RATIO) / perimeter;
            let x0f = (min_x as f32 - distance).max(0.0);
            let y0f = (min_y as f32 - distance).max(0.0);
            let x1f = (max_x as f32 + 1.0 + distance).min(map_w as f32);
            let y1f = (max_y as f32 + 1.0 + distance).min(map_h as f32);
            let scale_x = region_w as f32 / map_w as f32;
            let scale_y = region_h as f32 / map_h as f32;
            let bx0 = (x0f * scale_x).clamp(0.0, region_w as f32);
            let by0 = (y0f * scale_y).clamp(0.0, region_h as f32);
            let bx1 = (x1f * scale_x).clamp(0.0, region_w as f32);
            let by1 = (y1f * scale_y).clamp(0.0, region_h as f32);
            if bx1 - bx0 > 3.0 && by1 - by0 > 3.0 {
                boxes.push(DetectionBox {
                    x0: bx0,
                    y0: by0,
                    x1: bx1,
                    y1: by1,
                    score: avg_score,
                });
            }
        }
    }
    boxes.sort_by(|a, b| a.y0.total_cmp(&b.y0).then_with(|| a.x0.total_cmp(&b.x0)));
    boxes
}

fn decode_ctc(
    probabilities: &[f32],
    steps: usize,
    classes: usize,
    dictionary: &[String],
) -> Option<(String, f32)> {
    let mut text = String::new();
    let mut scores = Vec::new();
    let mut last_index = 0_usize;
    for step in 0..steps {
        let row = &probabilities[step * classes..(step + 1) * classes];
        let mut best_index = 0_usize;
        let mut best_value = f32::NEG_INFINITY;
        for (index, &value) in row.iter().enumerate() {
            if value > best_value {
                best_value = value;
                best_index = index;
            }
        }
        if best_index != 0 && best_index != last_index {
            if best_index <= dictionary.len() {
                text.push_str(&dictionary[best_index - 1]);
            } else if best_index == dictionary.len() + 1 {
                text.push(' ');
            }
            scores.push(best_value);
        }
        last_index = best_index;
    }
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let confidence = if scores.is_empty() {
        0.0
    } else {
        scores.iter().sum::<f32>() / scores.len() as f32
    };
    Some((trimmed.to_string(), confidence))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_official_yaml_character_dict_and_plain_text() {
        let yaml = "PostProcess:\n  name: CTCLabelDecode\n  character_dict:\n  - '!'\n  - ''''\n  - $\nPreProcess:\n  foo: bar\n";
        assert_eq!(parse_character_dict(yaml), vec!["!", "'", "$"]);

        let plain = "A\n中\n";
        assert_eq!(parse_character_dict(plain), vec!["A", "中"]);
    }

    #[test]
    fn detection_preprocess_resizes_to_multiple_of_32_and_normalizes_bgr() {
        // 100x50 -> ratio 1 (max side < 960), rounded to 96x64? 100/32=3.125 -> 3*32=96; 50/32=1.5625 -> 2*32=64.
        let rgba = [255, 0, 0, 255].repeat(100 * 50);
        let region = OcrImageRegion {
            width: 100,
            height: 50,
            rgba: &rgba,
        };
        let prepared = preprocess_detection(&region);
        assert_eq!((prepared.width, prepared.height), (96, 64));
        assert_eq!(prepared.data.len(), 96 * 64 * 3);
        let plane = 96 * 64;
        // Red pixel: B plane normalized with ImageNet mean/std (DET_MEAN[0]).
        let expected_b = -DET_MEAN[0] / DET_STD[0];
        let expected_r = (1.0 - DET_MEAN[2]) / DET_STD[2];
        assert!((prepared.data[0] - expected_b).abs() < 1e-4);
        assert!((prepared.data[2 * plane] - expected_r).abs() < 1e-4);
    }

    #[test]
    fn empty_detection_map_returns_no_boxes() {
        let map = vec![0.0_f32; 32 * 32];
        let boxes = decode_detection_boxes(&map, 32, 32, 100, 50);
        assert!(boxes.is_empty());
    }

    #[test]
    fn detection_map_box_is_unclipped_and_scaled_to_region() {
        let mut map = vec![0.0_f32; 32 * 32];
        for y in 8..16 {
            for x in 4..20 {
                map[y * 32 + x] = 0.9;
            }
        }
        let boxes = decode_detection_boxes(&map, 32, 32, 320, 160);
        assert_eq!(boxes.len(), 1);
        let b = boxes[0];
        assert!(b.x0 < 4.0 * 10.0, "box should unclip past raw bounds");
        assert!(b.x1 > 20.0 * 10.0);
        assert!(b.y0 <= 8.0 * 5.0);
        assert!(b.y1 >= 16.0 * 5.0);
        assert!(b.score > 0.8);
    }

    #[test]
    fn ctc_decoder_collapses_repeats_and_skips_blank() {
        let dict = vec!["A".to_string(), "B".to_string()];
        let classes = dict.len() + 2;
        let steps = 4;
        let mut probs = vec![0.0_f32; steps * classes];
        // A, A, blank, B
        for (step, class) in [(0, 1), (1, 1), (2, 0), (3, 2)] {
            probs[step * classes + class] = 0.9;
        }
        let (text, confidence) = decode_ctc(&probs, steps, classes, &dict).unwrap();
        assert_eq!(text, "AB");
        assert!((confidence - 0.9).abs() < 1e-4);
    }

    #[test]
    fn ctc_decoder_returns_none_for_blank_output() {
        let dict = vec!["A".to_string()];
        let classes = dict.len() + 2;
        let mut probs = vec![0.0_f32; 3 * classes];
        for step in 0..3 {
            probs[step * classes] = 1.0;
        }
        assert!(decode_ctc(&probs, 3, classes, &dict).is_none());
    }
}
