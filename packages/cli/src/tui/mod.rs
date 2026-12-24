//! The interactive app: one `select!` loop over keys, the mouse, timers and effect
//! results. Every git, forge, Orca and Todoist call runs on a blocking worker and comes
//! back as an `Action`, so a timer fires even while a dialog waits for an answer.

pub mod app;
pub mod config;
mod jobs;
pub mod layout;
pub mod log;
pub mod sizes;
mod terminal;
pub mod view;

use std::collections::BTreeMap;
use std::io::IsTerminal;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, bail};
use crossterm::event::{Event, EventStream, KeyEventKind};
use futures::StreamExt;
use jiff::ZonedDateTime as Zoned;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::time::{MissedTickBehavior, interval};

use self::app::{Action, App, Candidate, Effect, QueueRow, RepoRows, update};
use self::jobs::{ChannelUi, Slots};
use self::sizes::Sizes;
use crate::config::{Config, ConfigDoc, TuiConfig, config_path, expand_home};
use crate::dispatch::{self, Ctx, Lock};
use crate::launcher::{self, Focus, Target};
use crate::prune::{self, Outcome};
use crate::ui::{Level, Ui};
use crate::worktree::{self, VALID_MODES};
use crate::{forge, git, repo, todoist, usage, watch};

/// How many waiting results one frame takes in: a flood of output lines redraws once.
const PER_FRAME: usize = 5000;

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
    app.panes = config.tui.panes;
    app.hide_default = config.tui.hide_default_branch;
    app.restore_sizes(Sizes::load(&sizes::path()?));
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
    let mut term = signal(SignalKind::terminate())?;
    let mut hangup = signal(SignalKind::hangup())?;

    let slots = Slots::new();
    let start = |effects: Vec<Effect>| {
        for e in effects {
            spawn(e, &tx, &slots);
        }
    };
    start(app.start_effects());
    let mut terminal = terminal::enter();
    let size = terminal.size()?;
    update(
        &mut app,
        Action::Resize(size.width, size.height),
        &Zoned::now(),
    );
    let mut input = input();
    let result = loop {
        if let Err(e) = terminal.draw(|f| view::view(&app, f, &Zoned::now())) {
            break Err(e.into());
        }
        let first = tokio::select! {
            // Keys come before a flood of results.
            biased;
            ev = input.recv() => match ev {
                Some(Ok(a)) => a,
                Some(Err(e)) => break Err(e.into()),
                None => break Ok(()),
            },
            _ = term.recv() => break Ok(()),
            _ = hangup.recv() => break Ok(()),
            Some(a) = rx.recv() => a,
            _ = poll.tick() => Action::PollTimer,
            _ = scan.tick() => Action::PruneTimer,
            _ = redraw.tick() => continue,
        };
        let now = Zoned::now();
        start(update(&mut app, first, &now));
        for _ in 0..PER_FRAME {
            let next = match input.try_recv() {
                Ok(Ok(a)) => a,
                _ => match rx.try_recv() {
                    Ok(a) => a,
                    Err(_) => break,
                },
            };
            start(update(&mut app, next, &now));
        }
        if app.quit {
            break Ok(());
        }
    };
    terminal::leave();
    prune::warn_if_cwd_removed(&app.cwd, &crate::ui::CliUi::default());
    result
}

/// The terminal events the app handles. The stream has its own task, because it loses its
/// wake-up when it is polled without waiting.
fn input() -> tokio::sync::mpsc::UnboundedReceiver<std::io::Result<Action>> {
    let (tx, rx) = unbounded_channel();
    tokio::spawn(async move {
        let mut events = EventStream::new();
        while let Some(ev) = events.next().await {
            let a = match ev {
                Ok(Event::Key(k)) if k.kind == KeyEventKind::Press => Ok(Action::Key(k)),
                Ok(Event::Mouse(m)) => Ok(Action::Mouse(m)),
                Ok(Event::Resize(w, h)) => Ok(Action::Resize(w, h)),
                Ok(_) => continue,
                Err(e) => Err(e),
            };
            if tx.send(a).is_err() {
                break;
            }
        }
    });
    rx
}

fn spawn(effect: Effect, tx: &UnboundedSender<Action>, slots: &Arc<Slots>) {
    let (tx, slots) = (tx.clone(), Arc::clone(slots));
    tokio::task::spawn_blocking(move || {
        let mut finish = Finish(tx.clone(), completion(&effect));
        let config = match Config::load() {
            Ok(c) => c,
            Err(e) => {
                ChannelUi::new(tx).error(&format!("✗ {e:#}"));
                return;
            }
        };
        match effect {
            Effect::LoadWorktrees => {
                finish.1 = Some(Action::WorktreesDone(Some(load_worktrees(&config, &tx))));
            }
            Effect::LoadQueue => {
                let _ = tx.send(Action::Queue(
                    load_queue(&config).map_err(|e| format!("{e:#}")),
                ));
            }
            Effect::Poll => {
                if let Err(e) = poll(&config, &tx) {
                    ChannelUi::new(tx).error(&format!("✗ Tick error: {e:#}"));
                }
            }
            Effect::PruneScan => {
                let items = repo::all_worktrees(&config);
                let cands = prune::candidates(&items);
                prune::fetch_repos(&cands, &config, &ChannelUi::new(tx.clone()));
                prune::scan(&cands, &config, &forge::default_runner, |wt, m| {
                    tx.send(Action::PruneFound(Box::new(Candidate {
                        wt: wt.clone(),
                        m,
                    })))
                    .is_ok()
                });
            }
            Effect::Prune(job) => {
                let outcome = jobs::prune(&job, &config, &forge::default_runner, &slots, &tx);
                finish.1 = Some(Action::JobDone(job.id, outcome));
            }
            Effect::Pull(tag, repo) => jobs::pull(tag, &repo, &config, &slots, &tx),
            user => {
                let ui = ChannelUi::new(tx.clone());
                if let Err(e) = user_op(user, &config, &tx, &ui) {
                    ui.error(&format!("✗ {e:#}"));
                }
            }
        }
    });
}

