//! The sizes the user gave to the panes, and the state file that keeps them.

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// A border the user can move.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Split {
    /// Between the left and the right panes.
    Columns,
    /// Between Worktrees and Queue.
    Left,
    /// Between Prune and Log.
    Right,
    /// Between the prune list and the prune log.
    PruneLog,
    /// Between the prune list and its details.
    Details,
}

const KEYS: [&str; 5] = ["columns", "left", "right", "prune_log", "details"];
/// Shares are in thousandths, so a share gives back the exact cell it was made from.
const WHOLE: u32 = 1000;

/// The share of the first side of each split. `None` is the default size.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Sizes([Option<u16>; KEYS.len()]);

impl Sizes {
    /// The cells of the first side, out of `total`.
    pub fn cells(&self, s: Split, total: u16) -> Option<u16> {
        let share = u32::from(self.0[s as usize]?);
        u16::try_from((share * u32::from(total) + WHOLE / 2) / WHOLE).ok()
    }

    pub fn set(&mut self, s: Split, cells: u16, total: u16) {
        let total = u32::from(total.max(1));
        let share = (u32::from(cells) * WHOLE + total / 2) / total;
        self.0[s as usize] = u16::try_from(share.clamp(1, WHOLE - 1)).ok();
    }

    /// A value that is missing or not a share is the default size.
    fn parse(text: &str) -> Self {
        let table: toml::Table = text.parse().unwrap_or_default();
        Self(KEYS.map(|k| {
            let share = u16::try_from(table.get(k)?.as_integer()?).ok()?;
            (1..1000).contains(&share).then_some(share)
        }))
    }

    pub fn load(path: &Path) -> Self {
        Self::parse(&std::fs::read_to_string(path).unwrap_or_default())
    }

    /// Replaces the file in one step, so another `wt` never reads half of it.
    pub fn save(&self, path: &Path) -> Result<()> {
        let write = || -> Result<()> {
            let dir = path.parent().context("no parent directory")?;
            std::fs::create_dir_all(dir)?;
            let mut f = tempfile::NamedTempFile::new_in(dir)?;
            writeln!(f, "# Pane sizes of the wt screen, in thousandths.")?;
            for (k, share) in KEYS.iter().zip(self.0) {
                if let Some(share) = share {
                    writeln!(f, "{k} = {share}")?;
                }
            }
            f.persist(path)?;
            Ok(())
        };
        write().with_context(|| format!("writing {}", path.display()))
    }
}

pub fn path() -> Result<PathBuf> {
    Ok(crate::config::state_dir()?.join("panes.toml"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_share_gives_back_the_cell_it_was_made_from() {
        for total in 1..600 {
            for cells in 1..total {
                let mut s = Sizes::default();
                s.set(Split::Left, cells, total);
                assert_eq!(s.cells(Split::Left, total), Some(cells), "of {total}");
            }
        }
    }

    #[test]
    fn sizes_are_saved_and_loaded() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("new/panes.toml");
        assert_eq!(Sizes::load(&file), Sizes::default());
        let mut s = Sizes::default();
        s.set(Split::Columns, 30, 120);
        s.set(Split::Details, 50, 80);
        s.save(&file).unwrap();
        assert_eq!(Sizes::load(&file), s);
        Sizes::default().save(&file).unwrap();
        assert_eq!(Sizes::load(&file), Sizes::default());
    }

    #[test]
    fn an_invalid_value_is_the_default_and_the_others_stay() {
        let s = Sizes::parse(
            "columns = 0\nleft = -5\nright = \"big\"\nprune_log = 99999\ndetails = 300\nother = 1",
        );
        assert_eq!(s, Sizes([None, None, None, None, Some(300)]));
        assert_eq!(Sizes::parse("columns = 1000"), Sizes::default());
        assert_eq!(Sizes::parse("columns = = 3"), Sizes::default());
    }
}
