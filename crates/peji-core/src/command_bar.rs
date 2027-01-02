//! Terminal-style command-bar helpers: line editing, history, completion and
//! `/help` documentation. No UI dependencies; the egui shell only forwards
//! key events and draws these states.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

pub const HISTORY_LIMIT: usize = 500;

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

/// Persistent command history file (one command per line, capped at the
/// configured limit — 500 by default — with consecutive duplicates collapsed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandHistory {
    entries: Vec<String>,
    limit: usize,
}

impl Default for CommandHistory {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            limit: HISTORY_LIMIT,
        }
    }
}

impl CommandHistory {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn limit(&self) -> usize {
        self.limit
    }

    /// Set the maximum number of retained entries, trimming oldest entries.
    pub fn set_limit(&mut self, limit: usize) {
        self.limit = limit.max(1);
        if self.entries.len() > self.limit {
            let overflow = self.entries.len() - self.limit;
            self.entries.drain(0..overflow);
        }
    }

    pub fn entries(&self) -> &[String] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Append a command, ignoring empty input and consecutive duplicates.
    /// Returns `true` when a new entry was stored.
    pub fn record(&mut self, command: impl Into<String>) -> bool {
        let command = command.into();
        let sanitized = command
            .replace(['\r', '\n'], " ")
            .trim()
            .to_string();
        if sanitized.is_empty() {
            return false;
        }
        if self.entries.last().is_some_and(|last| last == &sanitized) {
            return false;
        }
        self.entries.push(sanitized);
        if self.entries.len() > self.limit {
            let overflow = self.entries.len() - self.limit;
            self.entries.drain(0..overflow);
        }
        true
    }

    /// Load history from a file. A missing file yields an empty history.
    pub fn load_from(path: &Path) -> io::Result<Self> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error),
        };
        let mut history = Self::default();
        for line in text.lines() {
            history.record(line);
        }
        Ok(history)
    }

    /// Persist history atomically (temp file + fsync + rename).
    pub fn save_to(&self, path: &Path) -> io::Result<()> {
        let mut text = self.entries.join("\n");
        if !text.is_empty() {
            text.push('\n');
        }
        write_atomic(path, text.as_bytes())
    }
}

fn write_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("history");
    let temp_id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
    let temp_path =
        path.with_file_name(format!(".{file_name}.tmp-{}-{temp_id}", std::process::id()));
    {
        let mut file = File::create(&temp_path)?;
        file.write_all(data)?;
        file.sync_all()?;
    }
    if let Err(error) = fs::rename(&temp_path, path) {
        if path.exists() {
            if let Err(remove_error) = fs::remove_file(path) {
                let _ = fs::remove_file(&temp_path);
                return Err(io::Error::other(format!(
                    "replace failed ({error}); also failed to remove old file: {remove_error}"
                )));
            }
            fs::rename(&temp_path, path)?;
        } else {
            let _ = fs::remove_file(&temp_path);
            return Err(error);
        }
    }
    Ok(())
}

/// Up/Down history browser. Opening the command bar does not auto-fill an
/// entry; the first Up press loads the newest history item while preserving
/// the current draft until the user returns below the newest entry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HistoryNavigator {
    index: Option<usize>,
    draft: String,
}

impl HistoryNavigator {
    pub fn reset(&mut self) {
        self.index = None;
        self.draft.clear();
    }

    pub fn is_browsing(&self) -> bool {
        self.index.is_some()
    }

    pub fn previous(&mut self, history: &CommandHistory, current_input: &str) -> Option<String> {
        if history.is_empty() {
            return None;
        }
        match self.index {
            None => {
                self.draft = current_input.to_string();
                self.index = Some(history.len() - 1);
            }
            Some(0) => return None,
            Some(index) => self.index = Some(index - 1),
        }
        self.index.map(|index| history.entries[index].clone())
    }

    pub fn next(&mut self, history: &CommandHistory) -> Option<String> {
        let index = self.index?;
        if index + 1 < history.len() {
            self.index = Some(index + 1);
            Some(history.entries[index + 1].clone())
        } else {
            self.index = None;
            Some(std::mem::take(&mut self.draft))
        }
    }
}

/// Single-line editor backing the terminal-style command bar.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandLineEditor {
    text: String,
    cursor: usize,
}

impl CommandLineEditor {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn set_text(&mut self, text: impl Into<String>) {
        self.text = text.into();
        self.cursor = self.text.len();
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
    }

