//! Finding merged or closed worktrees, and removing one safely.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError, mpsc};
use std::time::Duration;

use anyhow::{Result, bail};

use crate::config::{Config, tildify};
use crate::forge::{self, PullRequests};
use crate::git::{self, Worktree};
use crate::launcher::orca;
use crate::ui::{Answer, Ui};
use crate::{procs, template, todoist};

const CHECK_CONCURRENCY: usize = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    Patch,
    FastForward,
    PrMerged,
    PrClosed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    pub reason: Reason,
    pub base: String,
    pub ahead: Option<usize>,
    pub last_commit: Option<String>,
    pub dirty: Option<usize>,
    pub prs: Option<PullRequests>,
}

impl Match {
    pub fn merged_pr(&self) -> Option<&forge::PullRequest> {
        self.prs.as_ref().and_then(|p| p.merged_pr.as_ref())
    }
}

/// The worktrees prune may check: never the main one, never a detached HEAD.
pub fn candidates(items: &[Worktree]) -> Vec<&Worktree> {
    items
        .iter()
        .filter(|w| !w.is_main && w.branch.is_some())
        .collect()
}

/// The first signal that holds, in this order: patch merged, fast-forward merged
/// (no unique commits, clean, pushed), PR merged, PR closed. The offline signals come
/// first so the forge call short-circuits away. Every signal fails closed.
pub fn check(wt: &Worktree, config: &Config, run: &forge::Runner) -> Option<Match> {
    let base = config.effective(&wt.repo_root).base_branch;
    let (remote, base_local) = git::split_base_ref(&base);
    let branch = wt.branch.as_deref()?;
    if branch == base || branch == base_local {
        return None;
    }
    let repo = &wt.repo_root;
    let dirty = git::count_dirty_files(&wt.path);
    let pushed = git::has_remote_tracking_ref(repo, remote, branch);
    let fetch_prs = || {
        pushed
            .then(|| forge::fetch_pull_requests(repo, branch, base_local, remote, run))
            .flatten()
    };
    let mut prs = None;
    let reason = if git::is_branch_merged(repo, branch, &base) {
        Reason::Patch
    } else if dirty == Some(0) && pushed && git::has_no_unique_commits(repo, branch, &base) {
        Reason::FastForward
    } else {
        prs = fetch_prs();
        match &prs {
            Some(p) if p.merged => Reason::PrMerged,
            Some(p) if p.closed => Reason::PrClosed,
            _ => return None,
        }
    };
    if prs.is_none() {
        prs = fetch_prs();
    }
    Some(Match {
        reason,
        ahead: git::count_commits_ahead(repo, branch, &base),
        last_commit: git::last_commit_age(repo, branch),
        base,
        dirty,
        prs,
    })
}

/// One fetch per repo, all in parallel. A repo without the remote gets a warning.
pub fn fetch_repos(items: &[&Worktree], config: &Config, ui: &dyn Ui) {
    let repos: BTreeSet<&PathBuf> = items.iter().map(|w| &w.repo_root).collect();
    std::thread::scope(|s| {
        for repo in repos {
            s.spawn(move || {
                let base = config.effective(repo).base_branch;
                let (remote, _) = git::split_base_ref(&base);
                if !git::remote_exists(repo, remote) {
                    ui.warn(&format!(
                        "⚠ {} has no \"{remote}\" remote. Prune falls back to local git.",
                        git::basename(repo)
                    ));
                } else if let Err(e) = git::fetch(repo, remote) {
                    ui.warn(&format!("⚠ Fetch failed for {}: {e}", git::basename(repo)));
                }
            });
        }
    });
}

