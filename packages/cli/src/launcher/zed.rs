//! Zed has no CLI to start a task, so wt writes a temporary `.zed/tasks.json` task,
//! binds a global keymap chord to it, opens Zed and presses the chord with osascript.
//! macOS only. The task runs with `shell: "system"`, which does not quote `args`, so the
//! whole command line (prompt included) lives in `command`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use jsonc_parser::ParseOptions;
use jsonc_parser::cst::{CstInputValue, CstRootNode};
use serde_json::{Value, json};

use super::editor::open_with;
use super::{AgentRequest, Focus, Launcher, Target};
use crate::exec::{self, Output};
use crate::template;
use crate::ui::{Answer, Ui};

pub const TASK_LABEL: &str = "wt: agent";
const ACCESSIBILITY_URL: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility";
const OSASCRIPT_TIMEOUT: Duration = Duration::from_secs(30);
/// Zed must read the task before it is removed, even on a cold start.
const CLEANUP_DELAY: Duration = Duration::from_secs(20);

pub type ScriptRunner = Box<dyn Fn(&str) -> Output + Send + Sync>;

pub struct Zed {
    pub keymap_path: PathBuf,
    pub run_script: ScriptRunner,
    pub cleanup_delay: Duration,
}

impl Default for Zed {
    fn default() -> Self {
        Self {
            keymap_path: std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_default()
                .join(".config/zed/keymap.json"),
            run_script: Box::new(default_runner),
            cleanup_delay: CLEANUP_DELAY,
        }
    }
}

pub fn build_task(command_line: &str) -> Value {
    json!({
        "label": TASK_LABEL,
        "command": command_line,
        "cwd": "$ZED_WORKTREE_ROOT",
        "use_new_terminal": true,
        "allow_concurrent_runs": false,
        "reveal": "always",
        "reveal_target": "dock",
        "shell": "system",
    })
}

pub fn keymap_binding(chord: &str) -> Value {
    json!({
        "context": "Workspace",
        "bindings": { chord: ["task::Spawn", { "task_name": TASK_LABEL }] },
    })
}

fn to_input(v: &Value) -> CstInputValue {
    match v {
        Value::Null => CstInputValue::Null,
        Value::Bool(b) => CstInputValue::Bool(*b),
        Value::Number(n) => CstInputValue::Number(n.to_string()),
        Value::String(s) => CstInputValue::String(s.clone()),
        Value::Array(a) => CstInputValue::Array(a.iter().map(to_input).collect()),
        Value::Object(o) => {
            CstInputValue::Object(o.iter().map(|(k, v)| (k.clone(), to_input(v))).collect())
        }
    }
}

fn parse_array(text: &str) -> Option<Vec<Value>> {
    match jsonc_parser::parse_to_serde_value::<Value>(text, &ParseOptions::default()) {
        Ok(Value::Array(a)) => Some(a),
        _ => None,
    }
}

/// Our entry inserted (or replaced) in a JSONC array, keeping the file's comments.
fn upsert_in_jsonc(text: &str, index: Option<usize>, value: &Value) -> Option<String> {
    let root = CstRootNode::parse(text, &ParseOptions::default()).ok()?;
    let arr = root.array_value()?;
    if let Some(i) = index {
        arr.elements().get(i)?.clone().remove();
        arr.insert(i, to_input(value));
    } else {
        arr.append(to_input(value));
    }
    Some(with_newline(root.to_string()))
}

fn remove_in_jsonc(text: &str, index: usize) -> Option<String> {
    let root = CstRootNode::parse(text, &ParseOptions::default()).ok()?;
    root.array_value()?.elements().get(index)?.clone().remove();
    Some(with_newline(root.to_string()))
}

fn with_newline(s: String) -> String {
    if s.ends_with('\n') { s } else { s + "\n" }
}

fn label_index(entries: &[Value]) -> Option<usize> {
    entries
        .iter()
        .position(|t| t.get("label").and_then(Value::as_str) == Some(TASK_LABEL))
}