    pub fn insert(&mut self, text: &str) {
        let text = text.replace(['\r', '\n'], " ");
        self.text.insert_str(self.cursor, &text);
        self.cursor += text.len();
    }

    pub fn backspace(&mut self) -> bool {
        let Some(previous) = self.previous_boundary() else {
            return false;
        };
        self.text.remove(previous);
        self.cursor = previous;
        true
    }

    pub fn delete_forward(&mut self) -> bool {
        if self.cursor >= self.text.len() {
            return false;
        }
        self.text.remove(self.cursor);
        true
    }

    pub fn move_left(&mut self) -> bool {
        let Some(previous) = self.previous_boundary() else {
            return false;
        };
        self.cursor = previous;
        true
    }

    pub fn move_right(&mut self) -> bool {
        let Some(character) = self.text[self.cursor..].chars().next() else {
            return false;
        };
        self.cursor += character.len_utf8();
        true
    }

    pub fn home(&mut self) {
        self.cursor = 0;
    }

    pub fn end(&mut self) {
        self.cursor = self.text.len();
    }

    /// Delete from the cursor to the beginning of the line (Ctrl+U).
    pub fn kill_to_start(&mut self) {
        self.text.drain(..self.cursor);
        self.cursor = 0;
    }

    /// Delete from the cursor to the end of the line (Ctrl+K).
    pub fn kill_to_end(&mut self) {
        self.text.truncate(self.cursor);
    }

    /// Delete the previous word, skipping whitespace before it (Ctrl+W).
    pub fn delete_word_before(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let prefix = &self.text[..self.cursor];
        let trimmed_len = prefix.trim_end().len();
        let start = self.text[..trimmed_len]
            .char_indices()
            .rev()
            .find(|(_, character)| character.is_whitespace())
            .map(|(index, character)| index + character.len_utf8())
            .unwrap_or(0);
        self.text.drain(start..self.cursor);
        self.cursor = start;
    }

    fn previous_boundary(&self) -> Option<usize> {
        if self.cursor == 0 {
            return None;
        }
        self.text[..self.cursor]
            .char_indices()
            .next_back()
            .map(|(index, _)| index)
    }
}

/// Active Tab-completion menu state. The UI keeps the menu open until text is
/// edited, Esc is pressed, or the command is submitted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionSession {
    candidates: Vec<String>,
    selected: usize,
}

impl CompletionSession {
    pub fn new(candidates: Vec<String>) -> Option<Self> {
        if candidates.is_empty() {
            return None;
        }
        Some(Self {
            candidates,
            selected: 0,
        })
    }

    pub fn candidates(&self) -> &[String] {
        &self.candidates
    }

    pub fn selected(&self) -> usize {
        self.selected
    }

    pub fn current(&self) -> Option<&str> {
        self.candidates.get(self.selected).map(String::as_str)
    }

    pub fn select_next(&mut self) -> Option<&str> {
        if !self.candidates.is_empty() {
            self.selected = (self.selected + 1) % self.candidates.len();
        }
        self.current()
    }

    pub fn select_previous(&mut self) -> Option<&str> {
        if !self.candidates.is_empty() {
            self.selected = (self.selected + self.candidates.len() - 1) % self.candidates.len();
        }
        self.current()
    }
}

/// One-line documentation entry for `/help` and Tab completion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandDoc {
    pub name: &'static str,
    pub summary: &'static str,
    pub usage: &'static str,
    pub examples: &'static [&'static str],
}