/// Checks `items` on a small pool and hands each match to `on_match` as soon as it is
/// known, so a prompt can show while the other checks run. `on_match` returns false
/// to stop: the checks still in flight finish, and nothing more is handed over.
pub fn scan(
    items: &[&Worktree],
    config: &Config,
    run: &forge::Runner,
    mut on_match: impl FnMut(&Worktree, Match) -> bool,
) {
    let next = AtomicUsize::new(0);
    let stop = AtomicBool::new(false);
    let (tx, rx) = mpsc::channel();
    std::thread::scope(|s| {
        for _ in 0..CHECK_CONCURRENCY.min(items.len()) {
            let tx = tx.clone();
            let (next, stop) = (&next, &stop);
            s.spawn(move || {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= items.len() || stop.load(Ordering::Relaxed) {
                        break;
                    }
                    if let Some(m) = check(items[i], config, run)
                        && tx.send((i, m)).is_err()
                    {
                        break;
                    }
                }
            });
        }
        drop(tx);
        for (i, m) in rx {
            if !on_match(items[i], m) {
                stop.store(true, Ordering::Relaxed);
                break;
            }
        }
    });
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Removed,
    Declined,
    Cancelled,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct DeleteOptions<'a> {
    /// Answer yes to every prompt.
    pub yes: bool,
    /// The first prompt defaults to No (an unflagged branch).
    pub default_no: bool,
    /// Shows the prune card instead of the short question.
    pub card: Option<&'a Match>,
    /// Leaves Orca alone: the caller stops it after the removal.
    pub keep_orca: bool,
}

/// The worktrees this process removes right now.
static ACTIVE: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

/// Marks a worktree as being removed until it drops.
struct Claim(PathBuf);

impl Claim {
    fn take(path: &Path) -> Option<Self> {
        ACTIVE
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(path.to_path_buf())
            .then(|| Self(path.to_path_buf()))
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        ACTIVE
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.0);
    }
}

/// Stops Orca, runs the teardown, offers to kill processes that run from the
/// worktree, then removes it. A force retry handles what git refuses.
pub fn delete(wt: &Worktree, config: &Config, opts: DeleteOptions, ui: &dyn Ui) -> Outcome {
    let name = wt.display_name();
    let Some(_claim) = Claim::take(&wt.path) else {
        ui.warn(&format!("{name} is already being removed."));
        return Outcome::Declined;
    };
    let cancelled = std::cell::Cell::new(false);
    let ask = |msg: &str, default: bool| -> bool {
        if opts.yes {
            return true;
        }
        match ui.confirm(msg, default) {
            Answer::Yes => true,
            Answer::No => false,
            Answer::Cancel => {
                cancelled.set(true);
                false
            }
        }
    };
    if let Some(m) = opts.card.filter(|_| !opts.yes) {
        ui.note(&name, &format_card(wt, m, jiff::Timestamp::now()));
    }
    let question = if opts.card.is_some() {
        "Remove this worktree?".to_string()
    } else {
        format!("Remove worktree {name}? This cannot be undone.")
    };
    if !ask(&question, !opts.default_no) {
        return not_removed(cancelled.get());
    }

    if !opts.keep_orca {
        ui.step("Stopping its Orca terminal");
        orca::stop(&wt.path);
    }

    let cfg = config.effective(&wt.repo_root);
    if !cfg.teardown_commands.is_empty() {
        ui.dim("Running teardown commands...");
        let vars = template::worktree_vars(wt.branch_name(), &wt.repo_root, &wt.path, None);
        for raw in &cfg.teardown_commands {
            let cmd = template::expand(raw, &vars);
            ui.step(&format!("$ {cmd}"));
            let code = ui.run_shell(&cmd, &wt.path);
            if code != Some(0) {
                let code = code.map_or_else(|| "none".into(), |c| c.to_string());
                ui.warn(&format!(
                    "Teardown command failed: {cmd} (exit code {code})"
                ));
                if !ask(&format!("Delete {name} anyway?"), false) {
                    return not_removed(cancelled.get());
                }
                break;
            }
        }
    }

    if !offer_kill(wt, &ask, ui) && cancelled.get() {
        return Outcome::Cancelled;
    }

    ui.step("Removing the worktree");
    let Err(err) = git::remove_worktree(&wt.repo_root, &wt.path, false) else {
        ui.ok(&format!("✓ Removed {name}"));
        return Outcome::Removed;
    };
    let msg = err.to_string();
    let Some((warning, question)) = force_reason(&msg, &wt.path, &name) else {
        ui.error(&format!("✗ Failed to remove {name}: {msg}"));
        return Outcome::Declined;
    };
    if refuse_force(warning, opts.yes || ui.assumes_yes(), &msg, &name, ui) {
        return Outcome::Declined;
    }
    if !ask(&question, false) {
        return not_removed(cancelled.get());
    }
    ui.step("Forcing the removal");
    match git::remove_worktree(&wt.repo_root, &wt.path, true) {
        Ok(()) => {
            ui.ok(&format!("✓ Force-removed {name}"));
            Outcome::Removed
        }
        Err(e) => {
            ui.error(&format!("✗ Failed to force-remove {name}: {e}"));
            Outcome::Declined
        }
    }
}

