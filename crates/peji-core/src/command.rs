//! Pure command-bar parser: input string -> shared [`Command`] bus entry.
//!
//! The parser accepts input with or without a leading `/` trigger so the UI can
//! either pass the prompt contents or include the trigger character.

use crate::metadata_edit::EditableField;
use core_types::Command;
use std::fmt;

/// Error returned when a command-bar input cannot be parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandParseError {
    Empty,
    UnknownCommand(String),
    MissingArgument(&'static str),
    InvalidZoomFactor(String),
    InvalidPageNumber(String),
    InvalidMetaArgument(String),
    UnexpectedArguments(String),
    InvalidArgument(String),
    InvalidFileIndex(String),
}

impl fmt::Display for CommandParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "empty command"),
            Self::UnknownCommand(name) => write!(f, "unknown command: {name}"),
            Self::MissingArgument(usage) => write!(f, "missing argument, usage: {usage}"),
            Self::InvalidZoomFactor(value) => {
                write!(f, "invalid zoom factor: {value} (expected a positive number)")
            }
            Self::InvalidPageNumber(value) => {
                write!(f, "invalid page number: {value} (expected an integer)")
            }
            Self::InvalidMetaArgument(reason) => {
                write!(f, "invalid metadata argument: {reason}")
            }
            Self::UnexpectedArguments(name) => write!(f, "unexpected arguments for /{name}"),
            Self::InvalidArgument(reason) => write!(f, "invalid argument: {reason}"),
            Self::InvalidFileIndex(value) => {
                write!(f, "invalid file index: {value} (expected a non-negative integer)")
            }
        }
    }
}

impl std::error::Error for CommandParseError {}

/// OCR management commands parsed from `/ocr ...` input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OcrCommand {
    On,
    Off,
    List,
    Use { plan: String },
    /// `/ocr page`: run whole-page OCR on the current document/page.
    Page,
}

/// Metadata panel and `.xmp` sidecar editing commands parsed from `/meta ...`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetaCommand {
    /// `/meta`: toggle the floating metadata panel.
    Toggle,
    /// `/meta copy`: copy the full metadata text to the clipboard.
    Copy,
    /// `/meta gps`: toggle display of exact GPS coordinates (masked by default).
    ToggleGps,
    /// `/meta set <title|description|author> "<value>"`.
    Set { field: EditableField, value: String },
    /// `/meta set rating <0-5>`.
    SetRating(u8),
    /// `/meta tag add <tag>`.
    TagAdd(String),
    /// `/meta tag remove <tag>`.
    TagRemove(String),
    /// `/meta unset <title|description|author|tags|rating>`.
    Unset(EditableField),
    /// `/meta diff`: show the complete pending Before/After diff.
    Diff,
    /// `/meta apply [--dry-run]`.
    Apply { dry_run: bool },
    /// `/meta discard`: drop pending edits without writing.
    Discard,
    /// `/meta undo`: restore the sidecar state before the last apply.
    Undo,
    /// `/meta writeback [--dry-run]`: request embedded-XMP writeback confirmation.
    Writeback { dry_run: bool },
    /// `/meta writeback confirm`: execute the pending writeback.
    WritebackConfirm,
    /// `/meta writeback cancel`: cancel the pending writeback.
    WritebackCancel,
    /// `/meta restore [--dry-run]`: request restore-from-backup confirmation.
    Restore { dry_run: bool },
    /// `/meta restore confirm`: execute the pending restore.
    RestoreConfirm,
    /// `/meta restore cancel`: cancel the pending restore.
    RestoreCancel,
    /// `/meta sidecar remove [--dry-run]`: request sidecar deletion confirmation.
    SidecarRemove { dry_run: bool },
    /// `/meta sidecar remove confirm`: delete the sidecar.
    SidecarRemoveConfirm,
    /// `/meta sidecar remove cancel`: cancel sidecar deletion.
    SidecarRemoveCancel,
}

/// Configuration and hot-reload commands parsed from `/config ...` and
/// `/reload`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigCommand {
    /// `/config path`: show the platform config file path.
    Path,
    /// `/config show`: show the effective config with default/user source tags.
    Show,
    /// `/config init`: create a commented default config file (no overwrite).
    Init,
    /// `/reload`: re-read the config file and apply it immediately.
    Reload,
    /// `/settings`: open the graphical settings interface.
    Settings,
}

/// `/help` command variants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelpCommand {
    /// `/help`: list every command with a one-line summary.
    Overview,
    /// `/help <command>`: usage and examples for one command.
    Topic(String),
}

/// Shell-level navigation commands that need playlist/file-system context in
/// the UI shell. They intentionally stay in `peji-core` without extending
/// `core_types::Command`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NavigationCommand {
    /// `/goto <index>`: jump to the 1-based file index in the current directory
    /// (out-of-range values are clamped by `Playlist::go_to`).
    GotoFile { index: usize },
    /// `/open <path>`: open a specific file; quoted paths keep spaces.
    Open { path: String },
}

/// Parsed `/` command-bar entry: either a core [`Command`], an OCR
/// management [`OcrCommand`], a metadata panel [`MetaCommand`], a config
/// management [`ConfigCommand`], help output, or navigation. These commands
/// are handled by the UI shell and do not extend `core_types::Command`.
#[derive(Debug, Clone, PartialEq)]
pub enum CommandBarCommand {
    Core(Command),
    Ocr(OcrCommand),
    Meta(MetaCommand),
    Config(ConfigCommand),
    Help(HelpCommand),
    Navigation(NavigationCommand),
}

