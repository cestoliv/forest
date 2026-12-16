//! `wt update` through the installer's receipt, and a once-a-day notice. Nothing
//! installs on its own: the notice only says to run `wt update`.

use std::io::IsTerminal;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use axoupdater::AxoUpdater;

use crate::ui::Ui;

/// dist names the receipt after the package, not the binary.
const APP: &str = "forest";
const INSTALL: &str = "curl -LsSf https://github.com/cestoliv/forest/releases/latest/download/forest-installer.sh | sh";
const DAY: Duration = Duration::from_secs(24 * 3600);

fn stamp_path() -> Result<PathBuf> {
    Ok(crate::config::state_dir()?.join("update-check"))
}

fn updater() -> Result<AxoUpdater> {
    let mut u = AxoUpdater::new_for(APP);
    u.load_receipt().with_context(|| {
        format!(
            "wt has no install receipt, so it cannot update itself. Reinstall it with:\n  {INSTALL}"
        )
    })?;
    Ok(u)
}

/// Whether `a` is a newer dotted version than `b`.
pub fn newer(a: &str, b: &str) -> bool {
    let parse = |v: &str| -> Vec<u64> {
        v.trim_start_matches('v')
            .split(['.', '-'])
            .map_while(|p| p.parse().ok())
            .collect()
    };
    parse(a) > parse(b)
}

/// The latest version when it is newer than this build. Writes the daily stamp.
pub async fn check(ui: &dyn Ui) -> Result<Option<String>> {
    let mut u = updater()?;
    let latest = if u.is_update_needed().await? {
        u.query_new_version().await?.map(ToString::to_string)
    } else {
        None
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let _ = std::fs::create_dir_all(crate::config::state_dir()?);
    std::fs::write(
        stamp_path()?,
        format!("{now}\n{}\n", latest.as_deref().unwrap_or_default()),
    )?;
    match &latest {
        Some(v) => ui.info(&format!(
            "wt {v} is out (you have {}). Run `wt update`.",
            env!("CARGO_PKG_VERSION")
        )),
        None => ui.ok(&format!(
            "✓ wt {} is up to date.",
            env!("CARGO_PKG_VERSION")
        )),
    }
    Ok(latest)
}

pub async fn run(ui: &dyn Ui) -> Result<()> {
    let mut u = updater()?;
    if !u.check_receipt_is_for_this_executable().unwrap_or(false) {
        ui.warn("⚠ This wt is not the one the installer put in place, so the update goes to the installed copy.");
    }
    match u.run().await? {
        Some(r) => {
            let old = r.old_version.map(|v| v.to_string()).unwrap_or_default();
            ui.ok(&format!("✓ Updated wt {old} → {}", r.new_version));
            let _ = std::fs::remove_file(stamp_path()?);
        }
        None => ui.ok(&format!(
            "✓ wt {} is up to date.",
            env!("CARGO_PKG_VERSION")
        )),
    }
    Ok(())
}

fn enabled() -> bool {
    std::env::var_os("WT_NO_UPDATE_CHECK").is_none()
        && std::env::var_os("CI").is_none()
        && std::io::stderr().is_terminal()
}

/// The notice from the last check, and a background `wt update --check` once a day.
pub fn daily_notice() -> Option<String> {
    if !enabled() {
        return None;
    }
    let text = stamp_path()
        .ok()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default();
    let mut lines = text.lines();
    let checked: u64 = lines.next().and_then(|l| l.parse().ok()).unwrap_or(0);
    let latest = lines.next().unwrap_or_default().trim().to_string();
    let age = SystemTime::now()
        .duration_since(UNIX_EPOCH + Duration::from_secs(checked))
        .unwrap_or_default();
    if age >= DAY
        && let Ok(exe) = std::env::current_exe()
    {
        let _ = std::process::Command::new(exe)
            .args(["update", "--check"])
            .env("WT_NO_UPDATE_CHECK", "1")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
    newer(&latest, env!("CARGO_PKG_VERSION"))
        .then(|| format!("wt {latest} is out. Run `wt update`."))
}

#[cfg(test)]
mod tests {
    use super::newer;

    #[test]
    fn versions() {
        assert!(newer("1.0.1", "1.0.0"));
        assert!(newer("v1.10.0", "1.9.9"));
        assert!(!newer("1.0.0", "1.0.0"));
        assert!(!newer("", "1.0.0"));
        assert!(!newer("0.9.0", "1.0.0"));
    }
}