/// Offers to kill the processes that run from the worktree. False when the user refuses.
fn offer_kill(wt: &Worktree, ask: &dyn Fn(&str, bool) -> bool, ui: &dyn Ui) -> bool {
    ui.step("Looking for processes that run from it");
    let found = procs::find(&wt.path);
    if found.is_empty() {
        return true;
    }
    let list: Vec<String> = found
        .iter()
        .map(|p| format!("  {} {}", p.pid, p.command))
        .collect();
    ui.warn(&format!(
        "Processes running from this worktree:\n{}",
        list.join("\n")
    ));
    if !ask(
        &format!("Kill {} process(es) before removal?", found.len()),
        true,
    ) {
        return false;
    }
    let pids: Vec<u32> = found.iter().map(|p| p.pid).collect();
    let alive = procs::kill(&pids, Duration::from_secs(2));
    if !alive.is_empty() {
        let alive: Vec<String> = alive.iter().map(u32::to_string).collect();
        ui.warn(&format!("Could not kill: {}", alive.join(", ")));
    }
    true
}

fn not_removed(cancelled: bool) -> Outcome {
    if cancelled {
        Outcome::Cancelled
    } else {
        Outcome::Declined
    }
}

/// Shows why git refused. `-y` never answers the force prompt, because it would discard
/// work. Leftovers of an unregistered worktree hold none, and no later prune finds them.
fn refuse_force(warning: Option<String>, yes: bool, msg: &str, name: &str, ui: &dyn Ui) -> bool {
    if let Some(w) = warning {
        ui.warn(&w);
    }
    let yes = yes && !msg.contains("Directory not empty");
    if yes {
        ui.warn(&format!(
            "Not forced: -y never discards work. Run without it to force-remove {name}."
        ));
    }
    yes
}

/// The refusals a force retry can still carry out: the warning and the question.
fn force_reason(msg: &str, path: &Path, name: &str) -> Option<(Option<String>, String)> {
    if msg.contains("cannot be moved or removed") {
        return Some((
            Some("Worktree contains git submodules, which prevent standard removal.".into()),
            format!("Force delete {name}? The worktree directory will be removed directly."),
        ));
    }
    if msg.contains("locked working tree") {
        let lock = msg
            .split_once("lock reason: ")
            .map(|(_, r)| r.lines().next().unwrap_or_default().trim().to_string());
        let warning = match lock {
            Some(r) if !r.is_empty() => format!("Worktree is locked: {r}."),
            _ => "Worktree is locked.".into(),
        };
        return Some((
            Some(warning),
            format!("Force delete {name}? The lock will be overridden."),
        ));
    }
    if msg.contains("Directory not empty") {
        return Some((
            Some("A process wrote into the worktree while git deleted it. Git unregistered the worktree but left files behind.".into()),
            format!("Delete the rest of {name}?"),
        ));
    }
    if msg.contains("modified or untracked files") {
        let dirty = git::dirty_file_lines(path);
        let warning = (!dirty.is_empty()).then(|| {
            let lines: Vec<String> = dirty.iter().map(|f| format!("  {f}")).collect();
            format!("Worktree has uncommitted changes:\n{}", lines.join("\n"))
        });
        return Some((
            warning,
            format!("Force delete {name}? All changes will be lost."),
        ));
    }
    None
}

