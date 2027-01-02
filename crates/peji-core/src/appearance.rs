//! UI appearance and chrome state shared by the configuration layer and shell.
//!
//! This module has no UI dependency: it models toolbar mode, theme mode,
//! accent color parsing and the minimal-mode edge reveal animation so the UI
//! shell only paints the current state.

use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Default accent color (`#2096A5`).
pub const DEFAULT_THEME_COLOR: &str = "#2096A5";

/// Interface chrome mode persisted as `[general] toolbar_mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ToolbarMode {
    /// Image-only view with transient hints and edge-revealed toolbar.
    #[default]
    Minimal,
    /// Persistent top toolbar and bottom status bar.
    Toolbar,
}

impl ToolbarMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Minimal => "minimal",
            Self::Toolbar => "toolbar",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Minimal => "极简模式",
            Self::Toolbar => "工具栏模式",
        }
    }

    /// State-machine transition for the `toggle_toolbar` action.
    pub const fn toggled(self) -> Self {
        match self {
            Self::Minimal => Self::Toolbar,
            Self::Toolbar => Self::Minimal,
        }
    }

    pub const fn is_toolbar(self) -> bool {
        matches!(self, Self::Toolbar)
    }

    pub const fn is_minimal(self) -> bool {
        matches!(self, Self::Minimal)
    }
}

impl fmt::Display for ToolbarMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ToolbarMode {
    type Err = String;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        match input.trim().to_ascii_lowercase().as_str() {
            "minimal" => Ok(Self::Minimal),
            "toolbar" => Ok(Self::Toolbar),
            other => Err(format!(
                "invalid toolbar_mode '{other}' (expected \"minimal\" or \"toolbar\")"
            )),
        }
    }
}

/// Color theme preference persisted as `[general] theme_mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    /// Dark background (default).
    #[default]
    Dark,
    /// Light background.
    Light,
    /// Follow the operating system preference.
    System,
}

impl ThemeMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
            Self::System => "system",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Dark => "深色",
            Self::Light => "浅色",
            Self::System => "跟随系统",
        }
    }
}

impl fmt::Display for ThemeMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ThemeMode {
    type Err = String;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        match input.trim().to_ascii_lowercase().as_str() {
            "dark" => Ok(Self::Dark),
            "light" => Ok(Self::Light),
            "system" => Ok(Self::System),
            other => Err(format!(
                "invalid theme_mode '{other}' (expected \"dark\", \"light\" or \"system\")"
            )),
        }
    }
}

/// Validated accent color stored as `[general] theme_color`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ThemeColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl ThemeColor {
    pub const DEFAULT: Self = Self {
        r: 0x20,
        g: 0x96,
        b: 0xA5,
    };

    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    pub const fn rgb(self) -> [u8; 3] {
        [self.r, self.g, self.b]
    }

    /// Parse `#RRGGBB` (the leading `#` is optional; 3-digit shorthand is
    /// expanded). Returns a normalized RGB triple.
    pub fn parse(input: &str) -> Result<Self, String> {
        let raw = input.trim();
        let hex = raw.strip_prefix('#').unwrap_or(raw);
        if hex.is_empty() {
            return Err(format!("invalid theme_color '{raw}': expected #RRGGBB"));
        }
        if !hex.chars().all(|character| character.is_ascii_hexdigit()) {
            return Err(format!(
                "invalid theme_color '{raw}': expected only hexadecimal digits"
            ));
        }
        let expanded: String = match hex.len() {
            3 => hex
                .chars()
                .flat_map(|character| [character, character])
                .collect(),
            6 => hex.to_string(),
            length => {
                return Err(format!(
                    "invalid theme_color '{raw}': expected 6 hex digits, got {length}"
                ));
            }
        };
        let parse_pair = |slice: &str| {
            u8::from_str_radix(slice, 16).expect("validated hexadecimal pair")
        };
        Ok(Self::new(
            parse_pair(&expanded[0..2]),
            parse_pair(&expanded[2..4]),
            parse_pair(&expanded[4..6]),
        ))
    }

    pub fn to_hex(self) -> String {
        format!("#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
    }
}

/// Free-function form of [`ThemeColor::parse`].
pub fn parse_hex_color(input: &str) -> Result<ThemeColor, String> {
    ThemeColor::parse(input)
}

impl Default for ThemeColor {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl fmt::Display for ThemeColor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl FromStr for ThemeColor {
    type Err = String;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        Self::parse(input)
    }
}

impl Serialize for ThemeColor {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.to_hex())
    }
}

impl<'de> Deserialize<'de> for ThemeColor {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

/// Fade state machine for the minimal-mode edge-revealed toolbar.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct EdgeReveal {
    alpha: f32,
}

