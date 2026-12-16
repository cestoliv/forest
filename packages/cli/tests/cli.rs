mod common;

use common::World;
use predicates::prelude::*;

#[test]
fn repo_add_ls_rm_round_trip() {
    let w = World::new();
    let app = w.repo("app");
    w.wt().args(["repo", "add"]).arg(&app).assert().success();
    // Adding twice keeps one entry.
    w.wt().args(["repo", "add"]).arg(&app).assert().success();
    w.wt()
        .args(["repo", "ls"])
        .assert()
        .success()
        .stdout("~/../dev/app\n".replace("~/../", &format!("{}/", w.root().display())));
    w.wt().args(["repo", "rm"]).arg(&app).assert().success();
    w.wt().args(["repo", "ls"]).assert().success().stdout("");
}

#[test]
fn repo_add_defaults_to_the_current_repo_from_a_subdir() {
    let w = World::new();
    let app = w.repo("app");
    std::fs::create_dir_all(app.join("sub")).unwrap();
    w.wt()
        .args(["repo", "add"])
        .current_dir(app.join("sub"))
        .assert()
        .success();
    let text = std::fs::read_to_string(w.config_file()).unwrap();
    assert!(text.contains(&app.display().to_string()), "{text}");
}

#[test]
fn repo_add_rejects_a_non_repo() {
    let w = World::new();
    w.wt()
        .args(["repo", "add"])
        .arg(w.dev())
        .assert()
        .failure()
        .stderr(predicate::str::contains("is not a git repository"));
}

#[test]
fn count_lists_every_repo_and_excludes_main() {
    let w = World::new();
    let app = w.repo("app");
    let api = w.repo("api");
    w.git(&app, &["worktree", "add", "-q", "-b", "x", "../app-x"]);
    w.git(&app, &["worktree", "add", "-q", "-b", "y", "../app-y"]);
    w.write_config(&format!(
        "repos = [\"{}\", \"{}\"]\n",
        app.display(),
        api.display()
    ));
    w.wt()
        .arg("count")
        .assert()
        .success()
        .stdout("Total: 2 worktrees\n\n  app   2\n  api   0\n");
    w.wt()
        .args(["count", "--json"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"total\":2"));
}

#[test]
fn invalid_config_names_the_key() {
    let w = World::new();
    w.write_config("[defaults]\nbase_brnch = \"x\"\n");
    w.wt()
        .arg("count")
        .assert()
        .failure()
        .stderr(predicate::str::contains("base_brnch"));
}

#[test]
fn config_path_and_show() {
    let w = World::new();
    w.wt()
        .args(["config", "--path"])
        .assert()
        .success()
        .stdout(predicate::str::ends_with("config/wt/config.toml\n"));
    w.wt()
        .args(["config", "--show"])
        .assert()
        .success()
        .stdout(predicate::str::contains("base_branch = \"origin/main\""));
}

#[test]
fn skill_prints_the_skill_file() {
    let w = World::new();
    w.wt()
        .arg("skill")
        .assert()
        .success()
        .stdout(predicate::str::contains("wt"));
}

#[test]
fn completions_for_zsh() {
    let w = World::new();
    w.wt()
        .args(["completions", "zsh"])
        .assert()
        .success()
        .stdout(predicate::str::contains("#compdef wt"));
}

#[test]
fn create_makes_a_sibling_worktree_and_runs_setup() {
    let w = World::new();
    let app = w.repo("app");
    w.write_config(&format!(
        "repos = [\"{}\"]\n[defaults]\nide = \"true\"\nide_open_args = []\nsetup_commands = [\"echo {{{{branch}}}} > setup.txt\"]\n",
        app.display()
    ));
    w.wt()
        .args(["create", "feat/login stuff", "--repo"])
        .arg(&app)
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "Using branch name \"feat/login-stuff\"",
        ))
        .stderr(predicate::str::contains("✓ Created worktree"))
        .stderr(predicate::str::contains("✓ Opened true"));
    let wt = w.dev().join("app-feat-login-stuff");
    assert_eq!(
        std::fs::read_to_string(wt.join("setup.txt")).unwrap(),
        "feat/login-stuff\n"
    );
    let branches = w.git(&app, &["branch", "--list", "feat/login-stuff"]);
    assert!(branches.contains("feat/login-stuff"));
}

#[test]
fn create_without_repo_needs_a_terminal() {
    let w = World::new();
    let app = w.repo("app");
    w.write_config(&format!("repos = [\"{}\"]\n", app.display()));
    w.wt()
        .args(["create", "x"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("Pass --repo"));
}

#[test]
fn create_on_an_existing_worktree_fails_without_a_terminal() {
    let w = World::new();
    let app = w.repo("app");
    w.git(&app, &["worktree", "add", "-q", "-b", "x", "../app-x"]);
    w.wt()
        .args(["create", "x", "--ide", "true", "--repo"])
        .arg(&app)
        .assert()
        .failure()
        .stderr(predicate::str::contains("Worktree path already exists"));
}

#[test]
fn agent_in_orca_launches_with_prompt_and_model() {
    let w = World::new();
    let app = w.repo("app");
    w.fake_orca();
    w.write_config("[defaults]\nide = \"orca\"\nagent_command = \"claude --model opus\"\n");
    w.wt()
        .args(["agent", "fix-it", "Fix the bug", "--repo"])
        .arg(&app)
        .assert()
        .success()
        .stderr(predicate::str::contains("✓ Agent started"));
    let log = w.tool_log("orca");
    let wt = w.dev().join("app-fix-it");
    assert!(
        log.contains(&format!("repo add --path {} --json", app.display())),
        "{log}"
    );
    assert!(
        log.contains(&format!(
            "agent launch --agent claude --worktree path:{} --surface terminal --prompt Fix the bug --model opus --focus --json",
            wt.display()
        )),
        "{log}"
    );
}

#[test]
fn agent_rejects_a_bad_mode_before_creating_anything() {
    let w = World::new();
    let app = w.repo("app");
    w.wt()
        .args(["agent", "x", "p", "--mode", "yolo", "--repo"])
        .arg(&app)
        .assert()
        .failure()
        .stderr(predicate::str::contains("Invalid mode \"yolo\""));
    assert!(!w.dev().join("app-x").exists());
}

#[test]
fn agent_on_an_existing_worktree_starts_the_agent_without_a_terminal() {
    let w = World::new();
    let app = w.repo("app");
    w.fake_orca();
    w.git(&app, &["worktree", "add", "-q", "-b", "x", "../app-x"]);
    w.write_config("[defaults]\nide = \"orca\"\n");
    w.wt()
        .args(["agent", "x", "go", "--repo"])
        .arg(&app)
        .assert()
        .success()
        .stderr(predicate::str::contains("✓ Agent started"));
}

#[test]
fn the_tui_needs_a_terminal() {
    let w = World::new();
    w.wt()
        .assert()
        .failure()
        .stderr(predicate::str::contains("wt watch --headless"));
}

#[test]
fn update_without_a_receipt_explains_how_to_reinstall() {
    let w = World::new();
    w.wt()
        .args(["update", "--check"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no install receipt"))
        .stderr(predicate::str::contains("forest-installer.sh"));
}