/// `3 days ago`, from an ISO 8601 instant.
pub fn format_age(iso: &str, now: jiff::Timestamp) -> String {
    let Ok(t) = iso.parse::<jiff::Timestamp>() else {
        return String::new();
    };
    let secs = now.as_second() - t.as_second();
    let units = [
        ("year", 31_536_000),
        ("month", 2_592_000),
        ("week", 604_800),
        ("day", 86_400),
        ("hour", 3_600),
        ("minute", 60),
    ];
    let (unit, n) = units
        .iter()
        .find(|(_, size)| secs.abs() >= *size)
        .map_or(("second", secs), |(u, size)| {
            (*u, (secs.abs() + size / 2) / size * secs.signum())
        });
    let plural = if n.abs() == 1 { "" } else { "s" };
    if n >= 0 {
        format!("{n} {unit}{plural} ago")
    } else {
        format!("in {} {unit}{plural}", -n)
    }
}

pub fn format_card(wt: &Worktree, m: &Match, now: jiff::Timestamp) -> String {
    let reason = match m.reason {
        Reason::Patch => format!("merged (patch in {})", m.base),
        Reason::FastForward => "fast-forward merged".into(),
        Reason::PrMerged => format!("PR merged into {}", m.base),
        Reason::PrClosed => "PR closed without merge".into(),
    };
    let row = |label: &str, value: &str| format!("{label:<8} {value}");
    let mut lines = vec![row("Reason", &reason)];
    match m.prs.as_ref().and_then(|p| p.latest.as_ref()) {
        Some(pr) => {
            lines.push(row("PR", &format!("#{} {}", pr.number, pr.title)));
            if !pr.url.is_empty() {
                lines.push(row("", &pr.url));
            }
            let age = pr
                .ended_at
                .as_deref()
                .map(|e| format_age(e, now))
                .unwrap_or_default();
            let state = pr.state.as_str();
            lines.push(row(
                "Status",
                &if age.is_empty() {
                    state.into()
                } else {
                    format!("{state} {age}")
                },
            ));
        }
        None => lines.push(row("PR", "none found")),
    }
    let commits: Vec<String> = [
        m.ahead.map(|a| format!("{a} ahead of {}", m.base)),
        m.last_commit.as_ref().map(|c| format!("last commit {c}")),
    ]
    .into_iter()
    .flatten()
    .collect();
    if !commits.is_empty() {
        lines.push(row("Commits", &commits.join(" · ")));
    }
    lines.push(row("Path", &tildify(&wt.path)));
    let state = match m.dirty {
        Some(0) => "clean".into(),
        Some(n) => format!("{n} uncommitted file(s)"),
        None => "unknown".into(),
    };
    lines.push(row("State", &state));
    lines.join("\n")
}

/// Fast-forwards the main worktree of each repo in `repos`, skipping with a reason
/// when it is not on the base branch, is dirty, or has no remote.
pub fn pull_main_worktrees(
    items: &[Worktree],
    repos: &BTreeSet<PathBuf>,
    config: &Config,
    ui: &dyn Ui,
) {
    for repo in repos {
        let Some(main) = items.iter().find(|w| w.is_main && &w.repo_root == repo) else {
            continue;
        };
        let name = git::basename(repo);
        let base = config.effective(repo).base_branch;
        let (remote, base_local) = git::split_base_ref(&base);
        if main.branch.as_deref() != Some(base_local) {
            ui.dim(&format!(
                "Skipped pulling {name}: its main worktree is on {}, not {base_local}.",
                main.branch_name()
            ));
        } else if !git::is_clean(&main.path) {
            ui.warn(&format!(
                "⚠ Skipped pulling {name}: its main worktree has uncommitted changes."
            ));
        } else if !git::remote_exists(repo, remote) {
            ui.dim(&format!("Skipped pulling {name}: no \"{remote}\" remote."));
        } else {
            match git::pull_ff_only(&main.path) {
                Ok(()) => ui.ok(&format!("✓ Pulled {name}")),
                Err(e) => ui.warn(&format!("⚠ Could not pull {name}: {e}")),
            }
        }
    }
}

/// Run where control goes back to the shell, never mid-delete.
pub fn warn_if_cwd_removed(cwd: &Path, ui: &dyn Ui) {
    if cwd.exists() {
        return;
    }
    let alive = cwd
        .ancestors()
        .find(|p| p.exists())
        .unwrap_or(Path::new("/"));
    ui.warn(&format!(
        "⚠ Your current directory no longer exists. Run `cd {}`.",
        tildify(alive)
    ));
}

