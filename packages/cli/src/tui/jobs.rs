//! The worker side: how a flow on a worker thread reports and asks, and the prune jobs,
//! which run side by side.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, PoisonError, mpsc};

use tokio::sync::mpsc::UnboundedSender;

use super::app::{Action, Dialog, Job, JobKind};
use super::log::Tag;
use crate::config::Config;
use crate::prune::{self, DeleteOptions, Outcome};
use crate::ui::{Answer, Level, Ui};
use crate::{forge, git, watch};

/// How many prunes check signals, run teardowns and delete files at once.
const MAX_ACTIVE: usize = 4;

/// The free slots. A prune that waits for an answer gives its slot back.
pub struct Slots {
    free: Mutex<usize>,
    freed: Condvar,
}

impl Slots {
    pub fn new() -> Arc<Self> {
        Self::with(MAX_ACTIVE)
    }
    fn with(n: usize) -> Arc<Self> {
        Arc::new(Self {
            free: Mutex::new(n),
            freed: Condvar::new(),
        })
    }
    fn try_take(&self) -> bool {
        let mut free = self.free.lock().unwrap_or_else(PoisonError::into_inner);
        let ok = *free > 0;
        *free -= usize::from(ok);
        ok
    }
    fn take(&self) {
        let free = self.free.lock().unwrap_or_else(PoisonError::into_inner);
        let mut free = self
            .freed
            .wait_while(free, |n| *n == 0)
            .unwrap_or_else(PoisonError::into_inner);
        *free -= 1;
    }
    fn give(&self) {
        *self.free.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        self.freed.notify_one();
    }
}

struct JobSide {
    tag: Tag,
    batch: u64,
    slots: Arc<Slots>,
    holds: Mutex<bool>,
    asked: Mutex<bool>,
}

impl JobSide {
    fn enter(&self, ui: &ChannelUi) {
        if !self.slots.try_take() {
            ui.step("Waiting for a free slot");
            self.slots.take();
        }
        *self.holds.lock().unwrap_or_else(PoisonError::into_inner) = true;
    }
    fn leave(&self) {
        let mut holds = self.holds.lock().unwrap_or_else(PoisonError::into_inner);
        if std::mem::take(&mut *holds) {
            self.slots.give();
        }
    }
}

impl Drop for JobSide {
    fn drop(&mut self) {
        self.leave();
    }
}

/// A `Ui` for flows on a worker thread: lines go to a log pane and the log file,
/// questions become dialogs, and the worker blocks until the answer comes back.
pub struct ChannelUi {
    tx: UnboundedSender<Action>,
    job: Option<JobSide>,
    /// The card and the warnings since the last question: its details.
    context: Mutex<(Option<String>, Vec<String>)>,
}

impl ChannelUi {
    pub fn new(tx: UnboundedSender<Action>) -> Self {
        Self {
            tx,
            job: None,
            context: Mutex::default(),
        }
    }

    fn for_job(tx: UnboundedSender<Action>, tag: Tag, batch: u64, slots: &Arc<Slots>) -> Self {
        let mut ui = Self::new(tx);
        ui.job = Some(JobSide {
            tag,
            batch,
            slots: Arc::clone(slots),
            holds: Mutex::default(),
            asked: Mutex::default(),
        });
        if let Some(j) = &ui.job {
            j.enter(&ui);
        }
        ui
    }

    fn ask<T>(&self, make: impl FnOnce(mpsc::Sender<T>) -> Dialog) -> Option<T> {
        let (tx, rx) = mpsc::channel();
        self.tx.send(Action::Ask(make(tx))).ok()?;
        rx.recv().ok()
    }

    fn details(&self) -> Option<(String, String)> {
        let (title, lines) =
            std::mem::take(&mut *self.context.lock().unwrap_or_else(PoisonError::into_inner));
        let title = title.or_else(|| self.job.as_ref().map(|j| j.tag.name.clone()));
        (title.is_some() || !lines.is_empty())
            .then(|| (title.unwrap_or_else(|| "Confirm".into()), lines.join("\n")))
    }
}

impl Drop for ChannelUi {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.error("✗ wt crashed here. `wt logs` has the details.");
        }
    }
}

