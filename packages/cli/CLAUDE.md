# CLAUDE.md

Guidance for work in `packages/cli`: the `wt` CLI, one Rust package (`forest`, lib + bin `wt`).
User docs are in `README.md`. The agent-facing guide is `SKILL.md`, embedded with `include_str!` and
printed by `wt skill`. Update both when a command, flag or config key changes.

## Commands

Run from `packages/cli/`:

```sh
cargo build
cargo nextest run                       # every test, about 15 s
cargo clippy --all-targets -- -D warnings
cargo fmt --check
cargo deny check                        # licenses, advisories, sources
cargo insta review                      # after a snapshot changed
```

CI runs the first four on ubuntu and macos (Intel), and `cargo deny` in its own job. Exceptions to a lint
use `#[expect(lint, reason = "...")]`. Tests may `unwrap` (`clippy.toml`).

## Layout

| Module | Role |
| --- | --- |
| `main.rs` | Builds the tokio runtime, runs `lib::run`, prints `error: {err:#}`. `shutdown_background` so a worker blocked on git or a dialog cannot hold the exit. |
| `lib.rs` | Dispatches the commands, prints the daily update notice. |
| `cli.rs` | clap derive structs only. |
| `config.rs` | Serde structs (`deny_unknown_fields`), defaults, `effective(repo)` merge, validation, `ConfigDoc` (toml_edit, keeps comments, validates before it saves). |
| `ui.rs` | The `Ui` trait: how a flow talks to whoever runs it. `CliUi` (dialoguer), `HeadlessUi` (never prompts), `RecordingUi` (tests, and the dispatcher's captured output). |
| `exec.rs` | Runs a program with an optional timeout that kills the whole process group. |
| `git.rs` | Every git call. Porcelain formats. Each prune signal fails closed. |
| `template.rs` | `{{name}}` expansion with shell quoting, agent command line. |
| `launcher/` | `Launcher` trait (`open`, `start_agent`), with `orca.rs`, `zed.rs` and `editor.rs`. `for_ide` picks one by name. |
| `worktree.rs` | The create and agent flows. |
| `forge.rs` | `gh` / `glab` pull request lookup. |
| `procs.rs` | Finds and kills processes that run from a worktree. |
| `prune.rs` | The four signals, the card, the delete flow, pull main, `prune <branch>`, `prune --self`. |
| `todoist.rs` | REST v1 client (`Api` trait, ureq), task fields, finish after prune. `fake::FakeApi` for tests. |
| `chain.rs` | `wt chain` (the `next:` tree, its problems) and the lists of `wt tasks` (orphans). |
| `dispatch.rs` | Routing, due gate, caps, one tick, `queue start`, the watcher lock. |
| `usage.rs` | Claude usage fetch and the gate. |
| `watch.rs` | Headless watch loop and the log file. |
| `update.rs` | `wt update` (axoupdater) and the daily notice. |
| `tui/` | `app.rs` (model, pure `update`), `layout.rs` (where everything goes, for the draw and the mouse), `view.rs` (pure draw), `log.rs` (a log pane), `sizes.rs` (the pane sizes and their state file), `jobs.rs` (`ChannelUi`, the prune jobs), `terminal.rs` (raw mode, mouse, panic hook), `mod.rs` (loop, effects), `config.rs` (the config form). |

Library code is synchronous. The TUI runs it in `spawn_blocking` and gets the result back as an
`Action`.

## The TUI

- TEA: `update(&mut App, Action, now) -> Vec<Effect>` is pure and unit-tested. `view(&App, frame, now)`
  is pure and snapshot-tested with `TestBackend` + insta.
- One `tokio::select!` loop over input events, effect results, the poll timer, the prune timer and a
  1 s redraw. Input comes first, and one frame takes in every waiting result, so a flood of output
  redraws once. `EventStream` has its own task: polled without waiting, it loses its wake-up. Timers
  use `MissedTickBehavior::Skip`. `poll_in_flight` and `prune_in_flight` stop a slow pass from
  doubling.
- Flows ask questions through `ChannelUi`: a question becomes an `Action::Ask(Dialog)` with a
  `std::sync::mpsc::Sender` for the answer, and the worker thread blocks on the receiver. The loop
  never blocks, so a prune pass runs while a dialog waits. A dropped sender reads as a cancel.
- `ui.note` (the prune card) and the warnings since the last question are the details of the next
  one. Each worker holds its own, or two prunes would swap their cards.
- `layout::screen` is the only place that computes positions. `view` draws from it and `on_mouse`
  tests against it. A `Chip` is a text that stands for a key: a click presses that key.
- `layout::cut` is the only place that splits panes. It applies the limits at each draw and leaves the
  stored share alone, so a size comes back when the terminal grows again. The sizes are in
  `panes.toml` in the state directory, not in the config: one invalid config value fails the whole load.
- A drag and the resize keys (`w`) save once, when they end. `App::save_sizes` runs one save at a time.
- A dialog pins its question and its choices to the bottom. Only the details above them scroll. The
  layout wraps the text itself: a height guessed from the text length is short when words wrap.
- Create, agent and the queue starts run one at a time (`busy`). Prunes are jobs: each has its own
  worker, 4 hold a slot at once (`Slots`), and a job that waits for an answer gives its slot back.
- A worktree has one job at a time (`App::prune`), and `prune::delete` claims the path as well.
- The first question of a job carries its batch: a cancel ends the rest of a "prune all".
- A confirm takes no answer for its first 250 ms, and waits while the user types a filter. It can
  appear under a key that is already pressed.
- Lists keep the selected item, not the selected index (`App::change`): a prune removes rows while
  the user reads.
- A quit waits for `App::work`. It drops the open questions, which the workers read as a cancel.
- `Finish` sends an effect's completion action on drop, so an error or a panic still clears
  its marker. A stuck marker stops a timer, or the quit, for the session.
- The panic hook restores the terminal only for a panic on the UI thread. The app outlives a worker.
- Prune re-checks each candidate before the delete: a scan can be minutes old.
- The create and agent wizards are the CLI flows themselves, answered through dialogs.
- Lines from a prune go to the prune log with their tag, and its result also to the main log. Lines
  from other flows go to the main log. All go to the log file, never to stderr: the TUI owns the
  screen.

## Prune

- Signal order: patch (`git cherry`, all `-`), fast-forward (no unique commits **and** clean **and**
  pushed), PR merged, PR closed. The offline signals come first so the forge call is skipped. The
  clean and pushed conditions keep a fresh worktree with only uncommitted work from matching.
- The forge query filters by the **local** base name (`main`) as the PR target: no signal checks
  ancestry, so a branch merged into another base would otherwise read as merged here.
- An open PR vetoes both PR signals. A reused branch with a new open PR is in review. An unknown
  state (glab `locked`) reads as open.
- `git fetch` honours the user's `fetch.prune`. With pruned refs and forge delete-on-merge, the
  ref-gated signals fail closed and prune under-reports.
- `scan` checks 6 worktrees at a time and hands each match to the caller at once, so the first
  confirm shows while the other checks run. Returning false stops the hand-over.
- The delete flow stops Orca **before** teardown and removal: a live PTY in the worktree makes
  removal fail. `orca terminal stop` is synchronous, so no wait is needed. `prune --self` stops Orca
  **last** instead, because that terminal can run `wt` itself.
- Removals in one repo run side by side: git takes no repo lock for them. Fetch, pull and
  `worktree prune` go through `git::git_write`: one at a time per repo, with a retry when another
  process holds the lock.
- The process scan matches the command line, not the cwd: a cwd does not block a delete, and it also
  matches idle shells. The path must start an argument (after a space, `=` or a quote). Both the
  registered and the canonical path match. `wt`'s own pid and its ancestors never match. A process
  that writes into the directory during removal leaves a half-deleted orphan (`Directory not empty`),
  which the force retry finishes.

## Orca

- `orca` is a bash wrapper that execs the real binary. A timeout must kill the process group
  (`exec.rs`), or the grandchild keeps the pipe open well past the bound.
- `terminal create --focus` times out. Open with `terminal create`, then a best-effort
  `terminal switch`. `agent launch --focus` works.
- Orca reports errors in the `--json` stdout (`error.code`, `error.message`), with an empty stderr.
- `selector_not_found` on launch usually means the repo hides external worktrees. That setting is UI
  only: no CLI, and Orca rewrites its state file within seconds. Print the hint, never patch the file.
- `agent_session_operation_unknown`: the agent may already run. Print Orca's recovery command, never
  retry as a fresh launch.
- Never use `orca worktree rm`: it also deletes the git worktree and the directory.
- Stop is silent and bounded (5 s): it probes `orca status` and never opens Orca.

## Zed

- The agent runs as a `.zed/tasks.json` task, triggered by a keymap chord through osascript.
- Over SSH, osascript cannot reach the GUI (`-1712`). `wt` hands the keystroke to a helper started
  with `open -a Terminal` in the user's session, which writes its result to a polled file.
- JSONC edits go through the jsonc-parser CST, so the user's comments survive.

## The queue

- A task no rule routes is never written: another computer can own it. Agent Error is for a routed
  task that failed. A failed project read ends the tick, or name rules would match nothing.
- Labels are names, not ids. A rule's `project` matches the project id or name.
- A cap never holds a task whose branch already has a worktree: `wt agent` reuses it.
- `tick` reads each repo's worktrees once (a memoised reader), and makes no usage call when no task
  is due.
- A failure to read the usage opens the gate: an expired token must not freeze the queue.
- Due dates without a zone are local time. An unparseable due date counts as due.
- `wt watch` holds `watch.lock` (an flock, freed when the process dies) so one watcher runs per
  machine. Plain `wt` takes it only when it starts with the queue timer on. Turning the timer on
  with `t` takes no lock, which is safe: `dispatch.lock` keeps a task from starting twice.
- Every `tick` and `queue start` holds `dispatch.lock` for its whole run. Without it, a poll and
  a forced start pick the same task, because the label changes only after the agent starts.

## Tests

- Unit tests sit next to the code. Integration tests (`tests/*.rs`) run the binary through
  `tests/common/mod.rs`: a temp `HOME` and `XDG_*`, `GIT_CONFIG_GLOBAL=/dev/null`, fixed authors and
  dates, and fake `orca`, `gh` and `glab` scripts on `PATH` that log their argv.
- Fixed commit dates make a plain `git cherry-pick` reproduce the exact same commit. Use
  `cherry-pick -x` to build a branch merged by patch.
- Todoist and the usage endpoint run against `mockito`. `WT_TODOIST_URL` points the client at it.
- No test reaches a real service. In unit tests, `orca::stop` and the log file do nothing.

## Release

- `dist-workspace.toml` at the repo root points dist at this package. `.github/workflows/release.yml`
  is generated by `dist generate`: do not edit it by hand.
- A version bump in `Cargo.toml` that reaches `main` makes `release-cli.yml` dispatch the release
  for `v<version>`. A tag pushed with `GITHUB_TOKEN` would not trigger the workflow.
- `release-cli.yml` then watches the release run. When the run fails, it reruns the failed jobs,
  three attempts in total. GitHub can fail to give a job a macOS runner: the job shows "not acquired
  by Runner of type hosted" and is cancelled after about 15 minutes. That limit is GitHub's, so no
  `timeout-minutes` changes it. A rerun keeps the jobs that passed.
- Both Apple targets build on `macos-15-intel`, set in `[dist.github-custom-runners]`. That runner
  cross-compiles `aarch64-apple-darwin`, so no CI job runs the arm64 binary. Every arm64 label
  (`macos-14`, `macos-15`, `macos-latest`) uses one pool, which often has no free runner. GitHub
  retires the Intel images in 2027: move both targets, and the `cli` job of `ci.yml`, before then.
- To test the release build of a branch, run `gh workflow run release.yml --ref <branch> -f tag=dry-run`.
  It uploads the archives to the run and publishes nothing.
- When the three attempts fail, run `gh run rerun <run> --failed`. The error in the `Release wt`
  run names the run. To start over, rerun `Release wt`: it starts a new release run when the tag
  has no GitHub Release.
- To change the release, change `[dist]` in `dist-workspace.toml`, run `dist generate`, and commit
  both. CI does not run `dist generate --check`, so run it before you push.
- `wt update` reads the install receipt, which dist names after the package (`forest`).
