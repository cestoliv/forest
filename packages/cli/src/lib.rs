pub mod chain;
pub mod cli;
pub mod config;
pub mod dispatch;
pub mod exec;
pub mod forge;
pub mod git;
pub mod launcher;
pub mod procs;
pub mod prune;
pub mod repo;
pub mod template;
pub mod todoist;
pub mod tui;
pub mod ui;
pub mod update;
pub mod usage;
pub mod watch;
pub mod worktree;

use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::CommandFactory;

use crate::cli::{Cli, Command, ConfigArgs, RepoCommand};
use crate::config::{Config, config_path, tildify};
use crate::todoist::Api;
use crate::ui::{CliUi, Ui};

const SKILL: &str = include_str!("../SKILL.md");

pub async fn run(cli: Cli) -> Result<ExitCode> {
    if cli.no_color {
        anstream::ColorChoice::Never.write_global();
    }
    let notice = match &cli.command {
        Some(
            Command::Update { .. } | Command::Completions { .. } | Command::Skill | Command::Logs,
        ) => None,
        Some(Command::Watch(a)) if a.headless => None,
        _ => update::daily_notice(),
    };
    let tui = matches!(cli.command, None | Some(Command::Watch(_)));
    let code = run_command(cli, notice.clone()).await;
    if let (Some(n), Ok(_), false) = (&notice, &code, tui) {
        CliUi::default().info(n);
    }
    code
}

async fn run_command(cli: Cli, notice: Option<String>) -> Result<ExitCode> {
    let ui = CliUi::default();
    match cli.command {
        Some(Command::Create(a)) => {
            let opts = worktree::CreateOptions {
                branch: a.branch,
                repo: a.repo,
                ide: a.ide,
            };
            worktree::create(&opts, &Config::load()?, launcher::Focus::Reveal, &ui)?;
        }
        Some(Command::Agent(a)) => {
            let opts = worktree::AgentOptions {
                create: worktree::CreateOptions {
                    branch: Some(a.branch),
                    repo: a.repo,
                    ide: a.ide,
                },
                prompt: a.prompt,
                mode: a.mode,
                model: a.model,
            };
            worktree::agent(&opts, &Config::load()?, launcher::Focus::Reveal, &ui)?;
        }
        Some(Command::Prune(a)) => return prune_command(&a),
        Some(Command::Watch(a)) if a.headless => {
            watch::headless(!a.no_dispatch, !a.no_prune).await?;
        }
        Some(Command::Watch(_)) => tui::run(true, notice).await?,
        Some(Command::Queue(a)) => queue_command(&a, &ui)?,
        Some(Command::Chain { task, json }) => chain_command(&task, json)?,
        Some(Command::Tasks(a)) => tasks_command(&a)?,
        Some(Command::Update { check: true }) => {
            update::check(&ui).await?;
        }
        Some(Command::Update { check: false }) => update::run(&ui).await?,
        Some(Command::Repo(cmd)) => repo_command(&cmd, &ui)?,
        Some(Command::Count { json }) => repo::print_count(&Config::load()?, json),
        Some(Command::Config(args)) => return config_command(&args),
        Some(Command::Logs) => return logs(),
        Some(Command::Skill) => print!("{SKILL}"),
        Some(Command::Completions { shell }) => {
            clap_complete::generate(shell, &mut Cli::command(), "wt", &mut std::io::stdout());
        }
        None => tui::run(false, notice).await?,
    }
    Ok(ExitCode::SUCCESS)
}

fn prune_command(a: &cli::PruneArgs) -> Result<ExitCode> {
    let config = Config::load()?;
    let run: &forge::Runner = &forge::default_runner;
    let cwd = std::env::current_dir().unwrap_or_default();
    let pull = !a.no_pull;
    let ui = &CliUi { assume_yes: a.yes };
    if a.self_ {
        prune::prune_self(&cwd, a.yes, pull, &config, run, ui)?;
    } else if let Some(branch) = &a.branch {
        let opts = prune::BranchOptions {
            repo: a.repo.as_deref(),
            yes: a.yes,
            pull,
        };
        prune::prune_branch(branch, &opts, &config, run, ui)?;
    } else {
        let items = repo::all_worktrees(&config);
        if a.dry_run {
            prune::dry_run(&items, &config, run, ui);
        } else {
            let opts = prune::WipeOptions { pull, quiet: false };
            if prune::wipe(&items, &config, opts, run, ui).cancelled {
                ui.info("Prune cancelled.");
            }
        }
    }
    prune::warn_if_cwd_removed(&cwd, ui);
    Ok(ExitCode::SUCCESS)
}

fn todoist_client(config: &Config) -> Result<(&config::TodoistConfig, todoist::Client)> {
    let Some(t) = config.todoist.as_ref() else {
        bail!("Todoist is not configured. Add a [todoist] table with `wt config`.");
    };
    Ok((t, todoist::Client::from_config(t)?))
}

fn chain_command(task: &str, json: bool) -> Result<()> {
    let config = Config::load()?;
    let (t, api) = todoist_client(&config)?;
    let id = todoist::id_of(task).context("No task id given.")?;
    let c = chain::chain(&api, &t.labels, &id)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&c)?);
    } else {
        for l in chain::render(&c) {
            println!("{l}");
        }
    }
    Ok(())
}

