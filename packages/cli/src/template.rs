//! `{{name}}` templating for `setup_commands`, `teardown_commands` and `agent_command`.

use std::collections::BTreeMap;
use std::path::Path;

pub type Vars = BTreeMap<&'static str, String>;

/// POSIX single quotes: the shell reads `value` as one literal word.
pub fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

/// Replaces `{{ name }}` with the shell-quoted value. An unknown name stays verbatim.
/// Every value is quoted because `branch` and `prompt` can come from Todoist.
pub fn expand(template: &str, vars: &Vars) -> String {
    let mut out = String::new();
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            out.push_str(&rest[start..]);
            return out;
        };
        let name = after[..end].trim();
        let is_word = !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_');
        match vars.get(name) {
            Some(v) if is_word => out.push_str(&shell_quote(v)),
            _ => out.push_str(&rest[start..start + 2 + end + 2]),
        }
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

pub fn has_prompt_placeholder(template: &str) -> bool {
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        let after = &rest[start + 2..];
        match after.find("}}") {
            Some(end) if after[..end].trim() == "prompt" => return true,
            Some(end) => rest = &after[end + 2..],
            None => return false,
        }
    }
    false
}

pub fn worktree_vars(
    branch: &str,
    repo_root: &Path,
    worktree: &Path,
    prompt: Option<&str>,
) -> Vars {
    let mut v = Vars::new();
    v.insert("branch", branch.to_string());
    v.insert("project", crate::git::basename(repo_root));
    v.insert("path", worktree.display().to_string());
    v.insert("repo_root", repo_root.display().to_string());
    if let Some(p) = prompt {
        v.insert("prompt", p.to_string());
    }
    v
}

/// The agent command line: `--permission-mode` and `--model` replace any copy already in
/// `command`, and the prompt is appended single-quoted unless the template placed it.
pub fn agent_command_line(
    command: &str,
    prompt: &str,
    mode: &str,
    model: &str,
    append_prompt: bool,
) -> String {
    let mut line = command.to_string();
    if !mode.is_empty() {
        line = format!(
            "{} --permission-mode {mode}",
            strip_flag(&line, "--permission-mode")
        );
    }
    if !model.is_empty() {
        line = format!("{} --model {model}", strip_flag(&line, "--model"));
    }
    if append_prompt {
        line = format!("{line} {}", shell_quote(prompt));
    }
    line.trim().to_string()
}

fn strip_flag(line: &str, flag: &str) -> String {
    let mut words = line.split_whitespace().peekable();
    let mut kept = Vec::new();
    while let Some(w) = words.next() {
        if w == flag {
            words.next();
        } else {
            kept.push(w);
        }
    }
    kept.join(" ")
}

/// The `--model` value inside a command line, if any.
pub fn model_in(command: &str) -> Option<String> {
    let mut words = command.split_whitespace();
    while let Some(w) = words.next() {
        if w == "--model" {
            return words.next().map(String::from);
        }
        if let Some(v) = w.strip_prefix("--model=") {
            return Some(v.to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars() -> Vars {
        worktree_vars(
            "feat/x",
            Path::new("/dev/app"),
            Path::new("/dev/app-feat-x"),
            Some("it's"),
        )
    }

    #[test]
    fn expands_and_quotes() {
        assert_eq!(
            expand("cd {{ path }} && echo {{branch}}/{{project}}", &vars()),
            "cd '/dev/app-feat-x' && echo 'feat/x'/'app'"
        );
        assert_eq!(expand("say {{prompt}}", &vars()), r"say 'it'\''s'");
    }

    #[test]
    fn unknown_or_malformed_placeholders_stay() {
        assert_eq!(
            expand("{{nope}} {{ }} {{a b}} {{open", &vars()),
            "{{nope}} {{ }} {{a b}} {{open"
        );
        assert_eq!(expand("{{Branch}}", &vars()), "{{Branch}}");
    }

    #[test]
    fn injection_is_neutralised() {
        let mut v = Vars::new();
        v.insert("branch", "x; rm -rf ~".into());
        assert_eq!(expand("echo {{branch}}", &v), "echo 'x; rm -rf ~'");
    }

    #[test]
    fn prompt_placeholder() {
        assert!(has_prompt_placeholder("claude {{ prompt }}"));
        assert!(!has_prompt_placeholder("claude {{branch}}"));
    }

    #[test]
    fn agent_line_replaces_flags_and_appends_prompt() {
        assert_eq!(
            agent_command_line(
                "claude --permission-mode plan --model opus",
                "do it",
                "auto",
                "fable",
                true
            ),
            "claude --permission-mode auto --model fable 'do it'"
        );
        assert_eq!(
            agent_command_line("claude 'p'", "p", "", "", false),
            "claude 'p'"
        );
    }

    #[test]
    fn model_in_reads_both_forms() {
        assert_eq!(model_in("claude --model opus -x").as_deref(), Some("opus"));
        assert_eq!(model_in("claude --model=fable").as_deref(), Some("fable"));
        assert_eq!(model_in("claude"), None);
    }
}