impl Ui for ChannelUi {
    fn report(&self, level: Level, msg: &str) {
        if level == Level::Warn {
            self.context
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .1
                .push(msg.to_string());
        }
        let action = if let Some(j) = &self.job {
            for l in msg.lines() {
                watch::log_file(&format!("[{}] {l}", j.tag.label()));
            }
            Action::JobLine(j.tag.clone(), level, msg.to_string())
        } else {
            watch::log_file(msg);
            Action::Log(level, msg.to_string())
        };
        let _ = self.tx.send(action);
    }
    fn interactive(&self) -> bool {
        true
    }
    fn step(&self, msg: &str) {
        if let Some(j) = &self.job {
            watch::log_file(&format!("[{}] {msg}", j.tag.label()));
            let _ = self
                .tx
                .send(Action::JobStep(j.tag.clone(), msg.to_string()));
        }
    }
    fn confirm(&self, msg: &str, default: bool) -> Answer {
        let batch = self.job.as_ref().and_then(|j| {
            let first = !std::mem::replace(
                &mut *j.asked.lock().unwrap_or_else(PoisonError::into_inner),
                true,
            );
            first.then_some(j.batch)
        });
        if let Some(j) = &self.job {
            self.step("Waiting for your answer");
            j.leave();
        }
        let answer = self
            .ask(|reply| Dialog::Confirm {
                question: msg.to_string(),
                note: self.details(),
                // Every question of a prune removes, kills or discards something.
                focus: usize::from(self.job.is_some() || !default),
                scroll: 0,
                batch,
                reply,
            })
            .unwrap_or(Answer::Cancel);
        if let Some(j) = &self.job {
            let word = match answer {
                Answer::Yes => "yes",
                Answer::No => "no",
                Answer::Cancel => "cancel",
            };
            self.report(Level::Info, &format!("{msg} {word}"));
            if answer == Answer::Yes {
                j.enter(self);
            }
        }
        answer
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
            focus: 0,
            reply,
        })
        .flatten()
    }
    fn note(&self, title: &str, body: &str) {
        let mut c = self.context.lock().unwrap_or_else(PoisonError::into_inner);
        c.0 = Some(title.to_string());
        // The card says it all: the warnings before it are about something else.
        c.1 = vec![body.to_string()];
    }
}

/// Runs one prune job to its end.
pub fn prune(
    job: &Job,
    config: &Config,
    run: &forge::Runner,
    slots: &Arc<Slots>,
    tx: &UnboundedSender<Action>,
) -> Outcome {
    let ui = ChannelUi::for_job(tx.clone(), job.tag(), job.batch, slots);
    match job.kind {
        JobKind::Flagged => prune::prune_flagged(&job.wt, config, run, &ui),
        JobKind::Named => prune::prune_named(&job.wt, false, config, run, &ui),
        JobKind::Plain => prune::delete(&job.wt, config, DeleteOptions::default(), &ui),
    }
}