/// Reads every repo in parallel and sends each as soon as it is known. Returns the roots.
fn load_worktrees(config: &Config, tx: &UnboundedSender<Action>) -> Vec<PathBuf> {
    std::thread::scope(|s| {
        let workers: Vec<_> = config
            .repo_paths()
            .into_iter()
            .enumerate()
            .map(|(order, path)| {
                s.spawn(move || {
                    let mut worktrees = git::list_worktrees(&path).ok()?;
                    worktrees.retain(|w| !w.prunable);
                    let root = worktrees.first()?.repo_root.clone();
                    let base = config.effective(&root).base_branch;
                    let rows = RepoRows {
                        order,
                        default_branch: git::default_branch(&root, &base),
                        worktrees,
                    };
                    let _ = tx.send(Action::Repo(root.clone(), rows));
                    Some(root)
                })
            })
            .collect();
        workers
            .into_iter()
            .filter_map(|w| w.join().ok().flatten())
            .collect()
    })
}

/// Writes the view settings that differ from the config file, comments kept.
fn save_view(want: TuiConfig, have: TuiConfig) -> Result<()> {
    let mut doc = ConfigDoc::open(&config_path()?)?;
    for (key, want, have) in [
        ("panes", want.panes, have.panes),
        (
            "hide_default_branch",
            want.hide_default_branch,
            have.hide_default_branch,
        ),
    ] {
        if want != have {
            config::set(
                doc.doc_mut(),
                &config::Field::bool(&["tui", key]),
                &want.to_string(),
            )?;
        }
    }
    doc.save()
}

/// The action that clears an effect's in-flight marker.
fn completion(effect: &Effect) -> Option<Action> {
    Some(match effect {
        Effect::LoadWorktrees => Action::WorktreesDone(None),
        Effect::LoadQueue => Action::QueueDone,
        Effect::Poll => Action::PollDone,
        Effect::PruneScan => Action::PruneDone,
        Effect::Open(_) => Action::OpenDone,
        Effect::Prune(j) => Action::JobDone(j.id, Outcome::Declined),
        Effect::Pull(..) => Action::PullDone,
        Effect::SaveView(v) => Action::ViewSaved(*v),
        Effect::SaveSizes(s) => Action::SizesSaved(*s),
        Effect::AskBranch => return None,
        Effect::Create | Effect::Agent | Effect::StartTask(_) | Effect::Chain(_) => Action::Done,
    })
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

fn user_op(
    effect: Effect,
    config: &Config,
    tx: &UnboundedSender<Action>,
    ui: &ChannelUi,
) -> Result<()> {
    match effect {
        Effect::Open(w) => {
            let cfg = config.effective(&w.repo_root);
            let t = Target {
                repo_root: &w.repo_root,
                worktree: &w.path,
                branch: w.branch_name(),
                config: &cfg,
            };
            launcher::for_ide(&cfg.ide).open(&t, Focus::Reveal, ui);
        }
        Effect::Create => worktree::create(
            &worktree::CreateOptions::default(),
            config,
            Focus::Reveal,
            ui,
        )?,
        Effect::Agent => agent_wizard(config, ui)?,
        Effect::StartTask(id) => start_task(config, id.as_deref(), ui)?,
        Effect::Chain(id) => {
            let (t, api) = todoist_ctx(config)?;
            let c = crate::chain::chain(&api, &t.labels, &id)?;
            for l in crate::chain::render(&c) {
                ui.info(&l);
            }
        }
        Effect::AskBranch => {
            let branch = ui.input("Branch to prune", "").unwrap_or_default();
            if !branch.trim().is_empty()
                && let Some(w) = prune::find_branch(branch.trim(), None, config, ui)?
            {
                let _ = tx.send(Action::PruneNamed(w));
            }
        }
        Effect::SaveView(v) => save_view(v, config.tui)?,
        Effect::SaveSizes(s) => s.save(&sizes::path()?)?,
        Effect::LoadWorktrees
        | Effect::LoadQueue
        | Effect::Poll
        | Effect::PruneScan
        | Effect::Prune(_)
        | Effect::Pull(..) => {}
    }
    Ok(())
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
    fn the_view_settings_are_saved_with_the_comments_kept() {
        let mut doc: toml_edit::DocumentMut =
            "# mine\nrepos = []\n[watch] # often\n".parse().unwrap();
        config::set(
            &mut doc,
            &config::Field::bool(&["tui", "hide_default_branch"]),
            "true",
        )
        .unwrap();
        let text = doc.to_string();
        assert!(
            text.contains("# mine") && text.contains("# often"),
            "{text}"
        );
        let tui = Config::parse(&text).unwrap().tui;
        assert!(tui.hide_default_branch && !tui.panes);
    }

    #[test]
    fn a_failed_worker_still_ends_its_job() {
        let job = app::Job {
            id: 7,
            batch: 7,
            wt: crate::git::Worktree {
                path: "/x".into(),
                branch: None,
                is_main: false,
                prunable: false,
                repo_root: "/r".into(),
            },
            kind: app::JobKind::Plain,
        };
        assert!(matches!(
            completion(&Effect::Prune(Box::new(job))),
            Some(Action::JobDone(7, Outcome::Declined))
        ));
        assert!(matches!(completion(&Effect::Create), Some(Action::Done)));
    }
}
