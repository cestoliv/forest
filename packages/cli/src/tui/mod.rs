//! The interactive app: one `select!` loop over keys, timers and effect results. Every
//! git, forge, Orca and Todoist call runs on a blocking worker and comes back as an
//! `Action`, so a timer fires even while a dialog waits for an answer.

pub mod app;
pub mod config;
pub mod view;

use std::collections::{BTreeMap, BTreeSet};
use std::io::IsTerminal;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{Result, bail};
use crossterm::event::{Event, EventStream, KeyEventKind};
use futures::StreamExt;
use jiff::ZonedDateTime as Zoned;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::time::{MissedTickBehavior, interval};

use self::app::{Action, App, Candidate, Dialog, Effect, QueueRow, update};
use crate::config::{Config, expand_home};
use crate::dispatch::{self, Ctx, Lock};
use crate::launcher::{self, Focus, Target};
use crate::prune::{self, DeleteOptions, Outcome};
use crate::ui::{Answer, Level, Ui};
use crate::worktree::{self, VALID_MODES};
use crate::{forge, repo, todoist, usage, watch};

/// A `Ui` for flows on a worker thread: lines go to the log pane and the log file,
/// questions become dialogs, and the worker blocks until the answer comes back.
struct ChannelUi(UnboundedSender<Action>);

impl ChannelUi {
    fn ask<T>(&self, make: impl FnOnce(mpsc::Sender<T>) -> Dialog) -> Option<T> {
        let (tx, rx) = mpsc::channel();
        self.0.send(Action::Ask(make(tx))).ok()?;
        rx.recv().ok()
    }
}

impl Ui for ChannelUi {
    fn report(&self, level: Level, msg: &str) {
        watch::log_file(msg);
        let _ = self.0.send(Action::Log(level, msg.to_string()));
    }
    fn interactive(&self) -> bool {
        true
    }
    fn confirm(&self, msg: &str, default: bool) -> Answer {
        self.ask(|reply| Dialog::Confirm {
            question: msg.to_string(),
            note: None,
            default,
            reply,
        })
        .unwrap_or(Answer::Cancel)
    }
    fn select(&self, msg: &str, options: &[String], default: usize) -> Option<usize> {
        self.ask(|reply| Dialog::Select {
            title: msg.to_string(),
            options: options.to_vec(),
            selected: default,
            reply,
        })
        .flatten()
    }
    fn input(&self, msg: &str, initial: &str) -> Option<String> {
        self.ask(|reply| Dialog::Input {
            title: msg.to_string(),
            value: initial.to_string(),
            reply,
        })
        .flatten()
    }
    fn note(&self, title: &str, body: &str) {
        let _ = self
            .0
            .send(Action::Note(title.to_string(), body.to_string()));
    }
}

