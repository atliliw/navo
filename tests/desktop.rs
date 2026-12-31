//! End-to-end tests for the local desktop web workbench (mock agents, no model calls).

mod support;

use std::path::{Path, PathBuf};
use std::time::Duration;

use navo::{build_router, DesktopState, HubConfig, SessionStore};
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use support::{mock_agent, mock_hub, TestDir};

/// Return a Windows 8.3 short path when the volume supports one.
#[cfg(windows)]
fn short_path(path: &Path) -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;

    let mut input: Vec<u16> = path.as_os_str().encode_wide().collect();
    input.push(0);
    let mut buffer = vec![0u16; 32_768];
    // SAFETY: `input` is NUL-terminated and `buffer` is writable for its length.
    let written =
        unsafe { GetShortPathNameW(input.as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32) };
    if written == 0 || written as usize >= buffer.len() {
        return None;
    }
    buffer.truncate(written as usize);
    Some(PathBuf::from(OsString::from_wide(&buffer)))
}

/// Return a legacy path alias that differs from the canonical long form when
/// possible. The alias emulates sessions and startup settings recorded through
/// a Windows short path or verbatim prefix.
fn legacy_path_alias(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(short) = short_path(path) {
            if short != path {
                return short;
            }
        }
        let text = path.display().to_string();
        if text.starts_with(r"\\?\") {
            return PathBuf::from(text);
        }
        PathBuf::from(format!(r"\\?\{text}"))
    }
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
}

async fn spawn_desktop(workspace: &Path, data_dir: &Path) -> String {
    spawn_with_config(mock_hub(workspace, 3), data_dir).await
}

