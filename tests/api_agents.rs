//! Focused integration tests for the 0.3.0 API-agent contract.
//!
//! These tests run the real desktop router with no CLI agents configured and a
//! loopback mock HTTP provider. They cover connection CRUD and key isolation,
//! connection probing over the three protocols in JSON and SSE modes, approved
//! file preview and non-CLI API chat sessions.

// This suite only needs `TestDir` from the shared support module; the CLI mock
// fixtures are unused here and would otherwise trigger dead-code warnings.
#[allow(dead_code)]
mod support;

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::Router;
use navo::{build_router, DesktopState, HubConfig, SessionStore};
use reqwest::Client;
use serde_json::{json, Value};
use support::TestDir;

const SHIPPING_SOURCE: &str = "exports.fee = n => n > 100 ? 0 : 5;\n";
const SHIPPING_TEST: &str = r#"const test = require('node:test');
const assert = require('node:assert/strict');
const { fee } = require('./shipping.js');
test('below threshold', () => assert.equal(fee(99), 5));
test('at threshold', () => assert.equal(fee(100), 0));
test('above threshold', () => assert.equal(fee(101), 0));"#;

#[derive(Clone, Debug)]
struct Captured {
    path: String,
    authorization: String,
    x_api_key: String,
    anthropic_version: String,
    headers: Value,
    body: Value,
    raw: String,
}

#[derive(Clone, Default)]
struct ProviderState {
    requests: Arc<Mutex<Vec<Captured>>>,
}

impl ProviderState {
    fn snapshot(&self) -> Vec<Captured> {
        self.requests
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    fn len(&self) -> usize {
        self.requests
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .len()
    }
}

fn header_text(headers: &HeaderMap, name: &str) -> String {
    headers
        .iter()
        .find(|(key, _)| key.as_str().eq_ignore_ascii_case(name))
        .and_then(|(_, value)| value.to_str().ok())
        .unwrap_or_default()
        .to_owned()
}

/// Build a protocol response for the loopback mock provider.
fn provider_payload(protocol: &str, stream: bool) -> (StatusCode, &'static str, String) {
    let text = "QA_RUST_OK";
    if !stream {
        let payload = match protocol {
            "chat" => json!({
                "id": "chatcmpl-qa",
                "object": "chat.completion",
                "model": "qa-rust-model",
                "choices": [{
                    "index": 0,
                    "message": {"role": "assistant", "content": text},
                    "finish_reason": "stop"
                }],
                "usage": {"prompt_tokens": 11, "completion_tokens": 7, "total_tokens": 18}
            }),
            "responses" => json!({
                "id": "resp_qa",
                "object": "response",
                "status": "completed",
                "output": [{
                    "type": "message",
                    "role": "assistant",
                    "content": [{"type": "output_text", "text": text}]
                }],
                "usage": {"input_tokens": 11, "output_tokens": 7, "total_tokens": 18}
            }),
            _ => json!({
                "id": "msg_qa",
                "type": "message",
                "role": "assistant",
                "content": [{"type": "text", "text": text}],
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 11, "output_tokens": 7}
            }),
        };
        return (StatusCode::OK, "application/json", payload.to_string());
    }
    let body = match protocol {
        "chat" => {
            let first = json!({
                "id": "chatcmpl-qa",
                "object": "chat.completion.chunk",
                "choices": [{"index": 0, "delta": {"content": "QA_"}, "finish_reason": null}]
            });
            let second = json!({
                "id": "chatcmpl-qa",
                "object": "chat.completion.chunk",
                "choices": [{"index": 0, "delta": {"content": "RUST_OK"}, "finish_reason": null}]
            });
            let stop = json!({
                "id": "chatcmpl-qa",
                "object": "chat.completion.chunk",
                "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]
            });
            let usage = json!({
                "id": "chatcmpl-qa",
                "object": "chat.completion.chunk",
                "choices": [],
                "usage": {"prompt_tokens": 11, "completion_tokens": 7, "total_tokens": 18}
            });
            format!(
                "data: {first}\n\ndata: {second}\n\ndata: {stop}\n\ndata: {usage}\n\ndata: [DONE]\n\n"
            )
        }
        "responses" => {
            let created = json!({
                "type": "response.created",
                "response": {"id": "resp_qa", "status": "in_progress", "output": []}
            });
            let first = json!({"type": "response.output_text.delta", "delta": "QA_"});
            let second = json!({"type": "response.output_text.delta", "delta": "RUST_OK"});
            let completed = json!({
                "type": "response.completed",
                "response": {
                    "id": "resp_qa",
                    "status": "completed",
                    "output": [{
                        "type": "message",
                        "role": "assistant",
                        "content": [{"type": "output_text", "text": text}]
                    }],
                    "usage": {"input_tokens": 11, "output_tokens": 7, "total_tokens": 18}
                }
            });
            format!(
                "event: response.created\ndata: {created}\n\nevent: response.output_text.delta\ndata: {first}\n\nevent: response.output_text.delta\ndata: {second}\n\nevent: response.completed\ndata: {completed}\n\n"
            )
        }
        _ => {
            let start = json!({
                "type": "message_start",
                "message": {
                    "id": "msg_qa",
                    "type": "message",
                    "role": "assistant",
                    "content": [],
                    "usage": {"input_tokens": 11, "output_tokens": 0}
                }
            });
            let block = json!({
                "type": "content_block_start",
                "index": 0,
                "content_block": {"type": "text", "text": ""}
            });
            let first = json!({
                "type": "content_block_delta",
                "index": 0,
                "delta": {"type": "text_delta", "text": "QA_"}
            });
            let second = json!({
                "type": "content_block_delta",
                "index": 0,
                "delta": {"type": "text_delta", "text": "RUST_OK"}
            });
            let delta = json!({
                "type": "message_delta",
                "delta": {"stop_reason": "end_turn"},
                "usage": {"output_tokens": 7}
            });
            let stop = json!({"type": "message_stop"});
            format!(
                "event: message_start\ndata: {start}\n\nevent: content_block_start\ndata: {block}\n\nevent: content_block_delta\ndata: {first}\n\nevent: content_block_delta\ndata: {second}\n\nevent: message_delta\ndata: {delta}\n\nevent: message_stop\ndata: {stop}\n\n"
            )
        }
    };
    (StatusCode::OK, "text/event-stream", body)
}

