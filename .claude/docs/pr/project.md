# forest — PR facts

Knowledge cache for the `perso:pr` skill. One fact per bullet. Last verified 2026-07-10 (PR #3).

## Host

- GitHub, repo `cestoliv/forest`, CLI `gh`. Remote is SSH (`git@github.com:cestoliv/forest.git`).
- `main` is protected **by convention only** — never commit, merge, or fast-forward directly. There is
  no GitHub branch protection and no rulesets (verified 2026-07-10: `gh api
  repos/cestoliv/forest/branches/main/protection` → 404, `.../rulesets` → `[]`). Consequence:
  `gh pr merge` will merge a **red** PR. Confirm CI is green yourself before the merge gate.
- `delete_branch_on_merge: false` — the merged branch survives. Delete it only if the user asks.

## Branch & commit conventions

- One feature branch off `main`, **exactly one commit**, amended as work progresses.
- Conventional commits, **one-line subject, no body** — verified against `git log --oneline --no-merges`
  (e.g. `fix: harden daemon dispatch — no false "Working", shell-safe templates`).
- No `Co-Authored-By`, no AI attribution.
- No pre-commit hook, no `.husky/` — nothing reformats behind you, no re-staging dance.

## PR conventions

- `gh pr create --base main --head <branch> --title … --body …`. Opens **ready**, not draft.
- No PR template exists (`.github/` contains only `workflows/`).
- **Merge method: rebase** — `gh pr merge <N> --rebase`. Confirmed by the user 2026-07-09.

## Local checks, run from `packages/cli/`

- `cargo fmt --check`
- `cargo clippy --all-targets --all-features -- -D warnings`
- `cargo nextest run`, about 15 s.
- `cargo deny check`
- `cargo insta review` after a snapshot changed.

## CI

- Single path-aware workflow `.github/workflows/ci.yml`. A `changes` job filters
  `packages/cli/**` vs `apps/ide-toggler/**`; only affected areas run.
- **`ci-ok` is the single required check.** It passes if every job that ran passed; jobs for unchanged
  areas are skipped and count as success.
- Full check list on a `packages/cli`-only PR: `changes`, `cli (ubuntu-latest)`, `cli (macos-15-intel)`,
  `cli-deny`, `ci-ok`, the skipped `ide-toggler-*` jobs, the dist `plan` job from `release.yml`, and
  an external `GitGuardian Security Checks`.
- **CI compute is ~40 s** on a `packages/cli`-only PR (run `29096574262`, 13:34:45Z → 13:35:25Z,
  2026-07-10). Queue time dominates and varies wildly — PR #2 took ~4 min end to end, PR #3 under a
  minute. First wakeup at ~1 min, then back off.
- `gh pr checks <N> --json name,state,bucket` is the compact way to read it.

## Release

- dist builds `wt` and publishes a GitHub Release. A `version` bump in `packages/cli/Cargo.toml`
  that reaches `main` makes `release-cli.yml` dispatch `release.yml` for `v<version>`.
- On a PR, `release.yml` runs only its `plan` job. No artifact is published.
- `apps/ide-toggler` releases separately through `ide-toggler-v*` tags.

## Actions that need explicit user authorization

- `git push --force-with-lease` rewrites remote branch history (needed after every amend).
