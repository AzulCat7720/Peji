//! Unified user configuration: built-in defaults plus `config.toml` overrides.
//!
//! The file lives in the platform config directory (`<config>/peji/config.toml`).
//! Only keys explicitly present in the user file override the built-in defaults;
//! the existing `[ocr]` and `[metadata]` sections are part of the same file.
//!
//! ```toml
//! [keybindings]
//! next_file = "n"
//! copy = "Ctrl+C"
//!
//! [commands]
//! alias q = "quit"
//!
//! [ocr]
//! enabled = false
//!
//! [metadata]
//! backup = true
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use core_types::Command;
use serde::{Deserialize, Serialize};

use crate::appearance::{ThemeColor, ThemeMode, ToolbarMode};
use crate::metadata_writeback::WritebackSettings;
use crate::ocr::OcrSettings;

/// Configurable named keys. Single character keys use [`KeyCode::Char`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum KeyCode {
    Char(char),
    Alt,
    Enter,
    Escape,
    Tab,
    Backspace,
    Delete,
    Insert,
    Home,
    End,
    PageUp,
    PageDown,
    Up,
    Down,
    Left,
    Right,
    Space,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
}

impl KeyCode {
    pub fn display_name(self) -> String {
        match self {
            Self::Char('+') => "Plus".to_string(),
            Self::Char('-') => "Minus".to_string(),
            Self::Char(',') => "Comma".to_string(),
            Self::Char(c) => c.to_string(),
            Self::Alt => "Alt".to_string(),
            Self::Enter => "Enter".to_string(),
            Self::Escape => "Escape".to_string(),
            Self::Tab => "Tab".to_string(),
            Self::Backspace => "Backspace".to_string(),
            Self::Delete => "Delete".to_string(),
            Self::Insert => "Insert".to_string(),
            Self::Home => "Home".to_string(),
            Self::End => "End".to_string(),
            Self::PageUp => "PageUp".to_string(),
            Self::PageDown => "PageDown".to_string(),
            Self::Up => "Up".to_string(),
            Self::Down => "Down".to_string(),
            Self::Left => "Left".to_string(),
            Self::Right => "Right".to_string(),
            Self::Space => "Space".to_string(),
            Self::F1 => "F1".to_string(),
            Self::F2 => "F2".to_string(),
            Self::F3 => "F3".to_string(),
            Self::F4 => "F4".to_string(),
            Self::F5 => "F5".to_string(),
            Self::F6 => "F6".to_string(),
            Self::F7 => "F7".to_string(),
            Self::F8 => "F8".to_string(),
            Self::F9 => "F9".to_string(),
            Self::F10 => "F10".to_string(),
            Self::F11 => "F11".to_string(),
            Self::F12 => "F12".to_string(),
        }
    }
}

/// One parsed key binding, e.g. `Ctrl+Shift+PageUp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct KeyBinding {
    pub key: KeyCode,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

impl KeyBinding {
    pub const fn new(key: KeyCode, ctrl: bool, shift: bool, alt: bool) -> Self {
        Self {
            key,
            ctrl,
            shift,
            alt,
        }
    }

    /// Parse a binding string such as `"Right"`, `"Ctrl+C"`, `"Shift+PageUp"`
    /// or `"Ctrl+Plus"`.
    pub fn parse(input: &str) -> Result<Self, String> {
        let raw = input.trim();
        if raw.is_empty() {
            return Err("empty key binding".to_string());
        }
        if raw == "+" {
            return Ok(Self::new(KeyCode::Char('+'), false, false, false));
        }

        let parts: Vec<&str> = raw.split('+').map(str::trim).collect();
        if parts.iter().any(|part| part.is_empty()) {
            return Err(format!(
                "invalid key binding '{raw}': empty modifier/key segment (use 'Plus' for the + key)"
            ));
        }
        let (key_token, modifier_tokens) = parts
            .split_last()
            .expect("split always has at least one element");

        let mut ctrl = false;
        let mut shift = false;
        let mut alt = false;
        for token in modifier_tokens {
            match token.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => {
                    if ctrl {
                        return Err(format!("invalid key binding '{raw}': duplicate Ctrl modifier"));
                    }
                    ctrl = true;
                }
                "shift" => {
                    if shift {
                        return Err(format!(
                            "invalid key binding '{raw}': duplicate Shift modifier"
                        ));
                    }
                    shift = true;
                }
                "alt" | "option" => {
                    if alt {
                        return Err(format!("invalid key binding '{raw}': duplicate Alt modifier"));
                    }
                    alt = true;
                }
                other => {
                    return Err(format!(
                        "invalid key binding '{raw}': unsupported modifier '{other}' (expected Ctrl, Shift or Alt)"
                    ));
                }
            }
        }
        let key = parse_key(key_token)
            .map_err(|message| format!("invalid key binding '{raw}': {message}"))?;
        Ok(Self {
            key,
            ctrl,
            shift,
            alt,
        })
    }
}

impl fmt::Display for KeyBinding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.ctrl {
            write!(f, "Ctrl+")?;
        }
        if self.shift {
            write!(f, "Shift+")?;
        }
        if self.alt {
            write!(f, "Alt+")?;
        }
        write!(f, "{}", self.key.display_name())
    }
}

fn parse_key(token: &str) -> Result<KeyCode, String> {
    if token.is_empty() {
        return Err("missing key".to_string());
    }
    let lower = token.to_ascii_lowercase();
    let named = match lower.as_str() {
        "alt" => Some(KeyCode::Alt),
        "enter" | "return" => Some(KeyCode::Enter),
        "escape" | "esc" => Some(KeyCode::Escape),
        "tab" => Some(KeyCode::Tab),
        "backspace" | "back" => Some(KeyCode::Backspace),
        "delete" | "del" => Some(KeyCode::Delete),
        "insert" | "ins" => Some(KeyCode::Insert),
        "home" => Some(KeyCode::Home),
        "end" => Some(KeyCode::End),
        "pageup" | "pgup" => Some(KeyCode::PageUp),
        "pagedown" | "pgdn" => Some(KeyCode::PageDown),
        "up" | "arrowup" => Some(KeyCode::Up),
        "down" | "arrowdown" => Some(KeyCode::Down),
        "left" | "arrowleft" => Some(KeyCode::Left),
        "right" | "arrowright" => Some(KeyCode::Right),
        "space" | "spacebar" => Some(KeyCode::Space),
        "plus" => Some(KeyCode::Char('+')),
        "minus" => Some(KeyCode::Char('-')),
        "slash" => Some(KeyCode::Char('/')),
        "comma" => Some(KeyCode::Char(',')),
        "period" | "dot" => Some(KeyCode::Char('.')),
        "semicolon" => Some(KeyCode::Char(';')),
        "quote" | "apostrophe" => Some(KeyCode::Char('\'')),
        "equals" | "equal" => Some(KeyCode::Char('=')),
        "f1" => Some(KeyCode::F1),
        "f2" => Some(KeyCode::F2),
        "f3" => Some(KeyCode::F3),
        "f4" => Some(KeyCode::F4),
        "f5" => Some(KeyCode::F5),
        "f6" => Some(KeyCode::F6),
        "f7" => Some(KeyCode::F7),
        "f8" => Some(KeyCode::F8),
        "f9" => Some(KeyCode::F9),
        "f10" => Some(KeyCode::F10),
        "f11" => Some(KeyCode::F11),
        "f12" => Some(KeyCode::F12),
        _ => None,
    };
    if let Some(key) = named {
        return Ok(key);
    }

    let mut chars = token.chars();
    let first = chars.next().expect("token is not empty");
    if chars.next().is_none() {
        if first.is_control() || first.is_whitespace() {
            return Err(format!("key '{token}' is not a printable character"));
        }
        return Ok(KeyCode::Char(if first.is_ascii_alphabetic() {
            first.to_ascii_uppercase()
        } else {
            first
        }));
    }
    Err(format!("unknown key '{token}'"))
}

/// Actions that a key can be mapped to. The action names are the keys used in
/// the `[keybindings]` section.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Action {
    NextFile,
    PrevFile,
    CommandBar,
    Copy,
    OcrPage,
    ZoomIn,
    ZoomOut,
    FitToWindow,
    ActualSize,
    Rotate,
    ClearSelection,
    Settings,
    ToggleToolbar,
    ToggleFullscreen,
    Quit,
}

impl Action {
    pub const ALL: [Action; 15] = [
        Action::NextFile,
        Action::PrevFile,
        Action::CommandBar,
        Action::Copy,
        Action::OcrPage,
        Action::ZoomIn,
        Action::ZoomOut,
        Action::FitToWindow,
        Action::ActualSize,
        Action::Rotate,
        Action::ClearSelection,
        Action::Settings,
        Action::ToggleToolbar,
        Action::ToggleFullscreen,
        Action::Quit,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::NextFile => "next_file",
            Self::PrevFile => "prev_file",
            Self::CommandBar => "command_bar",
            Self::Copy => "copy",
            Self::OcrPage => "ocr_page",
            Self::ZoomIn => "zoom_in",
            Self::ZoomOut => "zoom_out",
            Self::FitToWindow => "fit_to_window",
            Self::ActualSize => "actual_size",
            Self::Rotate => "rotate",
            Self::ClearSelection => "clear_selection",
            Self::Settings => "settings",
            Self::ToggleToolbar => "toggle_toolbar",
            Self::ToggleFullscreen => "toggle_fullscreen",
            Self::Quit => "quit",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "next_file" | "next" => Some(Self::NextFile),
            "prev_file" | "previous_file" | "prev" => Some(Self::PrevFile),
            "command_bar" => Some(Self::CommandBar),
            "copy" => Some(Self::Copy),
            "ocr_page" => Some(Self::OcrPage),
            "zoom_in" => Some(Self::ZoomIn),
            "zoom_out" => Some(Self::ZoomOut),
            "fit_to_window" | "fit" => Some(Self::FitToWindow),
            "actual_size" => Some(Self::ActualSize),
            "rotate" | "rot" => Some(Self::Rotate),
            "clear_selection" => Some(Self::ClearSelection),
            "settings" => Some(Self::Settings),
            "toggle_toolbar" | "toggle_toolbar_mode" => Some(Self::ToggleToolbar),
            "toggle_fullscreen" | "fullscreen" => Some(Self::ToggleFullscreen),
            "quit" => Some(Self::Quit),
            _ => None,
        }
    }

    /// Fixed command translation. `CommandBar`, `ZoomIn` and `ZoomOut` need
    /// UI context (opening the prompt / a zoom anchor) and are handled by the
    /// shell using the shared [`Command`] variants. `OcrPage` needs document
    /// pixel/rendered-page context and is dispatched directly by the shell.
    pub fn to_command(self) -> Option<Command> {
        match self {
            Self::NextFile => Some(Command::NextPage),
            Self::PrevFile => Some(Command::PreviousPage),
            Self::Copy => Some(Command::CopySelection),
            Self::FitToWindow => Some(Command::FitToWindow),
            Self::ActualSize => Some(Command::ActualSize),
            Self::Rotate => Some(Command::Rotate { degrees: 90.0 }),
            Self::ClearSelection => Some(Command::ClearSelection),
            Self::Quit => Some(Command::Quit),
            Self::CommandBar
            | Self::OcrPage
            | Self::ZoomIn
            | Self::ZoomOut
            | Self::Settings
            | Self::ToggleToolbar
            | Self::ToggleFullscreen => None,
        }
    }
}

