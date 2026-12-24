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

#[test]
fn an_unrouted_task_is_listed_and_never_written() {
    let mut server = mockito::Server::new();
    server
        .mock("GET", "/tasks?label=Agent%20Ready")
        .with_body(TASKS)
        .create();
    server
        .mock("GET", "/projects")
        .with_body(r#"{"results":[{"id":"P1","name":"Another computer"}],"next_cursor":null}"#)
        .create();
    let writes = server
        .mock("POST", mockito::Matcher::Any)
        .expect(0)
        .create();
    let w = World::new();
    setup(&w);
    w.wt()
        .env("WT_TODOIST_URL", server.url())
        .arg("queue")
        .assert()
        .success()
        .stdout(predicate::str::contains("Fix login  unrouted"));
    w.wt()
        .env("WT_TODOIST_URL", server.url())
        .args(["queue", "start"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "No Ready task that a rule here routes is due.",
        ));
    writes.assert();
}

#[test]
fn tasks_filters_the_lists_and_prints_json() {
    let mut server = mockito::Server::new();
    server
        .mock("GET", "/tasks?label=Agent%20Error")
        .with_body(r#"{"results":[{"id":"ERR1","content":"Broke","project_id":"P1","labels":["Agent Error"]}],"next_cursor":null}"#)
        .create();
    server
        .mock("GET", "/projects")
        .with_body(r#"{"results":[{"id":"P1","name":"Work"}],"next_cursor":null}"#)
        .create();
    server
        .mock("GET", "/tasks?project_id=P1")
        .with_body(
            r#"{"results":[
 {"id":"A","content":"Head","project_id":"P1","labels":["Agent Ready"],"description":"next: B"},
 {"id":"B","content":"Second","project_id":"P1"},
 {"id":"LONE","content":"Forgotten","project_id":"P1"}
],"next_cursor":null}"#,
        )
        .create();
    let w = World::new();
    setup(&w);
    let out = w
        .wt()
        .env("WT_TODOIST_URL", server.url())
        .args(["tasks", "--error", "--orphan", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["error"][0]["id"], "ERR1");
    assert_eq!(v["orphan"].as_array().unwrap().len(), 1);
    assert_eq!(v["orphan"][0]["id"], "LONE");
    assert!(v.get("ready").is_none());
}

#[test]
fn chain_prints_the_tree_of_a_finished_epic() {
    let mut server = mockito::Server::new();
    server
        .mock("GET", "/tasks/EPIC")
        .with_body(r#"{"id":"EPIC","content":"Login","project_id":"P1","checked":true}"#)
        .create();
    server
        .mock("GET", "/tasks?project_id=P1")
        .with_body(r#"{"results":[],"next_cursor":null}"#)
        .create();
    server
        .mock("GET", "/tasks/completed/by_completion_date")
        .match_query(mockito::Matcher::UrlEncoded(
            "project_id".into(),
            "P1".into(),
        ))
        .with_body(
            r#"{"items":[
 {"id":"A","content":"Head","project_id":"P1","checked":true,"description":"epic: EPIC\nnext: B"},
 {"id":"B","content":"Second","project_id":"P1","checked":true,"parent_id":"EPIC"}
],"next_cursor":null}"#,
        )
        .create();
    let w = World::new();
    setup(&w);
    w.wt()
        .env("WT_TODOIST_URL", server.url())
        .args(["chain", "https://app.todoist.com/app/task/login-EPIC"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Epic: ✓ done    Login  EPIC"))
        .stdout(predicate::str::contains("└─ ✓ done    Second  B"))
        .stdout(predicate::str::contains(
            "2 of 2 done. The chain is complete.",
        ));
}