#[derive(Debug, Default)]
pub struct Wiped {
    pub removed: Vec<Worktree>,
    pub cancelled: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct WipeOptions {
    pub pull: bool,
    /// Watch mode: no line when nothing matched.
    pub quiet: bool,
}

/// Every merged or closed worktree, one confirmation each, then the Todoist finish and
/// the pull of the affected main worktrees. A cancel stops at once.
pub fn wipe(
    items: &[Worktree],
    config: &Config,
    opts: WipeOptions,
    run: &forge::Runner,
    ui: &dyn Ui,
) -> Wiped {
    let cands = candidates(items);
    fetch_repos(&cands, config, ui);
    if !cands.is_empty() {
        ui.dim(&format!("Checking {} worktree(s)...", cands.len()));
    }
    let mut out = Wiped::default();
    let mut matched = 0;
    scan(&cands, config, run, |wt, m| {
        matched += 1;
        let d = DeleteOptions {
            card: Some(&m),
            ..DeleteOptions::default()
        };
        match delete(wt, config, d, ui) {
            Outcome::Removed => {
                finish(wt, Some(&m), config, ui);
                out.removed.push(wt.clone());
            }
            Outcome::Declined => {}
            Outcome::Cancelled => out.cancelled = true,
        }
        !out.cancelled
    });
    if matched == 0 && !opts.quiet {
        ui.info("No merged or closed worktrees to wipe.");
    }
    if opts.pull && !out.cancelled && !out.removed.is_empty() {
        let repos = out.removed.iter().map(|w| w.repo_root.clone()).collect();
        pull_main_worktrees(items, &repos, config, ui);
    }
    out
}

/// What `wipe` would offer, as cards. Removes nothing.
pub fn dry_run(items: &[Worktree], config: &Config, run: &forge::Runner, ui: &dyn Ui) {
    let cands = candidates(items);
    fetch_repos(&cands, config, ui);
    let now = jiff::Timestamp::now();
    let mut n = 0;
    scan(&cands, config, run, |wt, m| {
        n += 1;
        ui.note(&wt.display_name(), &format_card(wt, &m, now));
        true
    });
    ui.info(&if n == 0 {
        "No merged or closed worktrees to wipe.".into()
    } else {
        format!("{n} worktree(s) would be removed.")
    });
}

/// Why `check` does not flag `wt`, as short phrases.
fn explain_not_flagged(wt: &Worktree, config: &Config) -> Vec<String> {
    let base = config.effective(&wt.repo_root).base_branch;
    let (remote, base_local) = git::split_base_ref(&base);
    let branch = wt.branch_name();
    if branch == base || branch == base_local {
        return vec![format!("it is the base branch ({base})")];
    }
    let mut reasons = Vec::new();
    if let Some(n) = git::count_unique_commits(&wt.repo_root, branch, &base).filter(|n| *n > 0) {
        reasons.push(format!("{n} unique commit(s) not in {base}"));
    }
    if git::has_remote_tracking_ref(&wt.repo_root, remote, branch) {
        if let Some(pr) = forge::find_open_pull_request(&wt.repo_root, branch, base_local, remote) {
            reasons.push(format!("PR #{pr} open"));
        }
    } else {
        reasons.push(format!("never pushed to {remote}"));
    }
    if !git::is_clean(&wt.path) {
        reasons.push("uncommitted changes".into());
    }
    if reasons.is_empty() {
        reasons.push("no merge signal found".into());
    }
    reasons
}

pub struct BranchOptions<'a> {
    pub repo: Option<&'a Path>,
    pub yes: bool,
    pub pull: bool,
}

