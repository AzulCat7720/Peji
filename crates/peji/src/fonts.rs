//! Registers a system CJK font as a fallback for egui's built-in fonts.

use std::sync::Arc;

use eframe::egui;

use crate::platform::{self, SystemFont};

const CJK_FONT_NAME: &str = "system-cjk-fallback";

/// Load a system CJK font and append it to egui's default font fallbacks.
///
/// When no suitable system font is found, egui's default fonts remain active
/// unchanged; startup continues without error.
pub(crate) fn install_cjk_font(ctx: &egui::Context) {
    if let Some(definitions) = font_definitions_with_cjk(platform::load_system_cjk_font()) {
        ctx.set_fonts(definitions);
    }
}

fn font_definitions_with_cjk(font: Option<SystemFont>) -> Option<egui::FontDefinitions> {
    let font = font?;
    let mut definitions = egui::FontDefinitions::default();
    definitions.font_data.insert(
        CJK_FONT_NAME.to_owned(),
        Arc::new(egui::FontData::from_blob(Arc::new(font.bytes), font.index)),
    );
    for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        definitions
            .families
            .entry(family)
            .or_default()
            .push(CJK_FONT_NAME.to_owned());
    }
    Some(definitions)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_font_keeps_default_fonts_untouched() {
        assert!(font_definitions_with_cjk(None).is_none());
    }

    #[test]
    fn cjk_font_is_appended_as_fallback_not_primary() {
        let definitions = font_definitions_with_cjk(Some(SystemFont {
            bytes: vec![0; 16],
            index: 2,
        }))
        .expect("font should produce definitions");

        let proportional = &definitions.families[&egui::FontFamily::Proportional];
        let monospace = &definitions.families[&egui::FontFamily::Monospace];
        assert_eq!(
            proportional.first().map(String::as_str),
            Some("Ubuntu-Light")
        );
        assert_eq!(proportional.last().map(String::as_str), Some(CJK_FONT_NAME));
        assert_eq!(monospace.first().map(String::as_str), Some("Hack"));
        assert_eq!(monospace.last().map(String::as_str), Some(CJK_FONT_NAME));

        let data = &definitions.font_data[CJK_FONT_NAME];
        assert_eq!(data.index, 2);
    }
}
