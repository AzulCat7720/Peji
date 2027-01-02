//! Built-in OCR scheme registry.
//!
//! A scheme is a set of model files plus metadata (display name, languages,
//! file list with download URL, SHA-256 and byte size). Both built-in schemes
//! point at official PaddlePaddle model files (Apache-2.0) pinned to exact
//! commits and fetched through the `hf-mirror.com` mirror.

use super::OcrError;

/// One downloadable file belonging to an OCR scheme.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OcrModelFile {
    pub file_name: String,
    pub url: String,
    pub sha256: String,
    pub size_bytes: u64,
}

/// Script group used to pick the best recognition candidate when a scheme has
/// multiple recognition models.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OcrScript {
    Han,
    Kana,
    Hangul,
    Cyrillic,
    Latin,
}

/// Format of the recognition character dictionary file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OcrDictFormat {
    /// Detect PaddleOCR `inference.yml` (`character_dict:`) or plain
    /// one-entry-per-line text automatically.
    Auto,
    /// PaddleOCR `inference.yml`-style YAML with a `character_dict:` list.
    PaddleYaml,
    /// Plain text with one dictionary entry per line.
    PlainLines,
}

/// Detection model parameters and pre/post-processing metadata.
#[derive(Debug, Clone, PartialEq)]
pub struct OcrDetectorSpec {
    pub model_file: String,
    pub limit_side_len: usize,
    pub mean: [f32; 3],
    pub std: [f32; 3],
    pub thresh: f32,
    pub box_thresh: f32,
    pub unclip_ratio: f32,
    pub min_component_pixels: usize,
}

impl Eq for OcrDetectorSpec {}

impl OcrDetectorSpec {
    /// Default PP-OCR DBNet detector metadata (ImageNet normalization, BGR).
    pub fn ppocr_default(model_file: impl Into<String>) -> Self {
        Self {
            model_file: model_file.into(),
            limit_side_len: 960,
            mean: [0.485, 0.456, 0.406],
            std: [0.229, 0.224, 0.225],
            thresh: 0.2,
            box_thresh: 0.4,
            unclip_ratio: 1.4,
            min_component_pixels: 4,
        }
    }
}

/// One recognition model plus its dictionary and preprocessing metadata.
#[derive(Debug, Clone, PartialEq)]
pub struct OcrRecognizerSpec {
    pub model_file: String,
    pub dict_file: String,
    pub dict_format: OcrDictFormat,
    pub input_height: usize,
    pub max_width: usize,
    pub mean: [f32; 3],
    pub std: [f32; 3],
    /// Primary script groups recognized by this model. Used to rank candidate
    /// outputs when a scheme carries multiple recognition models.
    pub scripts: Vec<OcrScript>,
}

impl Eq for OcrRecognizerSpec {}

impl OcrRecognizerSpec {
    /// Default PP-OCR recognition metadata (48 px height, BGR, `(x/255-0.5)/0.5`).
    pub fn ppocr_default(model_file: impl Into<String>, dict_file: impl Into<String>) -> Self {
        Self {
            model_file: model_file.into(),
            dict_file: dict_file.into(),
            dict_format: OcrDictFormat::Auto,
            input_height: 48,
            max_width: 3200,
            mean: [0.5, 0.5, 0.5],
            std: [0.5, 0.5, 0.5],
            scripts: Vec::new(),
        }
    }

    pub fn with_scripts(mut self, scripts: impl IntoIterator<Item = OcrScript>) -> Self {
        self.scripts = scripts.into_iter().collect();
        self
    }
}

/// Complete inference pipeline metadata for one scheme.
#[derive(Debug, Clone, PartialEq)]
pub struct OcrPipelineSpec {
    pub detector: OcrDetectorSpec,
    pub recognizers: Vec<OcrRecognizerSpec>,
}

impl Eq for OcrPipelineSpec {}

impl OcrPipelineSpec {
    pub fn ppocr_default(det_file: impl Into<String>, recognizers: Vec<OcrRecognizerSpec>) -> Self {
        Self {
            detector: OcrDetectorSpec::ppocr_default(det_file),
            recognizers,
        }
    }
}

