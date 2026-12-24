//! Todoist REST v1, the task fields wt reads, and finishing a task after its prune.

use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::config::TodoistConfig;
use crate::forge::PullRequest;
use crate::ui::Ui;

const BASE: &str = "https://api.todoist.com/api/v1";

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Due {
    /// `YYYY-MM-DD`, `YYYY-MM-DDTHH:MM:SS` (floating), or with a zone (absolute).
    pub date: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Task {
    pub id: String,
    pub content: String,
    #[serde(default)]
    pub description: String,
    pub project_id: String,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub added_at: String,
    #[serde(default)]
    pub due: Option<Due>,
    #[serde(default)]
    pub checked: bool,
    #[serde(default)]
    pub parent_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
}

pub fn task_url(id: &str) -> String {
    format!("https://app.todoist.com/app/task/{id}")
}

pub trait Api: Send + Sync {
    fn tasks_with_label(&self, label: &str) -> Result<Vec<Task>>;
    fn set_labels(&self, task_id: &str, labels: &[String]) -> Result<()>;
    fn comment(&self, task_id: &str, content: &str) -> Result<()>;
    /// Open or completed. `None` when no task has this id.
    fn task(&self, task_id: &str) -> Result<Option<Task>>;
    fn close(&self, task_id: &str) -> Result<()>;
    fn project_tasks(&self, project_id: &str) -> Result<Vec<Task>>;
    /// Tasks of the project completed in the last 89 days, the most Todoist gives in one query.
    fn completed_tasks(&self, project_id: &str) -> Result<Vec<Task>>;
    fn projects(&self) -> Result<Vec<Project>>;
}

pub struct Client {
    token: String,
    base: String,
    agent: ureq::Agent,
}

#[derive(Deserialize)]
struct Page<T> {
    #[serde(alias = "items")]
    results: Vec<T>,
    next_cursor: Option<String>,
}

impl Client {
    /// `WT_TODOIST_URL` points the client at a test server.
    pub fn new(token: String) -> Self {
        Self::with_base(
            token,
            std::env::var("WT_TODOIST_URL").unwrap_or_else(|_| BASE.into()),
        )
    }

    pub fn with_base(token: String, base: String) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(20)))
            .http_status_as_error(false)
            .build()
            .into();
        Self { token, base, agent }
    }

    pub fn from_config(t: &TodoistConfig) -> Result<Self> {
        Ok(Self::new(token(t)?))
    }

    fn send(
        &self,
        method: &str,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> Result<(u16, String)> {
        let url = format!("{}{path}", self.base);
        let auth = format!("Bearer {}", self.token);
        let mut res = match (method, body) {
            ("GET", _) => self.agent.get(&url).header("Authorization", &auth).call(),
            (_, Some(b)) => self
                .agent
                .post(&url)
                .header("Authorization", &auth)
                .send_json(b),
            (_, None) => self
                .agent
                .post(&url)
                .header("Authorization", &auth)
                .send_empty(),
        }
        .with_context(|| format!("Todoist {method} {path}"))?;
        let status = res.status().as_u16();
        let text = res.body_mut().read_to_string().unwrap_or_default();
        Ok((status, text))
    }

    fn ok(&self, method: &str, path: &str, body: Option<serde_json::Value>) -> Result<String> {
        let (status, text) = self.send(method, path, body)?;
        if !(200..300).contains(&status) {
            bail!("Todoist {method} {path} failed: {status}");
        }
        Ok(text)
    }

    fn paginate<T: for<'de> Deserialize<'de>>(&self, path: &str) -> Result<Vec<T>> {
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let sep = if path.contains('?') { '&' } else { '?' };
            let p = match &cursor {
                Some(c) => format!("{path}{sep}cursor={}", encode(c)),
                None => path.to_string(),
            };
            let page: Page<T> =
                serde_json::from_str(&self.ok("GET", &p, None)?).context("Todoist page")?;
            out.extend(page.results);
            match page.next_cursor {
                Some(c) if !c.is_empty() => cursor = Some(c),
                _ => return Ok(out),
            }
        }
    }
}

fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

impl Api for Client {
    fn tasks_with_label(&self, label: &str) -> Result<Vec<Task>> {
        self.paginate(&format!("/tasks?label={}", encode(label)))
    }

