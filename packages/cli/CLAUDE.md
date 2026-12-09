# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Commands

```bash
npm run dev          # Run CLI without building (tsx)
npm run build        # Compile to dist/ and chmod +x dist/wt.js dist/spawner.js
npm test             # Run all tests (vitest, single-fork, serial)
npm run typecheck    # Type-check only (tsc --noEmit)
npm run lint         # Biome lint check
npm run format       # Biome auto-format
```

Run a single test file:

```bash
npx vitest run src/wt/lib/git.test.ts
```

After building, the CLI is available as `wt` (via the `bin` field in package.json).

### CLI Usage

- `wt` — Interactive TUI for browsing and opening worktrees
- `wt create [branch]` — Create a new worktree
- `wt agent <branch> <plan_prompt> [--mode <mode>] [--model <model>]` — Create a worktree and auto-start Claude Code agent in Zed (macOS)
  - `--mode` — Claude Code permission mode: `default` (default), `acceptEdits`, `plan`, `auto`, `dontAsk`, `bypassPermissions`. When omitted, falls back to the `agent_mode` config key (which itself defaults to `default`).
  - `--model` — Model to run the agent on (e.g. `fable`, `opus`); overrides the `agent_model` config key. When omitted (and `agent_model` unset), no `--model` is passed and Claude Code uses its default. `agent_model` defaults to `''`, is per-repo overridable, and any string is accepted (no validation).
- `wt prune` — Remove all worktrees whose branch is merged into `base_branch` (per-branch confirmation; also the TUI `P` key). Afterwards fast-forwards each affected repo's main worktree (`git pull --ff-only`); `--no-pull` opts out (CLI-only — the TUI `P` key always pulls)
- `wt prune --watch [--interval <minutes>]` — Prune, wait, prune again until Ctrl-C. The wait is `auto_refresh_minutes` unless `--interval` overrides it
- `wt prune <branch> [--repo <path>] [-y]` — Remove the worktree checked out on `<branch>`, merged or not. Unflagged branches get the reasons and a default-No confirmation; `-y` skips every prompt; `--repo` disambiguates when several repos match
- `wt count` — Print the total number of worktrees plus a per-repo breakdown (main checkouts excluded, every registered repo listed even at `0`)
- `wt config [--path]` — Open config file or print its path
- `wt skill` — Print the bundled SKILL.md

## Distribution

The package is published to npm as **`@cestoliv/forest`** (scoped, public —
`publishConfig.access: public`). The CLI command stays `wt` (from the `bin`
field key, independent of the package name); the same package also ships the
`agent-spawner` bin (see `## agent-spawner` below).

- `dist/` is **gitignored** (not committed). The `files` field ships `dist/`
  and `SKILL.md`. `prepublishOnly` runs `npm run build` so the published
  tarball always contains a fresh build.
- **Do not install from the git URL** (`npm install -g github:...`). It is
  broken on npm 11.x: npm symlinks the package to an ephemeral clone cache it
  then deletes (open upstream bug npm/cli#8440, #2084, #1865). Registry
  installs use a completely different path and are unaffected.
- **Do not add a `prepare`/`prepack`/`postinstall` script.** Use
  `prepublishOnly` (publish-only, never runs on install) for build-on-publish.

CI and publishing are now handled by the root-level, path-aware workflows —
see the root `CLAUDE.md`'s "Release model" for the full description
(`.github/workflows/ci.yml` gates PRs/`main` for the areas that changed;
`.github/workflows/publish-cli.yml` publishes `packages/cli` to npm on push to
`main`, plus the `publish-dev` PR-label prerelease flow).

CLI version: `src/wt/cli.ts` uses `__VERSION__`, injected at build time by
`tsup` (`define`) from `package.json` `version` (declared in
`src/globals.d.ts`). Never hardcode the version; `wt --version` always
reflects the published version (prereleases included, since `prepublishOnly`
builds after `npm version`). Similarly, `__WT_SKILL__` is injected from
`SKILL.md` at build time and used by the `wt skill` command.

Publishing uses **npm Trusted Publishers (OIDC)** — no `NPM_TOKEN` secret.
The workflow grants `id-token: write` and uses Node 24 (npm ≥ 11.5.1 required;
provenance is automatic for this public repo/package). A trusted publisher must
be configured on the package's npmjs.com settings (org `cestoliv`, repo
`forest`, workflow file `publish-cli.yml`). Because that page only exists once
the package does, the **first publish is a one-time manual bootstrap**
(`npm publish --access public` after `npm login`); all later publishes are
tokenless via the workflow.

## Linting & Formatting Rules

Biome is the sole linter/formatter. Key style: single quotes, 2-space indent, trailing commas (all). Both `npm run lint` and `npm run build` must pass cleanly before any work is considered done. After code changes, always run `npm run lint` and `npm test`, then `npm run build` so the user can immediately test with the `wt` CLI.

## Architecture

### Entry point & commands

`src/wt/cli.ts` registers Commander commands and uses **dynamic imports** for each:

- `wt` (default, no subcommand) → `src/wt/commands/list.ts` — interactive TUI.
  The `C` (create) and `A` (agent) shortcuts are back-navigable wizards via
  `runWizard` (a generic array-of-steps + index runner in `tui.ts`: each step
  resolves `true` to advance or `false` to step back one; cancelling the first
  step aborts to the list). The shared `buildWorktreeSteps(store, state)` helper
  supplies the leading steps — it **always** pushes `runRepoPicker` then
  `runBranchInput`, writing into a mutable `state` object (`state.pickedRepo`
  starts undefined and is only set by the picker). `onCreate` runs just those
  steps; then calls `createWorktree(branch, { repoRoot: pickedRepo })`. `onAgent`
  appends two more steps — `clack.text` (plan) and `clack.select` (permission
  mode from the exported `VALID_MODES`, preselecting the picked repo's effective
  `agent_mode`; skipped when the picked repo's `ide` is `orca`, whose agent
  takes its mode from Orca's agent args) — for **worktree → plan → mode**, then calls
  `createAgentWorktree(branch, plan, { repoRoot: pickedRepo, mode })`. Both pass
  the resolved repo as `repoRoot` (not `cwd`) and the branch explicitly so
  `prepareWorktree` skips its own picker and only handles create + the
  existing-worktree prompt. Steps preserve entered values (pickers take an
  optional initial value; clack uses `initialValue`). After create/agent the
  list refreshes in place and stays open (the `refreshItems` handler re-runs
  `prepareListItems`); only `Enter` (open) and `Q`/`Esc` exit.
  `list.ts` also owns the shared delete/prune logic as reusable exports:
  `deleteWorktree` (single-worktree confirm → best-effort `stopOrcaWorktree`
  (`lib/orca.ts`) → `teardown_commands`, template-expanded via `template.ts`
  from the worktree item → `removeWorktree` → force-confirm on submodule/dirty
  errors; backs both the TUI `D` key and prune). The Orca stop runs **before**
  teardown and git removal (a live agent PTY inside the worktree makes removal
  fail "busy"), is attempted for every deletion (there is no per-worktree `ide`
  to gate on), and is wrapped in a try/catch so Orca can never block a delete.
  After teardown, `lib/processes.ts` `findWorktreeProcesses` lists the processes whose
  command line runs code from the worktree (a dev server, a watcher, esbuild),
  and `deleteWorktree` offers to kill them (`killProcesses`: SIGTERM, then
  SIGKILL after 2s). Such a process writes into the directory while git deletes
  it: git then fails with `Directory not empty`, unregisters the worktree
  anyway, and leaves a half-deleted orphan. It matches the command line, not
  the cwd, because a cwd does not block a delete and also matches idle shells
  and the shared browser daemon. The path must start an argument (after a
  space, `=` or a quote), and both the registered and the resolved path match.
  It excludes `wt`'s own pid and its ancestors.
  `forceReason` also maps `Directory not empty` to a force retry, which
  `rmSync`s the orphan (with `maxRetries`) and runs `git worktree prune`.
  `deleteWorktree` funnels its three success paths (normal removal + the two
  force fallbacks) through one `reportRemoved` helper (green `✓ Removed` line).
  It resolves `'removed' | 'declined' | 'cancelled'`: a clack cancel (Ctrl-C)
  at **any** of its prompts is `'cancelled'`, distinct from a No, so prune can
  stop at once. A removal git refused is `'declined'`. The TUI `D` handler maps
  it back to a boolean. Its optional `details` (a `PruneMatch`) replaces the
  one-line first prompt with the prune card (`formatPruneCard`, shown with
  `clack.note`) and the question `Remove this worktree?`. `D` passes none, so it
  keeps the short prompt.
  It does **not** print the "your shell is now in a gone directory" hint —
  mid-delete that would be repainted over by the TUI's next render. Instead each
  entry point calls the exported `warnIfCwdRemoved(cwd, suggestion?)` once, at
  the end, when control returns to the shell: `runList` after
  `runInteractiveList` resolves (terminal already restored — covers `D`/`P` and
  an externally deleted cwd), and `prune.ts` after `wipeWorktrees` (**not** inside
  `wipeWorktrees`, which the TUI `P` also calls). It's existence-based (prints
  only if `cwd` is gone on disk), so it's path-independent, and suggests the
  nearest surviving ancestor when no explicit target is given.
  The pure `selectWipeCandidates(items)` excludes the **main and detached**
  worktrees (both path-independent). The current worktree is deliberately
  **not** excluded, so prune behaves the same regardless of launch directory —
  `removeWorktree` still hard-refuses the main worktree and the per-branch
  confirm is the guard.
  `buildPrunePredicate(store, deps?: Partial<PruneDeps>)` returns an **async**
  check, `(wt) => Promise<PruneMatch | null>`. It uses the repo's
  `base_branch` via `getEffectiveConfig`. `PruneMatch.reason` names the signal
  that matched, in this order: `patch` (`isBranchMerged`), `fast-forward`
  (`hasNoUniqueCommits` **AND** `countDirtyFiles === 0` **AND**
  `hasRemoteTrackingRef`), `pr-merged`, `pr-closed`. The last two come from
  **one** `forge.ts` `fetchPullRequests` call, made only for a pushed branch.
  See the `git.ts` and `forge.ts` rows below for what each signal proves. The
  offline signals come first, so the forge call short-circuits away. Each
  dependency is memoised per worktree, so the dirty count and the forge answer
  are fetched once. On a match it also gathers the card data
  (`countCommitsAhead`, `lastCommitAge`, the dirty count, the PR list). A
  git-only match runs the forge query for the card only. Every
  `PruneDeps` member is injectable for tests.
  `fetchRepos(items, store)` starts one async `git fetch` per repo, all in
  parallel, and returns `Map<repoRoot, Promise<void>>` (never rejects). It skips
  repos with no matching remote (`remoteExists` guard) and warns cleanly
  (`⚠ <repo> has no "<remote>" remote — falling back to local git`) instead of
  surfacing a raw `git fetch` failure — the local-only-repo case.
  `wipeWorktrees(items, store, { fetch, pull, quiet, deps })` (the `P` key's
  `onWipe` handler) **streams**: each worktree awaits only its own repo's
  fetch, an inline pool checks `CHECK_CONCURRENCY` (6) worktrees at a time in
  `items` order, and every match goes into a queue. One consumer prompts
  (`deleteWorktree` with the card) one candidate at a time while the checks
  continue. While the queue is empty it shows a clack spinner (`Checking
  worktrees… (n/total)`), cleared before each prompt. A cancel — a
  `'cancelled'` prompt or the spinner's `onCancel` (SIGINT) — stops at once: no
  more prompts, no pull, pending results discarded. It resolves
  `{ removed, cancelled }`. The checks still in flight keep running, which is
  why the CLI `process.exit`s after a cancel. `No merged or closed worktrees to
  wipe.` prints when nothing matched, unless `quiet` (watch mode). Keep the
  queue and pool inline: no generic queue or worker-pool module.
  After a successful wipe (`removed.length > 0`), unless `options.pull` is false
  (default true), it calls the exported `pullMainWorktrees(items,
  removedRepoRoots, store, deps?)`: for each deduped affected repo root it
  resolves the main worktree (`items.find(w => w.repoRoot === repo && w.isMain)`)
  and `git pull --ff-only`s it (`pullFfOnly`) so the primary checkout picks up
  the merged changes. All guards are skip-with-reason (never throw out of the
  loop): main missing → silent skip; main not on the `base_branch` (via
  `splitBaseRef`) → dim note; dirty main (`isWorktreeClean`) → yellow warn; no
  matching remote (`remoteExists`) → dim note; else pull in try/catch (green ✓ on
  success, yellow warn surfacing git's message on failure). `pull` /
  `isWorktreeClean` / `remoteExists` are injectable (`PullDeps`) for tests. The
  `P` key always pulls (`onWipe` passes no `pull`, so it defaults true — no TUI
  opt-out); `--no-pull` is CLI-only.
- `wt create [branch]` → `src/wt/commands/create.ts`. The full create flow lives
  here as reusable exports: `prepareWorktree` (repo/branch resolution +
  worktree creation + `setup_commands`, template-expanded via `template.ts`
  before running; returns the resolved `branch` so agent/teardown flows can
  build template vars) and `openConfiguredIde` (open the
  worktree in the configured IDE + report). `prepareWorktree` takes an optional
  `repoRoot` option: when set it skips the picker; when unset the repo picker
  **always** runs (`cwd` is used only to auto-register the current repo for
  discovery, never to scope/default to it). `repoRoot` comes from either the TUI
  wizard (an already-validated picked repo) or the `--repo <path>` CLI flag
  (untrusted): it is resolved against `cwd` and validated with `getRepoRoot`, and
  a path that isn't a git repo prints `✗ <path> is not a git repository` and
  returns null; the resolved root is then `registerRepo`d for future discovery.
  The branch is prompted via the injectable `branchInput` for all paths.
  `prepareWorktree` returns a
  `status: 'created' | 'exists'` — when the path already exists as a registered
  worktree it returns early (no fetch/create) and the command prompts via the
  shared `promptExistingWorktree` (open IDE / start agent / quit; injectable for
  tests as `CreateOptions.existingWorktreePrompt`); a path that exists but is
  not a worktree is a hard error. `promptExistingWorktree` is gated on
  `isInteractive()` (`lib/interactive.ts`), not on `process.stdin.isTTY`: with
  nobody to answer it returns `'agent'` when the caller allows the agent option
  (`wt agent`, the daemon) and throws `Worktree path already exists` otherwise
  (`wt create`). `createWorktree` is
  `prepareWorktree` + (on `exists`) prompt + `openConfiguredIde`. `--ide <ide>`
  (also `CreateOptions.ide`) overrides the configured `ide` for one run
  (precedence `--ide` → `config.ide` → default `zed`); `createWorktree`
  applies it by shallow-overriding `config.ide` so the rest of the flow reads
  it uniformly. `openConfiguredIde` special-cases `ide === 'orca'`: instead of
  `spawn`ing an editor it opens the worktree via the Orca CLI (`lib/orca.ts`
  `openWorktreeInOrca` — `orca repo add` + `orca terminal create`), so it takes
  the `repoRoot` (needed by `repo add`) as a 4th argument.
- `wt agent <branch> <plan_prompt>` → `src/wt/commands/agent.ts` — the AI-first
  path. Reuses `prepareWorktree` + `openConfiguredIde` (no duplicated create
  logic) and extends them by auto-starting the configured AI agent via the
  extracted `startAgentInWorktree` helper, which **dispatches on the resolved
  `ide`** (`--ide`/`options.ide` → `config.ide` → default `zed`; applied by
  shallow-overriding `config.ide`). `ide === 'zed'` runs the macOS-only Zed
  automation (`src/wt/lib/zed.ts`); `ide === 'orca'` runs `startAgentInOrcaWorktree`,
  which hands the plan prompt to `startAgentInOrca` (Orca CLI: `repo add` +
  `agent launch --agent <first word of agent_command> --surface <orca_surface>
  --prompt <plan> [--model <model, else agent_command's --model>]`). Orca builds
  the agent CLI from its own per-agent settings, so the permission mode and the
  other `agent_command` flags do not apply there. `orca_surface` (`terminal`
  default, or `chat`) is checked with `isOrcaSurface`, which warns and falls
  back to `terminal`. Any other `ide` falls back to a plain `openConfiguredIde`
  (no agent). The Zed path template-expands `agent_command` through
  `template.ts` — passing the prepared `branch`/`repoRoot` plus the plan as
  `{{prompt}}` — and passes an `appendPrompt` flag = `!hasPromptPlaceholder(raw
  agent_command)` so a command containing `{{prompt}}` gets the prompt inline
  (not doubly appended); the pure builders (`buildAgentTask` /
  `buildAgentCommandLine`) only honour the flag. Zed also falls back to a plain
  `openConfiguredIde` when Zed/`agent_command` is unavailable. On an existing
  worktree it prompts with `promptExistingWorktree` (the agent option included)
  and reuses `startAgentInWorktree` for the "open and start agent" choice. With
  no one to prompt (`isInteractive()` false) that choice is taken automatically,
  so the daemon restarts the agent in a worktree it already made instead of
  blocking on the prompt. The Accessibility retry loop is gated the same way.
- `wt prune` → `src/wt/commands/prune.ts` — reuses `prepareListItems` (always
  across all registered repos) then `wipeWorktrees(items, store, { fetch: true,
  pull })` from `list.ts`;
  no duplicated delete logic. The pull is orchestrated inside `wipeWorktrees`.
  The `--no-pull` CLI flag (Commander
  `--no-pull` → `options.pull` false, default true) opts out of the post-prune
  auto-pull. `runPrune` resolves `true` when the user cancelled: it has printed
  `Prune cancelled.` and run `warnIfCwdRemoved`, and `cli.ts` then calls
  `process.exit(0)` so in-flight `git`/`gh` checks cannot keep the process
  alive. `--watch` runs `watchPrune(pass, minutes, sleep?, now?)`: a sequential
  `await pass(); await sleep()` loop (never `setInterval`, so passes never
  overlap and an open prompt holds the next pass). Each pass re-runs
  `prepareListItems` and calls `wipeWorktrees` with `quiet`, then the loop
  prints `Watching — next check at HH:MM (every N min). Ctrl-C to stop.`. The
  default sleeper listens for SIGINT and resolves `false`, so Ctrl-C between
  passes exits 0 instead of killing the process. The interval is `--interval`
  or the global `auto_refresh_minutes`, and must be a positive number.
  `--interval` without `--watch` and `--watch` with a `<branch>` throw. There is
  no skip list: a declined worktree is asked again on the next pass. Removes every worktree whose branch, against its
  repo's `base_branch`, satisfies any of `buildPrunePredicate`'s four signals:
  git proves the merge by patch id (squash/rebase); **or** the branch has no
  unique commits *and* the worktree is clean *and* the branch was pushed
  (fast-forward / merge-commit merge — the clean+pushed conjuncts are what keep
  a fresh worktree holding only uncommitted work from being offered); **or** the
  forge reports a merged PR/MR targeting base with none still open (a squash the
  forge rebased onto a newer base, which git cannot see); **or** its PR/MR targeting base was closed
  without merging (dead branch). One per-branch confirmation each; only the
  worktree is removed, never the branch. The **current** worktree (the one you
  ran `wt` from) is a candidate like any other — prune is path-independent; if
  it's the one removed, a warning printed on return to the shell (via
  `warnIfCwdRemoved`) notes the current directory no longer exists. Only `main`
  is protected (`removeWorktree` hard-refuses it).
  `wt prune <branch>` (`pruneBranch` in `prune.ts`) targets one worktree:
  it matches `branch` across all registered repos (or only `--repo`'s,
  validated with `getRepoRoot`), asks `runRepoPicker` when several repos match
  (throws without a TTY), throws for no match or the main worktree, then awaits
  `fetchRepos` + `buildPrunePredicate` on the one target. Flagged → it passes
  the match as `details`, so the prompt shows the card. Unflagged → it warns
  with `explainNotFlagged` (unique commits via `countUniqueCommits`, never
  pushed, open PR via `forge.ts` `findOpenPullRequest`, dirty) and calls
  `deleteWorktree(target, store, { initialValue: false })`. `deleteWorktree`'s
  `yes` option (`-y`) answers all its prompts, including teardown-failure and
  force confirmations. `--yes`/`--repo` without a branch throw.
