//! A log pane: its lines, and where the user scrolled to.

use ratatui::layout::Rect;

use super::layout::{clip, log_rows};
use crate::ui::Level;

/// `14:02:11 `.
pub const TIME_WIDTH: usize = 9;
const KEEP: usize = 5000;

/// Which prune a line belongs to. The id tells two long names apart once they are cut.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tag {
    pub id: u64,
    pub name: String,
}

impl Tag {
    pub fn label(&self) -> String {
        format!("#{} {}", self.id, clip(&self.name, 32))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogLine {
    pub at: String,
    pub level: Level,
    pub text: String,
    pub tag: Option<Tag>,
}

#[derive(Debug, Default)]
pub struct Log {
    pub lines: Vec<LogLine>,
    /// The first line shown. `None` follows the new lines.
    pub top: Option<usize>,
}

impl Log {
    pub fn push(&mut self, line: LogLine) {
        self.lines.push(line);
        // Trimmed in chunks: a drain moves every line that stays.
        if self.lines.len() > KEEP + KEEP / 10 {
            let cut = self.lines.len() - KEEP;
            self.lines.drain(..cut);
            self.top = self.top.map(|t| t.saturating_sub(cut));
        }
    }

    /// The first line shown, and how many of its first rows are cut to keep the last line
    /// at the bottom.
    pub fn first(&self, area: Rect) -> (usize, usize) {
        let (last, cut) = self.follow_from(area);
        match self.top {
            Some(t) if t <= last => (t, 0),
            _ => (last, cut),
        }
    }

    fn follow_from(&self, area: Rect) -> (usize, usize) {
        let h = usize::from(area.height);
        let mut rows = 0;
        for i in (0..self.lines.len()).rev() {
            rows += log_rows(self, i, area.width).len();
            if rows >= h {
                return (i, rows - h);
            }
        }
        (0, 0)
    }

    pub fn scroll(&mut self, by: isize, area: Rect) {
        let (last, cut) = self.follow_from(area);
        let (first, _) = self.first(area);
        // While it follows, the top line can be cut: going up shows that line whole first.
        let first = first + usize::from(by < 0 && self.top.is_none() && cut > 0);
        let to = first.saturating_add_signed(by);
        self.top = (to < last || (to == last && cut > 0 && by < 0)).then_some(to);
    }

    pub fn to_start(&mut self) {
        self.top = Some(0);
    }

    pub fn follow(&mut self) {
        self.top = None;
    }
}
