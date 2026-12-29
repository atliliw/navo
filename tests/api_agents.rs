//! Focused integration tests for the 0.3.0 API-agent contract.
//!
//! These tests run the real desktop router with no CLI agents configured and a
//! loopback mock HTTP provider. They cover connection CRUD and key isolation,
//! connection probing over the three protocols in JSON and SSE modes, approved
//! file preview and non-CLI API chat sessions.

// This suite only needs `TestDir` from the shared support module; the CLI mock
// fixtures are unused here and would otherwise trigger dead-code warnings.
// The module lives in a subdirectory next to this root file.
#[path = "api_agents/parallel_coding.rs"]
mod parallel_coding;
#[allow(dead_code)]
mod support;

use std::collections::HashMap;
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

// --- Parallel ordinary chat (P1-05) fixtures and tests ---

const PARALLEL_TASK: &str = "PARALLEL_TASK_ALPHA compare both lanes";
const LEAD_MODEL: &str = "qa-parallel-lead";
const W1_MODEL: &str = "qa-parallel-worker-one";
const W2_MODEL: &str = "qa-parallel-worker-two";
const LEAD_KEY: &str = "parallel-lead-sentinel-key";
const W1_KEY: &str = "parallel-w1-sentinel-key";
const W2_KEY: &str = "parallel-w2-sentinel-key";
const W1_TASK: &str = "Inspect alpha lane";
const W2_TASK: &str = "Inspect beta lane";
const WORKER_ONE_DONE: &str = "WORKER_ONE_DONE";
const WORKER_TWO_DONE: &str = "WORKER_TWO_DONE";
const MALFORMED_PLAN_TASK: &str = "MALFORMED_PLAN_TASK";

/// Loopback provider state for parallel chat tests.
///
/// Worker requests rendezvous on a tokio barrier sized to the worker count,
/// with a timeout in the handler, so a sequential implementation fails fast
/// instead of hanging and concurrent workers prove real overlap.
#[derive(Clone)]
struct ParallelProviderState {
    requests: Arc<Mutex<Vec<Captured>>>,
    workers: Arc<tokio::sync::Barrier>,
}

impl ParallelProviderState {
    fn new(worker_count: usize) -> Self {
        Self {
            requests: Arc::new(Mutex::new(Vec::new())),
            workers: Arc::new(tokio::sync::Barrier::new(worker_count)),
        }
    }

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

/// Build a non-streaming protocol response with dynamic assistant text.
fn parallel_provider_payload(protocol: &str, text: &str) -> (StatusCode, &'static str, String) {
    let payload = match protocol {
        "chat" => json!({
            "id": "chatcmpl-parallel",
            "object": "chat.completion",
            "model": "qa-parallel",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": text},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
        }),
        "responses" => json!({
            "id": "resp_parallel",
            "object": "response",
            "status": "completed",
            "output": [{
                "type": "message",
                "role": "assistant",
                "content": [{"type": "output_text", "text": text}]
            }],
            "usage": {"input_tokens": 10, "output_tokens": 5, "total_tokens": 15}
        }),
        _ => json!({
            "id": "msg_parallel",
            "type": "message",
            "role": "assistant",
            "content": [{"type": "text", "text": text}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 10, "output_tokens": 5}
        }),
    };
    (StatusCode::OK, "application/json", payload.to_string())
}

/// Deterministic mock provider for parallel chat.
///
/// The lead plans unless its prompt already carries both worker results (then
/// it synthesizes) or the task requests a malformed plan. Each worker blocks
/// on the shared barrier until all workers are in flight, then returns its
/// distinct marker so the synthesis prompt can be checked.
async fn parallel_provider_handler(
    State(state): State<ParallelProviderState>,
    uri: Uri,
    headers: HeaderMap,
    body_bytes: Bytes,
) -> Response {
    let path = uri.path().to_string();
    let raw = String::from_utf8_lossy(&body_bytes).to_string();
    let body: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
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
            body: body.clone(),
            raw: raw.clone(),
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
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let prompt_text = body.to_string();
    let text = if model == LEAD_MODEL {
        if prompt_text.contains(MALFORMED_PLAN_TASK) {
            "not a json plan".to_string()
        } else if prompt_text.contains(WORKER_ONE_DONE) && prompt_text.contains(WORKER_TWO_DONE) {
            format!("LEAD_FINAL: {WORKER_ONE_DONE} + {WORKER_TWO_DONE}")
        } else {
            json!({
                "assignments": [
                    {"agent": "w1", "task": W1_TASK},
                    {"agent": "w2", "task": W2_TASK}
                ]
            })
            .to_string()
        }
    } else if model == W1_MODEL || model == W2_MODEL {
        // Both worker calls must be in flight together to pass the barrier.
        let reached = tokio::time::timeout(Duration::from_secs(5), state.workers.wait()).await;
        if reached.is_err() {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                "{\"error\":\"parallel worker barrier timeout\"}",
            )
                .into_response();
        }
        if model == W1_MODEL {
            WORKER_ONE_DONE.to_string()
        } else {
            WORKER_TWO_DONE.to_string()
        }
    } else {
        "UNKNOWN_PARALLEL_MODEL".to_string()
    };
    let (status, content_type, payload) = parallel_provider_payload(protocol, &text);
    Response::builder()
        .status(status)
        .header("content-type", content_type)
        .body(Body::from(payload))
        .unwrap()
}