- **Todoist finish after prune** → `src/wt/lib/finish-task.ts`. After a
  removal, `wipeWorktrees` (CLI prune, watch, TUI `P`) and `pruneBranch` call
  `finishPrunedTask(branch, match.pullRequests)`. It acts only when
  `spawner/lib/branch.ts` `parseTaskId` finds a task id (a 16-char id with an
  uppercase letter, or 10+ digits, as the last `-` segment) **and** the
  prune match carries a merged PR (`PullRequests.mergedPr`). An unflagged
  `wt prune <branch>` has no match, so it never finishes a task. It reads the
  agent-spawner config (`existsSync` first, since `createStore` writes a
  default file), resolves the ready/working label names, and runs
  `finishTask(taskId, pr, deps)`: complete the open task (drop `Agent
  Working`, close, comment the PR), mark each open `next:` task `Agent Ready`
  unless it is Ready or Working already, close the `epic:` task when no open
  task in its project is its subtask or names it, then comment any broken
  link on the pruned task. `parseTaskFields` reads only the leading `next:`/
  `epic:` lines. `FinishDeps` (api, label names, log, notify) is injectable.
  Every error prints one line: the worktree is already gone.
- `wt count` → `src/wt/commands/count.ts` — reuses `prepareListItems` (same
  global scan + auto-registration as `list`/`prune`), then counts each item
  with `isMain` false (the main checkout is the repo itself, not a workspace —
  same rule `spawner/lib/capacity.ts` uses for its worktree cap). Every repo
  from `getRegisteredRepos` gets a row, including one with zero linked
  worktrees; rows sort by count descending, then repo basename ascending.
