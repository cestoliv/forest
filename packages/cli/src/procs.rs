//! Processes that run code from a worktree (a dev server, a watcher). One that writes
//! into the directory while git deletes it makes the removal fail half way, so the
//! delete flow offers to kill them first.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

use crate::exec;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proc {
    pub pid: u32,
    pub command: String,
}

/// Matches the command line, not the cwd: a cwd does not block a delete and also
/// matches idle shells. The path must start an argument (after a space, `=` or a
/// quote). `self_pid` and its ancestors never match.
pub fn parse_ps(ps: &str, worktree: &str, self_pid: u32) -> Vec<Proc> {
    let rows: Vec<(u32, u32, &str)> = ps
        .lines()
        .filter_map(|l| {
            let (pid, rest) = l.trim_start().split_once(char::is_whitespace)?;
            let (parent, cmd) = rest.trim_start().split_once(char::is_whitespace)?;
            Some((pid.parse().ok()?, parent.parse().ok()?, cmd.trim_start()))
        })
        .collect();
    let parents: BTreeMap<u32, u32> = rows.iter().map(|(p, pp, _)| (*p, *pp)).collect();
    let mut ancestors = BTreeSet::new();
    let mut pid = Some(self_pid);
    while let Some(p) = pid.filter(|p| *p != 0 && ancestors.insert(*p)) {
        pid = parents.get(&p).copied();
    }
    let needle = format!("{}/", worktree.trim_end_matches('/'));
    rows.into_iter()
        .filter(|(p, _, cmd)| !ancestors.contains(p) && starts_an_argument(cmd, &needle))
        .map(|(pid, _, cmd)| Proc {
            pid,
            command: cmd.to_string(),
        })
        .collect()
}

fn starts_an_argument(cmd: &str, needle: &str) -> bool {
    cmd.match_indices(needle).any(|(i, _)| {
        i == 0 || matches!(cmd[..i].chars().last(), Some(c) if c.is_whitespace() || c == '=' || c == '"' || c == '\'')
    })
}

pub fn find(worktree: &Path) -> Vec<Proc> {
    let out = exec::run("ps", &["-A", "-o", "pid=,ppid=,command="], None, None);
    if !out.success() {
        return Vec::new();
    }
    let mut paths = vec![worktree.display().to_string()];
    if let Ok(r) = worktree.canonicalize() {
        paths.push(r.display().to_string());
    }
    let mut found = BTreeMap::new();
    for p in paths {
        for proc in parse_ps(&out.stdout, &p, std::process::id()) {
            found.insert(proc.pid, proc);
        }
    }
    found.into_values().collect()
}

fn alive(pid: u32) -> bool {
    exec::run("kill", &["-0", &pid.to_string()], None, None).success()
}

/// SIGTERM, then SIGKILL after `grace`. Returns the pids still alive.
pub fn kill(pids: &[u32], grace: Duration) -> Vec<u32> {
    let send = |sig: &str| {
        for p in pids {
            let _ = exec::run("kill", &[sig, &p.to_string()], None, None);
        }
    };
    send("-TERM");
    let start = std::time::Instant::now();
    while start.elapsed() < grace && pids.iter().any(|p| alive(*p)) {
        std::thread::sleep(Duration::from_millis(100));
    }
    if pids.iter().any(|p| alive(*p)) {
        send("-KILL");
        std::thread::sleep(Duration::from_millis(100));
    }
    pids.iter().copied().filter(|p| alive(*p)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PS: &str = "    1     0 /sbin/launchd
  100     1 /bin/zsh
  200   100 wt prune --self
  300     1 node /dev/app-x/node_modules/.bin/vite
  301     1 esbuild --service=/dev/app-x/node_modules/x
  302     1 vim /dev/app-xy/file
  303     1 grep foo/dev/app-x/
  304     1 sh -c 'cd /dev/app-x/ && make'
  305   200 node /dev/app-x/tool.js
";

    #[test]
    fn matches_arguments_not_substrings() {
        let pids: Vec<u32> = parse_ps(PS, "/dev/app-x", 9999)
            .iter()
            .map(|p| p.pid)
            .collect();
        assert_eq!(pids, vec![300, 301, 304, 305]);
    }

    #[test]
    fn excludes_self_and_ancestors() {
        let pids: Vec<u32> = parse_ps(PS, "/dev/app-x/", 305)
            .iter()
            .map(|p| p.pid)
            .collect();
        assert_eq!(pids, vec![300, 301, 304]);
    }
}
