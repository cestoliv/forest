use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(
    name = "wt",
    version,
    about = "Git worktrees, AI agents and a Todoist agent runner",
    after_help = "Examples:
  wt                                   browse worktrees, the queue and prune candidates
  wt watch                             same screen, starting agents and checking prune on timers
  wt agent fix-auth \"Plan the auth fix\" --repo ~/dev/api
  wt prune my-feat --repo ~/dev/api    remove one branch's worktree
  wt prune --self                      remove the worktree you are in"
)]
pub struct Cli {
    /// Disable colors.
    #[arg(long, global = true)]
    pub no_color: bool,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Open the TUI with agent dispatch and prune checks on timers.
    Watch(WatchArgs),
    /// Create a worktree and open it.
    Create(CreateArgs),
    /// Create a worktree and start an AI agent in it.
    #[command(after_help = "Examples:
  wt agent feat/login \"Read the code, then plan login\"
  wt agent fix-bug \"Fix the bug\" --mode auto --repo ~/dev/api
  wt agent big-job \"Plan it\" --model fable --ide orca")]
    Agent(AgentArgs),
    /// Remove worktrees whose branch is merged or whose PR was closed.
    #[command(after_help = "Examples:
  wt prune                         every merged or closed worktree, one confirm each
  wt prune my-feat --repo ~/dev/api
  wt prune --self -y")]
    Prune(PruneArgs),
    /// Show the Todoist queue, or force-start a task.
    Queue(QueueArgs),
    /// Show the next: tree of an epic or a chain, and whether it is complete.
    #[command(after_help = "Examples:
  wt chain 6cFvM833Wp4whXXW          an epic, or any task of its chain
  wt chain https://app.todoist.com/app/task/fix-login-6cFvM833Wp4whXXW --json")]
    Chain {
        /// A task id or a task URL.
        task: String,
        #[arg(long)]
        json: bool,
    },
    /// List the Agent Ready, Agent Error and orphan tasks. No flag lists all three.
    Tasks(TasksArgs),
    /// Manage the repos wt knows about.
    #[command(subcommand)]
    Repo(RepoCommand),
    /// Count worktrees, total and per repo.
    Count {
        #[arg(long)]
        json: bool,
    },
    /// Edit the config in a form, or in $EDITOR.
    Config(ConfigArgs),
    /// Follow the log file.
    Logs,
    /// Print the agent-facing skill file.
    Skill,
    /// Install the latest release.
    Update {
        /// Only report whether an update exists.
        #[arg(long)]
        check: bool,
    },
    /// Print shell completions.
    Completions { shell: clap_complete::Shell },
}

#[derive(Debug, Args)]
pub struct WatchArgs {
    /// No TUI: log to stdout and the log file, never prompt.
    #[arg(long)]
    pub headless: bool,
    /// Do not start agents from the Todoist queue.
    #[arg(long)]
    pub no_dispatch: bool,
    /// Do not check for prunable worktrees.
    #[arg(long)]
    pub no_prune: bool,
}

#[derive(Debug, Args)]
pub struct CreateArgs {
    pub branch: Option<String>,
    /// Target repository; skips the repo picker.
    #[arg(long)]
    pub repo: Option<PathBuf>,
    /// Launcher for this run (orca, zed, or an editor command).
    #[arg(long)]
    pub ide: Option<String>,
}

#[derive(Debug, Args)]
pub struct AgentArgs {
    pub branch: String,
    pub prompt: String,
    /// Claude Code permission mode; overrides `agent_mode`.
    #[arg(long)]
    pub mode: Option<String>,
    /// Model; overrides `agent_model`.
    #[arg(long)]
    pub model: Option<String>,
    #[arg(long)]
    pub repo: Option<PathBuf>,
    #[arg(long)]
    pub ide: Option<String>,
}

#[derive(Debug, Args)]
#[expect(clippy::struct_excessive_bools, reason = "clap flags")]
pub struct PruneArgs {
    /// Remove the worktree of this branch, merged or not.
    #[arg(conflicts_with = "self_")]
    pub branch: Option<String>,
    /// Remove the worktree that holds the current directory.
    #[arg(long = "self", id = "self_")]
    pub self_: bool,
    /// Repository to look in for <branch>.
    #[arg(long, requires = "branch")]
    pub repo: Option<PathBuf>,
    /// Answer yes to every confirmation. Never force-removes a worktree with changes.
    #[arg(short, long)]
    pub yes: bool,
    /// Do not pull the main worktree afterwards.
    #[arg(long)]
    pub no_pull: bool,
    /// List what would be removed, remove nothing.
    #[arg(short = 'n', long, conflicts_with_all = ["branch", "self_", "yes"])]
    pub dry_run: bool,
}

#[derive(Debug, Args)]
pub struct QueueArgs {
    #[command(subcommand)]
    pub command: Option<QueueCommand>,
    /// Print the queue as JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
#[expect(clippy::struct_excessive_bools, reason = "clap flags")]
pub struct TasksArgs {
    /// The Agent Ready tasks that no one started.
    #[arg(long)]
    pub ready: bool,
    /// The Agent Error tasks.
    #[arg(long)]
    pub error: bool,
    /// Open tasks of the routed projects with no agent label that no task names in next:.
    #[arg(long)]
    pub orphan: bool,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Subcommand)]
pub enum QueueCommand {
    /// Start the next task, or this one, past the usage gate and the caps.
    Start { task_id: Option<String> },
}

#[derive(Debug, Subcommand)]
pub enum RepoCommand {
    /// Add a repo (default: the one holding the current directory).
    Add { path: Option<PathBuf> },
    /// Remove a repo from the list. Its worktrees stay.
    Rm { path: PathBuf },
    /// List the repos.
    Ls,
}

#[derive(Debug, Args)]
pub struct ConfigArgs {
    /// Open the file in $EDITOR instead of the form.
    #[arg(long, conflicts_with_all = ["path", "show"])]
    pub edit: bool,
    /// Print the config file path.
    #[arg(long, conflicts_with = "show")]
    pub path: bool,
    /// Print the merged config.
    #[arg(long)]
    pub show: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn cli_is_well_formed() {
        Cli::command().debug_assert();
    }

    #[test]
    fn prune_self_and_branch_conflict() {
        assert!(Cli::try_parse_from(["wt", "prune", "x", "--self"]).is_err());
        assert!(Cli::try_parse_from(["wt", "prune", "--repo", "/r"]).is_err());
        assert!(Cli::try_parse_from(["wt", "prune", "x", "--repo", "/r", "-y"]).is_ok());
    }
}