/// One OCR scheme entry in the built-in registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OcrPlan {
    /// Stable, directory-safe identifier used by `/ocr use` and `ocr/<id>/`.
    pub id: String,
    /// Human-readable scheme name.
    pub name: String,
    pub languages: Vec<String>,
    pub files: Vec<OcrModelFile>,
    /// Parameterized det/rec pipeline metadata used by the PP-OCR backend.
    pub pipeline: OcrPipelineSpec,
    /// `Some(reason)` for placeholder entries that cannot be selected yet.
    pub unavailable_reason: Option<String>,
}

impl OcrPlan {
    pub fn total_size_bytes(&self) -> u64 {
        self.files.iter().map(|file| file.size_bytes).sum()
    }

    pub fn is_available(&self) -> bool {
        self.unavailable_reason.is_none()
    }
}

/// Registry of available OCR schemes.
#[derive(Debug, Clone, Default)]
pub struct OcrRegistry {
    plans: Vec<OcrPlan>,
}

impl OcrRegistry {
    /// Registry with the two built-in schemes.
    pub fn builtin() -> Self {
        Self::from_plans(builtin_ocr_plans()).expect("built-in OCR registry entries must be valid")
    }

    /// Validate and wrap a custom scheme list (used by tests and future
    /// manifest loading). Rejects duplicate ids and unsafe path components.
    pub fn from_plans(plans: Vec<OcrPlan>) -> Result<Self, OcrError> {
        let mut seen = Vec::new();
        for plan in &plans {
            validate_component("scheme id", &plan.id)?;
            if plan.name.trim().is_empty() {
                return Err(OcrError::Config(format!(
                    "OCR scheme '{}' has an empty display name",
                    plan.id
                )));
            }
            if plan.languages.is_empty() {
                return Err(OcrError::Config(format!(
                    "OCR scheme '{}' has no languages",
                    plan.id
                )));
            }
            if plan.files.is_empty() {
                return Err(OcrError::Config(format!(
                    "OCR scheme '{}' has no model files",
                    plan.id
                )));
            }
            if seen.iter().any(|id| id == &plan.id) {
                return Err(OcrError::Config(format!(
                    "duplicate OCR scheme id '{}'",
                    plan.id
                )));
            }
            seen.push(plan.id.clone());
            for file in &plan.files {
                validate_component("model file", &file.file_name)?;
                if file.url.trim().is_empty() {
                    return Err(OcrError::Config(format!(
                        "OCR scheme '{}' file '{}' has an empty URL",
                        plan.id, file.file_name
                    )));
                }
                if file.sha256.len() != 64 || !file.sha256.chars().all(|c| c.is_ascii_hexdigit()) {
                    return Err(OcrError::Config(format!(
                        "OCR scheme '{}' file '{}' has an invalid SHA-256 placeholder",
                        plan.id, file.file_name
                    )));
                }
            }
            validate_pipeline(plan)?;
        }
        Ok(Self { plans })
    }

    pub fn plans(&self) -> &[OcrPlan] {
        &self.plans
    }

    /// Look up a scheme by id or display name (case-insensitive).
    pub fn find(&self, query: &str) -> Option<&OcrPlan> {
        let query = query.trim();
        if query.is_empty() {
            return None;
        }
        self.plans.iter().find(|plan| {
            plan.id == query
                || plan.id.eq_ignore_ascii_case(query)
                || plan.name.eq_ignore_ascii_case(query)
        })
    }

    pub fn find_by_id(&self, id: &str) -> Option<&OcrPlan> {
        self.plans.iter().find(|plan| plan.id == id)
    }
}

fn validate_component(kind: &str, value: &str) -> Result<(), OcrError> {
    if value.is_empty()
        || value == "."
        || value == ".."
        || value.contains('/')
        || value.contains('\\')
        || value.contains('\0')
        || value.trim() != value
    {
        return Err(OcrError::Config(format!(
            "invalid {kind} path component '{value}'"
        )));
    }
    if !value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(OcrError::Config(format!(
            "invalid {kind} path component '{value}'"
        )));
    }
    Ok(())
}

