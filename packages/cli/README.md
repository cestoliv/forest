# wt

`wt` manages git worktrees across your repos and starts AI agents in them. It also runs a
Todoist queue: a task labelled **Agent Ready** gets its own worktree and agent, and the worktree
goes away once its pull request merges.

- `wt`: one screen with your worktrees, the Todoist queue, the worktrees ready to prune, and a log.
- `wt watch`: the same screen, with the queue and the prune check on timers.
- `wt agent`: a new worktree with an agent already working in Orca or Zed.
- `wt prune`: removes the worktrees whose branch merged or whose pull request closed.

## Install

```sh
curl -LsSf https://github.com/cestoliv/forest/releases/latest/download/forest-installer.sh | sh
```

The installer puts `wt` in `~/.cargo/bin` for macOS (Apple silicon and Intel) and Linux (x86_64 and
arm64). To update, run `wt update`. Once a day `wt` checks for a new release in the background and
prints a line when there is one. It never installs on its own. To turn the check off, set
`WT_NO_UPDATE_CHECK=1`.

To build from source, run `cargo install --path packages/cli`. A source build cannot use
`wt update`.

Another tool, worktrunk, also ships a binary named `wt`. Keep only one of them on your `PATH`.

## Quick start

1. Add the repos you work in:

   ```sh
   wt repo add ~/dev/api
   wt repo add            # the repo that holds the current directory
   ```

2. Pick where worktrees open. Run `wt config` and set `defaults.ide` to `orca`, `zed`, or an editor
   command such as `code`.
3. Start work:

   ```sh
   wt create feat/login --repo ~/dev/api
   wt agent fix-auth "Plan the auth fix" --repo ~/dev/api
   ```

4. Run `wt` to see everything, and `wt prune` once branches merge.

`wt` only knows the repos you add. It never adds a repo on its own.

## The screen: `wt` and `wt watch`

`wt` opens the screen with both timers off. `wt watch` opens it with the queue timer and the prune
timer on. Press `t` to switch the queue timer, and `T` to switch the prune timer.

| Pane | What it shows | Keys |
| --- | --- | --- |
| `1` Worktrees | Every worktree of every repo, with `default`, `main`, `(current)` and `prunable` tags | `Enter` open, `d` delete, `c` create, `a` agent, `/` filter |
| `2` Queue | Agent Ready tasks: `ready`, `held: <reason>`, `later: <date>`, or `unrouted` | `s` start the selected task, `S` start the next one, `c` show its chain |
| `3` Prune | Worktrees the last check found, their card, and the prune log | `p` prune, `P` prune all, `x` dismiss, `b` prune a branch by name, `J` `K` scroll the log |
| `4` Log | What the queue did, and the result of each prune | `j` `k` scroll, `G` follow |

| Key, in every pane | What it does |
| --- | --- |
| `1`-`4`, `Tab`, `Shift+Tab` | Move to another pane |
| `v` | Switch between the tabs and all four panes at once |
| `w` | Resize: the arrows move a border, `Tab` takes the next one, `=` resets every size, `Enter` ends |
| `h` | Hide or show the worktrees on the default branch |
| `r` | Refresh (in Prune, check now) |
| `t`, `T` | Queue timer, prune timer |
| `?` | Help |
| `q`, `Esc` | Quit |

**Panes.** `v` shows the four panes together. The focused one has a thick border and a `▶`. Panes need
a terminal of 100x28. In a smaller one the tabs stay, the tab line says so, and the panes come back
when the terminal grows. `wt` saves the choice as `tui.panes`.

**Sizes.** Drag a border with the mouse, or press `w`, to resize the four panes, the prune log and the
prune details. The border that moves turns yellow and thick. The **Prune** tab uses the same sizes as
its pane. Each pane keeps a minimum size. The details hide when the **Prune** pane has less than 72
columns, or its list less than 10 rows. To go back to the default sizes, press `w`, then `=`, then
`Enter`. `wt` saves the sizes as shares of the screen in `~/.local/state/wt/panes.toml` when you release
the border or end `w`. A missing or invalid value there gives the default size.

**Default branch.** `h` hides the worktree that is on the default branch of its repo, and the counts
follow. The default branch is what `origin/HEAD` points at, else `base_branch` when it exists. `wt`
saves the choice as `tui.hide_default_branch`.

**Mouse.** Click a tab, a pane, a row, a key at the bottom, a timer, or a choice in a dialog. Drag
a border to move it. The wheel scrolls what is under the pointer. To select text, hold `Shift` while you drag. On macOS, some
terminals use `Option` (iTerm2) or `Fn` (Terminal) instead.

**Dialogs.** `←` `→` or `Tab` move between the choices, and `Enter` takes the marked one. `y`, `n` and
`Esc` answer at once. Every question of a prune starts on "no". Long details scroll with `↑` `↓`.

**Prunes.** The prune check runs every `watch.prune_every` (5 minutes by default), even while a question
waits on screen. It only lists candidates. Each removal needs your confirmation. Up to four prunes run
at once, and you can start more or use the rest of the screen meanwhile. One failure does not stop the
others. The prune log shows each step and each line of output with the prune it belongs to, and follows
the new lines until you scroll up. After the last prune of a repo, `wt` fast-forwards its main worktree.