pub const COMMAND_DOCS: &[CommandDoc] = &[
    CommandDoc {
        name: "next",
        summary: "Go to the next file in the directory.",
        usage: "/next",
        examples: &["/next"],
    },
    CommandDoc {
        name: "prev",
        summary: "Go to the previous file in the directory.",
        usage: "/prev",
        examples: &["/prev"],
    },
    CommandDoc {
        name: "zoom",
        summary: "Set an absolute zoom scale (1 = 100%).",
        usage: "/zoom <factor>",
        examples: &["/zoom 2", "/zoom 2.4", "/zoom 0.5"],
    },
    CommandDoc {
        name: "page",
        summary: "Jump to a PDF page number (clamped to the page range).",
        usage: "/page <number>",
        examples: &["/page 3", "/page 12"],
    },
    CommandDoc {
        name: "fit",
        summary: "Fit the current document to the window.",
        usage: "/fit",
        examples: &["/fit"],
    },
    CommandDoc {
        name: "rot",
        summary: "Rotate the view clockwise by 90 degrees.",
        usage: "/rot",
        examples: &["/rot"],
    },
    CommandDoc {
        name: "copy",
        summary: "Copy the current text selection to the clipboard.",
        usage: "/copy",
        examples: &["/copy"],
    },
    CommandDoc {
        name: "ocr",
        summary: "Manage OCR: on, off, list, use a scheme, or recognize the whole page.",
        usage: "/ocr on|off|list|use <scheme>|page",
        examples: &[
            "/ocr on",
            "/ocr list",
            "/ocr use pp-ocrv6-tiny",
            "/ocr page",
        ],
    },
    CommandDoc {
        name: "meta",
        summary: "Toggle the metadata panel or edit, preview and write metadata.",
        usage: "/meta [copy|gps|diff|apply [--dry-run]|discard|undo|set <field> <value>|tag add|remove <tag>|unset <field>|writeback|restore|sidecar remove]",
        examples: &[
            "/meta",
            "/meta diff",
            "/meta set title \"Hello World\"",
            "/meta apply --dry-run",
        ],
    },
    CommandDoc {
        name: "config",
        summary: "Inspect or initialize the config file.",
        usage: "/config path|show|init",
        examples: &["/config path", "/config show", "/config init"],
    },
    CommandDoc {
        name: "reload",
        summary: "Reload config.toml immediately.",
        usage: "/reload",
        examples: &["/reload"],
    },
    CommandDoc {
        name: "help",
        summary: "List all commands or show help for one command.",
        usage: "/help [command]",
        examples: &["/help", "/help zoom", "/help open"],
    },
    CommandDoc {
        name: "settings",
        summary: "Open the graphical settings interface (Ctrl+Comma).",
        usage: "/settings",
        examples: &["/settings"],
    },
    CommandDoc {
        name: "open",
        summary: "Open a specific file (quote paths containing spaces).",
        usage: "/open <path>",
        examples: &[
            "/open /home/user/pictures/a.png",
            "/open \"my photos/sunset 01.png\"",
        ],
    },
    CommandDoc {
        name: "goto",
        summary: "Jump to the Nth file in the current directory (clamped).",
        usage: "/goto <index>",
        examples: &["/goto 12"],
    },
    CommandDoc {
        name: "quit",
        summary: "Exit Peji.",
        usage: "/quit",
        examples: &["/quit"],
    },
];

pub fn command_docs() -> &'static [CommandDoc] {
    COMMAND_DOCS
}

pub fn find_command_doc(name: &str) -> Option<&'static CommandDoc> {
    let normalized = name.trim().trim_start_matches('/').to_ascii_lowercase();
    COMMAND_DOCS
        .iter()
        .find(|doc| doc.name.eq_ignore_ascii_case(&normalized))
}

pub fn help_overview() -> String {
    let mut out = String::from("Commands (/help <command> for usage and examples):\n");
    for doc in COMMAND_DOCS {
        out.push_str(&format!("/{:<7} {}\n", doc.name, doc.summary));
    }
    out.trim_end().to_string()
}

pub fn help_topic(name: &str) -> Option<String> {
    let doc = find_command_doc(name)?;
    let mut out = format!("/{} — {}\nUsage: {}\nExamples:", doc.name, doc.summary, doc.usage);
    for example in doc.examples {
        out.push_str(&format!("\n  {example}"));
    }
    Some(out)
}

const SUBCOMMAND_COMPLETIONS: &[&str] = &[
    "ocr on",
    "ocr off",
    "ocr list",
    "ocr use",
    "ocr page",
    "meta copy",
    "meta gps",
    "meta diff",
    "meta discard",
    "meta undo",
    "meta apply",
    "meta apply --dry-run",
    "meta set",
    "meta tag add",
    "meta tag remove",
    "meta unset",
    "meta writeback",
    "meta writeback confirm",
    "meta writeback cancel",
    "meta restore",
    "meta restore confirm",
    "meta restore cancel",
    "meta sidecar remove",
    "config path",
    "config show",
    "config init",
];

