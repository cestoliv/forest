//! The TUI model and its pure `update`. Every side effect comes back as an `Action`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use jiff::ZonedDateTime as Zoned;
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config as MatcherConfig, Matcher, Utf32Str};
use ratatui::layout::{Position, Rect};

use super::layout::{Border, PANES_MIN, Screen, fits_panes, screen};
use super::log::{Log, LogLine, Tag};
use super::sizes::{Sizes, Split};
use crate::config::TuiConfig;
use crate::git::{Worktree, basename};
use crate::prune::{Match, Outcome};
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
    /// `None`: no rule on this machine routes the task.
    pub repo: Option<String>,
    pub hold: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub wt: Worktree,
    pub m: Match,
}

/// What one repo shows: its worktrees, and the local name of its default branch.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepoRows {
    /// Its place in the config.
    pub order: usize,
    pub worktrees: Vec<Worktree>,
    pub default_branch: Option<String>,
}

/// A question from a flow that runs on a worker thread. The worker blocks until the
/// reply arrives. Dropping the sender reads as a cancel.
#[derive(Debug)]
pub enum Dialog {
    Confirm {
        question: String,
        /// A title, and details that scroll above the question.
        note: Option<(String, String)>,
        /// 0 yes, 1 no, 2 cancel.
        focus: usize,
        scroll: usize,
        /// The first question of a prune. A cancel answers it for the whole batch.
        batch: Option<u64>,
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
        /// 0 ok, 1 cancel.
        focus: usize,
        reply: Sender<Option<String>>,
    },
    Help {
        scroll: usize,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobKind {
    /// Flagged by a check: the signals are read again and the card is shown.
    Flagged,
    /// Named by the user: a fetch, then the card or the reasons against it.
    Named,
    /// Deleted from the worktree list, with no check.
    Plain,
}

/// One worktree to prune. The jobs of one `prune all` share a batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub id: u64,
    pub batch: u64,
    pub wt: Worktree,
    pub kind: JobKind,
}

impl Job {
    pub fn tag(&self) -> Tag {
        Tag {
            id: self.id,
            name: self.wt.display_name(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Running {
    pub job: Job,
    /// The live step, shown next to the worktree.
    pub step: String,
    started: Zoned,
    failed: bool,
}

#[derive(Debug)]
pub enum Action {
    Key(KeyEvent),
    Mouse(MouseEvent),
    Resize(u16, u16),
    PollTimer,
    PruneTimer,
    /// One repo is read, the others can still be loading.
    Repo(PathBuf, RepoRows),
    /// Every repo is read. Holds the ones that are still configured.
    WorktreesDone(Option<Vec<PathBuf>>),
    Queue(Result<Vec<QueueRow>, String>),
    QueueDone,
    PollDone,
    Usage(Snapshot),
    PruneFound(Box<Candidate>),
    PruneDone,
    Log(Level, String),
    /// A line, or the live step, of a prune or of the pull after it.
    JobLine(Tag, Level, String),
    JobStep(Tag, String),
    JobDone(u64, Outcome),
    PullDone,
    /// The branch the user typed, resolved to its worktree.
    PruneNamed(Worktree),
    Ask(Dialog),
    OpenDone,
    ViewSaved(TuiConfig),
    SizesSaved(Sizes),
    /// A user operation ended.
    Done,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    LoadWorktrees,
    LoadQueue,
    Poll,
    PruneScan,
    Open(Worktree),
    Create,
    Agent,
    StartTask(Option<String>),
    Chain(String),
    /// Asks for a branch name, then sends `PruneNamed`.
    AskBranch,
    Prune(Box<Job>),
    /// Fast-forwards the main worktree of a repo.
    Pull(Tag, PathBuf),
    SaveView(TuiConfig),
    SaveSizes(Sizes),
}

/// The left button is down on a border.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Drag {
    pub split: Split,
    /// From the start of the second side to the pointer.
    grab: i32,
    moved: bool,
}

/// A background read. A request that comes during one runs again after it, so the last
/// result is never older than the last request.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Load {
    #[default]
    Idle,
    Busy,
    Again,
}

impl Load {
    fn request(&mut self, e: Effect) -> Vec<Effect> {
        if *self == Self::Idle {
            *self = Self::Busy;
            return vec![e];
        }
        *self = Self::Again;
        Vec::new()
    }
    fn done(&mut self, e: Effect) -> Vec<Effect> {
        let again = *self == Self::Again;
        *self = Self::Idle;
        if again { self.request(e) } else { Vec::new() }
    }
}

#[derive(Debug)]
#[expect(clippy::struct_excessive_bools, reason = "independent UI flags")]
pub struct App {
    pub pane: Pane,
    pub panes: bool,
    pub hide_default: bool,
    pub sizes: Sizes,
    /// The last sizes sent to the state file. A failed save counts, or it would loop.
    saved_sizes: Sizes,
    saving_sizes: bool,
    pub drag: Option<Drag>,
    /// The border that the arrow keys move, while the resize keys are on.
    pub resizing: Option<Split>,
    /// The terminal, for the mouse and the scroll bounds.
    pub area: Rect,
    selected: [usize; 4],
    offset: [usize; 4],
    pub cwd: PathBuf,
    repos: BTreeMap<PathBuf, RepoRows>,
    pub queue: Vec<QueueRow>,
    pub queue_error: Option<String>,
    pub candidates: Vec<Candidate>,
    /// What the running check found, and what was removed since it started.
    found: BTreeSet<PathBuf>,
    gone: BTreeSet<PathBuf>,
    pub log: Log,
    pub prune_log: Log,
    pub dialogs: VecDeque<Dialog>,
    /// When the front dialog appeared.
    dialog_since: Option<Zoned>,
    pub jobs: Vec<Running>,
    next_id: u64,
    cancelled: BTreeSet<u64>,
    to_pull: BTreeSet<PathBuf>,
    pulls: usize,
    opens: usize,
    saving: bool,
    pub quitting: bool,
    worktrees_load: Load,
    queue_load: Load,
    pub worktrees_ready: bool,
    pub queue_ready: bool,
    prune_ready: bool,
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

const WHEEL: isize = 3;
/// A confirm that appears under a key the user already pressed must not take that key.
const CONFIRM_GUARD_MS: i64 = 250;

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
            panes: false,
            hide_default: false,
            sizes: Sizes::default(),
            saved_sizes: Sizes::default(),
            saving_sizes: false,
            drag: None,
            resizing: None,
            area: Rect::new(0, 0, 80, 24),
            selected: [0; 4],
            offset: [0; 4],
            cwd,
            repos: BTreeMap::new(),
            queue: Vec::new(),
            queue_error: None,
            candidates: Vec::new(),
            found: BTreeSet::new(),
            gone: BTreeSet::new(),
            log: Log::default(),
            prune_log: Log::default(),
            dialogs: VecDeque::new(),
            dialog_since: None,
            jobs: Vec::new(),
            next_id: 1,
            cancelled: BTreeSet::new(),
            to_pull: BTreeSet::new(),
            pulls: 0,
            opens: 0,
            saving: false,
            quitting: false,
            worktrees_load: Load::Idle,
            queue_load: Load::Idle,
            worktrees_ready: false,
            queue_ready: false,
            prune_ready: false,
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

    /// Starts with the sizes of the last run.
    pub fn restore_sizes(&mut self, sizes: Sizes) {
        self.sizes = sizes;
        self.saved_sizes = sizes;
    }

    /// The first loads.
    pub fn start_effects(&mut self) -> Vec<Effect> {
        self.reload()
    }

    fn reload(&mut self) -> Vec<Effect> {
        let mut out = self.worktrees_load.request(Effect::LoadWorktrees);
        out.extend(self.reload_queue());
        out
    }

    fn reload_queue(&mut self) -> Vec<Effect> {
        if self.todoist {
            self.queue_load.request(Effect::LoadQueue)
        } else {
            Vec::new()
        }
    }

    pub fn is_loading(&self) -> bool {
        self.worktrees_load != Load::Idle || self.queue_load != Load::Idle
    }

    pub fn is_default(&self, w: &Worktree) -> bool {
        self.repos
            .get(&w.repo_root)
            .is_some_and(|r| w.branch.is_some() && r.default_branch == w.branch)
    }

    /// Every worktree the default-branch setting keeps, in config order.
    fn worktrees(&self) -> Vec<&Worktree> {
        let mut repos: Vec<&RepoRows> = self.repos.values().collect();
        repos.sort_by_key(|r| r.order);
        repos
            .into_iter()
            .flat_map(|r| &r.worktrees)
            .filter(|w| !(self.hide_default && self.is_default(w)))
            .collect()
    }

    /// The worktree count before the filter.
    pub fn unfiltered_count(&self) -> usize {
        self.worktrees().len()
    }

    /// The worktrees the filter keeps, best match first when filtering.
    pub fn visible_worktrees(&self) -> Vec<&Worktree> {
        if self.filter.is_empty() {
            return self.worktrees();
        }
        let pattern = Pattern::parse(&self.filter, CaseMatching::Ignore, Normalization::Smart);
        let mut matcher = Matcher::new(MatcherConfig::DEFAULT.match_paths());
        let mut buf = Vec::new();
        let mut scored: Vec<(u32, &Worktree)> = self
            .worktrees()
            .into_iter()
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

    pub fn rows(&self, p: Pane) -> usize {
        match p {
            Pane::Worktrees => self.visible_worktrees().len(),
            Pane::Queue => self.queue.len(),
            Pane::Prune => self.candidates.len(),
            Pane::Log => 0,
        }
    }

    pub fn selected(&self, p: Pane) -> usize {
        self.selected[p.index()].min(self.rows(p).saturating_sub(1))
    }

    /// The first row a list shows.
    pub fn offset(&self, p: Pane, height: u16) -> usize {
        self.offset[p.index()].min(self.rows(p).saturating_sub(usize::from(height)))
    }

    pub fn selected_candidate(&self) -> Option<&Candidate> {
        self.candidates.get(self.selected(Pane::Prune))
    }

    pub fn job_of(&self, path: &Path) -> Option<&Running> {
        self.jobs.iter().find(|j| j.job.wt.path == path)
    }

    /// The question on screen. One that arrives while the user types a filter waits.
    pub fn dialog(&self) -> Option<&Dialog> {
        self.dialogs.front().filter(|_| !self.filtering)
    }

    fn screen(&self) -> Screen {
        screen(self, self.area)
    }

    fn list_height(&self, p: Pane) -> usize {
        self.screen()
            .pane(p)
            .map_or(1, |b| usize::from(b.list.height).max(1))
    }

    /// Selects a row and scrolls it into view.
    fn select(&mut self, p: Pane, i: usize) {
        let i = i.min(self.rows(p).saturating_sub(1));
        let h = self.list_height(p);
        let first = self.offset[p.index()].clamp((i + 1).saturating_sub(h), i);
        self.selected[p.index()] = i;
        self.offset[p.index()] = first;
    }

    /// What identifies the selected row, whatever its place in the list.
    fn selected_key(&self, p: Pane) -> Option<String> {
        let i = self.selected(p);
        self.keys(p).into_iter().nth(i)
    }

    fn keys(&self, p: Pane) -> Vec<String> {
        let path = |w: &Worktree| w.path.display().to_string();
        match p {
            Pane::Worktrees => self.visible_worktrees().into_iter().map(path).collect(),
            Pane::Queue => self.queue.iter().map(|q| q.task.id.clone()).collect(),
            Pane::Prune => self.candidates.iter().map(|c| path(&c.wt)).collect(),
            Pane::Log => Vec::new(),
        }
    }

    /// Changes the lists and keeps the same items selected: a row that a prune removes
    /// must not move the selection to another worktree.
    fn change(&mut self, f: impl FnOnce(&mut Self)) {
        let lists = [Pane::Worktrees, Pane::Queue, Pane::Prune];
        let before = lists.map(|p| self.selected_key(p));
        f(self);
        for (p, key) in lists.into_iter().zip(before) {
            let Some(key) = key else { continue };
            let now = self.keys(p).iter().position(|k| *k == key);
            if let Some(i) = now
                && i != self.selected[p.index()]
            {
                self.select(p, i);
            }
        }
    }

    fn say(&mut self, now: &Zoned, level: Level, text: &str) {
        push(&mut self.log, now, level, text, None);
    }

    fn prune_say(&mut self, now: &Zoned, tag: &Tag, level: Level, text: &str) {
        push(&mut self.prune_log, now, level, text, Some(tag));
    }

    /// What a quit waits for. Reads do not count.
    pub fn work(&self) -> usize {
        self.jobs.len()
            + self.pulls
            + self.opens
            + usize::from(self.busy.is_some())
            + usize::from(self.poll_in_flight)
            + usize::from(self.saving)
            + usize::from(self.saving_sizes)
    }

    fn start(&mut self, label: &str, effect: Effect, now: &Zoned) -> Vec<Effect> {
        if let Some(b) = &self.busy {
            let msg = format!("Wait: {b} is still running.");
            self.say(now, Level::Warn, &msg);
            return Vec::new();
        }
        self.busy = Some(label.to_string());
        vec![effect]
    }

    /// Starts one job per worktree, as one batch. A worktree with a running job is skipped.
    fn prune(&mut self, items: Vec<Worktree>, kind: JobKind, now: &Zoned) -> Vec<Effect> {
        let batch = self.next_id;
        let mut out = Vec::new();
        for wt in items {
            if self.job_of(&wt.path).is_some() {
                let msg = format!("{} is already being pruned.", wt.display_name());
                self.say(now, Level::Warn, &msg);
                continue;
            }
            let job = Job {
                id: self.next_id,
                batch,
                wt,
                kind,
            };
            self.next_id += 1;
            self.prune_say(now, &job.tag(), Level::Info, "Prune started");
            self.jobs.push(Running {
                job: job.clone(),
                step: "waiting".into(),
                started: now.clone(),
                failed: false,
            });
            out.push(Effect::Prune(Box::new(job)));
        }
        out
    }

    fn job_done(&mut self, id: u64, outcome: Outcome, now: &Zoned) -> Vec<Effect> {
        let Some(i) = self.jobs.iter().position(|j| j.job.id == id) else {
            return Vec::new();
        };
        let r = self.jobs.remove(i);
        let secs = now.timestamp().as_second() - r.started.timestamp().as_second();
        let name = r.job.wt.display_name();
        let (level, text) = match outcome {
            Outcome::Removed => (Level::Ok, format!("✓ Pruned in {secs} s")),
            _ if r.failed => (Level::Error, "✗ Failed, the worktree stays".into()),
            Outcome::Declined => (Level::Info, "Kept".into()),
            Outcome::Cancelled => (Level::Info, "Cancelled, the worktree stays".into()),
        };
        self.prune_say(now, &r.job.tag(), level, &text);
        self.say(now, level, &format!("{name}: {text}"));

        let repo = r.job.wt.repo_root.clone();
        let mut out = Vec::new();
        if outcome == Outcome::Removed {
            let path = &r.job.wt.path;
            self.gone.insert(path.clone());
            self.change(|a| {
                a.candidates.retain(|c| c.wt.path != *path);
                for rows in a.repos.values_mut() {
                    rows.worktrees.retain(|w| w.path != *path);
                }
            });
            if r.job.kind != JobKind::Plain {
                self.to_pull.insert(repo.clone());
            }
            out.extend(self.reload());
        }
        // One pull per repo, after the last of its prunes.
        if !self.jobs.iter().any(|j| j.job.wt.repo_root == repo) && self.to_pull.remove(&repo) {
            let tag = Tag {
                id: self.next_id,
                name: format!("{} pull", basename(&repo)),
            };
            self.next_id += 1;
            self.pulls += 1;
            out.push(Effect::Pull(tag, repo));
        }
        out
    }

    fn save_view(&mut self) -> Vec<Effect> {
        if self.saving {
            return Vec::new();
        }
        self.saving = true;
        vec![Effect::SaveView(self.view_config())]
    }

    /// Saves the sizes once the user let go of the border.
    fn save_sizes(&mut self) -> Vec<Effect> {
        if self.drag.is_some() || self.saving_sizes || self.sizes == self.saved_sizes {
            return Vec::new();
        }
        self.saving_sizes = true;
        vec![Effect::SaveSizes(self.sizes)]
    }

    fn end_resize(&mut self) -> Vec<Effect> {
        self.drag = None;
        self.resizing = None;
        self.save_sizes()
    }

    /// Moves a border, within its limits, so that its first side takes `cells`.
    fn move_border(&mut self, b: &Border, cells: i32) {
        let cells = cells.clamp(i32::from(b.range.0), i32::from(b.range.1));
        let cells = u16::try_from(cells).unwrap_or(b.at);
        if cells != b.at {
            self.sizes.set(b.split, cells, b.total);
            self.refit();
        }
    }

    /// After a change of size: keeps each selected row in view, and the resize keys on a
    /// border that is still on screen.
    fn refit(&mut self) {
        for p in PANES {
            self.select(p, self.selected(p));
        }
        if self.resizing.is_some() {
            self.resizing = self.screen().active.map(|b| b.split);
        }
    }

    fn view_config(&self) -> TuiConfig {
        TuiConfig {
            panes: self.panes,
            hide_default_branch: self.hide_default,
        }
    }

    /// Quits now, or once the running work ends. An open question reads as a cancel, so
    /// nothing the user did not confirm is removed.
    fn ask_quit(&mut self, now: &Zoned) -> Vec<Effect> {
        let out = self.end_resize();
        if self.work() == 0 {
            self.quit = true;
            return out;
        }
        self.quitting = true;
        self.dialogs.clear();
        self.say(
            now,
            Level::Warn,
            "wt quits when the running work ends. Esc stays, Ctrl-C quits now.",
        );
        out
    }
}

fn push(log: &mut Log, now: &Zoned, level: Level, text: &str, tag: Option<&Tag>) {
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        log.push(LogLine {
            at: now.strftime("%H:%M:%S").to_string(),
            level,
            text: line.to_string(),
            tag: tag.cloned(),
        });
    }
}

fn after(now: &Zoned, d: Duration) -> Option<Zoned> {
    now.checked_add(jiff::SignedDuration::try_from(d).ok()?)
        .ok()
}

pub fn update(app: &mut App, action: Action, now: &Zoned) -> Vec<Effect> {
    let mut out = apply(app, action, now);
    if app.quitting && app.work() == 0 {
        // A resize that is still open is saved first, and its end comes back here.
        out.extend(app.end_resize());
        app.quit = app.work() == 0;
    }
    out
}

fn apply(app: &mut App, action: Action, now: &Zoned) -> Vec<Effect> {
    match action {
        Action::Key(k) => return on_key(app, k, now),
        Action::Mouse(m) => return on_mouse(app, m, now),
        Action::Resize(w, h) => {
            app.area = Rect::new(0, 0, w, h);
            app.refit();
            return app.save_sizes();
        }
        Action::PollTimer => {
            app.next_poll = after(now, app.poll_every);
            if app.dispatch_on && !app.poll_in_flight && !app.quitting {
                app.poll_in_flight = true;
                return vec![Effect::Poll];
            }
        }
        Action::PruneTimer => {
            app.next_prune = after(now, app.prune_every);
            if app.prune_on && !app.quitting {
                return scan(app);
            }
        }
        // On the first load the selection stays at the top, whichever repo answers first.
        Action::Repo(root, rows) if !app.worktrees_ready && app.selected == [0; 4] => {
            app.repos.insert(root, rows);
        }
        Action::Repo(root, rows) => app.change(|a| {
            a.repos.insert(root, rows);
        }),
        Action::WorktreesDone(roots) => {
            if let Some(roots) = roots {
                app.change(|a| a.repos.retain(|r, _| roots.contains(r)));
            }
            app.worktrees_ready = true;
            return app.worktrees_load.done(Effect::LoadWorktrees);
        }
        Action::Queue(r) => {
            app.queue_ready = true;
            match r {
                Ok(q) => {
                    app.change(|a| a.queue = q);
                    app.queue_error = None;
                }
                Err(e) => app.queue_error = Some(e),
            }
        }
        Action::QueueDone => {
            app.queue_ready = true;
            return app.queue_load.done(Effect::LoadQueue);
        }
        Action::PollDone => {
            app.poll_in_flight = false;
            return app.reload();
        }
        Action::Usage(u) => app.usage = Some(u),
        Action::Log(level, text) => app.say(now, level, &text),
        Action::Ask(d) => {
            let refused = app.quitting
                || matches!(&d, Dialog::Confirm { batch: Some(b), .. } if app.cancelled.contains(b));
            if !refused {
                if app.dialogs.is_empty() {
                    app.dialog_since = Some(now.clone());
                }
                app.dialogs.push_back(d);
            }
        }
        Action::OpenDone => app.opens = app.opens.saturating_sub(1),
        Action::ViewSaved(saved) => {
            app.saving = false;
            if saved != app.view_config() {
                return app.save_view();
            }
        }
        Action::SizesSaved(saved) => {
            app.saving_sizes = false;
            app.saved_sizes = saved;
            return app.save_sizes();
        }
        Action::Done => {
            app.busy = None;
            return app.reload();
        }
        prune => return apply_prune(app, prune, now),
    }
    Vec::new()
}

/// What the check and the prune jobs send back.
fn apply_prune(app: &mut App, action: Action, now: &Zoned) -> Vec<Effect> {
    match action {
        Action::PruneFound(c) => prune_found(app, *c),
        Action::PruneDone => {
            app.prune_in_flight = false;
            app.prune_ready = true;
            let found = std::mem::take(&mut app.found);
            app.change(|a| a.candidates.retain(|c| found.contains(&c.wt.path)));
            let n = app.candidates.len();
            if n > 0 {
                app.say(
                    now,
                    Level::Info,
                    &format!("{n} worktree(s) to prune. Press 3 to review them."),
                );
            }
        }
        Action::JobLine(tag, level, text) => {
            if level == Level::Error
                && let Some(j) = app.jobs.iter_mut().find(|j| j.job.id == tag.id)
            {
                j.failed = true;
            }
            app.prune_say(now, &tag, level, &text);
        }
        Action::JobStep(tag, text) => {
            if let Some(j) = app.jobs.iter_mut().find(|j| j.job.id == tag.id) {
                j.step.clone_from(&text);
            }
            app.prune_say(now, &tag, Level::Dim, &text);
        }
        Action::JobDone(id, outcome) => return app.job_done(id, outcome, now),
        Action::PullDone => {
            app.pulls = app.pulls.saturating_sub(1);
            return app.reload();
        }
        Action::PruneNamed(w) => return app.prune(vec![w], JobKind::Named, now),
        _ => {}
    }
    Vec::new()
}

fn scan(app: &mut App) -> Vec<Effect> {
    if app.prune_in_flight {
        return Vec::new();
    }
    app.prune_in_flight = true;
    app.found.clear();
    app.gone.clear();
    vec![Effect::PruneScan]
}

/// Shows a match at once. The branch of a worktree that a prune removed during the check
/// still reads as merged.
fn prune_found(app: &mut App, c: Candidate) {
    if app.gone.contains(&c.wt.path) {
        return;
    }
    app.found.insert(c.wt.path.clone());
    // The checks end in any order: a sorted list does not shuffle from one check to the next.
    let put = |a: &mut App| {
        a.candidates.retain(|x| x.wt.path != c.wt.path);
        let at = a.candidates.partition_point(|x| x.wt.path < c.wt.path);
        a.candidates.insert(at, c);
    };
    // Until a first check ends, an untouched selection stays at the top.
    if !app.prune_ready && app.selected[Pane::Prune.index()] == 0 {
        put(app);
    } else {
        app.change(put);
    }
}

fn on_mouse(app: &mut App, m: MouseEvent, now: &Zoned) -> Vec<Effect> {
    let at = Position::new(m.column, m.row);
    if let Some(d) = app.drag {
        match m.kind {
            MouseEventKind::Drag(MouseButton::Left) => {
                drag_to(app, d, at);
                return Vec::new();
            }
            MouseEventKind::Up(MouseButton::Left) => {
                // A press that never moved is a click on the frame of a pane.
                let s = app.screen();
                if let Some(b) = s.panes.iter().find(|b| !d.moved && b.outer.contains(at)) {
                    app.pane = b.pane;
                }
                app.drag = None;
                return app.save_sizes();
            }
            _ => {}
        }
    }
    let wheel = match m.kind {
        MouseEventKind::ScrollDown => WHEEL,
        MouseEventKind::ScrollUp => -WHEEL,
        MouseEventKind::Down(MouseButton::Left) => 0,
        _ => return Vec::new(),
    };
    let s = app.screen();
    if let Some(b) = &s.dialog {
        if wheel != 0 {
            scroll_dialog(app, wheel, b.scroll, b.max_scroll);
        } else if let Some(i) = b.buttons.iter().position(|p| p.rect.contains(at)) {
            answer(app, Click::Button(i), now);
        } else if let Some((r, first)) = b.options.filter(|(r, _)| r.contains(at)) {
            answer(app, Click::Option(first + usize::from(at.y - r.y)), now);
        }
        return Vec::new();
    }
    let hit = s.panes.iter().find(|b| b.outer.contains(at));
    if wheel != 0 {
        if let Some(b) = hit {
            if let Some(r) = b.log.filter(|r| b.pane == Pane::Log || r.contains(at)) {
                log_of(app, b.pane).scroll(wheel, r);
            } else {
                let first = app.offset(b.pane, b.list.height);
                let last = app.rows(b.pane).saturating_sub(usize::from(b.list.height));
                app.offset[b.pane.index()] = first.saturating_add_signed(wheel).min(last);
            }
        }
        return Vec::new();
    }
    let key = |ps: &[super::layout::Placed]| {
        ps.iter()
            .find(|p| p.rect.contains(at))
            .and_then(|p| p.chip.key)
    };
    if let Some(k) = key(&s.keys) {
        return on_key(app, k, now);
    }
    // Any other click ends the typing, or its key would land in the filter.
    if app.filtering {
        app.filtering = false;
        app.dialog_since = Some(now.clone());
    }
    if let Some(b) = s.borders.iter().find(|b| b.rect.contains(at)) {
        app.drag = Some(Drag {
            split: b.split,
            grab: pointer(b, at) - i32::from(b.at),
            moved: false,
        });
        app.resizing = app.resizing.map(|_| b.split);
        return Vec::new();
    }
    let mut out = app.end_resize();
    if let Some(k) = key(&s.tabs).or_else(|| key(&s.header)) {
        out.extend(on_key(app, k, now));
        return out;
    }
    if let Some(b) = hit {
        app.pane = b.pane;
        if b.list.contains(at) {
            let row = app.offset(b.pane, b.list.height) + usize::from(at.y - b.list.y);
            if row < app.rows(b.pane) {
                app.select(b.pane, row);
            }
        }
    }
    out
}

/// How far the pointer is from the start of the first side.
fn pointer(b: &Border, at: Position) -> i32 {
    i32::from(if b.vertical { at.x } else { at.y }) - i32::from(b.start)
}

fn drag_to(app: &mut App, d: Drag, at: Position) {
    let Some(b) = app.screen().active else { return };
    app.drag = Some(Drag { moved: true, ..d });
    app.move_border(&b, pointer(&b, at) - d.grab);
}

fn log_of(app: &mut App, p: Pane) -> &mut Log {
    if p == Pane::Log {
        &mut app.log
    } else {
        &mut app.prune_log
    }
}

fn on_key(app: &mut App, k: KeyEvent, now: &Zoned) -> Vec<Effect> {
    if k.code == KeyCode::Char('c') && k.modifiers.contains(KeyModifiers::CONTROL) {
        if app.quitting {
            app.quit = true;
            return Vec::new();
        }
        return app.ask_quit(now);
    }
    if app.dialog().is_some() {
        on_dialog_key(app, k, now);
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
        if !app.filtering {
            app.dialog_since = Some(now.clone());
        }
        app.select(Pane::Worktrees, 0);
        return Vec::new();
    }
    if app.resizing.is_some() {
        return resize_key(app, k.code);
    }
    if move_key(app, k.code) {
        return Vec::new();
    }
    match k.code {
        KeyCode::Esc if app.quitting => {
            app.quitting = false;
            app.say(now, Level::Info, "wt stays open.");
        }
        KeyCode::Esc if !app.filter.is_empty() => app.change(|a| a.filter.clear()),
        KeyCode::Char('q') | KeyCode::Esc => return app.ask_quit(now),
        KeyCode::Char(c @ '1'..='4') => app.pane = PANES[(c as usize) - ('1' as usize)],
        KeyCode::Tab => app.pane = PANES[(app.pane.index() + 1) % PANES.len()],
        KeyCode::BackTab => app.pane = PANES[(app.pane.index() + PANES.len() - 1) % PANES.len()],
        KeyCode::Char('?') => app.dialogs.push_back(Dialog::Help { scroll: 0 }),
        KeyCode::Char('v') => {
            app.panes = !app.panes;
            if app.panes && !fits_panes(app.area) {
                let (w, h) = PANES_MIN;
                let msg = format!(
                    "Panes need a terminal of {w}x{h}, this one is {}x{}. The tabs stay until it grows.",
                    app.area.width, app.area.height
                );
                app.say(now, Level::Warn, &msg);
            }
            app.refit();
            return app.save_view();
        }
        KeyCode::Char('w') => start_resize(app, now),
        KeyCode::Char('h') => {
            app.change(|a| a.hide_default = !a.hide_default);
            return app.save_view();
        }
        _ if app.quitting => app.say(
            now,
            Level::Warn,
            "wt is about to quit. Press Esc to stay, then try again.",
        ),
        KeyCode::Char('t') => return toggle_queue_timer(app, now),
        KeyCode::Char('T') => {
            app.prune_on = !app.prune_on;
            if app.prune_on {
                return apply(app, Action::PruneTimer, now);
            }
            app.next_prune = None;
        }
        KeyCode::Char('r') => {
            return match app.pane {
                Pane::Worktrees => app.worktrees_load.request(Effect::LoadWorktrees),
                Pane::Queue => app.reload_queue(),
                Pane::Prune => scan(app),
                Pane::Log => Vec::new(),
            };
        }
        _ => return pane_key(app, k, now),
    }
    Vec::new()
}

/// Turns the resize keys on, for a border of the focused pane.
fn start_resize(app: &mut App, now: &Zoned) {
    let own = match app.pane {
        Pane::Worktrees | Pane::Queue => Split::Left,
        Pane::Prune => Split::PruneLog,
        Pane::Log => Split::Right,
    };
    app.resizing = Some(own);
    app.refit();
    if app.resizing.is_none() {
        let (w, h) = PANES_MIN;
        let how = if app.panes {
            format!("The panes need a terminal of {w}x{h}.")
        } else {
            "Press v to show the panes.".into()
        };
        let text = format!("No border to move here. {how}");
        app.say(now, Level::Warn, &text);
    }
}

fn resize_key(app: &mut App, code: KeyCode) -> Vec<Effect> {
    let s = app.screen();
    let Some(b) = s.active else {
        return app.end_resize();
    };
    let next = |forward: bool| {
        let n = s.borders.len();
        let i = s.borders.iter().position(|x| *x == b).unwrap_or(0);
        Some(s.borders[(i + if forward { 1 } else { n - 1 }) % n].split)
    };
    let at = i32::from(b.at);
    match code {
        KeyCode::Tab => app.resizing = next(true),
        KeyCode::BackTab => app.resizing = next(false),
        KeyCode::Left | KeyCode::Char('h') if b.vertical => app.move_border(&b, at - 2),
        KeyCode::Right | KeyCode::Char('l') if b.vertical => app.move_border(&b, at + 2),
        KeyCode::Up | KeyCode::Char('k') if !b.vertical => app.move_border(&b, at - 1),
        KeyCode::Down | KeyCode::Char('j') if !b.vertical => app.move_border(&b, at + 1),
        KeyCode::Char('=') => {
            app.sizes = Sizes::default();
            app.refit();
        }
        KeyCode::Enter | KeyCode::Esc | KeyCode::Char('w' | 'q') => return app.end_resize(),
        _ => {}
    }
    Vec::new()
}

fn toggle_queue_timer(app: &mut App, now: &Zoned) -> Vec<Effect> {
    if !app.todoist {
        app.say(
            now,
            Level::Warn,
            "Todoist is not configured, the queue timer stays off.",
        );
        return Vec::new();
    }
    if let Some(why) = app.todoist_locked.clone() {
        app.say(
            now,
            Level::Warn,
            &format!("The queue timer stays off: {why}"),
        );
        return Vec::new();
    }
    app.dispatch_on = !app.dispatch_on;
    if app.dispatch_on {
        return apply(app, Action::PollTimer, now);
    }
    app.next_poll = None;
    Vec::new()
}

/// Moves in the focused list, or scrolls a log. In the prune pane, `J`, `K` and the page
/// keys go to its log.
fn move_key(app: &mut App, code: KeyCode) -> bool {
    let p = app.pane;
    let log = app.screen().log_area(p);
    let page = isize::try_from(log.height.max(2) - 1).unwrap_or(1);
    let by = match code {
        KeyCode::Char('J') => Some(1),
        KeyCode::Char('K') => Some(-1),
        KeyCode::PageDown => Some(page),
        KeyCode::PageUp => Some(-page),
        KeyCode::Down | KeyCode::Char('j') if p == Pane::Log => Some(1),
        KeyCode::Up | KeyCode::Char('k') if p == Pane::Log => Some(-1),
        _ => None,
    };
    if matches!(p, Pane::Prune | Pane::Log)
        && let Some(by) = by
    {
        log_of(app, p).scroll(by, log);
        return true;
    }
    let (i, last) = (app.selected(p), app.rows(p).saturating_sub(1));
    let page = app.list_height(p);
    match code {
        KeyCode::Home | KeyCode::Char('g') if p == Pane::Log => app.log.to_start(),
        KeyCode::End | KeyCode::Char('G') if p == Pane::Log => app.log.follow(),
        KeyCode::Down | KeyCode::Char('j') => app.select(p, i + 1),
        KeyCode::Up | KeyCode::Char('k') => app.select(p, i.saturating_sub(1)),
        KeyCode::Home | KeyCode::Char('g') => app.select(p, 0),
        KeyCode::End | KeyCode::Char('G') => app.select(p, last),
        KeyCode::PageDown => app.select(p, i + page),
        KeyCode::PageUp => app.select(p, i.saturating_sub(page)),
        _ => return false,
    }
    true
}

fn pane_key(app: &mut App, k: KeyEvent, now: &Zoned) -> Vec<Effect> {
    let i = app.selected(app.pane);
    match (app.pane, k.code) {
        (Pane::Worktrees, KeyCode::Char('/')) => {
            app.filtering = true;
            Vec::new()
        }
        (Pane::Worktrees, KeyCode::Enter) => {
            let Some(w) = app.visible_worktrees().get(i).map(|w| (*w).clone()) else {
                return Vec::new();
            };
            app.opens += 1;
            vec![Effect::Open(w)]
        }
        (Pane::Worktrees, KeyCode::Char('d')) => {
            match app.visible_worktrees().get(i).map(|w| (*w).clone()) {
                Some(w) if w.is_main => {
                    app.say(now, Level::Warn, "wt never removes a main worktree.");
                    Vec::new()
                }
                Some(w) => app.prune(vec![w], JobKind::Plain, now),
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
            Some(c) => app.prune(vec![c.wt], JobKind::Flagged, now),
            None => Vec::new(),
        },
        (Pane::Prune, KeyCode::Char('P')) => {
            let idle = app
                .candidates
                .iter()
                .filter(|c| app.job_of(&c.wt.path).is_none())
                .map(|c| c.wt.clone())
                .collect();
            app.prune(idle, JobKind::Flagged, now)
        }
        (Pane::Prune, KeyCode::Char('x')) => {
            if i < app.candidates.len() {
                app.candidates.remove(i);
            }
            Vec::new()
        }
        (Pane::Prune, KeyCode::Char('b')) => vec![Effect::AskBranch],
        _ => Vec::new(),
    }
}

/// How the user answers the front dialog.
enum Click {
    Button(usize),
    Option(usize),
}

/// A confirm that just appeared does not take an answer yet.
fn guarded(app: &App, now: &Zoned) -> bool {
    matches!(app.dialog(), Some(Dialog::Confirm { .. }))
        && app.dialog_since.as_ref().is_some_and(|t| {
            now.timestamp().as_millisecond() - t.timestamp().as_millisecond() < CONFIRM_GUARD_MS
        })
}

/// Answers the front dialog and closes it.
fn answer(app: &mut App, click: Click, now: &Zoned) {
    if guarded(app, now) {
        return;
    }
    let Some(d) = app.dialogs.pop_front() else {
        return;
    };
    app.dialog_since = Some(now.clone());
    match (d, click) {
        (Dialog::Confirm { reply, batch, .. }, Click::Button(i)) => {
            let a = [Answer::Yes, Answer::No, Answer::Cancel][i.min(2)];
            let _ = reply.send(a);
            if let (Answer::Cancel, Some(b)) = (a, batch) {
                app.cancelled.insert(b);
                app.dialogs
                    .retain(|d| !matches!(d, Dialog::Confirm { batch: Some(x), .. } if *x == b));
            }
        }
        (
            Dialog::Select {
                reply,
                options,
                selected,
                ..
            },
            c,
        ) => {
            let choice = match c {
                Click::Option(i) => Some(i),
                Click::Button(0) => Some(selected),
                Click::Button(_) => None,
            };
            let _ = reply.send(choice.filter(|i| *i < options.len()));
        }
        (Dialog::Input { reply, value, .. }, Click::Button(i)) => {
            let _ = reply.send((i == 0).then_some(value));
        }
        _ => {}
    }
}

fn scroll_dialog(app: &mut App, by: isize, from: usize, max: usize) {
    match app.dialogs.front_mut() {
        Some(Dialog::Confirm { scroll, .. } | Dialog::Help { scroll }) => {
            *scroll = from.saturating_add_signed(by).min(max);
        }
        Some(Dialog::Select {
            selected, options, ..
        }) => {
            *selected = selected
                .saturating_add_signed(by.signum())
                .min(options.len().saturating_sub(1));
        }
        _ => {}
    }
}

fn on_dialog_key(app: &mut App, k: KeyEvent, now: &Zoned) {
    let (scroll, max, page) = app
        .screen()
        .dialog
        .map_or((0, 0, 1), |b| (b.scroll, b.max_scroll, b.page.max(1)));
    let page = isize::try_from(page).unwrap_or(1);
    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
    let turn = |i: usize, n: usize, forward: bool| (i + if forward { 1 } else { n - 1 }) % n;
    let pressed = match app.dialogs.front_mut() {
        Some(Dialog::Confirm { focus, .. }) => match k.code {
            KeyCode::Char('y' | 'Y') => Some(0),
            KeyCode::Char('n' | 'N') => Some(1),
            KeyCode::Esc => Some(2),
            KeyCode::Enter => Some(*focus),
            KeyCode::Tab | KeyCode::Right => {
                *focus = turn(*focus, 3, true);
                None
            }
            KeyCode::BackTab | KeyCode::Left => {
                *focus = turn(*focus, 3, false);
                None
            }
            // With nothing to scroll, every arrow moves between the choices.
            KeyCode::Down if max == 0 => {
                *focus = turn(*focus, 3, true);
                None
            }
            KeyCode::Up if max == 0 => {
                *focus = turn(*focus, 3, false);
                None
            }
            _ => None,
        },
        Some(Dialog::Select {
            selected, options, ..
        }) => {
            let n = options.len().max(1);
            match k.code {
                KeyCode::Enter => Some(0),
                KeyCode::Esc => Some(1),
                KeyCode::Tab | KeyCode::Right => {
                    *selected = turn(*selected, n, true);
                    None
                }
                KeyCode::BackTab | KeyCode::Left => {
                    *selected = turn(*selected, n, false);
                    None
                }
                _ => None,
            }
        }
        Some(Dialog::Input { value, focus, .. }) => match k.code {
            KeyCode::Enter => Some(*focus),
            KeyCode::Esc => Some(1),
            KeyCode::Tab | KeyCode::BackTab | KeyCode::Left | KeyCode::Right => {
                *focus = 1 - *focus;
                None
            }
            KeyCode::Char('u') if ctrl => {
                value.clear();
                None
            }
            KeyCode::Backspace => {
                value.pop();
                None
            }
            KeyCode::Char(c) => {
                // Typing goes back to the text, so Enter submits it.
                *focus = 0;
                value.push(c);
                None
            }
            _ => None,
        },
        Some(Dialog::Help { .. }) => matches!(
            k.code,
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q' | '?')
        )
        .then_some(0),
        None => return,
    };
    if let Some(i) = pressed {
        answer(app, Click::Button(i), now);
        return;
    }
    if matches!(app.dialogs.front(), Some(Dialog::Input { .. })) {
        return;
    }
    let by = match k.code {
        KeyCode::Down | KeyCode::Char('j') => 1,
        KeyCode::Up | KeyCode::Char('k') => -1,
        KeyCode::PageDown => page,
        KeyCode::PageUp => -page,
        _ => return,
    };
    scroll_dialog(app, by, scroll, max);
}

#[cfg(test)]
pub mod testing {
    use super::*;

    pub fn wt(repo: &str, branch: &str, main: bool) -> Worktree {
        Worktree {
            path: PathBuf::from(format!("/d/{repo}-{branch}")),
            branch: Some(branch.into()),
            is_main: main,
            prunable: false,
            repo_root: PathBuf::from(format!("/d/{repo}")),
        }
    }

    pub fn candidate(repo: &str, branch: &str) -> Candidate {
        Candidate {
            wt: wt(repo, branch, false),
            m: Match {
                reason: crate::prune::Reason::Patch,
                base: "origin/main".into(),
                ahead: Some(0),
                last_commit: Some("2 days ago".into()),
                dirty: Some(0),
                prs: None,
            },
        }
    }

    /// Loads one repo whose default branch is `default`.
    pub fn load(app: &mut App, order: usize, repo: &str, default: &str, worktrees: Vec<Worktree>) {
        let rows = RepoRows {
            order,
            worktrees,
            default_branch: Some(default.into()),
        };
        app.repos.insert(PathBuf::from(format!("/d/{repo}")), rows);
        app.worktrees_ready = true;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::testing::{candidate, load};
    use super::*;
    use crate::tui::layout::Placed;

    fn now() -> Zoned {
        "2026-12-15T14:00[Europe/Paris]".parse().unwrap()
    }

    /// Past the guard of a confirm that appeared at `now()`.
    fn later() -> Zoned {
        after(&now(), Duration::from_secs(1)).unwrap()
    }

    fn key(c: KeyCode) -> Action {
        Action::Key(KeyEvent::from(c))
    }

    fn press(a: &mut App, c: char) -> Vec<Effect> {
        update(a, key(KeyCode::Char(c)), &later())
    }

    fn mouse(kind: MouseEventKind, x: u16, y: u16) -> Action {
        Action::Mouse(MouseEvent {
            kind,
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        })
    }

    fn click(a: &mut App, r: Rect) -> Vec<Effect> {
        let m = mouse(MouseEventKind::Down(MouseButton::Left), r.x, r.y);
        update(a, m, &later())
    }

    fn chip(ps: &[Placed], text: &str) -> Rect {
        ps.iter()
            .find(|p| p.chip.line.to_string().contains(text))
            .unwrap_or_else(|| panic!("no chip {text}"))
            .rect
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
        testing::wt(repo, branch, false)
    }

    fn confirm(batch: Option<u64>) -> (Action, mpsc::Receiver<Answer>) {
        let (reply, rx) = mpsc::channel();
        let d = Dialog::Confirm {
            question: "Remove?".into(),
            note: None,
            focus: 1,
            scroll: 0,
            batch,
            reply,
        };
        (Action::Ask(d), rx)
    }

    fn jobs(fx: &[Effect]) -> Vec<Job> {
        fx.iter()
            .filter_map(|e| match e {
                Effect::Prune(j) => Some((**j).clone()),
                _ => None,
            })
            .collect()
    }

    fn names(a: &App) -> Vec<String> {
        a.visible_worktrees()
            .iter()
            .map(|w| w.display_name())
            .collect()
    }

    #[test]
    fn a_prune_pass_runs_while_a_dialog_waits_and_never_doubles() {
        let mut a = app();
        let (ask, rx) = confirm(None);
        update(&mut a, ask, &now());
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
        press(&mut a, 'y');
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
            vec![Effect::LoadWorktrees, Effect::LoadQueue]
        );
        press(&mut a, 't');
        assert!(!a.dispatch_on);
        assert_eq!(update(&mut a, Action::PollTimer, &now()), vec![]);
    }

    #[test]
    fn a_reload_during_a_load_runs_again_after_it() {
        let mut a = app();
        assert_eq!(a.start_effects().len(), 2);
        assert_eq!(press(&mut a, 'r'), vec![]);
        assert_eq!(press(&mut a, 'r'), vec![]);
        assert_eq!(
            update(&mut a, Action::WorktreesDone(None), &now()),
            vec![Effect::LoadWorktrees]
        );
        assert_eq!(update(&mut a, Action::WorktreesDone(None), &now()), vec![]);
    }

    #[test]
    fn repos_show_as_they_load_in_config_order() {
        let mut a = app();
        a.start_effects();
        let rows = |order, w| RepoRows {
            order,
            worktrees: vec![w],
            default_branch: None,
        };
        update(
            &mut a,
            Action::Repo("/d/b".into(), rows(1, wt("b", "x"))),
            &now(),
        );
        assert_eq!(names(&a), vec!["b/x"]);
        assert!(a.is_loading());
        update(
            &mut a,
            Action::Repo("/d/a".into(), rows(0, wt("a", "x"))),
            &now(),
        );
        assert_eq!(names(&a), vec!["a/x", "b/x"]);
        assert_eq!(a.selected(Pane::Worktrees), 0);
        update(
            &mut a,
            Action::WorktreesDone(Some(vec!["/d/b".into()])),
            &now(),
        );
        assert_eq!(names(&a), vec!["b/x"]);
    }

    #[test]
    fn create_and_agent_run_one_at_a_time_and_prunes_run_beside_them() {
        let mut a = app();
        load(
            &mut a,
            0,
            "app",
            "main",
            vec![wt("app", "x"), wt("app", "y")],
        );
        assert_eq!(press(&mut a, 'c'), vec![Effect::Create]);
        assert_eq!(press(&mut a, 'a'), vec![]);
        assert!(
            a.log
                .lines
                .last()
                .unwrap()
                .text
                .starts_with("Wait: create is still running")
        );
        let first = jobs(&press(&mut a, 'd'));
        press(&mut a, 'j');
        let second = jobs(&press(&mut a, 'd'));
        assert_eq!((first.len(), second.len(), a.jobs.len()), (1, 1, 2));
    }

    #[test]
    fn a_worktree_is_never_pruned_twice_at_once() {
        let mut a = app();
        a.pane = Pane::Prune;
        a.candidates = vec![candidate("app", "x"), candidate("app", "y")];
        assert_eq!(jobs(&press(&mut a, 'p')).len(), 1);
        assert_eq!(press(&mut a, 'p'), vec![]);
        assert!(
            a.log
                .lines
                .last()
                .unwrap()
                .text
                .contains("app/x is already being pruned")
        );
        let rest = jobs(&press(&mut a, 'P'));
        assert_eq!(rest.len(), 1);
        assert_eq!(rest[0].wt, wt("app", "y"));
        assert_eq!(
            update(&mut a, Action::PruneNamed(wt("app", "y")), &now()),
            vec![]
        );
        load(&mut a, 0, "app", "main", vec![wt("app", "x")]);
        a.pane = Pane::Worktrees;
        assert_eq!(press(&mut a, 'd'), vec![]);
        assert_eq!(a.jobs.len(), 2);
    }

    #[test]
    fn one_failed_prune_leaves_the_others_and_one_pull_follows_the_last() {
        let mut a = app();
        a.pane = Pane::Prune;
        a.candidates = ["x", "y", "z"].map(|b| candidate("app", b)).to_vec();
        a.select(Pane::Prune, 2);
        let j = jobs(&press(&mut a, 'P'));
        let pulls = |fx: &[Effect]| fx.iter().filter(|e| matches!(e, Effect::Pull(..))).count();
        let line = Action::JobLine(j[0].tag(), Level::Error, "✗ git said no".into());
        update(&mut a, line, &now());
        let fx = update(&mut a, Action::JobDone(j[0].id, Outcome::Declined), &now());
        assert_eq!(pulls(&fx), 0);
        let fx = update(&mut a, Action::JobDone(j[1].id, Outcome::Removed), &now());
        assert_eq!(pulls(&fx), 0);
        // The selection stays on the same worktree.
        assert_eq!(a.selected_candidate().unwrap().wt, wt("app", "z"));
        let fx = update(&mut a, Action::JobDone(j[2].id, Outcome::Removed), &later());
        assert_eq!(pulls(&fx), 1);
        assert_eq!(a.candidates.len(), 1);
        assert!(a.jobs.is_empty());
        let log: Vec<String> = a
            .prune_log
            .lines
            .iter()
            .map(|l| format!("{} {}", l.tag.as_ref().unwrap().label(), l.text))
            .collect();
        assert!(log.contains(&"#1 app/x ✗ git said no".to_string()));
        assert!(log.contains(&"#1 app/x ✗ Failed, the worktree stays".to_string()));
        assert!(log.contains(&"#3 app/z ✓ Pruned in 0 s".to_string()));
    }

    #[test]
    fn esc_in_prune_all_cancels_the_rest_of_the_batch_only() {
        let mut a = app();
        let (first, one) = confirm(Some(1));
        let (second, two) = confirm(Some(1));
        let (other, three) = confirm(Some(9));
        for d in [first, second, other] {
            update(&mut a, d, &now());
        }
        update(&mut a, key(KeyCode::Esc), &later());
        assert_eq!(one.recv().unwrap(), Answer::Cancel);
        assert!(two.recv().is_err());
        assert_eq!(a.dialogs.len(), 1);
        let (late, rx) = confirm(Some(1));
        update(&mut a, late, &now());
        assert!(rx.recv().is_err());
        assert!(three.try_recv().is_err());
    }

    #[test]
    fn a_confirm_ignores_the_key_that_was_already_on_its_way() {
        let mut a = app();
        let (one, first) = confirm(None);
        let (two, second) = confirm(None);
        update(&mut a, one, &now());
        update(&mut a, two, &now());
        update(&mut a, key(KeyCode::Char('y')), &now());
        assert!(first.try_recv().is_err());
        press(&mut a, 'y');
        press(&mut a, 'y');
        assert_eq!(first.recv().unwrap(), Answer::Yes);
        assert!(second.try_recv().is_err());
    }

    #[test]
    fn a_question_waits_while_the_user_types_a_filter() {
        let mut a = app();
        press(&mut a, '/');
        let (ask, rx) = confirm(None);
        update(&mut a, ask, &now());
        press(&mut a, 'y');
        assert_eq!(a.filter, "y");
        assert!(rx.try_recv().is_err());
        update(&mut a, key(KeyCode::Enter), &now());
        assert!(a.dialog().is_some());
    }

    #[test]
    fn keys_move_between_the_choices_and_enter_takes_the_focused_one() {
        for (keys, want) in [
            (vec![], Answer::No),
            (vec![KeyCode::Tab], Answer::Cancel),
            (vec![KeyCode::Right, KeyCode::Right], Answer::Yes),
            (vec![KeyCode::BackTab], Answer::Yes),
            (vec![KeyCode::Left, KeyCode::Left], Answer::Cancel),
            (vec![KeyCode::Up], Answer::Yes),
            (vec![KeyCode::Down], Answer::Cancel),
        ] {
            let mut a = app();
            let (ask, rx) = confirm(None);
            update(&mut a, ask, &now());
            for k in &keys {
                update(&mut a, key(*k), &later());
            }
            update(&mut a, key(KeyCode::Enter), &later());
            assert_eq!(rx.recv().unwrap(), want, "{keys:?}");
        }
    }

    #[test]
    fn select_and_input_answer_to_keys_and_clicks() {
        let select = |a: &mut App| {
            let (reply, rx) = mpsc::channel();
            let d = Dialog::Select {
                title: "Repo".into(),
                options: vec!["a".into(), "b".into(), "c".into()],
                selected: 0,
                reply,
            };
            update(a, Action::Ask(d), &now());
            rx
        };
        let mut a = app();
        let rx = select(&mut a);
        update(&mut a, key(KeyCode::BackTab), &now());
        update(&mut a, key(KeyCode::Enter), &now());
        assert_eq!(rx.recv().unwrap(), Some(2));
        let rx = select(&mut a);
        let (area, _) = a.screen().dialog.unwrap().options.unwrap();
        click(&mut a, Rect::new(area.x + 3, area.y + 1, 1, 1));
        assert_eq!(rx.recv().unwrap(), Some(1));

        let input = |a: &mut App| {
            let (reply, rx) = mpsc::channel();
            let d = Dialog::Input {
                title: "Branch".into(),
                value: "x".into(),
                focus: 0,
                reply,
            };
            update(a, Action::Ask(d), &now());
            rx
        };
        let rx = input(&mut a);
        update(&mut a, key(KeyCode::Tab), &now());
        update(&mut a, key(KeyCode::Enter), &now());
        assert_eq!(rx.recv().unwrap(), None);
        let rx = input(&mut a);
        let ok = chip(&a.screen().dialog.unwrap().buttons, "ok");
        click(&mut a, ok);
        assert_eq!(rx.recv().unwrap(), Some("x".into()));
    }

    #[test]
    fn clicks_reach_tabs_rows_hints_timers_and_choices() {
        let mut a = app();
        let rows = (0..40).map(|i| wt("app", &format!("b{i}"))).collect();
        load(&mut a, 0, "app", "main", rows);
        let list = a.screen().panes[0].list;
        click(&mut a, Rect::new(5, list.y + 3, 1, 1));
        assert_eq!(a.selected(Pane::Worktrees), 3);
        for _ in 0..2 {
            update(&mut a, mouse(MouseEventKind::ScrollDown, 5, list.y), &now());
        }
        assert_eq!(a.selected(Pane::Worktrees), 3);
        click(&mut a, Rect::new(5, list.y + 1, 1, 1));
        assert_eq!(a.selected(Pane::Worktrees), 7);
        let d = chip(&a.screen().keys, "d delete");
        assert_eq!(jobs(&click(&mut a, d))[0].wt, wt("app", "b7"));

        let timer = chip(&a.screen().header, "queue");
        click(&mut a, timer);
        assert!(!a.dispatch_on);
        let tab = chip(&a.screen().tabs, "Prune");
        click(&mut a, tab);
        assert_eq!(a.pane, Pane::Prune);

        let (ask, rx) = confirm(None);
        update(&mut a, ask, &now());
        let yes = chip(&a.screen().dialog.unwrap().buttons, "yes");
        click(&mut a, tab);
        assert!(rx.try_recv().is_err());
        click(&mut a, yes);
        assert_eq!(rx.recv().unwrap(), Answer::Yes);
    }

    #[test]
    fn a_click_while_filtering_never_types_into_the_filter() {
        let mut a = app();
        press(&mut a, '/');
        press(&mut a, 'x');
        let tab = chip(&a.screen().tabs, "Queue");
        click(&mut a, tab);
        assert_eq!((a.filter.as_str(), a.pane), ("x", Pane::Queue));
    }

    #[test]
    fn panes_focus_by_click_and_the_wheel_follows_the_pointer() {
        let mut a = app();
        let rows = (0..60).map(|i| wt("app", &format!("b{i}"))).collect();
        load(&mut a, 0, "app", "main", rows);
        update(&mut a, Action::Resize(160, 48), &now());
        assert_eq!(a.screen().panes.len(), 1);
        assert_eq!(
            press(&mut a, 'v'),
            vec![Effect::SaveView(TuiConfig {
                panes: true,
                hide_default_branch: false
            })]
        );
        assert_eq!(a.screen().panes.len(), 4);
        for i in 0..200 {
            let line = Action::Log(Level::Info, format!("line {i}"));
            update(&mut a, line, &now());
        }
        let s = a.screen();
        let at = |p: Pane| s.pane(p).unwrap().outer;
        let (log, trees) = (at(Pane::Log), at(Pane::Worktrees));
        update(
            &mut a,
            mouse(MouseEventKind::ScrollUp, log.x + 2, log.y + 2),
            &now(),
        );
        assert!(a.log.top.is_some());
        assert_eq!(a.pane, Pane::Worktrees);
        update(
            &mut a,
            mouse(MouseEventKind::ScrollDown, trees.x + 2, trees.y + 2),
            &now(),
        );
        assert_eq!(a.offset(Pane::Worktrees, 10), 3);
        click(&mut a, Rect::new(log.x + 2, log.y + 2, 1, 1));
        assert_eq!(a.pane, Pane::Log);
        update(&mut a, key(KeyCode::Tab), &now());
        assert_eq!(a.pane, Pane::Worktrees);

        update(&mut a, Action::Resize(80, 24), &now());
        assert_eq!(a.screen().panes.len(), 1);
        assert!(a.panes);
    }

    /// Four panes with 60 worktrees, on a 160x48 terminal.
    fn with_panes() -> App {
        let mut a = app();
        let rows = (0..60).map(|i| wt("app", &format!("b{i}"))).collect();
        load(&mut a, 0, "app", "main", rows);
        a.candidates = vec![candidate("app", "x"), candidate("app", "y")];
        a.panes = true;
        update(&mut a, Action::Resize(160, 48), &now());
        a
    }

    fn border(a: &App, s: Split) -> Option<Border> {
        a.screen().borders.into_iter().find(|b| b.split == s)
    }

    const SPLITS: [Split; 5] = [
        Split::Columns,
        Split::Left,
        Split::Right,
        Split::PruneLog,
        Split::Details,
    ];
    const DOWN: MouseEventKind = MouseEventKind::Down(MouseButton::Left);
    const DRAG: MouseEventKind = MouseEventKind::Drag(MouseButton::Left);
    const UP: MouseEventKind = MouseEventKind::Up(MouseButton::Left);

    #[test]
    fn each_border_follows_the_pointer_from_any_of_its_cells() {
        for split in SPLITS {
            let cells = border(&with_panes(), split).unwrap().rect;
            for at in cells.positions() {
                let mut a = with_panes();
                // The left and right borders meet the line between the columns.
                let Some(b) = a
                    .screen()
                    .borders
                    .iter()
                    .find(|b| b.rect.contains(at))
                    .copied()
                else {
                    panic!("no border at {at}")
                };
                if b.split != split {
                    continue;
                }
                let (selected, pane) = (a.selected, a.pane);
                assert_eq!(update(&mut a, mouse(DOWN, at.x, at.y), &now()), vec![]);
                assert_eq!(a.screen().active, Some(b));
                for by in 1..=3 {
                    let (x, y) = if b.vertical {
                        (at.x + by, at.y)
                    } else {
                        (at.x, at.y + by)
                    };
                    assert_eq!(update(&mut a, mouse(DRAG, x, y), &now()), vec![]);
                    assert_eq!(border(&a, split).unwrap().at, b.at + by, "{split:?} {at}");
                }
                let fx = update(&mut a, mouse(UP, at.x, at.y), &now());
                assert_eq!(fx, vec![Effect::SaveSizes(a.sizes)]);
                assert_eq!((a.selected, a.pane, a.drag), (selected, pane, None));
            }
        }
    }

    #[test]
    fn a_press_on_a_border_without_a_move_only_focuses_the_pane() {
        let mut a = with_panes();
        let r = border(&a, Split::Right).unwrap().rect;
        update(&mut a, mouse(DOWN, r.x + 9, r.y + 1), &now());
        assert_eq!(a.pane, Pane::Worktrees);
        assert_eq!(update(&mut a, mouse(UP, r.x + 9, r.y + 1), &now()), vec![]);
        assert_eq!((a.pane, a.sizes), (Pane::Log, Sizes::default()));
        // A drag that starts on a row is not a resize.
        let list = a.screen().pane(Pane::Worktrees).unwrap().list;
        update(&mut a, mouse(DOWN, list.x, list.y + 2), &now());
        update(&mut a, mouse(DRAG, list.x, list.y + 5), &now());
        update(&mut a, mouse(UP, list.x, list.y + 5), &now());
        assert_eq!(a.selected(Pane::Worktrees), 2);
        assert_eq!(a.sizes, Sizes::default());
    }

    #[test]
    fn a_drag_stops_at_the_smallest_panes_and_a_smaller_terminal_keeps_them() {
        for split in SPLITS {
            for to in [0, 500] {
                let mut a = with_panes();
                let b = border(&a, split).unwrap();
                // Its ends can touch the line between the columns.
                let (x, y) = (b.rect.x + b.rect.width / 2, b.rect.y + b.rect.height / 2);
                update(&mut a, mouse(DOWN, x, y), &now());
                let (tx, ty) = if b.vertical { (to, y) } else { (x, to) };
                update(&mut a, mouse(DRAG, tx, ty), &now());
                update(&mut a, mouse(UP, tx, ty), &now());
                let want = if to == 0 { b.range.0 } else { b.range.1 };
                let layout = a.screen().panes;
                assert_eq!(border(&a, split).unwrap().at, want, "{split:?}");
                for (w, h) in [(100, 28), (101, 29), (300, 90)] {
                    update(&mut a, Action::Resize(w, h), &now());
                    for p in a.screen().panes {
                        assert!(p.outer.width >= 30 && p.outer.height >= 5, "{p:?}");
                        if let (Pane::Prune, Some(log)) = (p.pane, p.log) {
                            assert!(p.list.height >= 3 && log.height >= 3, "{p:?}");
                        }
                    }
                }
                // The share is kept, so the first size comes back with the first terminal.
                update(&mut a, Action::Resize(160, 48), &now());
                let same = a.screen().panes;
                assert!(layout.iter().zip(&same).all(|(x, y)| x.outer == y.outer));
            }
        }
    }

    #[test]
    fn a_drag_that_a_smaller_terminal_interrupts_ends_cleanly() {
        let mut a = with_panes();
        let r = border(&a, Split::Columns).unwrap().rect;
        update(&mut a, mouse(DOWN, r.x, r.y + 3), &now());
        update(&mut a, mouse(DRAG, 60, r.y + 3), &now());
        assert_eq!(update(&mut a, Action::Resize(80, 24), &now()), vec![]);
        update(&mut a, mouse(DRAG, 20, 5), &now());
        let fx = update(&mut a, mouse(UP, 20, 5), &now());
        assert_eq!(fx, vec![Effect::SaveSizes(a.sizes)]);
        update(&mut a, Action::Resize(160, 48), &now());
        assert_eq!(border(&a, Split::Columns).unwrap().at, 61);
    }

    #[test]
    fn the_resize_keys_move_each_border_and_reset() {
        let mut a = with_panes();
        press(&mut a, 'w');
        let first = a.screen().active.unwrap();
        assert_eq!(first.split, Split::Left);
        update(&mut a, key(KeyCode::Right), &now());
        assert_eq!(a.sizes, Sizes::default());
        update(&mut a, key(KeyCode::Down), &now());
        assert_eq!(border(&a, Split::Left).unwrap().at, first.at + 1);
        assert_eq!((a.pane, a.selected(Pane::Worktrees)), (Pane::Worktrees, 0));
        let mut seen = Vec::new();
        for _ in SPLITS {
            update(&mut a, key(KeyCode::Tab), &now());
            seen.push(a.resizing.unwrap());
        }
        assert!(SPLITS.iter().all(|s| seen.contains(s)), "{seen:?}");
        let fx = update(&mut a, key(KeyCode::Enter), &now());
        assert_eq!(fx, vec![Effect::SaveSizes(a.sizes)]);
        let saved = Action::SizesSaved(a.sizes);
        assert_eq!(update(&mut a, saved, &now()), vec![]);
        press(&mut a, 'w');
        press(&mut a, '=');
        assert_eq!(border(&a, Split::Left).unwrap().at, first.at);
        let fx = update(&mut a, key(KeyCode::Esc), &now());
        assert_eq!(fx, vec![Effect::SaveSizes(Sizes::default())]);
    }

    #[test]
    fn empty_details_have_no_border() {
        let mut a = with_panes();
        assert!(border(&a, Split::Details).is_some());
        a.candidates.clear();
        assert_eq!(border(&a, Split::Details), None);
    }

    #[test]
    fn the_resize_keys_need_a_border() {
        let mut a = with_panes();
        a.pane = Pane::Prune;
        press(&mut a, 'w');
        update(&mut a, Action::Resize(80, 24), &now());
        // The Prune tab still has the border of its log.
        assert_eq!(a.resizing, Some(Split::PruneLog));
        update(&mut a, key(KeyCode::Enter), &now());
        a.pane = Pane::Queue;
        press(&mut a, 'w');
        assert_eq!(a.resizing, None);
        let said = |a: &App| a.log.lines.last().unwrap().text.clone();
        assert!(said(&a).contains("need a terminal of 100x28"));
        a.panes = false;
        press(&mut a, 'w');
        assert!(said(&a).contains("Press v"));
    }

    #[test]
    fn the_resize_hint_names_the_border_that_moves() {
        let mut a = with_panes();
        press(&mut a, 'w');
        a.resizing = Some(Split::Details);
        chip(&a.screen().keys, "prune list | details");
        a.candidates.clear();
        assert_eq!(a.screen().active.unwrap().split, Split::Columns);
        chip(&a.screen().keys, "left | right");
    }

    #[test]
    fn a_quit_saves_the_sizes_first() {
        let mut a = with_panes();
        press(&mut a, 'w');
        update(&mut a, key(KeyCode::Up), &now());
        let ctrl_c = Action::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        let fx = update(&mut a, ctrl_c, &now());
        assert_eq!(fx, vec![Effect::SaveSizes(a.sizes)]);
        assert!(!a.quit);
        let saved = Action::SizesSaved(a.sizes);
        update(&mut a, saved, &now());
        assert!(a.quit);
    }

    #[test]
    fn a_quit_saves_a_drag_or_a_resize_that_is_still_open() {
        let mut a = with_panes();
        let r = border(&a, Split::Columns).unwrap().rect;
        update(&mut a, mouse(DOWN, r.x, r.y + 3), &now());
        update(&mut a, mouse(DRAG, 60, r.y + 3), &now());
        let fx = press(&mut a, 'q');
        assert_eq!(fx, vec![Effect::SaveSizes(a.sizes)]);
        assert!(!a.quit);

        let mut a = with_panes();
        a.busy = Some("create".into());
        press(&mut a, 'q');
        press(&mut a, 'w');
        update(&mut a, key(KeyCode::Up), &now());
        let fx = update(&mut a, Action::Done, &now());
        assert!(fx.contains(&Effect::SaveSizes(a.sizes)), "{fx:?}");
        assert!(!a.quit);
        let saved = Action::SizesSaved(a.sizes);
        update(&mut a, saved, &now());
        assert!(a.quit);
    }

    #[test]
    fn a_drag_without_a_release_ends_at_the_next_click() {
        let mut a = with_panes();
        let r = border(&a, Split::Columns).unwrap().rect;
        update(&mut a, mouse(DOWN, r.x, r.y + 3), &now());
        update(&mut a, mouse(DRAG, 60, r.y + 3), &now());
        let list = a.screen().pane(Pane::Worktrees).unwrap().list;
        let fx = update(&mut a, mouse(DOWN, list.x, list.y + 2), &now());
        assert_eq!(fx, vec![Effect::SaveSizes(a.sizes)]);
        assert_eq!((a.drag, a.selected(Pane::Worktrees)), (None, 2));
    }

    #[test]
    fn a_question_during_a_resize_takes_the_keys_and_a_drag_still_ends() {
        let mut a = with_panes();
        press(&mut a, 'w');
        let r = border(&a, Split::Columns).unwrap().rect;
        update(&mut a, mouse(DOWN, r.x, r.y + 3), &now());
        let (ask, rx) = confirm(None);
        update(&mut a, ask, &now());
        update(&mut a, mouse(DRAG, 60, r.y + 3), &now());
        // With the resize keys on, the release saves too.
        let fx = update(&mut a, mouse(UP, 60, r.y + 3), &now());
        assert_eq!(fx, vec![Effect::SaveSizes(a.sizes)]);
        let sizes = a.sizes;
        update(&mut a, key(KeyCode::Right), &later());
        update(&mut a, key(KeyCode::Enter), &later());
        assert_eq!(rx.recv().unwrap(), Answer::Cancel);
        assert_eq!((a.sizes, a.resizing), (sizes, Some(Split::Columns)));
    }

    #[test]
    fn a_resize_during_a_save_is_saved_after_it() {
        let mut a = with_panes();
        let drag = |a: &mut App, x: u16| {
            let r = border(a, Split::Columns).unwrap().rect;
            update(a, mouse(DOWN, r.x, r.y + 3), &now());
            update(a, mouse(DRAG, x, r.y + 3), &now());
            update(a, mouse(UP, x, r.y + 3), &now())
        };
        assert_eq!(drag(&mut a, 60).len(), 1);
        let first = a.sizes;
        assert_eq!(drag(&mut a, 90), vec![]);
        let fx = update(&mut a, Action::SizesSaved(first), &now());
        assert_eq!(fx, vec![Effect::SaveSizes(a.sizes)]);
    }

    #[test]
    fn a_view_toggled_twice_during_a_save_is_saved_again_only_when_it_differs() {
        let mut a = app();
        let on = TuiConfig {
            panes: true,
            hide_default_branch: false,
        };
        assert_eq!(press(&mut a, 'v'), vec![Effect::SaveView(on)]);
        assert_eq!(press(&mut a, 'h'), vec![]);
        let both = TuiConfig {
            hide_default_branch: true,
            ..on
        };
        assert_eq!(
            update(&mut a, Action::ViewSaved(on), &now()),
            vec![Effect::SaveView(both)]
        );
        assert_eq!(update(&mut a, Action::ViewSaved(both), &now()), vec![]);
    }

    #[test]
    fn hiding_the_default_branch_hides_only_that_worktree_and_counts_follow() {
        let mut a = app();
        let main = |r: &str, b: &str| testing::wt(r, b, true);
        load(
            &mut a,
            0,
            "app",
            "trunk",
            vec![main("app", "trunk"), wt("app", "main")],
        );
        load(
            &mut a,
            1,
            "api",
            "master",
            vec![main("api", "feature"), wt("api", "x")],
        );
        assert_eq!(a.rows(Pane::Worktrees), 4);
        a.select(Pane::Worktrees, 3);
        press(&mut a, 'h');
        assert_eq!(names(&a), vec!["app/main", "api/feature", "api/x"]);
        assert_eq!(a.selected(Pane::Worktrees), 2);
        let tabs = |a: &App| a.screen().tabs[0].chip.line.to_string();
        assert_eq!(tabs(&a), " 1 Worktrees (3) ");
        a.filter = "feature".into();
        assert_eq!(tabs(&a), " 1 Worktrees (1/3) ");
    }

    #[test]
    fn the_prune_log_follows_until_the_user_scrolls_up() {
        let mut a = app();
        a.pane = Pane::Prune;
        let tag = Tag {
            id: 1,
            name: "app/x".into(),
        };
        let add = |a: &mut App, n: usize| {
            for i in 0..n {
                let line = Action::JobLine(tag.clone(), Level::Dim, format!("out {i}"));
                update(a, line, &now());
            }
        };
        add(&mut a, 50);
        assert_eq!(a.prune_log.top, None);
        press(&mut a, 'K');
        let top = a.prune_log.top;
        assert!(top.is_some());
        add(&mut a, 5);
        assert_eq!(a.prune_log.top, top);
        for _ in 0..6 {
            press(&mut a, 'J');
        }
        assert_eq!(a.prune_log.top, None);
        add(&mut a, 6000);
        assert!(a.prune_log.lines.len() <= 5500);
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
        assert_eq!(press(&mut a, 'c'), vec![Effect::Chain("T1".into())]);
    }

    #[test]
    fn fuzzy_filter() {
        let mut a = app();
        load(&mut a, 0, "app", "main", vec![wt("app", "login-fix")]);
        load(&mut a, 1, "api", "main", vec![wt("api", "export")]);
        load(&mut a, 2, "web", "main", vec![wt("web", "lgn")]);
        for c in "/lgn".chars() {
            press(&mut a, c);
        }
        assert_eq!(names(&a), vec!["web/lgn", "app/login-fix"]);
        update(&mut a, key(KeyCode::Esc), &now());
        assert_eq!(names(&a).len(), 3);
    }

    #[test]
    fn a_check_streams_its_matches_and_drops_the_stale_ones() {
        let mut a = app();
        a.pane = Pane::Prune;
        a.candidates = vec![candidate("app", "b"), candidate("app", "stale")];
        scan(&mut a);
        for b in ["a", "b", "c"] {
            let c = Box::new(candidate("app", b));
            update(&mut a, Action::PruneFound(c), &now());
        }
        assert_eq!(a.selected(Pane::Prune), 0);
        assert_eq!(a.candidates.len(), 4);
        update(&mut a, Action::PruneDone, &now());
        let left: Vec<&str> = a.candidates.iter().map(|c| c.wt.branch_name()).collect();
        assert_eq!(left, vec!["a", "b", "c"]);
        a.select(Pane::Prune, 1);
        press(&mut a, 'x');
        assert_eq!(a.candidates.len(), 2);

        // A worktree removed during a check can still be found by it.
        scan(&mut a);
        a.select(Pane::Prune, 0);
        let j = jobs(&press(&mut a, 'p'));
        update(&mut a, Action::JobDone(j[0].id, Outcome::Removed), &now());
        update(
            &mut a,
            Action::PruneFound(Box::new(candidate("app", "a"))),
            &now(),
        );
        update(&mut a, Action::PruneDone, &now());
        assert_eq!(a.candidates, vec![]);
    }

    #[test]
    fn quit_waits_for_the_prunes_and_cancels_the_open_questions() {
        let mut a = app();
        a.pane = Pane::Prune;
        a.candidates = vec![candidate("app", "x"), candidate("app", "y")];
        let j = jobs(&press(&mut a, 'P'));
        press(&mut a, 'q');
        assert!(a.quitting && !a.quit);
        let (ask, rx) = confirm(Some(j[1].batch));
        update(&mut a, ask, &now());
        assert!(rx.recv().is_err());
        assert_eq!(press(&mut a, 'b'), vec![]);
        update(&mut a, key(KeyCode::Esc), &now());
        assert!(!a.quitting);
        press(&mut a, 'q');
        update(&mut a, Action::JobDone(j[0].id, Outcome::Declined), &now());
        assert!(!a.quit);
        update(&mut a, Action::JobDone(j[1].id, Outcome::Cancelled), &now());
        assert!(a.quit);
    }

    #[test]
    fn a_second_ctrl_c_quits_at_once() {
        let mut a = app();
        a.busy = Some("create".into());
        let ctrl_c = || Action::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        update(&mut a, ctrl_c(), &now());
        assert!(!a.quit);
        update(&mut a, ctrl_c(), &now());
        assert!(a.quit);
    }
}