pub async fn run(watch_mode: bool, update_notice: Option<String>) -> Result<()> {
    if !std::io::stdout().is_terminal() || !std::io::stdin().is_terminal() {
        bail!("The TUI needs a terminal. Run `wt watch --headless` instead.");
    }
    let config = Config::load()?;
    let todoist = config.todoist.is_some();
    let cwd = std::env::current_dir().unwrap_or_default();
    let mut app = App::new(
        cwd,
        watch_mode,
        todoist,
        config.watch.poll_every,
        config.watch.prune_every,
    );
    app.update_notice = update_notice;
    let (tx, mut rx) = unbounded_channel();

    // One dispatcher per machine: without the lock the queue timer stays off.
    let _lock = if app.dispatch_on {
        match Lock::acquire(&crate::config::state_dir()?.join("watch.lock")) {
            Ok(l) => Some(l),
            Err(e) => {
                app.dispatch_on = false;
                app.todoist_locked = Some(format!("{e}"));
                None
            }
        }
    } else {
        None
    };

    let every = |d: Duration| {
        let mut i = interval(d.max(Duration::from_secs(10)));
        i.set_missed_tick_behavior(MissedTickBehavior::Skip);
        i
    };
    let (mut poll, mut scan) = (every(app.poll_every), every(app.prune_every));
    let mut redraw = interval(Duration::from_secs(1));
    redraw.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut events = EventStream::new();

    for e in [Effect::LoadWorktrees, Effect::LoadQueue] {
        spawn(e, &tx, todoist);
    }
    let mut terminal = ratatui::init();
    let result = loop {
        if let Err(e) = terminal.draw(|f| view::view(&app, f, &Zoned::now())) {
            break Err(e.into());
        }
        let action = tokio::select! {
            ev = events.next() => match ev {
                Some(Ok(Event::Key(k))) if k.kind == KeyEventKind::Press => Action::Key(k),
                Some(Ok(_)) => continue,
                Some(Err(e)) => break Err(e.into()),
                None => break Ok(()),
            },
            Some(a) = rx.recv() => a,
            _ = poll.tick() => Action::PollTimer,
            _ = scan.tick() => Action::PruneTimer,
            _ = redraw.tick() => continue,
        };
        for e in update(&mut app, action, &Zoned::now()) {
            spawn(e, &tx, todoist);
        }
        if app.quit {
            break Ok(());
        }
    };
    ratatui::restore();
    prune::warn_if_cwd_removed(&app.cwd, &crate::ui::CliUi::default());
    result
}

fn spawn(effect: Effect, tx: &UnboundedSender<Action>, todoist: bool) {
    if matches!(effect, Effect::LoadQueue) && !todoist {
        return;
    }
    let tx = tx.clone();
    tokio::task::spawn_blocking(move || {
        let ui = ChannelUi(tx.clone());
        let mut finish = Finish(tx.clone(), completion(&effect));
        let config = match Config::load() {
            Ok(c) => c,
            Err(e) => {
                ui.error(&format!("✗ {e:#}"));
                return;
            }
        };
        match effect {
            Effect::LoadWorktrees => {
                let _ = tx.send(Action::Worktrees(repo::all_worktrees(&config)));
            }
            Effect::LoadQueue => {
                let _ = tx.send(Action::Queue(
                    load_queue(&config).map_err(|e| format!("{e:#}")),
                ));
            }
            Effect::Poll => {
                if let Err(e) = poll(&config, &tx) {
                    ui.error(&format!("✗ Tick error: {e:#}"));
                }
            }
            Effect::PruneScan => {
                let items = repo::all_worktrees(&config);
                let cands = prune::candidates(&items);
                prune::fetch_repos(&cands, &config, &ui);
                prune::scan(&cands, &config, &forge::default_runner, |wt, m| {
                    tx.send(Action::PruneFound(Box::new(Candidate {
                        wt: wt.clone(),
                        m,
                    })))
                    .is_ok()
                });
            }
            user => {
                let removed = user_op(user, &config, &ui);
                if finish.1.is_some() {
                    finish.1 = Some(Action::Done { removed });
                }
            }
        }
    });
}

/// The action that clears an effect's in-flight marker.
fn completion(effect: &Effect) -> Option<Action> {
    match effect {
        Effect::LoadWorktrees | Effect::LoadQueue | Effect::Open(_) => None,
        Effect::Poll => Some(Action::PollDone),
        Effect::PruneScan => Some(Action::PruneDone),
        _ => Some(Action::Done {
            removed: Vec::new(),
        }),
    }
}

/// Sends its action on drop, so an early return or a panic still clears the marker.
struct Finish(UnboundedSender<Action>, Option<Action>);

impl Drop for Finish {
    fn drop(&mut self) {
        if let Some(a) = self.1.take() {
            let _ = self.0.send(a);
        }
    }
}