async fn spawn_parallel_provider(worker_count: usize) -> (String, ParallelProviderState) {
    let state = ParallelProviderState::new(worker_count);
    let router = Router::<ParallelProviderState>::new()
        .fallback(parallel_provider_handler)
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind parallel mock provider");
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (format!("http://127.0.0.1:{port}"), state)
}

async fn create_parallel_connection(
    client: &Client,
    base: &str,
    name: &str,
    gateway: &str,
    protocol: &str,
    auth_mode: &str,
    api_key: &str,
) -> (String, u64) {
    let (status, created) = post_json(
        client,
        format!("{base}/api/connections"),
        json!({
            "name": name,
            "base_url": gateway,
            "protocol": protocol,
            "auth_mode": auth_mode,
            "api_key": api_key,
            "enabled": true,
            "stream": false
        }),
    )
    .await;
    assert!(
        status.is_success(),
        "create connection {name}: {status} {created}"
    );
    let id = created["id"].as_str().expect("connection id").to_owned();
    let revision = created["revision"].as_u64().expect("connection revision");
    (id, revision)
}

struct ParallelFixture {
    workspace: TestDir,
    _data: TestDir,
    base: String,
    provider: ParallelProviderState,
    lead_connection: (String, u64),
    w1_connection: (String, u64),
    w2_connection: (String, u64),
}

impl ParallelFixture {
    fn revisions(&self) -> HashMap<String, u64> {
        [
            self.lead_connection.clone(),
            self.w1_connection.clone(),
            self.w2_connection.clone(),
        ]
        .into_iter()
        .collect()
    }
}

