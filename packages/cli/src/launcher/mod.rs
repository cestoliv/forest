//! Where a worktree opens and where its agent starts. `ide` in the config picks one.
//! To add an IDE or a tool, add a file here and a match arm in `for_ide`.

pub mod editor;
pub mod orca;
pub mod zed;

use std::path::Path;

use crate::config::RepoConfig;
use crate::ui::Ui;

#[derive(Debug, Clone, Copy)]
pub struct Target<'a> {
    pub repo_root: &'a Path,
    pub worktree: &'a Path,
    pub branch: &'a str,
    pub config: &'a RepoConfig,
}

#[derive(Debug, Clone, Copy)]
pub struct AgentRequest<'a> {
    pub prompt: &'a str,
    /// Claude Code permission mode, already validated.
    pub mode: &'a str,
    /// Empty: no `--model`.
    pub model: &'a str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    /// Reveal the new terminal or chat: an interactive run.
    Reveal,
    /// Leave focus alone: the dispatcher, so a batch does not steal focus.
    Keep,
}

pub trait Launcher {
    /// Opens the worktree. True when it opened.
    fn open(&self, t: &Target, focus: Focus, ui: &dyn Ui) -> bool;

    /// Opens the worktree and starts the agent. True only when the agent started.
    fn start_agent(&self, t: &Target, req: &AgentRequest, focus: Focus, ui: &dyn Ui) -> bool {
        let _ = req;
        ui.warn(&format!(
            "⚠ Agent auto-start needs Zed or Orca (ide is \"{}\"). Opening without starting the agent.",
            t.config.ide
        ));
        self.open(t, focus, ui);
        false
    }
}

pub fn for_ide(ide: &str) -> Box<dyn Launcher> {
    match ide {
        "orca" => Box::new(orca::Orca::default()),
        "zed" => Box::new(zed::Zed::default()),
        _ => Box::new(editor::Editor),
    }
}
