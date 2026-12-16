//! GitHub (`gh`) and GitLab (`glab`) PR lookup, the source of the `pr-merged` and
//! `pr-closed` prune signals. Every failure is "no data", never "merged".

use std::path::Path;
use std::time::Duration;

use serde_json::Value;

use crate::exec::{self, Output};
use crate::git;

const TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Gh,
    Glab,
}

impl Tool {
    fn bin(self) -> &'static str {
        match self {
            Self::Gh => "gh",
            Self::Glab => "glab",
        }
    }
}

/// The host of an scp-like (`git@host:o/r`) or URL-style remote.
pub fn remote_host(url: &str) -> Option<String> {
    let u = url.trim();
    if u.is_empty() {
        return None;
    }
    if let Some((_, rest)) = u.split_once("://") {
        let auth = rest.split('/').next()?;
        let host = auth.rsplit_once('@').map_or(auth, |(_, h)| h);
        return Some(host.split(':').next()?.to_lowercase());
    }
    let (before, after) = u.split_once(':')?;
    if after.starts_with("//") || before.contains('/') {
        return None;
    }
    let host = before.rsplit_once('@').map_or(before, |(_, h)| h);
    Some(host.to_lowercase())
}

/// `github.*` and `*.github.com` use `gh`. Anything else is GitLab (self-hosted included).
pub fn tool_for(host: &str) -> Tool {
    if host.starts_with("github.") || host.ends_with(".github.com") {
        Tool::Gh
    } else {
        Tool::Glab
    }
}