/// Wire three API profiles on three protocols plus one disabled worker.
async fn setup_parallel_fixture(client: &Client, label: &str) -> ParallelFixture {
    let workspace = TestDir::new(&format!("{label}-ws"));
    let data = TestDir::new(&format!("{label}-data"));
    std::fs::write(workspace.join(".env"), "PARALLEL_FILE_SECRET=do-not-send\n").unwrap();
    std::fs::write(workspace.join("notes.txt"), "UNAPPROVED_FILE_SECRET\n").unwrap();
    let (provider_url, provider) = spawn_parallel_provider(2).await;
    let base = spawn_desktop(&workspace, &data).await;
    let gateway = format!("{provider_url}/gw/v1");
    let lead_connection = create_parallel_connection(
        client,
        &base,
        "Parallel Lead Conn",
        &gateway,
        "openai_chat",
        "bearer",
        LEAD_KEY,
    )
    .await;
    let w1_connection = create_parallel_connection(
        client,
        &base,
        "Parallel Worker One Conn",
        &gateway,
        "openai_responses",
        "bearer",
        W1_KEY,
    )
    .await;
    let w2_connection = create_parallel_connection(
        client,
        &base,
        "Parallel Worker Two Conn",
        &gateway,
        "anthropic_messages",
        "api_key",
        W2_KEY,
    )
    .await;
    let (status, mut registry) = get_json(client, format!("{base}/api/registry")).await;
    assert_eq!(status, StatusCode::OK, "{registry}");
    {
        let profiles = registry["profiles"]
            .as_array_mut()
            .expect("registry profiles");
        let mut push_profile = |id: &str,
                                name: &str,
                                model: &str,
                                connection_id: &str,
                                instructions: &str,
                                enabled: bool| {
            profiles.push(json!({
                "id": id,
                "name": name,
                "engine": "api",
                "model": model,
                "instructions": instructions,
                "enabled": enabled,
                "connection_id": connection_id,
                "allow_edits": false
            }));
        };
        push_profile(
            "lead",
            "Parallel Lead",
            LEAD_MODEL,
            &lead_connection.0,
            "LEAD_ROLE_ONLY",
            true,
        );
        push_profile(
            "w1",
            "Worker One",
            W1_MODEL,
            &w1_connection.0,
            "W1_ROLE_ONLY",
            true,
        );
        push_profile(
            "w2",
            "Worker Two",
            W2_MODEL,
            &w2_connection.0,
            "W2_ROLE_ONLY",
            true,
        );
        push_profile(
            "w_off",
            "Worker Off",
            "qa-parallel-off",
            &lead_connection.0,
            "OFF_ROLE_ONLY",
            false,
        );
    }
    let (status, saved) = post_json(client, format!("{base}/api/registry"), registry).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    ParallelFixture {
        workspace,
        _data: data,
        base,
        provider,
        lead_connection,
        w1_connection,
        w2_connection,
    }
}

fn states_for<'a>(events: &'a [Value], phase: &str, agent: &str) -> Vec<&'a str> {
    events
        .iter()
        .filter(|event| {
            event["type"] == "parallel" && event["phase"] == phase && event["agent"] == agent
        })
        .filter_map(|event| event["state"].as_str())
        .collect()
}

fn assert_parallel_event_shape(event: &Value, created_at_ms: u64, updated_at_ms: u64) {
    assert_eq!(event["type"], "parallel", "{event}");
    let state = event["state"].as_str().unwrap_or_default();
    assert!(
        ["queued", "running", "completed", "failed"].contains(&state),
        "{event}"
    );
    let phase = event["phase"].as_str().unwrap_or_default();
    assert!(["plan", "worker", "synthesis"].contains(&phase), "{event}");
    let at_ms = event["at_ms"].as_u64().expect("parallel at_ms");
    assert!(at_ms >= created_at_ms, "{event}");
    assert!(at_ms <= updated_at_ms.saturating_add(1_000), "{event}");
    assert!(
        event["turn"].as_u64().is_some_and(|turn| turn >= 1),
        "{event}"
    );
    assert!(
        !event["agent"].as_str().unwrap_or_default().is_empty(),
        "{event}"
    );
    assert!(
        !event["name"].as_str().unwrap_or_default().is_empty(),
        "{event}"
    );
    assert!(event["task"].is_string(), "{event}");
}

