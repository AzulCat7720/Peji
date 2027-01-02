//! Pure command-bar parser: input string -> shared [`Command`] bus entry.
//!
//! The parser accepts input with or without a leading `/` trigger so the UI can
//! either pass the prompt contents or include the trigger character.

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
    UnexpectedArguments(String),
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
            Self::UnexpectedArguments(name) => write!(f, "unexpected arguments for /{name}"),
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
}

/// Read-only metadata panel commands parsed from `/meta ...` input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetaCommand {
    /// `/meta`: toggle the floating metadata panel.
    Toggle,
    /// `/meta copy`: copy the full metadata text to the clipboard.
    Copy,
    /// `/meta gps`: toggle display of exact GPS coordinates (masked by default).
    ToggleGps,
}

/// Parsed `/` command-bar entry: either a core [`Command`], an OCR
/// management [`OcrCommand`], or a metadata panel [`MetaCommand`]. OCR and
/// metadata panel commands are handled separately by the UI shell and do not
/// extend `core_types::Command`.
#[derive(Debug, Clone, PartialEq)]
pub enum CommandBarCommand {
    Core(Command),
    Ocr(OcrCommand),
    Meta(MetaCommand),
}

/// Parse one command-bar line into the appropriate command bus entry.
pub fn parse_command_bar(input: &str) -> Result<CommandBarCommand, CommandParseError> {
    let (name, _) = split_command_line(input)?;
    if name.eq_ignore_ascii_case("ocr") {
        parse_ocr_command(input).map(CommandBarCommand::Ocr)
    } else if name.eq_ignore_ascii_case("meta") {
        parse_meta_command(input).map(CommandBarCommand::Meta)
    } else {
        parse_command(input).map(CommandBarCommand::Core)
    }
}

/// Parse a `/meta`, `/meta copy`, or `/meta gps` command.
pub fn parse_meta_command(input: &str) -> Result<MetaCommand, CommandParseError> {
    let (name, args) = split_command_line(input)?;
    let normalized = name.to_ascii_lowercase();
    if normalized != "meta" {
        return Err(CommandParseError::UnknownCommand(normalized));
    }
    match args.as_slice() {
        [] => Ok(MetaCommand::Toggle),
        [subcommand] => match subcommand.to_ascii_lowercase().as_str() {
            "copy" => Ok(MetaCommand::Copy),
            "gps" => Ok(MetaCommand::ToggleGps),
            other => Err(CommandParseError::UnknownCommand(format!("meta {other}"))),
        },
        [subcommand, ..] if subcommand.eq_ignore_ascii_case("copy") => {
            Err(CommandParseError::UnexpectedArguments("meta copy".to_string()))
        }
        [subcommand, ..] if subcommand.eq_ignore_ascii_case("gps") => {
            Err(CommandParseError::UnexpectedArguments("meta gps".to_string()))
        }
        _ => Err(CommandParseError::UnexpectedArguments("meta".to_string())),
    }
}

/// Parse an `/ocr on|off|list|use <scheme>` command.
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
            "/ocr on|off|list|use <scheme>",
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
                    plan: (*plan).to_string(),
                }),
                _ => Err(CommandParseError::UnexpectedArguments("ocr use".to_string())),
            }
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

/// Split a command line into its command name and raw whitespace-separated arguments.
///
/// A single leading `/` trigger is stripped before tokenization; arguments are
/// kept intact so values like `/home/user/a.png` survive unchanged.
fn split_command_line(input: &str) -> Result<(&str, Vec<&str>), CommandParseError> {
    let trimmed = input.trim();
    let body = trimmed.strip_prefix('/').unwrap_or(trimmed).trim();
    if body.is_empty() {
        return Err(CommandParseError::Empty);
    }

    let mut parts = body.split_whitespace();
    let name = parts.next().ok_or(CommandParseError::Empty)?;
    Ok((name, parts.collect()))
}

fn expect_no_arguments(name: &str, args: &[&str]) -> Result<(), CommandParseError> {
    if args.is_empty() {
        Ok(())
    } else {
        Err(CommandParseError::UnexpectedArguments(name.to_string()))
    }
}

fn parse_zoom(args: &[&str]) -> Result<Command, CommandParseError> {
    if args.is_empty() {
        return Err(CommandParseError::MissingArgument("/zoom <factor>"));
    }
    if args.len() > 1 {
        return Err(CommandParseError::UnexpectedArguments("zoom".to_string()));
    }

    let raw = args[0];
    let scale = raw
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite() && *value > 0.0)
        .ok_or_else(|| CommandParseError::InvalidZoomFactor(raw.to_string()))?;

    Ok(Command::ZoomTo { scale })
}

fn parse_page(args: &[&str]) -> Result<Command, CommandParseError> {
    if args.is_empty() {
        return Err(CommandParseError::MissingArgument("/page <number>"));
    }
    if args.len() > 1 {
        return Err(CommandParseError::UnexpectedArguments("page".to_string()));
    }

    let raw = args[0];
    let page = raw
        .parse::<usize>()
        .map_err(|_| CommandParseError::InvalidPageNumber(raw.to_string()))?;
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
        assert_eq!(args, vec!["/home/user/a.png"]);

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
        assert_eq!(args, vec!["/path"]);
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
                "/ocr on|off|list|use <scheme>"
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
}