/// The linked worktree checked out on `branch`. `None` when the repo picker is cancelled.
pub fn find_branch(
    branch: &str,
    repo: Option<&Path>,
    config: &Config,
    ui: &dyn Ui,
) -> Result<Option<Worktree>> {
    let items = match repo {
        Some(r) => {
            let root = git::repo_root(r)
                .map_err(|_| anyhow::anyhow!("{} is not a git repository", r.display()))?;
            git::list_worktrees(&root)?
        }
        None => crate::repo::all_worktrees(config),
    };
    let mut matches: Vec<Worktree> = items
        .into_iter()
        .filter(|w| w.branch.as_deref() == Some(branch))
        .collect();
    let i = match matches.len() {
        0 => bail!("No worktree is checked out on {branch}."),
        1 => 0,
        _ => {
            if !ui.interactive() {
                bail!("Several repos have a worktree on {branch}. Pass --repo <path> to pick one.");
            }
            let names: Vec<String> = matches.iter().map(|w| tildify(&w.repo_root)).collect();
            let Some(i) = ui.select(&format!("Which repo's {branch}?"), &names, 0) else {
                return Ok(None);
            };
            i
        }
    };
    let target = matches.swap_remove(i);
    if target.is_main {
        bail!(
            "{branch} is checked out in the main worktree of {}. wt never removes it.",
            git::basename(&target.repo_root)
        );
    }
    Ok(Some(target))
}

/// Removes the worktree checked out on `branch`, merged or not.
pub fn prune_branch(
    branch: &str,
    opts: &BranchOptions,
    config: &Config,
    run: &forge::Runner,
    ui: &dyn Ui,
) -> Result<Outcome> {
    let Some(target) = find_branch(branch, opts.repo, config, ui)? else {
        return Ok(Outcome::Cancelled);
    };
    let outcome = prune_named(&target, opts.yes, config, run, ui);
    if outcome == Outcome::Removed && opts.pull {
        pull_main_worktrees(
            &git::list_worktrees(&target.repo_root)?,
            &BTreeSet::from([target.repo_root.clone()]),
            config,
            ui,
        );
    }
    Ok(outcome)
}

/// Fetches, checks and removes one worktree the user named, then finishes its task. An
/// unflagged one gets the reasons and a confirmation that defaults to No.
pub fn prune_named(
    target: &Worktree,
    yes: bool,
    config: &Config,
    run: &forge::Runner,
    ui: &dyn Ui,
) -> Outcome {
    ui.step("Checking the merge signals");
    fetch_repos(&[target], config, ui);
    let m = check(target, config, run);
    if m.is_none() {
        ui.warn(&format!(
            "⚠ {} is not merged or closed: {}.",
            target.branch_name(),
            explain_not_flagged(target, config).join(", ")
        ));
    }
    let d = DeleteOptions {
        yes,
        default_no: m.is_none(),
        card: m.as_ref(),
        keep_orca: false,
    };
    let outcome = delete(target, config, d, ui);
    if outcome == Outcome::Removed {
        finish(target, m.as_ref(), config, ui);
    }
    outcome
}

/// Removes a worktree an earlier scan flagged. That scan can be minutes old: a reopened PR
/// or new work must not get the old card, so the signals are read again.
pub fn prune_flagged(
    target: &Worktree,
    config: &Config,
    run: &forge::Runner,
    ui: &dyn Ui,
) -> Outcome {
    ui.step("Checking the merge signals");
    let Some(m) = check(target, config, run) else {
        ui.warn(&format!(
            "{} is no longer flagged, skipped.",
            target.display_name()
        ));
        return Outcome::Declined;
    };
    let d = DeleteOptions {
        card: Some(&m),
        ..DeleteOptions::default()
    };
    let outcome = delete(target, config, d, ui);
    if outcome == Outcome::Removed {
        finish(target, Some(&m), config, ui);
    }
    outcome
}

fn finish(wt: &Worktree, m: Option<&Match>, config: &Config, ui: &dyn Ui) {
    todoist::finish_pruned(
        config.todoist.as_ref(),
        wt.branch_name(),
        m.and_then(Match::merged_pr),
        ui,
    );
}

