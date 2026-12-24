//! How a flow talks to whoever runs it: the CLI terminal, the TUI, or nobody (headless).

use std::io::{IsTerminal, Write};
use std::sync::Mutex;

use anstyle::{AnsiColor, Style};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Dim,
    Ok,
    Warn,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Yes,
    No,
    /// Ctrl-C or Esc: the whole operation stops, not only this step.
    Cancel,
}

pub trait Ui: Send + Sync {
    fn report(&self, level: Level, msg: &str);

    /// Whether a human can answer a prompt. Every prompt site checks this first.
    fn interactive(&self) -> bool;

    fn confirm(&self, msg: &str, default: bool) -> Answer;

    /// `-y`: every confirm answers yes. Prompts that discard work check it and refuse.
    fn assumes_yes(&self) -> bool {
        false
    }

    /// Index of the chosen option, or `None` on cancel.
    fn select(&self, msg: &str, options: &[String], default: usize) -> Option<usize>;

    /// `None` on cancel.
    fn input(&self, msg: &str, initial: &str) -> Option<String>;

    /// Runs a setup or teardown command. The CLI attaches the terminal, others capture
    /// the output into report lines. Returns the exit code.
    fn run_shell(&self, command: &str, cwd: &std::path::Path) -> Option<i32> {
        crate::exec::run_shell_lines(command, cwd, &|l| self.report(Level::Dim, l)).unwrap_or_else(
            |e| {
                self.error(&format!("✗ Could not run {command}: {e}"));
                None
            },
        )
    }

    /// What a removal does right now. Only a live view shows it.
    fn step(&self, _msg: &str) {}

    /// A titled block shown above the next prompt, such as the prune card.
    fn note(&self, title: &str, body: &str) {
        self.report(Level::Info, &format!("{title}\n{body}"));
    }

    fn info(&self, msg: &str) {
        self.report(Level::Info, msg);
    }
    fn dim(&self, msg: &str) {
        self.report(Level::Dim, msg);
    }
    fn ok(&self, msg: &str) {
        self.report(Level::Ok, msg);
    }
    fn warn(&self, msg: &str) {
        self.report(Level::Warn, msg);
    }
    fn error(&self, msg: &str) {
        self.report(Level::Error, msg);
    }
}

pub fn style(level: Level) -> Style {
    match level {
        Level::Info => Style::new(),
        Level::Dim => Style::new().dimmed(),
        Level::Ok => AnsiColor::Green.on_default(),
        Level::Warn => AnsiColor::Yellow.on_default(),
        Level::Error => AnsiColor::Red.on_default(),
    }
}

/// Messages on stderr, prompts through dialoguer. `assume_yes` answers every confirm.
#[derive(Debug, Default)]
pub struct CliUi {
    pub assume_yes: bool,
}

impl Ui for CliUi {
    fn report(&self, level: Level, msg: &str) {
        let s = style(level);
        let _ = writeln!(anstream::stderr(), "{s}{msg}{s:#}");
    }

    fn interactive(&self) -> bool {
        std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
    }

    fn assumes_yes(&self) -> bool {
        self.assume_yes
    }

    fn confirm(&self, msg: &str, default: bool) -> Answer {
        if self.assume_yes {
            return Answer::Yes;
        }
        if !self.interactive() {
            return Answer::Cancel;
        }
        match dialoguer::Confirm::new()
            .with_prompt(msg)
            .default(default)
            .interact_opt()
        {
            Ok(Some(true)) => Answer::Yes,
            Ok(Some(false)) => Answer::No,
            _ => Answer::Cancel,
        }
    }

    fn select(&self, msg: &str, options: &[String], default: usize) -> Option<usize> {
        if !self.interactive() {
            return None;
        }
        dialoguer::FuzzySelect::new()
            .with_prompt(msg)
            .items(options)
            .default(default)
            .interact_opt()
            .ok()
            .flatten()
    }

    fn input(&self, msg: &str, initial: &str) -> Option<String> {
        if !self.interactive() {
            return None;
        }
        dialoguer::Input::<String>::new()
            .with_prompt(msg)
            .with_initial_text(initial)
            .interact_text()
            .ok()
    }

    fn run_shell(&self, command: &str, cwd: &std::path::Path) -> Option<i32> {
        crate::exec::run_shell_inherit(command, cwd)
    }

    fn note(&self, title: &str, body: &str) {
        let bold = Style::new().bold();
        let _ = writeln!(anstream::stderr(), "\n{bold}{title}{bold:#}");
        for line in body.lines() {
            let _ = writeln!(anstream::stderr(), "  {line}");
        }
    }
}

/// No human: every prompt is unanswered. Lines go to the given sink.
pub struct HeadlessUi<F: Fn(Level, &str) + Send + Sync> {
    pub sink: F,
}

impl<F: Fn(Level, &str) + Send + Sync> Ui for HeadlessUi<F> {
    fn report(&self, level: Level, msg: &str) {
        (self.sink)(level, msg);
    }
    fn interactive(&self) -> bool {
        false
    }
    fn confirm(&self, _: &str, _: bool) -> Answer {
        Answer::Cancel
    }
    fn select(&self, _: &str, _: &[String], _: usize) -> Option<usize> {
        None
    }
    fn input(&self, _: &str, _: &str) -> Option<String> {
        None
    }
}

/// Collects lines and replays scripted answers. For tests and for `runAgent`-style callers
/// that need the output as text.
#[derive(Debug, Default)]
pub struct RecordingUi {
    pub lines: Mutex<Vec<(Level, String)>>,
    pub answers: Mutex<Vec<Answer>>,
    pub interactive: bool,
}

impl RecordingUi {
    pub fn with_answers(answers: Vec<Answer>) -> Self {
        Self {
            lines: Mutex::default(),
            answers: Mutex::new(answers.into_iter().rev().collect()),
            interactive: true,
        }
    }

    pub fn text(&self) -> String {
        self.lines
            .lock()
            .map(|l| {
                l.iter()
                    .map(|(_, s)| s.as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default()
    }
}

impl Ui for RecordingUi {
    fn report(&self, level: Level, msg: &str) {
        if let Ok(mut l) = self.lines.lock() {
            l.push((level, msg.to_string()));
        }
    }
    fn interactive(&self) -> bool {
        self.interactive
    }
    fn confirm(&self, msg: &str, _: bool) -> Answer {
        self.report(Level::Info, &format!("? {msg}"));
        self.answers
            .lock()
            .ok()
            .and_then(|mut a| a.pop())
            .unwrap_or(Answer::Cancel)
    }
    fn select(&self, msg: &str, _: &[String], default: usize) -> Option<usize> {
        self.report(Level::Info, &format!("? {msg}"));
        match self.answers.lock().ok().and_then(|mut a| a.pop()) {
            Some(Answer::Yes) => Some(default),
            _ => None,
        }
    }
    fn input(&self, msg: &str, initial: &str) -> Option<String> {
        self.report(Level::Info, &format!("? {msg}"));
        Some(initial.to_string())
    }
}
