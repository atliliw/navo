//! Protocol-fake regressions for P1-10 same-turn Codex app-server steering.
//!
//! Each fake speaks newline-delimited JSON-RPC over stdio exactly like
//! `codex app-server`; no model calls or installed Codex CLI are used.

use std::path::{Path, PathBuf};
use std::time::Duration;

use navo::{build_router, DesktopState, HubConfig, SessionStore};
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};

/// Owns an isolated temporary directory for one protocol-fake test.
struct TestDir(PathBuf);

impl TestDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("navo-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).expect("create isolated test directory");
        Self(navo::workspace::stable_project_identity(&dir))
    }
}

impl std::ops::Deref for TestDir {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        if let Err(err) = std::fs::remove_dir_all(&self.0) {
            eprintln!("Failed to clean up {}: {err}", self.0.display());
        }
    }
}

const FAKE_SERVER: &str = r#"
const fs = require('fs');
const readline = require('readline');
const mode = process.argv[2] || 'ok';
const logPath = process.argv[3] || '';
const readyPath = logPath + '.ready';
let threadStart = null;
let completed = false;
let fallback = null;

function send(value) {
  process.stdout.write(JSON.stringify(value) + '\n');
}
function logIncoming(value) {
  if (logPath) fs.appendFileSync(logPath, JSON.stringify(value) + '\n');
}
function finish(turnId, steered) {
  if (completed) return;
  completed = true;
  if (fallback) clearTimeout(fallback);
  const text = 'FAKE_CODEX_REPLY' + (steered ? '|STEER:' + steered : '');
  const itemId = 'msg-1';
  send({ jsonrpc: '2.0', method: 'item/agentMessage/delta', params: { threadId: 'thread-1', turnId, itemId, delta: text } });
  send({ jsonrpc: '2.0', method: 'item/completed', params: { threadId: 'thread-1', turnId, item: { type: 'agentMessage', id: itemId, text } } });
  send({ jsonrpc: '2.0', method: 'thread/tokenUsage/updated', params: { threadId: 'thread-1', turnId, tokenUsage: { last: { inputTokens: 10, cachedInputTokens: 2, outputTokens: 4, reasoningOutputTokens: 0, totalTokens: 14 } } } });
  send({ jsonrpc: '2.0', method: 'turn/completed', params: { threadId: 'thread-1', turnId, turn: { id: turnId, items: [], status: 'completed', error: null } } });
}

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on('line', (line) => {
  let message;
  try { message = JSON.parse(line); } catch { return; }
  logIncoming(message);
  if (mode === 'approval' && message.id === 'approval-1' && message.result) {
    finish('turn-1', 'declined=' + (message.result.decision || 'missing'));
    return;
  }
  if (message.method === 'initialize' && message.id !== undefined) {
    send({ jsonrpc: '2.0', id: message.id, result: { userAgent: 'fake-codex/0.0', codexHome: '/tmp', platformFamily: 'windows' } });
    return;
  }
  if (message.method === 'thread/start' && message.id !== undefined) {
    threadStart = message.params || {};
    send({ jsonrpc: '2.0', id: message.id, result: { thread: { id: 'thread-1', preview: '', ephemeral: false, modelProvider: 'fake', createdAt: 1, updatedAt: 1, status: { type: 'idle' }, cwd: threadStart.cwd || '', cliVersion: '0.0.0-fake', source: 'appServer' } } });
    return;
  }
  if (message.method === 'turn/start' && message.id !== undefined) {
    const turn = { id: 'turn-1', items: [], status: 'inProgress', error: null };
    send({ jsonrpc: '2.0', id: message.id, result: { turn } });
    send({ jsonrpc: '2.0', method: 'turn/started', params: { threadId: 'thread-1', turn } });
    fs.writeFileSync(readyPath, JSON.stringify({ threadId: 'thread-1', turnId: 'turn-1', cwd: threadStart.cwd || '', approvalPolicy: threadStart.approvalPolicy || null, sandbox: threadStart.sandbox || null }));
    if (mode === 'ok') {
      fallback = setTimeout(() => finish('turn-1', ''), 3000);
    }
    if (mode === 'approval') {
      send({ jsonrpc: '2.0', id: 'approval-1', method: 'item/commandExecution/requestApproval', params: { threadId: 'thread-1', turnId: 'turn-1', itemId: 'cmd-1', command: 'echo test', reason: 'fixture' } });
      fallback = setTimeout(() => finish('turn-1', ''), 3000);
    }
    return;
  }
  if (message.method === 'turn/steer' && message.id !== undefined) {
    const params = message.params || {};
    if (mode === 'stale') {
      send({ jsonrpc: '2.0', id: message.id, error: { code: -32602, message: 'expected turn id does not match the active turn' } });
      return;
    }
    if (mode === 'unsupported') {
      send({ jsonrpc: '2.0', id: message.id, error: { code: -32601, message: 'Method not found' } });
      return;
    }
    if (mode === 'mismatch') {
      send({ jsonrpc: '2.0', id: message.id, result: { turnId: 'turn-other' } });
      return;
    }
    if (mode === 'cancel') {
      // Leave the request pending so cancellation must stop the runner.
      return;
    }
    if (params.expectedTurnId !== 'turn-1') {
      send({ jsonrpc: '2.0', id: message.id, error: { code: -32602, message: 'expected turn id mismatch' } });
      return;
    }
    const text = (params.input || []).map((part) => part.text || '').join('');
    send({ jsonrpc: '2.0', id: message.id, result: { turnId: params.expectedTurnId } });
    setTimeout(() => finish('turn-1', text), 30);
    return;
  }
});
rl.on('close', () => process.exit(0));
"#;

