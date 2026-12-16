use std::process::{Command, Stdio};

use super::{Focus, Launcher, Target};
use crate::ui::Ui;

/// Runs `<ide> <ide_open_args…> <worktree>` detached.
#[derive(Debug, Default)]
pub struct Editor;

impl Launcher for Editor {
    fn open(&self, t: &Target, _: Focus, ui: &dyn Ui) -> bool {
        open_with(&t.config.ide, &t.config.ide_open_args, t.worktree, ui)
    }
}

pub fn open_with(ide: &str, args: &[String], worktree: &std::path::Path, ui: &dyn Ui) -> bool {
    if ide.is_empty() {
        return false;
    }
    match Command::new(ide)
        .args(args)
        .arg(worktree)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(mut child) => {
            std::thread::spawn(move || child.wait());
            ui.ok(&format!("✓ Opened {ide}"));
            true
        }
        Err(e) => {
            ui.warn(&format!("⚠ Could not open \"{ide}\": {e}"));
            false
        }
    }
}
