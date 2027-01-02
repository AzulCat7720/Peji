//! PP-OCR inference backend (detection + recognition) on pure-Rust RTen.
//!
//! The official PaddlePaddle ONNX exports are loaded directly with `rten`.
//! Pipeline parameters (detector thresholds/resize/normalization, recognition
//! input height/width/normalization, dictionary format, and the list of
//! recognition models) come from each scheme's [`super::OcrPipelineSpec`]
//! metadata; nothing is hardcoded per scheme.
//!
//! A scheme may carry multiple recognition models (for example PP-OCRv5
//! publishes script-specific recognition models). Each detected text line is
//! recognized by every configured recognizer and the highest-confidence result
//! is kept.
//!
//! All returned boxes/text use **region-local pixel coordinates** as required
//! by [`OcrBackend`]; callers map them into `DocSpace`.

use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};

use core_types::{DocPoint, DocRect, TextDirection, TextSpan};
use rten::{Dimension, Model, ValueView};

use super::{
    OcrBackend, OcrDetectorSpec, OcrDictFormat, OcrError, OcrImageRegion, OcrPlan,
    OcrRecognizerSpec, OcrScript, backend::filter_spans_by_confidence, storage::plan_directory,
};

/// Default minimum average character confidence for emitted OCR spans.
pub const DEFAULT_OCR_CONFIDENCE_THRESHOLD: f32 = 0.5;

/// One detected text-line box in region-local pixel coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct DetectionBox {
    pub(crate) x0: f32,
    pub(crate) y0: f32,
    pub(crate) x1: f32,
    pub(crate) y1: f32,
    pub(crate) score: f32,
}

struct RecognitionModel {
    model: Model,
    dictionary: Vec<String>,
    spec: OcrRecognizerSpec,
}

/// Pure-Rust PP-OCR backend driven by scheme pipeline metadata.
pub struct PpOcrBackend {
    det: Model,
    detector: OcrDetectorSpec,
    recognizers: Vec<RecognitionModel>,
    min_confidence: f32,
    id: String,
}

impl PpOcrBackend {
    /// Load the scheme's files from `<models_root>/<plan.id>/` using the
    /// parameters recorded in [`OcrPlan::pipeline`].
    pub fn load(plan: &OcrPlan, models_root: &Path, min_confidence: f32) -> Result<Self, OcrError> {
        let dir = plan_directory(models_root, plan);
        let det_path = resolve_plan_file(
            plan,
            &dir,
            &plan.pipeline.detector.model_file,
            "detection model",
        )?;
        let det = load_detection_model(&det_path)?;

        let mut recognizers = Vec::with_capacity(plan.pipeline.recognizers.len());
        for spec in &plan.pipeline.recognizers {
            let rec_path = resolve_plan_file(plan, &dir, &spec.model_file, "recognition model")?;
            let dict_path = resolve_plan_file(plan, &dir, &spec.dict_file, "dictionary")?;
            recognizers.push(load_recognition_model(&rec_path, &dict_path, spec.clone())?);
        }

        Ok(Self {
            det,
            detector: plan.pipeline.detector.clone(),
            recognizers,
            min_confidence,
            id: plan.id.clone(),
        })
    }

    /// Load explicit model/dictionary paths (also used by local tests) with
    /// the default PP-OCR single-recognizer pipeline metadata.
    pub fn load_from_paths(
        id: impl Into<String>,
        det_path: &Path,
        rec_path: &Path,
        dict_path: &Path,
        min_confidence: f32,
    ) -> Result<Self, OcrError> {
        let detector = OcrDetectorSpec::ppocr_default("det.onnx");
        let spec = OcrRecognizerSpec::ppocr_default("rec.onnx", "dict.yml");
        let det = load_detection_model(det_path)?;
        let recognizer = load_recognition_model(rec_path, dict_path, spec)?;
        Ok(Self {
            det,
            detector,
            recognizers: vec![recognizer],
            min_confidence,
            id: id.into(),
        })
    }

    pub fn min_confidence(&self) -> f32 {
        self.min_confidence
    }

    pub(crate) fn detect_region(
        &self,
        region: &OcrImageRegion<'_>,
    ) -> Result<Vec<DetectionBox>, OcrError> {
        region.validate()?;
        self.detect_boxes(region)
    }