async fn spawn_codex_desktop(workspace: &Path, data_dir: &Path, mode: &str, log: &Path) -> String {
    let script = data_dir.join("fake-codex-app-server.cjs");
    std::fs::write(&script, FAKE_SERVER).unwrap();
    let mut hub = HubConfig::new(workspace);
    hub.codex_app_server = true;
    hub.codex_app_server_program = Some("node".into());
    hub.codex_app_server_args = vec![
        script.display().to_string(),
        mode.to_string(),
        log.display().to_string(),
    ];
    hub.turn_timeout = Duration::from_secs(20);
    hub.peer_review = false;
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

fn node_available() -> bool {
    std::process::Command::new("node")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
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

async fn wait_status(client: &Client, base: &str, id: &str, expected: &[&str]) -> Value {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let row: Value = client
                .get(format!("{base}/api/sessions/{id}"))
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap();
            let status = row["status"].as_str().unwrap_or_default();
            if expected.contains(&status) {
                return row;
            }
            assert!(
                matches!(status, "queued" | "running"),
                "session {id} expected {expected:?}, got {status}: {}",
                row["error"]
            );
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("session {id} did not reach {expected:?}"))
}

async fn wait_ready(log: &Path) -> Value {
    let ready = format!("{}.ready", log.display());
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if let Ok(text) = std::fs::read_to_string(&ready) {
                if let Ok(value) = serde_json::from_str::<Value>(&text) {
                    return value;
                }
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .expect("fake app-server turn did not start")
}

fn log_entries(log: &Path) -> Vec<Value> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect()
}

fn count_method(entries: &[Value], method: &str) -> usize {
    entries
        .iter()
        .filter(|entry| entry["method"].as_str() == Some(method))
        .count()
}

fn steer_events(detail: &Value) -> Vec<&Value> {
    detail["events"]
        .as_array()
        .map(|events| {
            events
                .iter()
                .filter(|event| event["type"].as_str() == Some("steer"))
                .collect()
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn same_turn_steer_confirms_same_thread_and_turn_without_second_run() {
    if !node_available() {
        return;
    }
    let workspace = TestDir::new("codex-steer-ws");
    let data = TestDir::new("codex-steer-data");
    let log = data.join("fake.log");
    let base = spawn_codex_desktop(&workspace, &data, "ok", &log).await;
    let client = Client::new();
    let created = create_session(
        &client,
        &base,
        json!({"task":"hello", "lead_agent":"codex", "peer_review":false}),
    )
    .await;
    let id = created["id"].as_str().unwrap();
    assert_eq!(created["steerable"], true);
    let ready = wait_ready(&log).await;
    assert_eq!(ready["threadId"], "thread-1");
    assert_eq!(ready["turnId"], "turn-1");
    assert_eq!(ready["approvalPolicy"], "never");
    assert_eq!(ready["sandbox"], "workspace-write");
    assert_eq!(
        ready["cwd"].as_str().unwrap(),
        navo::workspace::stable_project_identity(&workspace)
            .display()
            .to_string()
    );

    let response = client
        .post(format!("{base}/api/sessions/{id}/steer"))
        .json(&json!({"text":"focus on tests"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let result: Value = response.json().await.unwrap();
    assert_eq!(result["status"], "delivered");
    assert_eq!(result["accepted"], true);
    assert_eq!(result["confirmed"], true);
    assert_eq!(result["thread_id"], "thread-1");
    assert_eq!(result["turn_id"], "turn-1");

    let done = wait_status(&client, &base, id, &["completed"]).await;
    let output = done["output"].as_str().unwrap();
    assert!(output.contains("FAKE_CODEX_REPLY"), "{output}");
    assert!(output.contains("|STEER:focus on tests"), "{output}");
    assert_eq!(done["usage"], json!([10, 4]));
    let events = steer_events(&done);
    let statuses: Vec<&str> = events
        .iter()
        .filter_map(|event| event["status"].as_str())
        .collect();
    assert_eq!(statuses, ["accepted", "delivered"]);
    for event in events {
        assert_eq!(event["thread_id"], "thread-1");
        assert_eq!(event["turn_id"], "turn-1");
        assert_eq!(event["text"], "focus on tests");
    }

    // Steering must never create a second Navo session/run for the same turn.
    let rows: Value = client
        .get(format!("{base}/api/sessions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 1);

    let entries = log_entries(&log);
    assert_eq!(count_method(&entries, "initialize"), 1);
    assert_eq!(count_method(&entries, "thread/start"), 1);
    assert_eq!(count_method(&entries, "turn/start"), 1);
    assert_eq!(count_method(&entries, "turn/steer"), 1);
    let steer = entries
        .iter()
        .find(|entry| entry["method"] == "turn/steer")
        .unwrap();
    assert_eq!(steer["params"]["threadId"], "thread-1");
    assert_eq!(steer["params"]["expectedTurnId"], "turn-1");
    assert_eq!(steer["params"]["input"][0]["text"], "focus on tests");
    let thread = entries
        .iter()
        .find(|entry| entry["method"] == "thread/start")
        .unwrap();
    assert_eq!(thread["params"]["approvalPolicy"], "never");
    assert_eq!(thread["params"]["sandbox"], "workspace-write");
}

#[tokio::test]
async fn active_followup_rejects_and_completed_followup_still_works() {
    if !node_available() {
        return;
    }
    let workspace = TestDir::new("codex-follow-ws");
    let data = TestDir::new("codex-follow-data");
    let log = data.join("fake.log");
    let base = spawn_codex_desktop(&workspace, &data, "ok", &log).await;
    let client = Client::new();
    let created = create_session(
        &client,
        &base,
        json!({"task":"hello", "lead_agent":"codex", "peer_review":false}),
    )
    .await;
    let id = created["id"].as_str().unwrap();
    wait_ready(&log).await;

    // Unsupported/active follow-up (queueing a second Navo run) is rejected.
    let blocked = client
        .post(format!("{base}/api/sessions"))
        .json(&json!({"task":"second", "parent_id":id, "lead_agent":"codex", "peer_review":false}))
        .send()
        .await
        .unwrap();
    assert_eq!(blocked.status(), StatusCode::CONFLICT);
    let rows: Value = client
        .get(format!("{base}/api/sessions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 1);

    // Finish the first turn through a same-turn steer.
    let steered = client
        .post(format!("{base}/api/sessions/{id}/steer"))
        .json(&json!({"task":"finish now"}))
        .send()
        .await
        .unwrap();
    assert_eq!(steered.status(), StatusCode::OK);
    wait_status(&client, &base, id, &["completed"]).await;

    // Steering a completed run rejects; a normal completed follow-up works.
    let late = client
        .post(format!("{base}/api/sessions/{id}/steer"))
        .json(&json!({"text":"too late"}))
        .send()
        .await
        .unwrap();
    assert_eq!(late.status(), StatusCode::CONFLICT);
    let follow = create_session(
        &client,
        &base,
        json!({"task":"after", "parent_id":id, "lead_agent":"codex", "peer_review":false}),
    )
    .await;
    assert_eq!(follow["parent_id"], id);
    assert_eq!(follow["steerable"], true);
    let done = wait_status(
        &client,
        &base,
        follow["id"].as_str().unwrap(),
        &["completed"],
    )
    .await;
    assert!(done["output"]
        .as_str()
        .unwrap()
        .contains("FAKE_CODEX_REPLY"));
    let rows: Value = client
        .get(format!("{base}/api/sessions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 2);
    let entries = log_entries(&log);
    assert_eq!(count_method(&entries, "turn/start"), 2);
}

#[tokio::test]
async fn stale_unsupported_and_mismatched_steers_reject() {
    if !node_available() {
        return;
    }
    for (mode, expected) in [
        ("stale", "expected turn id"),
        ("unsupported", "Method not found"),
        ("mismatch", "different turn"),
    ] {
        let workspace = TestDir::new(&format!("codex-{mode}-ws"));
        let data = TestDir::new(&format!("codex-{mode}-data"));
        let log = data.join("fake.log");
        let base = spawn_codex_desktop(&workspace, &data, mode, &log).await;
        let client = Client::new();
        let created = create_session(
            &client,
            &base,
            json!({"task":"hello", "lead_agent":"codex", "peer_review":false}),
        )
        .await;
        let id = created["id"].as_str().unwrap();
        wait_ready(&log).await;
        let response = client
            .post(format!("{base}/api/sessions/{id}/steer"))
            .json(&json!({"text":"late"}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT, "{mode}");
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["status"], "rejected", "{mode}");
        assert!(
            body["error"]
                .as_str()
                .unwrap_or_default()
                .contains(expected),
            "{mode}: {body}"
        );
        let detail: Value = client
            .get(format!("{base}/api/sessions/{id}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let events = steer_events(&detail);
        let statuses: Vec<&str> = events
            .iter()
            .filter_map(|event| event["status"].as_str())
            .collect();
        assert_eq!(statuses, ["accepted", "rejected"], "{mode}");
        let rows: Value = client
            .get(format!("{base}/api/sessions"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(rows.as_array().unwrap().len(), 1, "{mode}");
        assert_eq!(
            client
                .post(format!("{base}/api/sessions/{id}/cancel"))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::ACCEPTED,
            "{mode}"
        );
        wait_status(&client, &base, id, &["cancelled"]).await;
    }
}

#[tokio::test]
async fn cancel_closes_steering_and_stops_pending_runner_confirmation() {
    if !node_available() {
        return;
    }
    let workspace = TestDir::new("codex-cancel-ws");
    let data = TestDir::new("codex-cancel-data");
    let log = data.join("fake.log");
    let base = spawn_codex_desktop(&workspace, &data, "cancel", &log).await;
    let client = Client::new();
    let created = create_session(
        &client,
        &base,
        json!({"task":"hello", "lead_agent":"codex", "peer_review":false}),
    )
    .await;
    let id = created["id"].as_str().unwrap();
    wait_ready(&log).await;

    // The fake leaves turn/steer unanswered; cancellation must end the HTTP
    // wait as unknown and the runner must terminate without a second run.
    let steer_client = client.clone();
    let steer_base = base.clone();
    let steer_id = id.to_string();
    let pending = tokio::spawn(async move {
        let response = steer_client
            .post(format!("{steer_base}/api/sessions/{steer_id}/steer"))
            .json(&json!({"text":"pending"}))
            .send()
            .await
            .unwrap();
        (response.status(), response.json::<Value>().await.unwrap())
    });
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if log_entries(&log)
                .iter()
                .any(|entry| entry["method"] == "turn/steer")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("fake app-server did not receive turn/steer");
    assert_eq!(
        client
            .post(format!("{base}/api/sessions/{id}/cancel"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::ACCEPTED
    );
    wait_status(&client, &base, id, &["cancelled"]).await;
    let (status, body) = tokio::time::timeout(Duration::from_secs(10), pending)
        .await
        .expect("pending steer did not finish after cancel")
        .unwrap();
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "unknown");
    assert_eq!(body["confirmed"], false);

    let after = client
        .post(format!("{base}/api/sessions/{id}/steer"))
        .json(&json!({"text":"after cancel"}))
        .send()
        .await
        .unwrap();
    assert_eq!(after.status(), StatusCode::CONFLICT);
    let rows: Value = client
        .get(format!("{base}/api/sessions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 1);
    let entries = log_entries(&log);
    assert_eq!(count_method(&entries, "turn/start"), 1);
    let detail: Value = client
        .get(format!("{base}/api/sessions/{id}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(detail["status"], "cancelled");
}

#[tokio::test]
async fn app_server_approval_requests_are_declined() {
    if !node_available() {
        return;
    }
    let workspace = TestDir::new("codex-approval-ws");
    let data = TestDir::new("codex-approval-data");
    let log = data.join("fake.log");
    let base = spawn_codex_desktop(&workspace, &data, "approval", &log).await;
    let client = Client::new();
    let created = create_session(
        &client,
        &base,
        json!({"task":"hello", "lead_agent":"codex", "peer_review":false}),
    )
    .await;
    let id = created["id"].as_str().unwrap();
    let done = wait_status(&client, &base, id, &["completed"]).await;
    let output = done["output"].as_str().unwrap();
    assert!(output.contains("declined=decline"), "{output}");
    let entries = log_entries(&log);
    let approval = entries
        .iter()
        .find(|entry| entry["id"] == "approval-1" && entry["result"].is_object())
        .expect("client approval response was not received");
    assert_eq!(approval["result"]["decision"], "decline");
}