/// Removes the worktree that holds `cwd`. Orca goes last: wt usually runs in the
/// Orca terminal of that very worktree, and stopping it first would kill wt.
pub fn prune_self(
    cwd: &Path,
    yes: bool,
    pull: bool,
    config: &Config,
    run: &forge::Runner,
    ui: &dyn Ui,
) -> Result<Outcome> {
    let root = git::repo_root(cwd)
        .map_err(|_| anyhow::anyhow!("{} is not in a git worktree", cwd.display()))?;
    let items = git::list_worktrees(&root)?;
    let real = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    let Some(target) = items
        .iter()
        .filter(|w| real.starts_with(w.path.canonicalize().unwrap_or_else(|_| w.path.clone())))
        .max_by_key(|w| w.path.as_os_str().len())
    else {
        bail!(
            "{} is not in a worktree of {}.",
            cwd.display(),
            git::basename(&root)
        );
    };
    if target.is_main {
        bail!(
            "{} is the main worktree. wt never removes it.",
            tildify(&target.path)
        );
    }
    std::env::set_current_dir(&target.repo_root)?;
    fetch_repos(&[target], config, ui);
    let m = check(target, config, run);
    if m.is_none() {
        ui.warn(&format!(
            "⚠ {} is not merged or closed: {}.",
            target.branch_name(),
            explain_not_flagged(target, config).join(", ")
        ));
    }
    let d = DeleteOptions {
        yes,
        default_no: m.is_none(),
        card: m.as_ref(),
        keep_orca: true,
    };
    let outcome = delete(target, config, d, ui);
    if outcome == Outcome::Removed {
        todoist::finish_pruned(
            config.todoist.as_ref(),
            target.branch_name(),
            m.as_ref().and_then(Match::merged_pr),
            ui,
        );
        if pull {
            pull_main_worktrees(
                &items,
                &BTreeSet::from([target.repo_root.clone()]),
                config,
                ui,
            );
        }
        ui.info(&format!("Run `cd {}`.", tildify(&target.repo_root)));
        orca::stop(&target.path);
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forge::{PrState, PullRequest};

    fn wt() -> Worktree {
        Worktree {
            path: PathBuf::from("/x/app-feat"),
            branch: Some("feat".into()),
            is_main: false,
            prunable: false,
            repo_root: PathBuf::from("/x/app"),
        }
    }

    #[test]
    fn ages() {
        let now: jiff::Timestamp = "2026-12-15T12:00:00Z".parse().unwrap();
        assert_eq!(format_age("2026-12-12T12:00:00Z", now), "3 days ago");
        assert_eq!(format_age("2026-12-15T11:00:00Z", now), "1 hour ago");
        assert_eq!(format_age("2026-12-15T11:59:50Z", now), "10 seconds ago");
        assert_eq!(format_age("nope", now), "");
    }

    #[test]
    fn card_with_a_pr() {
        let pr = PullRequest {
            number: 4,
            title: "Fix it".into(),
            url: "https://h/4".into(),
            state: PrState::Merged,
            ended_at: Some("2026-12-14T12:00:00Z".into()),
        };
        let m = Match {
            reason: Reason::PrMerged,
            base: "origin/main".into(),
            ahead: Some(2),
            last_commit: Some("2 days ago".into()),
            dirty: Some(1),
            prs: Some(PullRequests {
                merged: true,
                latest: Some(pr.clone()),
                merged_pr: Some(pr),
                ..PullRequests::default()
            }),
        };
        let now = "2026-12-15T12:00:00Z".parse().unwrap();
        insta::assert_snapshot!(format_card(&wt(), &m, now), @r"
        Reason   PR merged into origin/main
        PR       #4 Fix it
                 https://h/4
        Status   merged 1 day ago
        Commits  2 ahead of origin/main · last commit 2 days ago
        Path     /x/app-feat
        State    1 uncommitted file(s)
        ");
    }

    #[test]
    fn force_reasons() {
        let p = Path::new("/nope");
        assert!(force_reason("x cannot be moved or removed", p, "n").is_some());
        let (w, _) =
            force_reason("is a locked working tree, lock reason: agent 12\n", p, "n").unwrap();
        assert_eq!(w.as_deref(), Some("Worktree is locked: agent 12."));
        assert!(force_reason("Directory not empty", p, "n").is_some());
        assert!(force_reason("contains modified or untracked files", p, "n").is_some());
        assert!(force_reason("something else", p, "n").is_none());
    }
}