fn validate_pipeline(plan: &OcrPlan) -> Result<(), OcrError> {
    let detector = &plan.pipeline.detector;
    validate_file_ref(plan, "detection model", &detector.model_file)?;
    if detector.limit_side_len == 0 {
        return Err(OcrError::Config(format!(
            "OCR scheme '{}' detector limit_side_len must be positive",
            plan.id
        )));
    }
    validate_normalization(&plan.id, "detector", detector.mean, detector.std)?;
    if !detector.thresh.is_finite()
        || !detector.box_thresh.is_finite()
        || !(0.0..=1.0).contains(&detector.thresh)
        || !(0.0..=1.0).contains(&detector.box_thresh)
    {
        return Err(OcrError::Config(format!(
            "OCR scheme '{}' has invalid detector thresholds",
            plan.id
        )));
    }
    if !detector.unclip_ratio.is_finite() || detector.unclip_ratio <= 0.0 {
        return Err(OcrError::Config(format!(
            "OCR scheme '{}' has an invalid detector unclip_ratio",
            plan.id
        )));
    }
    if detector.min_component_pixels == 0 {
        return Err(OcrError::Config(format!(
            "OCR scheme '{}' detector min_component_pixels must be positive",
            plan.id
        )));
    }

    if plan.pipeline.recognizers.is_empty() {
        return Err(OcrError::Config(format!(
            "OCR scheme '{}' has no recognition models",
            plan.id
        )));
    }
    for recognizer in &plan.pipeline.recognizers {
        validate_file_ref(plan, "recognition model", &recognizer.model_file)?;
        validate_file_ref(plan, "dictionary", &recognizer.dict_file)?;
        if recognizer.input_height == 0 {
            return Err(OcrError::Config(format!(
                "OCR scheme '{}' recognizer '{}' input_height must be positive",
                plan.id, recognizer.model_file
            )));
        }
        if recognizer.max_width == 0 || recognizer.max_width < recognizer.input_height {
            return Err(OcrError::Config(format!(
                "OCR scheme '{}' recognizer '{}' has an invalid max_width",
                plan.id, recognizer.model_file
            )));
        }
        validate_normalization(
            &plan.id,
            &recognizer.model_file,
            recognizer.mean,
            recognizer.std,
        )?;
    }
    Ok(())
}

fn validate_file_ref(plan: &OcrPlan, kind: &str, file_name: &str) -> Result<(), OcrError> {
    validate_component(kind, file_name)?;
    if plan.files.iter().any(|file| file.file_name == file_name) {
        Ok(())
    } else {
        Err(OcrError::Config(format!(
            "OCR scheme '{}' {kind} '{}' is not in its file list",
            plan.id, file_name
        )))
    }
}

fn validate_normalization(
    plan_id: &str,
    component: &str,
    mean: [f32; 3],
    std: [f32; 3],
) -> Result<(), OcrError> {
    if mean.iter().any(|value| !value.is_finite())
        || std.iter().any(|value| !value.is_finite() || *value <= 0.0)
    {
        return Err(OcrError::Config(format!(
            "OCR scheme '{plan_id}' {component} has invalid normalization parameters"
        )));
    }
    Ok(())
}

fn model_file(file_name: &str, url: &str, sha256: &str, size_bytes: u64) -> OcrModelFile {
    OcrModelFile {
        file_name: file_name.to_string(),
        url: url.to_string(),
        sha256: sha256.to_string(),
        size_bytes,
    }
}

