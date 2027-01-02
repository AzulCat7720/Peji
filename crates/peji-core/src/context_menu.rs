//! Image-area context menu actions and enabled/disabled state logic.

/// Actions shown in the image-area right-click menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextMenuAction {
    CopySelection,
    OcrSelection,
    OcrPage,
    Metadata,
    FitToWindow,
    ActualSize,
    Rotate,
    ToggleFullscreen,
    Settings,
}

impl ContextMenuAction {
    pub const ALL: [Self; 9] = [
        Self::CopySelection,
        Self::OcrSelection,
        Self::OcrPage,
        Self::Metadata,
        Self::FitToWindow,
        Self::ActualSize,
        Self::Rotate,
        Self::ToggleFullscreen,
        Self::Settings,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::CopySelection => "复制选中文本",
            Self::OcrSelection => "OCR 识别选区",
            Self::OcrPage => "整页 OCR",
            Self::Metadata => "元数据",
            Self::FitToWindow => "适应窗口",
            Self::ActualSize => "实际大小",
            Self::Rotate => "旋转",
            Self::ToggleFullscreen => "切换全屏",
            Self::Settings => "设置",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ContextMenuState {
    pub has_selection: bool,
    pub ocr_enabled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextMenuItem {
    pub action: ContextMenuAction,
    pub enabled: bool,
    pub disabled_reason: Option<&'static str>,
}

/// Build the menu model. Copy requires a text selection; OCR requires both an
/// enabled OCR service and a selected region (and labels the OCR-disabled case
/// explicitly so the user knows how to enable it).
pub fn context_menu_items(state: ContextMenuState) -> Vec<ContextMenuItem> {
    ContextMenuAction::ALL
        .into_iter()
        .map(|action| {
            let (enabled, disabled_reason) = match action {
                ContextMenuAction::CopySelection => {
                    if state.has_selection {
                        (true, None)
                    } else {
                        (false, Some("无选区"))
                    }
                }
                ContextMenuAction::OcrSelection => {
                    if !state.ocr_enabled {
                        (false, Some("OCR 未启用 (/ocr on)"))
                    } else if !state.has_selection {
                        (false, Some("需先选择区域"))
                    } else {
                        (true, None)
                    }
                }
                ContextMenuAction::OcrPage => {
                    if !state.ocr_enabled {
                        (false, Some("OCR 未启用 (/ocr on)"))
                    } else {
                        (true, None)
                    }
                }
                _ => (true, None),
            };
            ContextMenuItem {
                action,
                enabled,
                disabled_reason,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(items: &[ContextMenuItem], action: ContextMenuAction) -> &ContextMenuItem {
        items
            .iter()
            .find(|item| item.action == action)
            .expect("action present")
    }

    #[test]
    fn copy_is_disabled_without_selection_and_enabled_with_selection() {
        let items = context_menu_items(ContextMenuState {
            has_selection: false,
            ocr_enabled: true,
        });
        let copy = item(&items, ContextMenuAction::CopySelection);
        assert!(!copy.enabled);
        assert_eq!(copy.disabled_reason, Some("无选区"));

        let items = context_menu_items(ContextMenuState {
            has_selection: true,
            ocr_enabled: true,
        });
        let copy = item(&items, ContextMenuAction::CopySelection);
        assert!(copy.enabled);
        assert_eq!(copy.disabled_reason, None);
    }

    #[test]
    fn ocr_disabled_is_grayed_with_explicit_label_even_with_selection() {
        let items = context_menu_items(ContextMenuState {
            has_selection: true,
            ocr_enabled: false,
        });
        let ocr = item(&items, ContextMenuAction::OcrSelection);
        assert!(!ocr.enabled);
        let reason = ocr.disabled_reason.expect("disabled reason");
        assert!(reason.contains("OCR 未启用"), "reason: {reason}");
        assert!(reason.contains("/ocr on"), "reason: {reason}");
    }

    #[test]
    fn ocr_enabled_requires_selection_then_becomes_available() {
        let items = context_menu_items(ContextMenuState {
            has_selection: false,
            ocr_enabled: true,
        });
        let ocr = item(&items, ContextMenuAction::OcrSelection);
        assert!(!ocr.enabled);
        assert_eq!(ocr.disabled_reason, Some("需先选择区域"));

        let items = context_menu_items(ContextMenuState {
            has_selection: true,
            ocr_enabled: true,
        });
        let ocr = item(&items, ContextMenuAction::OcrSelection);
        assert!(ocr.enabled);
        assert_eq!(ocr.disabled_reason, None);
    }

    #[test]
    fn ocr_page_is_disabled_when_ocr_off_and_enabled_without_selection_otherwise() {
        let items = context_menu_items(ContextMenuState {
            has_selection: false,
            ocr_enabled: false,
        });
        let page = item(&items, ContextMenuAction::OcrPage);
        assert!(!page.enabled);
        assert_eq!(page.disabled_reason, Some("OCR 未启用 (/ocr on)"));

        let items = context_menu_items(ContextMenuState {
            has_selection: false,
            ocr_enabled: true,
        });
        let page = item(&items, ContextMenuAction::OcrPage);
        assert!(page.enabled);
        assert_eq!(page.disabled_reason, None);
    }

    #[test]
    fn view_and_settings_items_are_always_available() {
        let items = context_menu_items(ContextMenuState::default());
        for action in [
            ContextMenuAction::Metadata,
            ContextMenuAction::FitToWindow,
            ContextMenuAction::ActualSize,
            ContextMenuAction::Rotate,
            ContextMenuAction::ToggleFullscreen,
            ContextMenuAction::Settings,
        ] {
            assert!(item(&items, action).enabled, "{action:?}");
        }
        assert_eq!(items.len(), ContextMenuAction::ALL.len());
    }
}
