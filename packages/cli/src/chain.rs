//! `wt chain`: the `next:` tree of an epic or a chain. `wt tasks`: the Ready, Error and orphan lists.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

use anyhow::{Result, bail};
use serde::Serialize;

use crate::config::{Labels, TodoistConfig};
use crate::todoist::{Api, Task, parse_fields, task_url};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Done,
    Working,
    Error,
    Ready,
    Waiting,
}

impl Status {
    /// Error wins over Ready: the dispatcher adds Error and leaves Ready in place.
    pub fn of(t: &Task, l: &Labels) -> Self {
        let has = |n: &String| t.labels.contains(n);
        if t.checked {
            Self::Done
        } else if has(&l.error) {
            Self::Error
        } else if has(&l.working) {
            Self::Working
        } else if has(&l.ready) {
            Self::Ready
        } else {
            Self::Waiting
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Self::Done => "✓",
            Self::Working => "▶",
            Self::Error => "✗",
            Self::Ready => "●",
            Self::Waiting => "○",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Working => "working",
            Self::Error => "error",
            Self::Ready => "ready",
            Self::Waiting => "waiting",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Node {
    pub id: String,
    pub title: String,
    pub url: String,
    pub status: Status,
    pub next: Vec<String>,
}

impl Node {
    fn new(t: &Task, l: &Labels) -> Self {
        Self {
            id: t.id.clone(),
            title: t.content.clone(),
            url: task_url(&t.id),
            status: Status::of(t, l),
            next: parse_fields(&t.description).next,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Chain {
    pub epic: Option<Node>,
    pub complete: bool,
    pub tasks: Vec<Node>,
    /// The tasks no other task names in `next:`.
    pub roots: Vec<String>,
    pub problems: Vec<String>,
}

fn belongs(t: &Task, epic: &str) -> bool {
    t.id != epic
        && (t.parent_id.as_deref() == Some(epic)
            || parse_fields(&t.description).epic.as_deref() == Some(epic))
}

/// The chain of `id`: an epic, a task of an epic (its `epic:` line or parent), or the head of
/// a chain with no epic. Walks every `next:` link, completed tasks included.
pub fn chain(api: &dyn Api, labels: &Labels, id: &str) -> Result<Chain> {
    let Some(start) = api.task(id)? else {
        bail!("No Todoist task has the id {id}.");
    };
    let mut problems = Vec::new();
    let epic_id = parse_fields(&start.description)
        .epic
        .or_else(|| start.parent_id.clone())
        .unwrap_or_else(|| start.id.clone());
    let epic = if epic_id == start.id {
        Some(start.clone())
    } else {
        let e = api.task(&epic_id)?;
        if e.is_none() {
            problems.push(format!("the epic {epic_id} does not exist"));
        }
        e
    };
    // ponytail: members completed more than 89 days ago show only through a next: link.
    let mut seeds: Vec<Task> = match &epic {
        Some(e) => api
            .project_tasks(&e.project_id)?
            .into_iter()
            .chain(api.completed_tasks(&e.project_id)?)
            .filter(|t| belongs(t, &e.id))
            .collect(),
        None => Vec::new(),
    };
    seeds.sort_by(|a, b| (&a.added_at, &a.id).cmp(&(&b.added_at, &b.id)));
    let epic = epic.filter(|e| e.id != start.id || !seeds.is_empty());
    if epic.as_ref().is_none_or(|e| e.id != start.id) && !seeds.iter().any(|t| t.id == start.id) {
        seeds.insert(0, start);
    }

    let mut tasks: Vec<Node> = Vec::new();
    let mut known: HashSet<String> = HashSet::new();
    let mut todo: VecDeque<Task> = seeds.into();
    while let Some(t) = todo.pop_front() {
        if !known.insert(t.id.clone()) {
            continue;
        }
        let node = Node::new(&t, labels);
        for n in &node.next {
            if known.contains(n) || todo.iter().any(|q| q.id == *n) {
                continue;
            }
            match api.task(n)? {
                Some(nt) => todo.push_back(nt),
                None => problems.push(format!(
                    "\"{}\" names the next task {n}, which does not exist",
                    t.content
                )),
            }
        }
        tasks.push(node);
    }

    let by_id: HashMap<&str, &Node> = tasks.iter().map(|n| (n.id.as_str(), n)).collect();
    let mut preds: HashMap<&str, Vec<&Node>> = HashMap::new();
    for n in &tasks {
        for k in &n.next {
            if by_id.contains_key(k.as_str()) {
                preds.entry(k).or_default().push(n);
            }
        }
    }
    for n in &tasks {
        let before = preds.get(n.id.as_str()).map_or(&[][..], Vec::as_slice);
        if n.status == Status::Done {
            for p in before.iter().filter(|p| p.status != Status::Done) {
                problems.push(format!(
                    "\"{}\" is done, but the task before it, \"{}\", is not",
                    n.title, p.title
                ));
            }
        }
        if n.status == Status::Waiting && before.is_empty() {
            problems.push(format!(
                "\"{}\" has no {} label, and no task names it in next:",
                n.title, labels.ready
            ));
        }
    }
    let roots = tasks
        .iter()
        .filter(|n| !preds.contains_key(n.id.as_str()))
        .map(|n| n.id.clone())
        .collect();
    Ok(Chain {
        complete: !tasks.is_empty() && tasks.iter().all(|n| n.status == Status::Done),
        epic: epic.map(|e| Node::new(&e, labels)),
        tasks,
        roots,
        problems,
    })
}

/// The human view: the epic, the tree, the verdict and the problems.
pub fn render(c: &Chain) -> Vec<String> {
    fn line(n: &Node) -> String {
        format!(
            "{} {:<7} {}  {}",
            n.status.icon(),
            n.status.name(),
            n.title,
            n.id
        )
    }
    fn walk<'a>(
        id: &'a str,
        lead: &str,
        kid: &str,
        by_id: &HashMap<&str, &'a Node>,
        seen: &mut HashSet<&'a str>,
        out: &mut Vec<String>,
    ) {
        let n = by_id[id];
        if !seen.insert(&n.id) {
            out.push(format!("{lead}↑ {}  (shown above)", n.title));
            return;
        }
        out.push(format!("{lead}{}", line(n)));
        let kids: Vec<&String> = n
            .next
            .iter()
            .filter(|k| by_id.contains_key(k.as_str()))
            .collect();
        for (i, k) in kids.iter().enumerate() {
            let (b, c) = if i + 1 == kids.len() {
                ("└─ ", "   ")
            } else {
                ("├─ ", "│  ")
            };
            walk(
                k,
                &format!("{kid}{b}"),
                &format!("{kid}{c}"),
                by_id,
                seen,
                out,
            );
        }
    }

    let mut out = Vec::new();
    if let Some(e) = &c.epic {
        out.push(format!("Epic: {}", line(e)));
    }
    let by_id: HashMap<&str, &Node> = c.tasks.iter().map(|n| (n.id.as_str(), n)).collect();
    let mut seen = HashSet::new();
    // A cycle has no root: its tasks are walked after the roots.
    for id in c.roots.iter().chain(c.tasks.iter().map(|n| &n.id)) {
        if !seen.contains(id.as_str()) {
            walk(id, "", "", &by_id, &mut seen, &mut out);
        }
    }
    let done = c.tasks.iter().filter(|n| n.status == Status::Done).count();
    out.push(format!(
        "{done} of {} done. The chain is {}complete.",
        c.tasks.len(),
        if c.complete { "" } else { "not " }
    ));
    if !c.problems.is_empty() {
        out.push("Problems:".into());
        out.extend(c.problems.iter().map(|p| format!("  - {p}")));
    }
    out
}

/// Open tasks of the routed projects that nothing will ever start: no Ready, Working or
/// Error label, no task names them in `next:`, and they are not an epic or a parent.
pub fn orphans(api: &dyn Api, t: &TodoistConfig) -> Result<Vec<Task>> {
    let projects = api.projects()?;
    let ids: BTreeSet<&str> = t
        .rules
        .iter()
        .filter_map(|r| {
            projects
                .iter()
                .find(|p| p.id == r.project || p.name == r.project)
        })
        .map(|p| p.id.as_str())
        .collect();
    let mut open = Vec::new();
    for id in ids {
        open.extend(api.project_tasks(id)?);
    }
    let mut linked: HashSet<String> = HashSet::new();
    for task in &open {
        let f = parse_fields(&task.description);
        linked.extend(f.next);
        linked.extend(f.epic);
        linked.extend(task.parent_id.clone());
    }
    let l = &t.labels;
    let mut out: Vec<Task> = open
        .into_iter()
        .filter(|x| {
            !linked.contains(&x.id)
                && ![&l.ready, &l.working, &l.error]
                    .iter()
                    .any(|n| x.labels.contains(n))
        })
        .collect();
    out.sort_by(|a, b| a.added_at.cmp(&b.added_at));
    Ok(out)
}

/// Tasks with `label`, oldest first.
pub fn labelled(api: &dyn Api, label: &str) -> Result<Vec<Task>> {
    let mut out = api.tasks_with_label(label)?;
    out.sort_by(|a, b| a.added_at.cmp(&b.added_at));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::RouteRule;
    use crate::todoist::fake::FakeApi;

    fn task(id: &str, labels: &[&str], description: &str) -> Task {
        Task {
            id: id.into(),
            content: format!("Task {id}"),
            description: description.into(),
            project_id: "P".into(),
            labels: labels.iter().map(|s| (*s).to_string()).collect(),
            added_at: format!("2026-01-01T00:00:{id}"),
            ..Task::default()
        }
    }

    fn done(mut t: Task) -> Task {
        t.checked = true;
        t
    }

    fn l() -> Labels {
        Labels::default()
    }

    #[test]
    fn epic_tree_shows_each_status_and_completion() {
        let api = FakeApi::with(vec![
            task("E", &[], ""),
            done(task("A", &[], "epic: E\nnext: B, C")),
            task("B", &["Agent Working"], "epic: E\nnext: D"),
            task("C", &["Agent Ready"], "epic: E"),
            task("D", &[], "epic: E"),
        ]);
        let c = chain(&api, &l(), "E").unwrap();
        assert!(!c.complete);
        assert_eq!(c.roots, vec!["A"]);
        assert!(c.problems.is_empty(), "{:?}", c.problems);
        insta::assert_snapshot!(render(&c).join("\n"), @r"
        Epic: ○ waiting Task E  E
        ✓ done    Task A  A
        ├─ ▶ working Task B  B
        │  └─ ○ waiting Task D  D
        └─ ● ready   Task C  C
        1 of 4 done. The chain is not complete.
        ");
    }

    #[test]
    fn a_member_finds_its_epic_and_a_done_chain_is_complete() {
        let member = |id, d| Task {
            parent_id: Some("E".into()),
            ..done(task(id, &[], d))
        };
        let api = FakeApi::with(vec![
            done(task("E", &[], "")),
            member("A", "next: B"),
            member("B", ""),
        ]);
        let c = chain(&api, &l(), "B").unwrap();
        assert_eq!(c.epic.unwrap().id, "E");
        assert_eq!(c.tasks.len(), 2);
        assert!(c.complete);
    }

    #[test]
    fn a_chain_without_epic_starts_at_the_given_task() {
        let api = FakeApi::with(vec![
            task("A", &["Agent Ready"], "next: B"),
            task("B", &[], ""),
        ]);
        let c = chain(&api, &l(), "A").unwrap();
        assert!(c.epic.is_none());
        assert_eq!(c.tasks.len(), 2);
    }

    #[test]
    fn problems_name_broken_links_unreached_tasks_and_order() {
        let api = FakeApi::with(vec![
            task("E", &[], ""),
            task("A", &["Agent Ready"], "epic: E\nnext: B, GONE"),
            done(task("B", &[], "epic: E")),
            task("C", &[], "epic: E"),
        ]);
        let c = chain(&api, &l(), "E").unwrap();
        assert_eq!(
            c.problems,
            vec![
                "\"Task A\" names the next task GONE, which does not exist",
                "\"Task B\" is done, but the task before it, \"Task A\", is not",
                "\"Task C\" has no Agent Ready label, and no task names it in next:",
            ]
        );
    }

    #[test]
    fn a_cycle_still_renders_every_task() {
        let api = FakeApi::with(vec![task("A", &[], "next: B"), task("B", &[], "next: A")]);
        let c = chain(&api, &l(), "A").unwrap();
        assert_eq!(c.roots, Vec::<String>::new());
        let out = render(&c);
        assert!(out[0].contains("Task A"));
        assert!(out[1].contains("Task B"));
        assert!(out[2].contains("↑ Task A"));
    }

    #[test]
    fn unknown_task_is_an_error() {
        assert!(chain(&FakeApi::default(), &l(), "X").is_err());
    }

    #[test]
    fn orphans_skip_labelled_chained_and_epic_tasks() {
        let api = FakeApi::with(vec![
            task("E", &[], ""),
            task("A", &["Agent Ready"], "epic: E\nnext: B"),
            task("B", &[], "epic: E"),
            task("O", &[], ""),
            task("W", &["Agent Working"], ""),
            task("X", &["Agent Error"], ""),
            Task {
                project_id: "OTHER".into(),
                ..task("U", &[], "")
            },
        ]);
        api.projects.lock().unwrap().push(crate::todoist::Project {
            id: "P".into(),
            name: "Work".into(),
        });
        let t = TodoistConfig {
            rules: vec![RouteRule {
                project: "Work".into(),
                ..RouteRule::default()
            }],
            ..TodoistConfig::default()
        };
        let ids: Vec<String> = orphans(&api, &t)
            .unwrap()
            .into_iter()
            .map(|t| t.id)
            .collect();
        assert_eq!(ids, vec!["O"]);
    }
}
