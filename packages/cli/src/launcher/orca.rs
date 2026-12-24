//! Orca through its CLI: `repo add`, then `agent launch` or `terminal create`.
//!
//! wt makes worktrees with plain git. Orca ignores them in a repo whose
//! external-worktree visibility is off, and only its UI can change that setting:
//! Orca holds it in memory and rewrites its state file, so never patch the file.

use std::path::Path;
use std::time::Duration;

use serde_json::Value;

use super::{AgentRequest, Focus, Launcher, Target};
use crate::exec::{self, Output};
use crate::template;
use crate::ui::{Answer, Ui};

const RUNTIME_POLL_ATTEMPTS: usize = 6;
const RUNTIME_POLL_DELAY: Duration = Duration::from_millis(500);
/// A wedged runtime must not block a removal.
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

pub const WORKTREE_INVISIBLE_HINT: &str =
    "  Orca can't see this worktree. wt creates worktrees with plain git, and
  Orca ignores them in a repo whose external-worktree visibility is off.
  Fix: in Orca, open this repo's settings and enable showing its external
  worktrees, then retry. No CLI or config file sets it: Orca rewrites its
  state file from memory.";

pub type Runner = Box<dyn Fn(&[String], Option<Duration>) -> Output + Send + Sync>;

pub struct Orca {
    pub runner: Runner,
    pub sleep: Box<dyn Fn(Duration) + Send + Sync>,
}

impl Default for Orca {
    fn default() -> Self {
        Self {
            runner: Box::new(|args, timeout| {
                let a: Vec<&str> = args.iter().map(String::as_str).collect();
                exec::run("orca", &a, None, timeout)
            }),
            sleep: Box::new(std::thread::sleep),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Surface {
    Terminal,
    Chat,
}

impl Surface {
    fn as_str(self) -> &'static str {
        match self {
            Self::Terminal => "terminal",
            Self::Chat => "chat",
        }
    }
}

pub struct AgentLaunch<'a> {
    pub agent: &'a str,
    pub prompt: &'a str,
    pub model: Option<&'a str>,
    pub surface: Surface,
}

fn strings(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| (*s).to_string()).collect()
}

pub fn launch_args(worktree: &Path, agent: Option<&AgentLaunch>, focus: Focus) -> Vec<String> {
    let wt = format!("path:{}", worktree.display());
    let mut a = match agent {
        Some(ag) => {
            let mut a = strings(&["agent", "launch", "--agent", ag.agent, "--worktree", &wt]);
            a.extend(strings(&[
                "--surface",
                ag.surface.as_str(),
                "--prompt",
                ag.prompt,
            ]));
            if let Some(m) = ag.model {
                a.extend(strings(&["--model", m]));
            }
            if focus == Focus::Reveal {
                a.push("--focus".into());
            }
            a
        }
        None => strings(&["terminal", "create", "--worktree", &wt]),
    };
    a.push("--json".into());
    a
}

fn json(out: &Output) -> Option<Value> {
    serde_json::from_str(&out.stdout).ok()
}

/// Exit 0 and, when the payload says so, `ok: true`.
pub fn is_success(out: &Output) -> bool {
    out.success()
        && json(out)
            .and_then(|v| v.get("ok")?.as_bool())
            .unwrap_or(true)
}

