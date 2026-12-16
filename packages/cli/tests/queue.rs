mod common;

use common::World;
use predicates::prelude::*;

const TASKS: &str = r#"{"results":[
 {"id":"6cFvM833Wp4whXXW","content":"Fix login","project_id":"P1","labels":["Agent Ready"],"added_at":"2026-01-02"},
 {"id":"7dGwN944Xq5xiYYX","content":"Later","project_id":"P1","labels":["Agent Ready"],"added_at":"2026-01-01","due":{"date":"2099-01-01"}}
],"next_cursor":null}"#;

fn setup(w: &World) -> std::path::PathBuf {
    let app = w.repo("app");
    w.write_config(&format!(
        "repos = [\"{p}\"]\n[defaults]\nide = \"orca\"\n[usage]\nenabled = false\n[todoist]\ntoken_command = \"echo tok\"\n[[todoist.rules]]\nproject = \"Work\"\npath = \"{p}\"\n",
        p = app.display()
    ));
    app
}

#[test]
fn queue_lists_ready_tasks_with_their_route() {
    let mut server = mockito::Server::new();
    server
        .mock("GET", "/tasks?label=Agent%20Ready")
        .with_body(TASKS)
        .create();
    server
        .mock("GET", "/projects")
        .with_body(r#"{"results":[{"id":"P1","name":"Work"}],"next_cursor":null}"#)
        .create();
    let w = World::new();
    let app = setup(&w);
    w.wt()
        .env("WT_TODOIST_URL", server.url())
        .arg("queue")
        .assert()
        .success()
        .stdout(predicate::str::contains("6cFvM833Wp4whXXW   ready"))
        .stdout(predicate::str::contains(format!(
            "Fix login  → {}",
            app.display()
        )))
        .stdout(predicate::str::contains("from 2099-01-01"));
}

#[test]
fn queue_start_runs_the_next_due_task_and_labels_it_working() {
    let mut server = mockito::Server::new();
    server
        .mock("GET", "/tasks?label=Agent%20Ready")
        .with_body(TASKS)
        .create();
    server
        .mock("GET", "/projects")
        .with_body(r#"{"results":[{"id":"P1","name":"Work"}],"next_cursor":null}"#)
        .create();
    let labels = server
        .mock("POST", "/tasks/6cFvM833Wp4whXXW")
        .match_body(mockito::Matcher::JsonString(
            r#"{"labels":["Agent Working"]}"#.into(),
        ))
        .with_body("{}")
        .create();
    let w = World::new();
    w.fake_orca();
    setup(&w);
    w.wt()
        .env("WT_TODOIST_URL", server.url())
        .args(["queue", "start"])
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "(branch agent/fix-login-6cFvM833Wp4whXXW)",
        ));
    labels.assert();
    assert!(
        w.dev()
            .join("app-agent-fix-login-6cFvM833Wp4whXXW")
            .exists()
    );
    assert!(
        w.tool_log("orca")
            .contains("Let's tackle this task https://app.todoist.com/app/task/6cFvM833Wp4whXXW")
    );
}
