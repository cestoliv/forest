---
name: wt-worktree-manager
description: Use the wt CLI to create git worktrees, start AI agents in them, prune merged worktrees, and run the Todoist agent queue. Use when the user asks to manage worktrees, start an agent on a branch, remove a finished worktree, or configure wt.
---

# wt: git worktrees and AI agents

`wt` creates git worktrees across the repos in its config, starts AI agents in them (Orca or Zed),
removes the worktrees whose branch merged, and runs a Todoist queue that starts agents for tasks
labelled Agent Ready.

## Rules for agents

- You have no terminal for prompts. Pass `--repo <path>` to `wt create` and `wt agent`, and `-y` to
  `wt prune <branch>` and `wt prune --self`. A command that needs an answer without a terminal fails
  and names the flag to pass.
- `wt` and `wt watch` open a full-screen TUI. Do not run them. Use `wt watch --headless` for a
  long-running watcher.
- Messages go to stderr. Data (`wt count --json`, `wt queue --json`, `wt tasks --json`, `wt chain --json`,
  `wt config --path`) goes to
  stdout.
- `wt` only knows the repos in its config. Add one with `wt repo add <path>`.

## Commands

### `wt create [branch] [--repo <path>] [--ide <ide>]`

Creates `<parent of repo>/<repo>-<branch>` (`/` in the branch becomes `-`) from `base_branch` after a
fetch, runs `setup_commands`, and opens it in the configured IDE. An invalid branch name is repaired
(`fix login` becomes `fix-login`). On an existing worktree without a terminal it fails with
`Worktree path already exists`.

### `wt agent <branch> <prompt> [--mode <mode>] [--model <model>] [--repo <path>] [--ide <ide>]`

Creates the worktree (or reuses an existing one) and starts the agent with `<prompt>`.

- `ide = "orca"`: `orca agent launch` with the agent named by the first word of `agent_command`.
  Orca takes the permission mode from its own settings.
- `ide = "zed"` (macOS): a `.zed/tasks.json` task triggered by a keyboard chord. Needs the
  Accessibility permission.
- Any other `ide`: opens the worktree without an agent.
- `--mode`: `default`, `acceptEdits`, `plan`, `auto`, `dontAsk`, `bypassPermissions`. An invalid mode
  fails before anything is created.
- Exit code 0 even when the agent did not start. Read stderr for `✓` or `⚠` lines.

### `wt prune [--dry-run] [--no-pull] [-y]`

Removes every worktree (never a main one) whose branch is merged by patch, fast-forward merged and
pushed, has a merged pull request and no open one, or has a closed pull request. One confirmation
each. Without a terminal and without `-y`, it prints `Prune cancelled.` and removes nothing. Use
`--dry-run` to list the candidates. After removals it fast-forwards each affected repo's main
worktree unless `--no-pull`.

### `wt prune <branch> [--repo <path>] [-y]`

Removes the worktree checked out on `<branch>`, merged or not. When the branch matches no merge
signal, `wt` prints why and the question defaults to No (`-y` still removes it). Fails when no
worktree has the branch, when it is a main worktree, or when several repos have it and `--repo` is
missing. The branch itself is never deleted.

### `wt prune --self [-y]`

Removes the worktree that holds the current directory. Use it as the last step of a task that runs
inside its own worktree. `wt` moves to the repo root, keeps its own process tree out of the process
kill, and stops the worktree's Orca terminal last, so the command can run from that terminal. With
`-y`, a worktree that has uncommitted changes stays: commit or discard them first.

A removal stops the Orca terminal, runs `teardown_commands`, offers to kill processes that run from
the worktree, then removes it, with a force retry for submodules, locks and uncommitted changes. `-y` skips the force retry. When
the branch came from the Todoist queue and its pull request merged, `wt` completes the task.

### `wt queue [--json]` and `wt queue start [<task-id>]`

`wt queue` lists the Agent Ready tasks with their due state and routed repo. `wt queue start` starts
the next due task, or the given one, now. It skips the usage gate and the worktree caps, and keeps
the routing and the labels. A task that no rule of this computer routes shows as `unrouted` (`repo` is
null in the JSON) and is never changed, because another computer can own it. Both need a `[todoist]` table and `TODOIST_API_TOKEN` or
`todoist.token_command`.

### `wt chain <task> [--json]`

Shows the `next:` tree of an epic or a chain, with the status of each task (done, working, ready,
error, waiting), and says whether the chain is complete. `<task>` is an epic, any task of the chain,
or a task URL. It lists the problems: a `next:` id that does not exist, a task done before the task
that names it, and an open task with no Agent Ready label that no task names. Use it to confirm that
an epic is done. Completed tasks older than 89 days show only through a `next:` link.

### `wt tasks [--ready] [--error] [--orphan] [--json]`

Lists the Agent Ready tasks no one started, the Agent Error tasks, and the orphans. An orphan is an
open task of a project that a `[[todoist.rules]]` entry routes, with no Ready, Working or Error label,
that no task names in `next:`, and that is not an epic or a parent. The flags combine. No flag lists
all three. `--json` prints an object with one array per list (`ready`, `error`, `orphan`).

### `wt watch --headless [--no-dispatch] [--no-prune]`

Polls the queue every `watch.poll_every` and starts at most one agent per tick. Leaves the unrouted
tasks alone. Checks for prune
candidates every `watch.prune_every` and logs them. It never removes a worktree. Logs go to stderr
and `~/.local/state/wt/wt.log`. One watcher per machine (a lock file).

### Other commands

- `wt repo add [path]` (default: the repo of the current directory), `wt repo rm <path>`,
  `wt repo ls`.
- `wt count [--json]`: `{"total": N, "repos": {"<repo directory name>": N}}`. Main checkouts do
  not count.
- `wt config --path`, `wt config --show` (merged config), `wt config --edit` (`$EDITOR`). Plain
  `wt config` opens a form and needs a terminal.
- `wt logs`, `wt update [--check]`, `wt completions <shell>`, `wt skill`.

## Configuration

`~/.config/wt/config.toml`. Unknown keys are errors. Durations read like `"5m"`.

```toml
repos = ["~/dev/api"]

[defaults]
base_branch = "origin/main"
ide = "orca"
agent_command = "claude"
setup_commands = ["npm ci"]
teardown_commands = []

[repo."~/dev/api"]          # overrides any [defaults] key for one repo
setup_commands = ["pnpm install"]

[watch]
prune_every = "5m"
poll_every = "10m"

[tui]                       # the look of the screen, also set by its v and h keys
panes = false               # every tab at once, as panes
hide_default_branch = false # leave out the worktrees on the default branch
                            # pane sizes are not config: ~/.local/state/wt/panes.toml

[todoist]                   # optional: turns the queue on
token_command = "security find-generic-password -s todoist -w"

[[todoist.rules]]
project = "Work"            # project name or id
labels = ["backend"]        # optional, all required
path = "~/dev/api"
```

`setup_commands`, `teardown_commands` and `agent_command` expand `{{branch}}`, `{{project}}`,
`{{path}}` and `{{repo_root}}`. `agent_command` also expands `{{prompt}}`. Values are shell-quoted.

## Common workflows

```sh
# Start an agent on a new branch of a known repo
wt agent fix-auth "Plan the auth fix, then implement it" --repo ~/dev/api --mode plan

# At the end of a task, from inside its worktree
wt prune --self -y

# Remove one finished branch's worktree
wt prune fix-auth --repo ~/dev/api -y

# See what prune would remove
wt prune --dry-run
```