fn is_reachable(out: &Output) -> bool {
    out.success()
        && json(out)
            .and_then(|v| v.pointer("/result/runtime/reachable")?.as_bool())
            .unwrap_or(false)
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct OrcaError {
    pub code: String,
    pub message: String,
    pub recovery: String,
}

/// Orca puts the reason in the JSON payload on stdout and leaves stderr empty.
pub fn parse_error(out: &Output) -> OrcaError {
    let Some(e) = json(out).and_then(|v| v.get("error").cloned()) else {
        return OrcaError::default();
    };
    let s = |k: &str| {
        e.get(k)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let recovery = match e.pointer("/data/recoveryCommand") {
        Some(Value::Array(a)) if a.iter().all(Value::is_string) => a
            .iter()
            .filter_map(Value::as_str)
            .map(quote_arg)
            .collect::<Vec<_>>()
            .join(" "),
        Some(Value::String(c)) if !c.trim().is_empty() => c.trim().to_string(),
        _ => match e.pointer("/data/operationId").and_then(Value::as_str) {
            Some(id) if !id.is_empty() => format!("the same command with --retry-launch {id}"),
            _ => String::new(),
        },
    };
    OrcaError {
        code: s("code"),
        message: s("message"),
        recovery,
    }
}

fn quote_arg(a: &str) -> String {
    if !a.is_empty()
        && a.chars()
            .all(|c| c.is_alphanumeric() || "_@%+=:,./-".contains(c))
    {
        a.to_string()
    } else {
        template::shell_quote(a)
    }
}

fn failure_detail(out: &Output) -> String {
    let OrcaError { code, message, .. } = parse_error(out);
    let detail = if !message.is_empty() && message != code {
        message
    } else {
        out.stderr.trim().to_string()
    };
    match (detail.is_empty(), code.is_empty()) {
        (true, true) => String::new(),
        (true, false) => format!(" ({code})"),
        (false, true) => format!(": {detail}"),
        (false, false) => format!(": {detail} ({code})"),
    }
}

fn terminal_handle(out: &Output) -> Option<String> {
    json(out)?
        .pointer("/result/terminal/handle")?
        .as_str()
        .filter(|h| !h.is_empty())
        .map(String::from)
}

impl Orca {
    fn run(&self, args: &[String]) -> Output {
        (self.runner)(args, None)
    }

    fn ensure_runtime(&self, ui: &dyn Ui) -> bool {
        let status = self.run(&strings(&["status", "--json"]));
        if status.code.is_none() {
            spawn_failure(&status, ui);
            return false;
        }
        if is_reachable(&status) {
            return true;
        }
        ui.warn("⚠ Orca runtime is not running — launching Orca…");
        let opened = self.run(&strings(&["open", "--json"]));
        if opened.code.is_none() {
            spawn_failure(&opened, ui);
            return false;
        }
        for attempt in 0..RUNTIME_POLL_ATTEMPTS {
            if is_reachable(&self.run(&strings(&["status", "--json"]))) {
                return true;
            }
            if attempt + 1 < RUNTIME_POLL_ATTEMPTS {
                (self.sleep)(RUNTIME_POLL_DELAY);
            }
        }
        ui.warn("⚠ Orca runtime did not become ready. Open Orca (or run `orca open`), then retry.");
        false
    }

    /// Runtime, `repo add`, then `launch`. A `selector_not_found` launch gets the
    /// visibility hint and a retry prompt. A lost reply is never retried as a fresh
    /// launch: the agent may already run, so the safe retry command is printed.
    pub fn flow(
        &self,
        repo_root: &Path,
        launch: &[String],
        switch_after: bool,
        ui: &dyn Ui,
    ) -> bool {
        if !self.ensure_runtime(ui) {
            return false;
        }
        let added = self.run(&strings(&[
            "repo",
            "add",
            "--path",
            &repo_root.display().to_string(),
            "--json",
        ]));
        if !is_success(&added) {
            ui.error(&format!(
                "✗ orca repo add failed{}.",
                failure_detail(&added)
            ));
            return false;
        }
        let label = format!("orca {} {}", launch[0], launch[1]);
        let mut out = self.run(launch);
        while !is_success(&out) && parse_error(&out).code == "selector_not_found" {
            ui.error(&format!("✗ {label} failed{}.", failure_detail(&out)));
            ui.warn(WORKTREE_INVISIBLE_HINT);
            if !ui.interactive()
                || ui.confirm(
                    "Enabled external-worktree visibility for this repo in Orca? Retry?",
                    true,
                ) != Answer::Yes
            {
                return false;
            }
            out = self.run(launch);
        }
        if !is_success(&out) {
            ui.error(&format!("✗ {label} failed{}.", failure_detail(&out)));
            let rec = parse_error(&out).recovery;
            if !rec.is_empty() {
                ui.info(&format!("  To retry safely, run {rec}"));
            }
            return false;
        }
        if switch_after && let Some(h) = terminal_handle(&out) {
            let _ = self.run(&strings(&[
                "terminal",
                "switch",
                "--terminal",
                &h,
                "--json",
            ]));
        }
        true
    }
}

fn spawn_failure(out: &Output, ui: &dyn Ui) {
    let detail = out.stderr.trim();
    ui.error(&format!(
        "✗ Could not run orca (is it installed and on your PATH?){}",
        if detail.is_empty() {
            String::new()
        } else {
            format!(": {detail}")
        }
    ));
}

impl Launcher for Orca {
    fn open(&self, t: &Target, focus: Focus, ui: &dyn Ui) -> bool {
        // `terminal create --focus` times out waiting for the handle, so focus is a
        // best-effort `terminal switch` afterwards.
        let opened = self.flow(
            t.repo_root,
            &launch_args(t.worktree, None, focus),
            focus == Focus::Reveal,
            ui,
        );
        if opened {
            ui.ok("✓ Opened orca");
        }
        opened
    }

    /// Orca builds the agent command line from its own per-agent settings: wt passes
    /// only the agent id (first word of `agent_command`), the prompt and a model.
    fn start_agent(&self, t: &Target, req: &AgentRequest, focus: Focus, ui: &dyn Ui) -> bool {
        let vars = template::worktree_vars(t.branch, t.repo_root, t.worktree, None);
        let command = template::expand(&t.config.agent_command, &vars);
        let Some(first) = command.split_whitespace().next() else {
            ui.error("No agent_command configured. Set it with `wt config`.");
            self.open(t, focus, ui);
            return false;
        };
        let agent = Path::new(first.trim_matches('\''))
            .file_name()
            .map_or_else(|| first.to_string(), |n| n.to_string_lossy().into_owned());
        let surface = match t.config.orca_surface.as_str() {
            "chat" => Surface::Chat,
            "terminal" => Surface::Terminal,
            other => {
                ui.warn(&format!(
                    "⚠ Invalid orca_surface \"{other}\" in config; using \"terminal\". Valid values: terminal, chat"
                ));
                Surface::Terminal
            }
        };
        let model = if req.model.is_empty() {
            template::model_in(&command)
        } else {
            Some(req.model.to_string())
        };
        ui.dim("Starting agent in Orca…");
        let launch = AgentLaunch {
            agent: &agent,
            prompt: req.prompt,
            model: model.as_deref(),
            surface,
        };
        let started = self.flow(
            t.repo_root,
            &launch_args(t.worktree, Some(&launch), focus),
            false,
            ui,
        );
        if started {
            ui.ok("✓ Agent started");
        }
        started
    }
}

/// Stops the worktree's agent and closes its terminal. Silent and bounded: it only
/// probes the runtime (never opens Orca) and swallows every failure.
pub fn stop(worktree: &Path) {
    // The unit tests run with the developer's PATH, where `orca` is real.
    if cfg!(test) {
        return;
    }
    stop_with(worktree, &Orca::default().runner);
}

pub fn stop_with(worktree: &Path, runner: &Runner) {
    let status = runner(&strings(&["status", "--json"]), Some(STOP_TIMEOUT));
    if !is_reachable(&status) {
        return;
    }
    let wt = format!("path:{}", worktree.display());
    let _ = runner(
        &strings(&["terminal", "stop", "--worktree", &wt, "--json"]),
        Some(STOP_TIMEOUT),
    );
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::config::RepoConfig;
    use crate::ui::RecordingUi;

    fn out(code: i32, stdout: &str) -> Output {
        Output {
            code: Some(code),
            stdout: stdout.into(),
            stderr: String::new(),
        }
    }

    const UP: &str = r#"{"ok":true,"result":{"runtime":{"reachable":true}}}"#;
    const DOWN: &str = r#"{"ok":true,"result":{"runtime":{"reachable":false}}}"#;

    /// Replays `replies` in order and records every argv.
    fn scripted(replies: Vec<Output>) -> (Orca, Arc<Mutex<Vec<Vec<String>>>>) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let replies = Arc::new(Mutex::new(replies.into_iter().rev().collect::<Vec<_>>()));
        let c = Arc::clone(&calls);
        let orca = Orca {
            runner: Box::new(move |args, _| {
                c.lock().unwrap().push(args.to_vec());
                replies
                    .lock()
                    .unwrap()
                    .pop()
                    .unwrap_or_else(|| out(0, "{}"))
            }),
            sleep: Box::new(|_| {}),
        };
        (orca, calls)
    }

    fn target(cfg: &RepoConfig) -> Target<'_> {
        Target {
            repo_root: Path::new("/r"),
            worktree: Path::new("/r-x"),
            branch: "x",
            config: cfg,
        }
    }

    #[test]
    fn agent_launch_args() {
        let cfg = RepoConfig {
            agent_command: "claude --model opus".into(),
            ..RepoConfig::default()
        };
        let (orca, calls) = scripted(vec![out(0, UP), out(0, "{}"), out(0, r#"{"ok":true}"#)]);
        let ui = RecordingUi::default();
        let req = AgentRequest {
            prompt: "do it",
            mode: "auto",
            model: "",
        };
        assert!(orca.start_agent(&target(&cfg), &req, Focus::Reveal, &ui));
        let calls = calls.lock().unwrap();
        assert_eq!(
            calls[1],
            strings(&["repo", "add", "--path", "/r", "--json"])
        );
        assert_eq!(
            calls[2],
            strings(&[
                "agent",
                "launch",
                "--agent",
                "claude",
                "--worktree",
                "path:/r-x",
                "--surface",
                "terminal",
                "--prompt",
                "do it",
                "--model",
                "opus",
                "--focus",
                "--json"
            ])
        );
    }

    #[test]
    fn launches_the_runtime_when_down() {
        let (orca, calls) = scripted(vec![out(0, DOWN), out(0, "{}"), out(0, DOWN), out(0, UP)]);
        assert!(orca.ensure_runtime(&RecordingUi::default()));
        assert_eq!(calls.lock().unwrap()[1], strings(&["open", "--json"]));
    }

    #[test]
    fn missing_orca_reports_and_fails() {
        let (orca, _) = scripted(vec![Output {
            code: None,
            stdout: String::new(),
            stderr: "No such file".into(),
        }]);
        let ui = RecordingUi::default();
        assert!(!orca.ensure_runtime(&ui));
        assert!(ui.text().contains("Could not run orca"), "{}", ui.text());
    }

    #[test]
    fn invisible_worktree_gets_the_hint_and_no_retry_headless() {
        let bad = out(
            1,
            r#"{"ok":false,"error":{"code":"selector_not_found","message":"no worktree"}}"#,
        );
        let (orca, calls) = scripted(vec![out(0, UP), out(0, "{}"), bad]);
        let ui = RecordingUi::default();
        let launch = launch_args(Path::new("/r-x"), None, Focus::Keep);
        assert!(!orca.flow(Path::new("/r"), &launch, false, &ui));
        assert!(
            ui.text().contains("external-worktree visibility"),
            "{}",
            ui.text()
        );
        assert!(
            ui.text().contains("no worktree (selector_not_found)"),
            "{}",
            ui.text()
        );
        assert_eq!(calls.lock().unwrap().len(), 3);
    }

    #[test]
    fn invisible_worktree_retries_when_confirmed() {
        let bad = out(1, r#"{"ok":false,"error":{"code":"selector_not_found"}}"#);
        let (orca, calls) = scripted(vec![
            out(0, UP),
            out(0, "{}"),
            bad,
            out(0, r#"{"ok":true}"#),
        ]);
        let ui = RecordingUi::with_answers(vec![Answer::Yes]);
        let launch = launch_args(Path::new("/r-x"), None, Focus::Keep);
        assert!(orca.flow(Path::new("/r"), &launch, false, &ui));
        assert_eq!(calls.lock().unwrap().len(), 4);
    }

    #[test]
    fn lost_reply_prints_the_recovery_command() {
        let lost = out(
            1,
            r#"{"ok":false,"error":{"code":"agent_session_operation_unknown","message":"lost","data":{"recoveryCommand":["orca","agent","launch","--retry-launch","op 1"]}}}"#,
        );
        let (orca, _) = scripted(vec![out(0, UP), out(0, "{}"), lost]);
        let ui = RecordingUi::default();
        let launch = launch_args(Path::new("/r-x"), None, Focus::Keep);
        assert!(!orca.flow(Path::new("/r"), &launch, false, &ui));
        assert!(
            ui.text()
                .contains("run orca agent launch --retry-launch 'op 1'"),
            "{}",
            ui.text()
        );
    }

    #[test]
    fn open_switches_to_the_new_terminal() {
        let created = out(0, r#"{"ok":true,"result":{"terminal":{"handle":"t1"}}}"#);
        let (orca, calls) = scripted(vec![out(0, UP), out(0, "{}"), created]);
        let cfg = RepoConfig::default();
        assert!(orca.open(&target(&cfg), Focus::Reveal, &RecordingUi::default()));
        assert_eq!(
            calls.lock().unwrap()[3],
            strings(&["terminal", "switch", "--terminal", "t1", "--json"])
        );
    }

    #[test]
    fn stop_only_probes_and_is_silent_when_down() {
        let (orca, calls) = scripted(vec![out(0, DOWN)]);
        stop_with(Path::new("/r-x"), &orca.runner);
        assert_eq!(calls.lock().unwrap().len(), 1);
    }

    #[test]
    fn ok_false_is_a_failure() {
        assert!(!is_success(&out(0, r#"{"ok":false}"#)));
        assert!(is_success(&out(0, "not json")));
        assert!(!is_success(&out(2, "{}")));
    }
}