/// Parse one command-bar line into the appropriate command bus entry.
pub fn parse_command_bar(input: &str) -> Result<CommandBarCommand, CommandParseError> {
    let (name, _) = split_command_line(input)?;
    if name.eq_ignore_ascii_case("ocr") {
        parse_ocr_command(input).map(CommandBarCommand::Ocr)
    } else if name.eq_ignore_ascii_case("meta") {
        parse_meta_command(input).map(CommandBarCommand::Meta)
    } else if name.eq_ignore_ascii_case("config")
        || name.eq_ignore_ascii_case("reload")
        || name.eq_ignore_ascii_case("settings")
    {
        parse_config_command(input).map(CommandBarCommand::Config)
    } else if name.eq_ignore_ascii_case("help") {
        parse_help_command(input).map(CommandBarCommand::Help)
    } else if name.eq_ignore_ascii_case("goto") || name.eq_ignore_ascii_case("open") {
        parse_navigation_command(input).map(CommandBarCommand::Navigation)
    } else {
        parse_command(input).map(CommandBarCommand::Core)
    }
}

/// Parse `/help` or `/help <command>`.
pub fn parse_help_command(input: &str) -> Result<HelpCommand, CommandParseError> {
    let (name, args) = split_command_line(input)?;
    let normalized = name.to_ascii_lowercase();
    if normalized != "help" {
        return Err(CommandParseError::UnknownCommand(normalized));
    }
    match args.as_slice() {
        [] => Ok(HelpCommand::Overview),
        [topic] => Ok(HelpCommand::Topic(topic.clone())),
        _ => Err(CommandParseError::UnexpectedArguments("help".to_string())),
    }
}

/// Parse `/goto <index>` and `/open <path>` (quoted paths may contain spaces).
pub fn parse_navigation_command(input: &str) -> Result<NavigationCommand, CommandParseError> {
    let (name, args) = split_command_line(input)?;
    let normalized = name.to_ascii_lowercase();
    match normalized.as_str() {
        "goto" => {
            let raw = match args.as_slice() {
                [] => return Err(CommandParseError::MissingArgument("/goto <index>")),
                [raw] => raw,
                _ => {
                    return Err(CommandParseError::UnexpectedArguments("goto".to_string()));
                }
            };
            let index = raw
                .parse::<usize>()
                .map_err(|_| CommandParseError::InvalidFileIndex(raw.clone()))?;
            Ok(NavigationCommand::GotoFile { index })
        }
        "open" => {
            let path = match args.as_slice() {
                [] => return Err(CommandParseError::MissingArgument("/open <path>")),
                [path] => path.trim(),
                _ => {
                    return Err(CommandParseError::UnexpectedArguments("open".to_string()));
                }
            };
            if path.is_empty() {
                return Err(CommandParseError::InvalidArgument(
                    "/open path must not be empty".to_string(),
                ));
            }
            Ok(NavigationCommand::Open {
                path: path.to_string(),
            })
        }
        other => Err(CommandParseError::UnknownCommand(other.to_string())),
    }
}

/// Parse `/config path|show|init` or `/reload`.
pub fn parse_config_command(input: &str) -> Result<ConfigCommand, CommandParseError> {
    let (name, args) = split_command_line(input)?;
    let normalized = name.to_ascii_lowercase();
    if normalized == "reload" {
        expect_no_arguments("reload", &args)?;
        return Ok(ConfigCommand::Reload);
    }
    if normalized == "settings" {
        expect_no_arguments("settings", &args)?;
        return Ok(ConfigCommand::Settings);
    }
    if normalized != "config" {
        return Err(CommandParseError::UnknownCommand(normalized));
    }
    let Some(subcommand) = args.first() else {
        return Err(CommandParseError::MissingArgument(
            "/config path|show|init",
        ));
    };
    let rest = &args[1..];
    match subcommand.to_ascii_lowercase().as_str() {
        "path" => {
            expect_no_arguments("config path", rest)?;
            Ok(ConfigCommand::Path)
        }
        "show" => {
            expect_no_arguments("config show", rest)?;
            Ok(ConfigCommand::Show)
        }
        "init" => {
            expect_no_arguments("config init", rest)?;
            Ok(ConfigCommand::Init)
        }
        other => Err(CommandParseError::UnknownCommand(format!(
            "config {other}"
        ))),
    }
}

/// Parse `/meta` commands, including quoted values, tags and sidecar edits.
pub fn parse_meta_command(input: &str) -> Result<MetaCommand, CommandParseError> {
    let trimmed = input.trim();
    let body = trimmed.strip_prefix('/').unwrap_or(trimmed).trim();
    if body.is_empty() {
        return Err(CommandParseError::Empty);
    }
    let mut name_and_rest = body.splitn(2, char::is_whitespace);
    let name = name_and_rest.next().unwrap_or_default();
    let rest = name_and_rest.next().unwrap_or_default().trim();
    let normalized = name.to_ascii_lowercase();
    if normalized != "meta" {
        return Err(CommandParseError::UnknownCommand(normalized));
    }
    if rest.is_empty() {
        return Ok(MetaCommand::Toggle);
    }
    let args = tokenize_meta_args(rest)?;
    let Some(subcommand) = args.first() else {
        return Ok(MetaCommand::Toggle);
    };
    match subcommand.to_ascii_lowercase().as_str() {
        "copy" => {
            expect_meta_no_args("meta copy", &args[1..])?;
            Ok(MetaCommand::Copy)
        }
        "gps" => {
            expect_meta_no_args("meta gps", &args[1..])?;
            Ok(MetaCommand::ToggleGps)
        }
        "diff" => {
            expect_meta_no_args("meta diff", &args[1..])?;
            Ok(MetaCommand::Diff)
        }
        "discard" => {
            expect_meta_no_args("meta discard", &args[1..])?;
            Ok(MetaCommand::Discard)
        }
        "undo" => {
            expect_meta_no_args("meta undo", &args[1..])?;
            Ok(MetaCommand::Undo)
        }
        "apply" => match &args[1..] {
            [] => Ok(MetaCommand::Apply { dry_run: false }),
            [flag] if flag == "--dry-run" => Ok(MetaCommand::Apply { dry_run: true }),
            [other] => Err(CommandParseError::InvalidMetaArgument(format!(
                "unknown /meta apply option: {other}"
            ))),
            _ => Err(CommandParseError::UnexpectedArguments(
                "meta apply".to_string(),
            )),
        },
        "set" => parse_meta_set(&args[1..]),
        "tag" => parse_meta_tag(&args[1..]),
        "unset" => parse_meta_unset(&args[1..]),
        "writeback" => parse_meta_writeback(&args[1..]),
        "restore" => parse_meta_restore(&args[1..]),
        "sidecar" => parse_meta_sidecar(&args[1..]),
        other => Err(CommandParseError::UnknownCommand(format!("meta {other}"))),
    }
}