    pub(crate) fn recognize_line(
        &self,
        region: &OcrImageRegion<'_>,
        bbox: &DetectionBox,
    ) -> Result<Option<(String, f32)>, OcrError> {
        region.validate()?;
        self.recognize_box(region, bbox)
    }

    fn detect_boxes(&self, region: &OcrImageRegion<'_>) -> Result<Vec<DetectionBox>, OcrError> {
        let prepared = preprocess_detection(region, &self.detector);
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
            &self.detector,
        ))
    }

    fn recognize_box(
        &self,
        region: &OcrImageRegion<'_>,
        bbox: &DetectionBox,
    ) -> Result<Option<(String, f32)>, OcrError> {
        let mut best: Option<(String, f32, (usize, f32))> = None;
        for recognizer in &self.recognizers {
            let Some((text, confidence)) = recognize_with(recognizer, region, bbox)? else {
                continue;
            };
            let quality = recognition_quality(&text, confidence, &recognizer.spec);
            let is_better = match &best {
                Some((_, _, best_quality)) => quality_better(quality, *best_quality),
                None => true,
            };
            if is_better {
                best = Some((text, confidence, quality));
            }
        }
        Ok(best.map(|(text, confidence, _)| (text, confidence)))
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

/// Rank a recognition candidate by the number of characters that belong to
/// the recognizer's declared primary scripts, then by confidence. This prevents
/// a high-confidence ASCII-only guess (for example "OCR" from another script's
/// model) from beating a correct Hangul/Kana/Cyrillic decoding.
fn recognition_quality(text: &str, confidence: f32, spec: &OcrRecognizerSpec) -> (usize, f32) {
    let supported = text
        .chars()
        .filter(|ch| {
            spec.scripts
                .iter()
                .any(|script| char_in_script(*ch, *script))
        })
        .count();
    (supported, confidence)
}

fn quality_better(candidate: (usize, f32), current: (usize, f32)) -> bool {
    if candidate.0 != current.0 {
        candidate.0 > current.0
    } else {
        candidate.1.total_cmp(&current.1).is_gt()
    }
}

fn char_in_script(ch: char, script: OcrScript) -> bool {
    let code = ch as u32;
    match script {
        OcrScript::Han => matches!(
            code,
            0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2FA1F
        ),
        OcrScript::Kana => matches!(
            code,
            0x3040..=0x30FF | 0x31F0..=0x31FF | 0xFF66..=0xFF9D
        ),
        OcrScript::Hangul => matches!(
            code,
            0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7AF
        ),
        OcrScript::Cyrillic => matches!(
            code,
            0x0400..=0x052F | 0x2DE0..=0x2DFF | 0xA640..=0xA69F
        ),
        OcrScript::Latin => matches!(
            code,
            0x0041..=0x005A | 0x0061..=0x007A | 0x00C0..=0x024F | 0x1E00..=0x1EFF
        ),
    }
}

fn recognize_with(
    recognizer: &RecognitionModel,
    region: &OcrImageRegion<'_>,
    bbox: &DetectionBox,
) -> Result<Option<(String, f32)>, OcrError> {
    let Some(prepared) = preprocess_recognition(region, bbox, &recognizer.spec) else {
        return Ok(None);
    };
    let height = recognizer.spec.input_height;
    let input = ValueView::from_shape([1, 3, height, prepared.width], &prepared.data)
        .map_err(|error| OcrError::Backend(format!("invalid recognition input shape: {error}")))?;
    let [output] = recognizer
        .model
        .run_n(
            vec![(recognizer.model.input_ids()[0], input.into())],
            [recognizer.model.output_ids()[0]],
            None,
        )
        .map_err(|error| OcrError::Backend(format!("recognition inference failed: {error}")))?;
    let (shape, data): ([usize; 3], Vec<f32>) = output
        .into_shape_vec::<f32, 3>()
        .map_err(|error| OcrError::Backend(format!("unexpected recognition output: {error}")))?;
    let (steps, classes) = (shape[1], shape[2]);
    if steps == 0 || classes == 0 || data.len() != steps * classes {
        return Err(OcrError::Backend(format!(
            "unexpected recognition output shape {shape:?}"
        )));
    }
    let expected_classes = recognizer
        .dictionary
        .len()
        .checked_add(2)
        .ok_or_else(|| OcrError::Backend("recognition dictionary is too large".to_string()))?;
    if classes != expected_classes {
        return Err(OcrError::Backend(format!(
            "recognition dictionary '{}' has {} characters ({expected_classes} CTC classes including blank and space), but model '{}' outputs {classes} classes",
            recognizer.spec.dict_file,
            recognizer.dictionary.len(),
            recognizer.spec.model_file
        )));
    }
    Ok(decode_ctc(&data, steps, classes, &recognizer.dictionary))
}

fn resolve_plan_file(
    plan: &OcrPlan,
    dir: &Path,
    file_name: &str,
    kind: &str,
) -> Result<PathBuf, OcrError> {
    if !plan.files.iter().any(|file| file.file_name == file_name) {
        return Err(OcrError::Config(format!(
            "OCR scheme '{}' is missing {kind} file '{file_name}'",
            plan.id
        )));
    }
    Ok(dir.join(file_name))
}

fn load_detection_model(path: &Path) -> Result<Model, OcrError> {
    let model = Model::load_file(path).map_err(|error| {
        OcrError::Backend(format!(
            "failed to load detection ONNX '{}': {error}",
            path.display()
        ))
    })?;
    if model.input_ids().is_empty() || model.output_ids().is_empty() {
        return Err(OcrError::Backend(format!(
            "detection model '{}' has no input/output nodes",
            path.display()
        )));
    }
    Ok(model)
}

fn load_recognition_model(
    rec_path: &Path,
    dict_path: &Path,
    spec: OcrRecognizerSpec,
) -> Result<RecognitionModel, OcrError> {
    let model = Model::load_file(rec_path).map_err(|error| {
        OcrError::Backend(format!(
            "failed to load recognition ONNX '{}': {error}",
            rec_path.display()
        ))
    })?;
    if model.input_ids().is_empty() || model.output_ids().is_empty() {
        return Err(OcrError::Backend(format!(
            "recognition model '{}' has no input/output nodes",
            rec_path.display()
        )));
    }
    let dict_text = fs::read_to_string(dict_path).map_err(|error| OcrError::Io {
        path: dict_path.to_path_buf(),
        message: error.to_string(),
    })?;
    let dictionary = parse_character_dict_with_format(&dict_text, spec.dict_format);
    if dictionary.is_empty() {
        return Err(OcrError::Backend(format!(
            "OCR dictionary '{}' is empty",
            dict_path.display()
        )));
    }
    validate_recognition_input_height(&model, rec_path, spec.input_height)?;
    let classes = recognition_output_classes(&model, rec_path, &spec)?;
    let expected_classes = dictionary
        .len()
        .checked_add(2)
        .ok_or_else(|| OcrError::Backend("OCR dictionary is too large".to_string()))?;
    if classes != expected_classes {
        return Err(OcrError::Backend(format!(
            "OCR dictionary '{}' has {} characters ({expected_classes} CTC classes including blank and space), but recognition model '{}' outputs {classes} classes",
            dict_path.display(),
            dictionary.len(),
            rec_path.display()
        )));
    }
    Ok(RecognitionModel {
        model,
        dictionary,
        spec,
    })
}

fn validate_recognition_input_height(
    model: &Model,
    rec_path: &Path,
    expected_height: usize,
) -> Result<(), OcrError> {
    let Some(shape) = model.input_shape(0) else {
        return Ok(());
    };
    if shape.len() == 4
        && let Dimension::Fixed(height) = &shape[2]
        && *height != expected_height
    {
        return Err(OcrError::Backend(format!(
            "recognition model '{}' expects input height {height}, but scheme metadata specifies {expected_height}",
            rec_path.display()
        )));
    }
    Ok(())
}

fn recognition_output_classes(
    model: &Model,
    rec_path: &Path,
    spec: &OcrRecognizerSpec,
) -> Result<usize, OcrError> {
    if let Some(output_id) = model.output_ids().first()
        && let Some(info) = model.node_info(*output_id)
        && let Some(shape) = info.shape()
        && let Some(Dimension::Fixed(classes)) = shape.last()
    {
        return Ok(*classes);
    }
    // Output class dimension is dynamic in graph metadata: probe with one
    // tiny all-zero input instead of rejecting a valid model.
    let width = 16_usize;
    let data = vec![0.0_f32; 3 * spec.input_height * width];
    let input =
        ValueView::from_shape([1, 3, spec.input_height, width], &data).map_err(|error| {
            OcrError::Backend(format!(
                "invalid dummy recognition input for '{}': {error}",
                rec_path.display()
            ))
        })?;
    let [output] = model
        .run_n(
            vec![(model.input_ids()[0], input.into())],
            [model.output_ids()[0]],
            None,
        )
        .map_err(|error| {
            OcrError::Backend(format!(
                "failed to probe recognition output shape of '{}': {error}",
                rec_path.display()
            ))
        })?;
    let (shape, _data): ([usize; 3], Vec<f32>) =
        output.into_shape_vec::<f32, 3>().map_err(|error| {
            OcrError::Backend(format!(
                "unexpected recognition output shape from '{}': {error}",
                rec_path.display()
            ))
        })?;
    if shape[1] == 0 || shape[2] == 0 {
        return Err(OcrError::Backend(format!(
            "recognition model '{}' produced an empty output shape {shape:?}",
            rec_path.display()
        )));
    }
    Ok(shape[2])
}

/// Parse a PaddleOCR dictionary file.
///
/// Supports both the official `inference.yml` (extracts `PostProcess
/// .character_dict` list entries) and plain one-character-per-line `.txt`.
pub fn parse_character_dict(content: &str) -> Vec<String> {
    parse_character_dict_with_format(content, OcrDictFormat::Auto)
}

/// Parse a PaddleOCR dictionary using an explicit or auto-detected format.
pub fn parse_character_dict_with_format(content: &str, format: OcrDictFormat) -> Vec<String> {
    match format {
        OcrDictFormat::Auto => {
            if let Some(dict) = parse_yaml_character_dict(content) {
                dict
            } else {
                parse_plain_character_dict(content)
            }
        }
        OcrDictFormat::PaddleYaml => parse_yaml_character_dict(content).unwrap_or_default(),
        OcrDictFormat::PlainLines => parse_plain_character_dict(content),
    }
}

fn parse_plain_character_dict(content: &str) -> Vec<String> {
    content.lines().map(str::to_string).collect()
}

fn parse_yaml_character_dict(content: &str) -> Option<Vec<String>> {
    let lines: Vec<&str> = content.lines().collect();
    let start = lines
        .iter()
        .position(|line| line.trim_start().starts_with("character_dict:"))?;
    let mut out = Vec::new();
    for line in &lines[start + 1..] {
        let Some(item) = line.strip_prefix("  - ") else {
            break;
        };
        out.push(parse_yaml_scalar(item));
    }
    Some(out)
}

fn parse_yaml_scalar(raw: &str) -> String {
    // Only trim ASCII whitespace: PP-OCRv5's base dictionary intentionally
    // contains the full-width space U+3000 as its first entry.
    let value = raw.trim_matches(|c: char| c.is_ascii_whitespace());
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

fn preprocess_detection(region: &OcrImageRegion<'_>, detector: &OcrDetectorSpec) -> PreparedInput {
    let src_w = region.width as usize;
    let src_h = region.height as usize;
    let ratio = (detector.limit_side_len as f32 / src_w.max(src_h) as f32).min(1.0);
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
        b_plane[i] = (b / 255.0 - detector.mean[0]) / detector.std[0];
        g_plane[i] = (g / 255.0 - detector.mean[1]) / detector.std[1];
        r_plane[i] = (r / 255.0 - detector.mean[2]) / detector.std[2];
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
    spec: &OcrRecognizerSpec,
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
    let height = spec.input_height.max(1);
    let max_width = spec.max_width.max(1);
    let ratio = crop_w as f32 / crop_h as f32;
    let target_w = ((height as f32 * ratio).ceil() as usize).clamp(8.min(max_width), max_width);
    let mut crop = vec![0_u8; crop_w * crop_h * 4];
    for y in 0..crop_h {
        let src_start = ((y0 + y) * src_w + x0) * 4;
        let dst_start = y * crop_w * 4;
        crop[dst_start..dst_start + crop_w * 4]
            .copy_from_slice(&region.rgba[src_start..src_start + crop_w * 4]);
    }
    let resized = resize_rgba_bilinear(&crop, crop_w, crop_h, target_w, height);
    let plane = target_w * height;
    let mut data = vec![0.0_f32; plane * 3];
    let (b_plane, rest) = data.split_at_mut(plane);
    let (g_plane, r_plane) = rest.split_at_mut(plane);
    for i in 0..plane {
        let px = i * 4;
        let alpha = f32::from(resized[px + 3]) / 255.0;
        let r = f32::from(resized[px]) * alpha + 255.0 * (1.0 - alpha);
        let g = f32::from(resized[px + 1]) * alpha + 255.0 * (1.0 - alpha);
        let b = f32::from(resized[px + 2]) * alpha + 255.0 * (1.0 - alpha);
        b_plane[i] = (b / 255.0 - spec.mean[0]) / spec.std[0];
        g_plane[i] = (g / 255.0 - spec.mean[1]) / spec.std[1];
        r_plane[i] = (r / 255.0 - spec.mean[2]) / spec.std[2];
    }
    Some(PreparedInput {
        data,
        width: target_w,
        height,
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
    detector: &OcrDetectorSpec,
) -> Vec<DetectionBox> {
    if map_w == 0 || map_h == 0 || map.len() != map_w * map_h {
        return Vec::new();
    }
    let mut mask = vec![false; map_w * map_h];
    for (idx, value) in map.iter().enumerate() {
        mask[idx] = *value > detector.thresh;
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
            if count < detector.min_component_pixels {
                continue;
            }
            let avg_score = sum / count as f32;
            if avg_score < detector.box_thresh {
                continue;
            }
            let rect_w = (max_x - min_x + 1) as f32;
            let rect_h = (max_y - min_y + 1) as f32;
            let perimeter = (2.0 * (rect_w + rect_h)).max(1.0);
            let distance = (rect_w * rect_h * detector.unclip_ratio) / perimeter;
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
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

    const TINY_ONNX_FIXTURE: &[u8] = include_bytes!("../../tests/fixtures/tiny_rec_4_classes.onnx");

    fn temp_dir(label: &str) -> PathBuf {
        let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "peji-ocr-ppocr-test-{}-{id}-{label}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        path
    }

    #[test]
    fn parses_official_yaml_character_dict_and_plain_text() {
        let yaml = "PostProcess:\n  name: CTCLabelDecode\n  character_dict:\n  - '!'\n  - ''''\n  - $\nPreProcess:\n  foo: bar\n";
        assert_eq!(parse_character_dict(yaml), vec!["!", "'", "$"]);

        let plain = "A\n中\n";
        assert_eq!(parse_character_dict(plain), vec!["A", "中"]);
    }

    #[test]
    fn parses_v5_dictionary_with_full_width_space_and_quotes() {
        let yaml = "PostProcess:\n  name: CTCLabelDecode\n  character_dict:\n  - \u{3000}\n  - '!'\n  - ''''\n  - '\"'\n  - 一\nPreProcess:\n";
        assert_eq!(
            parse_character_dict(yaml),
            vec!["\u{3000}", "!", "'", "\"", "一"]
        );

        assert_eq!(
            parse_character_dict_with_format(yaml, OcrDictFormat::PaddleYaml),
            vec!["\u{3000}", "!", "'", "\"", "一"]
        );
        assert_eq!(
            parse_character_dict_with_format("A\n中\n", OcrDictFormat::PlainLines),
            vec!["A", "中"]
        );
        assert!(
            parse_character_dict_with_format("no dict here", OcrDictFormat::PaddleYaml).is_empty()
        );
    }

    #[test]
    fn detection_preprocess_resizes_to_multiple_of_32_and_normalizes_bgr() {
        let detector = OcrDetectorSpec::ppocr_default("det.onnx");
        // 100x50 -> ratio 1 (max side < 960), rounded to 96x64? 100/32=3.125 -> 3*32=96; 50/32=1.5625 -> 2*32=64.
        let rgba = [255, 0, 0, 255].repeat(100 * 50);
        let region = OcrImageRegion {
            width: 100,
            height: 50,
            rgba: &rgba,
        };
        let prepared = preprocess_detection(&region, &detector);
        assert_eq!((prepared.width, prepared.height), (96, 64));
        assert_eq!(prepared.data.len(), 96 * 64 * 3);
        let plane = 96 * 64;
        // Red pixel: B plane normalized with ImageNet mean/std (detector.mean[0]).
        let expected_b = -detector.mean[0] / detector.std[0];
        let expected_r = (1.0 - detector.mean[2]) / detector.std[2];
        assert!((prepared.data[0] - expected_b).abs() < 1e-4);
        assert!((prepared.data[2 * plane] - expected_r).abs() < 1e-4);
    }

    #[test]
    fn empty_detection_map_returns_no_boxes() {
        let detector = OcrDetectorSpec::ppocr_default("det.onnx");
        let map = vec![0.0_f32; 32 * 32];
        let boxes = decode_detection_boxes(&map, 32, 32, 100, 50, &detector);
        assert!(boxes.is_empty());
    }

    #[test]
    fn detection_map_box_is_unclipped_and_scaled_to_region() {
        let detector = OcrDetectorSpec::ppocr_default("det.onnx");
        let mut map = vec![0.0_f32; 32 * 32];
        for y in 8..16 {
            for x in 4..20 {
                map[y * 32 + x] = 0.9;
            }
        }
        let boxes = decode_detection_boxes(&map, 32, 32, 320, 160, &detector);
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

    #[test]
    fn recognition_quality_prefers_the_matching_script() {
        let base = OcrRecognizerSpec::ppocr_default("rec.onnx", "dict.yml")
            .with_scripts([OcrScript::Han, OcrScript::Kana]);
        let latin = OcrRecognizerSpec::ppocr_default("rec-latin.onnx", "dict-latin.yml")
            .with_scripts([OcrScript::Latin]);
        let korean = OcrRecognizerSpec::ppocr_default("rec-korean.onnx", "dict-korean.yml")
            .with_scripts([OcrScript::Hangul]);
        let eslav = OcrRecognizerSpec::ppocr_default("rec-eslav.onnx", "dict-eslav.yml")
            .with_scripts([OcrScript::Cyrillic]);

        assert!(quality_better(
            recognition_quality("안녕하세요 세계", 0.937, &korean),
            recognition_quality("OCR", 0.955, &eslav)
        ));
        assert!(quality_better(
            recognition_quality("Русский OCR тест", 0.908, &eslav),
            recognition_quality("Pyccknǔ OCR Tect", 0.936, &base)
        ));
        assert!(quality_better(
            recognition_quality("Reconnaissance OCR française", 0.982, &latin),
            recognition_quality("Reconnaissance OCR frangaise", 0.986, &eslav)
        ));
        assert!(quality_better(
            recognition_quality("日本語OCRテスト", 0.997, &base),
            recognition_quality("OCR", 0.994, &eslav)
        ));
    }

    #[test]
    fn load_rejects_dictionary_dimension_mismatch() {
        let dir = temp_dir("dimension-mismatch");
        let det_path = dir.join("det.onnx");
        let rec_path = dir.join("rec.onnx");
        fs::write(&det_path, TINY_ONNX_FIXTURE).expect("write det fixture");
        fs::write(&rec_path, TINY_ONNX_FIXTURE).expect("write rec fixture");

        // Fixture recognition output has 4 classes; a 1-entry dictionary
        // expects 3 classes (blank + char + space) and must be rejected.
        let bad_dict = dir.join("bad_dict.txt");
        fs::write(&bad_dict, "A\n").expect("write bad dict");
        let error =
            match PpOcrBackend::load_from_paths("test", &det_path, &rec_path, &bad_dict, 0.5) {
                Ok(_) => panic!("mismatched dictionary dimensions must fail"),
                Err(error) => error,
            };
        assert!(matches!(error, OcrError::Backend(_)), "error: {error}");
        let message = error.to_string();
        assert!(message.contains("1 characters"), "message: {message}");
        assert!(message.contains("3 CTC classes"), "message: {message}");
        assert!(message.contains("outputs 4 classes"), "message: {message}");

        // A 2-entry dictionary expects 4 classes and matches the fixture.
        let good_dict = dir.join("good_dict.txt");
        fs::write(&good_dict, "A\nB\n").expect("write good dict");
        let backend = PpOcrBackend::load_from_paths("test", &det_path, &rec_path, &good_dict, 0.5)
            .expect("matching dictionary dimensions should load");
        assert_eq!(backend.id(), "test");
        assert_eq!(backend.min_confidence(), 0.5);

        let _ = fs::remove_dir_all(&dir);
    }
}