#[tokio::test]
async fn parallel_chat_runs_three_api_profiles_concurrently_and_synthesizes() {
    let client = Client::new();
    let fixture = setup_parallel_fixture(&client, "parallel-ok").await;
    let base = fixture.base.clone();
    let (status, created) = post_json(
        &client,
        format!("{base}/api/sessions"),
        json!({
            "task": PARALLEL_TASK,
            "profile_id": "lead",
            "parallel_ids": ["w1", "w2"],
            "peer_review": false,
            "reviewer_id": null,
            "workflow_id": null,
            "delivery": null,
            "limits": {"max_agent_calls": 4},
            "connection_revisions": fixture.revisions()
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert!(
        created.get("parallel_ids").is_none(),
        "SessionRecord must not store parallel_ids: {created}"
    );
    let session_id = created["id"].as_str().unwrap().to_owned();
    let done = wait_session(&client, &base, &session_id).await;
    assert_eq!(done["status"], "completed", "{done}");
    assert!(
        done.get("parallel_ids").is_none(),
        "SessionRecord must not store parallel_ids: {done}"
    );
    let output = done["output"].as_str().expect("completed output");
    assert!(output.contains("LEAD_FINAL"), "{done}");
    assert!(output.contains(WORKER_ONE_DONE), "{done}");
    assert!(output.contains(WORKER_TWO_DONE), "{done}");

    // Four provider calls total: lead plan, two concurrent workers, synthesis.
    let requests = fixture.provider.snapshot();
    assert_eq!(requests.len(), 4, "expected four provider calls");
    let indices_for = |model: &str| -> Vec<usize> {
        requests
            .iter()
            .enumerate()
            .filter_map(|(index, request)| {
                (request.body["model"].as_str() == Some(model)).then_some(index)
            })
            .collect()
    };
    let lead_indices = indices_for(LEAD_MODEL);
    assert_eq!(lead_indices.len(), 2, "lead must plan and synthesize");
    let plan_index = lead_indices[0];
    let synthesis_index = lead_indices[1];
    let one_indices = indices_for(W1_MODEL);
    assert_eq!(one_indices.len(), 1, "worker one must call once");
    let one_index = one_indices[0];
    let two_indices = indices_for(W2_MODEL);
    assert_eq!(two_indices.len(), 1, "worker two must call once");
    let two_index = two_indices[0];
    assert_eq!(plan_index, 0, "planning must happen first");
    assert_eq!(synthesis_index, 3, "synthesis must happen last");
    assert!(one_index > plan_index && two_index > plan_index);
    assert!(one_index < synthesis_index && two_index < synthesis_index);

    let plan = &requests[plan_index];
    assert_eq!(plan.path, "/gw/v1/chat/completions");
    assert_eq!(plan.authorization, format!("Bearer {LEAD_KEY}"));
    assert!(plan.raw.contains("PARALLEL_TASK_ALPHA"), "{}", plan.raw);
    assert!(plan.raw.contains("LEAD_ROLE_ONLY"), "{}", plan.raw);
    assert!(!plan.raw.contains(WORKER_ONE_DONE), "{}", plan.raw);
    assert!(!plan.raw.contains(WORKER_TWO_DONE), "{}", plan.raw);

    let one = &requests[one_index];
    assert_eq!(one.path, "/gw/v1/responses");
    assert_eq!(one.authorization, format!("Bearer {W1_KEY}"));
    assert!(one.x_api_key.is_empty(), "{}", one.x_api_key);
    assert!(one.raw.contains("PARALLEL_TASK_ALPHA"), "{}", one.raw);
    assert!(one.raw.contains("W1_ROLE_ONLY"), "{}", one.raw);
    assert!(one.raw.contains(W1_TASK), "{}", one.raw);
    assert!(!one.raw.contains(W2_TASK), "{}", one.raw);
    assert!(!one.raw.contains(WORKER_TWO_DONE), "{}", one.raw);
    assert!(!one.raw.contains("Worker Two"), "{}", one.raw);

    let two = &requests[two_index];
    assert_eq!(two.path, "/gw/v1/messages");
    assert_eq!(two.x_api_key, W2_KEY);
    assert!(!two.anthropic_version.trim().is_empty());
    assert!(two.authorization.is_empty(), "{}", two.authorization);
    assert!(two.raw.contains("PARALLEL_TASK_ALPHA"), "{}", two.raw);
    assert!(two.raw.contains("W2_ROLE_ONLY"), "{}", two.raw);
    assert!(two.raw.contains(W2_TASK), "{}", two.raw);
    assert!(!two.raw.contains(W1_TASK), "{}", two.raw);
    assert!(!two.raw.contains(WORKER_ONE_DONE), "{}", two.raw);
    assert!(!two.raw.contains("Worker One"), "{}", two.raw);

    let synthesis = &requests[synthesis_index];
    assert_eq!(synthesis.path, "/gw/v1/chat/completions");
    assert_eq!(synthesis.authorization, format!("Bearer {LEAD_KEY}"));
    assert!(
        synthesis.raw.contains("PARALLEL_TASK_ALPHA"),
        "{}",
        synthesis.raw
    );
    assert!(
        synthesis.raw.contains("LEAD_ROLE_ONLY"),
        "{}",
        synthesis.raw
    );
    assert!(synthesis.raw.contains(WORKER_ONE_DONE), "{}", synthesis.raw);
    assert!(synthesis.raw.contains(WORKER_TWO_DONE), "{}", synthesis.raw);
    assert!(synthesis.raw.contains(W1_TASK), "{}", synthesis.raw);
    assert!(synthesis.raw.contains(W2_TASK), "{}", synthesis.raw);

    // Secrets and unapproved project files never reach the provider.
    let sensitive = [
        LEAD_KEY,
        W1_KEY,
        W2_KEY,
        "PARALLEL_FILE_SECRET",
        "UNAPPROVED_FILE_SECRET",
    ];
    for request in &requests {
        for secret in sensitive {
            assert!(!request.raw.contains(secret), "request leaked {secret}");
        }
    }

    // Parallel events carry the agreed transition shape and turn numbering.
    let events = done["events"].as_array().expect("session events");
    let created_at_ms = done["created_at_ms"].as_u64().expect("created_at_ms");
    let updated_at_ms = done["updated_at_ms"].as_u64().expect("updated_at_ms");
    assert!(created_at_ms >= 1_600_000_000_000, "epoch ms expected");
    let parallel_events: Vec<&Value> = events
        .iter()
        .filter(|event| event["type"] == "parallel")
        .collect();
    assert_eq!(parallel_events.len(), 12, "{done}");
    for event in &parallel_events {
        assert_parallel_event_shape(event, created_at_ms, updated_at_ms);
        let phase = event["phase"].as_str().unwrap_or_default();
        let agent = event["agent"].as_str().unwrap_or_default();
        let turn = event["turn"].as_u64().expect("parallel turn");
        let name = event["name"].as_str().unwrap_or_default();
        let task = event["task"].as_str().unwrap_or_default();
        match (phase, agent) {
            ("plan", "lead") => {
                assert_eq!(name, "Parallel Lead");
                assert_eq!(turn, 1);
                assert!(task.contains("PARALLEL_TASK_ALPHA"), "{event}");
            }
            ("worker", "w1") => {
                assert_eq!(name, "Worker One");
                assert_eq!(turn, 2);
                assert_eq!(task, W1_TASK, "{event}");
            }
            ("worker", "w2") => {
                assert_eq!(name, "Worker Two");
                assert_eq!(turn, 3);
                assert_eq!(task, W2_TASK, "{event}");
            }
            ("synthesis", "lead") => {
                assert_eq!(name, "Parallel Lead");
                assert_eq!(turn, 4);
                assert!(task.contains("PARALLEL_TASK_ALPHA"), "{event}");
            }
            other => panic!("unexpected parallel event {other:?}: {event}"),
        }
    }
    assert_eq!(
        states_for(events, "plan", "lead"),
        vec!["queued", "running", "completed"]
    );
    assert_eq!(
        states_for(events, "worker", "w1"),
        vec!["queued", "running", "completed"]
    );
    assert_eq!(
        states_for(events, "worker", "w2"),
        vec!["queued", "running", "completed"]
    );
    assert_eq!(
        states_for(events, "synthesis", "lead"),
        vec!["queued", "running", "completed"]
    );
    let mut parallel_turns: Vec<u64> = parallel_events
        .iter()
        .map(|event| event["turn"].as_u64().expect("turn"))
        .collect();
    parallel_turns.sort_unstable();
    parallel_turns.dedup();
    assert_eq!(parallel_turns, vec![1, 2, 3, 4]);

    // Standard turn events describe the four actual calls with stable ids.
    let started_events: Vec<&Value> = events
        .iter()
        .filter(|event| event["type"] == "turn_started")
        .collect();
    let finished_events: Vec<&Value> = events
        .iter()
        .filter(|event| event["type"] == "turn_finished")
        .collect();
    assert_eq!(started_events.len(), 4, "{done}");
    assert_eq!(finished_events.len(), 4, "{done}");
    let mut started_turns: HashMap<u64, &str> = HashMap::new();
    for event in &started_events {
        let turn = event["turn"].as_u64().expect("started turn");
        let agent = event["agent"].as_str().expect("started agent");
        assert!(
            started_turns.insert(turn, agent).is_none(),
            "duplicate turn_started: {event}"
        );
    }
    assert_eq!(started_turns.get(&1).copied(), Some("lead"));
    assert_eq!(started_turns.get(&2).copied(), Some("w1"));
    assert_eq!(started_turns.get(&3).copied(), Some("w2"));
    assert_eq!(started_turns.get(&4).copied(), Some("lead"));
    let mut finished_turns: HashMap<u64, (&str, &str)> = HashMap::new();
    for event in &finished_events {
        let turn = event["turn"].as_u64().expect("finished turn");
        let agent = event["agent"].as_str().expect("finished agent");
        let raw_output = event["raw_output"].as_str().expect("finished output");
        assert!(
            finished_turns.insert(turn, (agent, raw_output)).is_none(),
            "duplicate turn_finished: {event}"
        );
    }
    for turn in 1..=4_u64 {
        let started_agent = started_turns.get(&turn).copied();
        let finished_agent = finished_turns.get(&turn).map(|(agent, _)| *agent);
        assert_eq!(started_agent, finished_agent, "turn {turn} agent mismatch");
    }
    let (_, plan_output) = *finished_turns.get(&1).expect("plan output");
    assert!(plan_output.contains("assignments"), "{plan_output}");
    let (worker_one_agent, worker_one_output) = *finished_turns.get(&2).expect("worker one");
    assert_eq!(worker_one_agent, "w1");
    assert!(
        worker_one_output.contains(WORKER_ONE_DONE),
        "{worker_one_output}"
    );
    let (worker_two_agent, worker_two_output) = *finished_turns.get(&3).expect("worker two");
    assert_eq!(worker_two_agent, "w2");
    assert!(
        worker_two_output.contains(WORKER_TWO_DONE),
        "{worker_two_output}"
    );
    let (synthesis_agent, synthesis_output) = *finished_turns.get(&4).expect("synthesis");
    assert_eq!(synthesis_agent, "lead");
    assert!(
        synthesis_output.contains("LEAD_FINAL"),
        "{synthesis_output}"
    );
    assert!(
        synthesis_output.contains(WORKER_ONE_DONE),
        "{synthesis_output}"
    );
    assert!(
        synthesis_output.contains(WORKER_TWO_DONE),
        "{synthesis_output}"
    );

    let final_events: Vec<&Value> = events
        .iter()
        .filter(|event| event["type"] == "finished")
        .collect();
    assert_eq!(final_events.len(), 1, "{done}");
    assert_eq!(final_events[0]["output"].as_str(), Some(output));
    assert!(
        events.iter().all(|event| event["type"] != "failed"),
        "{done}"
    );

    // Usage attribution credits each profile and phase exactly once per call.
    let (status, usage) =
        get_json(&client, format!("{base}/api/sessions/{session_id}/usage")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(usage["legacy"], false, "{usage}");
    assert_eq!(usage["total_tokens"], 60, "{usage}");
    assert_eq!(usage["missing_usage"], 0, "{usage}");
    let calls = usage["calls"].as_array().expect("usage calls");
    assert_eq!(calls.len(), 4, "{usage}");
    let mut by_profile: HashMap<&str, usize> = HashMap::new();
    let mut by_phase: HashMap<&str, usize> = HashMap::new();
    for call in calls {
        *by_profile
            .entry(call["profile_id"].as_str().unwrap_or_default())
            .or_default() += 1;
        *by_phase
            .entry(call["phase"].as_str().unwrap_or_default())
            .or_default() += 1;
    }
    assert_eq!(by_profile.get("lead"), Some(&2), "{usage}");
    assert_eq!(by_profile.get("w1"), Some(&1), "{usage}");
    assert_eq!(by_profile.get("w2"), Some(&1), "{usage}");
    assert_eq!(by_phase.get("plan"), Some(&1), "{usage}");
    assert_eq!(by_phase.get("worker"), Some(&2), "{usage}");
    assert_eq!(by_phase.get("synthesis"), Some(&1), "{usage}");
    assert_eq!(done["budget"]["calls"].as_u64(), Some(4), "{done}");
    assert_eq!(
        done["budget"]["reported_tokens"].as_u64(),
        Some(60),
        "{done}"
    );

    for secret in sensitive {
        assert!(
            !done.to_string().contains(secret),
            "response leaked {secret}"
        );
        assert!(!usage.to_string().contains(secret), "usage leaked {secret}");
    }
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join(".env")).unwrap(),
        "PARALLEL_FILE_SECRET=do-not-send\n"
    );
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join("notes.txt")).unwrap(),
        "UNAPPROVED_FILE_SECRET\n"
    );
}