impl fmt::Display for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.name())
    }
}

/// Source of an effective setting, used by `/config show`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindingSource {
    Default,
    User,
}

impl BindingSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::User => "user",
        }
    }
}

pub const DEFAULT_HISTORY_LIMIT: usize = 500;
pub const MIN_HISTORY_LIMIT: usize = 1;
pub const MAX_HISTORY_LIMIT: usize = 5000;
pub const DEFAULT_THUMBNAIL_CACHE_LIMIT: usize = 200;
pub const MIN_THUMBNAIL_CACHE_LIMIT: usize = 1;
pub const MAX_THUMBNAIL_CACHE_LIMIT: usize = 2000;

/// Settings under `[general]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralSettings {
    /// Maximum number of persisted command-bar history entries.
    pub history_limit: usize,
    /// Persisted interface mode: `minimal` (default) or `toolbar`.
    pub toolbar_mode: ToolbarMode,
    /// Persisted theme preference: `dark` (default), `light` or `system`.
    pub theme_mode: ThemeMode,
    /// Accent color as `#RRGGBB`.
    pub theme_color: ThemeColor,
    /// Whether the toolbar-mode thumbnail strip is shown.
    pub thumbnails: bool,
    /// Maximum number of in-memory thumbnail cache entries.
    pub thumbnail_cache_limit: usize,
}

impl Default for GeneralSettings {
    fn default() -> Self {
        Self {
            history_limit: DEFAULT_HISTORY_LIMIT,
            toolbar_mode: ToolbarMode::Minimal,
            theme_mode: ThemeMode::Dark,
            theme_color: ThemeColor::DEFAULT,
            thumbnails: true,
            thumbnail_cache_limit: DEFAULT_THUMBNAIL_CACHE_LIMIT,
        }
    }
}

/// Built-in keybindings. These exactly match the shortcuts Peji had before
/// the configuration system existed (plus the standard Ctrl+Plus/Minus zoom
/// pair reserved in the schema).
pub fn default_bindings() -> BTreeMap<Action, Vec<KeyBinding>> {
    let parse = |text: &str| KeyBinding::parse(text).expect("built-in binding is valid");
    let mut map = BTreeMap::new();
    map.insert(
        Action::NextFile,
        vec![parse("Right"), parse("Space"), parse("PageDown")],
    );
    map.insert(Action::PrevFile, vec![parse("Left"), parse("PageUp")]);
    map.insert(Action::CommandBar, vec![parse("/")]);
    map.insert(Action::Copy, vec![parse("Ctrl+C")]);
    map.insert(Action::OcrPage, vec![parse("Ctrl+Shift+O")]);
    map.insert(Action::ZoomIn, vec![parse("Ctrl+Plus")]);
    map.insert(Action::ZoomOut, vec![parse("Ctrl+Minus")]);
    map.insert(Action::FitToWindow, vec![parse("0")]);
    map.insert(Action::ActualSize, vec![parse("1")]);
    map.insert(Action::Rotate, vec![parse("R")]);
    map.insert(Action::ClearSelection, vec![parse("Escape")]);
    map.insert(Action::Settings, vec![parse("Ctrl+Comma")]);
    map.insert(Action::ToggleToolbar, vec![parse("Alt")]);
    map.insert(Action::ToggleFullscreen, vec![parse("F11")]);
    map.insert(Action::Quit, Vec::new());
    map
}

/// Resolved keybindings with source annotations and reverse lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedKeybindings {
    bindings: BTreeMap<Action, Vec<KeyBinding>>,
    sources: BTreeMap<Action, BindingSource>,
}

impl ResolvedKeybindings {
    pub fn defaults() -> Self {
        let bindings = default_bindings();
        let sources = Action::ALL
            .into_iter()
            .map(|action| (action, BindingSource::Default))
            .collect();
        Self { bindings, sources }
    }

    pub fn bindings_for(&self, action: Action) -> &[KeyBinding] {
        self.bindings
            .get(&action)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn source(&self, action: Action) -> BindingSource {
        self.sources
            .get(&action)
            .copied()
            .unwrap_or(BindingSource::Default)
    }

    /// Return the action bound to `binding`, if any. Conflicting bindings are
    /// removed during config resolution, so this lookup is deterministic.
    pub fn action_for(&self, binding: &KeyBinding) -> Option<Action> {
        Action::ALL
            .into_iter()
            .find(|action| self.bindings_for(*action).contains(binding))
    }
}

/// A non-fatal configuration problem reported in the status bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigWarning {
    pub line: Option<usize>,
    pub item: String,
    pub message: String,
}

impl fmt::Display for ConfigWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(line) = self.line {
            write!(f, "line {line} {}: {}", self.item, self.message)
        } else {
            write!(f, "{}: {}", self.item, self.message)
        }
    }
}

/// Configuration errors. Binding/alias errors always identify the source item
/// and (when available) the line number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    Io {
        path: PathBuf,
        message: String,
    },
    Syntax {
        path: PathBuf,
        message: String,
    },
    Invalid {
        path: PathBuf,
        line: Option<usize>,
        item: String,
        message: String,
    },
    AlreadyExists {
        path: PathBuf,
    },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, message } => {
                write!(f, "failed to read '{}': {message}", path.display())
            }
            Self::Syntax { path, message } => {
                write!(f, "failed to parse '{}': {message}", path.display())
            }
            Self::Invalid {
                path,
                line,
                item,
                message,
            } => {
                if let Some(line) = line {
                    write!(f, "{}:{line}: {item}: {message}", path.display())
                } else {
                    write!(f, "{}: {item}: {message}", path.display())
                }
            }
            Self::AlreadyExists { path } => {
                write!(
                    f,
                    "config file already exists (refusing to overwrite): {}",
                    path.display()
                )
            }
        }
    }
}

impl std::error::Error for ConfigError {}

/// Command aliases from `[commands]`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AliasMap {
    aliases: BTreeMap<String, String>,
}

impl AliasMap {
    pub fn new(aliases: BTreeMap<String, String>) -> Self {
        Self { aliases }
    }

    pub fn get(&self, alias: &str) -> Option<&str> {
        self.aliases.get(&alias.to_ascii_lowercase()).map(String::as_str)
    }

    pub fn entries(&self) -> impl Iterator<Item = (&str, &str)> {
        self.aliases.iter().map(|(alias, target)| (alias.as_str(), target.as_str()))
    }

    pub fn is_empty(&self) -> bool {
        self.aliases.is_empty()
    }

    /// Expand the first token of a command-bar line if it matches an alias.
    /// Arguments after the alias are preserved.
    pub fn expand(&self, input: &str) -> String {
        let trimmed = input.trim();
        let body = trimmed.strip_prefix('/').unwrap_or(trimmed).trim();
        if body.is_empty() {
            return input.to_string();
        }
        let (name, rest) = match body.find(char::is_whitespace) {
            Some(index) => (&body[..index], &body[index..]),
            None => (body, ""),
        };
        let Some(target) = self.get(name) else {
            return input.to_string();
        };

        let mut expanded = format!("{target}{rest}");
        let mut seen = BTreeSet::new();
        seen.insert(name.to_ascii_lowercase());
        for _ in 0..16 {
            let expanded_body = expanded
                .trim()
                .strip_prefix('/')
                .unwrap_or(expanded.trim())
                .trim();
            if expanded_body.is_empty() {
                break;
            }
            let (next_name, next_rest) = match expanded_body.find(char::is_whitespace) {
                Some(index) => (&expanded_body[..index], &expanded_body[index..]),
                None => (expanded_body, ""),
            };
            let key = next_name.to_ascii_lowercase();
            if !seen.insert(key.clone()) {
                break;
            }
            let Some(next_target) = self.get(&key) else {
                break;
            };
            expanded = format!("{next_target}{next_rest}");
        }
        expanded
    }
}

const BASE_COMMANDS: &[&str] = &[
    "next", "prev", "fit", "rot", "quit", "zoom", "page", "copy", "meta", "ocr", "config",
    "reload", "help", "open", "goto", "settings",
];

fn is_known_base_command(name: &str) -> bool {
    BASE_COMMANDS
        .iter()
        .any(|candidate| candidate.eq_ignore_ascii_case(name))
}

/// Effective configuration after merging defaults with the user file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedConfig {
    pub general: GeneralSettings,
    pub keybindings: ResolvedKeybindings,
    pub aliases: AliasMap,
    pub ocr: OcrSettings,
    pub metadata: WritebackSettings,
    pub warnings: Vec<ConfigWarning>,
}

impl Default for LoadedConfig {
    fn default() -> Self {
        Self {
            general: GeneralSettings::default(),
            keybindings: ResolvedKeybindings::defaults(),
            aliases: AliasMap::default(),
            ocr: OcrSettings::default(),
            metadata: WritebackSettings::default(),
            warnings: Vec::new(),
        }
    }
}

impl LoadedConfig {
    pub fn conflict_summary(&self) -> Option<String> {
        if self.warnings.is_empty() {
            return None;
        }
        let lines: Vec<String> = self.warnings.iter().map(ToString::to_string).collect();
        Some(format!(
            "Config conflicts (reverted to defaults): {}",
            lines.join("; ")
        ))
    }

