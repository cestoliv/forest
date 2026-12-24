//! Starts agents for Todoist tasks labelled Ready: one per tick, oldest due first,
//! routed to a repo by project and labels, held by the worktree caps and the usage gate.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use jiff::{Timestamp, ZonedDateTime as Zoned, civil};

use crate::config::{Config, RouteRule, TodoistConfig, expand_home};
use crate::launcher::Focus;
use crate::todoist::{Api, Task, branch_name, task_url};
use crate::ui::RecordingUi;
use crate::usage::{self, Snapshot};
use crate::{git, worktree};

/// What the agent flow needs to start one task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub task_id: String,
    pub branch: String,
    pub prompt: String,
    pub repo: PathBuf,
    pub ide: Option<String>,
}

/// The `wt agent` flow, in-process, with nobody to answer a prompt.
pub fn spawn_agent(config: &Config, job: &Job) -> (bool, String) {
    let ui = RecordingUi::default();
    let opts = worktree::AgentOptions {
        create: worktree::CreateOptions {
            branch: Some(job.branch.clone()),
            repo: Some(job.repo.clone()),
            ide: job.ide.clone(),
        },
        prompt: job.prompt.clone(),
        mode: None,
        model: None,
    };
    match worktree::agent(&opts, config, Focus::Keep, &ui) {
        Ok(started) => (started, ui.text()),
        Err(e) => (false, format!("{}\n✗ {e:#}", ui.text()).trim().to_string()),
    }
}

/// First rule whose project (id or name) matches and whose labels the task all has.
pub fn route<'a>(
    rules: &'a [RouteRule],
    task: &Task,
    project_name: Option<&str>,
) -> Option<&'a RouteRule> {
    rules.iter().find(|r| {
        (r.project == task.project_id || Some(r.project.as_str()) == project_name)
            && r.labels.iter().all(|l| task.labels.contains(l))
    })
}

/// A due date is a start date. Date-only and floating ones read in local time. An
/// unparseable one counts as due, so a malformed date never strands a task.
pub fn is_due(task: &Task, now: &Zoned) -> bool {
    let Some(raw) = task.due.as_ref().map(|d| d.date.as_str()) else {
        return true;
    };
    let tz = now.time_zone().clone();
    let start = if let Ok(d) = raw.parse::<civil::Date>()
        && raw.len() == 10
    {
        d.to_zoned_datetime(tz).ok().map(|z| z.timestamp())
    } else if let Ok(dt) = raw.parse::<civil::DateTime>()
        && !raw.ends_with('Z')
        && !raw.contains('+')
    {
        dt.to_zoned_datetime(tz).ok().map(|z| z.timestamp())
    } else {
        raw.parse::<Timestamp>().ok()
    };
    start.is_none_or(|s| s <= now.timestamp())
}

pub fn render_prompt(template: &str, task: &Task) -> String {
    [
        ("url", task_url(&task.id)),
        ("title", task.content.clone()),
        ("id", task.id.clone()),
        ("description", task.description.clone()),
        ("project_id", task.project_id.clone()),
    ]
    .iter()
    .fold(template.to_string(), |acc, (k, v)| {
        acc.replace(&format!("{{{{{k}}}}}"), v)
    })
}

/// The branch of every linked worktree, `""` for a detached one. The main checkout
/// and a prunable entry (its directory is gone) hold no slot.
pub fn worktree_branches(repo: &Path) -> Vec<String> {
    git::list_worktrees(repo)
        .unwrap_or_default()
        .into_iter()
        .filter(|w| !w.is_main && !w.prunable)
        .map(|w| w.branch.unwrap_or_default())
        .collect()
}