impl EdgeReveal {
    pub const fn new() -> Self {
        Self { alpha: 0.0 }
    }

    pub const fn alpha(&self) -> f32 {
        self.alpha
    }

    pub const fn is_visible(&self) -> bool {
        self.alpha > 0.001
    }

    pub fn reset(&mut self) {
        self.alpha = 0.0;
    }

    /// Advance the fade toward `1.0` when `reveal` is true or toward `0.0`
    /// when false. Returns the new opacity in `[0.0, 1.0]`.
    pub fn update(&mut self, reveal: bool, dt: Duration, fade_duration: Duration) -> f32 {
        let step = if fade_duration.is_zero() {
            1.0
        } else {
            dt.as_secs_f32() / fade_duration.as_secs_f32()
        };
        if reveal {
            self.alpha = (self.alpha + step).clamp(0.0, 1.0);
        } else {
            self.alpha = (self.alpha - step).clamp(0.0, 1.0);
        }
        self.alpha
    }

    /// Whether another frame is needed to finish the current transition.
    pub const fn is_animating(&self, reveal: bool) -> bool {
        if reveal {
            self.alpha < 1.0
        } else {
            self.alpha > 0.0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toolbar_mode_toggles_between_minimal_and_toolbar() {
        let mut mode = ToolbarMode::default();
        assert_eq!(mode, ToolbarMode::Minimal);
        mode = mode.toggled();
        assert_eq!(mode, ToolbarMode::Toolbar);
        assert_eq!(mode.as_str(), "toolbar");
        mode = mode.toggled();
        assert_eq!(mode, ToolbarMode::Minimal);
        assert_eq!("minimal".parse::<ToolbarMode>(), Ok(ToolbarMode::Minimal));
        assert_eq!("TOOLBAR".parse::<ToolbarMode>(), Ok(ToolbarMode::Toolbar));
        assert!("extended".parse::<ToolbarMode>().is_err());
    }

    #[test]
    fn theme_mode_parses_supported_values() {
        assert_eq!(ThemeMode::default(), ThemeMode::Dark);
        assert_eq!("dark".parse::<ThemeMode>(), Ok(ThemeMode::Dark));
        assert_eq!("light".parse::<ThemeMode>(), Ok(ThemeMode::Light));
        assert_eq!("system".parse::<ThemeMode>(), Ok(ThemeMode::System));
        assert!("auto".parse::<ThemeMode>().is_err());
    }

    #[test]
    fn theme_color_parses_valid_hex_forms() {
        assert_eq!(
            parse_hex_color("#2096A5"),
            Ok(ThemeColor::new(0x20, 0x96, 0xA5))
        );
        assert_eq!(
            parse_hex_color("2096a5"),
            Ok(ThemeColor::new(0x20, 0x96, 0xA5))
        );
        assert_eq!(
            parse_hex_color("  #fff  "),
            Ok(ThemeColor::new(0xFF, 0xFF, 0xFF))
        );
        assert_eq!(parse_hex_color("#000000"), Ok(ThemeColor::new(0, 0, 0)));
        assert_eq!(ThemeColor::DEFAULT.to_hex(), "#2096A5");
        assert_eq!(ThemeColor::default(), ThemeColor::DEFAULT);
    }

    #[test]
    fn theme_color_rejects_invalid_hex() {
        for invalid in ["", "#", "12", "#12345", "#1234567", "#GGGGGG", "#20-96-A5", "#ff", "blue"] {
            let error = parse_hex_color(invalid).expect_err("must reject invalid color");
            assert!(
                error.contains("invalid theme_color"),
                "input {invalid:?} error {error:?}"
            );
        }
    }

    #[test]
    fn edge_reveal_fades_in_and_out_with_clamping() {
        let fade = Duration::from_millis(200);
        let mut reveal = EdgeReveal::new();
        assert_eq!(reveal.alpha(), 0.0);
        assert!(!reveal.is_visible());

        reveal.update(true, Duration::from_millis(100), fade);
        assert!((reveal.alpha() - 0.5).abs() < 1e-6);
        assert!(reveal.is_visible());
        reveal.update(true, Duration::from_millis(500), fade);
        assert_eq!(reveal.alpha(), 1.0);
        assert!(!reveal.is_animating(true));

        reveal.update(false, Duration::from_millis(100), fade);
        assert!((reveal.alpha() - 0.5).abs() < 1e-6);
        assert!(reveal.is_animating(false));
        reveal.update(false, Duration::from_millis(500), fade);
        assert_eq!(reveal.alpha(), 0.0);
        assert!(!reveal.is_visible());
    }
}