**Quit.** When prunes or an agent start still run, `q` cancels the open questions, waits for the running
work, and then quits. `Esc` stays. A second `Ctrl-C` quits at once: git still ends a removal it started,
and a worktree that was not at that step stays.

`s` and `S` start a task now: they skip the usage gate and the worktree caps, but keep the routing
rules and the labels.

For a server or a launchd job, run `wt watch --headless`. It logs to stderr and to the log file, and
never asks anything. It starts agents and logs the prune candidates, but never removes a worktree.
`--no-dispatch` and `--no-prune` turn off one of the two jobs. Only one watcher can start agents at a
time.

## Create: `wt create [branch] [--repo <path>] [--ide <ide>]`

`wt create` asks for the repo and the branch name, creates the worktree next to the repo
(`<repo>-<branch>`, with `/` replaced by `-`), runs the repo's `setup_commands`, and opens it.

- The branch is created from `base_branch` (default `origin/main`), after a fetch.
- A name git would refuse, such as `fix login 12:30`, becomes a valid one (`fix-login-12-30`). `wt`
  prints the name you got.
- When the worktree already exists, `wt` offers to open it.
- Without a terminal, pass `--repo`: the repo picker needs one.

## Agent: `wt agent <branch> <prompt> [--mode <mode>] [--model <model>] [--repo <path>] [--ide <ide>]`

`wt agent` creates the worktree, then starts the agent with the prompt.

- **Orca** (`ide = "orca"`): `wt` runs `orca agent launch` with the agent named by the first word of
  `agent_command`, the prompt, and the model. Orca takes the permission mode from its own agent
  settings. `orca_surface` picks a `terminal` or a `chat`.
- **Zed** (`ide = "zed"`, macOS): `wt` writes a task to `.zed/tasks.json`, binds
  `agent_trigger_chord` in your Zed keymap once, opens Zed, and presses the chord. The first run asks
  for the Accessibility permission (System Settings, Privacy and Security, Accessibility, for your
  terminal).
- **Any other editor**: `wt` opens the worktree and says that it cannot start the agent.

`--mode` is a Claude Code permission mode: `default`, `acceptEdits`, `plan`, `auto`, `dontAsk` or
`bypassPermissions`. `--model` is passed as `--model`. Both default to `agent_mode` and
`agent_model`.

When the worktree already exists and no one can answer, `wt agent` starts the agent in it.

## Prune

### `wt prune [--dry-run] [--no-pull] [-y]`

`wt prune` checks every worktree except the main ones, and offers each one that matches a signal, in
this order:

1. **Merged by patch**: every commit of the branch is in the base branch (a squash or a rebase).
2. **Fast-forward merged**: the branch has no commit of its own, the worktree is clean, and the
   branch was pushed.
3. **PR merged**: GitHub or GitLab reports a merged pull request into the base branch, and no open
   one. This catches a squash the forge rebased.
4. **PR closed**: the pull request closed without a merge.

The pull request signals use `gh` or `glab`, picked from the remote URL. Without them, `wt` uses git
only.

Each candidate shows a card (reason, pull request, commits, path, uncommitted files) and asks before
it removes anything. A removal:

1. stops the worktree's Orca terminal,
2. runs `teardown_commands`,
3. offers to kill the processes that run from the worktree (a dev server, a watcher),
4. removes the worktree, and offers a force removal when git refuses (submodules, a lock,
   uncommitted changes).

`wt` never deletes the branch. After the removals it fast-forwards the main worktree of each repo it
touched, unless you pass `--no-pull`. `--dry-run` lists the candidates and removes nothing. `-y`
answers yes to every question except the force removal: a worktree that needs one stays, so `-y`
never discards work.

### `wt prune <branch> [--repo <path>] [-y]`

Removes the worktree of one branch, merged or not. When the branch matches no signal, `wt` says why
(unique commits, never pushed, an open pull request, uncommitted changes) and the question defaults
to No. When several repos have the branch, pass `--repo`.

### `wt prune --self [-y]`

Removes the worktree that holds the current directory. `wt` stops its Orca terminal last, because
that terminal can be the one running the command. Your shell is then in a deleted directory: run the
`cd` command that `wt` prints.

### Todoist finish

When a pruned branch came from the queue (its name ends with the task id) and its pull request
merged, `wt` completes the task, comments the pull request link, marks the tasks listed in its
`next:` line as Agent Ready, and closes its `epic:` task once nothing open belongs to the epic.

## The Todoist queue

Add a `[todoist]` table to turn the queue on. `wt` reads the token from `TODOIST_API_TOKEN`, or
runs `token_command` and reads its output. The config file never holds the token.

```toml
[todoist]
token_command = "security find-generic-password -s todoist -w"
branch_prefix = "agent/"
prompt_template = "Let's tackle this task {{url}}"
max_worktrees = 6

[todoist.labels]
ready = "Agent Ready"
working = "Agent Working"
error = "Agent Error"

[todoist.max_worktrees_per_repo]
"~/dev/api" = 3

[[todoist.rules]]
project = "Work"            # a project name or id
labels = ["backend"]        # the task needs every label
path = "~/dev/api"
ide = "orca"                # optional
prompt_template = "Fix {{url}}: {{title}}"   # optional
```