    fn set_labels(&self, task_id: &str, labels: &[String]) -> Result<()> {
        self.ok(
            "POST",
            &format!("/tasks/{}", encode(task_id)),
            Some(json!({ "labels": labels })),
        )
        .map(drop)
    }

    fn comment(&self, task_id: &str, content: &str) -> Result<()> {
        self.ok(
            "POST",
            "/comments",
            Some(json!({ "task_id": task_id, "content": content })),
        )
        .map(drop)
    }

    fn task(&self, task_id: &str) -> Result<Option<Task>> {
        let (status, text) = self.send("GET", &format!("/tasks/{}", encode(task_id)), None)?;
        // 400 is what a malformed id gets.
        if status == 404 || status == 400 {
            return Ok(None);
        }
        if !(200..300).contains(&status) {
            bail!("Todoist GET /tasks/{task_id} failed: {status}");
        }
        Ok(Some(serde_json::from_str(&text).context("Todoist task")?))
    }

    fn close(&self, task_id: &str) -> Result<()> {
        self.ok("POST", &format!("/tasks/{}/close", encode(task_id)), None)
            .map(drop)
    }

    fn project_tasks(&self, project_id: &str) -> Result<Vec<Task>> {
        self.paginate(&format!("/tasks?project_id={}", encode(project_id)))
    }

    fn completed_tasks(&self, project_id: &str) -> Result<Vec<Task>> {
        let now = jiff::Timestamp::now();
        let since = now.checked_sub(jiff::SignedDuration::from_hours(89 * 24))?;
        let fmt = |t: jiff::Timestamp| encode(&t.strftime("%Y-%m-%dT%H:%M:%SZ").to_string());
        self.paginate(&format!(
            "/tasks/completed/by_completion_date?project_id={}&since={}&until={}",
            encode(project_id),
            fmt(since),
            fmt(now.checked_add(jiff::SignedDuration::from_hours(1))?),
        ))
    }

    fn projects(&self) -> Result<Vec<Project>> {
        self.paginate("/projects")
    }
}

/// `TODOIST_API_TOKEN`, else the output of `token_command`.
pub fn token(t: &TodoistConfig) -> Result<String> {
    if let Ok(v) = std::env::var("TODOIST_API_TOKEN")
        && !v.trim().is_empty()
    {
        return Ok(v.trim().to_string());
    }
    if t.token_command.trim().is_empty() {
        bail!("No Todoist token. Set TODOIST_API_TOKEN or todoist.token_command.");
    }
    let out = crate::exec::run(
        "sh",
        &["-c", &t.token_command],
        None,
        Some(Duration::from_secs(10)),
    );
    let tok = out.stdout.trim();
    if !out.success() || tok.is_empty() {
        bail!(
            "todoist.token_command printed no token ({})",
            out.stderr.trim()
        );
    }
    Ok(tok.to_string())
}

/// The Todoist id at the end of a branch the dispatcher made: a 16-char id with an
/// uppercase letter, or 10+ digits. A slug word is lowercase, so `fix-login-2` has none.
pub fn task_id_in_branch(branch: &str) -> Option<&str> {
    let id = branch.rsplit('-').next()?;
    let alnum = !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric());
    let v1 = id.len() == 16 && id.chars().any(|c| c.is_ascii_uppercase());
    let legacy = id.len() >= 10 && id.chars().all(|c| c.is_ascii_digit());
    (alnum && branch.contains('-') && (v1 || legacy)).then_some(id)
}

/// Lowercase ASCII words joined by dashes, at most 50 chars. `task` when nothing is left.
pub fn slugify(input: &str) -> String {
    let mut s = String::new();
    for c in input.chars().filter(char::is_ascii) {
        if c.is_ascii_alphanumeric() {
            s.push(c.to_ascii_lowercase());
        } else if !s.ends_with('-') {
            s.push('-');
        }
    }
    let s = s.trim_matches('-');
    let s: String = s.chars().take(50).collect();
    let s = s.trim_end_matches('-');
    if s.is_empty() {
        "task".into()
    } else {
        s.into()
    }
}