fn parse_meta_writeback(args: &[String]) -> Result<MetaCommand, CommandParseError> {
    match args {
        [] => Ok(MetaCommand::Writeback { dry_run: false }),
        [flag] if flag == "--dry-run" => Ok(MetaCommand::Writeback { dry_run: true }),
        [subcommand] if subcommand.eq_ignore_ascii_case("confirm") => {
            Ok(MetaCommand::WritebackConfirm)
        }
        [subcommand] if subcommand.eq_ignore_ascii_case("cancel") => {
            Ok(MetaCommand::WritebackCancel)
        }
        [other] => Err(CommandParseError::InvalidMetaArgument(format!(
            "unknown /meta writeback option: {other}"
        ))),
        _ => Err(CommandParseError::UnexpectedArguments(
            "meta writeback".to_string(),
        )),
    }
}

fn parse_meta_restore(args: &[String]) -> Result<MetaCommand, CommandParseError> {
    match args {
        [] => Ok(MetaCommand::Restore { dry_run: false }),
        [flag] if flag == "--dry-run" => Ok(MetaCommand::Restore { dry_run: true }),
        [subcommand] if subcommand.eq_ignore_ascii_case("confirm") => {
            Ok(MetaCommand::RestoreConfirm)
        }
        [subcommand] if subcommand.eq_ignore_ascii_case("cancel") => Ok(MetaCommand::RestoreCancel),
        [other] => Err(CommandParseError::InvalidMetaArgument(format!(
            "unknown /meta restore option: {other}"
        ))),
        _ => Err(CommandParseError::UnexpectedArguments(
            "meta restore".to_string(),
        )),
    }
}

fn parse_meta_sidecar(args: &[String]) -> Result<MetaCommand, CommandParseError> {
    let Some(subcommand) = args.first() else {
        return Err(CommandParseError::MissingArgument(
            "/meta sidecar remove [confirm|cancel|--dry-run]",
        ));
    };
    if !subcommand.eq_ignore_ascii_case("remove") {
        return Err(CommandParseError::UnknownCommand(format!(
            "meta sidecar {}",
            subcommand.to_ascii_lowercase()
        )));
    }
    match &args[1..] {
        [] => Ok(MetaCommand::SidecarRemove { dry_run: false }),
        [flag] if flag == "--dry-run" => Ok(MetaCommand::SidecarRemove { dry_run: true }),
        [option] if option.eq_ignore_ascii_case("confirm") => {
            Ok(MetaCommand::SidecarRemoveConfirm)
        }
        [option] if option.eq_ignore_ascii_case("cancel") => Ok(MetaCommand::SidecarRemoveCancel),
        [other] => Err(CommandParseError::InvalidMetaArgument(format!(
            "unknown /meta sidecar remove option: {other}"
        ))),
        _ => Err(CommandParseError::UnexpectedArguments(
            "meta sidecar remove".to_string(),
        )),
    }
}

fn tokenize_meta_args(input: &str) -> Result<Vec<String>, CommandParseError> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut chars = input.chars();
    while let Some(character) = chars.next() {
        match quote {
            Some(active) => {
                if character == active {
                    quote = None;
                } else if character == '\\' && active == '"' {
                    match chars.next() {
                        Some(escaped) => current.push(escaped),
                        None => {
                            return Err(CommandParseError::InvalidMetaArgument(
                                "trailing escape in quoted argument".to_string(),
                            ));
                        }
                    }
                } else {
                    current.push(character);
                }
            }
            None => {
                if character == '"' || character == '\'' {
                    quote = Some(character);
                    in_token = true;
                } else if character.is_whitespace() {
                    if in_token {
                        tokens.push(std::mem::take(&mut current));
                        in_token = false;
                    }
                } else if character == '\\' {
                    match chars.next() {
                        Some(escaped) => {
                            current.push(escaped);
                            in_token = true;
                        }
                        None => {
                            return Err(CommandParseError::InvalidMetaArgument(
                                "trailing escape in argument".to_string(),
                            ));
                        }
                    }
                } else {
                    current.push(character);
                    in_token = true;
                }
            }
        }
    }
    if quote.is_some() {
        return Err(CommandParseError::InvalidMetaArgument(
            "unterminated quoted argument".to_string(),
        ));
    }
    if in_token {
        tokens.push(current);
    }
    Ok(tokens)
}

fn expect_meta_no_args(name: &str, args: &[String]) -> Result<(), CommandParseError> {
    if args.is_empty() {
        Ok(())
    } else {
        Err(CommandParseError::UnexpectedArguments(name.to_string()))
    }
}