    /// Human-readable `/config show` output with source annotations.
    pub fn show_text(&self, path: Option<&Path>) -> String {
        let mut out = String::new();
        out.push_str("Effective configuration");
        if let Some(path) = path {
            out.push_str(&format!(" ({})", path.display()));
        }
        out.push_str("\n[general]\n");
        let default_general = GeneralSettings::default();
        out.push_str(&format!(
            "history_limit = {} ({})\n",
            self.general.history_limit,
            if self.general.history_limit == default_general.history_limit {
                "default"
            } else {
                "user"
            }
        ));
        out.push_str(&format!(
            "toolbar_mode = \"{}\" ({})\n",
            self.general.toolbar_mode,
            if self.general.toolbar_mode == default_general.toolbar_mode {
                "default"
            } else {
                "user"
            }
        ));
        out.push_str(&format!(
            "theme_mode = \"{}\" ({})\n",
            self.general.theme_mode,
            if self.general.theme_mode == default_general.theme_mode {
                "default"
            } else {
                "user"
            }
        ));
        out.push_str(&format!(
            "theme_color = \"{}\" ({})\n",
            self.general.theme_color.to_hex(),
            if self.general.theme_color == default_general.theme_color {
                "default"
            } else {
                "user"
            }
        ));
        out.push_str(&format!(
            "thumbnails = {} ({})\n",
            self.general.thumbnails,
            if self.general.thumbnails == default_general.thumbnails {
                "default"
            } else {
                "user"
            }
        ));
        out.push_str(&format!(
            "thumbnail_cache_limit = {} ({})\n",
            self.general.thumbnail_cache_limit,
            if self.general.thumbnail_cache_limit == default_general.thumbnail_cache_limit {
                "default"
            } else {
                "user"
            }
        ));
        out.push_str("[keybindings]\n");
        for action in Action::ALL {
            let bindings = self.keybindings.bindings_for(action);
            let value = if bindings.is_empty() {
                "(unbound)".to_string()
            } else {
                bindings
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            out.push_str(&format!(
                "{} = {} ({})\n",
                action.name(),
                value,
                self.keybindings.source(action).label()
            ));
        }
        out.push_str("[commands]\n");
        if self.aliases.is_empty() {
            out.push_str("(no aliases) (default)\n");
        } else {
            for (alias, target) in self.aliases.entries() {
                out.push_str(&format!("{alias} = \"{target}\" (user)\n"));
            }
        }
        let default_ocr = OcrSettings::default();
        out.push_str("[ocr]\n");
        out.push_str(&format!(
            "enabled = {} ({})\n",
            self.ocr.enabled,
            if self.ocr.enabled == default_ocr.enabled {
                "default"
            } else {
                "user"
            }
        ));
        out.push_str(&format!(
            "current_plan = {} ({})\n",
            self.ocr
                .current_plan
                .as_deref()
                .map(|plan| format!("\"{plan}\""))
                .unwrap_or_else(|| "none".to_string()),
            if self.ocr.current_plan == default_ocr.current_plan {
                "default"
            } else {
                "user"
            }
        ));
        out.push_str(&format!(
            "installed_plans = {:?} ({})\n",
            self.ocr.installed_plans,
            if self.ocr.installed_plans == default_ocr.installed_plans {
                "default"
            } else {
                "user"
            }
        ));
        let default_metadata = WritebackSettings::default();
        out.push_str("[metadata]\n");
        out.push_str(&format!(
            "backup = {} ({})\n",
            self.metadata.backup,
            if self.metadata.backup == default_metadata.backup {
                "default"
            } else {
                "user"
            }
        ));
        out.trim_end().to_string()
    }
}

/// Load `config.toml` at `path`. A missing or empty file yields the built-in
/// defaults without warnings. Binding conflicts are resolved by reverting the
/// offending actions to their defaults while keeping the rest of the config.
pub fn load_config(path: &Path) -> Result<LoadedConfig, ConfigError> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(LoadedConfig::default());
        }
        Err(error) => {
            return Err(ConfigError::Io {
                path: path.to_path_buf(),
                message: error.to_string(),
            });
        }
    };
    if text.trim().is_empty() {
        return Ok(LoadedConfig::default());
    }

    let source = normalize_command_aliases(&text);
    let root: toml::Value = toml::from_str(&source).map_err(|error| ConfigError::Syntax {
        path: path.to_path_buf(),
        message: error.to_string(),
    })?;
    let table = root.as_table().ok_or_else(|| ConfigError::Syntax {
        path: path.to_path_buf(),
        message: "top-level config must be a table".to_string(),
    })?;

    // [general]
    let general = match table.get("general") {
        Some(value) => {
            let settings: GeneralSettings = value
                .clone()
                .try_into::<GeneralSettings>()
                .map_err(|error| ConfigError::Invalid {
                    path: path.to_path_buf(),
                    line: find_section_line(&source, "general"),
                    item: "[general]".to_string(),
                    message: error.to_string(),
                })?;
            if !(MIN_HISTORY_LIMIT..=MAX_HISTORY_LIMIT).contains(&settings.history_limit) {
                return Err(ConfigError::Invalid {
                    path: path.to_path_buf(),
                    line: find_entry_line(&source, "general", "history_limit"),
                    item: "general.history_limit".to_string(),
                    message: format!(
                        "history_limit must be between {MIN_HISTORY_LIMIT} and {MAX_HISTORY_LIMIT}, got {}",
                        settings.history_limit
                    ),
                });
            }
            if !(MIN_THUMBNAIL_CACHE_LIMIT..=MAX_THUMBNAIL_CACHE_LIMIT)
                .contains(&settings.thumbnail_cache_limit)
            {
                return Err(ConfigError::Invalid {
                    path: path.to_path_buf(),
                    line: find_entry_line(&source, "general", "thumbnail_cache_limit"),
                    item: "general.thumbnail_cache_limit".to_string(),
                    message: format!(
                        "thumbnail_cache_limit must be between {MIN_THUMBNAIL_CACHE_LIMIT} and {MAX_THUMBNAIL_CACHE_LIMIT}, got {}",
                        settings.thumbnail_cache_limit
                    ),
                });
            }
            settings
        }
        None => GeneralSettings::default(),
    };

    // [keybindings]
    let mut user_bindings: BTreeMap<Action, (Vec<KeyBinding>, Option<usize>)> = BTreeMap::new();
    if let Some(value) = table.get("keybindings") {
        let section_line = find_section_line(&source, "keybindings");
        let bindings_table = value.as_table().ok_or_else(|| ConfigError::Invalid {
            path: path.to_path_buf(),
            line: section_line,
            item: "[keybindings]".to_string(),
            message: "expected a table of action = binding entries".to_string(),
        })?;
        for (action_name, value) in bindings_table {
            let line = find_entry_line(&source, "keybindings", action_name);
            let item = format!("keybindings.{action_name}");
            let action = Action::parse(action_name).ok_or_else(|| ConfigError::Invalid {
                path: path.to_path_buf(),
                line,
                item: item.clone(),
                message: format!(
                    "unknown action '{action_name}' (known: {})",
                    Action::ALL
                        .iter()
                        .map(|action| action.name())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            })?;
            let specs = binding_specs(value).map_err(|message| ConfigError::Invalid {
                path: path.to_path_buf(),
                line,
                item: item.clone(),
                message,
            })?;
            let mut parsed = Vec::with_capacity(specs.len());
            for spec in specs {
                let binding = KeyBinding::parse(spec).map_err(|message| ConfigError::Invalid {
                    path: path.to_path_buf(),
                    line,
                    item: item.clone(),
                    message,
                })?;
                parsed.push(binding);
            }
            if user_bindings.insert(action, (parsed, line)).is_some() {
                return Err(ConfigError::Invalid {
                    path: path.to_path_buf(),
                    line,
                    item,
                    message: "action is configured more than once".to_string(),
                });
            }
        }
    }

    // [commands]
    let mut alias_entries: BTreeMap<String, (String, Option<usize>)> = BTreeMap::new();
    if let Some(value) = table.get("commands") {
        let section_line = find_section_line(&source, "commands");
        let commands_table = value.as_table().ok_or_else(|| ConfigError::Invalid {
            path: path.to_path_buf(),
            line: section_line,
            item: "[commands]".to_string(),
            message: "expected a table of aliases".to_string(),
        })?;
        for (raw_key, value) in commands_table {
            if raw_key == "alias"
                && let Some(nested) = value.as_table()
            {
                for (alias, target) in nested {
                    let line = find_entry_line(&source, "commands.alias", alias);
                    collect_alias(
                        path,
                        &source,
                        alias,
                        target,
                        line,
                        &mut alias_entries,
                    )?;
                }
                continue;
            }
            let normalized_key = raw_key
                .trim()
                .strip_prefix("alias ")
                .map(str::trim)
                .unwrap_or(raw_key.trim());
            let line = find_entry_line(&source, "commands", raw_key);
            collect_alias(
                path,
                &source,
                normalized_key,
                value,
                line,
                &mut alias_entries,
            )?;
        }
    }

    let aliases = build_aliases(path, &source, &alias_entries)?;

    // [ocr]
    let ocr = match table.get("ocr") {
        Some(value) => value
            .clone()
            .try_into::<OcrSettings>()
            .map_err(|error| ConfigError::Invalid {
                path: path.to_path_buf(),
                line: find_section_line(&source, "ocr"),
                item: "[ocr]".to_string(),
                message: error.to_string(),
            })?,
        None => OcrSettings::default(),
    };

    // [metadata]
    let metadata = match table.get("metadata") {
        Some(value) => value
            .clone()
            .try_into::<WritebackSettings>()
            .map_err(|error| ConfigError::Invalid {
                path: path.to_path_buf(),
                line: find_section_line(&source, "metadata"),
                item: "[metadata]".to_string(),
                message: error.to_string(),
            })?,
        None => WritebackSettings::default(),
    };

    let (keybindings, warnings) = resolve_keybindings(user_bindings);
    Ok(LoadedConfig {
        general,
        keybindings,
        aliases,
        ocr,
        metadata,
        warnings,
    })
}

fn binding_specs(value: &toml::Value) -> Result<Vec<&str>, String> {
    match value {
        toml::Value::String(spec) => Ok(vec![spec.as_str()]),
        toml::Value::Array(items) => {
            let mut specs = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    toml::Value::String(spec) => specs.push(spec.as_str()),
                    _ => {
                        return Err(
                            "bindings array must contain only strings".to_string()
                        );
                    }
                }
            }
            Ok(specs)
        }
        _ => Err("expected a binding string or an array of binding strings".to_string()),
    }
}

fn collect_alias(
    path: &Path,
    _source: &str,
    alias: &str,
    value: &toml::Value,
    line: Option<usize>,
    out: &mut BTreeMap<String, (String, Option<usize>)>,
) -> Result<(), ConfigError> {
    let name = alias.trim().to_ascii_lowercase();
    let item = format!("commands.{alias}");
    let target = value
        .as_str()
        .ok_or_else(|| ConfigError::Invalid {
            path: path.to_path_buf(),
            line,
            item: item.clone(),
            message: "alias target must be a command string".to_string(),
        })?
        .trim()
        .to_string();
    if name.is_empty() || name.chars().any(char::is_whitespace) || name.contains('/') {
        return Err(ConfigError::Invalid {
            path: path.to_path_buf(),
            line,
            item,
            message: "alias name must be a single token without '/'".to_string(),
        });
    }
    if is_known_base_command(&name) {
        return Err(ConfigError::Invalid {
            path: path.to_path_buf(),
            line,
            item,
            message: format!("alias '{name}' conflicts with a built-in command name"),
        });
    }
    if target.is_empty() {
        return Err(ConfigError::Invalid {
            path: path.to_path_buf(),
            line,
            item,
            message: "alias target must not be empty".to_string(),
        });
    }
    if out.insert(name.clone(), (target, line)).is_some() {
        return Err(ConfigError::Invalid {
            path: path.to_path_buf(),
            line,
            item,
            message: format!("alias '{name}' is defined more than once"),
        });
    }
    Ok(())
}

fn build_aliases(
    path: &Path,
    _source: &str,
    entries: &BTreeMap<String, (String, Option<usize>)>,
) -> Result<AliasMap, ConfigError> {
    let raw: BTreeMap<String, String> = entries
        .iter()
        .map(|(alias, (target, _))| (alias.clone(), target.clone()))
        .collect();
    let map = AliasMap::new(raw);
    for (alias, (target, line)) in entries {
        let target_name = target
            .trim()
            .strip_prefix('/')
            .unwrap_or(target.trim())
            .split_whitespace()
            .next()
            .unwrap_or("");
        if target_name.is_empty() {
            return Err(ConfigError::Invalid {
                path: path.to_path_buf(),
                line: *line,
                item: format!("commands.{alias}"),
                message: "alias target must start with a command name".to_string(),
            });
        }
        let target_lower = target_name.to_ascii_lowercase();
        if !is_known_base_command(&target_lower) && !map.aliases.contains_key(&target_lower) {
            return Err(ConfigError::Invalid {
                path: path.to_path_buf(),
                line: *line,
                item: format!("commands.{alias}"),
                message: format!("unknown alias target command '{target_name}'"),
            });
        }
        // Detect cycles by tracing the expansion chain.
        let mut visited = BTreeSet::new();
        let mut cursor = target_lower;
        loop {
            if !visited.insert(cursor.clone()) {
                return Err(ConfigError::Invalid {
                    path: path.to_path_buf(),
                    line: *line,
                    item: format!("commands.{alias}"),
                    message: format!("alias cycle involving '{cursor}'"),
                });
            }
            if is_known_base_command(&cursor) {
                break;
            }
            let Some(next) = map.aliases.get(&cursor) else {
                break;
            };
            cursor = next
                .trim()
                .strip_prefix('/')
                .unwrap_or(next.trim())
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
        }
    }
    Ok(map)
}