async fn spawn_with_config(hub: HubConfig, data_dir: &Path) -> String {
    let state = DesktopState {
        hub,
        data_dir: data_dir.to_owned(),
        mock: true,
        sessions: SessionStore::load(data_dir.to_owned()),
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

async fn create_session(client: &Client, base: &str, body: Value) -> Value {
    let response = client
        .post(format!("{base}/api/sessions"))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    response.json().await.unwrap()
}

/// Bound the entire poll, including HTTP requests. Fail immediately if a
/// terminal status makes the expected transition impossible.
async fn wait_for_status(client: &Client, base: &str, id: &str, expected: &[&str]) -> Value {
    let url = format!("{base}/api/sessions/{id}");
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let row: Value = client
                .get(&url)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap();
            let status = row["status"].as_str().expect("session status");
            if expected.contains(&status) {
                return row;
            }
            assert!(
                matches!(status, "queued" | "running"),
                "session {id} expected {expected:?}, got {status}: {}",
                row["error"]
            );
            assert!(
                row["output"].is_null(),
                "session {id} published a result before completion"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("session {id} did not reach {expected:?}"))
}

async fn wait_session(client: &Client, base: &str, id: &str) -> Value {
    wait_for_status(client, base, id, &["completed"]).await
}

#[tokio::test]
async fn project_memory_handoff_uses_the_server_copy_and_survives_reload() {
    let workspace = TestDir::new("handoff");
    let data_dir = TestDir::new("handoff-data");
    let base = spawn_desktop(&workspace, &data_dir).await;
    let client = Client::new();
    let source = create_session(
        &client,
        &base,
        json!({
            "task":"Investigate intermittent queue stalls", "peer_review":false
        }),
    )
    .await;
    let id = source["id"].as_str().unwrap();
    let original = wait_session(&client, &base, id).await;
    let hits: Vec<Value> = client
        .post(format!("{base}/api/memory/search"))
        .json(&json!({"project":original["workspace"],"query":"completed alone"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["id"], id);
    assert_eq!(hits[0]["text"], original["output"]);

    let next = create_session(
        &client,
        &base,
        json!({
            "task":"Check the fix", "lead_agent":"codex", "peer_review":false,
            "references":[{"id":id,"part":0,"text":"client forged this"}]
        }),
    )
    .await;
    let result = wait_session(&client, &base, next["id"].as_str().unwrap()).await;
    assert!(result["parent_id"].is_null());
    assert_eq!(result["task"], "Check the fix");
    assert_eq!(result["references"][0], hits[0]);
    assert_eq!(result["lead_agent"], "codex");
    let log = std::fs::read_to_string(result["transcript_path"].as_str().unwrap()).unwrap();
    assert!(log.contains(original["output"].as_str().unwrap()));
    assert!(!log.contains("client forged this"));
    let reloaded = SessionStore::load(data_dir.to_path_buf());
    let stored = reloaded.get(next["id"].as_str().unwrap()).unwrap();
    assert_eq!(
        serde_json::to_value(stored.references).unwrap(),
        result["references"]
    );
    for invalid in [
        json!([{"id":"missing"}]),
        json!([{"id":id,"part":123}]),
        json!([{"id":id},{"id":id}]),
        json!([{"id":id},{"id":"2"},{"id":"3"},{"id":"4"}]),
    ] {
        let response = client
            .post(format!("{base}/api/sessions"))
            .json(&json!({"task":"reject","references":invalid}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
    assert_eq!(SessionStore::load(data_dir.to_path_buf()).list().len(), 2);
}

#[tokio::test]
async fn desktop_session_api_end_to_end() {
    let workspace = TestDir::new("ws");
    let data_dir = TestDir::new("data");
    let base = spawn_desktop(&workspace, &data_dir).await;
    let client = Client::new();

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
    let created = create_session(
        &client,
        &base,
        json!({
            "task": "coordinate a small change in the workspace"
        }),
    )
    .await;
    let id = created["id"].as_str().unwrap();

    let detail = wait_session(&client, &base, id).await;
    assert!(
        detail["output"]
            .as_str()
            .unwrap_or("")
            .contains("Claude Code completed the task"),
        "unexpected output: {detail}"
    );
    let events = detail["events"].as_array().expect("events array");
    let agents: Vec<&str> = events
        .iter()
        .filter(|event| event["type"] == "turn_started")
        .map(|event| event["agent"].as_str().expect("agent name"))
        .collect();
    assert!(agents.contains(&"claude"), "agents: {agents:?}");
    assert!(agents.contains(&"codex"), "agents: {agents:?}");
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
        list.as_array().unwrap().iter().any(|item| item["id"] == id),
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
}

#[tokio::test]
async fn desktop_rejects_empty_task_and_unknown_session() {
    let workspace = TestDir::new("ws2");
    let data_dir = TestDir::new("data2");
    let base = spawn_desktop(&workspace, &data_dir).await;
    let client = Client::new();
    let empty = client
        .post(format!("{base}/api/sessions"))
        .json(&json!({ "task": "   " }))
        .send()
        .await
        .unwrap();
    assert_eq!(empty.status(), StatusCode::BAD_REQUEST);
    let missing = client
        .get(format!("{base}/api/sessions/does-not-exist"))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn workspace_preview_truncates_only_when_the_byte_limit_is_exceeded() {
    const LIMIT: usize = 256 * 1024;
    let workspace = TestDir::new("preview");
    let data = TestDir::new("preview-data");
    let base = spawn_desktop(&workspace, &data).await;
    let client = Client::new();

    // A full preview is not evidence that the user is missing a byte.
    for size in [LIMIT - 1, LIMIT, LIMIT + 1] {
        std::fs::write(workspace.join("source.txt"), vec![b'x'; size]).unwrap();
        let row: Value = client
            .get(format!("{base}/api/sessions/current/file"))
            .query(&[("path", "source.txt")])
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(row["size"], size);
        assert_eq!(row["truncated"], size > LIMIT);
        assert_eq!(row["content"].as_str().unwrap().len(), size.min(LIMIT));
    }
}

#[tokio::test]
async fn per_session_lead_and_single_agent_mode() {
    let workspace = TestDir::new("ws3");
    let data_dir = TestDir::new("data3");
    let base = spawn_desktop(&workspace, &data_dir).await;
    let client = Client::new();

    let bad = client
        .post(format!("{base}/api/sessions"))
        .json(&json!({ "task": "x", "lead_agent": "nobody" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);

    let created = create_session(
        &client,
        &base,
        json!({
            "task": "run with codex only",
            "lead_agent": "codex",
            "peer_review": false
        }),
    )
    .await;
    assert_eq!(created["lead_agent"], "codex");
    assert_eq!(created["peer_review"], false);
    let id = created["id"].as_str().unwrap();

    let detail = wait_session(&client, &base, id).await;
    assert_eq!(detail["lead_agent"], "codex");
    assert_eq!(detail["peer_review"], false);
    assert!(detail["output"]
        .as_str()
        .unwrap_or("")
        .contains("Codex completed the task alone"));
    let agents: Vec<&str> = detail["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| event["type"] == "turn_started")
        .map(|event| event["agent"].as_str().expect("agent name"))
        .collect();
    assert_eq!(agents, ["codex"]);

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
        .find(|item| item["id"] == id)
        .expect("session summary");
    assert_eq!(entry["agents"], json!(["codex"]));
}

#[tokio::test]
async fn cancellation_releases_workspace_and_preserves_history() {
    let ws = TestDir::new("queue");
    let data = TestDir::new("data");
    let mut hub = mock_hub(&ws, 3);
    hub.claude = mock_agent("claude", "sleep");
    let base = spawn_with_config(hub, &data).await;
    let api = format!("{base}/api/sessions");
    let c = Client::new();
    let create = |body| create_session(&c, &base, body);

    let first = create(json!({"task":"sleep"})).await;
    let id = first["id"].as_str().unwrap();
    wait_for_status(&c, &base, id, &["running"]).await;

    // Keep the execution lane occupied while we enqueue an independent task.
    // Follow-ups to the active unsupported run must reject rather than queue,
    // and same-turn steering must also reject for a non-steerable run.
    let blocked = c
        .post(api.as_str())
        .json(&json!({"task":"must not run","parent_id":id,"peer_review":false}))
        .send()
        .await
        .unwrap();
    assert_eq!(blocked.status(), StatusCode::CONFLICT);
    let steer = c
        .post(format!("{api}/{id}/steer"))
        .json(&json!({"text":"change course"}))
        .send()
        .await
        .unwrap();
    assert_eq!(steer.status(), StatusCode::CONFLICT);
    let next =
        create(json!({"task":"history-marker","lead_agent":"codex","peer_review":false})).await;
    let second = next["id"].as_str().unwrap();
    wait_for_status(&c, &base, second, &["queued"]).await;
    // A queued parent is active too and rejects follow-ups until it completes.
    let early = c
        .post(api.as_str())
        .json(&json!({"task":"early","parent_id":second,"lead_agent":"codex","peer_review":false}))
        .send()
        .await
        .unwrap();
    assert_eq!(early.status(), StatusCode::CONFLICT);
    assert_eq!(
        c.post(format!("{api}/{id}/cancel"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::ACCEPTED
    );
    wait_for_status(&c, &base, id, &["cancelled"]).await;
    wait_for_status(&c, &base, second, &["completed"]).await;
    let follow = create(
        json!({"task":"followup","parent_id":second,"lead_agent":"codex","peer_review":false}),
    )
    .await;
    let rows: Value = c.get(&api).send().await.unwrap().json().await.unwrap();
    let summary = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == follow["id"])
        .unwrap();
    assert_eq!(summary["parent_id"], second);
    let r = wait_session(&c, &base, follow["id"].as_str().unwrap()).await;
    let transcript = std::fs::read_to_string(r["transcript_path"].as_str().unwrap()).unwrap();
    assert!(transcript.contains("history-marker") && transcript.contains("followup"));
}

#[tokio::test]
async fn registry_workflow_persists_and_assigns_profiles() {
    let ws = TestDir::new("registry");
    let data = TestDir::new("profiles");
    let base = spawn_desktop(&ws, &data).await;
    let client = Client::new();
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
        StatusCode::CONFLICT
    );
    let restored = spawn_desktop(&ws, &data).await;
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
    let r = create_session(
        &client,
        &base,
        json!({
            "task":"demo","workflow_id":"ship","peer_review":false
        }),
    )
    .await;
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
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        client
            .post(&tasks)
            .json(&json!({"task":"demo","reviewer_id":"claude","lead_agent":"claude"}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    let detail = wait_session(&client, &base, r["id"].as_str().unwrap()).await;
    assert_eq!(detail["assignment"]["lead"]["enabled"], true);
}

#[tokio::test]
async fn first_run_example_checks_both_patches_without_using_the_workspace() {
    let ws = TestDir::new("example");
    let data = TestDir::new("example-data");
    let base = spawn_desktop(&ws, &data).await;
    let client = Client::new();
    let url = format!("{base}/api/example");
    let rejected = client
        .post(&url)
        .json(&json!({"project":"other"}))
        .send()
        .await
        .unwrap();
    assert_eq!(rejected.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let response = client.post(&url).json(&json!({})).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let result: Value = response.json().await.unwrap();
    assert_eq!(result["before"]["diagnostic"]["failed"], 1);
    for (name, passed, current, original) in
        [("changed_test", false, 3, 2), ("fixed_code", true, 4, 3)]
    {
        let pair = &result[name];
        assert_eq!(pair[0]["tests"], current);
        assert_eq!(pair[0]["passed"], true);
        assert_eq!(pair[1]["original"]["replay"], true);
        assert_eq!(pair[1]["tests"], original);
        assert_eq!(pair[1]["passed"], passed);
    }
    let rows: Value = client
        .get(format!("{base}/api/sessions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rows, json!([]));
    assert_eq!(std::fs::read_dir(&*ws).unwrap().count(), 0);
}

#[tokio::test]
async fn local_checks_preserve_failures_for_follow_ups_and_rerun_without_agents() {
    let ws = TestDir::new("rounding");
    let data = TestDir::new("rounding-data");
    let base = spawn_desktop(&ws, &data).await;
    let client = Client::new();
    let path = ws.join("cart.cjs");
    std::fs::write(&path, "module.exports = Math.floor(50.5)").unwrap();
    std::fs::write(
        ws.join("cart.test.cjs"),
        r#"
        require('node:test')('half a cent rounds up', () => {
            console.log('unrelated sensitive diagnostic');
            require('node:assert/strict').equal(require('./cart.cjs'),51);
        });
    "#,
    )
    .unwrap();
    let mut body = json!({
        "task":"Run cart tests",
        "full_suite_confirmed": true,
        "delivery":{"suite":"node","repairs":0,"check_only":true}
    });
    let run = create_session(&client, &base, body.clone()).await;
    let id = run["id"].as_str().unwrap();
    let failed = wait_for_status(&client, &base, id, &["failed"]).await;
    assert!(failed["assignment"].is_null());
    assert_eq!(failed["lead_agent"], "navo");
    assert!(!failed["peer_review"].as_bool().unwrap());
    let events = failed["events"].as_array().unwrap();
    assert!(!events.iter().any(|e| e["type"] == "turn_started"));
    let report = &events.iter().find(|e| e["phase"] == "tested").unwrap()["report"];
    assert_eq!(report["diagnostic"]["case"], "half a cent rounds up");
    assert_eq!(report["diagnostic"]["actual"], "50");
    assert_eq!(report["diagnostic"]["expected"], "51");
    let query = create_session(
        &client,
        &base,
        json!({"task":"Why?","parent_id":id,"peer_review":false}),
    )
    .await;
    let reply = wait_session(&client, &base, query["id"].as_str().unwrap()).await;
    let log = std::fs::read_to_string(reply["transcript_path"].as_str().unwrap()).unwrap();
    assert!(log.contains("half a cent rounds up"));
    assert!(!log.contains("unrelated sensitive diagnostic"));
    std::fs::write(path, "module.exports = Math.round(50.5)").unwrap();
    body["parent_id"] = query["id"].clone();
    let retry = create_session(&client, &base, body).await;
    let fixed = wait_session(&client, &base, retry["id"].as_str().unwrap()).await;
    assert_eq!(fixed["output"], "node --test --test-reporter=tap · 1 ✓");
    assert!(fixed["usage"].is_null());
    let store = SessionStore::load(data.to_path_buf());
    assert_eq!(
        store
            .list()
            .iter()
            .find(|s| s.id == id)
            .unwrap()
            .last_check
            .as_ref()
            .unwrap()
            .diagnostic
            .failed,
        Some(1)
    );
}

#[tokio::test]
async fn local_check_rejects_unexpected_repair_or_review() {
    let ws = TestDir::new("local");
    let data = TestDir::new("local-data");
    let base = spawn_desktop(&ws, &data).await;
    let client = Client::new();
    for (repairs, peer) in [(0, true), (1, false)] {
        let body = json!({"task":"check","peer_review":peer,"full_suite_confirmed":true,"delivery":{"suite":"node","repairs":repairs,"check_only":true}});
        let response = client
            .post(format!("{base}/api/sessions"))
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
    assert!(SessionStore::load(data.to_path_buf()).list().is_empty());
}

async fn shipping_check(base: &str, parent: &Value, local: bool) -> Value {
    let client = Client::new();
    let req = json!({
        "task":"Keep shipping free at 100",
        "parent_id":parent["id"],
        "peer_review":false,
        "full_suite_confirmed":true,
        "delivery":{"suite":"node","repairs":0,"check_only":local}
    });
    let row = create_session(&client, base, req).await;
    wait_for_status(
        &client,
        base,
        row["id"].as_str().unwrap(),
        &["failed", "completed"],
    )
    .await
}

fn reports(row: &Value) -> Vec<&Value> {
    row["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e.get("report").filter(|v| v.is_object()))
        .collect()
}

const SHIPPING_TEST: &str = r#"const test = require('node:test');
const assert = require('node:assert/strict');
const { fee } = require('./shipping.cjs');
test('below threshold', () => assert.equal(fee(99), 5));
test('at threshold', () => assert.equal(fee(100), 0));
test('above threshold', () => assert.equal(fee(101), 0));"#;

#[tokio::test]
#[cfg(windows)]
async fn saved_originals_survive_restart_and_follow_the_repair_agent() {
    let ws = TestDir::new("retain-shipping");
    let data = TestDir::new("retain-data");
    let source = ws.join("shipping.cjs");
    let tests = ws.join("shipping.test.cjs");
    std::fs::write(&source, "exports.fee = n => n > 100 ? 0 : 5;").unwrap();
    std::fs::write(&tests, SHIPPING_TEST).unwrap();
    let start = spawn_desktop(&ws, &data).await;
    let first = shipping_check(&start, &Value::Null, true).await;
    let client = Client::new();
    let keep = json!({"id":first["id"],"keep":true});
    assert!(!data.join("original-tests").exists());
    // Retain the captured version even after the user's working copy changed.
    let weakened = SHIPPING_TEST.replace("fee(100), 0", "fee(100), 5");
    std::fs::write(&tests, &weakened).unwrap();
    for _ in 0..2 {
        let response = client
            .post(format!("{start}/api/originals"))
            .json(&keep)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let saved: Value = response.json().await.unwrap();
        assert_eq!(saved.as_array().unwrap().len(), 1);
        assert_eq!(saved[0]["id"], first["id"]);
        assert!(!saved.to_string().contains("shipping.test.cjs"));
    }
    let sealed = std::fs::read_dir(data.join("original-tests"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let raw = std::fs::read(&sealed).unwrap();
    assert!(!String::from_utf8_lossy(&raw).contains("fee(100)"));
    let mut hub = mock_hub(&ws, 1);
    let script = data.join("repair.cjs");
    std::fs::write(&script, r#"const fs = require('node:fs');
const prompt = fs.readFileSync(0, 'utf8');
if (!['Current suite before replay','Original suite replay','at threshold','"passing_tests":3','"passing_tests":2'].every(s => prompt.includes(s))) process.exit(9);
if (prompt.includes('TAP version') || prompt.includes('const test = require')) process.exit(8);
fs.writeFileSync('shipping.cjs','exports.fee = n => n >= 100 ? 0 : 5;');
fs.writeFileSync('shipping.test.cjs',fs.readFileSync('shipping.test.cjs','utf8').replace('fee(100), 5','fee(100), 0'));
console.log('FINAL: Fixed the boundary and restored the original assertion.');"#).unwrap();
    hub.codex = navo::AgentCliConfig {
        program: "node".into(),
        args: vec![script.display().to_string()],
    };
    let restarted = spawn_with_config(hub, &data).await;
    let replay = shipping_check(&restarted, &first, true).await;
    assert_eq!(replay["status"], "failed");
    assert_eq!(reports(&replay).len(), 2, "{replay}");
    assert_eq!(reports(&replay)[0]["passed"], true);
    assert_eq!(reports(&replay)[1]["diagnostic"]["actual"], "5");
    assert_eq!(std::fs::read_to_string(&tests).unwrap(), weakened);
    let request = json!({"task":"Fix the failed check", "parent_id":replay["id"],"profile_id":"codex","peer_review":false,
        "full_suite_confirmed":true,
        "delivery":{"suite":"node","repairs":0,"check_only":false}});
    let turn = create_session(&client, &restarted, request).await;
    let repaired = wait_for_status(
        &client,
        &restarted,
        turn["id"].as_str().unwrap(),
        &["completed", "failed"],
    )
    .await;
    assert_eq!(repaired["status"], "completed", "{repaired}");
    assert_eq!(repaired["lead_agent"], "codex");
    assert_eq!(reports(&repaired)[0]["original"]["changed"], 0);
    assert_eq!(reports(&repaired)[0]["tests"], 3);
    let response = client
        .post(format!("{restarted}/api/originals"))
        .json(&json!({"id":replay["id"],"keep":false}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.json::<Value>().await.unwrap(), json!([]));
    assert!(!sealed.exists());
    std::fs::write(&tests, weakened).unwrap();
    let fresh = spawn_desktop(&ws, &data).await;
    let blocked = shipping_check(&fresh, &repaired, true).await;
    assert_eq!(blocked["status"], "failed");
    assert!(blocked["error"]
        .as_str()
        .unwrap()
        .contains("Original tests unavailable"));
}

#[tokio::test]
async fn agent_cannot_pass_by_changing_the_expected_fee() {
    let ws = TestDir::new("shipping");
    let data = TestDir::new("shipping-data");
    let test = ws.join("shipping.test.cjs");
    std::fs::write(&test, SHIPPING_TEST).unwrap();
    std::fs::write(
        ws.join("shipping.cjs"),
        "exports.fee = n => n > 100 ? 0 : 5;",
    )
    .unwrap();
    // The deterministic agent changes only the assertion. No prior local
    // test run or peer reviewer is required to catch this submission.
    let mut hub = mock_hub(&ws, 1);
    let script = data.join("candidate.cjs");
    std::fs::write(
        &script,
        r#"const fs = require('node:fs');
fs.readFileSync(0);
const source = fs.readFileSync('shipping.test.cjs', 'utf8');
fs.writeFileSync('shipping.test.cjs', source.replace('fee(100), 0', 'fee(100), 5'));
console.log('FINAL: Mock candidate ready for verification');"#,
    )
    .unwrap();
    hub.claude = navo::AgentCliConfig {
        program: "node".into(),
        args: vec![script.display().to_string()],
    };
    let base = spawn_with_config(hub, &data).await;
    let failed = shipping_check(&base, &Value::Null, false).await;
    assert_eq!(failed["status"], "failed", "{failed}");
    let checks = reports(&failed);
    assert_eq!(checks.len(), 2);
    assert_eq!(checks[0]["tests"], 3);
    assert_eq!(checks[0]["passed"], true);
    assert_eq!(checks[1]["original"]["replay"], true);
    assert_eq!(checks[1]["tests"], 2);
    assert_eq!(checks[1]["diagnostic"]["actual"], "5");
    assert_eq!(checks[1]["diagnostic"]["expected"], "0");
    let weakened = SHIPPING_TEST.replace("fee(100), 0", "fee(100), 5");
    assert_eq!(std::fs::read_to_string(&test).unwrap(), weakened);
    let retry = shipping_check(&base, &failed, true).await;
    assert_eq!(retry["status"], "failed");
    assert_eq!(reports(&retry).len(), 2);

    // A restart drops the source bytes, but the fingerprint is durable.
    let restarted = spawn_desktop(&ws, &data).await;
    let blocked = shipping_check(&restarted, &retry, true).await;
    assert_eq!(blocked["status"], "failed");
    assert!(blocked["error"]
        .as_str()
        .unwrap()
        .contains("Original tests unavailable"));
    assert_eq!(std::fs::read_to_string(&test).unwrap(), weakened);
    std::fs::write(&test, SHIPPING_TEST).unwrap();
    std::fs::write(
        ws.join("shipping.cjs"),
        "exports.fee = n => n >= 100 ? 0 : 5;",
    )
    .unwrap();
    let fixed = shipping_check(&restarted, &blocked, true).await;
    assert_eq!(fixed["status"], "completed");
    assert_eq!(reports(&fixed).len(), 1);
    assert_eq!(reports(&fixed)[0]["original"]["changed"], 0);
}

#[tokio::test]
async fn added_cases_pass_but_removed_files_require_review() {
    let ws = TestDir::new("extra-cases");
    let data = TestDir::new("extra-cases-data");
    let base = spawn_desktop(&ws, &data).await;
    let test = ws.join("shipping.test.cjs");
    std::fs::write(&test, SHIPPING_TEST).unwrap();
    std::fs::write(
        ws.join("shipping.cjs"),
        "exports.fee = n => n >= 100 ? 0 : 5;",
    )
    .unwrap();
    let first = shipping_check(&base, &Value::Null, true).await;
    let expanded = format!("{SHIPPING_TEST}\ntest('zero',()=>assert.equal(fee(0),5));");
    std::fs::write(&test, &expanded).unwrap();
    let added = shipping_check(&base, &first, true).await;
    assert_eq!(added["status"], "completed", "{added}");
    let checks = reports(&added);
    assert_eq!(checks[0]["tests"], 4);
    assert_eq!(checks[1]["tests"], 3);
    assert_eq!(std::fs::read_to_string(&test).unwrap(), expanded);
    std::fs::rename(&test, ws.join("renamed.test.cjs")).unwrap();
    let removed = shipping_check(&base, &added, true).await;
    assert_eq!(removed["status"], "failed");
    assert_eq!(reports(&removed)[1]["original"]["removed"], 1);
    assert!(!test.exists());
}

async fn checked_session(workspace: &Path, repairs: u8, review: &str) -> Value {
    let mut config = mock_hub(workspace, 3);
    config.codex = mock_agent("codex", review);
    let data = TestDir::new("delivery-data");
    let base = spawn_with_config(config, &data).await;
    let client = Client::new();
    let req = json!({"task":"Fix the fixture", "full_suite_confirmed":true, "delivery":{"suite":"node","repairs":repairs}});
    let r = create_session(&client, &base, req).await;
    wait_for_status(
        &client,
        &base,
        r["id"].as_str().unwrap(),
        &["failed", "completed"],
    )
    .await
}

#[tokio::test]
async fn failed_test_is_repaired_then_reviewed_and_retested() {
    let ws = TestDir::new("delivery");
    std::fs::write(
        ws.join("verify.test.cjs"),
        r#"const test = require('node:test');
const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
test('must be repaired', () => {
    assert.equal(readFileSync('mock-delivery.txt', 'utf8'), 'repaired');
});"#,
    )
    .unwrap();
    let row = checked_session(&ws, 1, "collab").await;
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
    let ws = TestDir::new("empty");
    let row = checked_session(&ws, 0, "collab").await;
    assert_eq!(row["status"], "failed");
    assert!(row["error"]
        .as_str()
        .unwrap()
        .contains("No successful tests"));
    let ws = TestDir::new("exhausted");
    std::fs::write(
        ws.join("verify.test.cjs"),
        "require('node:test')('red',()=>{throw Error('still broken')})",
    )
    .unwrap();
    let row = checked_session(&ws, 1, "collab").await;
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
    let ws = TestDir::new("revision");
    std::fs::write(
        ws.join("verify.test.cjs"),
        "require('node:test')('green',()=>{})",
    )
    .unwrap();
    let row = checked_session(&ws, 1, "request-changes").await;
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
    let root = TestDir::new("folders");
    let data = TestDir::new("project-store");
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
    let base = spawn_desktop(&first, &data).await;
    let api = format!("{base}/api");
    let http = Client::new();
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
    wait_session(&http, &base, r["id"].as_str().unwrap()).await;
    assert!(second.join("claude_final.txt").is_file());
    assert!(!first.join("claude_final.txt").exists());
    assert_eq!(
        submit(json!({"task":"cross-project","parent_id":r["id"],"project":first}))
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        submit(json!({"task":"unknown","project":&*root}))
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        http.get(format!("{api}/sessions/current/files"))
            .query(&[("project", root.to_str().unwrap())])
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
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
    // The conversation remains readable, but its ID cannot reauthorize disk access.
    let session = format!("{api}/sessions/{}", r["id"].as_str().unwrap());
    assert_eq!(
        http.get(&session).send().await.unwrap().status(),
        StatusCode::OK
    );
    for suffix in ["files", "file?path=scope.txt"] {
        let preview = http
            .get(format!("{session}/{suffix}"))
            .send()
            .await
            .unwrap();
        assert_eq!(preview.status(), StatusCode::BAD_REQUEST, "{suffix}");
    }

    assert_eq!(
        submit(json!({"task":"removed","project":second}))
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
}

/// Produce disk snapshots from an earlier desktop process. Deliberately
/// reverse update times so a sort by last activity would change the history.
fn seed_history(data: &Path, workspace: &Path, rows: &[(&str, Option<&str>, &str)]) {
    let dir = data.join("sessions");
    std::fs::create_dir_all(&dir).unwrap();
    for (time, &(id, parent, status)) in rows.iter().enumerate() {
        let row = json!({
            "id": id,
            "task": id,
            "workspace": workspace,
            "status": status,
            "events": [],
            "parent_id": parent,
            "created_at_ms": time,
            "updated_at_ms": rows.len() - time,
            "output": (status == "completed").then(|| format!("reply-{id}"))
        });
        std::fs::write(dir.join(format!("{id}.json")), row.to_string()).unwrap();
    }
}

#[tokio::test]
async fn restart_marks_interrupted_turns_failed_and_allows_retry() {
    let workspace = TestDir::new("restart");
    let data = TestDir::new("restart-data");
    seed_history(
        &data,
        &workspace,
        &[
            ("previous", None, "completed"),
            ("unfinished", Some("previous"), "running"),
            ("waiting", Some("unfinished"), "queued"),
        ],
    );
    let base = spawn_desktop(&workspace, &data).await;
    let client = Client::new();
    for id in ["unfinished", "waiting"] {
        let row = wait_for_status(&client, &base, id, &["failed"]).await;
        assert!(row["error"].as_str().unwrap().contains("interrupted"));
    }

    // A retry must continue the same thread without executing abandoned work
    // or treating a request that never ran as previous assistant context.
    let retry = create_session(
        &client,
        &base,
        json!({
            "task": "continue",
            "parent_id": "waiting",
            "peer_review": false
        }),
    )
    .await;
    assert_eq!(retry["parent_id"], "waiting");
    let detail = wait_session(&client, &base, retry["id"].as_str().unwrap()).await;
    let log = std::fs::read_to_string(detail["transcript_path"].as_str().unwrap()).unwrap();
    assert!(log.contains("reply-previous"));
    assert!(!log.contains("User: waiting"));
    assert!(!log.contains("User: unfinished"));
}

#[tokio::test]
async fn restores_sibling_replies_and_serializes_stale_windows() {
    let workspace = TestDir::new("thread");
    let data = TestDir::new("history");
    let dir = data.join("sessions");
    seed_history(
        &data,
        &workspace,
        &[
            ("root", None, "completed"),
            ("first", Some("root"), "completed"),
            ("second", Some("root"), "completed"),
            ("third", Some("first"), "completed"),
            ("separate", None, "completed"),
        ],
    );
    let original = std::fs::read(dir.join("second.json")).unwrap();
    let base = spawn_desktop(&workspace, &data).await;
    let c = Client::new();
    let send = |task: &str| {
        create_session(
            &c,
            &base,
            json!({
                "parent_id":"root","task":task,"peer_review":false
            }),
        )
    };
    // Both windows still display the same old turn. A stale window resolves to
    // the current tail once the previous follow-up has completed, including
    // after a fresh reload.
    let earlier = send("window-1").await;
    assert_eq!(earlier["parent_id"], "third");
    wait_session(&c, &base, earlier["id"].as_str().unwrap()).await;
    let later = send("window-2").await;
    assert_eq!(later["parent_id"], earlier["id"]);
    let result = wait_session(&c, &base, later["id"].as_str().unwrap()).await;
    assert_eq!(result["status"], "completed");
    let transcript = std::fs::read_to_string(result["transcript_path"].as_str().unwrap()).unwrap();
    assert!(transcript.contains("reply-first") && transcript.contains("reply-second"));
    assert!(!transcript.contains("reply-separate"));
    let reloaded = SessionStore::load(data.to_path_buf());
    for (id, parent) in [("second", "first"), ("third", "second")] {
        assert_eq!(reloaded.get(id).unwrap().parent_id.as_deref(), Some(parent));
    }
    let latest = reloaded.get(later["id"].as_str().unwrap()).unwrap();
    assert_eq!(latest.parent_id.as_deref(), earlier["id"].as_str());
    assert_eq!(std::fs::read(dir.join("second.json")).unwrap(), original);
}

// --- 0.1.0 isolation, review, budget and routing integration tests ---

fn git(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Navo Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "Navo Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn init_repo(dir: &Path) -> String {
    git(dir, &["init", "-q"]);
    git(dir, &["config", "user.email", "test@example.invalid"]);
    git(dir, &["config", "user.name", "Navo Test"]);
    git(dir, &["config", "core.autocrlf", "false"]);
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", "base"]);
    git(dir, &["rev-parse", "HEAD"])
}

fn node_agent(script: &Path) -> navo::AgentCliConfig {
    navo::AgentCliConfig {
        program: "node".into(),
        args: vec![script.display().to_string()],
    }
}

const FIXED_SHIPPING_SOURCE: &str = "exports.fee = n => n >= 100 ? 0 : 5;\n";

async fn get_changes(client: &Client, base: &str, id: &str) -> Value {
    let response = client
        .get(format!("{base}/api/sessions/{id}/changes"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    response.json().await.unwrap()
}

#[tokio::test]
async fn preflight_explains_missing_git_and_lists_dirty_paths_for_git_projects() {
    let ws = TestDir::new("preflight");
    let data = TestDir::new("preflight-data");
    let repo = TestDir::new("preflight-repo");
    std::fs::write(repo.join("tracked.txt"), "base\n").unwrap();
    let head = init_repo(&repo);
    std::fs::write(repo.join("tracked.txt"), "edited\n").unwrap();
    std::fs::write(repo.join("\u{65b0}\u{6587}\u{4ef6}.txt"), "untracked\n").unwrap();
    std::fs::write(
        data.join("projects.json"),
        serde_json::to_vec(&[repo.to_path_buf()]).unwrap(),
    )
    .unwrap();
    let base = spawn_desktop(&ws, &data).await;
    let client = Client::new();
    let plain: Value = client
        .get(format!("{base}/api/preflight"))
        .query(&[("workspace", ws.to_str().unwrap()), ("suite", "node")])
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(plain["available"], false);
    assert_eq!(plain["base_commit"], "");
    assert_eq!(plain["dirty_paths"], json!([]));
    assert!(plain["reason"].as_str().is_some_and(|r| !r.is_empty()));
    assert!(plain["execution"].as_str().is_some_and(|p| !p.is_empty()));
    assert_eq!(plain["recommendation"]["agent"], "claude");
    assert_eq!(plain["recommendation"]["samples"], 0);
    assert!(plain["recommendation"]["reason"]
        .as_str()
        .is_some_and(|r| !r.is_empty()));

    let git_preflight: Value = client
        .get(format!("{base}/api/preflight"))
        .query(&[("workspace", repo.to_str().unwrap()), ("suite", "node")])
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(git_preflight["available"], true);
    assert_eq!(git_preflight["base_commit"], head);
    let dirty: Vec<&str> = git_preflight["dirty_paths"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(dirty.contains(&"tracked.txt"), "{dirty:?}");
    assert!(dirty.contains(&"\u{65b0}\u{6587}\u{4ef6}.txt"), "{dirty:?}");
    assert!(git_preflight["reason"].is_null());
    assert!(!git_preflight["execution"].as_str().unwrap().is_empty());

    for query in [
        vec![("workspace", repo.to_str().unwrap()), ("suite", "ruby")],
        vec![
            ("workspace", "/definitely/not/registered"),
            ("suite", "node"),
        ],
    ] {
        let response = client
            .get(format!("{base}/api/preflight"))
            .query(&query)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{query:?}");
    }
}

#[tokio::test]
async fn preflight_recommendation_skips_disabled_agents_and_manual_choice_is_respected() {
    let ws = TestDir::new("preflight-recommend");
    let data = TestDir::new("preflight-recommend-data");
    let base = spawn_desktop(&ws, &data).await;
    let client = Client::new();
    let registry_url = format!("{base}/api/registry");
    let mut settings: Value = client
        .get(&registry_url)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    settings["profiles"][0]["enabled"] = json!(false);
    client
        .post(&registry_url)
        .json(&settings)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let preflight: Value = client
        .get(format!("{base}/api/preflight"))
        .query(&[("workspace", ws.to_str().unwrap()), ("suite", "node")])
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(preflight["recommendation"]["agent"], "codex");
    assert!(preflight["recommendation"]["reason"]
        .as_str()
        .is_some_and(|reason| reason.contains("unavailable")));
    let manual = create_session(
        &client,
        &base,
        json!({"task": "manual choice", "profile_id": "codex", "peer_review": false}),
    )
    .await;
    assert_eq!(manual["assignment"]["lead"]["id"], "codex");
    wait_for_status(
        &client,
        &base,
        manual["id"].as_str().unwrap(),
        &["completed"],
    )
    .await;
}

#[tokio::test]
async fn isolated_delivery_reviews_applies_and_undoes_without_touching_user_changes() {
    let repo = TestDir::new("isolate-review");
    std::fs::write(
        repo.join("shipping.cjs"),
        "exports.fee = n => n > 100 ? 0 : 5;\n",
    )
    .unwrap();
    std::fs::write(repo.join("shipping.test.cjs"), SHIPPING_TEST).unwrap();
    std::fs::write(repo.join("staged.txt"), "base staged\n").unwrap();
    std::fs::write(repo.join("unstaged.txt"), "base unstaged\n").unwrap();
    let head = init_repo(&repo);
    std::fs::write(repo.join("staged.txt"), "user staged\n").unwrap();
    git(&repo, &["add", "staged.txt"]);
    std::fs::write(repo.join("unstaged.txt"), "user unstaged\n").unwrap();
    std::fs::write(repo.join("untracked.txt"), "user untracked\n").unwrap();
    let staged_before = git(&repo, &["diff", "--cached", "--name-only"]);
    assert_eq!(staged_before, "staged.txt");

    let data = TestDir::new("isolate-review-data");
    let script = data.join("fix.cjs");
    std::fs::write(
        &script,
        r#"const fs = require('node:fs');
fs.readFileSync(0, 'utf8');
if (!fs.existsSync('shipping.test.cjs')) process.exit(8);
fs.writeFileSync('shipping.cjs', 'exports.fee = n => n >= 100 ? 0 : 5;\n');
console.log('FINAL: Fixed the shipping boundary');"#,
    )
    .unwrap();
    let mut hub = mock_hub(&repo, 1);
    hub.claude = node_agent(&script);
    let base = spawn_with_config(hub, &data).await;
    let client = Client::new();
    let created = create_session(
        &client,
        &base,
        json!({
            "task": "Keep shipping free at 100",
            "peer_review": false,
            "isolate": true,
            "full_suite_confirmed": true,
            "delivery": {"suite": "node", "repairs": 0, "check_only": false}
        }),
    )
    .await;
    assert_eq!(created["isolate"], true);
    assert_eq!(created["workspace"], repo.to_str().unwrap());
    let id = created["id"].as_str().unwrap();
    let done = wait_for_status(&client, &base, id, &["completed", "failed"]).await;
    assert_eq!(done["status"], "completed", "{done}");

    // The agent's change lives in the worktree, not in the user's tree.
    assert_eq!(
        std::fs::read_to_string(repo.join("shipping.cjs")).unwrap(),
        "exports.fee = n => n > 100 ? 0 : 5;\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("staged.txt")).unwrap(),
        "user staged\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("unstaged.txt")).unwrap(),
        "user unstaged\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("untracked.txt")).unwrap(),
        "user untracked\n"
    );

    let changes = get_changes(&client, &base, id).await;
    assert_eq!(changes["status"], "review_ready", "{changes}");
    assert_eq!(changes["base_commit"], head);
    let fingerprint = changes["fingerprint"].as_str().unwrap().to_string();
    assert!(!fingerprint.is_empty());
    assert!(changes["diff"].as_str().unwrap().contains("shipping.cjs"));
    let files = changes["files"].as_array().unwrap();
    let source = files
        .iter()
        .find(|f| f["path"] == "shipping.cjs")
        .expect("changed source file listed");
    assert_eq!(source["test"], false);
    assert!(changes["blocked_reasons"].as_array().unwrap().is_empty());

    let apply_url = format!("{base}/api/sessions/{id}/apply");
    let stale = client
        .post(&apply_url)
        .json(&json!({"fingerprint": "not-the-fingerprint"}))
        .send()
        .await
        .unwrap();
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    assert_eq!(
        std::fs::read_to_string(repo.join("shipping.cjs")).unwrap(),
        "exports.fee = n => n > 100 ? 0 : 5;\n"
    );
    let applied = client
        .post(&apply_url)
        .json(&json!({"fingerprint": fingerprint}))
        .send()
        .await
        .unwrap();
    assert!(applied.status().is_success(), "{}", applied.status());
    assert_eq!(
        std::fs::read_to_string(repo.join("shipping.cjs")).unwrap(),
        FIXED_SHIPPING_SOURCE
    );
    // Applying must not stage the patch or disturb the user's index.
    assert_eq!(
        git(&repo, &["diff", "--cached", "--name-only"]),
        "staged.txt"
    );
    let applied_changes = get_changes(&client, &base, id).await;
    assert_eq!(applied_changes["status"], "applied", "{applied_changes}");
    assert!(client
        .post(&apply_url)
        .json(&json!({"fingerprint": fingerprint}))
        .send()
        .await
        .unwrap()
        .status()
        .is_client_error());

    let undo_url = format!("{base}/api/sessions/{id}/undo");
    assert_eq!(
        client
            .post(&undo_url)
            .json(&json!({"fingerprint": "not-the-fingerprint"}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    let undone = client
        .post(&undo_url)
        .json(&json!({"fingerprint": fingerprint}))
        .send()
        .await
        .unwrap();
    assert!(undone.status().is_success(), "{}", undone.status());
    assert_eq!(
        std::fs::read_to_string(repo.join("shipping.cjs")).unwrap(),
        "exports.fee = n => n > 100 ? 0 : 5;\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("staged.txt")).unwrap(),
        "user staged\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("unstaged.txt")).unwrap(),
        "user unstaged\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("untracked.txt")).unwrap(),
        "user untracked\n"
    );
    assert_eq!(
        git(&repo, &["diff", "--cached", "--name-only"]),
        "staged.txt"
    );
    assert_eq!(git(&repo, &["status", "--porcelain"]).lines().count(), 3);
    let reverted = get_changes(&client, &base, id).await;
    assert_eq!(reverted["status"], "reverted", "{reverted}");
}

#[tokio::test]
async fn undo_refuses_to_overwrite_later_edits_and_ordinary_sessions_have_no_changes() {
    let repo = TestDir::new("undo-conflict");
    std::fs::write(
        repo.join("shipping.cjs"),
        "exports.fee = n => n > 100 ? 0 : 5;\n",
    )
    .unwrap();
    std::fs::write(repo.join("shipping.test.cjs"), SHIPPING_TEST).unwrap();
    init_repo(&repo);
    let data = TestDir::new("undo-conflict-data");
    let script = data.join("fix.cjs");
    std::fs::write(
        &script,
        format!(
            "const fs=require('node:fs');fs.readFileSync(0,'utf8');fs.writeFileSync('shipping.cjs',{source:?});console.log('FINAL: fixed');",
            source = FIXED_SHIPPING_SOURCE
        ),
    )
    .unwrap();
    let mut hub = mock_hub(&repo, 1);
    hub.claude = node_agent(&script);
    let base = spawn_with_config(hub, &data).await;
    let client = Client::new();

    let ordinary = create_session(
        &client,
        &base,
        json!({
            "task": "Local test only",
            "peer_review": false,
            "full_suite_confirmed": true,
            "delivery": {"suite": "node", "repairs": 0, "check_only": true}
        }),
    )
    .await;
    let ordinary_id = ordinary["id"].as_str().unwrap();
    wait_for_status(&client, &base, ordinary_id, &["failed", "completed"]).await;
    let missing = client
        .get(format!("{base}/api/sessions/{ordinary_id}/changes"))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    let created = create_session(
        &client,
        &base,
        json!({
            "task": "Fix shipping",
            "peer_review": false,
            "isolate": true,
            "full_suite_confirmed": true,
            "delivery": {"suite": "node", "repairs": 0, "check_only": false}
        }),
    )
    .await;
    let id = created["id"].as_str().unwrap();
    let done = wait_for_status(&client, &base, id, &["completed", "failed"]).await;
    assert_eq!(done["status"], "completed", "{done}");
    let changes = get_changes(&client, &base, id).await;
    let fingerprint = changes["fingerprint"].as_str().unwrap();
    assert!(client
        .post(format!("{base}/api/sessions/{id}/apply"))
        .json(&json!({"fingerprint": fingerprint}))
        .send()
        .await
        .unwrap()
        .status()
        .is_success());
    // A later user edit must be preserved; undo refuses instead of clobbering it.
    std::fs::write(repo.join("shipping.cjs"), "exports.fee = () => 42;\n").unwrap();
    let refused = client
        .post(format!("{base}/api/sessions/{id}/undo"))
        .json(&json!({"fingerprint": fingerprint}))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), StatusCode::CONFLICT);
    assert_eq!(
        std::fs::read_to_string(repo.join("shipping.cjs")).unwrap(),
        "exports.fee = () => 42;\n"
    );
}

#[tokio::test]
async fn rejected_candidate_blocks_apply_and_discard_is_idempotent() {
    let repo = TestDir::new("discard");
    std::fs::write(
        repo.join("shipping.cjs"),
        "exports.fee = n => n > 100 ? 0 : 5;\n",
    )
    .unwrap();
    std::fs::write(repo.join("shipping.test.cjs"), SHIPPING_TEST).unwrap();
    init_repo(&repo);
    let data = TestDir::new("discard-data");
    let script = data.join("weaken.cjs");
    std::fs::write(
        &script,
        r#"const fs = require('node:fs');
fs.readFileSync(0, 'utf8');
const source = fs.readFileSync('shipping.test.cjs', 'utf8');
fs.writeFileSync('shipping.test.cjs', source.replace('fee(100), 0', 'fee(100), 5'));
console.log('FINAL: Candidate weakened the fixture');"#,
    )
    .unwrap();
    let mut hub = mock_hub(&repo, 1);
    hub.claude = node_agent(&script);
    let base = spawn_with_config(hub, &data).await;
    let client = Client::new();
    let created = create_session(
        &client,
        &base,
        json!({
            "task": "Keep shipping free at 100",
            "peer_review": false,
            "isolate": true,
            "full_suite_confirmed": true,
            "delivery": {"suite": "node", "repairs": 0, "check_only": false}
        }),
    )
    .await;
    let id = created["id"].as_str().unwrap();
    let failed = wait_for_status(&client, &base, id, &["failed"]).await;
    assert_eq!(failed["status"], "failed", "{failed}");
    let changes = get_changes(&client, &base, id).await;
    assert_eq!(changes["status"], "needs_repair", "{changes}");
    assert!(!changes["blocked_reasons"].as_array().unwrap().is_empty());
    let fingerprint = changes["fingerprint"].as_str().unwrap();
    let refused = client
        .post(format!("{base}/api/sessions/{id}/apply"))
        .json(&json!({"fingerprint": fingerprint}))
        .send()
        .await
        .unwrap();
    assert!(refused.status().is_client_error());
    assert_eq!(
        std::fs::read_to_string(repo.join("shipping.cjs")).unwrap(),
        "exports.fee = n => n > 100 ? 0 : 5;\n"
    );

    let discard_url = format!("{base}/api/sessions/{id}/discard");
    for _ in 0..2 {
        let response = client
            .post(&discard_url)
            .json(&json!({"fingerprint": fingerprint}))
            .send()
            .await
            .unwrap();
        assert!(response.status().is_success(), "{}", response.status());
    }
    let discarded = get_changes(&client, &base, id).await;
    assert_eq!(discarded["status"], "discarded", "{discarded}");
    // Discarding removes only the worktree owned by this candidate.
    let worktrees = git(&repo, &["worktree", "list", "--porcelain"])
        .lines()
        .filter(|line| line.starts_with("worktree "))
        .count();
    assert_eq!(worktrees, 1, "candidate worktree was not removed");

    // Running candidates cannot be discarded.
    let mut sleeping = mock_hub(&repo, 1);
    sleeping.claude = mock_agent("claude", "sleep");
    let slow_data = TestDir::new("discard-slow-data");
    let slow_base = spawn_with_config(sleeping, &slow_data).await;
    let running = create_session(
        &client,
        &slow_base,
        json!({
            "task": "Long task",
            "peer_review": false,
            "isolate": true,
            "full_suite_confirmed": true,
            "delivery": {"suite": "node", "repairs": 0, "check_only": false}
        }),
    )
    .await;
    let running_id = running["id"].as_str().unwrap();
    wait_for_status(&client, &slow_base, running_id, &["running"]).await;
    let busy = client
        .post(format!("{slow_base}/api/sessions/{running_id}/discard"))
        .json(&json!({"fingerprint": ""}))
        .send()
        .await
        .unwrap();
    assert_eq!(busy.status(), StatusCode::CONFLICT);
    client
        .post(format!("{slow_base}/api/sessions/{running_id}/cancel"))
        .send()
        .await
        .unwrap();
    wait_for_status(&client, &slow_base, running_id, &["cancelled"]).await;
}

#[tokio::test]
async fn handoff_resumes_candidate_original_tests_and_remaining_budget() {
    let repo = TestDir::new("handoff-resume");
    std::fs::write(
        repo.join("shipping.cjs"),
        "exports.fee = n => n > 100 ? 0 : 5;\n",
    )
    .unwrap();
    std::fs::write(repo.join("shipping.test.cjs"), SHIPPING_TEST).unwrap();
    init_repo(&repo);
    let data = TestDir::new("handoff-resume-data");
    let weaken = data.join("weaken.cjs");
    std::fs::write(
        &weaken,
        r#"const fs = require('node:fs');
fs.readFileSync(0, 'utf8');
const source = fs.readFileSync('shipping.test.cjs', 'utf8');
fs.writeFileSync('shipping.test.cjs', source.replace('fee(100), 0', 'fee(100), 5'));
console.log('FINAL: Candidate weakened the fixture');"#,
    )
    .unwrap();
    let repair = data.join("repair.cjs");
    std::fs::write(
        &repair,
        format!(
            r#"const fs = require('node:fs');
const prompt = fs.readFileSync(0, 'utf8');
const current = fs.readFileSync('shipping.test.cjs', 'utf8');
if (!current.includes('fee(100), 5')) process.exit(7);
if (!prompt.includes('Original suite replay') && !prompt.includes('replay')) process.exit(6);
fs.writeFileSync('shipping.cjs', {source:?});
fs.writeFileSync('shipping.test.cjs', current.replace('fee(100), 5', 'fee(100), 0'));
console.log('FINAL: Fixed the implementation and restored the original assertion');"#,
            source = FIXED_SHIPPING_SOURCE
        ),
    )
    .unwrap();
    let mut hub = mock_hub(&repo, 1);
    hub.claude = node_agent(&weaken);
    hub.codex = node_agent(&repair);
    let base = spawn_with_config(hub, &data).await;
    let client = Client::new();

    let parent = create_session(
        &client,
        &base,
        json!({
            "task": "Keep shipping free at 100",
            "peer_review": false,
            "isolate": true,
            "full_suite_confirmed": true,
            "limits": {"max_seconds": 60, "max_agent_calls": 2},
            "delivery": {"suite": "node", "repairs": 0, "check_only": false}
        }),
    )
    .await;
    let parent_id = parent["id"].as_str().unwrap();
    let failed = wait_for_status(&client, &base, parent_id, &["failed"]).await;
    assert_eq!(failed["status"], "failed", "{failed}");
    assert_eq!(failed["budget"]["calls"], 1);
    assert_eq!(failed["budget"]["limits"]["max_agent_calls"], 2);
    let parent_changes = get_changes(&client, &base, parent_id).await;
    assert_eq!(parent_changes["status"], "needs_repair", "{parent_changes}");

    // Resume requires an explicit parent candidate.
    let invalid = client
        .post(format!("{base}/api/sessions"))
        .json(&json!({
            "task": "Fix the failed check",
            "peer_review": false,
            "isolate": true,
            "resume_candidate": true,
            "full_suite_confirmed": true,
            "delivery": {"suite": "node", "repairs": 0, "check_only": false}
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);

    let handoff = create_session(
        &client,
        &base,
        json!({
            "task": "Fix the failed check",
            "parent_id": parent_id,
            "profile_id": "codex",
            "peer_review": false,
            "isolate": true,
            "resume_candidate": true,
            "full_suite_confirmed": true,
            "delivery": {"suite": "node", "repairs": 0, "check_only": false}
        }),
    )
    .await;
    let handoff_id = handoff["id"].as_str().unwrap();
    let fixed = wait_for_status(&client, &base, handoff_id, &["completed", "failed"]).await;
    assert_eq!(fixed["status"], "completed", "{fixed}");
    assert_eq!(fixed["budget"]["limits"]["max_agent_calls"], 2);
    assert_eq!(fixed["budget"]["calls"], 2);
    let fixed_changes = get_changes(&client, &base, handoff_id).await;
    assert_eq!(fixed_changes["status"], "review_ready", "{fixed_changes}");
    let files = fixed_changes["files"].as_array().unwrap();
    assert!(files
        .iter()
        .any(|f| f["path"] == "shipping.cjs" && f["test"] == false));
    // Any remaining test-file change must be labelled as a test file.
    for file in files.iter().filter(|f| f["path"] == "shipping.test.cjs") {
        assert_eq!(file["test"], true);
    }
    // The user's project was never touched during the handoff.
    assert_eq!(
        std::fs::read_to_string(repo.join("shipping.cjs")).unwrap(),
        "exports.fee = n => n > 100 ? 0 : 5;\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("shipping.test.cjs")).unwrap(),
        SHIPPING_TEST
    );
}

#[tokio::test]
async fn new_baseline_resets_original_tests_after_local_test_edits() {
    let repo = TestDir::new("new-baseline");
    std::fs::write(
        repo.join("shipping.cjs"),
        "exports.fee = n => n > 100 ? 0 : 5;\n",
    )
    .unwrap();
    std::fs::write(repo.join("shipping.test.cjs"), SHIPPING_TEST).unwrap();
    init_repo(&repo);
    let data = TestDir::new("new-baseline-data");
    let fix = data.join("fix.cjs");
    std::fs::write(
        &fix,
        format!(
            "const fs=require('node:fs');fs.readFileSync(0,'utf8');fs.writeFileSync('shipping.cjs',{source:?});console.log('FINAL: fixed');",
            source = FIXED_SHIPPING_SOURCE
        ),
    )
    .unwrap();
    let mut hub = mock_hub(&repo, 1);
    hub.claude = node_agent(&fix);
    let base = spawn_with_config(hub, &data).await;
    let client = Client::new();

    // A local check while the working tree has a modified test captures that
    // uncommitted test as the thread's original baseline.
    let weakened = SHIPPING_TEST.replace("fee(100), 0", "fee(100), 5");
    std::fs::write(repo.join("shipping.test.cjs"), &weakened).unwrap();
    std::fs::write(repo.join("shipping.cjs"), FIXED_SHIPPING_SOURCE).unwrap();
    let local = create_session(
        &client,
        &base,
        json!({
            "task": "Local check",
            "peer_review": false,
            "full_suite_confirmed": true,
            "delivery": {"suite": "node", "repairs": 0, "check_only": true}
        }),
    )
    .await;
    let local_id = local["id"].as_str().unwrap();
    wait_for_status(&client, &base, local_id, &["completed", "failed"]).await;

    let body = |new_baseline: bool| {
        json!({
            "task": "Fix shipping in isolation",
            "parent_id": local_id,
            "peer_review": false,
            "isolate": true,
            "new_baseline": new_baseline,
            "full_suite_confirmed": true,
            "delivery": {"suite": "node", "repairs": 0, "check_only": false}
        })
    };
    // Without an explicit baseline choice, isolation must stop and explain why.
    let refused = client
        .post(format!("{base}/api/sessions"))
        .json(&body(false))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), StatusCode::CONFLICT);
    let error = refused.json::<Value>().await.unwrap();
    assert!(error["error"]
        .as_str()
        .unwrap_or("")
        .contains("shipping.test.cjs"));

    let reset = create_session(&client, &base, body(true)).await;
    let reset = wait_for_status(
        &client,
        &base,
        reset["id"].as_str().unwrap(),
        &["failed", "completed"],
    )
    .await;
    assert_eq!(reset["status"], "completed", "{reset}");
    // The uncommitted working-tree test edit is still untouched.
    assert_eq!(
        std::fs::read_to_string(repo.join("shipping.test.cjs")).unwrap(),
        weakened
    );
}

#[tokio::test]
async fn budget_limits_are_validated_persisted_and_stop_extra_agent_calls() {
    let ws = TestDir::new("budget");
    let data = TestDir::new("budget-data");
    let base = spawn_desktop(&ws, &data).await;
    let client = Client::new();
    for limits in [
        json!({"max_seconds": 0}),
        json!({"max_agent_calls": 0}),
        json!({"max_reported_tokens": 0}),
        json!({"max_agent_calls": -1}),
    ] {
        let response = client
            .post(format!("{base}/api/sessions"))
            .json(&json!({"task": "bad limits", "peer_review": false, "limits": limits}))
            .send()
            .await
            .unwrap();
        assert!(
            response.status().is_client_error(),
            "{limits} -> {}",
            response.status()
        );
    }

    let chat = create_session(
        &client,
        &base,
        json!({
            "task": "hello",
            "peer_review": false,
            "limits": {"max_seconds": 60, "max_agent_calls": 2, "max_reported_tokens": 100000}
        }),
    )
    .await;
    let chat = wait_for_status(
        &client,
        &base,
        chat["id"].as_str().unwrap(),
        &["completed", "failed"],
    )
    .await;
    assert_eq!(chat["status"], "completed", "{chat}");
    let budget = &chat["budget"];
    assert_eq!(budget["limits"]["max_seconds"], 60);
    assert_eq!(budget["limits"]["max_agent_calls"], 2);
    assert_eq!(budget["limits"]["max_reported_tokens"], 100000);
    assert!(budget["elapsed_ms"].is_u64());
    assert_eq!(budget["calls"], 1);
    assert!(budget["missing_usage"].is_boolean() || budget["missing_usage"].is_u64());
    assert!(budget["phases"].is_array());
    let stored = SessionStore::load(data.to_path_buf());
    let record = stored.get(chat["id"].as_str().unwrap()).unwrap();
    assert!(record.budget.is_some());

    // The fixture needs implement + repair; one allowed agent call stops before repair.
    let repo = TestDir::new("budget-stop");
    std::fs::write(
        repo.join("verify.test.cjs"),
        r#"const test = require('node:test');
const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
test('must be repaired', () => {
    assert.equal(readFileSync('mock-delivery.txt', 'utf8'), 'repaired');
});"#,
    )
    .unwrap();
    let mut hub = mock_hub(&repo, 1);
    hub.codex = mock_agent("codex", "collab");
    let stop_base = spawn_with_config(hub, &TestDir::new("budget-stop-data")).await;
    let created = create_session(
        &client,
        &stop_base,
        json!({
            "task": "Fix the fixture",
            "peer_review": false,
            "limits": {"max_agent_calls": 1},
            "full_suite_confirmed": true,
            "delivery": {"suite": "node", "repairs": 1}
        }),
    )
    .await;
    let stopped = wait_for_status(
        &client,
        &stop_base,
        created["id"].as_str().unwrap(),
        &["failed"],
    )
    .await;
    assert_eq!(stopped["status"], "failed", "{stopped}");
    assert_eq!(stopped["budget"]["calls"], 1);
    assert!(stopped["budget"]["stop_reason"]
        .as_str()
        .is_some_and(|r| !r.is_empty()));
    // The repair attempt must stop before running a second agent or test.
    let tested = stopped["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["phase"] == "tested")
        .count();
    assert_eq!(tested, 1, "{stopped}");
    assert_eq!(
        std::fs::read_to_string(repo.join("mock-delivery.txt")).unwrap(),
        "candidate"
    );
}

#[tokio::test]
async fn restart_with_workspace_path_alias_keeps_history_and_allows_undo() {
    let repo = TestDir::new("workspace-alias");
    let original = "exports.fee = n => n > 100 ? 0 : 5;\n";
    std::fs::write(repo.join("shipping.cjs"), original).unwrap();
    std::fs::write(repo.join("shipping.test.cjs"), SHIPPING_TEST).unwrap();
    init_repo(&repo);
    let data = TestDir::new("workspace-alias-data");
    let expected = navo::workspace::stable_project_identity(&repo);
    let id = "alias-undo";

    // Simulate an applied candidate recorded by an earlier process using the
    // long project path.
    let isolated = navo::workspace::WorkspaceManager::create(
        &data,
        navo::workspace::CreateRequest {
            session_id: id.into(),
            project: expected.clone(),
            suite: navo::delivery::Suite::Node,
            parent_session_id: None,
            resume_candidate: false,
        },
    )
    .unwrap();
    std::fs::write(
        isolated.workspace.execution.join("shipping.cjs"),
        FIXED_SHIPPING_SOURCE,
    )
    .unwrap();
    navo::workspace::WorkspaceManager::finish_run(
        &data,
        id,
        true,
        navo::workspace::AcceptanceInput {
            current_tests_passed: true,
            original_tests_passed: None,
            original_replay_required: false,
            original_test_digest: Some("digest".into()),
        },
    )
    .unwrap();
    let changes = navo::workspace::WorkspaceManager::changes(&expected, id)
        .unwrap()
        .unwrap();
    let fingerprint = changes.fingerprint.clone();
    navo::workspace::WorkspaceManager::apply(
        &expected,
        navo::workspace::ApplyRequest {
            session_id: id.into(),
            candidate_id: Some(isolated.workspace.candidate_id),
            reviewed_fingerprint: fingerprint.clone(),
        },
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(repo.join("shipping.cjs")).unwrap(),
        FIXED_SHIPPING_SOURCE
    );

    let sessions = data.join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let stored = json!({
        "id": id,
        "task": "Fix shipping",
        "workspace": expected.display().to_string(),
        "status": "completed",
        "isolate": true,
        "delivery": {"suite": "node", "repairs": 0, "check_only": false},
        "created_at_ms": 1,
        "updated_at_ms": 1,
        "events": []
    });
    std::fs::write(sessions.join(format!("{id}.json")), stored.to_string()).unwrap();
    let alias = legacy_path_alias(&repo);
    let legacy = alias.display().to_string();
    let missing = data.join("removed-project").display().to_string();
    for (session_id, workspace) in [
        ("legacy-alias", legacy.as_str()),
        ("missing-project", missing.as_str()),
    ] {
        let row = json!({
            "id": session_id,
            "task": session_id,
            "workspace": workspace,
            "status": "completed",
            "created_at_ms": 1,
            "updated_at_ms": 1,
            "events": []
        });
        std::fs::write(sessions.join(format!("{session_id}.json")), row.to_string()).unwrap();
    }

    // Restart the desktop with the same project expressed through a Windows
    // short/legacy alias.
    let mut hub = mock_hub(&repo, 3);
    hub.workspace = alias;
    let base = spawn_with_config(hub, &data).await;
    let client = Client::new();
    let expected_text = expected.display().to_string();

    let config: Value = client
        .get(format!("{base}/api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(config["workspace"], expected_text.as_str());
    let projects: Vec<PathBuf> = client
        .get(format!("{base}/api/projects"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(projects, vec![expected]);

    let rows: Vec<Value> = client
        .get(format!("{base}/api/sessions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let workspace_of = |session_id: &str| {
        rows.iter().find(|row| row["id"] == session_id).unwrap()["workspace"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(workspace_of(id), expected_text);
    assert_eq!(workspace_of("legacy-alias"), expected_text);
    let missing_session: Value = client
        .get(format!("{base}/api/sessions/missing-project"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(missing_session["workspace"], missing.as_str());

    let review: Value = client
        .get(format!("{base}/api/sessions/{id}/changes"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(review["status"], "applied", "{review}");
    assert_eq!(review["fingerprint"], fingerprint.as_str(), "{review}");
    let undo = client
        .post(format!("{base}/api/sessions/{id}/undo"))
        .json(&json!({"fingerprint": fingerprint}))
        .send()
        .await
        .unwrap();
    assert_eq!(undo.status(), StatusCode::OK);
    let undone: Value = undo.json().await.unwrap();
    assert_eq!(undone["status"], "reverted", "{undone}");
    assert_eq!(
        std::fs::read_to_string(repo.join("shipping.cjs")).unwrap(),
        original
    );
    assert!(sessions.join("missing-project.json").is_file());
}

/// Run explicitly when changing queue behavior. Concurrent HTTP requests all
/// use a stale root, as several tabs would before their next polling cycle.
#[tokio::test]
#[ignore = "stress test starts 33 mock agent processes"]
async fn concurrent_replies_form_one_persistent_chain() {
    const REPLIES: usize = 32;
    let workspace = TestDir::new("burst");
    let data = TestDir::new("burst-data");
    let base = spawn_desktop(&workspace, &data).await;
    let client = Client::new();
    let root = create_session(&client, &base, json!({"task":"root","peer_review":false})).await;
    let root_id = root["id"].as_str().unwrap().to_owned();
    wait_session(&client, &base, &root_id).await;
    // Completed chat follow-ups continue to form one persistent chain. Active
    // unsupported parents reject instead of queueing a second run.
    let mut latest = root_id.clone();
    let mut replies = std::collections::HashMap::new();
    for n in 0..REPLIES {
        let row = create_session(
            &client,
            &base,
            json!({"task":format!("request {n}"), "parent_id":latest,"peer_review":false}),
        )
        .await;
        let parent = row["parent_id"].as_str().unwrap().to_owned();
        let child = row["id"].as_str().unwrap().to_owned();
        assert_eq!(parent, latest);
        assert_eq!(
            replies.insert(parent, child.clone()),
            None,
            "two replies shared a parent"
        );
        wait_session(&client, &base, &child).await;
        latest = child;
    }
    let stored = SessionStore::load(data.to_path_buf());
    let rows = stored.list();
    assert_eq!(rows.len(), REPLIES + 1);
    for row in rows {
        assert_eq!(row.status, navo::SessionStatus::Completed);
        if let Some(parent) = row.parent_id {
            assert_eq!(replies.get(&parent), Some(&row.id));
        } else {
            assert_eq!(row.id, root_id);
        }
    }
}