pub fn branch_name(prefix: &str, title: &str, id: &str) -> String {
    format!("{prefix}{}-{id}", slugify(title))
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Fields {
    pub next: Vec<String>,
    pub epic: Option<String>,
}

/// The `next:` and `epic:` lines at the top of a description. The first other line
/// ends them. A pasted task URL keeps only its id.
pub fn parse_fields(description: &str) -> Fields {
    let mut f = Fields::default();
    for line in description.lines() {
        let Some((key, rest)) = line.trim_start().split_once(':') else {
            break;
        };
        let key = key.trim().to_lowercase();
        if key != "next" && key != "epic" {
            break;
        }
        let ids: Vec<String> = rest.split(',').filter_map(id_of).collect();
        if key == "next" {
            f.next.extend(ids);
        } else {
            f.epic = ids.into_iter().next();
        }
    }
    f
}

/// A task id, or the id at the end of a pasted task URL.
pub fn id_of(v: &str) -> Option<String> {
    v.trim()
        .rsplit(['/', '-'])
        .next()
        .filter(|v| !v.is_empty())
        .map(String::from)
}

/// Complete `task_id` for merged `pr`, mark each open `next:` task Ready, and close the
/// epic once nothing open belongs to it. Safe to run twice.
pub fn finish(
    api: &dyn Api,
    labels: &crate::config::Labels,
    task_id: &str,
    pr: &PullRequest,
    ui: &dyn Ui,
) -> Result<()> {
    let Some(task) = api.task(task_id)? else {
        ui.warn(&format!("Todoist: task {task_id} not found."));
        return Ok(());
    };
    if !task.checked {
        let kept: Vec<String> = task
            .labels
            .iter()
            .filter(|l| **l != labels.working)
            .cloned()
            .collect();
        api.set_labels(task_id, &kept)?;
        api.close(task_id)?;
        api.comment(task_id, &format!("Merged in PR #{} {}", pr.number, pr.url))?;
        ui.ok(&format!("✓ Todoist: completed \"{}\"", task.content));
    }
    let fields = parse_fields(&task.description);
    let mut broken = Vec::new();
    for id in &fields.next {
        match api.task(id)? {
            None => broken.push(format!("next task {id} is missing")),
            Some(n) if n.checked => broken.push(format!("next task {id} is already completed")),
            Some(n) if n.labels.contains(&labels.ready) || n.labels.contains(&labels.working) => {}
            Some(n) => {
                let mut l = n.labels.clone();
                l.push(labels.ready.clone());
                api.set_labels(id, &l)?;
                ui.ok(&format!("→ Todoist: \"{}\" is {}", n.content, labels.ready));
            }
        }
    }
    if let Some(epic_id) = &fields.epic {
        match api.task(epic_id)? {
            None => broken.push(format!("epic {epic_id} is missing")),
            Some(e) if e.checked => {}
            Some(e) => {
                let belongs = |t: &Task| {
                    t.id != *epic_id
                        && (t.parent_id.as_deref() == Some(epic_id)
                            || parse_fields(&t.description).epic.as_ref() == Some(epic_id))
                };
                if !api.project_tasks(&e.project_id)?.iter().any(belongs) {
                    api.close(epic_id)?;
                    api.comment(
                        epic_id,
                        &format!(
                            "All tasks done. The last one merged in PR #{} {}",
                            pr.number, pr.url
                        ),
                    )?;
                    let msg = format!("Epic done: {}", e.content);
                    ui.ok(&format!("🎉 Todoist: {msg}"));
                    notify(&msg);
                }
            }
        }
    }
    if !broken.is_empty() {
        for b in &broken {
            ui.warn(&format!("⚠ Todoist: {b}."));
        }
        let body = broken
            .iter()
            .map(|b| format!("- {b}"))
            .collect::<Vec<_>>()
            .join("\n");
        api.comment(task_id, &format!("wt prune: broken chain.\n{body}"))?;
    }
    Ok(())
}

fn notify(msg: &str) {
    if cfg!(target_os = "macos") {
        let script = format!(
            "display notification {} with title \"wt\"",
            serde_json::Value::from(msg)
        );
        let _ = std::process::Command::new("osascript")
            .args(["-e", &script])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map(|mut c| std::thread::spawn(move || c.wait()));
    }
}

/// The prune hook: finish the task behind `branch` when its PR merged. Never fails:
/// the worktree is already gone, so every error becomes one line.
pub fn finish_pruned(
    todoist: Option<&TodoistConfig>,
    branch: &str,
    merged: Option<&PullRequest>,
    ui: &dyn Ui,
) {
    // Two sibling tasks that finish at once must not both close their epic.
    static ONE: Mutex<()> = Mutex::new(());
    let (Some(id), Some(pr)) = (task_id_in_branch(branch), merged) else {
        return;
    };
    let Some(t) = todoist else {
        ui.dim("Todoist: not configured, task left as is.");
        return;
    };
    let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
    let result = Client::from_config(t).and_then(|api| finish(&api, &t.labels, id, pr, ui));
    if let Err(e) = result {
        ui.warn(&format!(
            "Todoist: stopped ({e:#}). Finish {} by hand.",
            task_url(id)
        ));
    }
}

#[cfg(test)]
pub mod fake {
    use std::collections::BTreeMap;

    use super::*;

    /// In-memory Todoist. `log` records every write.
    #[derive(Default)]
    pub struct FakeApi {
        pub tasks: Mutex<BTreeMap<String, Task>>,
        pub log: Mutex<Vec<String>>,
        pub projects: Mutex<Vec<Project>>,
    }

    impl FakeApi {
        pub fn with(tasks: Vec<Task>) -> Self {
            let f = Self::default();
            for t in tasks {
                f.tasks.lock().unwrap().insert(t.id.clone(), t);
            }
            f
        }
        pub fn get(&self, id: &str) -> Task {
            self.tasks.lock().unwrap()[id].clone()
        }
        pub fn log(&self) -> Vec<String> {
            self.log.lock().unwrap().clone()
        }
    }

    impl Api for FakeApi {
        fn tasks_with_label(&self, label: &str) -> Result<Vec<Task>> {
            Ok(self
                .tasks
                .lock()
                .unwrap()
                .values()
                .filter(|t| !t.checked && t.labels.iter().any(|l| l == label))
                .cloned()
                .collect())
        }
        fn set_labels(&self, id: &str, labels: &[String]) -> Result<()> {
            self.log
                .lock()
                .unwrap()
                .push(format!("labels {id} {labels:?}"));
            if let Some(t) = self.tasks.lock().unwrap().get_mut(id) {
                t.labels = labels.to_vec();
            }
            Ok(())
        }
        fn comment(&self, id: &str, content: &str) -> Result<()> {
            self.log
                .lock()
                .unwrap()
                .push(format!("comment {id} {content}"));
            Ok(())
        }
        fn task(&self, id: &str) -> Result<Option<Task>> {
            Ok(self.tasks.lock().unwrap().get(id).cloned())
        }
        fn close(&self, id: &str) -> Result<()> {
            self.log.lock().unwrap().push(format!("close {id}"));
            if let Some(t) = self.tasks.lock().unwrap().get_mut(id) {
                t.checked = true;
            }
            Ok(())
        }
        fn project_tasks(&self, project: &str) -> Result<Vec<Task>> {
            Ok(self
                .tasks
                .lock()
                .unwrap()
                .values()
                .filter(|t| !t.checked && t.project_id == project)
                .cloned()
                .collect())
        }
        fn completed_tasks(&self, project: &str) -> Result<Vec<Task>> {
            Ok(self
                .tasks
                .lock()
                .unwrap()
                .values()
                .filter(|t| t.checked && t.project_id == project)
                .cloned()
                .collect())
        }
        fn projects(&self) -> Result<Vec<Project>> {
            Ok(self.projects.lock().unwrap().clone())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::FakeApi;
    use super::*;
    use crate::config::Labels;
    use crate::forge::PrState;
    use crate::ui::RecordingUi;

    fn task(id: &str, labels: &[&str], description: &str) -> Task {
        Task {
            id: id.into(),
            content: format!("task {id}"),
            description: description.into(),
            project_id: "p".into(),
            labels: labels.iter().map(|s| (*s).to_string()).collect(),
            ..Task::default()
        }
    }

    fn pr() -> PullRequest {
        PullRequest {
            number: 7,
            title: "t".into(),
            url: "https://x/7".into(),
            state: PrState::Merged,
            ended_at: None,
        }
    }

    #[test]
    fn task_ids_in_branches() {
        assert_eq!(
            task_id_in_branch("agent/fix-login-6cFvM833Wp4whXXW"),
            Some("6cFvM833Wp4whXXW")
        );
        assert_eq!(
            task_id_in_branch("agent/fix-login-1234567890"),
            Some("1234567890")
        );
        assert_eq!(task_id_in_branch("fix-login-2"), None);
        assert_eq!(task_id_in_branch("agent/fix-loginabcdefghijkl"), None);
        assert_eq!(task_id_in_branch("6cFvM833Wp4whXXW"), None);
    }

    #[test]
    fn slugs_and_branch_names() {
        assert_eq!(slugify("Fix: Login 🎉 redirect!"), "fix-login-redirect");
        assert_eq!(slugify("🎉"), "task");
        assert_eq!(slugify(&"a".repeat(60)).len(), 50);
        assert_eq!(branch_name("agent/", "Fix it", "ID"), "agent/fix-it-ID");
    }

    #[test]
    fn fields_are_leading_lines_only() {
        let f = parse_fields(
            "next: https://app.todoist.com/app/task/do-it-AAA, BBB\nepic: CCC\nbody\nnext: DDD",
        );
        assert_eq!(f.next, vec!["AAA", "BBB"]);
        assert_eq!(f.epic.as_deref(), Some("CCC"));
        assert_eq!(parse_fields("hello\nnext: x"), Fields::default());
    }

    #[test]
    fn finish_completes_releases_next_and_closes_the_epic() {
        let api = FakeApi::with(vec![
            task("T", &["Agent Working", "x"], "next: N\nepic: E"),
            task("N", &[], ""),
            task("E", &[], ""),
        ]);
        let ui = RecordingUi::default();
        finish(&api, &Labels::default(), "T", &pr(), &ui).unwrap();
        assert!(api.get("T").checked);
        assert_eq!(api.get("T").labels, vec!["x"]);
        assert_eq!(api.get("N").labels, vec!["Agent Ready"]);
        assert!(api.get("E").checked);
        assert!(
            api.log()
                .contains(&"comment T Merged in PR #7 https://x/7".to_string())
        );
    }

    #[test]
    fn epic_stays_open_while_a_task_names_it() {
        let api = FakeApi::with(vec![
            task("T", &[], "epic: E"),
            task("O", &[], "epic: E"),
            task("E", &[], ""),
        ]);
        finish(
            &api,
            &Labels::default(),
            "T",
            &pr(),
            &RecordingUi::default(),
        )
        .unwrap();
        assert!(!api.get("E").checked);
    }

    #[test]
    fn broken_chain_is_commented() {
        let api = FakeApi::with(vec![task("T", &[], "next: GONE")]);
        let ui = RecordingUi::default();
        finish(&api, &Labels::default(), "T", &pr(), &ui).unwrap();
        assert!(
            api.log()
                .iter()
                .any(|l| l.contains("broken chain") && l.contains("GONE is missing"))
        );
    }

    #[test]
    fn running_twice_leaves_a_ready_next_alone() {
        let api = FakeApi::with(vec![task("T", &[], "next: N"), task("N", &[], "")]);
        let labels = Labels::default();
        finish(&api, &labels, "T", &pr(), &RecordingUi::default()).unwrap();
        finish(&api, &labels, "T", &pr(), &RecordingUi::default()).unwrap();
        assert_eq!(api.get("N").labels, vec!["Agent Ready"]);
    }

    #[test]
    fn client_paginates_and_maps_missing_to_none() {
        let mut server = mockito::Server::new();
        let p1 = server
            .mock("GET", "/tasks?label=Agent%20Ready")
            .match_header("authorization", "Bearer tok")
            .with_body(
                r#"{"results":[{"id":"1","content":"a","project_id":"p"}],"next_cursor":"c 2"}"#,
            )
            .create();
        let p2 = server
            .mock("GET", "/tasks?label=Agent%20Ready&cursor=c%202")
            .with_body(
                r#"{"results":[{"id":"2","content":"b","project_id":"p"}],"next_cursor":null}"#,
            )
            .create();
        let missing = server.mock("GET", "/tasks/nope").with_status(404).create();
        let c = Client::with_base("tok".into(), server.url());
        let ids: Vec<String> = c
            .tasks_with_label("Agent Ready")
            .unwrap()
            .into_iter()
            .map(|t| t.id)
            .collect();
        assert_eq!(ids, vec!["1", "2"]);
        assert_eq!(c.task("nope").unwrap(), None);
        p1.assert();
        p2.assert();
        missing.assert();
    }
}