fn tasks_command(a: &cli::TasksArgs) -> Result<()> {
    let config = Config::load()?;
    let (t, api) = todoist_client(&config)?;
    let all = !(a.ready || a.error || a.orphan);
    let l = &t.labels;
    let mut lists = Vec::new();
    if all || a.ready {
        let now = jiff::ZonedDateTime::now();
        let ready = dispatch::queue(&api, t, &now)?.into_iter().map(|i| i.task);
        lists.push(("ready", l.ready.as_str(), ready.collect()));
    }
    if all || a.error {
        lists.push(("error", l.error.as_str(), chain::labelled(&api, &l.error)?));
    }
    if all || a.orphan {
        lists.push(("orphan", "Orphans", chain::orphans(&api, t)?));
    }
    if a.json {
        let out: serde_json::Map<String, serde_json::Value> = lists
            .iter()
            .map(|(key, _, tasks): &(&str, &str, Vec<todoist::Task>)| {
                let rows = tasks
                    .iter()
                    .map(|t| {
                        serde_json::json!({
                            "id": t.id,
                            "title": t.content,
                            "url": todoist::task_url(&t.id),
                        })
                    })
                    .collect();
                ((*key).to_string(), serde_json::Value::Array(rows))
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }
    for (_, title, tasks) in &lists {
        println!("{title} ({})", tasks.len());
        for t in tasks {
            println!("  {:<18} {}", t.id, t.content);
        }
    }
    Ok(())
}

fn queue_command(a: &cli::QueueArgs, ui: &dyn Ui) -> Result<()> {
    let config = Config::load()?;
    let (t, api) = todoist_client(&config)?;
    let now = jiff::ZonedDateTime::now();
    if let Some(cli::QueueCommand::Start { task_id }) = &a.command {
        let spawn = |j: &dispatch::Job| dispatch::spawn_agent(&config, j);
        let log = |m: &str| ui.info(m);
        let ctx = dispatch::Ctx {
            api: &api,
            config: &config,
            todoist: t,
            spawn: &spawn,
            log: &log,
        };
        let _held = dispatch::Lock::dispatch(ctx.log)?;
        return match dispatch::start_now(&ctx, task_id.as_deref(), &now)? {
            dispatch::Outcome::Started { .. } => Ok(()),
            dispatch::Outcome::NoRoute => {
                bail!("The task did not start: no rule in `todoist.rules` matches it.")
            }
            other => bail!("The task did not start ({other:?})."),
        };
    }
    let items = dispatch::queue(&api, t, &now)?;
    let projects: std::collections::BTreeMap<String, String> = api
        .projects()?
        .into_iter()
        .map(|p| (p.id, p.name))
        .collect();
    let rows: Vec<serde_json::Value> = items
        .iter()
        .map(|i| {
            let route = dispatch::route(
                &t.rules,
                &i.task,
                projects.get(&i.task.project_id).map(String::as_str),
            );
            serde_json::json!({
                "id": i.task.id,
                "title": i.task.content,
                "url": todoist::task_url(&i.task.id),
                "due": i.due,
                "start": i.task.due.as_ref().map(|d| d.date.clone()),
                "repo": route.map(|r| r.path.clone()),
            })
        })
        .collect();
    if a.json {
        println!("{}", serde_json::to_string_pretty(&rows)?);
        return Ok(());
    }
    if rows.is_empty() {
        ui.info("The queue is empty.");
    }
    for r in &rows {
        let s = |k: &str| r[k].as_str().unwrap_or_default().to_string();
        let when = if r["due"].as_bool() == Some(true) {
            "ready".into()
        } else {
            format!("from {}", s("start"))
        };
        let repo = r["repo"]
            .as_str()
            .map_or_else(|| "unrouted".into(), |p| format!("→ {p}"));
        println!("{:<18} {:<22} {}  {repo}", s("id"), when, s("title"));
    }
    Ok(())
}

fn repo_command(cmd: &RepoCommand, ui: &dyn Ui) -> Result<()> {
    match cmd {
        RepoCommand::Add { path } => {
            let root = repo::add(path.as_deref())?;
            ui.ok(&format!("✓ Added {}", tildify(&root)));
        }
        RepoCommand::Rm { path } => {
            repo::remove(path)?;
            ui.ok(&format!("✓ Removed {} from the list", path.display()));
        }
        RepoCommand::Ls => {
            for r in Config::load()?.repo_paths() {
                println!("{}", tildify(&r));
            }
        }
    }
    Ok(())
}

fn config_command(args: &ConfigArgs) -> Result<ExitCode> {
    let path = config_path()?;
    if args.path {
        println!("{}", path.display());
        return Ok(ExitCode::SUCCESS);
    }
    if args.show {
        let config = Config::load()?;
        print!("{}", toml::to_string_pretty(&config)?);
        return Ok(ExitCode::SUCCESS);
    }
    if args.edit {
        return edit_config(&path);
    }
    if !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        bail!("The config form needs a terminal. Use --path, --show or --edit.");
    }
    if tui::config::run(&path)? {
        return edit_config(&path);
    }
    Ok(ExitCode::SUCCESS)
}

/// Opens the file in `$EDITOR` and validates it on close.
fn edit_config(path: &std::path::Path) -> Result<ExitCode> {
    eprintln!("Config: {}", path.display());
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let editor = std::env::var("EDITOR").unwrap_or_else(|_| "nano".into());
    let status = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!("{editor} \"$1\""))
        .arg("sh")
        .arg(path)
        .status()
        .with_context(|| format!("opening {editor}"))?;
    if let Err(err) = Config::load_from(path) {
        eprintln!("✗ Invalid config: {err:#}");
        eprintln!("  Run `wt config --edit` again to fix it.");
        return Ok(ExitCode::FAILURE);
    }
    Ok(if status.success() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

pub fn log_path() -> Result<std::path::PathBuf> {
    Ok(config::state_dir()?.join("wt.log"))
}

fn logs() -> Result<ExitCode> {
    let file = log_path()?;
    eprintln!("Following {}", file.display());
    let status = std::process::Command::new("tail")
        .args(["-F", "-n", "100"])
        .arg(&file)
        .status()
        .context("running tail")?;
    Ok(if status.success() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}