fn resolve_keybindings(
    user_bindings: BTreeMap<Action, (Vec<KeyBinding>, Option<usize>)>,
) -> (ResolvedKeybindings, Vec<ConfigWarning>) {
    let defaults = default_bindings();
    let mut effective = defaults.clone();
    let mut sources: BTreeMap<Action, BindingSource> = Action::ALL
        .into_iter()
        .map(|action| (action, BindingSource::Default))
        .collect();
    let mut active_user: BTreeMap<Action, (Vec<KeyBinding>, Option<usize>)> = BTreeMap::new();

    for (action, (bindings, line)) in &user_bindings {
        effective.insert(*action, bindings.clone());
        if defaults
            .get(action)
            .map(|default| default != bindings)
            .unwrap_or(true)
        {
            sources.insert(*action, BindingSource::User);
            active_user.insert(*action, (bindings.clone(), *line));
        }
    }

    let mut warnings = Vec::new();
    loop {
        let mut revert: BTreeMap<Action, Vec<(String, Option<usize>)>> = BTreeMap::new();

        // Reserved keys and duplicate entries within one action.
        for (action, (bindings, line)) in &active_user {
            let default = defaults.get(action).cloned().unwrap_or_default();
            for (index, binding) in bindings.iter().enumerate() {
                if is_reserved(binding) && !default.contains(binding) {
                    revert.entry(*action).or_default().push((
                        format!(
                            "key '{binding}' is reserved for the command bar/selection; reverted to default"
                        ),
                        *line,
                    ));
                }
                if bindings[..index].contains(binding) {
                    revert.entry(*action).or_default().push((
                        format!("key '{binding}' is listed more than once; reverted to default"),
                        *line,
                    ));
                }
            }
        }

        // Duplicate keys across actions in the current effective map.
        let mut holders: BTreeMap<KeyBinding, Vec<Action>> = BTreeMap::new();
        for action in Action::ALL {
            if let Some(bindings) = effective.get(&action) {
                for binding in bindings {
                    let entry = holders.entry(*binding).or_default();
                    if !entry.contains(&action) {
                        entry.push(action);
                    }
                }
            }
        }
        for (binding, actions) in &holders {
            if actions.len() < 2 || is_reserved(binding) {
                continue;
            }
            for action in actions {
                if !active_user.contains_key(action) {
                    continue;
                }
                let others: Vec<&str> = actions
                    .iter()
                    .filter(|other| *other != action)
                    .map(|other| other.name())
                    .collect();
                let line = active_user.get(action).and_then(|(_, line)| *line);
                revert.entry(*action).or_default().push((
                    format!(
                        "key '{binding}' is also bound to {}; reverted to default",
                        others.join(", ")
                    ),
                    line,
                ));
            }
        }

        if revert.is_empty() {
            break;
        }
        for (action, mut reasons) in revert {
            if !active_user.remove(&action).is_some() {
                continue;
            }
            effective.insert(action, defaults.get(&action).cloned().unwrap_or_default());
            sources.insert(action, BindingSource::Default);
            reasons.sort();
            reasons.dedup();
            for (message, line) in reasons {
                warnings.push(ConfigWarning {
                    line,
                    item: format!("keybindings.{}", action.name()),
                    message,
                });
            }
        }
    }

    (
        ResolvedKeybindings {
            bindings: effective,
            sources,
        },
        warnings,
    )
}

fn is_reserved(binding: &KeyBinding) -> bool {
    !binding.ctrl
        && !binding.shift
        && !binding.alt
        && matches!(binding.key, KeyCode::Escape | KeyCode::Enter)
}

/// Default configuration file with comments, used by `/config init`.
pub fn render_default_config_toml() -> String {
    let bindings = default_bindings();
    let fmt_action = |action: Action| -> String {
        let list = bindings.get(&action).cloned().unwrap_or_default();
        match list.as_slice() {
            [] => "(unbound)".to_string(),
            [binding] => format!("\"{binding}\""),
            many => format!(
                "[{}]",
                many.iter()
                    .map(|binding| format!("\"{binding}\""))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    };

    format!(
        r##"# Peji user configuration
# Only items present in this file override the built-in defaults.
# After editing, run /reload inside Peji to apply the changes.

[general]
# Maximum number of persisted command-bar history entries.
history_limit = 500
# Interface mode: "minimal" (default) or "toolbar".
# Toggle at runtime with the toggle_toolbar action (default Alt, tap only).
toolbar_mode = "minimal"
# Theme preference: "dark" (default), "light" or "system".
theme_mode = "dark"
# Accent color in #RRGGBB hex.
theme_color = "#2096A5"
# Show the thumbnail strip above the status bar in toolbar mode.
thumbnails = true
# Maximum number of in-memory thumbnails cached (no disk cache).
thumbnail_cache_limit = 200

[keybindings]
# Action names map to a key binding string or an array of binding strings.
# Supported keys: single characters (a, 0, /), named keys (Right, Left, Up,
# Down, PageUp, PageDown, Space, Escape, Enter, Tab, Home, End, Delete,
# Insert, F1-F12, Plus, Minus) and modifiers Ctrl/Shift/Alt.
next_file = {next_file}
prev_file = {prev_file}
command_bar = {command_bar}
settings = {settings}
toggle_toolbar = {toggle_toolbar}
toggle_fullscreen = {toggle_fullscreen}
copy = {copy}
# Whole-page OCR of the current image or scanned PDF page.
ocr_page = {ocr_page}
zoom_in = {zoom_in}
zoom_out = {zoom_out}
fit_to_window = {fit_to_window}
actual_size = {actual_size}
rotate = {rotate}
clear_selection = {clear_selection}
# quit = "Ctrl+Q"

[commands]
# Command aliases: alias <name> = "<command> [arguments...]"
# Example:
# alias q = "quit"

[ocr]
enabled = false
installed_plans = []

[metadata]
backup = true
"##,
        next_file = fmt_action(Action::NextFile),
        prev_file = fmt_action(Action::PrevFile),
        command_bar = fmt_action(Action::CommandBar),
        settings = fmt_action(Action::Settings),
        toggle_toolbar = fmt_action(Action::ToggleToolbar),
        toggle_fullscreen = fmt_action(Action::ToggleFullscreen),
        ocr_page = fmt_action(Action::OcrPage),
        copy = fmt_action(Action::Copy),
        zoom_in = fmt_action(Action::ZoomIn),
        zoom_out = fmt_action(Action::ZoomOut),
        fit_to_window = fmt_action(Action::FitToWindow),
        actual_size = fmt_action(Action::ActualSize),
        rotate = fmt_action(Action::Rotate),
        clear_selection = fmt_action(Action::ClearSelection),
    )
}

/// Create a commented default config file at `path`. Refuses to overwrite an
/// existing file.
pub fn write_default_config(path: &Path) -> Result<(), ConfigError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| ConfigError::Io {
            path: parent.to_path_buf(),
            message: error.to_string(),
        })?;
    }
    let mut file = match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(ConfigError::AlreadyExists {
                path: path.to_path_buf(),
            });
        }
        Err(error) => {
            return Err(ConfigError::Io {
                path: path.to_path_buf(),
                message: error.to_string(),
            });
        }
    };
    let text = render_default_config_toml();
    file.write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(|error| ConfigError::Io {
            path: path.to_path_buf(),
            message: error.to_string(),
        })
}

/// Allow the human-friendly `alias q = "quit"` form inside `[commands]` by
/// rewriting it to the equivalent quoted TOML key before parsing. Line numbers
/// are preserved (one line in, one line out).
pub(crate) fn normalize_command_aliases(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_commands = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            let section = trimmed
                .trim_start_matches('[')
                .trim_end_matches(']')
                .trim();
            in_commands = section == "commands";
        }
        if in_commands
            && let Some(rest) = trimmed.strip_prefix("alias ")
            && !trimmed.starts_with("alias.")
            && let Some(eq) = rest.find('=')
        {
            let name = rest[..eq].trim();
            let value = rest[eq + 1..].trim();
            if !name.is_empty() && !name.contains('"') && !value.is_empty() {
                let indentation = &line[..line.len() - line.trim_start().len()];
                out.push_str(&format!("{indentation}\"alias {name}\" = {value}\n"));
                continue;
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn find_section_line(source: &str, section: &str) -> Option<usize> {
    for (index, line) in source.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with('[')
            && trimmed.ends_with(']')
            && trimmed
                .trim_start_matches('[')
                .trim_end_matches(']')
                .trim()
                == section
        {
            return Some(index + 1);
        }
    }
    None
}

fn find_entry_line(source: &str, section: &str, key: &str) -> Option<usize> {
    let mut current = String::new();
    for (index, line) in source.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            current = trimmed
                .trim_start_matches('[')
                .trim_end_matches(']')
                .trim()
                .to_string();
            continue;
        }
        if current != section || trimmed.starts_with('#') {
            continue;
        }
        let code = trimmed.split('#').next().unwrap_or("").trim();
        if let Some((lhs, _)) = code.split_once('=') {
            let lhs = lhs
                .trim()
                .trim_matches('"')
                .trim_matches('\'')
                .trim();
            if lhs == key || lhs.trim_start_matches("alias ").trim() == key {
                return Some(index + 1);
            }
        }
    }
    None
}

static NEXT_CONFIG_TEMP_ID: AtomicU64 = AtomicU64::new(0);

fn write_atomic_config_bytes(path: &Path, bytes: &[u8]) -> Result<(), ConfigError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| ConfigError::Io {
            path: parent.to_path_buf(),
            message: error.to_string(),
        })?;
    }
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("config.toml");
    let id = NEXT_CONFIG_TEMP_ID.fetch_add(1, Ordering::Relaxed);
    let temp_path =
        path.with_file_name(format!(".{file_name}.tmp-{}-{id}", std::process::id()));
    {
        let mut file = File::create(&temp_path).map_err(|error| ConfigError::Io {
            path: temp_path.clone(),
            message: error.to_string(),
        })?;
        file.write_all(bytes).map_err(|error| ConfigError::Io {
            path: temp_path.clone(),
            message: error.to_string(),
        })?;
        file.sync_all().map_err(|error| ConfigError::Io {
            path: temp_path.clone(),
            message: error.to_string(),
        })?;
    }
    if let Err(error) = fs::rename(&temp_path, path) {
        if path.exists() {
            if let Err(remove_error) = fs::remove_file(path) {
                let _ = fs::remove_file(&temp_path);
                return Err(ConfigError::Io {
                    path: path.to_path_buf(),
                    message: format!(
                        "replace failed ({error}); also failed to remove old file: {remove_error}"
                    ),
                });
            }
            fs::rename(&temp_path, path).map_err(|rename_error| ConfigError::Io {
                path: path.to_path_buf(),
                message: rename_error.to_string(),
            })?;
        } else {
            let _ = fs::remove_file(&temp_path);
            return Err(ConfigError::Io {
                path: path.to_path_buf(),
                message: error.to_string(),
            });
        }
    }
    Ok(())
}