async fn provider_handler(
    State(state): State<ProviderState>,
    uri: Uri,
    headers: HeaderMap,
    body_bytes: Bytes,
) -> Response {
    let path = uri.path().to_string();
    let raw = String::from_utf8_lossy(&body_bytes).to_string();
    let body: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
    let stream = body.get("stream").and_then(Value::as_bool).unwrap_or(false);
    let mut header_map = serde_json::Map::new();
    for (name, value) in headers.iter() {
        header_map.insert(
            name.as_str().to_owned(),
            Value::String(value.to_str().unwrap_or_default().to_owned()),
        );
    }
    state
        .requests
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .push(Captured {
            path: path.clone(),
            authorization: header_text(&headers, "authorization"),
            x_api_key: header_text(&headers, "x-api-key"),
            anthropic_version: header_text(&headers, "anthropic-version"),
            headers: Value::Object(header_map),
            body,
            raw,
        });
    let protocol = if path.ends_with("/chat/completions") {
        "chat"
    } else if path.ends_with("/responses") {
        "responses"
    } else if path.ends_with("/messages") {
        "messages"
    } else {
        return (StatusCode::NOT_FOUND, "{}").into_response();
    };
    let (status, content_type, payload) = provider_payload(protocol, stream);
    Response::builder()
        .status(status)
        .header("content-type", content_type)
        .body(Body::from(payload))
        .unwrap()
}

async fn spawn_provider() -> (String, ProviderState) {
    let state = ProviderState::default();
    let router = Router::<ProviderState>::new()
        .fallback(provider_handler)
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock provider");
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (format!("http://127.0.0.1:{port}"), state)
}

async fn spawn_desktop(workspace: &Path, data_dir: &Path) -> String {
    let mut hub = HubConfig::new(workspace);
    hub.data_dir = data_dir.to_owned();
    hub.claude.program = "navo-missing-claude-cli".into();
    hub.codex.program = "navo-missing-codex-cli".into();
    hub.turn_timeout = Duration::from_secs(30);
    let state = DesktopState {
        hub,
        data_dir: data_dir.to_owned(),
        mock: false,
        sessions: SessionStore::load(data_dir.to_owned()),
    };
    let router = build_router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind desktop");
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    format!("http://127.0.0.1:{port}")
}

async fn get_json(client: &Client, url: String) -> (StatusCode, Value) {
    let response = client.get(url).send().await.unwrap();
    let status = response.status();
    let value = response.json().await.unwrap_or(Value::Null);
    (status, value)
}

