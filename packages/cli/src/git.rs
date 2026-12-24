//! Every `git` call goes through here. Prune signals each answer one narrow question
//! and fail closed: an error never reads as "merged" or "clean".

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::exec;

#[derive(Debug, thiserror::Error)]
#[error("git {args} failed{}: {stderr}", code.map(|c| format!(" ({c})")).unwrap_or_default())]
pub struct GitError {
    pub args: String,
    pub code: Option<i32>,
    pub stderr: String,
}

pub type Result<T> = std::result::Result<T, GitError>;

const FETCH_TIMEOUT: Duration = Duration::from_secs(30);

fn git_t(cwd: &Path, args: &[&str], timeout: Option<Duration>) -> Result<String> {
    let o = exec::run("git", args, Some(cwd), timeout);
    if o.success() {
        Ok(o.stdout)
    } else {
        Err(GitError {
            args: args.join(" "),
            code: o.code,
            stderr: o.stderr.trim().to_string(),
        })
    }
}

fn git(cwd: &Path, args: &[&str]) -> Result<String> {
    git_t(cwd, args, None)
}

const LOCK_RETRIES: u32 = 6;

/// Another git process holds a lock file, or moved a ref under this one.
fn is_lock_error(stderr: &str) -> bool {
    stderr.contains(".lock': File exists") || stderr.contains("cannot lock ref")
}