fn edit_config_document<F>(path: &Path, edit: F) -> Result<String, ConfigError>
where
    F: FnOnce(&mut toml_edit::DocumentMut, &Path) -> Result<(), ConfigError>,
{
    let mut doc = match fs::read_to_string(path) {
        Ok(text) if !text.trim().is_empty() => {
            let normalized = normalize_command_aliases(&text);
            normalized
                .parse::<toml_edit::DocumentMut>()
                .map_err(|error| ConfigError::Syntax {
                    path: path.to_path_buf(),
                    message: error.to_string(),
                })?
        }
        Ok(_) => toml_edit::DocumentMut::new(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            toml_edit::DocumentMut::new()
        }
        Err(error) => {
            return Err(ConfigError::Io {
                path: path.to_path_buf(),
                message: error.to_string(),
            });
        }
    };
    edit(&mut doc, path)?;
    let rendered = doc.to_string();
    write_atomic_config_bytes(path, rendered.as_bytes())?;
    Ok(rendered)
}

fn ensure_table<'a>(
    root: &'a mut toml_edit::Table,
    name: &str,
    path: &Path,
) -> Result<&'a mut toml_edit::Table, ConfigError> {
    if !root.contains_key(name) {
        root.insert(name, toml_edit::Item::Table(toml_edit::Table::new()));
    }
    root.get_mut(name)
        .and_then(toml_edit::Item::as_table_mut)
        .ok_or_else(|| ConfigError::Invalid {
            path: path.to_path_buf(),
            line: None,
            item: format!("[{name}]"),
            message: "expected a table".to_string(),
        })
}

fn set_table_value(table: &mut toml_edit::Table, key: &str, value: toml_edit::Value) {
    if let Some((_, existing)) = table.get_key_value_mut(key) {
        let decor = existing
            .as_value()
            .map(|existing| existing.decor().clone());
        let mut item = toml_edit::Item::Value(value);
        if let Some(decor) = decor
            && let Some(updated) = item.as_value_mut()
        {
            *updated.decor_mut() = decor;
        }
        *existing = item;
    } else {
        table.insert(key, toml_edit::Item::Value(value));
    }
}

/// Write the `[ocr]` section in-place, preserving comments, unknown keys and
/// unrelated sections. Used by `OcrSettings::save_to` and the settings UI.
pub(crate) fn write_ocr_settings_preserving(
    path: &Path,
    settings: &OcrSettings,
) -> Result<(), ConfigError> {
    edit_config_document(path, |doc, path| {
        let ocr = ensure_table(doc.as_table_mut(), "ocr", path)?;
        set_table_value(
            ocr,
            "enabled",
            toml_edit::Value::from(settings.enabled),
        );
        if let Some(plan) = &settings.current_plan {
            set_table_value(ocr, "current_plan", toml_edit::Value::from(plan.as_str()));
        } else {
            ocr.remove("current_plan");
        }
        let mut plans = toml_edit::Array::new();
        for plan in &settings.installed_plans {
            plans.push(plan.as_str());
        }
        set_table_value(
            ocr,
            "installed_plans",
            toml_edit::Value::Array(plans),
        );
        Ok(())
    })?;
    Ok(())
}

/// Update `[metadata].backup` in-place and return the newly effective config.
pub fn set_metadata_backup(path: &Path, backup: bool) -> Result<LoadedConfig, ConfigError> {
    edit_config_document(path, |doc, path| {
        let metadata = ensure_table(doc.as_table_mut(), "metadata", path)?;
        set_table_value(metadata, "backup", toml_edit::Value::from(backup));
        Ok(())
    })?;
    load_config(path)
}

/// Update `[general].history_limit` in-place and return the effective config.
pub fn set_history_limit(path: &Path, limit: usize) -> Result<LoadedConfig, ConfigError> {
    if !(MIN_HISTORY_LIMIT..=MAX_HISTORY_LIMIT).contains(&limit) {
        return Err(ConfigError::Invalid {
            path: path.to_path_buf(),
            line: None,
            item: "general.history_limit".to_string(),
            message: format!(
                "history_limit must be between {MIN_HISTORY_LIMIT} and {MAX_HISTORY_LIMIT}, got {limit}"
            ),
        });
    }
    edit_config_document(path, |doc, path| {
        let general = ensure_table(doc.as_table_mut(), "general", path)?;
        set_table_value(
            general,
            "history_limit",
            toml_edit::Value::from(limit as i64),
        );
        Ok(())
    })?;
    load_config(path)
}

/// Update `[general].toolbar_mode` in-place and return the effective config.
pub fn set_toolbar_mode(path: &Path, mode: ToolbarMode) -> Result<LoadedConfig, ConfigError> {
    edit_config_document(path, |doc, path| {
        let general = ensure_table(doc.as_table_mut(), "general", path)?;
        set_table_value(general, "toolbar_mode", toml_edit::Value::from(mode.as_str()));
        Ok(())
    })?;
    load_config(path)
}

/// Update `[general].theme_mode` in-place and return the effective config.
pub fn set_theme_mode(path: &Path, mode: ThemeMode) -> Result<LoadedConfig, ConfigError> {
    edit_config_document(path, |doc, path| {
        let general = ensure_table(doc.as_table_mut(), "general", path)?;
        set_table_value(general, "theme_mode", toml_edit::Value::from(mode.as_str()));
        Ok(())
    })?;
    load_config(path)
}

/// Update `[general].theme_color` in-place and return the effective config.
pub fn set_theme_color(path: &Path, color: ThemeColor) -> Result<LoadedConfig, ConfigError> {
    edit_config_document(path, |doc, path| {
        let general = ensure_table(doc.as_table_mut(), "general", path)?;
        set_table_value(
            general,
            "theme_color",
            toml_edit::Value::from(color.to_hex().as_str()),
        );
        Ok(())
    })?;
    load_config(path)
}

/// Update `[general].thumbnails` in-place and return the effective config.
pub fn set_thumbnails(path: &Path, enabled: bool) -> Result<LoadedConfig, ConfigError> {
    edit_config_document(path, |doc, path| {
        let general = ensure_table(doc.as_table_mut(), "general", path)?;
        set_table_value(general, "thumbnails", toml_edit::Value::from(enabled));
        Ok(())
    })?;
    load_config(path)
}

/// Update `[general].thumbnail_cache_limit` in-place and return the effective config.
pub fn set_thumbnail_cache_limit(path: &Path, limit: usize) -> Result<LoadedConfig, ConfigError> {
    if !(MIN_THUMBNAIL_CACHE_LIMIT..=MAX_THUMBNAIL_CACHE_LIMIT).contains(&limit) {
        return Err(ConfigError::Invalid {
            path: path.to_path_buf(),
            line: None,
            item: "general.thumbnail_cache_limit".to_string(),
            message: format!(
                "thumbnail_cache_limit must be between {MIN_THUMBNAIL_CACHE_LIMIT} and {MAX_THUMBNAIL_CACHE_LIMIT}, got {limit}"
            ),
        });
    }
    edit_config_document(path, |doc, path| {
        let general = ensure_table(doc.as_table_mut(), "general", path)?;
        set_table_value(
            general,
            "thumbnail_cache_limit",
            toml_edit::Value::from(limit as i64),
        );
        Ok(())
    })?;
    load_config(path)
}

/// Validate whether `binding` can be recorded for `action` without colliding
/// with another action or a reserved key. Returns a user-facing reason.
pub fn keybinding_conflict(
    config: &LoadedConfig,
    action: Action,
    binding: KeyBinding,
) -> Option<String> {
    let defaults = default_bindings();
    if is_reserved(&binding)
        && !defaults
            .get(&action)
            .is_some_and(|default| default.contains(&binding))
    {
        return Some(format!(
            "key '{binding}' is reserved for the command bar/selection"
        ));
    }
    for other in Action::ALL {
        if other != action && config.keybindings.bindings_for(other).contains(&binding) {
            return Some(format!(
                "key '{binding}' is already bound to {}",
                other.name()
            ));
        }
    }
    None
}

/// Record one keybinding for `action`, rejecting conflicts before touching the
/// file. Writes only the corresponding `[keybindings]` entry preserving all
/// comments and unknown sections, then returns the reloaded effective config.
pub fn set_keybinding(
    path: &Path,
    config: &LoadedConfig,
    action: Action,
    binding: KeyBinding,
) -> Result<LoadedConfig, ConfigError> {
    if let Some(conflict) = keybinding_conflict(config, action, binding) {
        return Err(ConfigError::Invalid {
            path: path.to_path_buf(),
            line: find_entry_line(&fs::read_to_string(path).unwrap_or_default(), "keybindings", action.name()),
            item: format!("keybindings.{}", action.name()),
            message: conflict,
        });
    }
    edit_config_document(path, |doc, path| {
        let keybindings = ensure_table(doc.as_table_mut(), "keybindings", path)?;
        set_table_value(
            keybindings,
            action.name(),
            toml_edit::Value::from(binding.to_string().as_str()),
        );
        Ok(())
    })?;
    load_config(path)
}

/// Remove an action override so the built-in default applies again.
pub fn reset_keybinding(path: &Path, action: Action) -> Result<LoadedConfig, ConfigError> {
    edit_config_document(path, |doc, _path| {
        if let Some(item) = doc.as_table_mut().get_mut("keybindings")
            && let Some(keybindings) = item.as_table_mut()
        {
            keybindings.remove(action.name());
        }
        Ok(())
    })?;
    load_config(path)
}

/// Remove all `[keybindings]` action overrides, restoring built-in defaults.
pub fn reset_all_keybindings(path: &Path) -> Result<LoadedConfig, ConfigError> {
    edit_config_document(path, |doc, _path| {
        if let Some(item) = doc.as_table_mut().get_mut("keybindings")
            && let Some(keybindings) = item.as_table_mut()
        {
            let keys: Vec<String> = keybindings
                .iter()
                .map(|(key, _)| key.to_string())
                .filter(|key| Action::parse(key).is_some())
                .collect();
            for key in keys {
                keybindings.remove(&key);
            }
        }
        Ok(())
    })?;
    load_config(path)
}

fn validate_alias_map(aliases: &BTreeMap<String, String>) -> Result<(), String> {
    for (alias, target) in aliases {
        if alias.is_empty() || alias.chars().any(char::is_whitespace) || alias.contains('/') {
            return Err(format!("invalid alias name '{alias}'"));
        }
        if is_known_base_command(alias) {
            return Err(format!(
                "alias '{alias}' conflicts with a built-in command name"
            ));
        }
        if target.trim().is_empty() {
            return Err(format!("alias '{alias}' target must not be empty"));
        }
        let target_name = target
            .trim()
            .strip_prefix('/')
            .unwrap_or(target.trim())
            .split_whitespace()
            .next()
            .unwrap_or("");
        if target_name.is_empty() {
            return Err(format!("alias '{alias}' target must start with a command name"));
        }
        let target_lower = target_name.to_ascii_lowercase();
        if !is_known_base_command(&target_lower) && !aliases.contains_key(&target_lower) {
            return Err(format!("unknown alias target command '{target_name}'"));
        }
        let mut visited = BTreeSet::new();
        let mut cursor = target_lower;
        loop {
            if !visited.insert(cursor.clone()) {
                return Err(format!("alias cycle involving '{cursor}'"));
            }
            if is_known_base_command(&cursor) {
                break;
            }
            let Some(next) = aliases.get(&cursor) else {
                break;
            };
            cursor = next
                .trim()
                .strip_prefix('/')
                .unwrap_or(next.trim())
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
        }
    }
    Ok(())
}