fn parse_meta_set(args: &[String]) -> Result<MetaCommand, CommandParseError> {
    let Some(field_name) = args.first() else {
        return Err(CommandParseError::MissingArgument(
            "/meta set <title|description|author|rating> <value>",
        ));
    };
    let Some(field) = EditableField::parse(field_name) else {
        return Err(CommandParseError::InvalidMetaArgument(format!(
            "unknown field '{field_name}'"
        )));
    };
    if field == EditableField::Tags {
        return Err(CommandParseError::InvalidMetaArgument(
            "field 'tags' requires /meta tag add|remove".to_string(),
        ));
    }
    if field == EditableField::Rating {
        let Some(raw) = args.get(1) else {
            return Err(CommandParseError::MissingArgument("/meta set rating <0-5>"));
        };
        if args.len() > 2 {
            return Err(CommandParseError::UnexpectedArguments(
                "meta set rating".to_string(),
            ));
        }
        let value = raw.parse::<i64>().map_err(|_| {
            CommandParseError::InvalidMetaArgument(format!("invalid rating '{raw}'"))
        })?;
        if !(0..=5).contains(&value) {
            return Err(CommandParseError::InvalidMetaArgument(format!(
                "rating must be between 0 and 5, got {raw}"
            )));
        }
        return Ok(MetaCommand::SetRating(value as u8));
    }
    let Some(value) = args.get(1) else {
        return Err(CommandParseError::MissingArgument(
            "/meta set <title|description|author> \"<value>\"",
        ));
    };
    if args.len() > 2 {
        return Err(CommandParseError::UnexpectedArguments(
            "meta set".to_string(),
        ));
    }
    Ok(MetaCommand::Set {
        field,
        value: value.clone(),
    })
}

fn parse_meta_tag(args: &[String]) -> Result<MetaCommand, CommandParseError> {
    let Some(action) = args.first() else {
        return Err(CommandParseError::MissingArgument(
            "/meta tag add <tag>|remove <tag>",
        ));
    };
    let normalized_action = action.to_ascii_lowercase();
    if normalized_action != "add" && normalized_action != "remove" {
        return Err(CommandParseError::UnknownCommand(format!(
            "meta tag {normalized_action}"
        )));
    }
    let Some(tag) = args.get(1) else {
        return Err(CommandParseError::MissingArgument(
            "/meta tag add <tag>|remove <tag>",
        ));
    };
    if args.len() > 2 {
        return Err(CommandParseError::UnexpectedArguments(format!(
            "meta tag {normalized_action}"
        )));
    }
    if tag.trim().is_empty() {
        return Err(CommandParseError::InvalidMetaArgument(
            "tag must not be empty".to_string(),
        ));
    }
    if normalized_action == "add" {
        Ok(MetaCommand::TagAdd(tag.clone()))
    } else {
        Ok(MetaCommand::TagRemove(tag.clone()))
    }
}

fn parse_meta_unset(args: &[String]) -> Result<MetaCommand, CommandParseError> {
    let Some(field_name) = args.first() else {
        return Err(CommandParseError::MissingArgument(
            "/meta unset <title|description|author|tags|rating>",
        ));
    };
    if args.len() > 1 {
        return Err(CommandParseError::UnexpectedArguments(
            "meta unset".to_string(),
        ));
    }
    let Some(field) = EditableField::parse(field_name) else {
        return Err(CommandParseError::InvalidMetaArgument(format!(
            "unknown field '{field_name}'"
        )));
    };
    Ok(MetaCommand::Unset(field))
}

/// Parse an `/ocr on|off|list|use <scheme>|page` command.
///
/// Accepts input with or without the leading `/` trigger, matching
/// [`parse_command`]. Non-OCR command names yield
/// [`CommandParseError::UnknownCommand`].
pub fn parse_ocr_command(input: &str) -> Result<OcrCommand, CommandParseError> {
    let (name, args) = split_command_line(input)?;
    let normalized = name.to_ascii_lowercase();
    if normalized != "ocr" {
        return Err(CommandParseError::UnknownCommand(normalized));
    }
    let Some(subcommand) = args.first() else {
        return Err(CommandParseError::MissingArgument(
            "/ocr on|off|list|use <scheme>|page",
        ));
    };
    let rest = &args[1..];
    match subcommand.to_ascii_lowercase().as_str() {
        "on" => {
            expect_no_arguments("ocr on", rest)?;
            Ok(OcrCommand::On)
        }
        "off" => {
            expect_no_arguments("ocr off", rest)?;
            Ok(OcrCommand::Off)
        }
        "list" => {
            expect_no_arguments("ocr list", rest)?;
            Ok(OcrCommand::List)
        }
        "use" => {
            match rest {
                [] => Err(CommandParseError::MissingArgument("/ocr use <scheme>")),
                [plan] => Ok(OcrCommand::Use {
                    plan: plan.clone(),
                }),
                _ => Err(CommandParseError::UnexpectedArguments("ocr use".to_string())),
            }
        }
        "page" => {
            expect_no_arguments("ocr page", rest)?;
            Ok(OcrCommand::Page)
        }
        other => Err(CommandParseError::UnknownCommand(format!("ocr {other}"))),
    }
}

/// Parse one command-bar line into a [`Command`].
///
/// Leading/trailing whitespace and an optional leading `/` trigger are ignored.
/// Only the first `/` is a trigger; slashes inside arguments (such as paths) are
/// preserved verbatim.
pub fn parse_command(input: &str) -> Result<Command, CommandParseError> {
    let (name, args) = split_command_line(input)?;
    let normalized = name.to_ascii_lowercase();

    match normalized.as_str() {
        "next" => {
            expect_no_arguments("next", &args)?;
            Ok(Command::Next)
        }
        "prev" => {
            expect_no_arguments("prev", &args)?;
            Ok(Command::Previous)
        }
        "fit" => {
            expect_no_arguments("fit", &args)?;
            Ok(Command::FitToWindow)
        }
        "rot" => {
            expect_no_arguments("rot", &args)?;
            Ok(Command::Rotate { degrees: 90.0 })
        }
        "quit" => {
            expect_no_arguments("quit", &args)?;
            Ok(Command::Quit)
        }
        "zoom" => parse_zoom(&args),
        "page" => parse_page(&args),
        "copy" => {
            expect_no_arguments("copy", &args)?;
            Ok(Command::CopySelection)
        }
        _ => Err(CommandParseError::UnknownCommand(normalized)),
    }
}

