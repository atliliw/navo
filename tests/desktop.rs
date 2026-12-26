//! End-to-end tests for the local desktop web workbench (mock agents, no model calls).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use navo::{build_router, AgentCliConfig, DesktopState, HubConfig, SessionStore};
use serde_json::{json, Value};

fn mock_bin() -> String {
    env!("CARGO_BIN_EXE_navo").to_string()
}

fn mock_hub(workspace: &Path) -> HubConfig {
    let bin = mock_bin();
    let mut config = HubConfig::new(workspace);
    config.helper_command = bin.clone();
    config.claude = AgentCliConfig {
        program: bin.clone(),
        args: vec![
            "mock-agent".into(),
            "--role".into(),
            "claude".into(),
            "--scenario".into(),
            "collab".into(),
        ],
    };
    config.codex = AgentCliConfig {
        program: bin,
        args: vec![
            "mock-agent".into(),
            "--role".into(),
            "codex".into(),
            "--scenario".into(),
            "collab".into(),
        ],
    };
    config.max_rounds = 3;
    config.turn_timeout = Duration::from_secs(20);
    config
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("navo-{name}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

async fn spawn_desktop(workspace: PathBuf, data_dir: PathBuf) -> String {
    spawn_with_config(mock_hub(&workspace), data_dir).await
}

async fn spawn_with_config(hub: HubConfig, data_dir: PathBuf) -> String {
    let state = DesktopState {
        hub,
        data_dir: data_dir.clone(),
        mock: true,
        sessions: SessionStore::load(data_dir),
    };
    let router = build_router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral port");
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    format!("http://127.0.0.1:{port}")
}

#[tokio::test]
async fn desktop_session_api_end_to_end() {
    let workspace = temp_dir("ws");
    let data_dir = temp_dir("data");
    let base = spawn_desktop(workspace.clone(), data_dir.clone()).await;
    let client = reqwest::Client::new();

    // Static UI + config
    let index = client.get(format!("{base}/")).send().await.unwrap();
    assert!(index.status().is_success());
    let html = index.text().await.unwrap();
    assert!(html.contains("Navo"));
    assert!(html.contains(r#"rel="icon" href="/assets/navo.ico""#));
    for path in ["/favicon.ico", "/assets/navo.ico"] {
        let icon = client.get(format!("{base}{path}")).send().await.unwrap();
        assert_eq!(icon.headers()["content-type"], "image/x-icon");
        assert_eq!(
            icon.bytes().await.unwrap().as_ref(),
            include_bytes!("../web/navo.ico")
        );
    }
    assert!(html.contains(r#"translate="no""#));
    let config: Value = client
        .get(format!("{base}/api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(config["mock"], true);

    // Create a session
    let created = client
        .post(format!("{base}/api/sessions"))
        .json(&json!({ "task": "coordinate a small change in the workspace" }))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), reqwest::StatusCode::CREATED);
    let created: Value = created.json().await.unwrap();
    let id = created["id"].as_str().unwrap().to_string();

    // Poll until completed
    let deadline = Instant::now() + Duration::from_secs(30);
    let detail = loop {
        let response: Value = client
            .get(format!("{base}/api/sessions/{id}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if response["status"] == "completed" {
            break response;
        }
        if response["status"] == "failed" {
            panic!("session failed: {response}");
        }
        assert!(
            Instant::now() < deadline,
            "session did not complete: {response}"
        );
        tokio::time::sleep(Duration::from_millis(150)).await;
    };

    assert!(
        detail["output"]
            .as_str()
            .unwrap_or("")
            .contains("Claude Code completed the task"),
        "unexpected output: {detail}"
    );
    let events = detail["events"].as_array().expect("events array");
    let agents: Vec<String> = events
        .iter()
        .filter(|event| event["type"] == "turn_started")
        .map(|event| event["agent"].as_str().unwrap_or("").to_string())
        .collect();
    assert!(agents.contains(&"claude".to_string()), "agents: {agents:?}");
    assert!(agents.contains(&"codex".to_string()), "agents: {agents:?}");
    assert!(
        events.iter().any(|event| event["type"] == "message"),
        "expected agent messages in events"
    );
    assert!(
        events.iter().any(|event| event["type"] == "finished"),
        "expected finished event"
    );

    // Session list includes the session
    let list: Value = client
        .get(format!("{base}/api/sessions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        list.as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == id.as_str()),
        "session list missing {id}: {list}"
    );

    // Workspace files + preview + traversal rejection
    let files: Value = client
        .get(format!("{base}/api/sessions/{id}/files"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let paths: Vec<&str> = files
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|entry| entry["path"].as_str())
        .collect();
    assert!(paths.contains(&"plan.txt"), "files: {paths:?}");
    assert!(paths.contains(&"review.txt"), "files: {paths:?}");
    let file: Value = client
        .get(format!("{base}/api/sessions/{id}/file?path=plan.txt"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(file["content"]
        .as_str()
        .unwrap_or("")
        .contains("claude plan"));
    let traversal = client
        .get(format!(
            "{base}/api/sessions/{id}/file?path=..%2F..%2Fetc%2Fpasswd"
        ))
        .send()
        .await
        .unwrap();
    assert!(
        traversal.status().is_client_error(),
        "traversal should be rejected: {}",
        traversal.status()
    );
    let transcript = client
        .get(format!("{base}/api/sessions/{id}/transcript"))
        .send()
        .await
        .unwrap();
    assert!(transcript.status().is_success());
    assert!(transcript
        .text()
        .await
        .unwrap()
        .contains("approved: plan reviewed"));

    let _ = std::fs::remove_dir_all(workspace);
    let _ = std::fs::remove_dir_all(data_dir);
}

#[tokio::test]
async fn desktop_rejects_empty_task_and_unknown_session() {
    let workspace = temp_dir("ws2");
    let data_dir = temp_dir("data2");
    let base = spawn_desktop(workspace.clone(), data_dir.clone()).await;
    let client = reqwest::Client::new();
    let empty = client
        .post(format!("{base}/api/sessions"))
        .json(&json!({ "task": "   " }))
        .send()
        .await
        .unwrap();
    assert_eq!(empty.status(), reqwest::StatusCode::BAD_REQUEST);
    let missing = client
        .get(format!("{base}/api/sessions/does-not-exist"))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), reqwest::StatusCode::NOT_FOUND);
    let _ = std::fs::remove_dir_all(workspace);
    let _ = std::fs::remove_dir_all(data_dir);
}

#[tokio::test]
async fn per_session_lead_and_single_agent_mode() {
    let workspace = temp_dir("ws3");
    let data_dir = temp_dir("data3");
    let base = spawn_desktop(workspace.clone(), data_dir.clone()).await;
    let client = reqwest::Client::new();

    let bad = client
        .post(format!("{base}/api/sessions"))
        .json(&json!({ "task": "x", "lead_agent": "nobody" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), reqwest::StatusCode::BAD_REQUEST);

    let created: Value = client
        .post(format!("{base}/api/sessions"))
        .json(&json!({
            "task": "run with codex only",
            "lead_agent": "codex",
            "peer_review": false
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(created["lead_agent"], "codex");
    assert_eq!(created["peer_review"], false);
    let id = created["id"].as_str().unwrap().to_string();

    let deadline = Instant::now() + Duration::from_secs(30);
    let detail = loop {
        let response: Value = client
            .get(format!("{base}/api/sessions/{id}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if response["status"] == "completed" {
            break response;
        }
        if response["status"] == "failed" {
            panic!("session failed: {response}");
        }
        assert!(
            Instant::now() < deadline,
            "session did not complete: {response}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(detail["lead_agent"], "codex");
    assert_eq!(detail["peer_review"], false);
    assert!(detail["output"]
        .as_str()
        .unwrap_or("")
        .contains("Codex completed the task alone"));
    let agents: Vec<String> = detail["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| event["type"] == "turn_started")
        .map(|event| event["agent"].as_str().unwrap_or("").to_string())
        .collect();
    assert_eq!(agents, vec!["codex".to_string()]);

    let list: Value = client
        .get(format!("{base}/api/sessions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let entry = list
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == id.as_str())
        .expect("session summary");
    assert_eq!(entry["agents"], json!(["codex"]));

    let _ = std::fs::remove_dir_all(workspace);
    let _ = std::fs::remove_dir_all(data_dir);
}

#[tokio::test]
async fn cancellation_releases_workspace_and_preserves_history() {
    let ws = temp_dir("queue");
    let mut hub = mock_hub(&ws);
    *hub.claude.args.last_mut().unwrap() = "sleep".into();
    let base = spawn_with_config(hub, temp_dir("data")).await;
    let api = format!("{base}/api/sessions");
    let c = reqwest::Client::new();
    let create = |body: Value| {
        let req = c.post(&api).json(&body);
        async move {
            req.send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        }
    };
    let wait = |id: String, status: &'static str| {
        let url = format!("{api}/{id}");
        let client = c.clone();
        async move {
            for _ in 0..200 {
                let r = client
                    .get(&url)
                    .send()
                    .await
                    .unwrap()
                    .json::<Value>()
                    .await
                    .unwrap();
                if r["status"] == status {
                    return r;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            panic!("Did not reach {status}");
        }
    };
    let first = create(json!({"task":"sleep"})).await;
    let id = first["id"].as_str().unwrap();
    wait(id.into(), "running").await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let next =
        create(json!({"task":"history-marker","lead_agent":"codex","peer_review":false})).await;
    let second = next["id"].as_str().unwrap();
    wait(second.into(), "queued").await;
    assert_eq!(
        c.post(format!("{api}/{id}/cancel"))
            .send()
            .await
            .unwrap()
            .status(),
        202
    );
    wait(id.into(), "cancelled").await;
    wait(second.into(), "completed").await;
    let follow = create(
        json!({"task":"followup","parent_id":second,"lead_agent":"codex","peer_review":false}),
    )
    .await;
    let r = wait(follow["id"].as_str().unwrap().into(), "completed").await;
    let transcript = std::fs::read_to_string(r["transcript_path"].as_str().unwrap()).unwrap();
    assert!(transcript.contains("history-marker") && transcript.contains("followup"));
}

#[tokio::test]
async fn registry_workflow_persists_and_assigns_profiles() {
    let ws = temp_dir("registry");
    let data = temp_dir("profiles");
    let base = spawn_desktop(ws.clone(), data.clone()).await;
    let client = reqwest::Client::new();
    let url = format!("{base}/api/registry");
    let mut settings = client
        .get(&url)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let mut profile = settings["profiles"][0].clone();
    profile["name"] = json!("Builder");
    profile["id"] = json!("builder");
    profile["instructions"] = json!("Check formatting");
    settings["profiles"].as_array_mut().unwrap().push(profile);
    settings["workflows"] = json!([{"id":"ship","name":"Delivery","lead":"builder","reviewer":"codex","brief":"Check tests","rounds":3}]);
    let saved = client
        .post(&url)
        .json(&settings)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(
        client
            .post(&url)
            .json(&settings)
            .send()
            .await
            .unwrap()
            .status(),
        409
    );
    let restored = spawn_desktop(ws, data).await;
    let catalog = client
        .get(format!("{restored}/api/registry"))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(catalog, saved);
    let tasks = format!("{base}/api/sessions");
    let r = client
        .post(&tasks)
        .json(&json!({"task":"demo","workflow_id":"ship","peer_review":false}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(r["assignment"]["lead"]["name"], "Builder");
    assert_eq!(r["peer_review"], true);
    let mut disabled = saved.clone();
    disabled["profiles"][2]["enabled"] = json!(false);
    client
        .post(&url)
        .json(&disabled)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(
        client
            .post(&tasks)
            .json(&json!({"task":"demo","workflow_id":"ship"}))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        client
            .post(&tasks)
            .json(&json!({"task":"demo","reviewer_id":"claude","lead_agent":"claude"}))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    let endpoint = format!("{tasks}/{}", r["id"].as_str().unwrap());
    for _ in 0..200 {
        let detail = client
            .get(&endpoint)
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        if detail["status"] == "completed" {
            assert_eq!(detail["assignment"]["lead"]["enabled"], true);
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("workflow did not complete");
}

async fn checked_session(workspace: PathBuf, repairs: u8, review: &str) -> Value {
    let mut config = mock_hub(&workspace);
    *config.codex.args.last_mut().unwrap() = review.into();
    let base = spawn_with_config(config, temp_dir("delivery-data")).await;
    let client = reqwest::Client::new();
    let url = format!("{base}/api/sessions");
    let req = json!({"task":"Fix the fixture", "delivery":{"suite":"node","repairs":repairs}});
    let r = client
        .post(&url)
        .json(&req)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let endpoint = format!("{url}/{}", r["id"].as_str().unwrap());
    for _ in 0..600 {
        let row = client
            .get(&endpoint)
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        if row["status"] == "failed" || row["status"] == "completed" {
            return row;
        }
        assert!(row["output"].is_null());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("delivery did not terminate");
}

#[tokio::test]
async fn failed_test_is_repaired_then_reviewed_and_retested() {
    let ws = temp_dir("delivery");
    std::fs::write(ws.join("verify.test.cjs"),r#"require('node:test')('must be repaired',()=>require('node:assert/strict').equal(require('node:fs').readFileSync('mock-delivery.txt','utf8'),'repaired'));"#).unwrap();
    let row = checked_session(ws, 1, "collab").await;
    assert_eq!(row["status"], "completed", "{row}");
    let checks: Vec<_> = row["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["report"]["passed"].as_bool())
        .collect();
    assert_eq!(checks, vec![false, true, true]);
    assert_eq!(
        row["events"].as_array().unwrap().last().unwrap()["type"],
        "finished"
    );
    let log = std::fs::read_to_string(row["transcript_path"].as_str().unwrap()).unwrap();
    assert!(
        log.contains("must be repaired") && log.contains("APPROVE") && log.contains("Accepted")
    );
}

#[tokio::test]
async fn no_tests_and_budget_exhaustion_are_not_accepted() {
    let ws = temp_dir("empty");
    let row = checked_session(ws, 0, "collab").await;
    assert_eq!(row["status"], "failed");
    assert!(row["error"]
        .as_str()
        .unwrap()
        .contains("No successful tests"));
    let ws = temp_dir("exhausted");
    std::fs::write(
        ws.join("verify.test.cjs"),
        "require('node:test')('red',()=>{throw Error('still broken')})",
    )
    .unwrap();
    let row = checked_session(ws, 1, "collab").await;
    assert_eq!(row["status"], "failed");
    assert_eq!(
        row["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["phase"] == "tested")
            .count(),
        2
    );
    assert!(row["output"].is_null());
}

#[tokio::test]
async fn reviewer_can_block_a_passing_suite() {
    let ws = temp_dir("revision");
    std::fs::write(
        ws.join("verify.test.cjs"),
        "require('node:test')('green',()=>{})",
    )
    .unwrap();
    let row = checked_session(ws, 1, "request-changes").await;
    assert_eq!(row["status"], "failed", "{row}");
    assert_eq!(
        row["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["phase"] == "revision")
            .count(),
        2
    );
    assert!(row["output"].is_null());
}

#[tokio::test]
async fn project_routing_is_shared_by_preview_execution_and_followup() {
    let root = temp_dir("folders");
    let data = temp_dir("project-store");
    let first = root.join("one").join("service");
    let second = root.join("two").join("service");
    for path in [&first, &second] {
        std::fs::create_dir_all(path).unwrap();
    }
    std::fs::write(second.join("scope.txt"), "second").unwrap();
    std::fs::write(
        data.join("projects.json"),
        serde_json::to_vec(&[&second]).unwrap(),
    )
    .unwrap();
    let api = format!("{}/api", spawn_desktop(first.clone(), data).await);
    let http = reqwest::Client::new();
    let projects = http
        .get(format!("{api}/projects"))
        .send()
        .await
        .unwrap()
        .json::<Vec<PathBuf>>()
        .await
        .unwrap();
    assert_eq!(projects, vec![first.clone(), second.clone()]);
    let s = second.to_str().unwrap();
    let file = http
        .get(format!("{api}/sessions/current/file"))
        .query(&[("project", s), ("path", "scope.txt")])
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(file["content"], "second");
    let submit = |body: Value| http.post(format!("{api}/sessions")).json(&body).send();
    let r = submit(json!({"task":"demo","project":s,"peer_review":false}))
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(r["workspace"], s);
    for _ in 0..100 {
        let row = http
            .get(format!("{api}/sessions/{}", r["id"].as_str().unwrap()))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        if row["status"] == "completed" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(second.join("claude_final.txt").is_file());
    assert!(!first.join("claude_final.txt").exists());
    assert_eq!(
        submit(json!({"task":"cross-project","parent_id":r["id"],"project":first}))
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        submit(json!({"task":"unknown","project":root}))
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        http.get(format!("{api}/sessions/current/files"))
            .query(&[("project", root)])
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert!(http
        .post(format!("{api}/projects/remove"))
        .json(&json!({"project":second}))
        .send()
        .await
        .unwrap()
        .status()
        .is_success());
    assert!(second.join("scope.txt").is_file());
    assert_eq!(
        submit(json!({"task":"removed","project":second}))
            .await
            .unwrap()
            .status(),
        400
    );
}
