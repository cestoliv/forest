//! Create a worktree, open it, start an agent in it.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};

use crate::config::{Config, RepoConfig, tildify};
use crate::git;
use crate::launcher::{self, AgentRequest, Focus, Target};
use crate::template;
use crate::ui::Ui;

pub const VALID_MODES: &[&str] = &[
    "default",
    "acceptEdits",
    "plan",
    "auto",
    "dontAsk",
    "bypassPermissions",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Created,
    Exists,
}

#[derive(Debug, Clone)]
pub struct Prepared {
    pub status: Status,
    pub branch: String,
    pub repo_root: PathBuf,
    pub path: PathBuf,
    pub config: RepoConfig,
}

impl Prepared {
    pub fn target(&self) -> Target<'_> {
        Target {
            repo_root: &self.repo_root,
            worktree: &self.path,
            branch: &self.branch,
            config: &self.config,
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct CreateOptions {
    pub branch: Option<String>,
    /// Skips the repo picker. Resolved against the current directory.
    pub repo: Option<PathBuf>,
    /// Overrides the configured `ide` for this run.
    pub ide: Option<String>,
}

/// The repo root of `repo`, or the one the user picks from the config's repos.
pub fn resolve_repo(repo: Option<&Path>, config: &Config, ui: &dyn Ui) -> Result<Option<PathBuf>> {
    if let Some(r) = repo {
        let abs = std::path::absolute(r).unwrap_or_else(|_| r.to_path_buf());
        return git::repo_root(&abs)
            .map(Some)
            .map_err(|_| anyhow!("{} is not a git repository", r.display()));
    }
    let repos = config.repo_paths();
    if repos.is_empty() {
        bail!("No repos yet. Add one with `wt repo add <path>`.");
    }
    if !ui.interactive() {
        bail!("Pass --repo <path>: the repo picker needs a terminal.");
    }
    let names: Vec<String> = repos.iter().map(|r| tildify(r)).collect();
    Ok(ui.select("Repository", &names, 0).map(|i| repos[i].clone()))
}

/// Resolves the repo and branch, then creates the worktree and runs `setup_commands`,
/// or reports that it already exists. `Ok(None)` when the user cancelled.
pub fn prepare(opts: &CreateOptions, config: &Config, ui: &dyn Ui) -> Result<Option<Prepared>> {
    let Some(repo_root) = resolve_repo(opts.repo.as_deref(), config, ui)? else {
        return Ok(None);
    };
    let requested = match &opts.branch {
        Some(b) => b.clone(),
        None => match ui.input("Branch name", "") {
            Some(b) if !b.trim().is_empty() => b,
            _ => return Ok(None),
        },
    };
    let branch = git::slugify_branch(&requested);
    if branch.is_empty() {
        bail!("\"{requested}\" is not a usable branch name.");
    }
    if branch != requested {
        ui.dim(&format!(
            "Using branch name \"{branch}\" (from \"{requested}\")"
        ));
    }

    let mut cfg = config.effective(&repo_root);
    if let Some(ide) = &opts.ide {
        cfg.ide.clone_from(ide);
    }
    let path = git::worktree_path(&repo_root, &cfg.worktree_path, &branch);
    if path.exists() {
        let is_worktree = git::list_worktrees(&repo_root)?
            .iter()
            .any(|w| w.path == path);
        if !is_worktree {
            bail!(
                "Path already exists but is not a git worktree: {}",
                path.display()
            );
        }
        return Ok(Some(Prepared {
            status: Status::Exists,
            branch,
            repo_root,
            path,
            config: cfg,
        }));
    }

    let (remote, _) = git::split_base_ref(&cfg.base_branch);
    if cfg.base_branch.contains('/') {
        if !git::remote_exists(&repo_root, remote) {
            ui.warn(&format!(
                "⚠ {} has no \"{remote}\" remote — falling back to local git",
                git::basename(&repo_root)
            ));
        } else if let Err(e) = git::fetch(&repo_root, remote) {
            ui.warn(&format!(
                "⚠ Could not fetch from {remote} — using local state ({e})"
            ));
        }
    }
    let base = (!git::branch_exists(&repo_root, &branch)).then_some(cfg.base_branch.as_str());
    git::add_worktree(&repo_root, &path, &branch, base)
        .with_context(|| format!("creating {}", path.display()))?;
    git::set_upstream(&path, &branch, remote);
    ui.ok(&format!("✓ Created worktree at {}", path.display()));

    if !cfg.setup_commands.is_empty() {
        ui.dim("Running setup commands...");
        let vars = template::worktree_vars(&branch, &repo_root, &path, None);
        for c in &cfg.setup_commands {
            let code = ui.run_shell(&template::expand(c, &vars), &path);
            if code != Some(0) {
                bail!(
                    "Setup failed: {c} (exit code {})\nWorktree left at {} for inspection",
                    code.map_or_else(|| "none".into(), |c| c.to_string()),
                    path.display()
                );
            }
        }
    }
    Ok(Some(Prepared {
        status: Status::Created,
        branch,
        repo_root,
        path,
        config: cfg,
    }))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Existing {
    Open,
    Agent,
    Quit,
}

fn ask_existing(path: &Path, allow_agent: bool, ui: &dyn Ui) -> Result<Existing> {
    if !ui.interactive() {
        // The dispatcher retrying a task wants exactly the agent in the worktree it made.
        if allow_agent {
            return Ok(Existing::Agent);
        }
        bail!("Worktree path already exists: {}", path.display());
    }
    let mut options = vec![(Existing::Open, "Open in IDE")];
    if allow_agent {
        options.push((Existing::Agent, "Open and start agent"));
    }
    options.push((Existing::Quit, "Ignore and quit"));
    let labels: Vec<String> = options.iter().map(|(_, l)| (*l).to_string()).collect();
    let msg = format!("Worktree already exists at {}.", path.display());
    Ok(ui
        .select(&msg, &labels, 0)
        .map_or(Existing::Quit, |i| options[i].0))
}

pub fn create(opts: &CreateOptions, config: &Config, focus: Focus, ui: &dyn Ui) -> Result<()> {
    let Some(p) = prepare(opts, config, ui)? else {
        return Ok(());
    };
    if p.status == Status::Exists && ask_existing(&p.path, false, ui)? != Existing::Open {
        return Ok(());
    }
    launcher::for_ide(&p.config.ide).open(&p.target(), focus, ui);
    Ok(())
}

#[derive(Debug, Default, Clone)]
pub struct AgentOptions {
    pub create: CreateOptions,
    pub prompt: String,
    pub mode: Option<String>,
    pub model: Option<String>,
}

/// Creates the worktree and starts the agent. True only when the agent started, which
/// is what the dispatcher turns into `Agent Working`.
pub fn agent(opts: &AgentOptions, config: &Config, focus: Focus, ui: &dyn Ui) -> Result<bool> {
    // Before any worktree exists, so a typo never leaves an orphan behind.
    if let Some(m) = &opts.mode
        && !VALID_MODES.contains(&m.as_str())
    {
        bail!(
            "Invalid mode \"{m}\". Valid modes: {}",
            VALID_MODES.join(", ")
        );
    }
    let Some(p) = prepare(&opts.create, config, ui)? else {
        return Ok(false);
    };
    let mut mode = opts
        .mode
        .clone()
        .unwrap_or_else(|| p.config.agent_mode.clone());
    if !VALID_MODES.contains(&mode.as_str()) {
        // Orca takes the mode from its own agent settings, so the value is moot there.
        if p.config.ide != "orca" {
            ui.warn(&format!(
                "⚠ Invalid agent_mode \"{mode}\" in config; using \"default\". Valid modes: {}",
                VALID_MODES.join(", ")
            ));
        }
        mode = "default".into();
    }
    let model = opts
        .model
        .clone()
        .unwrap_or_else(|| p.config.agent_model.clone());
    let launcher = launcher::for_ide(&p.config.ide);
    if p.status == Status::Exists {
        match ask_existing(&p.path, true, ui)? {
            Existing::Quit => return Ok(false),
            Existing::Open => {
                launcher.open(&p.target(), focus, ui);
                return Ok(false);
            }
            Existing::Agent => {}
        }
    }
    let req = AgentRequest {
        prompt: &opts.prompt,
        mode: &mode,
        model: &model,
    };
    Ok(launcher.start_agent(&p.target(), &req, focus, ui))
}