/// Generate Tab-completion candidates for the current input. Command names
/// complete without a space; subcommands complete after `command `.
pub fn completion_candidates(input: &str) -> Vec<String> {
    let trimmed = input.trim_start();
    if trimmed.is_empty() {
        return COMMAND_DOCS
            .iter()
            .map(|doc| doc.name.to_string())
            .collect();
    }
    let prefix = trimmed.to_ascii_lowercase();
    if !trimmed.chars().any(char::is_whitespace) {
        return COMMAND_DOCS
            .iter()
            .filter(|doc| doc.name.to_ascii_lowercase().starts_with(&prefix))
            .map(|doc| doc.name.to_string())
            .collect();
    }

    let mut candidates: Vec<String> = SUBCOMMAND_COMPLETIONS
        .iter()
        .filter(|line| line.to_ascii_lowercase().starts_with(&prefix))
        .map(|line| (*line).to_string())
        .collect();
    for doc in COMMAND_DOCS {
        let line = format!("help {}", doc.name);
        if line.starts_with(&prefix) {
            candidates.push(line);
        }
    }
    candidates
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicU64;

    static TEST_ID: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let id = TEST_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "peji-command-bar-test-{}-{id}-{label}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn history_dedups_consecutive_and_caps_at_limit() {
        let mut history = CommandHistory::new();
        assert!(!history.record("  "));
        assert!(history.record("zoom 2"));
        assert!(!history.record("zoom 2"));
        assert!(!history.record("  zoom 2  "));
        assert!(history.record("fit"));
        assert!(history.record("zoom 2"));
        assert_eq!(history.len(), 3);
        assert_eq!(history.entries(), &["zoom 2", "fit", "zoom 2"]);

        for index in 0..(HISTORY_LIMIT + 20) {
            history.record(format!("cmd {index}"));
        }
        assert_eq!(history.len(), HISTORY_LIMIT);
        assert_eq!(history.entries().last().map(String::as_str), Some("cmd 519"));
        assert_eq!(history.entries().first().map(String::as_str), Some("cmd 20"));
    }

    #[test]
    fn history_persists_across_sessions_and_handles_missing_file() {
        let dir = TempDir::new("history");
        let path = dir.path.join("config").join("history");
        let missing = CommandHistory::load_from(&path).expect("missing history is empty");
        assert!(missing.is_empty());

        let mut history = CommandHistory::new();
        history.record("zoom 2");
        history.record("next");
        history.record("next");
        history.save_to(&path).expect("save history");
        assert!(path.is_file());

        let loaded = CommandHistory::load_from(&path).expect("load history");
        assert_eq!(loaded.entries(), &["zoom 2", "next"]);

        let text = std::fs::read_to_string(&path).expect("read history");
        assert_eq!(text, "zoom 2\nnext\n");
    }

    #[test]
    fn history_limit_is_configurable_and_trims_existing_entries() {
        let mut history = CommandHistory::new();
        for index in 0..8 {
            history.record(format!("cmd {index}"));
        }
        history.set_limit(3);
        assert_eq!(history.limit(), 3);
        assert_eq!(history.entries(), &["cmd 5", "cmd 6", "cmd 7"]);
        history.record("cmd 8");
        assert_eq!(history.entries(), &["cmd 6", "cmd 7", "cmd 8"]);
        history.set_limit(0);
        assert_eq!(history.limit(), 1);
        assert_eq!(history.entries(), &["cmd 8"]);
    }

    #[test]
    fn history_navigator_does_not_autofill_and_restores_draft() {
        let mut history = CommandHistory::new();
        history.record("one");
        history.record("two");
        let mut nav = HistoryNavigator::default();
        assert!(!nav.is_browsing());
        assert_eq!(nav.previous(&history, "draft"), Some("two".to_string()));
        assert_eq!(nav.previous(&history, "ignored"), Some("one".to_string()));
        assert_eq!(nav.previous(&history, "ignored"), None);
        assert_eq!(nav.next(&history), Some("two".to_string()));
        assert_eq!(nav.next(&history), Some("draft".to_string()));
        assert!(!nav.is_browsing());

        let empty = CommandHistory::new();
        let mut nav = HistoryNavigator::default();
        assert_eq!(nav.previous(&empty, "draft"), None);
    }

    #[test]
    fn editor_supports_terminal_editing_keys() {
        let mut editor = CommandLineEditor::new();
        editor.set_text("hello world");
        assert_eq!(editor.cursor(), 11);

        editor.home();
        assert_eq!(editor.cursor(), 0);
        editor.insert("> ");
        assert_eq!(editor.text(), "> hello world");
        editor.end();
        editor.backspace();
        assert_eq!(editor.text(), "> hello worl");
        editor.move_left();
        editor.insert("X");
        assert_eq!(editor.text(), "> hello worXl");

        editor.home();
        editor.move_right();
        editor.delete_forward();
        assert_eq!(editor.text(), ">hello worXl");

        editor.set_text("abc def ghi");
        editor.end();
        editor.delete_word_before();
        assert_eq!(editor.text(), "abc def ");
        editor.delete_word_before();
        assert_eq!(editor.text(), "abc ");

        editor.set_text("abc def");
        editor.home();
        for _ in 0..4 {
            editor.move_right();
        }
        editor.kill_to_end();
        assert_eq!(editor.text(), "abc ");
        assert_eq!(editor.cursor(), 4);

        editor.set_text("abc def");
        editor.end();
        editor.kill_to_start();
        assert_eq!(editor.text(), "");
        assert_eq!(editor.cursor(), 0);

        editor.set_text("abc");
        editor.move_left();
        editor.kill_to_start();
        assert_eq!(editor.text(), "c");
        assert_eq!(editor.cursor(), 0);
    }

    #[test]
    fn completion_generates_command_and_subcommand_candidates() {
        let all = completion_candidates("");
        for expected in [
            "zoom", "fit", "next", "prev", "rot", "quit", "page", "copy", "ocr", "meta",
            "config", "reload", "help", "settings", "open", "goto",
        ] {
            assert!(
                all.iter().any(|candidate| candidate == expected),
                "missing top-level completion {expected}"
            );
        }
        assert_eq!(completion_candidates("z"), vec!["zoom"]);
        assert_eq!(completion_candidates("oc"), vec!["ocr"]);
        assert_eq!(completion_candidates("got"), vec!["goto"]);

        let ocr = completion_candidates("ocr ");
        for expected in ["ocr on", "ocr off", "ocr list", "ocr use", "ocr page"] {
            assert!(ocr.contains(&expected.to_string()), "ocr candidates: {ocr:?}");
        }
        assert_eq!(
            completion_candidates("ocr o"),
            vec!["ocr on".to_string(), "ocr off".to_string()]
        );

        let meta = completion_candidates("meta ");
        for expected in [
            "meta set",
            "meta tag add",
            "meta tag remove",
            "meta apply",
            "meta writeback",
            "meta sidecar remove",
        ] {
            assert!(meta.contains(&expected.to_string()), "meta candidates: {meta:?}");
        }
        let meta_tag = completion_candidates("meta tag ");
        assert_eq!(
            meta_tag,
            vec![
                "meta tag add".to_string(),
                "meta tag remove".to_string()
            ]
        );
        assert_eq!(
            completion_candidates("config "),
            vec![
                "config path".to_string(),
                "config show".to_string(),
                "config init".to_string()
            ]
        );
        assert!(completion_candidates("zoom ").is_empty());
        assert!(completion_candidates("open /tmp/").is_empty());
    }

    #[test]
    fn completion_session_cycles_candidates() {
        let mut session = CompletionSession::new(vec!["a".to_string(), "b".to_string()])
            .expect("session");
        assert_eq!(session.current(), Some("a"));
        assert_eq!(session.select_next(), Some("b"));
        assert_eq!(session.select_next(), Some("a"));
        assert_eq!(session.select_previous(), Some("b"));
        assert!(CompletionSession::new(Vec::new()).is_none());
    }

    #[test]
    fn help_documents_every_command_with_summary_usage_and_example() {
        for expected in [
            "next", "prev", "zoom", "page", "fit", "rot", "copy", "ocr", "meta", "config",
            "reload", "help", "settings", "open", "goto", "quit",
        ] {
            let doc = find_command_doc(expected).unwrap_or_else(|| panic!("missing {expected}"));
            assert!(!doc.summary.trim().is_empty(), "empty summary for {expected}");
            assert!(!doc.usage.trim().is_empty(), "empty usage for {expected}");
            assert!(
                !doc.examples.is_empty(),
                "missing example for {expected}"
            );
            let topic = help_topic(expected).expect("topic help");
            assert!(topic.contains(doc.usage), "topic usage for {expected}");
            assert!(topic.contains(doc.examples[0]), "topic example for {expected}");
        }
        let overview = help_overview();
        for doc in COMMAND_DOCS {
            assert!(overview.contains(doc.name), "overview missing {}", doc.name);
            assert!(
                overview.contains(doc.summary),
                "overview missing summary for {}",
                doc.name
            );
        }
        assert!(help_topic("/zoom").is_some_and(|text| text.contains("/zoom 2")));
        assert_eq!(help_topic("nope"), None);
    }
}