fn remove_alias_from_table(table: &mut toml_edit::Table, alias: &str) -> bool {
    let normalized = alias.trim().to_ascii_lowercase();
    let keys: Vec<String> = table.iter().map(|(key, _)| key.to_string()).collect();
    for key in keys {
        if key == "alias"
            && table
                .get("alias")
                .is_some_and(toml_edit::Item::is_table)
        {
            continue;
        }
        let candidate = key
            .trim()
            .strip_prefix("alias ")
            .map(str::trim)
            .unwrap_or(key.trim())
            .to_ascii_lowercase();
        if candidate == normalized {
            table.remove(&key);
            return true;
        }
    }
    if let Some(item) = table.get_mut("alias")
        && let Some(nested) = item.as_table_mut()
    {
        let keys: Vec<String> = nested.iter().map(|(key, _)| key.to_string()).collect();
        for key in keys {
            if key.to_ascii_lowercase() == normalized {
                nested.remove(&key);
                return true;
            }
        }
    }
    false
}

fn upsert_alias_in_table(table: &mut toml_edit::Table, alias: &str, target: &str) {
    let normalized = alias.trim().to_ascii_lowercase();
    let keys: Vec<String> = table.iter().map(|(key, _)| key.to_string()).collect();
    for key in keys {
        if key == "alias"
            && table
                .get("alias")
                .is_some_and(toml_edit::Item::is_table)
        {
            continue;
        }
        let candidate = key
            .trim()
            .strip_prefix("alias ")
            .map(str::trim)
            .unwrap_or(key.trim())
            .to_ascii_lowercase();
        if candidate == normalized {
            set_table_value(table, &key, toml_edit::Value::from(target));
            return;
        }
    }
    if let Some(item) = table.get_mut("alias")
        && let Some(nested) = item.as_table_mut()
    {
        let keys: Vec<String> = nested.iter().map(|(key, _)| key.to_string()).collect();
        if let Some(key) = keys
            .into_iter()
            .find(|key| key.to_ascii_lowercase() == normalized)
        {
            set_table_value(nested, &key, toml_edit::Value::from(target));
            return;
        }
    }
    set_table_value(table, &normalized, toml_edit::Value::from(target));
}

/// Add, edit or rename a command alias. `original` is the previous alias name
/// when editing/renaming; `None` adds a new alias (rejecting duplicates).
/// Validates targets and cycles before writing.
pub fn save_alias(
    path: &Path,
    original: Option<&str>,
    alias: &str,
    target: &str,
) -> Result<LoadedConfig, ConfigError> {
    let current = load_config(path)?;
    let new_name = alias.trim().to_ascii_lowercase();
    let new_target = target.trim().to_string();
    if original.is_none() && current.aliases.get(&new_name).is_some() {
        return Err(ConfigError::Invalid {
            path: path.to_path_buf(),
            line: None,
            item: format!("commands.{alias}"),
            message: format!("alias '{new_name}' already exists"),
        });
    }
    let mut candidate: BTreeMap<String, String> = current
        .aliases
        .entries()
        .map(|(name, target)| (name.to_string(), target.to_string()))
        .collect();
    if let Some(original) = original {
        candidate.remove(&original.trim().to_ascii_lowercase());
    }
    candidate.insert(new_name.clone(), new_target.clone());
    validate_alias_map(&candidate).map_err(|message| ConfigError::Invalid {
        path: path.to_path_buf(),
        line: find_entry_line(
            &fs::read_to_string(path).unwrap_or_default(),
            "commands",
            alias,
        ),
        item: format!("commands.{alias}"),
        message,
    })?;

    edit_config_document(path, |doc, path| {
        let commands = ensure_table(doc.as_table_mut(), "commands", path)?;
        if let Some(original) = original
            && !original.trim().eq_ignore_ascii_case(&new_name)
        {
            remove_alias_from_table(commands, original);
        }
        upsert_alias_in_table(commands, &new_name, &new_target);
        Ok(())
    })?;
    load_config(path)
}

/// Remove a command alias from `[commands]` and return the effective config.
pub fn remove_alias(path: &Path, alias: &str) -> Result<LoadedConfig, ConfigError> {
    edit_config_document(path, |doc, _path| {
        if let Some(item) = doc.as_table_mut().get_mut("commands")
            && let Some(commands) = item.as_table_mut()
        {
            remove_alias_from_table(commands, alias);
        }
        Ok(())
    })?;
    load_config(path)
}