fn origin_of(url: &str) -> String {
    let scheme_end = url.find("://").map_or(0, |index| index + 3);
    let rest = &url[scheme_end..];
    let authority_end = rest.find('/').unwrap_or(rest.len());
    format!("{}{}", &url[..scheme_end], &rest[..authority_end])
}

async fn post_json(client: &Client, url: String, body: Value) -> (StatusCode, Value) {
    let origin = origin_of(&url);
    let response = client
        .post(url)
        .header("Origin", origin)
        .json(&body)
        .send()
        .await
        .unwrap();
    let status = response.status();
    let value = response.json().await.unwrap_or(Value::Null);
    (status, value)
}

fn is_error(status: StatusCode, payload: &Value) -> bool {
    status.is_client_error()
        && payload
            .get("error")
            .and_then(Value::as_str)
            .is_some_and(|text| !text.trim().is_empty())
}

async fn wait_session(client: &Client, base: &str, id: &str) -> Value {
    let url = format!("{base}/api/sessions/{id}");
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let (status, row) = get_json(client, url.clone()).await;
            assert_eq!(status, StatusCode::OK, "{row}");
            let state = row["status"].as_str().unwrap_or("");
            if matches!(state, "completed" | "failed" | "cancelled") {
                return row;
            }
            assert!(matches!(state, "queued" | "running"), "{row}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("session timeout")
}

fn git(dir: &Path, args: &[&str]) {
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
}

fn init_repo(dir: &Path) {
    git(dir, &["init", "-q"]);
    git(dir, &["config", "user.email", "test@example.invalid"]);
    git(dir, &["config", "user.name", "Navo Test"]);
    git(dir, &["config", "core.autocrlf", "false"]);
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", "base"]);
}

fn dir_contains(root: &Path, needle: &[u8]) -> bool {
    fn walk(dir: &Path, needle: &[u8]) -> bool {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return false;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if walk(&path, needle) {
                    return true;
                }
            } else if let Ok(bytes) = std::fs::read(&path) {
                if bytes.windows(needle.len()).any(|window| window == needle) {
                    return true;
                }
            }
        }
        false
    }
    walk(root, needle)
}