/// Split a command line into its command name and arguments.
///
/// A single leading `/` trigger is stripped before tokenization; slashes inside
/// arguments such as `/home/user/a.png` survive unchanged. Double or single
/// quotes group tokens containing spaces (e.g. `/open "my file.png"`).
fn split_command_line(input: &str) -> Result<(String, Vec<String>), CommandParseError> {
    let trimmed = input.trim();
    let body = trimmed.strip_prefix('/').unwrap_or(trimmed).trim();
    if body.is_empty() {
        return Err(CommandParseError::Empty);
    }

    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut chars = body.chars().peekable();
    while let Some(character) = chars.next() {
        match quote {
            Some(active) => {
                if character == active {
                    quote = None;
                } else if character == '\\'
                    && active == '"'
                    && matches!(chars.peek(), Some('"') | Some('\\'))
                {
                    if let Some(escaped) = chars.next() {
                        current.push(escaped);
                    }
                } else {
                    current.push(character);
                }
            }
            None => {
                if character == '"' || character == '\'' {
                    quote = Some(character);
                    in_token = true;
                } else if character.is_whitespace() {
                    if in_token {
                        tokens.push(std::mem::take(&mut current));
                        in_token = false;
                    }
                } else {
                    current.push(character);
                    in_token = true;
                }
            }
        }
    }
    if quote.is_some() {
        return Err(CommandParseError::InvalidArgument(
            "unterminated quote".to_string(),
        ));
    }
    if in_token {
        tokens.push(current);
    }
    if tokens.is_empty() {
        return Err(CommandParseError::Empty);
    }
    let name = tokens.remove(0);
    Ok((name, tokens))
}

fn expect_no_arguments(name: &str, args: &[String]) -> Result<(), CommandParseError> {
    if args.is_empty() {
        Ok(())
    } else {
        Err(CommandParseError::UnexpectedArguments(name.to_string()))
    }
}

fn parse_zoom(args: &[String]) -> Result<Command, CommandParseError> {
    if args.is_empty() {
        return Err(CommandParseError::MissingArgument("/zoom <factor>"));
    }
    if args.len() > 1 {
        return Err(CommandParseError::UnexpectedArguments("zoom".to_string()));
    }

    let raw = &args[0];
    let scale = raw
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite() && *value > 0.0)
        .ok_or_else(|| CommandParseError::InvalidZoomFactor(raw.clone()))?;

    Ok(Command::ZoomTo { scale })
}