/// Why `branch` may not get a worktree in `repo`, or `None`. A branch that already has
/// a worktree reuses it, so no cap holds it.
pub fn check_capacity(
    t: &TodoistConfig,
    repo: &str,
    branch: &str,
    branches: &mut dyn FnMut(&str) -> Vec<String>,
    bonus: usize,
) -> Option<String> {
    let here = branches(repo);
    if here.iter().any(|b| b == branch) {
        return None;
    }
    let repo_cap = t
        .max_worktrees_per_repo
        .iter()
        .find(|(k, _)| expand_home(k) == expand_home(repo))
        .map_or(0, |(_, v)| *v);
    if repo_cap > 0 && here.len() >= repo_cap + bonus {
        return Some(format!("repo at cap ({}/{})", here.len(), repo_cap + bonus));
    }
    if t.max_worktrees > 0 {
        let cap = t.max_worktrees + bonus;
        let mut paths: Vec<&str> = t.rules.iter().map(|r| r.path.as_str()).collect();
        paths.sort_unstable();
        paths.dedup();
        let used: usize = paths.iter().map(|p| branches(p).len()).sum();
        if used >= cap {
            return Some(format!("global cap reached ({used}/{cap})"));
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Started { branch: String, repo: String },
    Failed,
    NoRoute,
    AtCapacity(String),
}

pub struct Ctx<'a> {
    pub api: &'a dyn Api,
    pub config: &'a Config,
    pub todoist: &'a TodoistConfig,
    /// Starts the agent and returns whether it started, with the flow's output.
    pub spawn: &'a (dyn Fn(&Job) -> (bool, String) + Sync),
    pub log: &'a (dyn Fn(&str) + Sync),
}

fn add_once(labels: &[String], name: &str) -> Vec<String> {
    let mut l = labels.to_vec();
    if !l.iter().any(|x| x == name) {
        l.push(name.to_string());
    }
    l
}

/// `force` skips the caps: `queue start` is an explicit request.
pub fn dispatch(
    task: &Task,
    ctx: &Ctx,
    projects: &BTreeMap<String, String>,
    branches: &mut dyn FnMut(&str) -> Vec<String>,
    bonus: usize,
    force: bool,
) -> Result<Outcome> {
    let t = ctx.todoist;
    let labels = &t.labels;
    let Some(rule) = route(
        &t.rules,
        task,
        projects.get(&task.project_id).map(String::as_str),
    ) else {
        // Another machine can hold the rule for it, so Todoist stays untouched.
        (ctx.log)(&format!(
            "No rule here routes task {} (project {}). Left as it is.",
            task.id, task.project_id
        ));
        return Ok(Outcome::NoRoute);
    };
    let branch = branch_name(&t.branch_prefix, &task.content, &task.id);
    if !force && let Some(full) = check_capacity(t, &rule.path, &branch, branches, bonus) {
        (ctx.log)(&format!("Holding task {}: {} {full}.", task.id, rule.path));
        return Ok(Outcome::AtCapacity(full));
    }
    let job = Job {
        task_id: task.id.clone(),
        branch: branch.clone(),
        prompt: render_prompt(
            rule.prompt_template
                .as_deref()
                .unwrap_or(&t.prompt_template),
            task,
        ),
        repo: expand_home(&rule.path),
        ide: rule.ide.clone().filter(|i| !i.trim().is_empty()),
    };
    let ide = job
        .ide
        .as_deref()
        .map(|i| format!(" (ide {i})"))
        .unwrap_or_default();
    (ctx.log)(&format!(
        "Starting task {} -> {}{ide} (branch {branch}).",
        task.id, rule.path
    ));
    let (ok, output) = (ctx.spawn)(&job);
    if ok {
        let mut next: Vec<String> = task
            .labels
            .iter()
            .filter(|l| **l != labels.ready)
            .cloned()
            .collect();
        next.push(labels.working.clone());
        ctx.api.set_labels(&task.id, &next)?;
        (ctx.log)(&format!(
            "Task {} started, labelled \"{}\".",
            task.id, labels.working
        ));
        return Ok(Outcome::Started {
            branch,
            repo: rule.path.clone(),
        });
    }
    (ctx.log)(&format!("The agent did not start for task {}.", task.id));
    let body: String = format!("wt: the agent did not start.\n\n{output}")
        .chars()
        .take(15_000)
        .collect();
    ctx.api.comment(&task.id, &body)?;
    ctx.api
        .set_labels(&task.id, &add_once(&task.labels, &labels.error))?;
    Ok(Outcome::Failed)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueItem {
    pub task: Task,
    pub due: bool,
}

/// Ready tasks no one claimed, oldest first, with their due state.
pub fn queue(api: &dyn Api, t: &TodoistConfig, now: &Zoned) -> Result<Vec<QueueItem>> {
    let l = &t.labels;
    let mut tasks: Vec<Task> = api
        .tasks_with_label(&l.ready)?
        .into_iter()
        .filter(|t| !t.labels.contains(&l.working) && !t.labels.contains(&l.error))
        .collect();
    tasks.sort_by(|a, b| a.added_at.cmp(&b.added_at));
    Ok(tasks
        .into_iter()
        .map(|task| QueueItem {
            due: is_due(&task, now),
            task,
        })
        .collect())
}

fn project_names(api: &dyn Api) -> Result<BTreeMap<String, String>> {
    Ok(api
        .projects()?
        .into_iter()
        .map(|p| (p.id, p.name))
        .collect())
}

/// Splits off the tasks no rule here routes: another machine can own them.
fn routed(
    items: Vec<QueueItem>,
    t: &TodoistConfig,
    projects: &BTreeMap<String, String>,
) -> (Vec<QueueItem>, usize) {
    let all = items.len();
    let mine: Vec<QueueItem> = items
        .into_iter()
        .filter(|i| {
            let name = projects.get(&i.task.project_id).map(String::as_str);
            route(&t.rules, &i.task, name).is_some()
        })
        .collect();
    let others = all - mine.len();
    (mine, others)
}

/// One poll: the oldest due task that a rule routes and no cap holds gets an agent. An idle
/// tick makes no usage call.
pub fn tick(
    ctx: &Ctx,
    now: &Zoned,
    fetch_usage: &dyn Fn() -> Option<Snapshot>,
) -> Result<Option<Outcome>> {
    let items = queue(ctx.api, ctx.todoist, now)?;
    if items.is_empty() {
        (ctx.log)("No Ready tasks to start.");
        return Ok(None);
    }
    let projects = project_names(ctx.api)?;
    let (items, unrouted) = routed(items, ctx.todoist, &projects);
    if unrouted > 0 {
        (ctx.log)(&format!(
            "Left {unrouted} task(s) that no rule here routes."
        ));
    }
    let due: Vec<&Task> = items.iter().filter(|i| i.due).map(|i| &i.task).collect();
    let deferred = items.len() - due.len();
    if due.is_empty() {
        (ctx.log)(&if deferred > 0 {
            format!("No Ready tasks are due yet ({deferred} scheduled for later).")
        } else {
            "No Ready tasks to start.".into()
        });
        return Ok(None);
    }
    if deferred > 0 {
        (ctx.log)(&format!("Skipping {deferred} task(s) scheduled for later."));
    }
    let mut bonus = 0;
    if ctx.config.usage.enabled {
        match fetch_usage() {
            None => (ctx.log)("Usage unknown, starting anyway."),
            Some(u) => {
                let v = usage::check(&ctx.config.usage, &u, now);
                if let Some(h) = v.hold {
                    (ctx.log)(&format!("Holding every task: {h}."));
                    return Ok(None);
                }
                bonus = v.cap_bonus;
            }
        }
    }
    let mut seen: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut read = |p: &str| {
        seen.entry(p.to_string())
            .or_insert_with(|| worktree_branches(&expand_home(p)))
            .clone()
    };
    for task in &due {
        let outcome = dispatch(task, ctx, &projects, &mut read, bonus, false)?;
        if !matches!(outcome, Outcome::AtCapacity(_)) {
            return Ok(Some(outcome));
        }
    }
    (ctx.log)(&format!(
        "Every due task ({}) targets a repo at its cap.",
        due.len()
    ));
    Ok(None)
}

/// `queue start`: the given task, or the oldest due one. Skips the usage gate and caps.
pub fn start_now(ctx: &Ctx, task_id: Option<&str>, now: &Zoned) -> Result<Outcome> {
    let projects = project_names(ctx.api)?;
    let task: Task = match task_id {
        Some(id) => ctx
            .api
            .task(id)?
            .filter(|t| !t.checked)
            .with_context(|| format!("No open Todoist task {id}."))?,
        None => match routed(queue(ctx.api, ctx.todoist, now)?, ctx.todoist, &projects)
            .0
            .into_iter()
            .find(|i| i.due)
        {
            Some(i) => i.task,
            None => bail!("No Ready task that a rule here routes is due."),
        },
    };
    if task.labels.contains(&ctx.todoist.labels.working) {
        bail!("Task {} already has an agent.", task.id);
    }
    dispatch(
        &task,
        ctx,
        &projects,
        &mut |p| worktree_branches(&expand_home(p)),
        0,
        true,
    )
}

/// One watcher per machine. The OS drops the flock when the process exits.
pub struct Lock(#[expect(dead_code, reason = "held for its flock")] std::fs::File);

impl Lock {
    pub fn acquire(path: &Path) -> Result<Self> {
        let mut f = open_lock(path)?;
        match f.try_lock() {
            Ok(()) => {
                use std::io::Write;
                f.set_len(0)?;
                write!(f, "{}", std::process::id())?;
                Ok(Self(f))
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                let pid = std::fs::read_to_string(path).unwrap_or_default();
                bail!("Another `wt watch` is running (pid {}).", pid.trim())
            }
            Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
        }
    }

    /// Waits for the dispatch lock, so a poll and `queue start` never pick the same task.
    pub fn dispatch(log: &dyn Fn(&str)) -> Result<Self> {
        let f = open_lock(&crate::config::state_dir()?.join("dispatch.lock"))?;
        match f.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                log("Waiting for the running queue poll...");
                f.lock()?;
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
        }
        Ok(Self(f))
    }
}

fn open_lock(path: &Path) -> Result<std::fs::File> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    Ok(std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::todoist::{Due, fake::FakeApi};

    fn task(id: &str, labels: &[&str], added: &str) -> Task {
        Task {
            id: id.into(),
            content: format!("Do {id}"),
            project_id: "P".into(),
            labels: labels.iter().map(|s| (*s).to_string()).collect(),
            added_at: added.into(),
            ..Task::default()
        }
    }

    fn rule(path: &str) -> RouteRule {
        RouteRule {
            project: "P".into(),
            path: path.into(),
            ..RouteRule::default()
        }
    }

    fn now() -> Zoned {
        "2026-12-15T12:00[Europe/Paris]".parse().unwrap()
    }

    #[test]
    fn routes_by_project_id_or_name_and_labels() {
        let rules = vec![
            RouteRule {
                labels: vec!["web".into()],
                ..rule("/web")
            },
            RouteRule {
                project: "Work".into(),
                ..rule("/any")
            },
        ];
        let mut t = task("1", &["web"], "");
        assert_eq!(route(&rules, &t, None).unwrap().path, "/web");
        t.labels.clear();
        assert!(route(&rules, &t, None).is_none());
        assert_eq!(route(&rules, &t, Some("Work")).unwrap().path, "/any");
    }

    #[test]
    fn due_dates_are_start_dates() {
        let mut t = task("1", &[], "");
        assert!(is_due(&t, &now()));
        let due = |t: &mut Task, d: &str| {
            t.due = Some(Due { date: d.into() });
            is_due(t, &now())
        };
        assert!(due(&mut t, "2026-12-15"));
        assert!(!due(&mut t, "2026-12-16"));
        assert!(due(&mut t, "2026-12-15T11:59:00"));
        assert!(!due(&mut t, "2026-12-15T12:30:00"));
        assert!(due(&mut t, "2026-12-15T10:30:00Z"));
        assert!(!due(&mut t, "2026-12-15T11:30:00Z"));
        assert!(due(&mut t, "garbage"));
    }

    #[test]
    fn caps() {
        let mut t = TodoistConfig {
            rules: vec![rule("/a"), rule("/b")],
            ..TodoistConfig::default()
        };
        t.max_worktrees_per_repo.insert("/a".into(), 2);
        let mut read = |p: &str| match p {
            "/a" => vec!["x".into(), "y".into()],
            _ => vec!["z".into()],
        };
        assert_eq!(
            check_capacity(&t, "/a", "new", &mut read, 0).as_deref(),
            Some("repo at cap (2/2)")
        );
        assert_eq!(check_capacity(&t, "/a", "x", &mut read, 0), None);
        assert_eq!(check_capacity(&t, "/a", "new", &mut read, 1), None);
        t.max_worktrees = 3;
        assert_eq!(
            check_capacity(&t, "/b", "new", &mut read, 0).as_deref(),
            Some("global cap reached (3/3)")
        );
    }

    #[test]
    fn prompt_template() {
        let t = task("AB", &[], "");
        assert_eq!(
            render_prompt("{{title}} {{url}} {{nope}}", &t),
            "Do AB https://app.todoist.com/app/task/AB {{nope}}"
        );
    }

    struct Run {
        api: FakeApi,
        cfg: Config,
        log: Mutex<Vec<String>>,
        jobs: Mutex<Vec<Job>>,
    }

    fn run(tasks: Vec<Task>, ok: bool, usage: Option<Snapshot>) -> (Run, Option<Outcome>) {
        let mut cfg = Config::default();
        cfg.usage.night = None;
        cfg.todoist = Some(TodoistConfig {
            rules: vec![rule("/nowhere")],
            ..TodoistConfig::default()
        });
        let r = Run {
            api: FakeApi::with(tasks),
            cfg,
            log: Mutex::default(),
            jobs: Mutex::default(),
        };
        let spawn = |j: &Job| {
            r.jobs.lock().unwrap().push(j.clone());
            (ok, "boom".to_string())
        };
        let log = |m: &str| r.log.lock().unwrap().push(m.to_string());
        let ctx = Ctx {
            api: &r.api,
            config: &r.cfg,
            todoist: r.cfg.todoist.as_ref().unwrap(),
            spawn: &spawn,
            log: &log,
        };
        let out = tick(&ctx, &now(), &|| usage).unwrap();
        (r, out)
    }

    #[test]
    fn tick_starts_the_oldest_due_task_and_swaps_labels() {
        let mut later = task("L", &["Agent Ready"], "2026-01-01");
        later.due = Some(Due {
            date: "2027-01-01".into(),
        });
        let tasks = vec![
            task("NEW", &["Agent Ready"], "2026-03-01"),
            task("OLD", &["Agent Ready", "x"], "2026-02-01"),
            task("ERR", &["Agent Ready", "Agent Error"], "2026-01-01"),
            later,
        ];
        let (r, out) = run(tasks, true, None);
        assert!(matches!(out, Some(Outcome::Started { .. })));
        let jobs = r.jobs.lock().unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].branch, "agent/do-old-OLD");
        assert_eq!(r.api.get("OLD").labels, vec!["x", "Agent Working"]);
        assert!(
            r.log
                .lock()
                .unwrap()
                .iter()
                .any(|l| l == "Skipping 1 task(s) scheduled for later.")
        );
    }

    #[test]
    fn failure_labels_error_and_comments() {
        let (r, out) = run(vec![task("T", &["Agent Ready"], "")], false, None);
        assert_eq!(out, Some(Outcome::Failed));
        assert_eq!(r.api.get("T").labels, vec!["Agent Ready", "Agent Error"]);
        assert!(
            r.api
                .log()
                .iter()
                .any(|l| l.contains("did not start") && l.contains("boom"))
        );
    }

    #[test]
    fn usage_hold_starts_nothing() {
        let u = Snapshot {
            weekly_percent: 100.0,
            weekly_resets_at: None,
            session_percent: 0.0,
            session_resets_at: None,
        };
        let (r, out) = run(vec![task("T", &["Agent Ready"], "")], true, Some(u));
        assert_eq!(out, None);
        assert!(r.jobs.lock().unwrap().is_empty());
        assert!(
            r.log
                .lock()
                .unwrap()
                .iter()
                .any(|l| l.starts_with("Holding every task: weekly limit spent"))
        );
    }

    #[test]
    fn unrouted_tasks_stay_untouched_and_do_not_block_routed_ones() {
        let mut other = task("OTHER", &["Agent Ready"], "2026-01-01");
        other.project_id = "ELSEWHERE".into();
        let (r, out) = run(vec![other.clone()], true, None);
        assert_eq!(out, None);
        assert_eq!(r.api.get("OTHER").labels, vec!["Agent Ready"]);
        assert_eq!(r.api.log(), Vec::<String>::new());

        let mine = task("MINE", &["Agent Ready"], "2026-02-01");
        let (r, out) = run(vec![other, mine], true, None);
        assert!(matches!(out, Some(Outcome::Started { .. })));
        assert_eq!(r.api.get("OTHER").labels, vec!["Agent Ready"]);
        assert_eq!(r.api.get("MINE").labels, vec!["Agent Working"]);
    }

    #[test]
    fn a_forced_start_of_an_unrouted_task_writes_nothing() {
        let mut t = task("T", &["Agent Ready"], "");
        t.project_id = "ELSEWHERE".into();
        let api = FakeApi::with(vec![t]);
        let config = Config::default();
        let todoist = TodoistConfig::default();
        let ctx = Ctx {
            api: &api,
            config: &config,
            todoist: &todoist,
            spawn: &|_| panic!("no agent may start"),
            log: &|_| {},
        };
        assert_eq!(
            start_now(&ctx, Some("T"), &now()).unwrap(),
            Outcome::NoRoute
        );
        assert!(start_now(&ctx, None, &now()).is_err());
        assert_eq!(api.log(), Vec::<String>::new());
    }

    #[test]
    fn lock_is_exclusive_and_ignores_a_stale_pid() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("watch.lock");
        std::fs::write(&p, "999999").unwrap();
        let lock = Lock::acquire(&p).unwrap();
        assert_eq!(
            std::fs::read_to_string(&p).unwrap(),
            std::process::id().to_string()
        );
        let err = Lock::acquire(&p).err().unwrap().to_string();
        assert!(err.contains("Another `wt watch`"), "{err}");
        drop(lock);
        Lock::acquire(&p).unwrap();
    }
}