- `wt config [--path]` → `src/wt/commands/config.ts` — opens the config file in `$EDITOR` (beautifying it first, and exiting 1 if it's still invalid JSON on close), or prints the path with `--path`
- `wt skill` → `src/wt/commands/skill.ts` — prints the bundled SKILL.md to stdout

### Shared modules (`src/`)

`src/config-file.ts` is the first module to live directly under `src/` rather
than in either tool's tree — it owns the whole `config`/`config --path`
editor lifecycle for both bins. `openConfigFile(configPath, commandName)` logs
the path, beautifies the file (`formatConfigFile`), spawns `$EDITOR`, and on
close either exits with the editor's own code (valid JSON) or prints the
parse error and exits 1 (`readConfigParseError`). It deliberately imports
neither `conf` nor either tool's config schema — it only knows a path and a
label — which is what lets `wt`'s and the spawner's `commands/config.ts`
(above, and `## agent-spawner` below) both collapse to a path resolver plus a
call into this module.

### Library layer (`src/wt/lib/`)

| File          | Role                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| ------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `git.ts`      | All `git worktree` shell calls. Most use `execFileSync`. The calls prune makes per worktree are **async** (`execFile` + `util.promisify`, through a private `git(cwd, args)` helper) so the prompt can render while checks run: `isBranchMerged`, `hasNoUniqueCommits`, `hasRemoteTrackingRef`, `countUniqueCommits`, `countDirtyFiles`, `countCommitsAhead` (`git rev-list --count <base>..<branch>`), `lastCommitAge` (`git log -1 --format=%cr`), and `fetchRemoteAsync`. The sync `fetchRemote` stays for `create.ts`, and the sync `isWorktreeClean` stays for `pullMainWorktrees` and `explainNotFlagged`. Exports `parseWorktreeList` separately (pure, no fs) to allow unit-testing without real repos. Prune's git signals live here, each answering one narrow question and each failing closed on any error, so callers never wipe on uncertainty. **`isBranchMerged(repoRoot, branch, baseBranch)`** — pure git topology, patch id only (`git cherry <base> <branch>`: ≥1 commit, all `-` = patch-present in base). Proves a **squash/rebase** merge offline; no false positives (a branch with no commits of its own emits nothing). It deliberately knows nothing else — no ancestry, no tips, no forge. **`hasNoUniqueCommits(repoRoot, branch, baseBranch)`** — `git cherry` emits zero lines AND the tip is an ancestor of base (`git merge-base --is-ancestor`, belt-and-braces). True for a **fast-forward / merge-commit** merge, for a branch sitting on base's tip, *and* for a fresh worktree whose only work is uncommitted — git cannot tell them apart at the branch level, so this is **not** a merged signal on its own; `buildPrunePredicate` ANDs it with a zero `countDirtyFiles` + `hasRemoteTrackingRef`. **`countDirtyFiles(worktreePath)`** — the `git status --porcelain` entry count (untracked files count), `undefined` on error, so an error never reads as clean. **`isWorktreeClean(worktreePath)`** is its sync, boolean twin. Both fail closed, unlike `listWorktreeDirtyFiles` (which returns `[]` on error, reading a broken path as clean) — never reuse the latter for a delete decision. The two forge signals (merged PR/MR, closed-unmerged PR/MR) are **not** here: `buildPrunePredicate` gates one `forge.ts` `fetchPullRequests` call on `hasRemoteTrackingRef` (a never-pushed branch can't have a PR/MR, so the network call is skipped) and threads `baseBranch`'s **local** name to it as the PR/MR *target* filter, since neither forge signal checks ancestry. **`splitBaseRef(baseBranch)`** splits a `base_branch` into `{ remote, branch }`, stripping only the leading `<remote>/` (so `origin/feature/nested` → `feature/nested`) and defaulting a slashless value to `origin`; use it rather than re-deriving the remote ad hoc. `hasRemoteTrackingRef`'s doc notes a real caveat: `fetchRemote` runs a plain `git fetch`, which honours the user's `fetch.prune` config, so with pruning fetches + forge auto-delete-on-merge every ref-gated signal fails closed and prune under-reports. |
| `forge.ts`    | Forge (GitHub/GitLab) PR/MR lookup — the source of prune's `pr-merged` and `pr-closed` signals and of the card's PR data. Pure, unit-tested helpers (`parseRemoteHost`, `selectForgeTool` → `github.*` prefix / `*.github.com` ⇒ `gh`, else ⇒ `glab`; `buildPullRequestQuery(tool, branch, baseBranch)`, `parsePullRequests`) + the async `fetchPullRequests(repoRoot, branch, baseBranch, remote?, runner?)`, which resolves the remote URL → host → CLI and runs **one** query per worktree: `gh pr list --head <b> --base <base> --state all --json number,title,url,state,mergedAt,closedAt` / `glab mr list --all --source-branch <b> --target-branch <base> -F json` (auto-detects the host, so self-hosted GitLab works) with a 15s timeout. `baseBranch` is the **local** branch name (`main`, not `origin/main`) and filters by PR/MR *target*: the callers do no ancestry check, so without it a branch merged into another base would be reported as merged into this one. `parsePullRequests` folds the list into `{ merged, closed, latest }`, matching states case-insensitively (gh shouts, glab whispers): `merged` = a `MERGED`, `closed` = a `CLOSED`, each **with no state starting with `OPEN`** (gh `OPEN` + glab `OPENED`; the shared prefix is unique). **gh models merged as a kind of closed**, so `MERGED` alone is never closed. The open-PR veto exists because opening a fresh PR from a branch whose last PR merged or closed is routine, and since the match is by branch *name* the superseded PR matches just as well as the live one: without the veto prune offers a branch that is actively in review. One all-states query (rather than one per state) keeps the facts consistent — it either answers or throws, so a half-answer can never read as "no open PR" — and halves the network calls. An unknown state (glab `locked`) reads as open, which only vetoes. `latest` is the first entry (both CLIs list newest first), mapped from gh `number`/`url`/`mergedAt`/`closedAt` or glab `iid`/`web_url`/`merged_at`/`closed_at`. Everything fails closed (`null`, "no PR data") on missing CLI / offline / unauth / unparseable output. `findOpenPullRequest` (async, own `buildOpenQuery`/`parseOpenResult`) only explains why `wt prune <branch>` does not flag a branch. `ForgeRunner` (async `remoteUrl` + `query`) is injectable so the decision logic is testable without network. |
| `config.ts`   | Typed config schema (`WtConfig`), read/write via the `conf` package (persisted to `~/Library/Preferences/wt-nodejs/config.json` on macOS). `getEffectiveConfig(repoPath)` merges global defaults → global config → per-repo overrides.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `registry.ts` | Maintains the `repos[]` list in config — repos auto-register themselves on first `wt` invocation inside them.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `tui.ts`      | Terminal UI: pure functions (`filterItems`, `groupByRepo`, `renderList`) + interactive `runInteractiveList` using raw stdin. The worktree list is viewport-aware so it never overflows short terminals: `buildListLayout` splits output into a pinned `header`/`footer` and a scrollable `body` (with per-item line `itemSpans`), `clampScroll` keeps the selected item visible with edge-anchored scrolling, and `composeView` slices the body to `process.stdout.rows` and adds `↑/↓ more` indicators. `runInteractiveList` persists the scroll offset across renders and re-renders on terminal `resize`. Every TUI screen (list, repo picker, branch input) goes through one display pair: `enterFullscreen` switches to the alternate screen, hides the cursor and turns auto-wrap off, and `leaveFullscreen` undoes all three. Auto-wrap must stay off: a line wider than the terminal would wrap onto extra rows, overflow the viewport and scroll the pinned header off screen. Screens repaint through `paint` (`paintFrame`), which homes the cursor and erases line by line instead of clearing the whole screen (a full clear flickers), and clips each line to `process.stdout.columns` with `…` (`clipLine`). Also exports `runWizard`, a generic back-navigable step runner (used by the create/agent flows in `list.ts`). `TuiHandlers` is `{ onOpen, onDelete, onCreate, onAgent, onWipe, refreshItems }`. The `C`/`A` (create/agent), `D` (delete), and `P` (prune) branches share one in-place lifecycle: detach listener → `leaveFullscreen` → run the handler (cooked mode for clack/pickers) → for create/agent re-query via `refreshItems` (delete/prune filter out the removed items instead) → `enterFullscreen` → re-attach → re-render. So the list stays open after these actions; only `Enter`/`Q`/`Esc` resolve. The `P` (prune) branch calls `onWipe` on the full item set, ignoring any active search filter. After it returns — whether or not anything was pruned — it prints `Press any key to continue…` and `await waitForKeypress()` before the re-render, so the `✓ Removed` summary and the post-wipe auto-pull output (from `wipeWorktrees` → `pullMainWorktrees`) stay on screen instead of being erased by `render()` (both the pruned and nothing-pruned branches do this symmetrically). Letters `a`/`c`/`d`/`p` are command keys (can't be typed in search). Auto-refresh: when `runInteractiveList` is given `{ autoRefreshMinutes }` (> 0), a `setInterval` re-runs `handlers.refreshItems` on a timer, preserving the active filter and the selected worktree by path (`reconcileSelectedIndex`) and rendering a "last refreshed" header (`formatRefreshStatus`, prepended in `buildListLayout`). The tick is skipped while a delete/create/agent/prune prompt is active (`interacting` guard) and never overlaps itself (`refreshing` guard); the timer is cleared on every exit path. |
| `ide.ts`      | Launches the configured IDE via `spawn` with `detached: true`. `unref()` is called only after the `spawn` event fires (not immediately) to ensure error events can still surface.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `interactive.ts` | One module-global flag plus `process.stdin.isTTY`, read through `isInteractive()`, answering "is a human there to answer a prompt?". The TTY alone is not that answer: `agent-spawner run` is normally started from a shell, so the daemon inherits a real TTY and a clack prompt renders where no one is looking. `runAgent` calls `setInteractive(false)` once and never restores it (the process is the daemon for its whole life). Four prompt gates read `isInteractive()` — the repo picker and `promptExistingWorktree` (`create.ts`), the Accessibility retry loop (`agent.ts`), and `defaultConfirmRetry` (`orca.ts`). `branchInput` (`create.ts`) is ungated because the daemon never reaches it: `buildBranchName` (`spawner/lib/dispatch.ts`) always folds in the task id, so `branch` is never empty. The global is deliberate: a process is either the `wt` CLI or the daemon, never both, and the alternative is threading a boolean through four layers of positional params. |
| `setup.ts`    | Exports the generic sequential shell runner `runCommands(commands, cwd)` (via `spawn` with `shell: true`, `stdio: 'inherit'`, stops on first non-zero exit). Used for `setup_commands` on create (`create.ts`) and `teardown_commands` just before delete (`list.ts` `deleteWorktree`). Callers template-expand each command via `template.ts` before passing them in; `runCommands` itself receives already-expanded strings and is unaware of templating.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `template.ts` | `{{…}}` command templating. Pure, unit-tested. `expandTemplate(template, vars)` replaces `{{name}}` (whitespace inside braces allowed, case-sensitive) with `vars[name]`, leaving unknown/absent placeholders **verbatim** (pass-through, no escaping). `buildTemplateVars({ branch, repoRoot, worktreePath, prompt? })` → `{ branch, project: basename(repoRoot), path: worktreePath, repo_root: repoRoot }`, adding `prompt` only when provided. `hasPromptPlaceholder(str)` reports whether a string contains a `{{prompt}}` placeholder (used by the agent flow to decide prompt placement). Used to expand `setup_commands`/`teardown_commands`/`agent_command` before they run.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `orca.ts`     | Orca automation for `wt agent`/`wt create` when `ide` is `orca`. Home of the shared **pure** `buildAgentCommandLine(agentCommand, prompt, mode?, appendPrompt?, model?)` (mode/model inject/dedupe — each non-empty value replaces any existing `--permission-mode`/`--model` flag already in `agentCommand` — + prompt single-quote escaping + `appendPrompt` handling) — the single source of truth reused by `zed.ts`'s `buildAgentTask`. Also pure `buildOrcaCommands({ repoRoot, worktreePath, agent?, title?, focus? })` → `{ status, open, repoAdd, launch }` argv arrays (`launch` is `agent launch` with `agent`, else a plain `terminal create`), `buildSwitchCommand(handle)`, `parseTerminalHandle(createJson)`, `isRuntimeReachable(statusJson)`, and `isOrcaSuccess(result)` (success = exit 0 **and** JSON `ok: true`; unparseable/missing `ok` falls back to the exit code). Side-effecting `startAgentInOrca` (agent) / `openWorktreeInOrca` (no-command open) run ensure-runtime → `repo add` → `agent launch` (agent) or `terminal create` (open) via an injectable `OrcaRunner` (defaults to `spawn('orca', …)`) with an injectable `Sleeper` for the launch poll; both return a `started`/`opened` boolean (true only when the launch passes `isOrcaSuccess`). If `orca status` shows the runtime down it **auto-launches** it (`orca open`) and polls `orca status` a bounded number of times (`RUNTIME_POLL_ATTEMPTS` × `RUNTIME_POLL_DELAY_MS`, ~3s) before proceeding; only if it never comes up does it report the actionable "open Orca / `orca open`" error + return false. ENOENT (orca not installed, on `status` or `open`) and any non-zero/`ok:false` exit also report + return false. **Invisible-worktree guide-and-retry:** `wt` builds its worktrees with plain git, so a repo whose *external-worktree visibility* is off (the grandfathered default for repos added before Orca 1.4) makes Orca ignore them. The pure `isWorktreeInvisible(result)` matches only `selector_not_found` (the `--worktree path:<abs>` selector misses, so nothing started). It deliberately does not match a "waiting for terminal handle" timeout: that launch may already run the agent, and `orca agent launch` says never to retry it as a fresh launch, so a retry could start a second agent. `runOrcaFlow` prints the actionable `WORKTREE_INVISIBLE_HINT` (cause + "enable showing external worktrees in Orca") and calls the injectable `RetryConfirm` to re-run the launch, looping until it succeeds or the user declines; each round first prints the `✗ … failed` line with Orca's own code and message, then the hint, because the visibility diagnosis is a guess. The default `confirmRetry` is gated on `isInteractive()` (`interactive.ts`), so the daemon (`runAgent`, which calls `setInteractive(false)`) just reports the hint and gives up rather than blocking on an unanswerable prompt. **The setting is UI-only.** There is no `orca` CLI for it (measured against 1.4.194: `orca repo` has no update verb, and nothing in the 232-command schema mentions visibility), and patching Orca's state file (`~/Library/Application Support/orca/profiles/local-default/orca-data.json`, field `repos[].externalWorktreeVisibility`) does **not** work: Orca holds that state in memory and rewrote the file back within 30s of an external edit, never reading it. Do not add an auto-fix that writes it — the write is lost and races Orca's own. **Failure lines carry Orca's reason:** `parseOrcaError(result)` pulls `error.code`/`error.message` out of the `--json` stdout payload, because Orca reports the reason there and leaves stderr empty; the private `failureDetail` prefers that message over stderr, so a `repo add` or launch failure prints `✗ … failed: <message> (<code>).` instead of a bare `failed.` (a message that only repeats the code is shown once). When Orca lost a launch reply (`agent_session_operation_unknown`), the agent may already run, so `runOrcaFlow` also prints Orca's `error.data.recoveryCommand` (or `--retry-launch <operationId>`) as the safe retry. **Focus:** for interactive CLI/TUI runs (`focus: true`; the daemon `runAgent` leaves it false) `agent launch` gets its native `--focus` (verified on 1.4.295: it returns at once and reveals a chat or a terminal). The plain `terminal create` open instead reveals the tab with a **best-effort** `terminal switch --terminal <handle>` afterwards — NOT `terminal create --focus`, which reliably timed out ("waiting for terminal handle"). A failed/handle-less switch never fails the launch (the terminal already exists). **Teardown:** `stopOrcaWorktree({ worktreePath, runner? })` (+ pure `buildStopCommand(worktreePath)` → `terminal stop --worktree path:<abs> --json`) stops the agent and closes the terminal for a worktree, addressed by **path** (the `terminal close` handle is ephemeral and never persisted). It is called by `deleteWorktree` for *every* removal and is deliberately silent: it only **probes** `orca status` (never `orca open` — a teardown must not boot Orca) and swallows an unreachable runtime, ENOENT, non-zero exits, and `ok:false`/`selector_not_found` (the normal answer for a worktree Orca never saw). Each teardown call is bounded by `STOP_TIMEOUT_MS` (5s) so a wedged runtime can't block `deleteWorktree` (once per worktree during `wt prune`); the killed child's null exit code already reads as "give up quietly". The timeout is **not** applied on the launch path (`orca open` legitimately takes a while). `defaultRunner` implements the bound itself and **must not** be simplified to `spawn`'s own `timeout` option: `orca` is a bash wrapper that execs the real binary as a child, so SIGTERM-ing the wrapper leaves that grandchild alive holding the stdout pipe open and `close` (what the runner resolves on) fires only when it eventually exits — measured at 60s instead of 5s. Instead the runner spawns `detached` (child leads its own process group), `kill(-pid, 'SIGKILL')`s the whole tree on expiry, and resolves from the timer rather than awaiting `close`, so even a failed kill cannot hang past the bound. `orca terminal stop` is **synchronous** (verified against the installed CLI: on return the PTY's child is reaped and `terminal list` reports 0 terminals), so `deleteWorktree` needs no post-stop wait before `removeWorktree`. Never use `orca worktree rm` here — it would delete the git worktree and directory behind `wt`'s back, bypassing `teardown_commands`, `removeWorktree`, and the dirty/submodule force-confirm. |
| `zed.ts`      | Zed automation for `wt agent`. Stays pure/unaware of templating — `agent.ts` template-expands `agent_command` (via `template.ts`) and passes the already-expanded base command into `buildAgentTask`, along with an `appendPrompt` flag: when false (the raw command already carried `{{prompt}}`), `buildAgentTask` does not append/quote the prompt again. `buildAgentTask` delegates the command-string construction to `lib/orca.ts`'s `buildAgentCommandLine` (only the Zed path uses it now: Orca builds its own agent command line). Pure builders (`buildAgentTask`, `parseChord`, `buildOsascript`, `buildGuiHelperScript`, `parseGuiResult`, `isHeadlessSession`, keymap/task upserts) + side-effecting wrappers (`writeAgentTask`, `ensureKeymap`, `cleanupAgentTask`, darwin-gated `triggerChord`; the osascript runner is `defaultRunner`, which picks `runViaGuiHelper` over SSH or `runOsascriptDirect` otherwise). Exports `AGENT_TASK_LABEL`. Over SSH (`isHeadlessSession`), the keystroke can't reach the GUI from SSH's namespace, so it is handed to Launch Services (`open -a Terminal` runs a helper inside the logged-in user's Aqua session and writes its result to a polled temp file) instead of spawning osascript directly (which times out, `-1712`); the runner has a 30s timeout backstop.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |

### Config & config layers

Config lives in a single global JSON file managed by `conf`. `WtConfig` has top-level defaults plus `repo_overrides: Record<string, Partial<RepoConfig>>` for per-repo overrides. `getEffectiveConfig(repoPath)` merges them at call time. Per-repo-overridable keys live on `RepoConfig`; global-only keys live on `WtConfig` and are excluded from the `getEffectiveConfig` merge: `repos`, `repo_overrides`, and `auto_refresh_minutes` (default `5`, used by the interactive list's auto-refresh — read via `getGlobalConfig(store).auto_refresh_minutes`, deliberately **not** per-repo overridable).

**IDE axis.** `ide` (default `zed`) selects the launch target for both `wt create` and `wt agent`: `zed` (the `.zed/tasks.json` + keymap-chord automation in `zed.ts`) or `orca` (the Orca CLI in `orca.ts`). `--ide <ide>` on `create`/`agent` overrides it for one run (precedence `--ide` → `config.ide` → default `zed`), threaded as `CreateOptions.ide` (and `RunAgentOptions.ide` for the in-process `runAgent` seam); the command functions apply it by shallow-overriding `config.ide`. Keep the default `zed` behaviour byte-for-byte unchanged when no `--ide`/`ide` is set.

**Command templating.** `setup_commands`, `teardown_commands`, and `agent_command` are `{{…}}`-expanded (via `template.ts`) just before they run. Variables: `{{branch}}`, `{{project}}` (repo dir basename), `{{path}}` (worktree path), `{{repo_root}}` — available in all three contexts — plus `{{prompt}}` (the plan prompt), available in `agent_command` **only**. Whitespace inside braces is allowed and names are case-sensitive; an unknown/absent variable is left **verbatim** (never blanked), and values are inserted raw (no shell-escaping). In `agent_command`, `{{prompt}}` controls prompt placement: if the raw command contains `{{prompt}}` (detected via `hasPromptPlaceholder`), the plan prompt is substituted there and `buildAgentTask` does **not** auto-append it (avoiding a double emit); if absent, `buildAgentTask` appends the prompt single-quoted as before (its `appendPrompt` flag).

### Always global

The tool is **always global**: `list.ts`/`prune.ts` always show worktrees across
**all registered repos**, regardless of the CWD. There is no repo-scoped mode.
Being inside a git repo only triggers **auto-registration** of that repo for
discovery (via `registerRepo(getRepoRoot(cwd))`, best-effort in a try/catch) —
it never scopes or defaults the list, create, or prune to the current repo.
`prepareListItems` still passes `cwd` to `listWorktrees` so the current worktree
renders as `(current)`.

`C` (create) and `A` (agent) — and `wt create`/`wt agent` — **always** prompt
for the target repo via `prepareWorktree`'s repo picker. The picker is skipped
only when a `repoRoot` is passed explicitly: the TUI wizard (which already ran
its own picker) or the `--repo <path>` CLI flag (validated as a real git repo
first). A consequence approved as part of this design: a non-TTY
`wt create`/`wt agent` run from inside a repo (without `--repo`) exits with the
"no TTY available" error because the picker needs a TTY — there is no
single-repo shortcut. `wt prune` stays global (all registered repos). Its
`--repo` flag only applies with a `<branch>`, to pick between repos that share
that branch name.

### Worktree path convention

`resolveWorktreePath(repoRoot, worktreePath, branch)` places worktrees as siblings to the repo directory: `<parent>/<repo-name>-<branch-name>`. Slashes in branch names are replaced with dashes to prevent path traversal.

### Branch name slugification

`prepareWorktree` runs every resolved branch name (whether from `branchInput`, the TUI wizard, or the `[branch]` CLI arg) through `slugifyBranch` (`lib/git.ts`) before it touches git, so free-form input like `detection issues 13-07` no longer makes `git worktree add -b` fail with `fatal: … is not a valid branch name`. `slugifyBranch` is a **minimal repair**, not the aggressive normaliser the spawner uses (`spawner/lib/branch.ts` `slugify`, which lowercases, drops non-ascii, and strips slashes for machine-generated names): it only replaces runs of whitespace + the characters git forbids in a ref (`~ ^ : ? * [ ] \ ..` `@{`, control chars) with a single dash, collapses repeats, and trims the separators git forbids at the edges. It **preserves slashes and case** so an already-valid name like `feat/My-Task` is returned unchanged (idempotent). When the slug differs from the input, `prepareWorktree` reports the name the user actually got; when nothing usable remains (e.g. `~^:`) it reports `not a usable branch name` and returns `null` without creating anything.

## Testing Conventions

- Tests live alongside source files as `*.test.ts`.
- Git-layer tests (`git.test.ts`) create real temporary git repos in `os.tmpdir()` — do not mock `execFileSync`, `execFile`, or the filesystem for git tests.
- Functions that depend on external state (store, cwd) accept optional injected parameters for testability — always write tests using these injected parameters, not by touching the real global store.
- Vitest runs with `pool: "forks"` and `singleFork: true` (serial). Do not change this.

## Keeping Docs Up to Date

After any change that affects commands, architecture, config schema, testing conventions, or module structure: update the relevant section of this file. If a README.md exists (or should exist), keep it in sync with user-facing changes — new commands, flags, config keys, or install steps. Do this proactively as part of the same task, not as a follow-up.

`SKILL.md` is the agent-facing documentation for the `wt` CLI. It is embedded into the built binary at build time via `__WT_SKILL__` and output by `wt skill`. When adding, removing, or changing commands, flags, config keys, or workflows, update `SKILL.md` in the same task — it must stay in sync with the actual CLI behavior. Treat it with the same priority as README.md.

## Module System

The project is ESM-only (`"type": "module"`, `moduleResolution: NodeNext`). All internal imports must use `.js` extensions even when importing `.ts` source files.

## agent-spawner

The rest of this file is `wt`'s original guidance, kept intact above. This
section is agent-spawner's — merged in from its own repo's CLAUDE.md when the
two tools were combined into this package (see the root `CLAUDE.md` for the
"one package, two bins" model). agent-spawner's source lives in `src/spawner/`
(`commands/` for the CLI subcommands, `lib/` for the daemon logic), separate
from `wt`'s `src/wt/`, but both build from this same `package.json` (see
`## Commands` and `## Distribution` above — same lint/test/build tooling
applies to both).

agent-spawner is a macOS daemon that polls Todoist for tasks labelled `Agent
Ready` and dispatches each one to a `wt agent` worktree + Zed session, routed
to the correct local repo by Todoist project + label. After dispatching it
swaps the label to `Agent Working` so the task is processed once; on failure
or when no routing rule matches, it swaps to `Agent Error` with an
explanatory comment and leaves `Agent Ready` so it can be retried.
agent-spawner does not yet have its own section in `packages/cli/README.md`
(that file currently only documents `wt`); its CLI subcommands, reproduced
here from its original README:

- `agent-spawner run` — foreground (use this first to grant Accessibility)
- `agent-spawner install` / `agent-spawner uninstall` — launchd auto-start on login
- `agent-spawner logs` — tail the log
- `agent-spawner config [--path]` — open config in `$EDITOR` (seeding a
  missing file with the defaults first, beautifying it, and exiting 1 if it's
  still invalid JSON on close), or print its path

Config: a Todoist API token (`TODOIST_API_TOKEN` env var or `token` in
config), the three label ids (`ready`/`working`/`error`), the worktree caps
(`maxWorktrees`/`maxWorktreesPerRepo`, see "Worktree caps"), the usage gate
(`usage`, see "The usage gate"), and ordered routing
`rules` (project + optional label ids → repo path, plus an optional per-route
`ide`; first match wins, see `src/spawner/lib/router.ts`).
`packages/cli/config.example.json` has a starting point. `resolveRoute` returns
the whole matched `RouteRule` (not just `path`) so `dispatchTask` can read its
`ide` and thread it through `spawnAgent`/`runWtAgent` → `runAgent({ …, ide })`;
a `RouteRule` with no `ide` (or a blank one, which `loadConfig` normalises to
`undefined`) falls back to `wt`'s configured `ide` default via
`createAgentWorktree`'s `options.ide ?? config.ide`. Every `pollIntervalSeconds` (default 600) it fetches `Agent
Ready` tasks, drops the ones already Working/Error or due later, picks the
oldest of the rest, resolves a repo via the rules, and dispatches. The prompt
sent to `wt agent` is built from `rule.promptTemplate ?? config.promptTemplate`
with `{{url}}`, `{{title}}`, `{{id}}`, `{{description}}`, and `{{projectId}}`
placeholders, so one route can open its agent differently from the rest.
`loadConfig` normalises a blank per-rule template to `undefined`, which falls
back to the global one.

### Worktree caps

Two config keys cap how many worktrees the daemon spawns.
`maxWorktreesPerRepo` caps one repo, keyed by the same path a `RouteRule` uses
(`loadConfig` runs `expandHome` over those keys, so `~/dev/repo` still matches
the rule it belongs to). `maxWorktrees` caps every repo the rules point at,
counted together over the deduplicated `rules[].path`. `0`, or an absent
per-repo entry, means unlimited, so an upgrade changes nothing until you set a
cap.

The lookup is exact string equality, so `loadConfig` **throws** on a
`maxWorktreesPerRepo` key that matches no `rules[].path`. A trailing slash or a
typo would otherwise leave a cap that silently does nothing, which is worse
than a startup error. A consequence: remove a rule and you must remove its cap
entry too, or the next config reload logs `Tick error` until you do.

`listWorktreeBranches` (`src/spawner/lib/capacity.ts`) runs `git worktree list
--porcelain` and returns one branch name per block, minus two kinds. The first
block is the main checkout, which is the repo itself. Any block carrying a
`prunable` line is a worktree whose directory is already gone: git keeps
reporting it until someone runs `git worktree prune`, and it holds no work, so
it must not hold the cap either. That is why this parses blocks rather than
reusing `wt`'s `parseWorktreeList`, which surfaces neither `prunable` nor a
list this shape. A detached worktree contributes an empty string: it occupies a
slot but matches no branch name. A worktree you created by hand counts: it
loads the same machine. A path that fails to read holds nothing, so a typo in a
rule never wedges the daemon behind a cap it cannot measure.

One `git worktree list` answers both questions a cap asks, which is why this
returns branches rather than a count. The count is `length`. The branch list
tells `checkCapacity` whether the task's own branch **already** has a worktree,
and if it does, no cap holds the task: `wt agent` reuses that worktree
(`promptExistingWorktree` returns `'agent'` for the daemon, which has no TTY)
instead of adding one. Without that check, a task retried after you cleared its
`Agent Error` label would stall for good once its repo filled up, even though
dispatching it costs no new worktree.

`checkCapacity` reads the repo's own cap first, then the global one, and
returns a reason string or `null`. `dispatchTask` calls it right after
`resolveRoute` hands it the rule and `buildBranchName` gives it the branch,
before it spawns anything. At the cap it logs the reason, **touches no
labels**, and returns `'at-capacity'`: the task keeps `Agent Ready` and a later
tick picks it up once you prune a worktree. A cap defers a task. It never marks
it `Agent Error`.

An attempt that failed still leaves a worktree, and that worktree counts. The
task it belongs to is exempt (its retry reuses it), but **other** tasks routed
at the same repo are not, so delete a dead worktree with `wt` rather than
leaving it to hold a slot.

Delete a worktree directory by hand and you must run `git worktree prune`. A
prunable entry keeps reserving its branch, so the cap stops counting it (see
the `prunable` rule above) and permits the dispatch, but `git worktree add`
then fails with `fatal: '<branch>' is already used by worktree at '<the gone
path>'`. The task is labelled `Agent Error`, with that line in the comment.
`wt`'s own delete path handles this for you; only a manual `rm -rf` leaves the
entry behind.

`dispatchTask` returns `'handled' | 'at-capacity'` so `runTick` can walk the
due candidates oldest first and stop at the first one a cap does not hold. A
full repo therefore cannot starve a task routed at a repo with room. The pace
is unchanged at one dispatch per tick.

`runTick` passes `dispatchTask` a memoised reader, so each repo is read at most
once per tick however many candidates the walk visits. Without it, a held cap
would respawn `git worktree list` for every candidate against every rule path
on every tick, forever, which is exactly the state the caps exist to create.
One snapshot per tick also keeps a tick's decisions consistent with each other.
`checkCapacity` calls `branches` once per repo path and documents that
expectation.

The global count is deliberately scoped to the rule paths, not to every repo
`wt` has registered: a repo you registered once and abandoned with stale
worktrees would otherwise block the daemon forever. Enforcement is daemon-only:
`wt create` and `wt agent` ignore both caps, so you can always start a worktree
by hand.

### The usage gate

`src/spawner/lib/usage.ts` holds every task back when your Claude subscription
has no room left to spend. Two functions: `fetchUsage` measures, `checkUsage`
decides. `runTick` calls both once per tick, after it picks the due candidates
and before it walks them, so an idle daemon makes no network call at all.

`fetchUsage` reads `https://api.anthropic.com/api/oauth/usage`, the endpoint
Claude Code's own `/usage` reads, with the OAuth access token Claude Code
stores: the macOS Keychain (`security find-generic-password -s "Claude
Code-credentials"`) first, `$CLAUDE_CONFIG_DIR/.credentials.json` (or
`~/.claude/.credentials.json`) second. It maps `seven_day` and `five_hour` onto
a `UsageSnapshot` of percentages, so the daemon never needs to know how many
tokens a plan grants, and never needs a calibrated token cap. `expiresAt` on
the stored credential is ignored: the endpoint is the authority on whether a
token still works.

Every failure returns null, which callers read as an open gate: no credentials,
a refused request, a timeout, a payload with no weekly window. An expired token
must not freeze the daemon for good, and a real rate limit still surfaces as an
`Agent Error` through the agent the daemon dispatched. `weighUsage` logs
`Usage unknown, dispatching anyway.` so the log says which regime a tick ran
under.

`checkUsage` is pure and takes `now`, so the night window and the morning guard
read local time and tests stay deterministic. It returns
`{ hold, capBonus }`:

- **The decreasing reserve.** `dailyReservePercent × daysToReset` is protected
  for your own interactive work, and a task is held when
  `100 - weeklyPercent - reserve` drops to zero. Early in the week the reserve
  covers several heavy days, so the daemon is conservative. The evening before
  the reset it covers almost nothing, so the daemon is aggressive. No ramp-up
  curve, no hard-coded thresholds, two lines of arithmetic.
- **The 5h ceiling.** `sessionPercent >= sessionMaxPercent` holds the task, so
  an agent cannot eat the window you are working in. The weekly reserve is
  reported first, being the strategic one.
- **The night regime.** `usage.night` (or `null` for one regime all day)
  overrides both thresholds for the local hours you are asleep. `hours` is
  `[start, end)` and wraps midnight when its end is at or before its start. On
  top, the morning guard: a night dispatch is held when the 5h window would
  still be open at `morningGuardHour`, measured from `five_hour.resets_at` when
  a window is already open (its reset still ahead) and from `now + 5h` when
  none is. Without slices (see below) one night agent can own a whole window,
  so this is what keeps the window you wake up into free. The guard, not
  `hours`, is what ends the night in practice: with `[2, 6]` and a guard of
  `8`, a window opened after 03:00 would run past 08:00, so dispatches stop
  there. Raise `morningGuardHour` to lengthen the night.
- **The pre-reset window.** Inside `preResetHours` of the reset, what the
  reserve holds back is lost rather than saved, so the reserve and the 5h
  ceiling both drop and only `weeklyPercent >= 100` holds. This is also the
  only path that returns a non-zero `capBonus`
  (`preResetBonusWorktrees`), which `runTick` threads through `dispatchTask`
  into `checkCapacity`'s `bonus` argument, raising **both** caps. Those
  worktrees outlive the reset, so the repo sits over its cap until you prune.

A hold touches no labels and logs `Holding every task: <reason>.`, exactly like
a worktree cap: the usage gate defers work, it never fails it.

Deliberately not taken from the design this follows (a "decreasing reserve"
controller built on `ccusage`): time-sliced sessions, a budget-driven
parallelism dial, model polarization, and a learned cost ledger. `wt agent`
runs an agent to completion with no wall clock and no resume point, so there is
no slice to bound. The width dial is already the worktree caps, and the tick
loop regulates it: one dispatch per tick, and the agent it just started shows
up in `five_hour.utilization` within minutes, closing the gate on the next one.

### A Todoist due date is a start date

`isDue` (`src/spawner/lib/due.ts`) gates pickup. A task with no due date is
always eligible. A task with one waits until that moment passes, so you set a
due date in the future to schedule work for later. That is how you spread
Claude Code token use across days.

Date-only (`YYYY-MM-DD`) and floating (`YYYY-MM-DDTHH:MM:SS`) due dates are
read in local time, matching what Todoist shows you: a task due today becomes
eligible at local midnight. A due date with a zone suffix is an absolute
instant. An unparseable due date counts as due, so a malformed date never
strands a task.

Two things the gate deliberately does not do. It ignores `deadline`, because a
deadline says when work must finish, not when it may start. It does not
reorder: eligible tasks still sort oldest `added_at` first. When a tick defers
tasks, `runTick` logs the count, so an idle tick explains itself in
`agent-spawner logs`.

### Dispatch is now in-process, not a subprocess on `$PATH`

Before the merge into this monorepo, agent-spawner was a standalone package
and `spawnWtAgent` (`src/spawner/lib/dispatch.ts`) shelled out to a `wt`
binary that had to be separately installed and resolved on `$PATH`, running
`wt agent --repo <path> <branch> <prompt>` with no `cwd` (the daemon has no
TTY, so `--repo` was required to skip `wt`'s interactive repo picker). That
setup had real version-skew risk: `agent-spawner` and `wt` were installed and
updated independently, and a `wt` release that lagged behind (or shipped
without the `--repo` flag agent-spawner depended on) would silently break
dispatch with `error: unknown option '--repo'`.

Now that both binaries build from this one package, `dispatch.ts` calls
`runAgent` from `../../wt/agent-api.js` (`packages/cli/src/wt/agent-api.ts`)
**directly, in-process** — no subprocess, no `$PATH` lookup, no version skew
between the daemon and `wt`'s agent flow (they're always the exact same
build). `runAgent({ repoPath, branch, prompt, mode? })` first calls
`setInteractive(false)` (`lib/interactive.ts`) so no prompt in the `wt` flow can
block the daemon, resolves the target repo from `repoPath` (still no interactive
picker), runs the worktree + agent automation, and returns `{ ok, output }`; it
never calls `process.exit`, so a throw inside `wt agent`'s flow becomes a
clean `{ ok: false }` the daemon can act on (label the task `Agent Error` with
`output` as the comment) instead of crashing the process. The routing rule's
`path` must still be an absolute (or `~`-expandable) path to the repo root —
that part of the routing contract didn't change.

agent-spawner's original repo also had a `docs/WT_INTEGRATION.md` describing
the old subprocess mechanism above (the `--repo` requirement, the PATH/version
gotchas). That doc was **not** carried into this monorepo — the mechanism it
described no longer applies now that dispatch is in-process via `runAgent`.
If similar non-obvious findings accumulate for agent-spawner going forward,
they belong in a topic doc under this repo's root `docs/` (see root
`CLAUDE.md`'s "Where docs live"), not resurrected from the old file as-is.

### Testing

Tests live alongside source as `*.test.ts` under `src/spawner/` — e.g.
`lib/dispatch.test.ts`, `lib/router.test.ts`, `lib/template.test.ts`,
`lib/todoist.test.ts`, `lib/launchd.test.ts`, `lib/loop.test.ts`,
`lib/branch.test.ts`, `lib/config.test.ts`, `lib/smoke.test.ts`. Same vitest
config as `wt` (single-fork, serial — see `## Testing Conventions` above);
there is no separate test command for agent-spawner, `npm test` runs both.