fn parse_page(args: &[String]) -> Result<Command, CommandParseError> {
    if args.is_empty() {
        return Err(CommandParseError::MissingArgument("/page <number>"));
    }
    if args.len() > 1 {
        return Err(CommandParseError::UnexpectedArguments("page".to_string()));
    }

    let raw = &args[0];
    let page = raw
        .parse::<usize>()
        .map_err(|_| CommandParseError::InvalidPageNumber(raw.clone()))?;
    Ok(Command::GoToPage { page })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_navigation_and_lifecycle_commands() {
        assert_eq!(parse_command("/next"), Ok(Command::Next));
        assert_eq!(parse_command("/prev"), Ok(Command::Previous));
        assert_eq!(parse_command("/fit"), Ok(Command::FitToWindow));
        assert_eq!(
            parse_command("/rot"),
            Ok(Command::Rotate { degrees: 90.0 })
        );
        assert_eq!(parse_command("/quit"), Ok(Command::Quit));
    }

    #[test]
    fn accepts_commands_without_trigger_slash_and_surrounding_whitespace() {
        assert_eq!(parse_command("next"), Ok(Command::Next));
        assert_eq!(parse_command("  /next  "), Ok(Command::Next));
        assert_eq!(parse_command("  fit\t"), Ok(Command::FitToWindow));
        assert_eq!(parse_command("NEXT"), Ok(Command::Next));
    }

    #[test]
    fn parses_zoom_with_factor_argument() {
        assert_eq!(parse_command("/zoom 2"), Ok(Command::ZoomTo { scale: 2.0 }));
        assert_eq!(
            parse_command("/zoom 2.4"),
            Ok(Command::ZoomTo { scale: 2.4 })
        );
        assert_eq!(
            parse_command("zoom 0.5"),
            Ok(Command::ZoomTo { scale: 0.5 })
        );
    }

    #[test]
    fn empty_input_is_rejected() {
        assert_eq!(parse_command(""), Err(CommandParseError::Empty));
        assert_eq!(parse_command("   "), Err(CommandParseError::Empty));
        assert_eq!(parse_command("/"), Err(CommandParseError::Empty));
        assert_eq!(parse_command("  /  "), Err(CommandParseError::Empty));
    }

    #[test]
    fn colon_trigger_is_rejected_without_legacy_compatibility() {
        assert_eq!(
            parse_command(":next"),
            Err(CommandParseError::UnknownCommand(":next".to_string()))
        );
        assert_eq!(
            parse_command(":zoom 2"),
            Err(CommandParseError::UnknownCommand(":zoom".to_string()))
        );
        assert_eq!(
            parse_command(":"),
            Err(CommandParseError::UnknownCommand(":".to_string()))
        );
    }

    #[test]
    fn unknown_command_is_rejected() {
        assert_eq!(
            parse_command("/foobar"),
            Err(CommandParseError::UnknownCommand("foobar".to_string()))
        );
        assert_eq!(
            parse_command("foobar"),
            Err(CommandParseError::UnknownCommand("foobar".to_string()))
        );
        let message = parse_command("/foobar").unwrap_err().to_string();
        assert!(message.contains("unknown command"), "unexpected: {message}");
    }

    #[test]
    fn distinguishes_trigger_slash_from_path_slashes() {
        let (name, args) = split_command_line("/open /home/user/a.png")
            .expect("command line with path argument should tokenize");
        assert_eq!(name, "open");
        assert_eq!(args, vec!["/home/user/a.png".to_string()]);

        assert_eq!(
            parse_command("/open /home/user/a.png"),
            Err(CommandParseError::UnknownCommand("open".to_string()))
        );
        assert_eq!(
            parse_command("/zoom /home/user/a.png"),
            Err(CommandParseError::InvalidZoomFactor(
                "/home/user/a.png".to_string()
            ))
        );

        let (name, args) =
            split_command_line("//weird /path").expect("only the first slash is a trigger");
        assert_eq!(name, "/weird");
        assert_eq!(args, vec!["/path".to_string()]);
    }

    #[test]
    fn zoom_requires_one_valid_positive_finite_factor() {
        assert_eq!(
            parse_command("/zoom"),
            Err(CommandParseError::MissingArgument("/zoom <factor>"))
        );
        for invalid in ["abc", "0", "-1", "NaN", "inf", "2.4x"] {
            let input = format!("/zoom {invalid}");
            assert!(
                matches!(
                    parse_command(&input),
                    Err(CommandParseError::InvalidZoomFactor(_))
                ),
                "input {input:?} should fail with invalid factor"
            );
        }
        assert_eq!(
            parse_command("/zoom 2 3"),
            Err(CommandParseError::UnexpectedArguments("zoom".to_string()))
        );
    }

    #[test]
    fn parses_copy_command_and_rejects_arguments() {
        assert_eq!(parse_command("/copy"), Ok(Command::CopySelection));
        assert_eq!(parse_command("copy"), Ok(Command::CopySelection));
        assert!(matches!(
            parse_command("/copy all"),
            Err(CommandParseError::UnexpectedArguments(name)) if name == "copy"
        ));
    }

    #[test]
    fn parses_ocr_management_commands() {
        assert_eq!(parse_ocr_command("/ocr on"), Ok(OcrCommand::On));
        assert_eq!(parse_ocr_command("OCR OFF"), Ok(OcrCommand::Off));
        assert_eq!(parse_ocr_command("  /ocr list  "), Ok(OcrCommand::List));
        assert_eq!(
            parse_ocr_command("/ocr use pp-ocrv6-tiny"),
            Ok(OcrCommand::Use {
                plan: "pp-ocrv6-tiny".to_string()
            })
        );
        assert_eq!(parse_ocr_command("/ocr page"), Ok(OcrCommand::Page));
        assert_eq!(
            parse_command_bar("/ocr page"),
            Ok(CommandBarCommand::Ocr(OcrCommand::Page))
        );
        assert_eq!(
            parse_command_bar("/ocr use PP-OCRv6 Tiny"),
            Err(CommandParseError::UnexpectedArguments(
                "ocr use".to_string()
            ))
        );
        assert_eq!(
            parse_command_bar("/ocr list"),
            Ok(CommandBarCommand::Ocr(OcrCommand::List))
        );
        assert_eq!(
            parse_command_bar("/copy"),
            Ok(CommandBarCommand::Core(Command::CopySelection))
        );
        assert_eq!(
            parse_command_bar("/next"),
            Ok(CommandBarCommand::Core(Command::Next))
        );
    }

    #[test]
    fn rejects_invalid_ocr_command_forms() {
        assert_eq!(
            parse_ocr_command("/ocr"),
            Err(CommandParseError::MissingArgument(
                "/ocr on|off|list|use <scheme>|page"
            ))
        );
        assert_eq!(
            parse_ocr_command("/ocr page now"),
            Err(CommandParseError::UnexpectedArguments(
                "ocr page".to_string()
            ))
        );
        assert_eq!(
            parse_ocr_command("/ocr use"),
            Err(CommandParseError::MissingArgument("/ocr use <scheme>"))
        );
        assert_eq!(
            parse_ocr_command("/ocr on now"),
            Err(CommandParseError::UnexpectedArguments("ocr on".to_string()))
        );
        assert_eq!(
            parse_ocr_command("/ocr use a b"),
            Err(CommandParseError::UnexpectedArguments("ocr use".to_string()))
        );
        assert_eq!(
            parse_ocr_command("/ocr frobnicate"),
            Err(CommandParseError::UnknownCommand(
                "ocr frobnicate".to_string()
            ))
        );
        assert_eq!(
            parse_ocr_command("/next"),
            Err(CommandParseError::UnknownCommand("next".to_string()))
        );
        assert_eq!(parse_ocr_command("/"), Err(CommandParseError::Empty));
    }

    #[test]
    fn commands_without_parameters_reject_extra_arguments() {
        for input in ["/next now", "/prev 1", "/fit 2", "/rot 90", "/quit now"] {
            assert!(
                matches!(
                    parse_command(input),
                    Err(CommandParseError::UnexpectedArguments(_))
                ),
                "input {input:?} should reject arguments"
            );
        }
    }

    #[test]
    fn parses_meta_panel_commands() {
        assert_eq!(parse_meta_command("/meta"), Ok(MetaCommand::Toggle));
        assert_eq!(parse_meta_command("META"), Ok(MetaCommand::Toggle));
        assert_eq!(parse_meta_command("/meta copy"), Ok(MetaCommand::Copy));
        assert_eq!(parse_meta_command("/meta gps"), Ok(MetaCommand::ToggleGps));
        assert_eq!(
            parse_command_bar("/meta"),
            Ok(CommandBarCommand::Meta(MetaCommand::Toggle))
        );
        assert_eq!(
            parse_command_bar("/meta copy"),
            Ok(CommandBarCommand::Meta(MetaCommand::Copy))
        );
        assert_eq!(
            parse_command_bar("/meta gps"),
            Ok(CommandBarCommand::Meta(MetaCommand::ToggleGps))
        );
    }

    #[test]
    fn rejects_invalid_meta_command_forms() {
        assert_eq!(
            parse_meta_command("/meta frobnicate"),
            Err(CommandParseError::UnknownCommand(
                "meta frobnicate".to_string()
            ))
        );
        assert_eq!(
            parse_meta_command("/meta copy all"),
            Err(CommandParseError::UnexpectedArguments(
                "meta copy".to_string()
            ))
        );
        assert_eq!(
            parse_meta_command("/meta gps on"),
            Err(CommandParseError::UnexpectedArguments(
                "meta gps".to_string()
            ))
        );
        assert_eq!(
            parse_meta_command("/next"),
            Err(CommandParseError::UnknownCommand("next".to_string()))
        );
        assert_eq!(parse_meta_command("/"), Err(CommandParseError::Empty));
    }

    #[test]
    fn parses_meta_edit_commands_and_quoted_values() {
        assert_eq!(
            parse_meta_command("/meta set title \"Hello World\""),
            Ok(MetaCommand::Set {
                field: EditableField::Title,
                value: "Hello World".to_string()
            })
        );
        assert_eq!(
            parse_meta_command("/meta set description 'A long text'"),
            Ok(MetaCommand::Set {
                field: EditableField::Description,
                value: "A long text".to_string()
            })
        );
        assert_eq!(
            parse_meta_command("/meta set author \"Alice\""),
            Ok(MetaCommand::Set {
                field: EditableField::Author,
                value: "Alice".to_string()
            })
        );
        assert_eq!(
            parse_meta_command("/meta set rating 4"),
            Ok(MetaCommand::SetRating(4))
        );
        assert_eq!(
            parse_meta_command("/meta set rating 0"),
            Ok(MetaCommand::SetRating(0))
        );
        assert_eq!(
            parse_meta_command("/meta set rating 5"),
            Ok(MetaCommand::SetRating(5))
        );
        assert_eq!(
            parse_meta_command("/meta tag add \"my tag\""),
            Ok(MetaCommand::TagAdd("my tag".to_string()))
        );
        assert_eq!(
            parse_meta_command("/meta tag remove night"),
            Ok(MetaCommand::TagRemove("night".to_string()))
        );
        assert_eq!(
            parse_meta_command("/meta unset title"),
            Ok(MetaCommand::Unset(EditableField::Title))
        );
        assert_eq!(
            parse_meta_command("/meta unset tags"),
            Ok(MetaCommand::Unset(EditableField::Tags))
        );
        assert_eq!(parse_meta_command("/meta diff"), Ok(MetaCommand::Diff));
        assert_eq!(
            parse_meta_command("/meta apply"),
            Ok(MetaCommand::Apply { dry_run: false })
        );
        assert_eq!(
            parse_meta_command("/meta apply --dry-run"),
            Ok(MetaCommand::Apply { dry_run: true })
        );
        assert_eq!(parse_meta_command("/meta discard"), Ok(MetaCommand::Discard));
        assert_eq!(parse_meta_command("/meta undo"), Ok(MetaCommand::Undo));
        assert_eq!(
            parse_command_bar("/meta apply --dry-run"),
            Ok(CommandBarCommand::Meta(MetaCommand::Apply {
                dry_run: true
            }))
        );
    }

    #[test]
    fn rejects_invalid_meta_edit_forms_and_rating_out_of_range() {
        for input in [
            "/meta set rating 6",
            "/meta set rating -1",
            "/meta set rating abc",
            "/meta set rating 3.5",
        ] {
            assert!(
                matches!(
                    parse_meta_command(input),
                    Err(CommandParseError::InvalidMetaArgument(_))
                ),
                "input {input:?} should reject rating"
            );
        }
        assert_eq!(
            parse_meta_command("/meta set rating"),
            Err(CommandParseError::MissingArgument("/meta set rating <0-5>"))
        );
        assert_eq!(
            parse_meta_command("/meta set title"),
            Err(CommandParseError::MissingArgument(
                "/meta set <title|description|author> \"<value>\""
            ))
        );
        assert_eq!(
            parse_meta_command("/meta set title a b"),
            Err(CommandParseError::UnexpectedArguments(
                "meta set".to_string()
            ))
        );
        assert_eq!(
            parse_meta_command("/meta set tags \"a\""),
            Err(CommandParseError::InvalidMetaArgument(
                "field 'tags' requires /meta tag add|remove".to_string()
            ))
        );
        assert_eq!(
            parse_meta_command("/meta set title \"unterminated"),
            Err(CommandParseError::InvalidMetaArgument(
                "unterminated quoted argument".to_string()
            ))
        );
        assert_eq!(
            parse_meta_command("/meta tag add"),
            Err(CommandParseError::MissingArgument(
                "/meta tag add <tag>|remove <tag>"
            ))
        );
        assert_eq!(
            parse_meta_command("/meta tag add a b"),
            Err(CommandParseError::UnexpectedArguments(
                "meta tag add".to_string()
            ))
        );
        assert_eq!(
            parse_meta_command("/meta unset unknown"),
            Err(CommandParseError::InvalidMetaArgument(
                "unknown field 'unknown'".to_string()
            ))
        );
        assert_eq!(
            parse_meta_command("/meta apply --other"),
            Err(CommandParseError::InvalidMetaArgument(
                "unknown /meta apply option: --other".to_string()
            ))
        );
    }

    #[test]
    fn parses_writeback_restore_and_sidecar_commands() {
        assert_eq!(
            parse_meta_command("/meta writeback"),
            Ok(MetaCommand::Writeback { dry_run: false })
        );
        assert_eq!(
            parse_meta_command("/meta writeback --dry-run"),
            Ok(MetaCommand::Writeback { dry_run: true })
        );
        assert_eq!(
            parse_meta_command("/meta writeback confirm"),
            Ok(MetaCommand::WritebackConfirm)
        );
        assert_eq!(
            parse_meta_command("/meta writeback cancel"),
            Ok(MetaCommand::WritebackCancel)
        );
        assert_eq!(
            parse_meta_command("/meta restore"),
            Ok(MetaCommand::Restore { dry_run: false })
        );
        assert_eq!(
            parse_meta_command("/meta restore --dry-run"),
            Ok(MetaCommand::Restore { dry_run: true })
        );
        assert_eq!(
            parse_meta_command("/meta restore confirm"),
            Ok(MetaCommand::RestoreConfirm)
        );
        assert_eq!(
            parse_meta_command("/meta restore cancel"),
            Ok(MetaCommand::RestoreCancel)
        );
        assert_eq!(
            parse_meta_command("/meta sidecar remove"),
            Ok(MetaCommand::SidecarRemove { dry_run: false })
        );
        assert_eq!(
            parse_meta_command("/meta sidecar remove --dry-run"),
            Ok(MetaCommand::SidecarRemove { dry_run: true })
        );
        assert_eq!(
            parse_meta_command("/meta sidecar remove confirm"),
            Ok(MetaCommand::SidecarRemoveConfirm)
        );
        assert_eq!(
            parse_meta_command("/meta sidecar remove cancel"),
            Ok(MetaCommand::SidecarRemoveCancel)
        );
        assert_eq!(
            parse_command_bar("/meta writeback confirm"),
            Ok(CommandBarCommand::Meta(MetaCommand::WritebackConfirm))
        );
    }

    #[test]
    fn rejects_invalid_writeback_restore_and_sidecar_forms() {
        assert_eq!(
            parse_meta_command("/meta writeback --other"),
            Err(CommandParseError::InvalidMetaArgument(
                "unknown /meta writeback option: --other".to_string()
            ))
        );
        assert_eq!(
            parse_meta_command("/meta writeback confirm now"),
            Err(CommandParseError::UnexpectedArguments(
                "meta writeback".to_string()
            ))
        );
        assert_eq!(
            parse_meta_command("/meta restore later"),
            Err(CommandParseError::InvalidMetaArgument(
                "unknown /meta restore option: later".to_string()
            ))
        );
        assert_eq!(
            parse_meta_command("/meta sidecar"),
            Err(CommandParseError::MissingArgument(
                "/meta sidecar remove [confirm|cancel|--dry-run]"
            ))
        );
        assert_eq!(
            parse_meta_command("/meta sidecar add"),
            Err(CommandParseError::UnknownCommand(
                "meta sidecar add".to_string()
            ))
        );
        assert_eq!(
            parse_meta_command("/meta sidecar remove now"),
            Err(CommandParseError::InvalidMetaArgument(
                "unknown /meta sidecar remove option: now".to_string()
            ))
        );
    }

    #[test]
    fn parses_page_with_integer_argument() {
        assert_eq!(
            parse_command("/page 2"),
            Ok(Command::GoToPage { page: 2 })
        );
        assert_eq!(
            parse_command("page 12"),
            Ok(Command::GoToPage { page: 12 })
        );
        assert_eq!(
            parse_command("/page 0"),
            Ok(Command::GoToPage { page: 0 })
        );
        assert_eq!(
            parse_command("/page"),
            Err(CommandParseError::MissingArgument("/page <number>"))
        );
        for invalid in ["abc", "-1", "2.5", "1x"] {
            let input = format!("/page {invalid}");
            assert!(
                matches!(
                    parse_command(&input),
                    Err(CommandParseError::InvalidPageNumber(_))
                ),
                "input {input:?} should fail with invalid page number"
            );
        }
        assert_eq!(
            parse_command("/page 2 3"),
            Err(CommandParseError::UnexpectedArguments("page".to_string()))
        );
    }
    #[test]
    fn parses_goto_and_open_with_quoted_paths() {
        assert_eq!(
            parse_command_bar("/goto 12"),
            Ok(CommandBarCommand::Navigation(NavigationCommand::GotoFile {
                index: 12
            }))
        );
        assert_eq!(
            parse_command_bar("goto 0"),
            Ok(CommandBarCommand::Navigation(NavigationCommand::GotoFile {
                index: 0
            }))
        );
        assert_eq!(
            parse_command_bar("/goto abc"),
            Err(CommandParseError::InvalidFileIndex("abc".to_string()))
        );
        assert_eq!(
            parse_command_bar("/goto -1"),
            Err(CommandParseError::InvalidFileIndex("-1".to_string()))
        );
        assert_eq!(
            parse_command_bar("/goto"),
            Err(CommandParseError::MissingArgument("/goto <index>"))
        );

        assert_eq!(
            parse_command_bar("/open /home/user/a.png"),
            Ok(CommandBarCommand::Navigation(NavigationCommand::Open {
                path: "/home/user/a.png".to_string()
            }))
        );
        assert_eq!(
            parse_command_bar("/open \"my photos/sunset 01.png\""),
            Ok(CommandBarCommand::Navigation(NavigationCommand::Open {
                path: "my photos/sunset 01.png".to_string()
            }))
        );
        assert_eq!(
            parse_command_bar("/open '/tmp/a b/c.png'"),
            Ok(CommandBarCommand::Navigation(NavigationCommand::Open {
                path: "/tmp/a b/c.png".to_string()
            }))
        );
        assert_eq!(
            parse_command_bar("/open /tmp/a b/c.png"),
            Err(CommandParseError::UnexpectedArguments("open".to_string()))
        );
        assert_eq!(
            parse_command_bar("/open \"unterminated"),
            Err(CommandParseError::InvalidArgument(
                "unterminated quote".to_string()
            ))
        );
        assert_eq!(
            parse_command_bar("/open"),
            Err(CommandParseError::MissingArgument("/open <path>"))
        );
    }

    #[test]
    fn parses_help_command_forms() {
        assert_eq!(
            parse_command_bar("/help"),
            Ok(CommandBarCommand::Help(HelpCommand::Overview))
        );
        assert_eq!(
            parse_command_bar("/help zoom"),
            Ok(CommandBarCommand::Help(HelpCommand::Topic(
                "zoom".to_string()
            )))
        );
        assert_eq!(
            parse_command_bar("/help a b"),
            Err(CommandParseError::UnexpectedArguments("help".to_string()))
        );
        assert_eq!(
            parse_help_command("/next"),
            Err(CommandParseError::UnknownCommand("next".to_string()))
        );
    }

}