/// What `write_task` created, so cleanup leaves the tree as it found it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Created {
    pub dir: bool,
    pub file: bool,
}

pub fn write_task(worktree: &Path, task: &Value, ui: &dyn Ui) -> Created {
    let dir = worktree.join(".zed");
    let file = dir.join("tasks.json");
    let created = Created {
        dir: !dir.exists(),
        file: !file.exists(),
    };
    let _ = std::fs::create_dir_all(&dir);
    if created.file {
        let _ = std::fs::write(&file, format!("{:#}\n", json!([task])));
        return created;
    }
    let text = std::fs::read_to_string(&file).unwrap_or_default();
    let updated =
        parse_array(&text).and_then(|tasks| upsert_in_jsonc(&text, label_index(&tasks), task));
    match updated {
        Some(t) => {
            let _ = std::fs::write(&file, t);
        }
        None => ui.warn(&format!(
            "⚠ Could not parse {}; not modifying it. The agent task was not added.",
            file.display()
        )),
    }
    created
}

pub fn cleanup_task(worktree: &Path, created: Created) {
    let dir = worktree.join(".zed");
    let file = dir.join("tasks.json");
    if let Ok(text) = std::fs::read_to_string(&file)
        && let Some(tasks) = parse_array(&text)
        && let Some(i) = label_index(&tasks)
    {
        if created.file && tasks.len() == 1 {
            let _ = std::fs::remove_file(&file);
        } else if let Some(t) = remove_in_jsonc(&text, i) {
            let _ = std::fs::write(&file, t);
        }
    }
    if created.dir && std::fs::read_dir(&dir).is_ok_and(|mut d| d.next().is_none()) {
        let _ = std::fs::remove_dir(&dir);
    }
}

/// Adds our chord binding once. Appended last, so it wins over an existing binding.
pub fn ensure_keymap(path: &Path, chord: &str, ui: &dyn Ui) -> bool {
    let binding = keymap_binding(chord);
    let Ok(text) = std::fs::read_to_string(path) else {
        if let Some(d) = path.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        return std::fs::write(path, format!("{:#}\n", json!([binding]))).is_ok();
    };
    let Some(entries) = parse_array(&text) else {
        ui.warn(&format!(
            "⚠ Could not parse {}; not modifying it. Add this binding manually:\n{binding:#}",
            path.display()
        ));
        return false;
    };
    let ours = &binding["bindings"][chord];
    let bound = |e: &Value| e.get("bindings").and_then(|b| b.get(chord)).cloned();
    if entries.iter().any(|e| {
        e.get("context").and_then(Value::as_str) == Some("Workspace")
            && bound(e).as_ref() == Some(ours)
    }) {
        return true;
    }
    if entries.iter().any(|e| bound(e).is_some_and(|b| &b != ours)) {
        ui.warn(&format!(
            "Note: \"{chord}\" is already bound in {}; wt's agent binding will take precedence.",
            path.display()
        ));
    }
    upsert_in_jsonc(&text, None, &binding).is_some_and(|t| std::fs::write(path, t).is_ok())
}

const MODIFIERS: &[(&str, &str)] = &[
    ("ctrl", "control down"),
    ("control", "control down"),
    ("shift", "shift down"),
    ("cmd", "command down"),
    ("command", "command down"),
    ("super", "command down"),
    ("alt", "option down"),
    ("opt", "option down"),
    ("option", "option down"),
];

/// `AppleScript` key codes for the keys `keystroke` cannot type.
const KEY_CODES: &[(&str, u8)] = &[
    ("space", 49),
    ("tab", 48),
    ("return", 36),
    ("enter", 36),
    ("escape", 53),
    ("esc", 53),
    ("delete", 51),
    ("backspace", 51),
    ("forwarddelete", 117),
    ("up", 126),
    ("down", 125),
    ("left", 123),
    ("right", 124),
    ("home", 115),
    ("end", 119),
    ("pageup", 116),
    ("pagedown", 121),
    ("f1", 122),
    ("f2", 120),
    ("f3", 99),
    ("f4", 118),
    ("f5", 96),
    ("f6", 97),
    ("f7", 98),
    ("f8", 100),
    ("f9", 101),
    ("f10", 109),
    ("f11", 103),
    ("f12", 111),
];

