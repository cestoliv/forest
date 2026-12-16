mod common;

use std::path::{Path, PathBuf};

use common::World;
use predicates::prelude::*;

/// `app` with three worktrees: `squashed` (merged by patch), `ff` (pushed, nothing of
/// its own), and `fresh` (an unpushed commit).
fn setup(w: &World) -> PathBuf {
    let app = w.repo("app");
    let wt = |b: &str| -> PathBuf {
        w.git(
            &app,
            &["worktree", "add", "-q", "-b", b, &format!("../app-{b}")],
        );
        w.dev().join(format!("app-{b}"))
    };
    let squashed = wt("squashed");
    w.commit(&squashed, "s.txt", "squash me");
    let sha = w.git(&squashed, &["rev-parse", "HEAD"]);
    w.git(&app, &["cherry-pick", "-x", sha.trim()]);
    w.git(&app, &["push", "-q", "origin", "main"]);
    let ff = wt("ff");
    w.git(&ff, &["push", "-q", "-u", "origin", "ff"]);
    let fresh = wt("fresh");
    w.commit(&fresh, "f.txt", "mine");
    w.write_config(&format!("repos = [\"{}\"]\n", app.display()));
    app
}

fn exists(w: &World, name: &str) -> bool {
    Path::new(&w.dev().join(name)).exists()
}

#[test]
fn dry_run_lists_merged_worktrees_and_removes_nothing() {
    let w = World::new();
    setup(&w);
    w.wt()
        .args(["prune", "--dry-run"])
        .assert()
        .success()
        .stderr(predicate::str::contains("app/squashed"))
        .stderr(predicate::str::contains("merged (patch in origin/main)"))
        .stderr(predicate::str::contains("app/ff"))
        .stderr(predicate::str::contains("fast-forward merged"))
        .stderr(predicate::str::contains("app/fresh").not())
        .stderr(predicate::str::contains("2 worktree(s) would be removed."));
    assert!(exists(&w, "app-squashed") && exists(&w, "app-ff"));
}

#[test]
fn prune_without_a_terminal_cancels() {
    let w = World::new();
    setup(&w);
    w.wt()
        .arg("prune")
        .assert()
        .success()
        .stderr(predicate::str::contains("Prune cancelled."));
    assert!(exists(&w, "app-squashed") && exists(&w, "app-ff"));
}

#[test]
fn prune_yes_removes_merged_worktrees_and_pulls_main() {
    let w = World::new();
    let app = setup(&w);
    w.git(&app, &["reset", "-q", "--hard", "HEAD~1"]);
    w.fake_orca();
    w.wt()
        .args(["prune", "-y"])
        .assert()
        .success()
        .stderr(predicate::str::contains("✓ Removed app/squashed"))
        .stderr(predicate::str::contains("✓ Removed app/ff"))
        .stderr(predicate::str::contains("✓ Pulled app"));
    assert!(!exists(&w, "app-squashed") && !exists(&w, "app-ff") && exists(&w, "app-fresh"));
    assert!(app.join("s.txt").exists(), "main fast-forwarded");
    assert!(
        w.tool_log("orca")
            .contains("terminal stop --worktree path:")
    );
}

#[test]
fn prune_branch_explains_an_unmerged_one() {
    let w = World::new();
    setup(&w);
    w.wt()
        .args(["prune", "fresh"])
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "fresh is not merged or closed: 1 unique commit(s) not in origin/main, never pushed to origin.",
        ));
    assert!(exists(&w, "app-fresh"));
    w.wt()
        .args(["prune", "fresh", "-y"])
        .assert()
        .success()
        .stderr(predicate::str::contains("✓ Removed app/fresh"));
    assert!(!exists(&w, "app-fresh"));
}