/// Fast-forwards the main worktree of `repo` after its prunes.
pub fn pull(
    tag: Tag,
    repo: &Path,
    config: &Config,
    slots: &Arc<Slots>,
    tx: &UnboundedSender<Action>,
) {
    let ui = ChannelUi::for_job(tx.clone(), tag, 0, slots);
    match git::list_worktrees(repo) {
        Ok(items) => {
            let repos = BTreeSet::from([repo.to_path_buf()]);
            prune::pull_main_worktrees(&items, &repos, config, &ui);
        }
        Err(e) => ui.warn(&format!("⚠ Could not pull: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

    use super::*;
    use crate::git::Worktree;

    fn sh(dir: &Path, script: &str) {
        let ok = Command::new("sh")
            .args(["-ec", script])
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(ok, "{script}");
    }

    /// A repo with `n` linked worktrees on branches `b0`, `b1`...
    fn repo(n: usize) -> (tempfile::TempDir, Vec<Worktree>) {
        let dir = tempfile::tempdir().unwrap();
        sh(
            dir.path(),
            &format!(
                "git init -q -b main app; cd app
                 git -c user.name=T -c user.email=t@e.x commit -q --allow-empty -m init
                 for i in $(seq 0 {}); do git worktree add -q -b b$i ../b$i; done",
                n - 1
            ),
        );
        let items = git::list_worktrees(&dir.path().join("app")).unwrap();
        (dir, items.into_iter().skip(1).collect())
    }

    /// Answers every question with `answer` and returns the lines once the workers end.
    fn drive(mut rx: UnboundedReceiver<Action>, answer: Answer) -> Vec<String> {
        let mut lines = Vec::new();
        while let Some(a) = rx.blocking_recv() {
            match a {
                Action::Ask(Dialog::Confirm { reply, .. }) => drop(reply.send(answer)),
                Action::JobLine(t, _, l) | Action::JobStep(t, l) => {
                    lines.push(format!("{}: {l}", t.name));
                }
                _ => {}
            }
        }
        lines
    }

    fn run(items: &[Worktree], config: &Config, answer: Answer) -> (Vec<Outcome>, Vec<String>) {
        let (tx, rx) = unbounded_channel();
        let slots = Slots::new();
        std::thread::scope(|s| {
            let workers: Vec<_> = (0..)
                .zip(items)
                .map(|(id, wt)| {
                    let (tx, slots) = (tx.clone(), Arc::clone(&slots));
                    let job = Job {
                        id,
                        batch: 0,
                        wt: wt.clone(),
                        kind: JobKind::Plain,
                    };
                    s.spawn(move || prune(&job, config, &forge::default_runner, &slots, &tx))
                })
                .collect();
            drop(tx);
            let lines = drive(rx, answer);
            (
                workers.into_iter().map(|w| w.join().unwrap()).collect(),
                lines,
            )
        })
    }

    #[test]
    fn prunes_of_one_repo_overlap_and_a_failure_stays_alone() {
        let (dir, items) = repo(10);
        std::fs::write(items[3].path.join("work.txt"), "mine").unwrap();
        let mut config = Config::default();
        config.defaults.teardown_commands = vec![format!(
            "echo in {{{{branch}}}} >> {0}/order; sleep 0.3; echo out {{{{branch}}}} >> {0}/order",
            dir.path().display()
        )];
        let (tx, rx) = unbounded_channel();
        let slots = Slots::new();
        let outcomes: Vec<Outcome> = std::thread::scope(|s| {
            let workers: Vec<_> = (0..)
                .zip(&items)
                .map(|(id, wt)| {
                    let (tx, slots, config) = (tx.clone(), Arc::clone(&slots), &config);
                    let job = Job {
                        id,
                        batch: 0,
                        wt: wt.clone(),
                        kind: JobKind::Plain,
                    };
                    s.spawn(move || prune(&job, config, &forge::default_runner, &slots, &tx))
                })
                .collect();
            drop(tx);
            // Yes to the removal, no to a force delete.
            s.spawn(move || {
                let mut rx = rx;
                while let Some(a) = rx.blocking_recv() {
                    if let Action::Ask(Dialog::Confirm {
                        question,
                        reply,
                        note,
                        focus,
                        ..
                    }) = a
                    {
                        assert_eq!(focus, 1);
                        let force = question.starts_with("Force");
                        if force {
                            assert!(note.unwrap().1.contains("work.txt"));
                        }
                        let _ = reply.send(if force { Answer::No } else { Answer::Yes });
                    }
                }
            });
            workers.into_iter().map(|w| w.join().unwrap()).collect()
        });
        for (i, (o, w)) in outcomes.iter().zip(&items).enumerate() {
            let kept = i == 3;
            assert_eq!(*o == Outcome::Declined, kept, "{i}");
            assert_eq!(w.path.exists(), kept, "{i}");
        }
        let (mut now, mut most) = (0usize, 0);
        for l in std::fs::read_to_string(dir.path().join("order"))
            .unwrap()
            .lines()
        {
            now = if l.starts_with("in") {
                now + 1
            } else {
                now - 1
            };
            most = most.max(now);
        }
        assert!((2..=MAX_ACTIVE).contains(&most), "{most} at once");
        assert_eq!(git::list_worktrees(&items[0].repo_root).unwrap().len(), 2);
    }

    #[test]
    fn a_duplicate_job_is_refused_and_a_cancel_removes_nothing() {
        let (_dir, items) = repo(1);
        let (out, _) = run(&items, &Config::default(), Answer::Cancel);
        assert_eq!(out, vec![Outcome::Cancelled]);
        assert!(items[0].path.exists());

        let twice = [items[0].clone(), items[0].clone()];
        let mut config = Config::default();
        config.defaults.teardown_commands = vec!["echo live; sleep 0.5".into()];
        let (mut out, lines) = run(&twice, &config, Answer::Yes);
        out.sort_by_key(|o| *o != Outcome::Removed);
        assert_eq!(out, vec![Outcome::Removed, Outcome::Declined]);
        assert!(
            lines
                .iter()
                .any(|l| l == "app/b0: app/b0 is already being removed.")
        );
        assert!(lines.iter().any(|l| l == "app/b0: live"));
        assert!(lines.iter().any(|l| l == "app/b0: Removing the worktree"));
    }

    #[test]
    fn a_prune_that_waits_for_an_answer_gives_its_slot_back() {
        let slots = Slots::with(1);
        let (tx, mut rx) = unbounded_channel();
        let done = AtomicUsize::new(0);
        let job = |id: u64| {
            let tag = Tag {
                id,
                name: format!("app/{id}"),
            };
            ChannelUi::for_job(tx.clone(), tag, id, &slots)
        };
        std::thread::scope(|s| {
            let first = job(1);
            s.spawn(|| {
                let ui = first;
                ui.confirm("Remove?", true);
                done.fetch_add(1, Ordering::SeqCst);
            });
            let reply = loop {
                if let Some(Action::Ask(Dialog::Confirm { reply, .. })) = rx.blocking_recv() {
                    break reply;
                }
            };
            // The only slot is free, although the first job still waits.
            let second = job(2);
            assert_eq!(done.load(Ordering::SeqCst), 0);
            reply.send(Answer::Yes).unwrap();
            std::thread::sleep(Duration::from_millis(100));
            assert_eq!(done.load(Ordering::SeqCst), 0);
            drop(second);
        });
        assert_eq!(done.load(Ordering::SeqCst), 1);
        assert!(slots.try_take());
        assert!(!slots.try_take());
    }
}