pub fn query_args(tool: Tool, branch: &str, base: &str) -> Vec<String> {
    let a: &[&str] = match tool {
        Tool::Gh => &[
            "pr",
            "list",
            "--head",
            branch,
            "--base",
            base,
            "--state",
            "all",
            "--json",
            "number,title,url,state,mergedAt,closedAt",
        ],
        Tool::Glab => &[
            "mr",
            "list",
            "--all",
            "--source-branch",
            branch,
            "--target-branch",
            base,
            "-F",
            "json",
        ],
    };
    a.iter().map(|s| (*s).to_string()).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrState {
    Open,
    Closed,
    Merged,
}

impl PrState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closed => "closed",
            Self::Merged => "merged",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequest {
    pub number: u64,
    pub title: String,
    pub url: String,
    pub state: PrState,
    /// When it merged or closed (ISO 8601).
    pub ended_at: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PullRequests {
    /// A merged PR and none open. A reused branch with a fresh open PR is in review.
    pub merged: bool,
    /// A closed PR and none open.
    pub closed: bool,
    /// Newest first, as both CLIs list them.
    pub latest: Option<PullRequest>,
    pub merged_pr: Option<PullRequest>,
}

/// gh says `MERGED`, glab says `merged`. gh models merged as a kind of closed, so a
/// `MERGED` is never closed. An unknown state (glab `locked`) reads as open, which only vetoes.
pub fn parse_pull_requests(stdout: &str) -> Option<PullRequests> {
    let Value::Array(items) = serde_json::from_str(stdout).ok()? else {
        return None;
    };
    let s = |x: &Value, k: &str| x.get(k).and_then(Value::as_str).map(String::from);
    let prs: Vec<PullRequest> = items
        .iter()
        .map(|x| {
            let raw = s(x, "state").unwrap_or_default().to_uppercase();
            let state = match raw.as_str() {
                "MERGED" => PrState::Merged,
                "CLOSED" => PrState::Closed,
                _ => PrState::Open,
            };
            PullRequest {
                number: x
                    .get("number")
                    .or_else(|| x.get("iid"))
                    .and_then(Value::as_u64)
                    .unwrap_or_default(),
                title: s(x, "title").unwrap_or_default(),
                url: s(x, "url").or_else(|| s(x, "web_url")).unwrap_or_default(),
                state,
                ended_at: ["mergedAt", "merged_at", "closedAt", "closed_at"]
                    .iter()
                    .find_map(|k| s(x, k).filter(|v| !v.is_empty())),
            }
        })
        .collect();
    let open = prs.iter().any(|p| p.state == PrState::Open);
    let has = |st| prs.iter().any(|p| p.state == st);
    Some(PullRequests {
        merged: !open && has(PrState::Merged),
        closed: !open && has(PrState::Closed),
        merged_pr: prs.iter().find(|p| p.state == PrState::Merged).cloned(),
        latest: prs.into_iter().next(),
    })
}

pub type Runner = dyn Fn(Tool, &[String], &Path) -> Output + Send + Sync;

pub fn default_runner(tool: Tool, args: &[String], cwd: &Path) -> Output {
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    exec::run(tool.bin(), &a, Some(cwd), Some(TIMEOUT))
}

fn tool_of(repo_root: &Path, remote: &str) -> Option<Tool> {
    let url = git::remote_url(repo_root, remote).ok()?;
    Some(tool_for(&remote_host(&url)?))
}

/// One all-states query for `branch` targeting `base` (the local name, `main`). A
/// half-answer can never read as "no open PR". `None` on any failure.
pub fn fetch_pull_requests(
    repo_root: &Path,
    branch: &str,
    base: &str,
    remote: &str,
    run: &Runner,
) -> Option<PullRequests> {
    let tool = tool_of(repo_root, remote)?;
    let out = run(tool, &query_args(tool, branch, base), repo_root);
    if !out.success() {
        return None;
    }
    parse_pull_requests(&out.stdout)
}

/// The open PR's number, only to explain why `wt prune <branch>` does not flag a branch.
pub fn find_open_pull_request(
    repo_root: &Path,
    branch: &str,
    base: &str,
    remote: &str,
) -> Option<u64> {
    let tool = tool_of(repo_root, remote)?;
    let args: Vec<String> = match tool {
        Tool::Gh => [
            "pr", "list", "--head", branch, "--base", base, "--state", "open", "--json", "number",
        ]
        .iter()
        .map(|s| (*s).to_string())
        .collect(),
        Tool::Glab => [
            "mr",
            "list",
            "--source-branch",
            branch,
            "--target-branch",
            base,
            "-F",
            "json",
        ]
        .iter()
        .map(|s| (*s).to_string())
        .collect(),
    };
    let out = default_runner(tool, &args, repo_root);
    let v: Value = serde_json::from_str(&out.stdout).ok()?;
    let first = v.as_array()?.first()?;
    first.get("number").or_else(|| first.get("iid"))?.as_u64()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts() {
        assert_eq!(
            remote_host("git@github.com:o/r.git").as_deref(),
            Some("github.com")
        );
        assert_eq!(
            remote_host("https://user@GitLab.example.com:8443/o/r").as_deref(),
            Some("gitlab.example.com")
        );
        assert_eq!(
            remote_host("ssh://git@github.com/o/r").as_deref(),
            Some("github.com")
        );
        assert_eq!(remote_host("/local/path"), None);
        assert_eq!(remote_host(""), None);
        assert_eq!(tool_for("github.com"), Tool::Gh);
        assert_eq!(tool_for("acme.github.com"), Tool::Gh);
        assert_eq!(tool_for("gitlab.example.com"), Tool::Glab);
    }

    #[test]
    fn merged_without_open() {
        let p = parse_pull_requests(
            r#"[{"number":3,"title":"t","url":"u","state":"MERGED","mergedAt":"2026-01-01T00:00:00Z"}]"#,
        )
        .unwrap();
        assert!(p.merged && !p.closed);
        assert_eq!(p.merged_pr.unwrap().number, 3);
        assert_eq!(
            p.latest.unwrap().ended_at.as_deref(),
            Some("2026-01-01T00:00:00Z")
        );
    }

    #[test]
    fn open_pr_vetoes_merged_and_closed() {
        let p =
            parse_pull_requests(r#"[{"number":4,"state":"OPEN"},{"number":3,"state":"MERGED"}]"#)
                .unwrap();
        assert!(!p.merged && !p.closed);
        let p = parse_pull_requests(r#"[{"iid":4,"state":"opened"},{"iid":3,"state":"closed"}]"#)
            .unwrap();
        assert!(!p.closed);
        let p = parse_pull_requests(r#"[{"iid":4,"state":"locked"},{"iid":3,"state":"merged"}]"#)
            .unwrap();
        assert!(!p.merged);
    }

    #[test]
    fn glab_fields() {
        let p = parse_pull_requests(
            r#"[{"iid":9,"title":"x","web_url":"w","state":"closed","closed_at":"c"}]"#,
        )
        .unwrap();
        assert!(p.closed);
        let l = p.latest.unwrap();
        assert_eq!(
            (l.number, l.url.as_str(), l.ended_at.as_deref()),
            (9, "w", Some("c"))
        );
    }

    #[test]
    fn garbage_is_none() {
        assert_eq!(parse_pull_requests("nope"), None);
        assert_eq!(parse_pull_requests("{}"), None);
        assert_eq!(parse_pull_requests("[]"), Some(PullRequests::default()));
    }
}
