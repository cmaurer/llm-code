//! The terminal: streamed text, diffs and questions.

use std::io::{IsTerminal, Write};

use rustyline::error::ReadlineError;
use rustyline::history::DefaultHistory;
use rustyline::{CompletionType, Config, Editor};
use similar::TextDiff;

use crate::agent::{Approval, Ui};
use crate::args::Permissions;
use crate::complete::Completion;
use crate::text::{clean, safe, visible};
use crate::tools::Pending;

const DIM: &str = "2";
const RED: &str = "31";
const GREEN: &str = "32";
const YELLOW: &str = "33";
const BOLD: &str = "1";
const MAX_RESULT_LINES: usize = 12;

pub enum Input {
    Line(String),
    /// Ctrl-C
    Cancel,
    /// Ctrl-D
    Exit,
}

pub struct Terminal {
    /// `None` when running a single task, where nobody is asked anything.
    editor: Option<Editor<Completion, DefaultHistory>>,
    permissions: Permissions,
    /// Keep the model's text off stdout, which then only gets the JSON result.
    pub quiet: bool,
    color: bool,
    /// The temporary status line on screen, empty if none.
    status: &'static str,
    line_open: bool,
}

impl Terminal {
    pub fn interactive(permissions: Permissions, completion: Completion) -> Result<Self, String> {
        let config = Config::builder().completion_type(CompletionType::List).build();
        let mut editor = Editor::with_config(config).map_err(|e| format!("Could not set up the terminal: {e}"))?;
        editor.set_helper(Some(completion));
        Ok(Self { editor: Some(editor), ..Self::single_task(permissions) })
    }

    pub fn single_task(permissions: Permissions) -> Self {
        let color = std::env::var_os("NO_COLOR").is_none() && std::io::stderr().is_terminal();
        Self { editor: None, permissions, quiet: false, color, status: "", line_open: false }
    }

    pub fn input(&mut self, prompt: &str) -> Input {
        let Some(editor) = &mut self.editor else { return Input::Exit };
        match editor.readline(prompt) {
            Ok(line) => Input::Line(line),
            Err(ReadlineError::Interrupted) => Input::Cancel,
            Err(_) => Input::Exit,
        }
    }

    pub fn remember(&mut self, line: &str) {
        if let Some(editor) = &mut self.editor {
            let _ = editor.add_history_entry(line);
        }
    }

    pub fn say(&mut self, text: &str) {
        self.line(BOLD, text);
    }

    /// The full output of a command the user ran.
    pub fn output(&mut self, text: &str) {
        self.line(DIM, clean(text).trim_end());
    }

    /// Shows at most `max` lines of a diff in color.
    pub fn diff(&mut self, text: &str, max: usize) {
        for line in text.lines().take(max) {
            let style = match line.as_bytes().first() {
                Some(b'+') => GREEN,
                Some(b'-') => RED,
                Some(b'd') => BOLD,
                _ => DIM,
            };
            self.line(style, &format!("  {}", visible(line)));
        }
        let left = text.lines().count().saturating_sub(max);
        if left > 0 {
            self.notice(&format!("{left} more lines. Use !git diff to see everything."));
        }
    }

    fn paint(&self, style: &str, text: &str) -> String {
        if self.color { format!("\x1b[{style}m{text}\x1b[0m") } else { text.to_string() }
    }

    /// Everything but the model's answer goes to stderr, so `-p` output can be piped.
    fn line(&mut self, style: &str, text: &str) {
        self.end_text();
        eprintln!("{}", self.paint(style, text));
    }

    fn show_status(&mut self, text: &'static str) {
        if self.color && !self.line_open && self.status != text {
            eprint!("\r\x1b[K{}", self.paint(DIM, text));
            self.status = text;
        }
    }

    fn clear_status(&mut self) {
        if !std::mem::take(&mut self.status).is_empty() {
            eprint!("\r\x1b[K");
        }
    }
}

impl Ui for Terminal {
    fn waiting(&mut self) {
        self.show_status("working...");
    }

    fn thinking(&mut self) {
        self.show_status("thinking...");
    }

    fn text(&mut self, text: &str) {
        self.clear_status();
        // Skip blank lines before the answer starts.
        let text = if self.line_open { text } else { text.trim_start() };
        if !text.is_empty() {
            if self.quiet {
                return;
            }
            print!("{}", safe(text));
            let _ = std::io::stdout().flush();
            self.line_open = true;
        }
    }

    fn end_text(&mut self) {
        self.clear_status();
        if std::mem::take(&mut self.line_open) {
            println!();
        }
    }

    fn tool(&mut self, summary: &str) {
        let summary = clean(summary);
        let lines: Vec<&str> = summary.lines().collect();
        let hidden = lines.len().saturating_sub(MAX_RESULT_LINES);
        if hidden > 0 {
            self.line(DIM, &format!("  ({hidden} earlier lines not shown)"));
        }
        for line in &lines[hidden..] {
            self.line(DIM, &format!("  {line}"));
        }
    }

    fn notice(&mut self, text: &str) {
        self.line(YELLOW, &visible(text));
    }

    fn preview(&mut self, change: &Pending) {
        match change {
            Pending::Run { command } => self.line(BOLD, &format!("\n  run: {}", visible(command))),
            Pending::Write { shown, before, after, .. } => {
                let verb = if before.is_some() { "edit" } else { "create" };
                self.line(BOLD, &format!("\n  {verb} {}", visible(shown)));
                let diff = TextDiff::from_lines(before.as_deref().unwrap_or(""), after.as_str());
                self.diff(&diff.unified_diff().context_radius(3).to_string(), usize::MAX);
            }
        }
    }

    fn approve(&mut self, change: &Pending) -> Approval {
        match (self.permissions, change) {
            (Permissions::All, _) | (Permissions::Edits, Pending::Write { .. }) => return Approval::Yes,
            _ => {}
        }
        if self.editor.is_none() {
            self.notice(match change {
                Pending::Write { .. } => "  Refused: running a single task without --yes or acceptEdits.",
                Pending::Run { .. } => "  Refused: running a single task without --yes.",
            });
            return Approval::No;
        }
        let (question, always) = match change {
            Pending::Write { .. } => ("Apply?", "all edits"),
            Pending::Run { .. } => ("Run?", "this command"),
        };
        loop {
            match self.input(&format!("  {question} [y]es  [n]o  [a]lways allow {always} until exit: ")) {
                Input::Line(l) => match l.trim().to_lowercase().as_str() {
                    "y" | "yes" => return Approval::Yes,
                    "n" | "no" => return Approval::No,
                    "a" | "always" => return Approval::Always,
                    _ => {}
                },
                Input::Cancel | Input::Exit => return Approval::Stop,
            }
        }
    }

    fn ask_continue(&mut self, question: &str) -> bool {
        self.notice(question);
        match self.input("  [y]es  [n]o: ") {
            Input::Line(l) => matches!(l.trim().to_lowercase().as_str(), "y" | "yes"),
            _ => false,
        }
    }
}