/// A user operation: the busy marker clears when it returns. Returns the removed paths.
fn user_op(effect: Effect, config: &Config, ui: &ChannelUi) -> Vec<PathBuf> {
    let result = match effect {
        Effect::Open(w) => {
            let cfg = config.effective(&w.repo_root);
            let t = Target {
                repo_root: &w.repo_root,
                worktree: &w.path,
                branch: w.branch_name(),
                config: &cfg,
            };
            launcher::for_ide(&cfg.ide).open(&t, Focus::Reveal, ui);
            Ok(())
        }
        Effect::Delete(w) => {
            return if prune::delete(&w, config, DeleteOptions::default(), ui) == Outcome::Removed {
                vec![w.path]
            } else {
                Vec::new()
            };
        }
        Effect::PruneOne(c) => return prune_all(config, &[*c], ui),
        Effect::PruneAll(cs) => return prune_all(config, &cs, ui),
        Effect::Create => worktree::create(
            &worktree::CreateOptions::default(),
            config,
            Focus::Reveal,
            ui,
        ),
        Effect::Agent => agent_wizard(config, ui),
        Effect::StartTask(id) => start_task(config, id.as_deref(), ui),
        Effect::Chain(id) => todoist_ctx(config)
            .and_then(|(t, api)| crate::chain::chain(&api, &t.labels, &id))
            .map(|c| crate::chain::render(&c).iter().for_each(|l| ui.info(l))),
        Effect::PruneBranch => match ui
            .input("Branch to prune", "")
            .filter(|b| !b.trim().is_empty())
        {
            Some(b) => {
                let opts = prune::BranchOptions {
                    repo: None,
                    yes: false,
                    pull: true,
                };
                prune::prune_branch(b.trim(), &opts, config, &forge::default_runner, ui).map(drop)
            }
            None => Ok(()),
        },
        Effect::LoadWorktrees | Effect::LoadQueue | Effect::Poll | Effect::PruneScan => Ok(()),
    };
    if let Err(e) = result {
        ui.error(&format!("✗ {e:#}"));
    }
    Vec::new()
}

fn todoist_ctx(config: &Config) -> Result<(&crate::config::TodoistConfig, todoist::Client)> {
    let Some(t) = config.todoist.as_ref() else {
        bail!("Todoist is not configured.");
    };
    Ok((t, todoist::Client::from_config(t)?))
}

/// The queue with each task's route and, for a due task, the cap that holds it.
fn load_queue(config: &Config) -> Result<Vec<QueueRow>> {
    let (t, api) = todoist_ctx(config)?;
    let items = dispatch::queue(&api, t, &Zoned::now())?;
    let projects: BTreeMap<String, String> = todoist::Api::projects(&api)?
        .into_iter()
        .map(|p| (p.id, p.name))
        .collect();
    let mut seen: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut read = |p: &str| {
        seen.entry(p.to_string())
            .or_insert_with(|| dispatch::worktree_branches(&expand_home(p)))
            .clone()
    };
    Ok(items
        .into_iter()
        .map(|i| {
            let rule = dispatch::route(
                &t.rules,
                &i.task,
                projects.get(&i.task.project_id).map(String::as_str),
            );
            let hold = rule.and_then(|r| {
                let branch = todoist::branch_name(&t.branch_prefix, &i.task.content, &i.task.id);
                dispatch::check_capacity(t, &r.path, &branch, &mut read, 0)
            });
            QueueRow {
                repo: rule.map(|r| r.path.clone()),
                hold,
                due: i.due,
                task: i.task,
            }
        })
        .collect())
}

fn poll(config: &Config, tx: &UnboundedSender<Action>) -> Result<()> {
    let (t, api) = todoist_ctx(config)?;
    let spawn = |j: &dispatch::Job| dispatch::spawn_agent(config, j);
    let log = |m: &str| {
        watch::log_file(m);
        let _ = tx.send(Action::Log(Level::Dim, m.to_string()));
    };
    let fetch = || {
        let u = usage::fetch();
        if let Some(s) = u {
            let _ = tx.send(Action::Usage(s));
        }
        u
    };
    let ctx = Ctx {
        api: &api,
        config,
        todoist: t,
        spawn: &spawn,
        log: &log,
    };
    let _held = dispatch::Lock::dispatch(ctx.log)?;
    dispatch::tick(&ctx, &Zoned::now(), &fetch)?;
    Ok(())
}