#[tokio::test]
async fn connections_api_crud_probes_three_protocols_and_keeps_keys_private() {
    let workspace = TestDir::new("api-conn-ws");
    let data = TestDir::new("api-conn-data");
    let (provider, state) = spawn_provider().await;
    let base = spawn_desktop(&workspace, &data).await;
    let client = Client::new();
    let sentinel = "rust-connection-sentinel-key";
    let gateway = format!("{provider}/gw/v1");

    let (status, rows) = get_json(&client, format!("{base}/api/connections")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(rows, json!([]));

    // Draft probes cover all three protocols in JSON and SSE modes.
    for protocol in ["openai_chat", "openai_responses", "anthropic_messages"] {
        for stream in [false, true] {
            let suffix = match protocol {
                "openai_chat" => "/chat/completions",
                "openai_responses" => "/responses",
                _ => "/messages",
            };
            let auth_mode = if protocol == "anthropic_messages" {
                "api_key"
            } else {
                "bearer"
            };
            let before = state.len();
            let (status, body) = post_json(
                &client,
                format!("{base}/api/connections/test"),
                json!({
                    "name": "Rust Probe",
                    "base_url": gateway,
                    "protocol": protocol,
                    "auth_mode": auth_mode,
                    "api_key": sentinel,
                    "enabled": true,
                    "stream": stream,
                    "model": "qa-rust-model"
                }),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{protocol} stream={stream}: {body}");
            assert_eq!(body["ok"], true, "{body}");
            let expected_endpoint = format!("{gateway}{suffix}");
            assert_eq!(body["endpoint"], expected_endpoint.as_str(), "{body}");
            assert!(body["elapsed_ms"].is_number(), "{body}");
            assert!(!body.to_string().contains(sentinel), "{body}");
            let requests = state.snapshot();
            assert_eq!(requests.len(), before + 1, "one probe request only");
            let request = requests.last().unwrap();
            assert_eq!(request.path, format!("/gw/v1{suffix}"));
            assert_eq!(request.body["model"], "qa-rust-model");
            assert_eq!(request.body["stream"], json!(stream));
            assert!(!request.raw.contains(sentinel), "{}", request.raw);
            if auth_mode == "bearer" {
                assert_eq!(request.authorization, format!("Bearer {sentinel}"));
            } else {
                assert_eq!(request.x_api_key, sentinel);
                assert!(!request.anthropic_version.trim().is_empty());
            }
            // Ensure headers are captured as a JSON object for diagnostics.
            assert!(request.headers.is_object());
        }
    }
    let (_, rows) = get_json(&client, format!("{base}/api/connections")).await;
    assert_eq!(rows, json!([]), "draft probes must not persist connections");

    // Unsafe auth and missing credentials fail without HTTP egress.
    let (status, body) = post_json(
        &client,
        format!("{base}/api/connections/test"),
        json!({
            "name": "Remote None",
            "base_url": "https://example.invalid/v1",
            "protocol": "openai_chat",
            "auth_mode": "none",
            "enabled": true,
            "stream": false,
            "model": "qa-rust-model"
        }),
    )
    .await;
    assert!(
        is_error(status, &body),
        "remote auth_mode none: {status} {body}"
    );
    let before = state.len();
    let (status, body) = post_json(
        &client,
        format!("{base}/api/connections/test"),
        json!({
            "name": "Missing Key",
            "base_url": gateway,
            "protocol": "openai_chat",
            "auth_mode": "bearer",
            "enabled": true,
            "stream": false,
            "model": "qa-rust-model"
        }),
    )
    .await;
    assert!(
        is_error(status, &body) || body.get("ok").and_then(Value::as_bool) != Some(true),
        "{status} {body}"
    );
    assert_eq!(
        state.len(),
        before,
        "missing credential must not send a request"
    );

    // Connection CRUD, revision checks, delete and secret storage.
    let (status, created) = post_json(
        &client,
        format!("{base}/api/connections"),
        json!({
            "name": "Rust CRUD",
            "base_url": gateway,
            "protocol": "openai_chat",
            "auth_mode": "bearer",
            "api_key": sentinel,
            "enabled": true,
            "stream": false
        }),
    )
    .await;
    assert!(status.is_success(), "{status} {created}");
    assert_eq!(created["has_key"], true, "{created}");
    assert!(created["revision"].is_u64(), "{created}");
    assert!(!created.to_string().contains(sentinel), "{created}");
    let id = created["id"].as_str().unwrap().to_owned();
    let revision = created["revision"].as_u64().unwrap();
    assert!(
        !dir_contains(&data, sentinel.as_bytes()),
        "connection key stored in plaintext"
    );
    let stored = navo::connections::get(&data, &id).expect("stored connection");
    assert_eq!(stored.revision, revision);
    assert_eq!(
        navo::connections::secret(&data, &stored)
            .expect("load stored secret")
            .as_deref(),
        Some(sentinel)
    );
    let mut stale_connection = stored.clone();
    stale_connection.revision += 1;
    assert!(
        navo::connections::secret(&data, &stale_connection).is_err(),
        "stale connection revision must not expose the secret"
    );

    let (_, rows) = get_json(&client, format!("{base}/api/connections")).await;
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert!(!rows.to_string().contains(sentinel), "{rows}");

    let (status, renamed) = post_json(
        &client,
        format!("{base}/api/connections"),
        json!({
            "id": id,
            "revision": revision,
            "name": "Rust CRUD Renamed",
            "base_url": gateway,
            "protocol": "openai_chat",
            "auth_mode": "bearer",
            "enabled": true,
            "stream": false
        }),
    )
    .await;
    assert!(status.is_success(), "{status} {renamed}");
    assert_eq!(renamed["name"], "Rust CRUD Renamed");
    assert_eq!(renamed["has_key"], true, "{renamed}");
    assert_ne!(renamed["revision"].as_u64(), Some(revision));
    let next_revision = renamed["revision"].as_u64().unwrap();

    let (status, stale) = post_json(
        &client,
        format!("{base}/api/connections"),
        json!({
            "id": id,
            "revision": revision,
            "name": "Stale",
            "base_url": gateway,
            "protocol": "openai_chat",
            "auth_mode": "bearer",
            "enabled": true,
            "stream": false
        }),
    )
    .await;
    assert!(is_error(status, &stale), "stale update: {status} {stale}");

    let (status, stale_delete) = post_json(
        &client,
        format!("{base}/api/connections/delete"),
        json!({"id": id, "revision": revision}),
    )
    .await;
    assert!(is_error(status, &stale_delete), "{status} {stale_delete}");
    let (status, deleted) = post_json(
        &client,
        format!("{base}/api/connections/delete"),
        json!({"id": id, "revision": next_revision}),
    )
    .await;
    assert!(status.is_success(), "{status} {deleted}");
    assert_eq!(deleted["ok"], true);
    let (_, rows) = get_json(&client, format!("{base}/api/connections")).await;
    assert_eq!(rows, json!([]));
}

#[tokio::test]
async fn api_profiles_chat_and_approved_files_without_cli() {
    let workspace = TestDir::new("api-chat-ws");
    let data = TestDir::new("api-chat-data");
    std::fs::write(workspace.join("shipping.js"), SHIPPING_SOURCE).unwrap();
    std::fs::write(workspace.join("shipping.test.js"), SHIPPING_TEST).unwrap();
    std::fs::write(workspace.join(".env"), "API_SECRET=do-not-send\n").unwrap();
    init_repo(&workspace);
    let (provider, state) = spawn_provider().await;
    let base = spawn_desktop(&workspace, &data).await;
    let client = Client::new();
    let sentinel = "rust-chat-sentinel-key";

    let (status, config) = get_json(&client, format!("{base}/api/config")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(config["mock"], false);
    assert_eq!(config["tools"]["claude"], false);
    assert_eq!(config["tools"]["codex"], false);

    let project = workspace.display().to_string();
    let (status, approved) = post_json(
        &client,
        format!("{base}/api/api-files"),
        json!({"project": project, "paths": ["shipping.js"]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{approved}");
    let file = &approved["files"][0];
    assert_eq!(file["path"], "shipping.js");
    assert_eq!(file["content"], SHIPPING_SOURCE);
    let expected_sha = {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        hash.update(SHIPPING_SOURCE.as_bytes());
        format!("{:x}", hash.finalize())
    };
    assert_eq!(file["sha256"], expected_sha.as_str(), "{approved}");
    let (status, rejected) = post_json(
        &client,
        format!("{base}/api/api-files"),
        json!({"project": project, "paths": ["../outside.txt"]}),
    )
    .await;
    assert!(is_error(status, &rejected), "{status} {rejected}");

    let (status, connection) = post_json(
        &client,
        format!("{base}/api/connections"),
        json!({
            "name": "Rust Chat",
            "base_url": format!("{provider}/gw/v1"),
            "protocol": "anthropic_messages",
            "auth_mode": "api_key",
            "api_key": sentinel,
            "enabled": true,
            "stream": true
        }),
    )
    .await;
    assert!(status.is_success(), "{status} {connection}");
    let connection_id = connection["id"].as_str().unwrap().to_owned();
    let connection_revision = connection["revision"].as_u64().unwrap();

    let (status, mut registry) = get_json(&client, format!("{base}/api/registry")).await;
    assert_eq!(status, StatusCode::OK);
    registry["profiles"].as_array_mut().unwrap().push(json!({
        "id": "qa_rust_api",
        "name": "QA Rust API",
        "engine": "api",
        "model": "qa-rust-chat",
        "instructions": "QA_RUST_INSTRUCTIONS",
        "enabled": true,
        "connection_id": connection_id,
        "allow_edits": false
    }));
    let (status, saved) = post_json(&client, format!("{base}/api/registry"), registry).await;
    assert_eq!(status, StatusCode::OK, "{saved}");

    // Missing and stale connection revisions never reach the provider.
    let mut session_body = json!({
        "task": "QA_RUST_CHAT_TASK",
        "profile_id": "qa_rust_api",
        "peer_review": false,
        "limits": {"max_agent_calls": 2}
    });
    let before = state.len();
    let (status, missing) = post_json(
        &client,
        format!("{base}/api/sessions"),
        session_body.clone(),
    )
    .await;
    assert!(status.is_client_error(), "{status} {missing}");
    session_body["connection_revisions"] = json!({});
    session_body["connection_revisions"][connection_id.as_str()] = json!(connection_revision + 50);
    let (status, stale) = post_json(
        &client,
        format!("{base}/api/sessions"),
        session_body.clone(),
    )
    .await;
    assert!(status.is_client_error(), "{status} {stale}");
    assert_eq!(
        state.len(),
        before,
        "rejected sessions must make no request"
    );

    session_body["connection_revisions"][connection_id.as_str()] = json!(connection_revision);
    let (status, created) = post_json(&client, format!("{base}/api/sessions"), session_body).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let session_id = created["id"].as_str().unwrap().to_owned();
    let done = wait_session(&client, &base, &session_id).await;
    assert_eq!(done["status"], "completed", "{done}");
    assert!(
        done["output"]
            .as_str()
            .unwrap_or_default()
            .contains("QA_RUST_OK"),
        "{done}"
    );

    let requests = state.snapshot();
    assert_eq!(requests.len(), before + 1, "one provider request");
    let request = requests.last().unwrap();
    assert_eq!(request.path, "/gw/v1/messages");
    assert_eq!(request.x_api_key, sentinel);
    assert!(!request.anthropic_version.trim().is_empty());
    assert_eq!(request.body["model"], "qa-rust-chat");
    assert_eq!(request.body["stream"], json!(true));
    assert!(!request.raw.contains(sentinel), "{}", request.raw);
    assert!(!request.raw.contains("do-not-send"), "{}", request.raw);
    let prompt = serde_json::to_string(&request.body).unwrap();
    assert!(prompt.contains("QA_RUST_CHAT_TASK"), "{prompt}");
    assert!(prompt.contains("QA_RUST_INSTRUCTIONS"), "{prompt}");

    let (status, usage) =
        get_json(&client, format!("{base}/api/sessions/{session_id}/usage")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(usage["legacy"], false, "{usage}");
    assert_eq!(usage["total_tokens"], 18, "{usage}");
    assert_eq!(usage["missing_usage"], 0, "{usage}");
    let calls = usage["calls"].as_array().unwrap();
    assert_eq!(calls.len(), 1, "{usage}");
    assert_eq!(calls[0]["profile_id"], "qa_rust_api");
    assert_eq!(calls[0]["input_tokens"], 11);
    assert_eq!(calls[0]["output_tokens"], 7);
    assert_eq!(done["budget"]["calls"], 1, "{done}");
    assert_eq!(done["budget"]["reported_tokens"], 18, "{done}");
}

#[test]
fn api_patch_validates_approved_files_and_atomic_edits() {
    let project = TestDir::new("api-patch");
    std::fs::write(project.join("shipping.js"), SHIPPING_SOURCE).unwrap();
    std::fs::write(project.join("shipping.test.js"), SHIPPING_TEST).unwrap();
    std::fs::write(project.join(".env"), "API_SECRET=do-not-send\n").unwrap();

    let approved = navo::delivery::api_patch::approve(&project, &["shipping.js".to_owned()])
        .expect("approve shipping.js");
    assert_eq!(approved.len(), 1);
    assert_eq!(approved[0].path, "shipping.js");
    assert_eq!(approved[0].content, SHIPPING_SOURCE);
    assert_eq!(approved[0].sha256.len(), 64);
    for bad in [
        "../outside.js",
        "/absolute.js",
        ".env",
        "shipping.test.js/../x",
    ] {
        assert!(
            navo::delivery::api_patch::approve(&project, &[bad.to_owned()]).is_err(),
            "unsafe path accepted: {bad}"
        );
    }
    let prompt = navo::delivery::api_patch::prompt("Fix the boundary fee", &approved);
    assert!(prompt.contains(SHIPPING_SOURCE), "{prompt}");
    assert!(prompt.contains("\"edits\""));
    assert!(prompt.contains("\"before\""));

    let valid = r#"{"summary":"Fixed boundary","edits":[{"path":"shipping.js","before":"n > 100 ? 0 : 5","after":"n >= 100 ? 0 : 5"}]}"#;
    let invalid =
        r#"{"summary":"bad","edits":[{"path":"shipping.js","before":"missing","after":"x"}]}"#;
    assert!(
        navo::delivery::api_patch::apply(&project, &approved, invalid).is_err(),
        "nonexistent context must fail"
    );
    assert_eq!(
        std::fs::read_to_string(project.join("shipping.js")).unwrap(),
        SHIPPING_SOURCE,
        "failed patch must not touch the file"
    );
    let unapproved = r#"{"summary":"bad","edits":[{"path":"shipping.test.js","before":"fee(100), 0","after":"fee(100), 5"}]}"#;
    assert!(
        navo::delivery::api_patch::apply(&project, &approved, unapproved).is_err(),
        "unapproved test edit must fail"
    );
    assert_eq!(
        std::fs::read_to_string(project.join("shipping.test.js")).unwrap(),
        SHIPPING_TEST
    );
    let summary =
        navo::delivery::api_patch::apply(&project, &approved, valid).expect("valid patch applies");
    assert_eq!(summary, "Fixed boundary");
    assert_eq!(
        std::fs::read_to_string(project.join("shipping.js")).unwrap(),
        "exports.fee = n => n >= 100 ? 0 : 5;\n"
    );
}