Each tick (every `watch.poll_every`) starts at most one task:

1. It reads the Agent Ready tasks that are not Working or in Error, oldest first.
2. A task with a due date waits until that date. A date without a time means local midnight.
3. The usage gate (see the next section) can hold every task.
4. The first rule that matches the task's project and labels picks the repo. A task that no rule here
   matches stays as it is in Todoist, because another computer can own it. The queue shows it as
   `unrouted`.
5. A worktree cap can hold the task. The next due task routed elsewhere can still start. A task whose
   branch already has a worktree is never held: it reuses the worktree.
6. `wt agent` runs. On success the task moves from Agent Ready to Agent Working. On failure it gets
   Agent Error and a comment with the output.

To retry a task in error, remove its Agent Error label.

Prompt placeholders: `{{url}}`, `{{title}}`, `{{id}}`, `{{description}}`, `{{project_id}}`.

`wt queue` lists the queue and the repo of each task (`--json` for scripts). `wt queue start [<id>]`
starts the next due task, or the given one, now.

### Chains and orphans

`wt chain <task>` shows the `next:` tree of an epic or a chain, with the status of each task, and
says whether the chain is complete. `<task>` is the epic, any task of the chain, or a task URL. It
also lists the problems: a `next:` id that does not exist, a task done before the task that names
it, and an open task that nothing will start. In the TUI, `c` on the **Queue** pane prints the chain
of the selected task to the log.

```
Epic: ○ waiting Login  6cFvM833Wp4whXXW
✓ done    Add the form  6cFvM833Wp4whAAA
├─ ▶ working Call the API  6cFvM833Wp4whBBB
│  └─ ○ waiting Write the docs  6cFvM833Wp4whDDD
└─ ● ready   Add the tests  6cFvM833Wp4whCCC
1 of 4 done. The chain is not complete.
```

`wt tasks` lists the Agent Ready tasks no one started, the Agent Error tasks, and the orphans: open
tasks of a routed project with no agent label, that no task names in `next:`, and that are not an
epic or a parent. `--ready`, `--error` and `--orphan` pick the lists, and they combine. `--json`
prints one array per list.

## The usage gate

Before it starts a task, `wt` reads your Claude subscription usage from the endpoint that Claude
Code's `/usage` reads, with the token Claude Code stores. When it cannot read the usage, it starts the
task anyway.

- **Weekly reserve**: `daily_reserve_percent` for each day left to the weekly reset stays free for
  your own work. The gate loosens as the reset nears.
- **5-hour ceiling**: no task starts while the 5-hour window is at `session_max_percent` or more.
- **Night**: inside `usage.night.hours` the night thresholds apply, and a task only starts when its
  5-hour window closes before `morning_guard_hour`. Remove `[usage.night]` for one regime all day.
- **Before the reset**: inside `pre_reset_hours` of the weekly reset, only a spent weekly limit holds
  tasks, and both caps grow by `pre_reset_bonus_worktrees`.

Set `usage.enabled = false` to turn the gate off.

## Configuration

The config is `~/.config/wt/config.toml` (`wt config --path`). `wt config` opens a form that saves
each change at once and keeps your comments. `wt config --edit` opens the file in `$EDITOR`, which you
need for per-repo overrides and routing rules. `wt config --show` prints the config with every
default filled in. A key `wt` does not know is an error.

```toml
repos = ["~/dev/api", "~/dev/web"]

[defaults]
worktree_path = "../"            # where worktrees go, from the repo root
base_branch = "origin/main"
setup_commands = ["npm ci"]      # run in a new worktree
teardown_commands = []           # run before a removal
ide = "orca"                     # orca, zed, or an editor command
ide_open_args = ["-n"]           # for an editor command
agent_command = "claude"
agent_trigger_chord = "ctrl-shift-cmd-c"   # Zed only
agent_mode = "default"
agent_model = ""
orca_surface = "terminal"        # or chat

[repo."~/dev/web"]               # per-repo overrides of any [defaults] key
setup_commands = ["pnpm install"]

[watch]
prune_every = "5m"
poll_every = "10m"

[tui]                            # wt saves these when you press v or h
panes = false
hide_default_branch = false
```

`setup_commands`, `teardown_commands` and `agent_command` accept `{{branch}}`, `{{project}}` (the
repo directory name), `{{path}}` (the worktree) and `{{repo_root}}`. `agent_command` also accepts
`{{prompt}}`. Values are shell-quoted. An unknown placeholder stays as it is.

## Other commands

- `wt repo add [path]`, `wt repo rm <path>`, `wt repo ls`: the repos `wt` knows.
- `wt count [--json]`: the number of worktrees, in total and per repo. Main checkouts do not count.
- `wt logs`: follows `~/.local/state/wt/wt.log`.
- `wt skill`: prints the agent-facing guide.
- `wt completions <shell>`: prints shell completions, for example
  `wt completions zsh > ~/.zfunc/_wt`.

## License

MIT