/// Built-in OCR schemes.
///
/// Both schemes point at official PaddlePaddle Hugging Face repositories,
/// pinned to exact commits and fetched through the `hf-mirror.com` mirror.
/// Every file is verified by SHA-256 and size before use. Upstream model
/// license: Apache-2.0 (PaddleOCR / PaddlePaddle).
pub fn builtin_ocr_plans() -> Vec<OcrPlan> {
    const V5_DET_COMMIT: &str = "e6f4fa85f00e168c862bc462aebca69eef9b3d3d";
    const V5_REC_COMMIT: &str = "ed152b8b495f84de93cda5709d768548a9127622";
    const V5_LATIN_COMMIT: &str = "89d3a50e2c27e2e7cceeab0e944c25c807d5db4f";
    const V5_KOREAN_COMMIT: &str = "5c6f574b8e2230adf4287b33e736d71b9fabd28e";
    const V5_ESLAV_COMMIT: &str = "9a32171fc5718746875e1a261818884517975013";

    let mut v5_detector = OcrDetectorSpec::ppocr_default("det.onnx");
    // PP-OCRv5_mobile_det inference.yml DBPostProcess differs from v6-tiny.
    v5_detector.thresh = 0.3;
    v5_detector.box_thresh = 0.6;
    v5_detector.unclip_ratio = 1.5;

    vec![
        OcrPlan {
            id: "pp-ocrv6-tiny".to_string(),
            name: "PP-OCRv6 Tiny (Chinese + English)".to_string(),
            languages: vec!["zh".to_string(), "en".to_string()],
            files: vec![
                model_file(
                    "det.onnx",
                    "https://hf-mirror.com/PaddlePaddle/PP-OCRv6_tiny_det_onnx/resolve/2ba1506c0380b8f0b03dd142459aac66d4421f6c/inference.onnx",
                    "193bab7a04fca699a6c82e6abb5b81bdb28177f0abd4062552b04908dafb19f8",
                    1_780_590,
                ),
                model_file(
                    "rec.onnx",
                    "https://hf-mirror.com/PaddlePaddle/PP-OCRv6_tiny_rec_onnx/resolve/2612ab37152ae0a677521bae4e1e3d4fb4cf7c30/inference.onnx",
                    "9ef676d6ed3c88256a2d92c640c44f25b0c40947e111b14b8be8f594091563e6",
                    4_462_639,
                ),
                model_file(
                    "dict.yml",
                    "https://hf-mirror.com/PaddlePaddle/PP-OCRv6_tiny_rec_onnx/resolve/2612ab37152ae0a677521bae4e1e3d4fb4cf7c30/inference.yml",
                    "66170210bad538e83fff3c4a3867e547d6bf20b50d64b20347c4b913f3034ea1",
                    55_571,
                ),
            ],
            pipeline: OcrPipelineSpec::ppocr_default(
                "det.onnx",
                vec![OcrRecognizerSpec::ppocr_default("rec.onnx", "dict.yml")],
            ),
            unavailable_reason: None,
        },
        OcrPlan {
            id: "pp-ocrv5-multilingual".to_string(),
            name: "PP-OCRv5 Standard Multilingual".to_string(),
            languages: vec![
                "zh".to_string(),
                "zh-Hant".to_string(),
                "en".to_string(),
                "ja".to_string(),
                "ko".to_string(),
                "fr".to_string(),
                "de".to_string(),
                "es".to_string(),
                "ru".to_string(),
            ],
            // PaddlePaddle publishes PP-OCRv5 detection plus one recognition
            // model per script group rather than a single combined model:
            // base (zh/zh-Hant/en/ja), latin, korean, and eslav (ru).
            files: vec![
                model_file(
                    "det.onnx",
                    &format!(
                        "https://hf-mirror.com/PaddlePaddle/PP-OCRv5_mobile_det_onnx/resolve/{V5_DET_COMMIT}/inference.onnx"
                    ),
                    "a431985659dc921974177a95adcfbb90fd9e51989a5e04d70d0b75f597b6e61d",
                    4_826_518,
                ),
                model_file(
                    "rec.onnx",
                    &format!(
                        "https://hf-mirror.com/PaddlePaddle/PP-OCRv5_mobile_rec_onnx/resolve/{V5_REC_COMMIT}/inference.onnx"
                    ),
                    "da72dc72ca4dc220df0dfde68c1dedc31c58d3e76a25871122e5056227d50092",
                    16_534_782,
                ),
                model_file(
                    "dict.yml",
                    &format!(
                        "https://hf-mirror.com/PaddlePaddle/PP-OCRv5_mobile_rec_onnx/resolve/{V5_REC_COMMIT}/inference.yml"
                    ),
                    "5dfeb2777f6d0db8177d8128a8acfcf6e6276dc4ac73ea3bf0dc06d6a5e85d8e",
                    148_345,
                ),
                model_file(
                    "rec-latin.onnx",
                    &format!(
                        "https://hf-mirror.com/PaddlePaddle/latin_PP-OCRv5_mobile_rec_onnx/resolve/{V5_LATIN_COMMIT}/inference.onnx"
                    ),
                    "7888113072263cb471b93f66dd5e2ad70548dc526fa1ace760d0d973dd121498",
                    8_042_023,
                ),
                model_file(
                    "dict-latin.yml",
                    &format!(
                        "https://hf-mirror.com/PaddlePaddle/latin_PP-OCRv5_mobile_rec_onnx/resolve/{V5_LATIN_COMMIT}/inference.yml"
                    ),
                    "0bbe984570f597af3638e50bdf2e8276f3ab26a61966096538b3b0d1849f5c84",
                    6_817,
                ),
                model_file(
                    "rec-korean.onnx",
                    &format!(
                        "https://hf-mirror.com/PaddlePaddle/korean_PP-OCRv5_mobile_rec_onnx/resolve/{V5_KOREAN_COMMIT}/inference.onnx"
                    ),
                    "92f0b7785e64fc9090106a241cf4c1eb97472824558272751b88a2a4476d3a08",
                    13_418_787,
                ),
                model_file(
                    "dict-korean.yml",
                    &format!(
                        "https://hf-mirror.com/PaddlePaddle/korean_PP-OCRv5_mobile_rec_onnx/resolve/{V5_KOREAN_COMMIT}/inference.yml"
                    ),
                    "f757fa1c40e99edcf27e9cce879b93eb2a51fa46f5ef39095689b8c37dd75998",
                    96_039,
                ),
                model_file(
                    "rec-eslav.onnx",
                    &format!(
                        "https://hf-mirror.com/PaddlePaddle/eslav_PP-OCRv5_mobile_rec_onnx/resolve/{V5_ESLAV_COMMIT}/inference.onnx"
                    ),
                    "b3018ef2b09a0250b6e0c8e871c927098363e5fd4df890cc68e8358eb0aaf1bd",
                    7_887_627,
                ),
                model_file(
                    "dict-eslav.yml",
                    &format!(
                        "https://hf-mirror.com/PaddlePaddle/eslav_PP-OCRv5_mobile_rec_onnx/resolve/{V5_ESLAV_COMMIT}/inference.yml"
                    ),
                    "025039bac23eb4a308efcefa4d58eab3af440767815c6ba6938468bf6353ee5a",
                    4_538,
                ),
            ],
            pipeline: OcrPipelineSpec {
                detector: v5_detector,
                recognizers: vec![
                    OcrRecognizerSpec::ppocr_default("rec.onnx", "dict.yml")
                        .with_scripts([OcrScript::Han, OcrScript::Kana]),
                    OcrRecognizerSpec::ppocr_default("rec-latin.onnx", "dict-latin.yml")
                        .with_scripts([OcrScript::Latin]),
                    OcrRecognizerSpec::ppocr_default("rec-korean.onnx", "dict-korean.yml")
                        .with_scripts([OcrScript::Hangul]),
                    OcrRecognizerSpec::ppocr_default("rec-eslav.onnx", "dict-eslav.yml")
                        .with_scripts([OcrScript::Cyrillic]),
                ],
            },
            unavailable_reason: None,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_registry_parses_two_expected_schemes() {
        let registry = OcrRegistry::builtin();
        assert_eq!(registry.plans().len(), 2);

        let tiny = registry
            .find_by_id("pp-ocrv6-tiny")
            .expect("tiny scheme should exist");
        assert_eq!(tiny.name, "PP-OCRv6 Tiny (Chinese + English)");
        assert_eq!(tiny.languages, vec!["zh", "en"]);
        assert_eq!(tiny.files.len(), 3);
        assert!(tiny.is_available());
        assert_eq!(tiny.total_size_bytes(), 6_298_800);
        assert_eq!(tiny.pipeline.recognizers.len(), 1);
        assert_eq!(tiny.pipeline.detector.thresh, 0.2);

        let det = tiny
            .files
            .iter()
            .find(|file| file.file_name == "det.onnx")
            .unwrap();
        assert_eq!(det.size_bytes, 1_780_590);
        assert_eq!(
            det.sha256,
            "193bab7a04fca699a6c82e6abb5b81bdb28177f0abd4062552b04908dafb19f8"
        );
        assert!(det.url.contains("PP-OCRv6_tiny_det_onnx"));
        let rec = tiny
            .files
            .iter()
            .find(|file| file.file_name == "rec.onnx")
            .unwrap();
        assert_eq!(rec.size_bytes, 4_462_639);
        assert_eq!(
            rec.sha256,
            "9ef676d6ed3c88256a2d92c640c44f25b0c40947e111b14b8be8f594091563e6"
        );
        let dict = tiny
            .files
            .iter()
            .find(|file| file.file_name == "dict.yml")
            .unwrap();
        assert_eq!(dict.size_bytes, 55_571);
        assert_eq!(
            dict.sha256,
            "66170210bad538e83fff3c4a3867e547d6bf20b50d64b20347c4b913f3034ea1"
        );

        let multilingual = registry
            .find("PP-OCRv5 Standard Multilingual")
            .expect("multilingual scheme should be found by display name");
        assert_eq!(multilingual.id, "pp-ocrv5-multilingual");
        for language in ["zh", "zh-Hant", "en", "ja", "ko", "fr", "de", "es", "ru"] {
            assert!(
                multilingual.languages.contains(&language.to_string()),
                "missing language {language}"
            );
        }
        assert!(multilingual.is_available());
        assert!(multilingual.unavailable_reason.is_none());
        assert_eq!(multilingual.files.len(), 9);
        assert_eq!(multilingual.total_size_bytes(), 50_965_476);
        assert_eq!(multilingual.pipeline.recognizers.len(), 4);
        assert_eq!(multilingual.pipeline.detector.thresh, 0.3);
        assert_eq!(multilingual.pipeline.detector.box_thresh, 0.6);
        assert_eq!(multilingual.pipeline.detector.unclip_ratio, 1.5);

        assert!(
            multilingual
                .files
                .iter()
                .all(|file| file.url.starts_with("https://hf-mirror.com/PaddlePaddle/"))
        );
        assert!(
            multilingual
                .files
                .iter()
                .all(|file| !file.url.contains(".invalid/") && !file.url.contains("example."))
        );
        assert!(
            multilingual
                .files
                .iter()
                .all(|file| file.sha256 != "0".repeat(64))
        );
        // Every pipeline file reference resolves to a downloadable file entry.
        for recognizer in &multilingual.pipeline.recognizers {
            assert!(
                multilingual
                    .files
                    .iter()
                    .any(|file| file.file_name == recognizer.model_file)
            );
            assert!(
                multilingual
                    .files
                    .iter()
                    .any(|file| file.file_name == recognizer.dict_file)
            );
        }

        let expected_files = [
            (
                "det.onnx",
                "e6f4fa85f00e168c862bc462aebca69eef9b3d3d",
                "a431985659dc921974177a95adcfbb90fd9e51989a5e04d70d0b75f597b6e61d",
                4_826_518,
            ),
            (
                "rec.onnx",
                "ed152b8b495f84de93cda5709d768548a9127622",
                "da72dc72ca4dc220df0dfde68c1dedc31c58d3e76a25871122e5056227d50092",
                16_534_782,
            ),
            (
                "dict.yml",
                "ed152b8b495f84de93cda5709d768548a9127622",
                "5dfeb2777f6d0db8177d8128a8acfcf6e6276dc4ac73ea3bf0dc06d6a5e85d8e",
                148_345,
            ),
            (
                "rec-latin.onnx",
                "89d3a50e2c27e2e7cceeab0e944c25c807d5db4f",
                "7888113072263cb471b93f66dd5e2ad70548dc526fa1ace760d0d973dd121498",
                8_042_023,
            ),
            (
                "dict-latin.yml",
                "89d3a50e2c27e2e7cceeab0e944c25c807d5db4f",
                "0bbe984570f597af3638e50bdf2e8276f3ab26a61966096538b3b0d1849f5c84",
                6_817,
            ),
            (
                "rec-korean.onnx",
                "5c6f574b8e2230adf4287b33e736d71b9fabd28e",
                "92f0b7785e64fc9090106a241cf4c1eb97472824558272751b88a2a4476d3a08",
                13_418_787,
            ),
            (
                "dict-korean.yml",
                "5c6f574b8e2230adf4287b33e736d71b9fabd28e",
                "f757fa1c40e99edcf27e9cce879b93eb2a51fa46f5ef39095689b8c37dd75998",
                96_039,
            ),
            (
                "rec-eslav.onnx",
                "9a32171fc5718746875e1a261818884517975013",
                "b3018ef2b09a0250b6e0c8e871c927098363e5fd4df890cc68e8358eb0aaf1bd",
                7_887_627,
            ),
            (
                "dict-eslav.yml",
                "9a32171fc5718746875e1a261818884517975013",
                "025039bac23eb4a308efcefa4d58eab3af440767815c6ba6938468bf6353ee5a",
                4_538,
            ),
        ];
        for (file_name, commit, sha256, size_bytes) in expected_files {
            let file = multilingual
                .files
                .iter()
                .find(|file| file.file_name == file_name)
                .unwrap();
            assert_eq!(file.size_bytes, size_bytes, "{file_name} size");
            assert_eq!(file.sha256, sha256, "{file_name} sha256");
            assert!(file.url.contains(commit), "{file_name} commit");
        }
    }

    #[test]
    fn registry_lookup_is_case_insensitive_and_rejects_unknown() {
        let registry = OcrRegistry::builtin();
        assert!(registry.find("PP-OCRv6-TINY").is_some());
        assert!(registry.find("  pp-ocrv6-tiny  ").is_some());
        assert!(registry.find("pp-ocrv5-multilingual").is_some());
        assert!(registry.find("missing-scheme").is_none());
    }

    #[test]
    fn registry_rejects_unsafe_components_and_duplicate_ids() {
        let plan = builtin_ocr_plans().remove(0);
        let mut unsafe_plan = plan.clone();
        unsafe_plan.files[0].file_name = "../escape.onnx".to_string();
        assert!(matches!(
            OcrRegistry::from_plans(vec![unsafe_plan]),
            Err(OcrError::Config(_))
        ));

        let mut bad_digest = plan.clone();
        bad_digest.files[0].sha256 = "not-a-digest".to_string();
        assert!(matches!(
            OcrRegistry::from_plans(vec![bad_digest]),
            Err(OcrError::Config(_))
        ));

        assert!(matches!(
            OcrRegistry::from_plans(vec![plan.clone(), plan]),
            Err(OcrError::Config(_))
        ));
    }

    #[test]
    fn registry_rejects_invalid_pipeline_metadata() {
        let plan = builtin_ocr_plans().remove(0);

        let mut missing_file = plan.clone();
        missing_file.pipeline.detector.model_file = "missing.onnx".to_string();
        assert!(matches!(
            OcrRegistry::from_plans(vec![missing_file]),
            Err(OcrError::Config(_))
        ));

        let mut no_recognizers = plan.clone();
        no_recognizers.pipeline.recognizers.clear();
        assert!(matches!(
            OcrRegistry::from_plans(vec![no_recognizers]),
            Err(OcrError::Config(_))
        ));

        let mut bad_threshold = plan.clone();
        bad_threshold.pipeline.detector.thresh = 1.5;
        assert!(matches!(
            OcrRegistry::from_plans(vec![bad_threshold]),
            Err(OcrError::Config(_))
        ));

        let mut bad_height = plan;
        bad_height.pipeline.recognizers[0].input_height = 0;
        assert!(matches!(
            OcrRegistry::from_plans(vec![bad_height]),
            Err(OcrError::Config(_))
        ));
    }
}