#[test]
fn prune_branch_errors() {
    let w = World::new();
    setup(&w);
    w.wt()
        .args(["prune", "nope"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "No worktree is checked out on nope.",
        ));
    w.wt()
        .args(["prune", "main"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("wt never removes it"));
}

#[test]
fn prune_self_removes_the_current_worktree_and_stops_orca_last() {
    let w = World::new();
    setup(&w);
    w.fake_orca();
    w.wt()
        .args(["prune", "--self", "-y"])
        .current_dir(w.dev().join("app-ff"))
        .assert()
        .success()
        .stderr(predicate::str::contains("✓ Removed app/ff"))
        .stderr(predicate::str::contains(
            "Your current directory no longer exists",
        ));
    assert!(!exists(&w, "app-ff"));
    assert!(w.tool_log("orca").contains("terminal stop"));
}

#[test]
fn a_merged_pr_flags_the_branch_and_a_teardown_runs() {
    let w = World::new();
    let app = w.repo("app");
    w.git(
        &app,
        &["worktree", "add", "-q", "-b", "reviewed", "../app-reviewed"],
    );
    let wt = w.dev().join("app-reviewed");
    w.commit(&wt, "r.txt", "work");
    w.git(&wt, &["push", "-q", "-u", "origin", "reviewed"]);
    w.git(
        &app,
        &["remote", "set-url", "origin", "git@github.com:o/app.git"],
    );
    w.git(&app, &["config", "core.sshCommand", "false"]);
    w.fake_tool(
        "gh",
        r#"[{"number":9,"title":"Review me","url":"https://github.com/o/app/pull/9","state":"MERGED","mergedAt":"2026-01-01T00:00:00Z"}]"#,
        0,
    );
    w.write_config(&format!(
        "repos = [\"{}\"]\n[defaults]\nteardown_commands = [\"echo bye > ../teardown-{{{{branch}}}}.txt\"]\n",
        app.display()
    ));
    w.wt()
        .args(["prune", "-y", "--no-pull"])
        .assert()
        .success()
        .stderr(predicate::str::contains("✓ Removed app/reviewed"));
    assert!(
        w.tool_log("gh")
            .contains("pr list --head reviewed --base main --state all")
    );
    assert!(w.dev().join("teardown-reviewed.txt").exists());
}

/// A worktree on `branch` in a repo whose origin looks like GitHub, so `gh` is asked.
fn github_worktree(w: &World, branch: &str) -> PathBuf {
    let app = w.repo("app");
    w.git(
        &app,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            branch,
            &format!("../app-{branch}"),
        ],
    );
    let wt = w.dev().join(format!("app-{branch}"));
    w.commit(&wt, "r.txt", "work");
    w.git(&wt, &["push", "-q", "-u", "origin", branch]);
    w.git(
        &app,
        &["remote", "set-url", "origin", "git@github.com:o/app.git"],
    );
    w.git(&app, &["config", "core.sshCommand", "false"]);
    w.write_config(&format!("repos = [\"{}\"]\n", app.display()));
    wt
}

#[test]
fn a_fresh_worktree_with_only_uncommitted_work_is_never_flagged() {
    let w = World::new();
    let app = w.repo("app");
    for b in ["pushed", "local"] {
        w.git(
            &app,
            &["worktree", "add", "-q", "-b", b, &format!("../app-{b}")],
        );
        std::fs::write(w.dev().join(format!("app-{b}/wip.txt")), "wip").unwrap();
    }
    w.git(
        &w.dev().join("app-pushed"),
        &["push", "-q", "-u", "origin", "pushed"],
    );
    w.write_config(&format!("repos = [\"{}\"]\n", app.display()));
    w.wt()
        .args(["prune", "--dry-run"])
        .assert()
        .success()
        .stderr(predicate::str::contains("app/pushed").not())
        .stderr(predicate::str::contains("app/local").not());
}

#[test]
fn an_open_pr_vetoes_an_older_merged_one() {
    let w = World::new();
    github_worktree(&w, "reused");
    w.fake_tool(
        "gh",
        r#"[{"number":9,"title":"Old","url":"https://github.com/o/app/pull/9","state":"MERGED","mergedAt":"2026-01-01T00:00:00Z"},{"number":12,"title":"New","url":"https://github.com/o/app/pull/12","state":"OPEN","mergedAt":null}]"#,
        0,
    );
    w.wt()
        .args(["prune", "--dry-run"])
        .assert()
        .success()
        .stderr(predicate::str::contains("app/reused").not());
}

#[test]
fn yes_never_force_removes_a_worktree_with_changes() {
    let w = World::new();
    let wt = github_worktree(&w, "merged");
    w.fake_tool(
        "gh",
        r#"[{"number":9,"title":"Done","url":"https://github.com/o/app/pull/9","state":"MERGED","mergedAt":"2026-01-01T00:00:00Z"}]"#,
        0,
    );
    std::fs::write(wt.join("r.txt"), "edited after the merge").unwrap();
    w.wt()
        .args(["prune", "-y", "--no-pull"])
        .assert()
        .success()
        .stderr(predicate::str::contains("Not forced"));
    assert!(wt.join("r.txt").exists());
}
