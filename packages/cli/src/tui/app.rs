//! The TUI model and its pure `update`. Every side effect comes back as an `Action`.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use jiff::ZonedDateTime as Zoned;
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config as MatcherConfig, Matcher, Utf32Str};

use crate::git::Worktree;
use crate::prune::Match;
use crate::todoist::Task;
use crate::ui::{Answer, Level};
use crate::usage::Snapshot;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pane {
    Worktrees,
    Queue,
    Prune,
    Log,
}

pub const PANES: [Pane; 4] = [Pane::Worktrees, Pane::Queue, Pane::Prune, Pane::Log];

impl Pane {
    pub fn title(self) -> &'static str {
        match self {
            Self::Worktrees => "Worktrees",
            Self::Queue => "Queue",
            Self::Prune => "Prune",
            Self::Log => "Log",
        }
    }
    fn index(self) -> usize {
        PANES.iter().position(|p| *p == self).unwrap_or(0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueRow {
    pub task: Task,
    pub due: bool,
    pub repo: Option<String>,
    pub hold: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub wt: Worktree,
    pub m: Match,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogLine {
    pub at: String,
    pub level: Level,
    pub text: String,
}

/// A question from a flow that runs on a worker thread. The worker blocks until the
/// reply arrives. Dropping the sender reads as a cancel.
#[derive(Debug)]
pub enum Dialog {
    Confirm {
        question: String,
        note: Option<(String, String)>,
        default: bool,
        reply: Sender<Answer>,
    },
    Select {
        title: String,
        options: Vec<String>,
        selected: usize,
        reply: Sender<Option<usize>>,
    },
    Input {
        title: String,
        value: String,
        reply: Sender<Option<String>>,
    },
    Help,
}

#[derive(Debug)]
pub enum Action {
    Key(KeyEvent),
    PollTimer,
    PruneTimer,
    Worktrees(Vec<Worktree>),
    Queue(Result<Vec<QueueRow>, String>),
    PollDone,
    Usage(Snapshot),
    PruneFound(Box<Candidate>),
    PruneDone,
    Log(Level, String),
    Note(String, String),
    Ask(Dialog),
    /// A user operation ended. `removed` are the worktree paths it deleted.
    Done {
        removed: Vec<PathBuf>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    LoadWorktrees,
    LoadQueue,
    Poll,
    PruneScan,
    Open(Worktree),
    Delete(Worktree),
    Create,
    Agent,
    StartTask(Option<String>),
    Chain(String),
    PruneOne(Box<Candidate>),
    PruneAll(Vec<Candidate>),
    PruneBranch,
}

#[derive(Debug)]
#[expect(clippy::struct_excessive_bools, reason = "independent UI flags")]
pub struct App {
    pub pane: Pane,
    pub selected: [usize; 4],
    pub cwd: PathBuf,
    pub worktrees: Vec<Worktree>,
    pub queue: Vec<QueueRow>,
    pub queue_error: Option<String>,
    pub candidates: Vec<Candidate>,
    scan_buffer: Vec<Candidate>,
    pub log: Vec<LogLine>,
    pub dialogs: VecDeque<Dialog>,
    pending_note: Option<(String, String)>,
    pub filter: String,
    pub filtering: bool,
    pub dispatch_on: bool,
    pub prune_on: bool,
    pub poll_every: Duration,
    pub prune_every: Duration,
    pub next_poll: Option<Zoned>,
    pub next_prune: Option<Zoned>,
    pub poll_in_flight: bool,
    pub prune_in_flight: bool,
    pub busy: Option<String>,
    pub usage: Option<Snapshot>,
    pub todoist: bool,
    /// Another watcher holds the dispatcher lock, so the queue timer stays off.
    pub todoist_locked: Option<String>,
    pub update_notice: Option<String>,
    pub quit: bool,
}

const LOG_KEEP: usize = 1000;

impl App {
    pub fn new(
        cwd: PathBuf,
        watch: bool,
        todoist: bool,
        poll_every: Duration,
        prune_every: Duration,
    ) -> Self {
        Self {
            pane: Pane::Worktrees,
            selected: [0; 4],
            cwd,
            worktrees: Vec::new(),
            queue: Vec::new(),
            queue_error: None,
            candidates: Vec::new(),
            scan_buffer: Vec::new(),
            log: Vec::new(),
            dialogs: VecDeque::new(),
            pending_note: None,
            filter: String::new(),
            filtering: false,
            dispatch_on: watch && todoist,
            prune_on: watch,
            poll_every,
            prune_every,
            next_poll: None,
            next_prune: None,
            poll_in_flight: false,
            prune_in_flight: false,
            busy: None,
            usage: None,
            todoist,
            todoist_locked: None,
            update_notice: None,
            quit: false,
        }
    }

    /// The worktrees the filter keeps, best match first when filtering.
    pub fn visible_worktrees(&self) -> Vec<&Worktree> {
        if self.filter.is_empty() {
            return self.worktrees.iter().collect();
        }
        let pattern = Pattern::parse(&self.filter, CaseMatching::Ignore, Normalization::Smart);
        let mut matcher = Matcher::new(MatcherConfig::DEFAULT.match_paths());
        let mut buf = Vec::new();
        let mut scored: Vec<(u32, &Worktree)> = self
            .worktrees
            .iter()
            .filter_map(|w| {
                let hay = format!("{} {}", w.display_name(), w.path.display());
                pattern
                    .score(Utf32Str::new(&hay, &mut buf), &mut matcher)
                    .map(|s| (s, w))
            })
            .collect();
        scored.sort_by_key(|s| std::cmp::Reverse(s.0));
        scored.into_iter().map(|(_, w)| w).collect()
    }

    pub fn row_count(&self) -> usize {
        match self.pane {
            Pane::Worktrees => self.visible_worktrees().len(),
            Pane::Queue => self.queue.len(),
            Pane::Prune => self.candidates.len(),
            Pane::Log => self.log.len(),
        }
    }

    pub fn selected(&self) -> usize {
        self.selected[self.pane.index()].min(self.row_count().saturating_sub(1))
    }

    fn select(&mut self, i: usize) {
        self.selected[self.pane.index()] = i;
    }

    pub fn selected_candidate(&self) -> Option<&Candidate> {
        self.candidates.get(self.selected())
    }

    fn push_log(&mut self, now: &Zoned, level: Level, text: &str) {
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            self.log.push(LogLine {
                at: now.strftime("%H:%M:%S").to_string(),
                level,
                text: line.to_string(),
            });
        }
        if self.log.len() > LOG_KEEP {
            self.log.drain(..self.log.len() - LOG_KEEP);
        }
        if self.pane == Pane::Log {
            self.select(self.log.len().saturating_sub(1));
        }
    }

    fn start(&mut self, label: &str, effect: Effect, now: &Zoned) -> Vec<Effect> {
        if let Some(b) = &self.busy {
            let msg = format!("Wait: {b} is still running.");
            self.push_log(now, Level::Warn, &msg);
            return Vec::new();
        }
        self.busy = Some(label.to_string());
        vec![effect]
    }
}

fn after(now: &Zoned, d: Duration) -> Option<Zoned> {
    now.checked_add(jiff::SignedDuration::try_from(d).ok()?)
        .ok()
}

pub fn update(app: &mut App, action: Action, now: &Zoned) -> Vec<Effect> {
    match action {
        Action::Key(k) => on_key(app, k, now),
        Action::PollTimer => {
            app.next_poll = after(now, app.poll_every);
            if !app.dispatch_on || app.poll_in_flight {
                return Vec::new();
            }
            app.poll_in_flight = true;
            vec![Effect::Poll]
        }
        Action::PruneTimer => {
            app.next_prune = after(now, app.prune_every);
            if !app.prune_on {
                return Vec::new();
            }
            scan(app)
        }
        Action::Worktrees(w) => {
            app.worktrees = w;
            Vec::new()
        }
        Action::Queue(r) => {
            match r {
                Ok(q) => {
                    app.queue = q;
                    app.queue_error = None;
                }
                Err(e) => app.queue_error = Some(e),
            }
            Vec::new()
        }
        Action::PollDone => {
            app.poll_in_flight = false;
            vec![Effect::LoadQueue, Effect::LoadWorktrees]
        }
        Action::Usage(u) => {
            app.usage = Some(u);
            Vec::new()
        }
        Action::PruneFound(c) => {
            app.scan_buffer.push(*c);
            Vec::new()
        }
        Action::PruneDone => {
            app.prune_in_flight = false;
            app.candidates = std::mem::take(&mut app.scan_buffer);
            let n = app.candidates.len();
            if n > 0 {
                app.push_log(
                    now,
                    Level::Info,
                    &format!("{n} worktree(s) to prune. Press 3 to review them."),
                );
            }
            Vec::new()
        }
        Action::Log(level, text) => {
            app.push_log(now, level, &text);
            Vec::new()
        }
        Action::Note(title, body) => {
            app.pending_note = Some((title, body));
            Vec::new()
        }
        Action::Ask(d) => {
            let d = match d {
                Dialog::Confirm {
                    question,
                    note: None,
                    default,
                    reply,
                } => Dialog::Confirm {
                    question,
                    note: app.pending_note.take(),
                    default,
                    reply,
                },
                other => other,
            };
            app.dialogs.push_back(d);
            Vec::new()
        }
        Action::Done { removed } => {
            app.busy = None;
            app.candidates.retain(|c| !removed.contains(&c.wt.path));
            app.scan_buffer.retain(|c| !removed.contains(&c.wt.path));
            app.worktrees.retain(|w| !removed.contains(&w.path));
            let mut out = vec![Effect::LoadWorktrees];
            if app.todoist {
                out.push(Effect::LoadQueue);
            }
            out
        }
    }
}

fn scan(app: &mut App) -> Vec<Effect> {
    if app.prune_in_flight {
        return Vec::new();
    }
    app.prune_in_flight = true;
    app.scan_buffer.clear();
    vec![Effect::PruneScan]
}

fn on_key(app: &mut App, k: KeyEvent, now: &Zoned) -> Vec<Effect> {
    if k.code == KeyCode::Char('c') && k.modifiers.contains(KeyModifiers::CONTROL) {
        app.quit = true;
        return Vec::new();
    }
    if let Some(d) = app.dialogs.pop_front() {
        if let Some(d) = on_dialog_key(d, k) {
            app.dialogs.push_front(d);
        }
        return Vec::new();
    }
    if app.filtering {
        match k.code {
            KeyCode::Esc => {
                app.filtering = false;
                app.filter.clear();
            }
            KeyCode::Enter => app.filtering = false,
            KeyCode::Backspace => {
                app.filter.pop();
            }
            KeyCode::Char(c) => app.filter.push(c),
            _ => {}
        }
        app.select(0);
        return Vec::new();
    }
    let rows = app.row_count();
    match k.code {
        KeyCode::Esc if !app.filter.is_empty() => app.filter.clear(),
        KeyCode::Char('q') | KeyCode::Esc => match app.busy.clone() {
            Some(b) => app.push_log(
                now,
                Level::Warn,
                &format!("Wait: {b} is still running. Ctrl-C quits anyway."),
            ),
            None => app.quit = true,
        },
        KeyCode::Char(c @ '1'..='4') => app.pane = PANES[(c as usize) - ('1' as usize)],
        KeyCode::Tab => app.pane = PANES[(app.pane.index() + 1) % PANES.len()],
        KeyCode::BackTab => app.pane = PANES[(app.pane.index() + PANES.len() - 1) % PANES.len()],
        KeyCode::Down | KeyCode::Char('j') => {
            app.select((app.selected() + 1).min(rows.saturating_sub(1)));
        }
        KeyCode::Up | KeyCode::Char('k') => app.select(app.selected().saturating_sub(1)),
        KeyCode::Home | KeyCode::Char('g') => app.select(0),
        KeyCode::End | KeyCode::Char('G') => app.select(rows.saturating_sub(1)),
        KeyCode::Char('?') => app.dialogs.push_back(Dialog::Help),
        KeyCode::Char('t') => {
            if !app.todoist {
                app.push_log(
                    now,
                    Level::Warn,
                    "Todoist is not configured, the queue timer stays off.",
                );
                return Vec::new();
            }
            if let Some(why) = app.todoist_locked.clone() {
                app.push_log(
                    now,
                    Level::Warn,
                    &format!("The queue timer stays off: {why}"),
                );
                return Vec::new();
            }
            app.dispatch_on = !app.dispatch_on;
            if app.dispatch_on {
                return update(app, Action::PollTimer, now);
            }
            app.next_poll = None;
        }
        KeyCode::Char('T') => {
            app.prune_on = !app.prune_on;
            if app.prune_on {
                return update(app, Action::PruneTimer, now);
            }
            app.next_prune = None;
        }
        KeyCode::Char('r') => {
            return match app.pane {
                Pane::Worktrees => vec![Effect::LoadWorktrees],
                Pane::Queue => vec![Effect::LoadQueue],
                Pane::Prune => scan(app),
                Pane::Log => Vec::new(),
            };
        }
        _ => return pane_key(app, k, now),
    }
    Vec::new()
}

fn pane_key(app: &mut App, k: KeyEvent, now: &Zoned) -> Vec<Effect> {
    let i = app.selected();
    match (app.pane, k.code) {
        (Pane::Worktrees, KeyCode::Char('/')) => {
            app.filtering = true;
            Vec::new()
        }
        (Pane::Worktrees, KeyCode::Enter) => match app.visible_worktrees().get(i) {
            Some(w) => vec![Effect::Open((*w).clone())],
            None => Vec::new(),
        },
        (Pane::Worktrees, KeyCode::Char('d')) => {
            match app.visible_worktrees().get(i).map(|w| (*w).clone()) {
                Some(w) if w.is_main => {
                    app.push_log(now, Level::Warn, "wt never removes a main worktree.");
                    Vec::new()
                }
                Some(w) => {
                    let label = format!("deleting {}", w.display_name());
                    app.start(&label, Effect::Delete(w), now)
                }
                None => Vec::new(),
            }
        }
        (Pane::Worktrees, KeyCode::Char('c')) => app.start("create", Effect::Create, now),
        (Pane::Worktrees, KeyCode::Char('a')) => app.start("agent", Effect::Agent, now),
        (Pane::Queue, KeyCode::Char('s')) => match app.queue.get(i).map(|q| q.task.id.clone()) {
            Some(id) => app.start("starting a task", Effect::StartTask(Some(id)), now),
            None => Vec::new(),
        },
        (Pane::Queue, KeyCode::Char('c')) => match app.queue.get(i).map(|q| q.task.id.clone()) {
            Some(id) => app.start("reading the chain", Effect::Chain(id), now),
            None => Vec::new(),
        },
        (Pane::Queue, KeyCode::Char('S')) if app.todoist => {
            app.start("starting a task", Effect::StartTask(None), now)
        }
        (Pane::Prune, KeyCode::Char('p')) => match app.selected_candidate().cloned() {
            Some(c) => {
                let label = format!("pruning {}", c.wt.display_name());
                app.start(&label, Effect::PruneOne(Box::new(c)), now)
            }
            None => Vec::new(),
        },
        (Pane::Prune, KeyCode::Char('P')) if !app.candidates.is_empty() => {
            let all = app.candidates.clone();
            app.start("pruning", Effect::PruneAll(all), now)
        }
        (Pane::Prune, KeyCode::Char('x')) => {
            if i < app.candidates.len() {
                app.candidates.remove(i);
            }
            Vec::new()
        }
        (Pane::Prune, KeyCode::Char('b')) => {
            app.start("pruning a branch", Effect::PruneBranch, now)
        }
        _ => Vec::new(),
    }
}

/// Handles a key in the front dialog. `None` closes it.
fn on_dialog_key(d: Dialog, k: KeyEvent) -> Option<Dialog> {
    match d {
        Dialog::Help => None,
        Dialog::Confirm {
            question,
            note,
            default,
            reply,
        } => {
            let answer = match k.code {
                KeyCode::Char('y' | 'Y') => Answer::Yes,
                KeyCode::Enter if default => Answer::Yes,
                KeyCode::Char('n' | 'N') | KeyCode::Enter => Answer::No,
                KeyCode::Esc => Answer::Cancel,
                _ => {
                    return Some(Dialog::Confirm {
                        question,
                        note,
                        default,
                        reply,
                    });
                }
            };
            let _ = reply.send(answer);
            None
        }
        Dialog::Select {
            title,
            options,
            mut selected,
            reply,
        } => {
            match k.code {
                KeyCode::Enter => {
                    let _ = reply.send(Some(selected));
                    return None;
                }
                KeyCode::Esc => {
                    let _ = reply.send(None);
                    return None;
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    selected = (selected + 1).min(options.len().saturating_sub(1));
                }
                KeyCode::Up | KeyCode::Char('k') => selected = selected.saturating_sub(1),
                _ => {}
            }
            Some(Dialog::Select {
                title,
                options,
                selected,
                reply,
            })
        }
        Dialog::Input {
            title,
            mut value,
            reply,
        } => {
            match k.code {
                KeyCode::Enter => {
                    let _ = reply.send(Some(value));
                    return None;
                }
                KeyCode::Esc => {
                    let _ = reply.send(None);
                    return None;
                }
                KeyCode::Char('u') if k.modifiers.contains(KeyModifiers::CONTROL) => value.clear(),
                KeyCode::Backspace => {
                    value.pop();
                }
                KeyCode::Char(c) => value.push(c),
                _ => {}
            }
            Some(Dialog::Input {
                title,
                value,
                reply,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    fn now() -> Zoned {
        "2026-12-15T14:00[Europe/Paris]".parse().unwrap()
    }

    fn key(c: KeyCode) -> Action {
        Action::Key(KeyEvent::from(c))
    }

    fn app() -> App {
        App::new(
            PathBuf::from("/"),
            true,
            true,
            Duration::from_secs(600),
            Duration::from_secs(300),
        )
    }

    fn wt(repo: &str, branch: &str) -> Worktree {
        Worktree {
            path: PathBuf::from(format!("/d/{repo}-{branch}")),
            branch: Some(branch.into()),
            is_main: false,
            prunable: false,
            repo_root: PathBuf::from(format!("/d/{repo}")),
        }
    }

    #[test]
    fn a_prune_pass_runs_while_a_dialog_waits_and_never_doubles() {
        let mut a = app();
        let (tx, rx) = mpsc::channel();
        update(
            &mut a,
            Action::Ask(Dialog::Confirm {
                question: "Remove?".into(),
                note: None,
                default: true,
                reply: tx,
            }),
            &now(),
        );
        assert_eq!(
            update(&mut a, Action::PruneTimer, &now()),
            vec![Effect::PruneScan]
        );
        assert_eq!(update(&mut a, Action::PruneTimer, &now()), vec![]);
        assert_eq!(
            a.next_prune.as_ref().unwrap().strftime("%H:%M").to_string(),
            "14:05"
        );
        update(&mut a, Action::PruneDone, &now());
        assert_eq!(
            update(&mut a, Action::PruneTimer, &now()),
            vec![Effect::PruneScan]
        );
        assert_eq!(a.dialogs.len(), 1);
        update(&mut a, key(KeyCode::Char('y')), &now());
        assert_eq!(rx.recv().unwrap(), Answer::Yes);
        assert!(a.dialogs.is_empty());
    }

    #[test]
    fn poll_is_guarded_and_off_when_toggled() {
        let mut a = app();
        assert_eq!(
            update(&mut a, Action::PollTimer, &now()),
            vec![Effect::Poll]
        );
        assert_eq!(update(&mut a, Action::PollTimer, &now()), vec![]);
        assert_eq!(
            update(&mut a, Action::PollDone, &now()),
            vec![Effect::LoadQueue, Effect::LoadWorktrees]
        );
        update(&mut a, key(KeyCode::Char('t')), &now());
        assert!(!a.dispatch_on);
        assert_eq!(update(&mut a, Action::PollTimer, &now()), vec![]);
    }

    #[test]
    fn the_note_goes_with_the_next_confirm_and_esc_cancels() {
        let mut a = app();
        update(&mut a, Action::Note("app/x".into(), "card".into()), &now());
        let (tx, rx) = mpsc::channel();
        update(
            &mut a,
            Action::Ask(Dialog::Confirm {
                question: "Remove?".into(),
                note: None,
                default: true,
                reply: tx,
            }),
            &now(),
        );
        assert!(
            matches!(&a.dialogs[0], Dialog::Confirm { note: Some((t, _)), .. } if t == "app/x")
        );
        update(&mut a, key(KeyCode::Esc), &now());
        assert_eq!(rx.recv().unwrap(), Answer::Cancel);
    }

    #[test]
    fn one_user_operation_at_a_time() {
        let mut a = app();
        a.worktrees = vec![wt("app", "x")];
        assert_eq!(
            update(&mut a, key(KeyCode::Char('d')), &now()),
            vec![Effect::Delete(wt("app", "x"))]
        );
        assert_eq!(update(&mut a, key(KeyCode::Char('c')), &now()), vec![]);
        assert!(
            a.log
                .last()
                .unwrap()
                .text
                .starts_with("Wait: deleting app/x")
        );
        let fx = update(
            &mut a,
            Action::Done {
                removed: vec![PathBuf::from("/d/app-x")],
            },
            &now(),
        );
        assert_eq!(a.worktrees, Vec::<Worktree>::new());
        assert_eq!(fx, vec![Effect::LoadWorktrees, Effect::LoadQueue]);
    }

    #[test]
    fn c_on_the_queue_reads_the_chain_of_the_selected_task() {
        let mut a = app();
        a.pane = Pane::Queue;
        a.queue = vec![QueueRow {
            task: Task {
                id: "T1".into(),
                ..Task::default()
            },
            due: true,
            repo: None,
            hold: None,
        }];
        assert_eq!(
            update(&mut a, key(KeyCode::Char('c')), &now()),
            vec![Effect::Chain("T1".into())]
        );
    }

    #[test]
    fn fuzzy_filter() {
        let mut a = app();
        a.worktrees = vec![
            wt("app", "login-fix"),
            wt("api", "export"),
            wt("web", "lgn"),
        ];
        for c in "/lgn".chars() {
            update(&mut a, key(KeyCode::Char(c)), &now());
        }
        let names: Vec<String> = a
            .visible_worktrees()
            .iter()
            .map(|w| w.display_name())
            .collect();
        assert_eq!(names, vec!["web/lgn", "app/login-fix"]);
        update(&mut a, key(KeyCode::Esc), &now());
        assert_eq!(a.visible_worktrees().len(), 3);
    }

    #[test]
    fn dismiss_and_streamed_candidates() {
        let mut a = app();
        a.pane = Pane::Prune;
        scan(&mut a);
        let m = Match {
            reason: crate::prune::Reason::Patch,
            base: "origin/main".into(),
            ahead: None,
            last_commit: None,
            dirty: Some(0),
            prs: None,
        };
        for b in ["a", "b"] {
            update(
                &mut a,
                Action::PruneFound(Box::new(Candidate {
                    wt: wt("app", b),
                    m: m.clone(),
                })),
                &now(),
            );
        }
        assert_eq!(a.candidates, Vec::<Candidate>::new());
        update(&mut a, Action::PruneDone, &now());
        assert_eq!(a.candidates.len(), 2);
        update(&mut a, key(KeyCode::Char('x')), &now());
        assert_eq!(a.candidates[0].wt.branch.as_deref(), Some("b"));

        scan(&mut a);
        update(
            &mut a,
            Action::PruneFound(Box::new(Candidate {
                wt: wt("app", "b"),
                m,
            })),
            &now(),
        );
        update(
            &mut a,
            Action::Done {
                removed: vec![wt("app", "b").path],
            },
            &now(),
        );
        update(&mut a, Action::PruneDone, &now());
        assert_eq!(a.candidates, Vec::<Candidate>::new());
    }

    #[test]
    fn q_waits_for_a_running_operation_and_ctrl_c_does_not() {
        let mut a = app();
        a.busy = Some("deleting app/x".into());
        update(&mut a, key(KeyCode::Char('q')), &now());
        assert!(!a.quit);
        update(
            &mut a,
            Action::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
            &now(),
        );
        assert!(a.quit);
    }
}