#[tokio::test]
async fn parallel_chat_malformed_plan_fails_without_worker_calls() {
    let client = Client::new();
    let fixture = setup_parallel_fixture(&client, "parallel-bad-plan").await;
    let base = fixture.base.clone();
    let (status, created) = post_json(
        &client,
        format!("{base}/api/sessions"),
        json!({
            "task": format!("{MALFORMED_PLAN_TASK} must not fabricate a result"),
            "profile_id": "lead",
            "parallel_ids": ["w1", "w2"],
            "peer_review": false,
            "reviewer_id": null,
            "workflow_id": null,
            "delivery": null,
            "connection_revisions": fixture.revisions()
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let session_id = created["id"].as_str().unwrap().to_owned();
    let done = wait_session(&client, &base, &session_id).await;
    assert_eq!(done["status"], "failed", "{done}");
    assert!(
        done["output"].is_null(),
        "failed plan must not fabricate output: {done}"
    );
    let error = done["error"].as_str().unwrap_or_default();
    assert!(!error.trim().is_empty(), "{done}");
    assert!(error.to_ascii_lowercase().contains("plan"), "{done}");
    assert!(done.get("parallel_ids").is_none(), "{done}");

    let requests = fixture.provider.snapshot();
    assert_eq!(requests.len(), 1, "only the lead plan call may run");
    assert_eq!(requests[0].body["model"].as_str(), Some(LEAD_MODEL));
    assert_eq!(requests[0].path, "/gw/v1/chat/completions");

    let events = done["events"].as_array().expect("session events");
    assert_eq!(
        states_for(events, "plan", "lead"),
        vec!["queued", "running", "failed"]
    );
    let parallel_events: Vec<&Value> = events
        .iter()
        .filter(|event| event["type"] == "parallel")
        .collect();
    assert_eq!(parallel_events.len(), 3, "{done}");
    assert!(
        parallel_events.iter().all(|event| {
            event["phase"] == "plan" && event["agent"] == "lead" && event["turn"] == 1
        }),
        "{done}"
    );
    let started_events: Vec<&Value> = events
        .iter()
        .filter(|event| event["type"] == "turn_started")
        .collect();
    assert_eq!(started_events.len(), 1, "{done}");
    assert_eq!(started_events[0]["turn"], 1);
    assert_eq!(started_events[0]["agent"], "lead");
    let finished_events: Vec<&Value> = events
        .iter()
        .filter(|event| event["type"] == "turn_finished")
        .collect();
    assert_eq!(finished_events.len(), 1, "{done}");
    assert_eq!(finished_events[0]["turn"], 1);
    assert_eq!(finished_events[0]["agent"], "lead");
    assert!(
        events.iter().all(|event| event["type"] != "finished"),
        "failed parallel chat must not emit Finished: {done}"
    );
    assert!(
        events.iter().any(|event| event["type"] == "failed"),
        "{done}"
    );

    let (status, usage) =
        get_json(&client, format!("{base}/api/sessions/{session_id}/usage")).await;
    assert_eq!(status, StatusCode::OK);
    let calls = usage["calls"].as_array().expect("usage calls");
    assert_eq!(calls.len(), 1, "{usage}");
    assert_eq!(calls[0]["profile_id"], "lead");
    assert_eq!(calls[0]["phase"], "plan");
}

#[tokio::test]
async fn parallel_chat_validates_rosters_and_pins_all_connection_revisions() {
    let client = Client::new();
    let fixture = setup_parallel_fixture(&client, "parallel-validation").await;
    let base = fixture.base.clone();
    let base_body = json!({
        "task": "VALIDATION_TASK_ONLY",
        "profile_id": "lead",
        "parallel_ids": ["w1", "w2"],
        "peer_review": false,
        "reviewer_id": null,
        "workflow_id": null,
        "delivery": null,
        "connection_revisions": fixture.revisions()
    });
    let mut cases: Vec<(&str, Value)> = Vec::new();
    let mut case = base_body.clone();
    case["parallel_ids"] = json!(["w1", "w1"]);
    cases.push(("duplicate workers", case));
    let mut case = base_body.clone();
    case["parallel_ids"] = json!(["w1", "lead"]);
    cases.push(("worker matches lead", case));
    let mut case = base_body.clone();
    case["parallel_ids"] = json!(["w1"]);
    cases.push(("too few workers", case));
    let mut case = base_body.clone();
    case["parallel_ids"] = json!(["w1", "w2", "a", "b", "c", "d", "e", "f", "g"]);
    cases.push(("too many workers", case));
    let mut case = base_body.clone();
    case["parallel_ids"] = json!(["w1", "ghost"]);
    cases.push(("unknown worker", case));
    let mut case = base_body.clone();
    case["parallel_ids"] = json!(["w1", "w_off"]);
    cases.push(("disabled worker", case));
    let mut case = base_body.clone();
    case["peer_review"] = json!(true);
    cases.push(("peer review enabled", case));
    let mut case = base_body.clone();
    case["reviewer_id"] = json!("w2");
    cases.push(("reviewer id present", case));
    let mut case = base_body.clone();
    case["workflow_id"] = json!("flow-1");
    cases.push(("workflow id present", case));
    let mut case = base_body.clone();
    case["delivery"] = json!({"suite": "node", "repairs": 0});
    cases.push(("delivery present", case));
    let mut case = base_body.clone();
    case["connection_revisions"]
        .as_object_mut()
        .unwrap()
        .remove(&fixture.lead_connection.0);
    cases.push(("missing lead revision", case));
    let mut case = base_body.clone();
    case["connection_revisions"]
        .as_object_mut()
        .unwrap()
        .remove(&fixture.w2_connection.0);
    cases.push(("missing worker revision", case));
    let mut case = base_body.clone();
    case["connection_revisions"][fixture.w1_connection.0.as_str()] =
        json!(fixture.w1_connection.1 + 1);
    cases.push(("stale worker revision", case));

    for (label, case) in cases {
        let (status, payload) = post_json(&client, format!("{base}/api/sessions"), case).await;
        assert!(is_error(status, &payload), "{label}: {status} {payload}");
    }
    assert_eq!(
        fixture.provider.len(),
        0,
        "rejected parallel sessions must make no provider request"
    );
}
