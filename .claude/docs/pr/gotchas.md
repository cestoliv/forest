# forest — gotchas

Durable lessons. Append a dated bullet when something bites. One fact per bullet.

## GitHub Actions

- **2026-07-10 — zero workflow runs on a PR? The branch conflicts with `main`.** GitHub builds the
  `pull_request` event against the PR's *merge ref*; when that ref can't be created, **no run is ever
  queued** — no `ci`, no `publish`, nothing in the Actions tab. Opening, labeling, and close/reopen all
  do nothing. `gh pr view <N> --json mergeable` → `CONFLICTING` answers it in one call. Rebase onto
  `main`, force-push, and the runs queue immediately. Check mergeability **before** opening the PR:
  `main` moves while a branch is in flight (an Orca-support commit landed on `main` mid-run during
  PR #3). Cost when missed: ~12 tool calls ruling out Actions permissions, workflow state, repo
  visibility/billing, trigger config, and draft status — all of which looked healthy.
- **2026-07-10 — `gh api "repos/<o>/<r>/actions/runs?head_sha=<sha>"` needs the full 40-char sha.**
  An abbreviated sha silently returns `total_count: 0`, indistinguishable from "no runs yet" and burns
  a wait loop. Use `$(git rev-parse HEAD)`, or just `gh pr checks <N>`.

## Committing PR knowledge

- **2026-07-09 — `.claude/` is gitignored, but `.claude/docs/` is not.** `.gitignore` uses
  `.claude/*` + `!.claude/docs/` so this knowledge cache is tracked while `settings.local.json` stays
  ignored. It must be written that way: git does **not** descend into an excluded *directory*, so the
  obvious `.claude/` + `!.claude/docs/` silently fails and `git add` still refuses the path.

## Writing tests

- **2026-12-16 — fixed commit dates make a plain `git cherry-pick` reproduce the same commit.** The
  test fixture pins author and committer dates, so `main` ends up on the branch tip and nothing reads
  as merged. Use `git cherry-pick -x` to build a branch merged by patch.

## Probing the real Orca CLI (agents do this to verify behavior)

- **2026-07-09 — `orca repo add` has no inverse.** There is no `orca repo rm`. Every throwaway repo an
  agent registers while probing stays in the user's Orca registry forever. Probe inside the scratchpad
  and expect permanent (harmless) residue; `orca project setup-delete` is the closest cleanup.
- **2026-07-09 — `orca worktree rm --worktree path:<abs>` is destructive beyond Orca.** It also deletes
  the **git worktree and the directory on disk**. Never reach for it as a "deregister from Orca" call.
  Use `orca terminal stop --worktree path:<abs>`, which touches no git state.
- **2026-07-09 — Orca resolves `path:<abs>` for worktrees it did not create.** Externally-created
  (`git worktree add`) worktrees are addressable, but never appear in `orca worktree list`
  (`externalWorktreeVisibility: "hide"`). Absence from that list does not mean absence from Orca.

## Where the Orca *code* facts live

- The behavioral quirks that constrain the implementation (the broken `orca terminal create --focus`,
  the `orca` bash wrapper that needs a process-group kill, the synchronous `orca terminal stop`) are in
  the `## Orca` section of `packages/cli/CLAUDE.md`. Read them before you touch
  `packages/cli/src/launcher/orca.rs`. Do not duplicate them here.
