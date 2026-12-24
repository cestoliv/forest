//! The watch loop without a TUI: polls the queue and lists prune candidates, logging
//! to stderr and the log file. It never prompts and never removes a worktree.

use std::io::Write;
use std::time::Duration;

use anyhow::Result;
use tokio::time::{MissedTickBehavior, interval};

use crate::config::Config;
use crate::dispatch::{self, Ctx, Lock};
use crate::ui::{HeadlessUi, Level};
use crate::{forge, prune, repo, todoist, usage};

fn stamped(msg: &str) -> String {
    format!(
        "{} {msg}",
        jiff::ZonedDateTime::now().strftime("%Y-%m-%d %H:%M:%S")
    )
}

/// One timestamped line to stderr and to the log file.
pub fn log(msg: &str) {
    let line = stamped(msg);
    eprintln!("{line}");
    append(&line);
}

/// One timestamped line to the log file only: the TUI owns the screen.
pub fn log_file(msg: &str) {
    for l in msg.lines().filter(|l| !l.trim().is_empty()) {
        append(&stamped(l));
    }
}

fn append(line: &str) {
    // The unit tests run with the developer's HOME.
    if cfg!(test) {
        return;
    }
    if let Ok(path) = crate::log_path() {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(f, "{line}");
        }
    }
}

fn headless_ui() -> HeadlessUi<impl Fn(Level, &str) + Send + Sync> {
    HeadlessUi {
        sink: |_: Level, m: &str| log(m),
    }
}

/// One queue poll with a fresh config, so an edit applies on the next tick.
pub fn poll_once() {
    let result = (|| -> Result<()> {
        let config = Config::load()?;
        let Some(t) = config.todoist.as_ref() else {
            log("Todoist is not configured, the queue is off.");
            return Ok(());
        };
        let api = todoist::Client::from_config(t)?;
        let spawn = |j: &dispatch::Job| dispatch::spawn_agent(&config, j);
        let ctx = Ctx {
            api: &api,
            config: &config,
            todoist: t,
            spawn: &spawn,
            log: &log,
        };
        let _held = dispatch::Lock::dispatch(ctx.log)?;
        dispatch::tick(&ctx, &jiff::ZonedDateTime::now(), &usage::fetch)?;
        Ok(())
    })();
    if let Err(e) = result {
        log(&format!("Tick error: {e:#}"));
    }
}

/// Logs each worktree prune would offer. Removing one stays a human decision.
pub fn prune_scan_once() {
    let config = match Config::load() {
        Ok(c) => c,
        Err(e) => return log(&format!("Prune check error: {e:#}")),
    };
    let items = repo::all_worktrees(&config);
    let cands = prune::candidates(&items);
    let ui = headless_ui();
    prune::fetch_repos(&cands, &config, &ui);
    let mut n = 0;
    prune::scan(&cands, &config, &forge::default_runner, |wt, m| {
        n += 1;
        log(&format!(
            "Prune candidate: {} ({:?}). Run `wt prune {}`.",
            wt.display_name(),
            m.reason,
            wt.branch_name()
        ));
        true
    });
    if n == 0 {
        log("No worktree to prune.");
    }
}

pub async fn headless(dispatch_on: bool, prune_on: bool) -> Result<()> {
    let _lock = Lock::acquire(&crate::config::state_dir()?.join("watch.lock"))?;
    let w = Config::load()?.watch;
    let every = |d: Duration| {
        let mut i = interval(d.max(Duration::from_secs(10)));
        i.set_missed_tick_behavior(MissedTickBehavior::Skip);
        i
    };
    let (mut poll, mut scan) = (every(w.poll_every), every(w.prune_every));
    log(&format!(
        "Watching: queue every {}, prune check every {}. Ctrl-C to stop.",
        jiff::SignedDuration::try_from(w.poll_every)
            .map(|d| format!("{d:#}"))
            .unwrap_or_default(),
        jiff::SignedDuration::try_from(w.prune_every)
            .map(|d| format!("{d:#}"))
            .unwrap_or_default(),
    ));
    // One future for the whole loop: a Ctrl-C during a poll is then not lost.
    let stop = tokio::signal::ctrl_c();
    tokio::pin!(stop);
    loop {
        tokio::select! {
            _ = &mut stop => break,
            _ = poll.tick(), if dispatch_on => {
                tokio::task::spawn_blocking(poll_once).await?;
            }
            // A scan only reads, so Ctrl-C drops it. A poll can be mid-start, so it finishes.
            _ = scan.tick(), if prune_on => tokio::select! {
                _ = &mut stop => break,
                r = tokio::task::spawn_blocking(prune_scan_once) => r?,
            },
        }
    }
    log("Stopped.");
    Ok(())
}
