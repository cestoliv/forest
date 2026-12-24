use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::config::{Config, ConfigDoc, config_path, expand_home, tildify};
use crate::git::{self, Worktree};

/// Every worktree of every known repo, all repos read in parallel. A repo that fails to
/// read is skipped.
pub fn all_worktrees(config: &Config) -> Vec<Worktree> {
    let read = |r: &PathBuf| git::list_worktrees(r).unwrap_or_default();
    std::thread::scope(|s| {
        let repos = config.repo_paths();
        let workers: Vec<_> = repos
            .into_iter()
            .map(|r| s.spawn(move || read(&r)))
            .collect();
        workers
            .into_iter()
            .flat_map(|w| w.join().unwrap_or_default())
            .filter(|w| !w.prunable)
            .collect()
    })
}

pub fn add(path: Option<&Path>) -> Result<PathBuf> {
    let dir = match path {
        Some(p) => p.to_path_buf(),
        None => std::env::current_dir().context("reading the current directory")?,
    };
    let root = git::repo_root(&dir)
        .with_context(|| format!("{} is not a git repository", dir.display()))?;
    let mut doc = ConfigDoc::open(&config_path()?)?;
    let mut repos = doc.repos();
    if repos.iter().any(|r| same(&expand_home(r), &root)) {
        return Ok(root);
    }
    repos.push(tildify(&root));
    doc.set_repos(&repos);
    doc.save()?;
    Ok(root)
}

pub fn remove(path: &Path) -> Result<()> {
    let mut doc = ConfigDoc::open(&config_path()?)?;
    let mut repos = doc.repos();
    let before = repos.len();
    let target = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    repos.retain(|r| !same(&expand_home(r), &target) && !same(&expand_home(r), path));
    if repos.len() == before {
        bail!(
            "{} is not in the repo list (see `wt repo ls`)",
            path.display()
        );
    }
    doc.set_repos(&repos);
    doc.save()
}

fn same(a: &Path, b: &Path) -> bool {
    a == b
        || a.canonicalize()
            .is_ok_and(|x| b.canonicalize().ok() == Some(x))
}

/// Per-repo counts of linked worktrees (main checkouts excluded), every repo listed,
/// sorted by count then name.
pub fn count_rows(config: &Config, worktrees: &[Worktree]) -> Vec<(String, usize)> {
    let mut rows: Vec<(String, usize)> = config
        .repo_paths()
        .iter()
        .map(|r| {
            let root = r.canonicalize().unwrap_or_else(|_| r.clone());
            let n = worktrees
                .iter()
                .filter(|w| !w.is_main && w.repo_root == root)
                .count();
            (git::basename(r), n)
        })
        .collect();
    rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    rows
}

pub fn print_count(config: &Config, json: bool) {
    let worktrees = all_worktrees(config);
    let rows = count_rows(config, &worktrees);
    let total: usize = rows.iter().map(|r| r.1).sum();
    if json {
        let repos: serde_json::Map<String, serde_json::Value> =
            rows.iter().map(|(n, c)| (n.clone(), (*c).into())).collect();
        println!("{}", serde_json::json!({ "total": total, "repos": repos }));
        return;
    }
    println!(
        "Total: {total} worktree{}",
        if total == 1 { "" } else { "s" }
    );
    println!();
    let w = rows.iter().map(|r| r.0.len()).max().unwrap_or(0);
    let cw = rows
        .iter()
        .map(|r| r.1.to_string().len())
        .max()
        .unwrap_or(1);
    for (name, n) in rows {
        println!("  {name:<w$}   {n:>cw$}");
    }
}