/// Parse a command-bar line after expanding aliases from `[commands]`.
pub fn parse_command_bar_with_aliases(
    input: &str,
    aliases: &AliasMap,
) -> Result<crate::command::CommandBarCommand, crate::command::CommandParseError> {
    crate::command::parse_command_bar(&aliases.expand(input))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::{CommandBarCommand, ConfigCommand, parse_command_bar};
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "peji-config-test-{}-{id}-{label}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }

        fn file(&self, text: &str) -> PathBuf {
            let path = self.path.join("config.toml");
            std::fs::write(&path, text).expect("write config");
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn default_bindings_match_existing_shortcuts() {
        let config = LoadedConfig::default();
        for key in ["Right", "Space", "PageDown"] {
            let binding = KeyBinding::parse(key).unwrap();
            assert_eq!(
                config.keybindings.action_for(&binding),
                Some(Action::NextFile),
                "default next key {key}"
            );
            assert_eq!(
                Action::NextFile.to_command(),
                Some(Command::NextPage)
            );
        }
        for key in ["Left", "PageUp"] {
            let binding = KeyBinding::parse(key).unwrap();
            assert_eq!(
                config.keybindings.action_for(&binding),
                Some(Action::PrevFile)
            );
        }
        assert_eq!(
            config
                .keybindings
                .action_for(&KeyBinding::parse("/").unwrap()),
            Some(Action::CommandBar)
        );
        assert_eq!(
            config
                .keybindings
                .action_for(&KeyBinding::parse("Ctrl+C").unwrap()),
            Some(Action::Copy)
        );
        assert_eq!(Action::parse("ocr_page"), Some(Action::OcrPage));
        assert_eq!(
            config
                .keybindings
                .action_for(&KeyBinding::parse("Ctrl+Shift+O").unwrap()),
            Some(Action::OcrPage)
        );
        assert_eq!(Action::OcrPage.to_command(), None);
        assert!(
            render_default_config_toml()
                .contains("ocr_page = \"Ctrl+Shift+O\"")
        );
        assert_eq!(
            config
                .keybindings
                .action_for(&KeyBinding::parse("0").unwrap()),
            Some(Action::FitToWindow)
        );
        assert_eq!(
            config
                .keybindings
                .action_for(&KeyBinding::parse("1").unwrap()),
            Some(Action::ActualSize)
        );
        assert_eq!(
            config
                .keybindings
                .action_for(&KeyBinding::parse("R").unwrap()),
            Some(Action::Rotate)
        );
        assert_eq!(
            config
                .keybindings
                .action_for(&KeyBinding::parse("Escape").unwrap()),
            Some(Action::ClearSelection)
        );
        assert_eq!(
            config
                .keybindings
                .action_for(&KeyBinding::parse("Ctrl+Plus").unwrap()),
            Some(Action::ZoomIn)
        );
        assert!(config.keybindings.bindings_for(Action::Quit).is_empty());
        assert!(config.warnings.is_empty());
    }

    #[test]
    fn parses_character_modifier_and_named_keys() {
        let cases = [
            ("n", KeyBinding::new(KeyCode::Char('N'), false, false, false)),
            ("/", KeyBinding::new(KeyCode::Char('/'), false, false, false)),
            ("0", KeyBinding::new(KeyCode::Char('0'), false, false, false)),
            (
                "Ctrl+C",
                KeyBinding::new(KeyCode::Char('C'), true, false, false),
            ),
            (
                "ctrl+shift+PageUp",
                KeyBinding::new(KeyCode::PageUp, true, true, false),
            ),
            (
                "Alt+F4",
                KeyBinding::new(KeyCode::F4, false, false, true),
            ),
            (
                "Right",
                KeyBinding::new(KeyCode::Right, false, false, false),
            ),
            (
                "Space",
                KeyBinding::new(KeyCode::Space, false, false, false),
            ),
            (
                "Esc",
                KeyBinding::new(KeyCode::Escape, false, false, false),
            ),
            (
                "Ctrl+Plus",
                KeyBinding::new(KeyCode::Char('+'), true, false, false),
            ),
        ];
        for (text, expected) in cases {
            assert_eq!(KeyBinding::parse(text).unwrap(), expected, "parse {text:?}");
            let displayed = expected.to_string();
            assert_eq!(
                KeyBinding::parse(&displayed).unwrap(),
                expected,
                "roundtrip display {displayed:?}"
            );
        }
    }

    #[test]
    fn rejects_invalid_bindings_with_clear_messages() {
        for (text, needle) in [
            ("", "empty"),
            ("Ctrl+", "empty"),
            ("Ctrl++", "empty"),
            ("Ctrl+Shift", "unknown key"),
            ("Hyper+C", "unsupported modifier"),
            ("Ctrl+Ctrl+C", "duplicate Ctrl"),
            ("Ctrl+NotAKey", "unknown key"),
            ("F13", "unknown key"),
        ] {
            let error = KeyBinding::parse(text).unwrap_err();
            assert!(
                error.contains(needle),
                "binding {text:?} error {error:?} should contain {needle:?}"
            );
        }
    }

    #[test]
    fn user_override_merges_with_defaults() {
        let dir = TempDir::new("merge");
        let path = dir.file(
            r#"
[keybindings]
next_file = "n"
rotate = ["q", "e"]
quit = "Ctrl+Q"
"#,
        );
        let config = load_config(&path).expect("load config");
        assert!(config.warnings.is_empty());
        assert_eq!(
            config.keybindings.bindings_for(Action::NextFile),
            &[KeyBinding::parse("n").unwrap()]
        );
        assert_eq!(
            config.keybindings.action_for(&KeyBinding::parse("Right").unwrap()),
            None
        );
        assert_eq!(
            config.keybindings.action_for(&KeyBinding::parse("N").unwrap()),
            Some(Action::NextFile)
        );
        assert_eq!(config.keybindings.source(Action::NextFile), BindingSource::User);
        // Unspecified actions keep their defaults.
        assert_eq!(
            config.keybindings.source(Action::Copy),
            BindingSource::Default
        );
        assert_eq!(
            config.keybindings.action_for(&KeyBinding::parse("Ctrl+C").unwrap()),
            Some(Action::Copy)
        );
        assert_eq!(
            config.keybindings.bindings_for(Action::Rotate),
            &[
                KeyBinding::parse("q").unwrap(),
                KeyBinding::parse("e").unwrap()
            ]
        );
        assert_eq!(
            config.keybindings.action_for(&KeyBinding::parse("Ctrl+Q").unwrap()),
            Some(Action::Quit)
        );
    }

    #[test]
    fn duplicate_conflict_falls_back_only_conflicting_action() {
        let dir = TempDir::new("duplicate");
        let path = dir.file(
            r#"
[keybindings]
next_file = "Left"
rotate = "q"
"#,
        );
        let config = load_config(&path).expect("load config");
        assert_eq!(config.warnings.len(), 1);
        let warning = config.warnings[0].to_string();
        assert!(warning.contains("line 3"), "warning: {warning}");
        assert!(warning.contains("keybindings.next_file"), "warning: {warning}");
        assert!(warning.contains("Left"), "warning: {warning}");
        assert!(warning.contains("prev_file"), "warning: {warning}");
        // Conflicting item reverted to its default...
        assert_eq!(
            config.keybindings.bindings_for(Action::NextFile),
            &[
                KeyBinding::parse("Right").unwrap(),
                KeyBinding::parse("Space").unwrap(),
                KeyBinding::parse("PageDown").unwrap()
            ]
        );
        assert_eq!(
            config.keybindings.source(Action::NextFile),
            BindingSource::Default
        );
        // ...while unrelated overrides still apply.
        assert_eq!(
            config.keybindings.action_for(&KeyBinding::parse("q").unwrap()),
            Some(Action::Rotate)
        );
        assert_eq!(config.keybindings.source(Action::Rotate), BindingSource::User);
    }

    #[test]
    fn reserved_key_conflict_falls_back_to_default() {
        let dir = TempDir::new("reserved");
        let path = dir.file(
            r#"
[keybindings]
next_file = "Escape"
copy = "Alt+C"
"#,
        );
        let config = load_config(&path).expect("load config");
        assert_eq!(config.warnings.len(), 1);
        let warning = config.warnings[0].to_string();
        assert!(warning.contains("reserved"), "warning: {warning}");
        assert!(warning.contains("keybindings.next_file"), "warning: {warning}");
        assert_eq!(
            config.keybindings.action_for(&KeyBinding::parse("Escape").unwrap()),
            Some(Action::ClearSelection)
        );
        assert_eq!(
            config.keybindings.action_for(&KeyBinding::parse("Right").unwrap()),
            Some(Action::NextFile)
        );
        assert_eq!(
            config.keybindings.action_for(&KeyBinding::parse("Alt+C").unwrap()),
            Some(Action::Copy)
        );
    }

    #[test]
    fn two_user_actions_conflicting_both_fall_back() {
        let dir = TempDir::new("both");
        let path = dir.file(
            r#"
[keybindings]
rotate = "x"
zoom_in = "x"
copy = "Alt+C"
"#,
        );
        let config = load_config(&path).expect("load config");
        assert_eq!(config.warnings.len(), 2);
        assert_eq!(
            config.keybindings.action_for(&KeyBinding::parse("x").unwrap()),
            None
        );
        assert_eq!(
            config.keybindings.bindings_for(Action::Rotate),
            &[KeyBinding::parse("R").unwrap()]
        );
        assert_eq!(
            config.keybindings.bindings_for(Action::ZoomIn),
            &[KeyBinding::parse("Ctrl+Plus").unwrap()]
        );
        assert_eq!(
            config.keybindings.action_for(&KeyBinding::parse("Alt+C").unwrap()),
            Some(Action::Copy)
        );
    }

    #[test]
    fn invalid_binding_and_unknown_action_report_line_and_item() {
        let dir = TempDir::new("invalid");
        let path = dir.file(
            "[keybindings]\nnext_file = \"Right\"\nrotate = \"Ctrl+NotAKey\"\n",
        );
        let error = load_config(&path).unwrap_err().to_string();
        assert!(error.contains(":3:"), "error: {error}");
        assert!(error.contains("keybindings.rotate"), "error: {error}");
        assert!(error.contains("unknown key"), "error: {error}");

        let path = dir.file("[keybindings]\nnot_an_action = \"x\"\n");
        let error = load_config(&path).unwrap_err().to_string();
        assert!(error.contains(":2:"), "error: {error}");
        assert!(error.contains("keybindings.not_an_action"), "error: {error}");
        assert!(error.contains("unknown action"), "error: {error}");
    }

    #[test]
    fn syntax_errors_include_parser_location() {
        let dir = TempDir::new("syntax");
        let path = dir.file("[keybindings\nnext_file = \"n\"\n");
        let error = load_config(&path).unwrap_err();
        assert!(matches!(error, ConfigError::Syntax { .. }));
        let text = error.to_string();
        assert!(text.contains("failed to parse"), "error: {text}");
    }

    #[test]
    fn aliases_expand_commands_and_reject_bad_targets() {
        let dir = TempDir::new("aliases");
        let path = dir.file(
            r#"
[commands]
alias q = "quit"
Q2 = "quit"
m = "meta"
"#,
        );
        let config = load_config(&path).expect("load config");
        assert_eq!(config.aliases.get("q"), Some("quit"));
        assert_eq!(
            parse_command_bar_with_aliases("/q", &config.aliases),
            Ok(CommandBarCommand::Core(Command::Quit))
        );
        assert_eq!(
            parse_command_bar_with_aliases("q2", &config.aliases),
            Ok(CommandBarCommand::Core(Command::Quit))
        );
        assert_eq!(
            parse_command_bar_with_aliases("/m copy", &config.aliases),
            Ok(CommandBarCommand::Meta(crate::MetaCommand::Copy))
        );

        let path = dir.file("[commands]\nalias q = \"doesnotexist\"\n");
        let error = load_config(&path).unwrap_err().to_string();
        assert!(error.contains(":2:"), "error: {error}");
        assert!(error.contains("commands.q"), "error: {error}");
        assert!(error.contains("unknown alias target"), "error: {error}");
    }

    #[test]
    fn ocr_and_metadata_sections_are_part_of_unified_config() {
        let dir = TempDir::new("sections");
        let path = dir.file(
            r#"
[keybindings]
next_file = "n"

[ocr]
enabled = true
current_plan = "pp-ocrv6-tiny"
installed_plans = ["pp-ocrv6-tiny"]

[metadata]
backup = false
"#,
        );
        let config = load_config(&path).expect("load config");
        assert!(config.ocr.enabled);
        assert_eq!(config.ocr.current_plan.as_deref(), Some("pp-ocrv6-tiny"));
        assert_eq!(config.ocr.installed_plans, vec!["pp-ocrv6-tiny"]);
        assert!(!config.metadata.backup);
        assert_eq!(
            config.keybindings.action_for(&KeyBinding::parse("n").unwrap()),
            Some(Action::NextFile)
        );
    }

    #[test]
    fn config_commands_and_reload_are_parsed() {
        assert_eq!(
            parse_command_bar("/config path"),
            Ok(CommandBarCommand::Config(ConfigCommand::Path))
        );
        assert_eq!(
            parse_command_bar("/config show"),
            Ok(CommandBarCommand::Config(ConfigCommand::Show))
        );
        assert_eq!(
            parse_command_bar("/config init"),
            Ok(CommandBarCommand::Config(ConfigCommand::Init))
        );
        assert_eq!(
            parse_command_bar("/reload"),
            Ok(CommandBarCommand::Config(ConfigCommand::Reload))
        );
        assert!(parse_command_bar("/config").is_err());
        assert!(parse_command_bar("/config nope").is_err());
        assert!(parse_command_bar("/reload now").is_err());
        assert!(parse_command_bar("/config path extra").is_err());
    }

    #[test]
    fn init_generates_commented_default_and_refuses_overwrite() {
        let dir = TempDir::new("init");
        let path = dir.path.join("nested").join("config.toml");
        write_default_config(&path).expect("init config");
        let text = std::fs::read_to_string(&path).expect("read config");
        assert!(text.contains("# Peji user configuration"));
        assert!(text.contains("[keybindings]"));
        assert!(text.contains("next_file = [\"Right\", \"Space\", \"PageDown\"]"));
        assert!(text.contains("[commands]"));
        assert!(text.contains("[ocr]"));
        assert!(text.contains("[metadata]"));

        let loaded = load_config(&path).expect("load generated config");
        assert!(loaded.warnings.is_empty());
        assert_eq!(
            loaded.keybindings.action_for(&KeyBinding::parse("Right").unwrap()),
            Some(Action::NextFile)
        );

        let error = write_default_config(&path).unwrap_err();
        assert!(matches!(error, ConfigError::AlreadyExists { .. }));
        let message = error.to_string();
        assert!(message.contains("already exists"), "error: {message}");
    }

    #[test]
    fn show_text_marks_default_and_user_sources() {
        let dir = TempDir::new("show");
        let path = dir.file(
            r#"
[keybindings]
next_file = "n"

[commands]
alias q = "quit"

[ocr]
enabled = true

[metadata]
backup = false
"#,
        );
        let config = load_config(&path).expect("load config");
        let show = config.show_text(Some(&path));
        assert!(show.contains("next_file = N (user)"), "show:\n{show}");
        assert!(show.contains("copy = Ctrl+C (default)"), "show:\n{show}");
        assert!(show.contains("q = \"quit\" (user)"), "show:\n{show}");
        assert!(show.contains("enabled = true (user)"), "show:\n{show}");
        assert!(show.contains("backup = false (user)"), "show:\n{show}");
    }
    #[test]
    fn writeback_preserves_comments_and_unknown_sections() {
        let dir = TempDir::new("preserve-write");
        let path = dir.file(
            "# top comment\n[metadata]\n# backup note\nbackup = true # inline note\nmystery = \"keep me\"\n\n[custom]\nfoo = 42\n# bottom comment\n",
        );
        let updated = set_metadata_backup(&path, false).expect("update metadata backup");
        assert!(!updated.metadata.backup);
        let text = std::fs::read_to_string(&path).expect("read config");
        for needle in [
            "# top comment",
            "# backup note",
            "# inline note",
            "mystery = \"keep me\"",
            "[custom]",
            "foo = 42",
            "# bottom comment",
            "backup = false",
        ] {
            assert!(text.contains(needle), "missing {needle:?} in:\n{text}");
        }

        let updated = set_history_limit(&path, 12).expect("update history limit");
        assert_eq!(updated.general.history_limit, 12);
        let text = std::fs::read_to_string(&path).expect("read config");
        assert!(text.contains("history_limit = 12"), "text:\n{text}");
        assert!(text.contains("# top comment") && text.contains("[custom]"));
        assert!(updated.show_text(Some(&path)).contains("history_limit = 12 (user)"));
    }

    #[test]
    fn keybinding_recording_rejects_conflict_without_writing() {
        let dir = TempDir::new("record-conflict");
        let path = dir.file(
            "# keep comment\n[keybindings]\n# key note\nnext_file = \"n\"\n\n[metadata]\nbackup = true\n",
        );
        let config = load_config(&path).expect("load config");
        let before = std::fs::read_to_string(&path).expect("read before");

        let error = set_keybinding(
            &path,
            &config,
            Action::Rotate,
            KeyBinding::parse("Left").expect("parse Left"),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("prev_file"), "error: {error}");
        assert_eq!(
            std::fs::read_to_string(&path).expect("read after"),
            before,
            "conflicting binding must not write the config file"
        );

        let error = set_keybinding(
            &path,
            &config,
            Action::Rotate,
            KeyBinding::parse("Enter").expect("parse Enter"),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("reserved"), "error: {error}");
        assert_eq!(std::fs::read_to_string(&path).expect("read after"), before);

        let updated = set_keybinding(
            &path,
            &config,
            Action::Rotate,
            KeyBinding::parse("Q").expect("parse Q"),
        )
        .expect("record valid binding");
        assert_eq!(
            updated
                .keybindings
                .action_for(&KeyBinding::parse("Q").unwrap()),
            Some(Action::Rotate)
        );
        assert_eq!(
            updated
                .keybindings
                .action_for(&KeyBinding::parse("R").unwrap()),
            None
        );
        let text = std::fs::read_to_string(&path).expect("read updated");
        assert!(text.contains("# keep comment") && text.contains("# key note"));
        assert!(text.contains("rotate = \"Q\""));
        assert!(updated.show_text(Some(&path)).contains("rotate = Q (user)"));

        let reset = reset_keybinding(&path, Action::Rotate).expect("reset rotate");
        assert_eq!(
            reset
                .keybindings
                .action_for(&KeyBinding::parse("R").unwrap()),
            Some(Action::Rotate)
        );
        let text = std::fs::read_to_string(&path).expect("read reset");
        assert!(text.contains("# keep comment") && text.contains("# key note"));
        assert!(reset.show_text(Some(&path)).contains("rotate = R (default)"));
    }

    #[test]
    fn aliases_can_be_added_edited_and_removed_preserving_comments() {
        let dir = TempDir::new("alias-edit");
        let path = dir.file(
            "# comment\n[commands]\n# alias note\nq = \"quit\"\n\n[custom]\nbar = 1\n",
        );
        let updated = save_alias(&path, None, "m", "meta").expect("add alias");
        assert_eq!(updated.aliases.get("m"), Some("meta"));
        let text = std::fs::read_to_string(&path).expect("read config");
        assert!(text.contains("# alias note") && text.contains("[custom]") && text.contains("bar = 1"));
        assert!(save_alias(&path, None, "m", "fit").is_err());

        let renamed = save_alias(&path, Some("m"), "mm", "meta copy").expect("edit alias");
        assert_eq!(renamed.aliases.get("m"), None);
        assert_eq!(renamed.aliases.get("mm"), Some("meta copy"));

        let error = save_alias(&path, None, "bad", "doesnotexist")
            .unwrap_err()
            .to_string();
        assert!(error.contains("unknown alias target"), "error: {error}");

        let removed = remove_alias(&path, "mm").expect("remove alias");
        assert_eq!(removed.aliases.get("mm"), None);
        let text = std::fs::read_to_string(&path).expect("read config");
        assert!(text.contains("# comment") && text.contains("# alias note"));
        assert!(text.contains("[custom]") && text.contains("bar = 1"));
    }

    #[test]
    fn settings_updates_match_config_show_and_defaults_include_settings_shortcut() {
        let dir = TempDir::new("settings-show");
        let path = dir.file("# keep\n");
        set_metadata_backup(&path, false).expect("set backup");
        let config = set_history_limit(&path, 77).expect("set history");
        let config = set_keybinding(
            &path,
            &config,
            Action::Rotate,
            KeyBinding::parse("Q").expect("parse Q"),
        )
        .expect("set keybinding");
        let show = config.show_text(Some(&path));
        assert!(show.contains("backup = false (user)"), "show:\n{show}");
        assert!(show.contains("history_limit = 77 (user)"), "show:\n{show}");
        assert!(show.contains("rotate = Q (user)"), "show:\n{show}");
        assert!(std::fs::read_to_string(&path).unwrap().contains("# keep"));

        let defaults = LoadedConfig::default();
        let settings_binding = KeyBinding::parse("Ctrl+Comma").unwrap();
        assert_eq!(
            defaults.keybindings.action_for(&settings_binding),
            Some(Action::Settings)
        );
        let rendered = render_default_config_toml();
        assert!(rendered.contains("[general]"));
        assert!(rendered.contains("history_limit = 500"));
        assert!(rendered.contains("settings = \"Ctrl+Comma\""));
        let init_dir = TempDir::new("init-settings");
        let init_path = init_dir.path.join("config.toml");
        write_default_config(&init_path).expect("init config");
        let loaded = load_config(&init_path).expect("load generated config");
        assert_eq!(
            loaded.keybindings.action_for(&settings_binding),
            Some(Action::Settings)
        );
        assert_eq!(loaded.general.history_limit, 500);
        assert_eq!(loaded.general.toolbar_mode, ToolbarMode::Minimal);
        assert_eq!(loaded.general.theme_mode, ThemeMode::Dark);
        assert_eq!(loaded.general.theme_color, ThemeColor::DEFAULT);
    }

    #[test]
    fn toggle_toolbar_defaults_to_standalone_alt_and_has_no_command_slot() {
        let config = LoadedConfig::default();
        let alt = KeyBinding::parse("Alt").expect("parse standalone Alt");
        assert_eq!(alt.key, KeyCode::Alt);
        assert!(!alt.alt && !alt.ctrl && !alt.shift);
        assert_eq!(alt.to_string(), "Alt");
        assert_eq!(
            config.keybindings.action_for(&alt),
            Some(Action::ToggleToolbar)
        );
        assert_eq!(
            config
                .keybindings
                .action_for(&KeyBinding::parse("Alt+C").unwrap()),
            None
        );
        assert_eq!(Action::ToggleToolbar.to_command(), None);
        // Alt+C remains a distinct chord binding.
        let chord = KeyBinding::parse("Alt+C").expect("parse Alt+C");
        assert_eq!(chord.key, KeyCode::Char('C'));
        assert!(chord.alt);
        assert_eq!(
            config.keybindings.action_for(&chord),
            None
        );
    }

    #[test]
    fn toolbar_mode_theme_and_color_persist_and_recover() {
        let dir = TempDir::new("appearance-persist");
        let path = dir.file("# keep appearance comment\n[general]\nhistory_limit = 10\n\n[custom]\nfoo = 1\n");

        let config = set_toolbar_mode(&path, ToolbarMode::Toolbar).expect("set toolbar mode");
        assert_eq!(config.general.toolbar_mode, ToolbarMode::Toolbar);
        assert_eq!(config.general.history_limit, 10);

        let config =
            set_theme_mode(&path, ThemeMode::Light).expect("set theme mode");
        assert_eq!(config.general.toolbar_mode, ToolbarMode::Toolbar);
        assert_eq!(config.general.theme_mode, ThemeMode::Light);

        let config = set_theme_color(&path, ThemeColor::new(0x12, 0x34, 0xAB))
            .expect("set theme color");
        assert_eq!(config.general.theme_color, ThemeColor::new(0x12, 0x34, 0xAB));
        assert_eq!(config.general.theme_color.to_hex(), "#1234AB");

        // Simulate a restart: reload from disk without any in-memory state.
        let recovered = load_config(&path).expect("recover config");
        assert_eq!(recovered.general.toolbar_mode, ToolbarMode::Toolbar);
        assert_eq!(recovered.general.theme_mode, ThemeMode::Light);
        assert_eq!(recovered.general.theme_color, ThemeColor::new(0x12, 0x34, 0xAB));
        assert_eq!(recovered.general.history_limit, 10);

        let text = std::fs::read_to_string(&path).expect("read config");
        for needle in [
            "# keep appearance comment",
            "toolbar_mode = \"toolbar\"",
            "theme_mode = \"light\"",
            "theme_color = \"#1234AB\"",
            "[custom]",
            "foo = 1",
        ] {
            assert!(text.contains(needle), "missing {needle:?} in:\n{text}");
        }
        let show = recovered.show_text(Some(&path));
        assert!(show.contains("toolbar_mode = \"toolbar\" (user)"), "show:\n{show}");
        assert!(show.contains("theme_mode = \"light\" (user)"), "show:\n{show}");
        assert!(show.contains("theme_color = \"#1234AB\" (user)"), "show:\n{show}");
        assert!(show.contains("history_limit = 10 (user)"), "show:\n{show}");
    }

    #[test]
    fn fullscreen_defaults_to_f11_and_thumbnails_config_persists() {
        let defaults = LoadedConfig::default();
        let f11 = KeyBinding::parse("F11").expect("parse F11");
        assert_eq!(
            defaults.keybindings.action_for(&f11),
            Some(Action::ToggleFullscreen)
        );
        assert_eq!(Action::ToggleFullscreen.to_command(), None);
        assert!(defaults.general.thumbnails);
        assert_eq!(
            defaults.general.thumbnail_cache_limit,
            DEFAULT_THUMBNAIL_CACHE_LIMIT
        );
        let rendered = render_default_config_toml();
        assert!(rendered.contains("toggle_fullscreen = \"F11\""));
        assert!(rendered.contains("thumbnails = true"));
        assert!(rendered.contains("thumbnail_cache_limit = 200"));

        let dir = TempDir::new("thumbnails-config");
        let path = dir.file("# keep\n[general]\nthumbnails = true\n");
        let config = set_thumbnails(&path, false).expect("disable thumbnails");
        assert!(!config.general.thumbnails);
        let config =
            set_thumbnail_cache_limit(&path, 42).expect("set thumbnail cache limit");
        assert_eq!(config.general.thumbnail_cache_limit, 42);
        let recovered = load_config(&path).expect("recover config");
        assert!(!recovered.general.thumbnails);
        assert_eq!(recovered.general.thumbnail_cache_limit, 42);
        let show = recovered.show_text(Some(&path));
        assert!(show.contains("thumbnails = false (user)"), "show:\n{show}");
        assert!(show.contains("thumbnail_cache_limit = 42 (user)"), "show:\n{show}");

        let error = set_thumbnail_cache_limit(&path, 0).unwrap_err().to_string();
        assert!(error.contains("thumbnail_cache_limit"), "error: {error}");
        let bad = dir.file("[general]\nthumbnail_cache_limit = 0\n");
        let error = load_config(&bad).unwrap_err().to_string();
        assert!(error.contains("thumbnail_cache_limit"), "error: {error}");
    }

    #[test]
    fn config_reads_toolbar_and_theme_fields_and_rejects_invalid_theme_color() {
        let dir = TempDir::new("appearance-load");
        let path = dir.file(
            r##"
[general]
toolbar_mode = "toolbar"
theme_mode = "system"
theme_color = "#AbCdEf"
"##,
        );
        let config = load_config(&path).expect("load appearance config");
        assert_eq!(config.general.toolbar_mode, ToolbarMode::Toolbar);
        assert_eq!(config.general.theme_mode, ThemeMode::System);
        assert_eq!(config.general.theme_color, ThemeColor::new(0xAB, 0xCD, 0xEF));

        let bad = dir.file("[general]\ntheme_color = \"#GGGGGG\"\n");
        let error = load_config(&bad).unwrap_err().to_string();
        assert!(error.contains("theme_color"), "error: {error}");
        assert!(error.contains("invalid"), "error: {error}");

        let bad_mode = dir.file("[general]\ntoolbar_mode = \"fancy\"\n");
        let error = load_config(&bad_mode).unwrap_err().to_string();
        assert!(error.contains("toolbar_mode") || error.contains("fancy"), "error: {error}");
    }

}