/// A command that writes the shared refs or the main index of a repo. One runs at a time
/// per repo in this process, and it retries when another process holds the lock.
fn git_write(repo_root: &Path, args: &[&str], timeout: Option<Duration>) -> Result<String> {
    static LOCKS: Mutex<BTreeMap<PathBuf, Arc<Mutex<()>>>> = Mutex::new(BTreeMap::new());
    let lock = Arc::clone(
        LOCKS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(real(repo_root))
            .or_default(),
    );
    let _held = lock.lock().unwrap_or_else(PoisonError::into_inner);
    let mut tries = 0;
    loop {
        match git_t(repo_root, args, timeout) {
            Err(e) if tries < LOCK_RETRIES && is_lock_error(&e.stderr) => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(100) * tries);
            }
            r => return r,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worktree {
    pub path: PathBuf,
    /// `None` for a detached HEAD.
    pub branch: Option<String>,
    pub is_main: bool,
    /// Its directory is gone, git still lists it until `git worktree prune`.
    pub prunable: bool,
    pub repo_root: PathBuf,
}

impl Worktree {
    pub fn branch_name(&self) -> &str {
        self.branch.as_deref().unwrap_or("(detached)")
    }

    /// `<repo dir>/<branch>`, unambiguous across repos that share a branch name.
    pub fn display_name(&self) -> String {
        format!("{}/{}", basename(&self.repo_root), self.branch_name())
    }

    pub fn contains(&self, dir: &Path) -> bool {
        dir.starts_with(&self.path)
    }
}

pub fn basename(p: &Path) -> String {
    p.file_name().map_or_else(
        || p.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

fn real(p: &Path) -> PathBuf {
    p.canonicalize().unwrap_or_else(|_| p.to_path_buf())
}

/// The main worktree of the repo that holds `dir`.
pub fn repo_root(dir: &Path) -> Result<PathBuf> {
    let out = git(&real(dir), &["worktree", "list", "--porcelain", "-z"])?;
    let first = out
        .split('\0')
        .next()
        .and_then(|l| l.strip_prefix("worktree "))
        .ok_or_else(|| GitError {
            args: "worktree list".into(),
            code: None,
            stderr: "not a git repository".into(),
        })?;
    Ok(real(Path::new(first)))
}

pub fn list_worktrees(repo_root: &Path) -> Result<Vec<Worktree>> {
    let root = real(repo_root);
    let out = git(&root, &["worktree", "list", "--porcelain", "-z"])?;
    Ok(parse_worktree_list(&out, &root))
}

/// Parses `git worktree list --porcelain -z`: fields end in NUL, entries in an empty field.
pub fn parse_worktree_list(out: &str, repo_root: &Path) -> Vec<Worktree> {
    let mut list = Vec::new();
    let mut current: Option<Worktree> = None;
    for field in out.split('\0') {
        if field.is_empty() {
            list.extend(current.take());
            continue;
        }
        if let Some(p) = field.strip_prefix("worktree ") {
            list.extend(current.take());
            current = Some(Worktree {
                path: PathBuf::from(p),
                branch: None,
                is_main: list.is_empty(),
                prunable: false,
                repo_root: repo_root.to_path_buf(),
            });
        } else if let Some(wt) = current.as_mut() {
            if let Some(b) = field.strip_prefix("branch ") {
                wt.branch = Some(b.strip_prefix("refs/heads/").unwrap_or(b).to_string());
            } else if field == "prunable" || field.starts_with("prunable ") {
                wt.prunable = true;
            }
        }
    }
    list.extend(current);
    list
}

/// The local name of the repo's default branch: what `<remote>/HEAD` points at, else the
/// configured base branch when it exists.
pub fn default_branch(repo_root: &Path, base: &str) -> Option<String> {
    let (remote, base_local) = split_base_ref(base);
    let head = format!("refs/remotes/{remote}/HEAD");
    if let Ok(o) = git(repo_root, &["symbolic-ref", "--quiet", &head])
        && let Some(b) = o.trim().strip_prefix(&format!("refs/remotes/{remote}/"))
    {
        return Some(b.to_string());
    }
    [
        format!("refs/remotes/{remote}/{base_local}"),
        format!("refs/heads/{base_local}"),
    ]
    .iter()
    .any(|r| git(repo_root, &["rev-parse", "--verify", "--quiet", r]).is_ok())
    .then(|| base_local.to_string())
}

pub fn last_commit_subject(worktree: &Path) -> String {
    git(worktree, &["log", "-1", "--format=%s"])
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

pub fn add_worktree(repo_root: &Path, path: &Path, branch: &str, base: Option<&str>) -> Result<()> {
    let p = path.to_string_lossy();
    match base {
        Some(b) => git(repo_root, &["worktree", "add", "-b", branch, &p, b]),
        None => git(repo_root, &["worktree", "add", &p, branch]),
    }
    .map(drop)
}

/// Git unregistered the worktree and its directory is gone. An unreadable list says no.
fn is_gone(repo_root: &Path, path: &Path) -> bool {
    !path.exists()
        && list_worktrees(repo_root).is_ok_and(|l| l.iter().all(|w| w.path.as_path() != path))
}

/// Refuses the main worktree. With `force`, a removal git still refuses deletes the
/// directory and runs `git worktree prune`.
pub fn remove_worktree(repo_root: &Path, path: &Path, force: bool) -> Result<()> {
    if real(path) == real(repo_root) {
        return Err(GitError {
            args: "worktree remove".into(),
            code: None,
            stderr: "refusing to remove the main worktree".into(),
        });
    }
    let p = path.to_string_lossy();
    let mut args = vec!["worktree", "remove"];
    if force {
        args.extend(["--force", "--force"]);
    }
    args.push(&p);
    match git(repo_root, &args) {
        Ok(_) => Ok(()),
        // `git worktree prune` for a neighbour can unregister this one half way.
        Err(_) if is_gone(repo_root, path) => Ok(()),
        Err(e) if !force => Err(e),
        Err(_) => {
            if path.exists() {
                let _ = std::fs::remove_dir_all(path);
                if path.exists() {
                    std::thread::sleep(Duration::from_millis(200));
                    let _ = std::fs::remove_dir_all(path);
                }
            }
            git_write(repo_root, &["worktree", "prune"], None).map(drop)
        }
    }
}

/// `git status --short` lines, empty on error. Display only: never use it to decide
/// a delete, since an error reads as clean.
pub fn dirty_file_lines(worktree: &Path) -> Vec<String> {
    git(worktree, &["status", "--short"])
        .map(|o| {
            o.lines()
                .filter(|l| !l.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

/// Entries in `git status --porcelain` (untracked files count). `None` on error.
pub fn count_dirty_files(worktree: &Path) -> Option<usize> {
    git(worktree, &["status", "--porcelain"])
        .ok()
        .map(|o| o.lines().filter(|l| !l.trim().is_empty()).count())
}

pub fn is_clean(worktree: &Path) -> bool {
    count_dirty_files(worktree) == Some(0)
}

/// Local branch, or a branch on `origin`.
pub fn branch_exists(repo_root: &Path, branch: &str) -> bool {
    if git(repo_root, &["branch", "--list", branch]).is_ok_and(|o| !o.trim().is_empty()) {
        return true;
    }
    git_t(
        repo_root,
        &["ls-remote", "--heads", "origin", branch],
        Some(Duration::from_secs(8)),
    )
    .is_ok_and(|o| !o.trim().is_empty())
}

/// `origin/feature/x` → (`origin`, `feature/x`). A value with no slash defaults to `origin`.
pub fn split_base_ref(base: &str) -> (&str, &str) {
    base.split_once('/').unwrap_or(("origin", base))
}

/// The branch was pushed. A plain `git fetch` honours `fetch.prune`, so with pruning
/// fetches and forge auto-delete-on-merge this fails closed and prune under-reports.
pub fn has_remote_tracking_ref(repo_root: &Path, remote: &str, branch: &str) -> bool {
    git(
        repo_root,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/remotes/{remote}/{branch}"),
        ],
    )
    .is_ok()
}

fn cherry(repo_root: &Path, branch: &str, base: &str) -> Result<Vec<String>> {
    Ok(git(repo_root, &["cherry", base, branch])?
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(String::from)
        .collect())
}

/// Every commit of the branch is in base as an equivalent patch (squash or rebase
/// merge). A branch with no commits of its own is not merged by this signal.
pub fn is_branch_merged(repo_root: &Path, branch: &str, base: &str) -> bool {
    cherry(repo_root, branch, base)
        .is_ok_and(|l| !l.is_empty() && l.iter().all(|c| c.starts_with('-')))
}

pub fn count_unique_commits(repo_root: &Path, branch: &str, base: &str) -> Option<usize> {
    cherry(repo_root, branch, base)
        .ok()
        .map(|l| l.iter().filter(|c| c.starts_with('+')).count())
}

/// No commit base lacks, and the tip is an ancestor of base. True for a fast-forward
/// merge and for a fresh branch alike, so it is not a merge signal on its own.
pub fn has_no_unique_commits(repo_root: &Path, branch: &str, base: &str) -> bool {
    cherry(repo_root, branch, base).is_ok_and(|l| l.is_empty())
        && git(repo_root, &["merge-base", "--is-ancestor", branch, base]).is_ok()
}

pub fn count_commits_ahead(repo_root: &Path, branch: &str, base: &str) -> Option<usize> {
    git(
        repo_root,
        &["rev-list", "--count", &format!("{base}..{branch}")],
    )
    .ok()
    .and_then(|o| o.trim().parse().ok())
}

/// `3 days ago`.
pub fn last_commit_age(repo_root: &Path, branch: &str) -> Option<String> {
    git(repo_root, &["log", "-1", "--format=%cr", branch])
        .ok()
        .map(|o| o.trim().to_string())
}

pub fn set_upstream(worktree: &Path, branch: &str, remote: &str) {
    let _ = git(
        worktree,
        &[
            "branch",
            "--set-upstream-to",
            &format!("{remote}/{branch}"),
            branch,
        ],
    );
}

pub fn fetch(repo_root: &Path, remote: &str) -> Result<()> {
    git_write(repo_root, &["fetch", remote], Some(FETCH_TIMEOUT)).map(drop)
}

pub fn pull_ff_only(worktree: &Path) -> Result<()> {
    git_write(worktree, &["pull", "--ff-only"], Some(FETCH_TIMEOUT)).map(drop)
}

pub fn remote_exists(repo_root: &Path, remote: &str) -> bool {
    git(repo_root, &["remote"]).is_ok_and(|o| o.lines().any(|l| l.trim() == remote))
}

pub fn remote_url(repo_root: &Path, remote: &str) -> Result<String> {
    git(repo_root, &["remote", "get-url", remote]).map(|o| o.trim().to_string())
}

/// Minimal repair of a free-form name into a valid ref: whitespace and the characters
/// git forbids become dashes. Keeps slashes and case, so a valid name is unchanged.
pub fn slugify_branch(input: &str) -> String {
    let mut s = String::new();
    let mut chars = input.trim().chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_whitespace()
            || c.is_control()
            || matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | ']' | '\\')
        {
            s.push('-');
        } else if c == '@' && chars.peek() == Some(&'{') {
            chars.next();
            s.push('-');
        } else {
            s.push(c);
        }
    }
    let s = collapse(&s, '.', Some('-'));
    let s = collapse(&s, '-', None);
    let s = collapse(&s, '/', None);
    s.trim_matches(|c| matches!(c, '-' | '/' | '.')).to_string()
}

/// Replaces each run of 2+ `c` with `with`, or with one `c` when `with` is `None`.
fn collapse(s: &str, c: char, with: Option<char>) -> String {
    let mut out = String::new();
    let mut run = 0;
    for ch in s.chars().chain(std::iter::once('\0')) {
        if ch == c {
            run += 1;
            continue;
        }
        match run {
            0 => {}
            1 => out.push(c),
            _ => out.push(with.unwrap_or(c)),
        }
        run = 0;
        if ch != '\0' {
            out.push(ch);
        }
    }
    out
}

/// `<parent>/<repo>-<branch>` with slashes in the branch turned into dashes.
pub fn worktree_path(repo_root: &Path, worktree_dir: &str, branch: &str) -> PathBuf {
    let repo = basename(repo_root);
    let safe = branch.replace('/', "-");
    normalize(&repo_root.join(worktree_dir).join(format!("{repo}-{safe}")))
}

fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_porcelain_z() {
        let out = "worktree /r\0HEAD abc\0branch refs/heads/main\0\0\
                   worktree /r-x\0HEAD def\0branch refs/heads/feat/x\0\0\
                   worktree /r-d\0HEAD 123\0detached\0\0\
                   worktree /r-gone\0HEAD 456\0branch refs/heads/gone\0prunable gitdir file points to non-existent location\0\0";
        let l = parse_worktree_list(out, Path::new("/r"));
        assert_eq!(l.len(), 4);
        assert!(l[0].is_main);
        assert_eq!(l[0].branch.as_deref(), Some("main"));
        assert_eq!(l[1].branch.as_deref(), Some("feat/x"));
        assert!(!l[1].is_main);
        assert_eq!(l[2].branch, None);
        assert_eq!(l[2].branch_name(), "(detached)");
        assert!(l[3].prunable);
        assert_eq!(l[1].display_name(), "r/feat/x");
    }

    #[test]
    fn slugify_branch_cases() {
        assert_eq!(
            slugify_branch("detection issues 13-07"),
            "detection-issues-13-07"
        );
        assert_eq!(slugify_branch("feat/My-Task"), "feat/My-Task");
        assert_eq!(slugify_branch("a..b"), "a-b");
        assert_eq!(slugify_branch("x@{y"), "x-y");
        assert_eq!(slugify_branch("  --a//b--  "), "a/b");
        assert_eq!(slugify_branch("~^:"), "");
        assert_eq!(slugify_branch("what? *now* [x]"), "what-now-x");
    }

    #[test]
    fn worktree_path_is_a_sibling() {
        assert_eq!(
            worktree_path(Path::new("/dev/app"), "../", "feat/login"),
            PathBuf::from("/dev/app-feat-login")
        );
    }

    #[test]
    fn split_base_ref_cases() {
        assert_eq!(split_base_ref("origin/main"), ("origin", "main"));
        assert_eq!(
            split_base_ref("origin/feature/nested"),
            ("origin", "feature/nested")
        );
        assert_eq!(split_base_ref("main"), ("origin", "main"));
    }

    fn sh(dir: &Path, script: &str) {
        let o = exec::run(
            "sh",
            &[
                "-ec",
                &format!("export GIT_CONFIG_GLOBAL=/dev/null; {script}"),
            ],
            Some(dir),
            None,
        );
        assert!(o.success(), "{}", o.stderr);
    }

    #[test]
    fn the_default_branch_is_detected() {
        let dir = tempfile::tempdir().unwrap();
        sh(
            dir.path(),
            "git init -q -b trunk up; cd up
             git -c user.name=T -c user.email=t@e.x commit -q --allow-empty -m init
             git branch other; cd ..; git clone -q up app; git init -q -b lone solo",
        );
        let app = dir.path().join("app");
        assert_eq!(
            default_branch(&app, "origin/main").as_deref(),
            Some("trunk")
        );
        sh(&app, "git remote set-head origin -d");
        assert_eq!(default_branch(&app, "origin/main"), None);
        assert_eq!(
            default_branch(&app, "origin/other").as_deref(),
            Some("other")
        );
        assert_eq!(
            default_branch(&dir.path().join("solo"), "origin/main"),
            None
        );
    }

    #[test]
    fn a_pull_waits_for_the_lock_of_another_git() {
        let dir = tempfile::tempdir().unwrap();
        sh(
            dir.path(),
            "git init -q -b main up; cd up
             git -c user.name=T -c user.email=t@e.x commit -q --allow-empty -m init
             cd ..; git clone -q up app; cd up; echo x > f; git add f
             git -c user.name=T -c user.email=t@e.x commit -q -m two",
        );
        let app = dir.path().join("app");
        let lock = app.join(".git/index.lock");
        std::fs::write(&lock, "").unwrap();
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(400));
                std::fs::remove_file(&lock).unwrap();
            });
            pull_ff_only(&app).unwrap();
        });
        assert!(app.join("f").exists());
    }

    #[test]
    fn a_worktree_that_a_neighbour_unregistered_counts_as_removed() {
        let dir = tempfile::tempdir().unwrap();
        sh(
            dir.path(),
            "git init -q -b main app; cd app
             git -c user.name=T -c user.email=t@e.x commit -q --allow-empty -m init
             git worktree add -q -b x ../x; rm -rf ../x; git worktree prune",
        );
        let root = dir.path().canonicalize().unwrap();
        remove_worktree(&root.join("app"), &root.join("x"), false).unwrap();
        assert!(remove_worktree(&root.join("app"), &root.join("app"), true).is_err());
    }
}