pub fn osascript(chord: &str, load_delay: f64, activate_delay: f64) -> Result<String, String> {
    let parts: Vec<String> = chord
        .split('-')
        .map(|p| p.trim().to_lowercase())
        .filter(|p| !p.is_empty())
        .collect();
    let Some((key, mods)) = parts.split_last() else {
        return Err(format!("Invalid chord: \"{chord}\""));
    };
    let mods = mods
        .iter()
        .map(|m| {
            MODIFIERS
                .iter()
                .find(|(k, _)| k == m)
                .map(|(_, v)| *v)
                .ok_or_else(|| format!("Unknown modifier \"{m}\" in chord \"{chord}\""))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let press = if key.chars().count() == 1 {
        format!(
            "keystroke \"{}\"",
            key.replace('\\', "\\\\").replace('"', "\\\"")
        )
    } else {
        let code = KEY_CODES.iter().find(|(k, _)| k == key).map(|(_, c)| *c).ok_or_else(|| {
            format!(
                "Unsupported key \"{key}\" in chord \"{chord}\". Use a single character or one of: {}.",
                KEY_CODES.iter().map(|(k, _)| *k).collect::<Vec<_>>().join(", ")
            )
        })?;
        format!("key code {code}")
    };
    let using = if mods.is_empty() {
        String::new()
    } else {
        format!(" using {{{}}}", mods.join(", "))
    };
    Ok(format!(
        "delay {load_delay}\ntell application \"Zed\" to activate\ndelay {activate_delay}\ntell application \"System Events\" to {press}{using}"
    ))
}

pub fn is_accessibility_error(stderr: &str) -> bool {
    let s = stderr.to_lowercase();
    s.contains("1002")
        || s.contains("-1719")
        || s.contains("not allowed to send keystrokes")
        || s.contains("not allowed assistive access")
}

/// Over SSH the process lives outside the GUI session, so osascript cannot reach the
/// window server. The keystroke then runs through a helper Launch Services starts.
fn is_headless_session() -> bool {
    ["SSH_CONNECTION", "SSH_TTY", "SSH_CLIENT"]
        .iter()
        .any(|k| std::env::var_os(k).is_some())
}

fn default_runner(script: &str) -> Output {
    if is_headless_session() {
        run_via_gui_helper(script)
    } else {
        exec::run("osascript", &["-e", script], None, Some(OSASCRIPT_TIMEOUT))
    }
}

fn run_via_gui_helper(script: &str) -> Output {
    let fail = |e: String| Output {
        code: None,
        stdout: String::new(),
        stderr: e,
    };
    let Ok(dir) = tempfile::Builder::new().prefix("wt-agent-").tempdir() else {
        return fail("could not create a temp dir".into());
    };
    let script_path = dir.path().join("chord.applescript");
    let helper = dir.path().join("run.command");
    let result = dir.path().join("result");
    let q = |p: &Path| template::shell_quote(&p.display().to_string());
    let tmp = result.with_extension("tmp");
    let body = format!(
        "#!/bin/sh\nout=$(osascript {} 2>&1)\ncode=$?\nprintf '%s\\n%s' \"$code\" \"$out\" > {} && mv {} {}\nosascript -e 'tell application \"Terminal\" to close front window' >/dev/null 2>&1 &\n",
        q(&script_path),
        q(&tmp),
        q(&tmp),
        q(&result)
    );
    if std::fs::write(&script_path, script).is_err() || std::fs::write(&helper, body).is_err() {
        return fail("could not write the helper".into());
    }
    let _ = exec::run("chmod", &["755", &helper.display().to_string()], None, None);
    let _ = exec::run(
        "open",
        &["-a", "Terminal", &helper.display().to_string()],
        None,
        None,
    );
    let deadline = std::time::Instant::now() + OSASCRIPT_TIMEOUT;
    while std::time::Instant::now() < deadline {
        if let Ok(c) = std::fs::read_to_string(&result) {
            let (code, err) = c.split_once('\n').unwrap_or((&c, ""));
            return Output {
                code: code.trim().parse().ok(),
                stdout: String::new(),
                stderr: err.to_string(),
            };
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    fail(
        "Timed out waiting for the keystroke — is a user logged into the Mac's graphical session?"
            .into(),
    )
}

enum Trigger {
    Ok,
    Accessibility,
    Unsupported,
    Error(String),
}

impl Zed {
    fn trigger(&self, chord: &str, load_delay: f64, activate_delay: f64) -> Trigger {
        if !cfg!(target_os = "macos") {
            return Trigger::Unsupported;
        }
        let script = match osascript(chord, load_delay, activate_delay) {
            Ok(s) => s,
            Err(e) => return Trigger::Error(e),
        };
        let o = (self.run_script)(&script);
        if o.success() {
            Trigger::Ok
        } else if is_accessibility_error(&o.stderr) {
            Trigger::Accessibility
        } else {
            Trigger::Error(if o.stderr.trim().is_empty() {
                format!("osascript exited with code {:?}", o.code)
            } else {
                o.stderr.trim().to_string()
            })
        }
    }
}

impl Launcher for Zed {
    fn open(&self, t: &Target, _: Focus, ui: &dyn Ui) -> bool {
        open_with(&t.config.ide, &t.config.ide_open_args, t.worktree, ui)
    }

    fn start_agent(&self, t: &Target, req: &AgentRequest, focus: Focus, ui: &dyn Ui) -> bool {
        let c = t.config;
        if c.agent_command.trim().is_empty() {
            ui.error("No agent_command configured. Set it with `wt config`.");
            self.open(t, focus, ui);
            return false;
        }
        let append = !template::has_prompt_placeholder(&c.agent_command);
        let vars = template::worktree_vars(t.branch, t.repo_root, t.worktree, Some(req.prompt));
        let command = template::expand(&c.agent_command, &vars);
        let line = template::agent_command_line(&command, req.prompt, req.mode, req.model, append);
        let created = write_task(t.worktree, &build_task(&line), ui);
        let keymap_ok = ensure_keymap(&self.keymap_path, &c.agent_trigger_chord, ui);
        if !self.open(t, focus, ui) {
            ui.error("✗ Could not open Zed.");
            cleanup_task(t.worktree, created);
            return false;
        }
        let chord = &c.agent_trigger_chord;
        if !keymap_ok {
            ui.warn(&format!(
                "⚠ Could not install the Zed keybinding (see above). In Zed, press {chord} to start the agent manually."
            ));
            return false;
        }
        ui.dim("Starting agent in Zed…");
        let mut result = self.trigger(chord, 3.0, 0.8);
        while matches!(result, Trigger::Accessibility) && ui.interactive() {
            ui.warn("⚠ macOS Accessibility permission is required to send the keystroke that starts the agent.");
            let _ = exec::run(
                "open",
                &[ACCESSIBILITY_URL],
                None,
                Some(Duration::from_secs(5)),
            );
            let grantee = if is_headless_session() {
                "Terminal"
            } else {
                "the app running wt"
            };
            let msg = format!(
                "Grant Accessibility to {grantee} in the panel that opened, then confirm to retry. \
                 (If that app was already running, you may need to quit and reopen it.)"
            );
            if ui.confirm(&msg, true) != Answer::Yes {
                break;
            }
            result = self.trigger(chord, 0.0, 0.5);
        }
        match result {
            Trigger::Ok => {
                ui.ok("✓ Agent started");
                std::thread::sleep(self.cleanup_delay);
                cleanup_task(t.worktree, created);
                true
            }
            Trigger::Unsupported => {
                ui.warn(&format!(
                    "⚠ Agent auto-start is only supported on macOS. The worktree and Zed are open; press {chord} in Zed to start the agent."
                ));
                false
            }
            Trigger::Accessibility => {
                ui.warn(&format!(
                    "⚠ Agent not started (Accessibility not granted). In Zed, press {chord} to start it manually."
                ));
                false
            }
            Trigger::Error(m) => {
                ui.warn(&format!(
                    "⚠ Could not auto-start the agent: {m}. In Zed, press {chord} to start it manually. \
                     (Over SSH, this needs the same user logged into the Mac's graphical session.)"
                ));
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::RecordingUi;

    #[test]
    fn osascript_for_letter_and_named_keys() {
        let s = osascript("ctrl-shift-cmd-c", 3.0, 0.8).unwrap();
        assert!(
            s.ends_with("keystroke \"c\" using {control down, shift down, command down}"),
            "{s}"
        );
        assert!(
            osascript("cmd-f5", 0.0, 0.5)
                .unwrap()
                .contains("key code 96 using {command down}")
        );
        assert!(osascript("hyper-c", 0.0, 0.0).is_err());
        assert!(osascript("cmd-nope", 0.0, 0.0).is_err());
    }

    #[test]
    fn accessibility_signatures() {
        assert!(is_accessibility_error(
            "execution error: not allowed to send keystrokes. (1002)"
        ));
        assert!(is_accessibility_error("(-1719)"));
        assert!(!is_accessibility_error("some other error"));
    }

    #[test]
    fn task_write_and_cleanup_leave_the_tree_as_found() {
        let dir = tempfile::tempdir().unwrap();
        let ui = RecordingUi::default();
        let created = write_task(dir.path(), &build_task("claude 'hi'"), &ui);
        assert_eq!(
            created,
            Created {
                dir: true,
                file: true
            }
        );
        let text = std::fs::read_to_string(dir.path().join(".zed/tasks.json")).unwrap();
        assert!(text.contains("claude 'hi'"));
        cleanup_task(dir.path(), created);
        assert!(!dir.path().join(".zed").exists());
    }

    #[test]
    fn task_upsert_keeps_comments_and_other_tasks() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".zed")).unwrap();
        let file = dir.path().join(".zed/tasks.json");
        std::fs::write(
            &file,
            "// mine\n[\n  { \"label\": \"build\", \"command\": \"make\" }, // keep\n]\n",
        )
        .unwrap();
        let ui = RecordingUi::default();
        let created = write_task(dir.path(), &build_task("claude"), &ui);
        write_task(dir.path(), &build_task("claude again"), &ui);
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(
            text.contains("// mine") && text.contains("// keep"),
            "{text}"
        );
        assert_eq!(text.matches(TASK_LABEL).count(), 1, "{text}");
        assert!(text.contains("claude again"));
        cleanup_task(dir.path(), created);
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(
            !text.contains(TASK_LABEL) && text.contains("build") && text.contains("// mine"),
            "{text}"
        );
    }

    #[test]
    fn keymap_is_added_once_and_keeps_comments() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("keymap.json");
        std::fs::write(
            &path,
            "// keys\n[\n  { \"bindings\": { \"ctrl-shift-cmd-c\": \"editor::Copy\" } }\n]\n",
        )
        .unwrap();
        let ui = RecordingUi::default();
        assert!(ensure_keymap(&path, "ctrl-shift-cmd-c", &ui));
        assert!(ui.text().contains("already bound"), "{}", ui.text());
        assert!(ensure_keymap(&path, "ctrl-shift-cmd-c", &ui));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("// keys"), "{text}");
        assert_eq!(text.matches("task::Spawn").count(), 1, "{text}");
    }

    #[test]
    fn unparseable_keymap_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("keymap.json");
        std::fs::write(&path, "{ not an array").unwrap();
        assert!(!ensure_keymap(&path, "cmd-k", &RecordingUi::default()));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ not an array");
    }
}
