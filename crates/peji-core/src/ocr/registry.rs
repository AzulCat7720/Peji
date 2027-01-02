//! Built-in OCR scheme registry.
//!
//! A scheme is a set of model files plus metadata (display name, languages,
//! file list with download URL, SHA-256 and byte size). PP-OCRv6 Tiny has real
//! PaddlePaddle model metadata (Apache-2.0); PP-OCRv5 multilingual remains a
//! clearly marked placeholder for a later slice.

use super::OcrError;

/// One downloadable file belonging to an OCR scheme.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OcrModelFile {
    pub file_name: String,
    pub url: String,
    pub sha256: String,
    pub size_bytes: u64,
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

/// Built-in OCR schemes.
///
/// PP-OCRv6 Tiny metadata points at the official PaddlePaddle Hugging Face
/// repositories, pinned to exact commits and fetched through the
/// `hf-mirror.com` mirror. Every file is verified by SHA-256 before use.
/// Upstream model license: Apache-2.0 (PaddleOCR / PaddlePaddle).
pub fn builtin_ocr_plans() -> Vec<OcrPlan> {
    vec![
        OcrPlan {
            id: "pp-ocrv6-tiny".to_string(),
            name: "PP-OCRv6 Tiny (Chinese + English)".to_string(),
            languages: vec!["zh".to_string(), "en".to_string()],
            files: vec![
                OcrModelFile {
                    file_name: "det.onnx".to_string(),
                    url: "https://hf-mirror.com/PaddlePaddle/PP-OCRv6_tiny_det_onnx/resolve/2ba1506c0380b8f0b03dd142459aac66d4421f6c/inference.onnx".to_string(),
                    sha256: "193bab7a04fca699a6c82e6abb5b81bdb28177f0abd4062552b04908dafb19f8"
                        .to_string(),
                    size_bytes: 1_780_590,
                },
                OcrModelFile {
                    file_name: "rec.onnx".to_string(),
                    url: "https://hf-mirror.com/PaddlePaddle/PP-OCRv6_tiny_rec_onnx/resolve/2612ab37152ae0a677521bae4e1e3d4fb4cf7c30/inference.onnx".to_string(),
                    sha256: "9ef676d6ed3c88256a2d92c640c44f25b0c40947e111b14b8be8f594091563e6"
                        .to_string(),
                    size_bytes: 4_462_639,
                },
                OcrModelFile {
                    file_name: "dict.yml".to_string(),
                    url: "https://hf-mirror.com/PaddlePaddle/PP-OCRv6_tiny_rec_onnx/resolve/2612ab37152ae0a677521bae4e1e3d4fb4cf7c30/inference.yml".to_string(),
                    sha256: "66170210bad538e83fff3c4a3867e547d6bf20b50d64b20347c4b913f3034ea1"
                        .to_string(),
                    size_bytes: 55_571,
                },
            ],
            unavailable_reason: None,
        },
        OcrPlan {
            id: "pp-ocrv5-multilingual".to_string(),
            name: "PP-OCRv5 Standard Multilingual".to_string(),
            languages: vec![
                "zh".to_string(),
                "en".to_string(),
                "ja".to_string(),
                "ko".to_string(),
                "fr".to_string(),
                "de".to_string(),
                "es".to_string(),
                "ru".to_string(),
            ],
            // TODO(slice-3): fill real PP-OCRv5 model metadata and wire a
            // compatible multilingual backend. Placeholder until then.
            files: vec![
                OcrModelFile {
                    file_name: "det.onnx".to_string(),
                    url: "https://example.invalid/peji-ocr/pp-ocrv5-multilingual/det.onnx"
                        .to_string(),
                    sha256: "0000000000000000000000000000000000000000000000000000000000000000"
                        .to_string(),
                    size_bytes: 5_200_000,
                },
                OcrModelFile {
                    file_name: "rec.onnx".to_string(),
                    url: "https://example.invalid/peji-ocr/pp-ocrv5-multilingual/rec.onnx"
                        .to_string(),
                    sha256: "0000000000000000000000000000000000000000000000000000000000000000"
                        .to_string(),
                    size_bytes: 16_800_000,
                },
                OcrModelFile {
                    file_name: "dict.txt".to_string(),
                    url: "https://example.invalid/peji-ocr/pp-ocrv5-multilingual/dict.txt"
                        .to_string(),
                    sha256: "0000000000000000000000000000000000000000000000000000000000000000"
                        .to_string(),
                    size_bytes: 320_000,
                },
            ],
            unavailable_reason: Some(
                "placeholder metadata; PP-OCRv5 multilingual is not wired yet".to_string(),
            ),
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
        assert!(multilingual.languages.contains(&"zh".to_string()));
        assert!(multilingual.languages.len() > 2);
        assert!(!multilingual.is_available());
        assert!(multilingual.unavailable_reason.is_some());
        assert!(
            multilingual
                .files
                .iter()
                .all(|file| file.url.contains(".invalid/"))
        );
        assert_eq!(
            multilingual.total_size_bytes(),
            multilingual
                .files
                .iter()
                .map(|file| file.size_bytes)
                .sum::<u64>()
        );
    }

    #[test]
    fn registry_lookup_is_case_insensitive_and_rejects_unknown() {
        let registry = OcrRegistry::builtin();
        assert!(registry.find("PP-OCRv6-TINY").is_some());
        assert!(registry.find("  pp-ocrv6-tiny  ").is_some());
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
}