fn start_task(config: &Config, id: Option<&str>, ui: &ChannelUi) -> Result<()> {
    let (t, api) = todoist_ctx(config)?;
    let spawn = |j: &dispatch::Job| dispatch::spawn_agent(config, j);
    let log = |m: &str| ui.info(m);
    let ctx = Ctx {
        api: &api,
        config,
        todoist: t,
        spawn: &spawn,
        log: &log,
    };
    let _held = dispatch::Lock::dispatch(ctx.log)?;
    dispatch::start_now(&ctx, id, &Zoned::now())?;
    Ok(())
}

/// Repo, branch, prompt, then the mode (Orca takes the mode from its own settings).
fn agent_wizard(config: &Config, ui: &ChannelUi) -> Result<()> {
    let Some(repo) = worktree::resolve_repo(None, config, ui)? else {
        return Ok(());
    };
    let Some(branch) = ui.input("Branch name", "").filter(|b| !b.trim().is_empty()) else {
        return Ok(());
    };
    let Some(prompt) = ui.input("Plan prompt", "").filter(|p| !p.trim().is_empty()) else {
        return Ok(());
    };
    let eff = config.effective(&repo);
    let mode = if eff.ide == "orca" {
        None
    } else {
        let modes: Vec<String> = VALID_MODES.iter().map(|m| (*m).to_string()).collect();
        let default = VALID_MODES
            .iter()
            .position(|m| *m == eff.agent_mode)
            .unwrap_or(0);
        let Some(i) = ui.select("Permission mode", &modes, default) else {
            return Ok(());
        };
        Some(modes[i].clone())
    };
    let opts = worktree::AgentOptions {
        create: worktree::CreateOptions {
            branch: Some(branch),
            repo: Some(repo),
            ide: None,
        },
        prompt,
        mode,
        model: None,
    };
    worktree::agent(&opts, config, Focus::Reveal, ui)?;
    Ok(())
}

/// One confirmation each, the Todoist finish, then a pull of the affected repos.
fn prune_all(config: &Config, cands: &[Candidate], ui: &ChannelUi) -> Vec<PathBuf> {
    let mut removed = Vec::new();
    let mut repos = BTreeSet::new();
    for c in cands {
        // The scan can be minutes old: a reopened PR or new work must not get the old card.
        let Some(m) = prune::check(&c.wt, config, &forge::default_runner) else {
            ui.warn(&format!(
                "{} is no longer flagged, skipped.",
                c.wt.display_name()
            ));
            continue;
        };
        let d = DeleteOptions {
            card: Some(&m),
            ..DeleteOptions::default()
        };
        match prune::delete(&c.wt, config, d, ui) {
            Outcome::Removed => {
                todoist::finish_pruned(
                    config.todoist.as_ref(),
                    c.wt.branch_name(),
                    m.merged_pr(),
                    ui,
                );
                removed.push(c.wt.path.clone());
                repos.insert(c.wt.repo_root.clone());
            }
            Outcome::Declined => {}
            Outcome::Cancelled => break,
        }
    }
    if !repos.is_empty() {
        prune::pull_main_worktrees(&repo::all_worktrees(config), &repos, config, ui);
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finish_clears_the_marker_after_a_panic() {
        let (tx, mut rx) = unbounded_channel();
        let r = std::panic::catch_unwind(move || {
            let _finish = Finish(tx, completion(&Effect::Poll));
            panic!("worker failed");
        });
        assert!(r.is_err());
        assert!(matches!(rx.try_recv(), Ok(Action::PollDone)));
    }

    #[test]
    fn only_marked_effects_complete() {
        assert!(matches!(
            completion(&Effect::PruneScan),
            Some(Action::PruneDone)
        ));
        assert!(matches!(
            completion(&Effect::Create),
            Some(Action::Done { .. })
        ));
        assert!(completion(&Effect::LoadQueue).is_none());
    }
}
