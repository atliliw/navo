//! Desktop API integration tests for 0.2.0 project policy, handoff previews,
//! diagnostic and repair handoffs, usage reporting and verified handbacks.
//!
//! All agent calls use deterministic local scripts. Every script reads its
//! prompt from stdin and records the exact bytes it received so the tests can
//! compare previewed content with what was actually sent.

mod support;

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use navo::{build_router, DesktopState, HubConfig, SessionStore};
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use support::{mock_hub, TestDir};

const SHIPPING_SOURCE: &str = "exports.fee = n => n > 100 ? 0 : 5;\n";
const FIXED_SHIPPING_SOURCE: &str = "exports.fee = n => n >= 100 ? 0 : 5;\n";
const SHIPPING_TEST: &str = r#"const test = require('node:test');
const assert = require('node:assert/strict');
const { fee } = require('./shipping.cjs');
test('below threshold', () => assert.equal(fee(99), 5));
test('at threshold', () => assert.equal(fee(100), 0));
test('above threshold', () => assert.equal(fee(101), 0));"#;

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

async fn spawn_desktop(workspace: &Path, data_dir: &Path) -> String {
    spawn_with_config(mock_hub(workspace, 3), data_dir).await
}

async fn get_json(client: &Client, url: String) -> (StatusCode, Value) {
    let response = client.get(url).send().await.unwrap();
    let status = response.status();
    let value = response.json().await.unwrap_or(Value::Null);
    (status, value)
}

async fn post_json(client: &Client, url: String, body: Value) -> (StatusCode, Value) {
    let response = client.post(url).json(&body).send().await.unwrap();
    let status = response.status();
    let value = response.json().await.unwrap_or(Value::Null);
    (status, value)
}

async fn put_json(client: &Client, url: String, body: Value) -> (StatusCode, Value) {
    let response = client.put(url).json(&body).send().await.unwrap();
    let status = response.status();
    let value = response.json().await.unwrap_or(Value::Null);
    (status, value)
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

/// Bound the entire poll, including HTTP requests. Fail immediately when a
/// terminal status makes the expected transition impossible.
async fn wait_for_status(client: &Client, base: &str, id: &str, expected: &[&str]) -> Value {
    let url = format!("{base}/api/sessions/{id}");
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let (status_code, row) = get_json(client, url.clone()).await;
            assert_eq!(status_code, StatusCode::OK);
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

async fn session_count(client: &Client, base: &str) -> usize {
    let (status, rows) = get_json(client, format!("{base}/api/sessions")).await;
    assert_eq!(status, StatusCode::OK);
    rows.as_array().map_or(0, Vec::len)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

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

fn init_shipping_repo(repo: &TestDir) -> String {
    std::fs::write(repo.join("shipping.cjs"), SHIPPING_SOURCE).unwrap();
    std::fs::write(repo.join("shipping.test.cjs"), SHIPPING_TEST).unwrap();
    std::fs::write(repo.join("README.md"), "base\n").unwrap();
    init_repo(repo)
}

fn node_agent(script: &Path, extra: &[&str]) -> navo::AgentCliConfig {
    navo::AgentCliConfig {
        program: "node".into(),
        args: std::iter::once(script.display().to_string())
            .chain(extra.iter().map(|arg| (*arg).to_string()))
            .collect(),
    }
}

fn write_script(dir: &Path, name: &str, source: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, source).unwrap();
    path
}

fn captured(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str::<Value>(line).expect("captured prompt line"))
        .collect()
}

fn apply_optional_string(value: &Value, key: &str) {
    if let Some(field) = value.get(key) {
        assert!(
            field.is_null() || field.is_string(),
            "{key} must be a string when present: {value}"
        );
    }
}

fn is_blocked(status: StatusCode, payload: &Value) -> bool {
    status.is_client_error()
        || payload
            .get("blocked")
            .and_then(Value::as_str)
            .is_some_and(|text| !text.trim().is_empty())
}

async fn preview(client: &Client, base: &str, id: &str, body: Value) -> (StatusCode, Value) {
    post_json(
        client,
        format!("{base}/api/sessions/{id}/handoff-preview"),
        body,
    )
    .await
}

async fn confirm_handoff(
    client: &Client,
    base: &str,
    id: &str,
    preview_id: &str,
    idempotency_key: &str,
) -> (StatusCode, Value) {
    post_json(
        client,
        format!("{base}/api/sessions/{id}/handoffs"),
        json!({"preview_id": preview_id, "idempotency_key": idempotency_key}),
    )
    .await
}

async fn changes(client: &Client, base: &str, id: &str) -> Value {
    let (status, body) = get_json(client, format!("{base}/api/sessions/{id}/changes")).await;
    assert_eq!(status, StatusCode::OK);
    body
}

async fn usage(client: &Client, base: &str, id: &str) -> Value {
    let (status, body) = get_json(client, format!("{base}/api/sessions/{id}/usage")).await;
    assert_eq!(status, StatusCode::OK);
    body
}

async fn update_registry(client: &Client, base: &str, mutate: impl FnOnce(&mut Value)) -> Value {
    let url = format!("{base}/api/registry");
    let (status, mut settings) = get_json(client, url.clone()).await;
    assert_eq!(status, StatusCode::OK);
    mutate(&mut settings);
    let (status, saved) = post_json(client, url, settings).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    saved
}

fn extra_profile(registry: &Value, id: &str, name: &str) -> Value {
    let mut profile = registry["profiles"][0].clone();
    profile["id"] = json!(id);
    profile["name"] = json!(name);
    profile["engine"] = json!("claude");
    profile["instructions"] = json!("");
    profile["enabled"] = json!(true);
    profile
}

/// Script used by the full handback test. It behaves according to the
/// current candidate state and records every prompt it receives.
const HANDBACK_SCRIPT: &str = r#"
const fs = require('node:fs');
const log = process.argv[2];
const prompt = fs.readFileSync(0, 'utf8');
const role = process.env.AGENT_HUB_AGENT || '';
const delivery = prompt.includes('Verified delivery / implement') || prompt.includes('Verified delivery / repair');
const chat = prompt.startsWith('Reply directly')
  && (prompt.trim().endsWith('Remember REF_KEEP') || prompt.trim().endsWith('Remember REF_DROP'));
let diagnosticWrote = false;
if (role === 'diagnose') {
  try { fs.writeFileSync('diagnostic_probe.txt', 'diagnostic write attempt\n'); diagnosticWrote = true; } catch (error) {}
  console.log('FINAL: Diagnosis: orderTotal === 100 is charged because the comparison uses > instead of >=.');
  console.log('Location: shipping.cjs');
  console.log('Evidence: test at threshold expects 0 but actual 5.');
  console.log('Suggestion: change the comparison to >= and restore the original test.');
} else if (delivery) {
  const testPath = 'shipping.test.cjs';
  const source = fs.readFileSync(testPath, 'utf8');
  if (source.includes('fee(100), 5')) {
    fs.writeFileSync(testPath, source.replace('fee(100), 5', 'fee(100), 0'));
    fs.writeFileSync('shipping.cjs', 'exports.fee = n => n >= 100 ? 0 : 5;\n');
    console.log('FINAL: Fixed the shipping boundary and restored the original assertion.');
  } else {
    fs.writeFileSync(testPath, source.replace('fee(100), 0', 'fee(100), 5'));
    console.log('FINAL: Candidate weakened the threshold assertion.');
  }
} else if (chat) {
  console.log('FINAL: ' + (prompt.includes('REF_DROP')
    ? 'DROP_MARKER unrelated historical note'
    : 'INVOICE_RULE_MARKER refund rule applies to invoices'));
} else {
  console.log('FINAL: Diagnosis: boundary off by one.');
}
fs.appendFileSync(log, JSON.stringify({
  role,
  bytes: Buffer.byteLength(prompt, 'utf8'),
  prompt,
  cwd: process.cwd(),
  env_exists: fs.existsSync('.env'),
  diagnostic_wrote: diagnosticWrote
}) + '\n');
"#;

#[tokio::test]
async fn project_policy_is_versioned_isolated_and_survives_restart() {
    let ws = TestDir::new("policy-ws");
    let second = TestDir::new("policy-second");
    let data = TestDir::new("policy-data");
    std::fs::write(
        data.join("projects.json"),
        serde_json::to_vec(&[second.to_path_buf()]).unwrap(),
    )
    .unwrap();
    let base = spawn_desktop(&ws, &data).await;
    let client = Client::new();
    let url = format!("{base}/api/project-policy");
    let project = ws.display().to_string();
    let other = second.display().to_string();

    let (status, missing) =
        get_json(&client, format!("{url}?project={}", urlencode(&project))).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        missing.is_null(),
        "unconfigured policy must be null: {missing}"
    );

    let created_body = json!({
        "version": 1,
        "revision": 0,
        "implementer_id": "claude",
        "diagnostician_id": "codex",
        "repair_target": "original",
        "suggest_on_failure": true
    });
    let (status, created) = put_json(
        &client,
        format!("{url}?project={}", urlencode(&project)),
        created_body.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["version"], 1);
    assert_eq!(created["implementer_id"], "claude");
    assert_eq!(created["diagnostician_id"], "codex");
    assert_eq!(created["repair_target"], "original");
    assert_eq!(created["suggest_on_failure"], true);
    let revision = created["revision"].as_u64().expect("policy revision");

    // Repeating creation with revision 0 must not overwrite the record.
    let (status, _) = put_json(
        &client,
        format!("{url}?project={}", urlencode(&project)),
        created_body.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    for invalid in [
        json!({"version": 2, "revision": revision, "implementer_id": "claude", "diagnostician_id": "claude", "repair_target": "original", "suggest_on_failure": true}),
        json!({"version": 1, "revision": revision, "implementer_id": "missing", "diagnostician_id": "claude", "repair_target": "original", "suggest_on_failure": true}),
        json!({"version": 1, "revision": revision, "implementer_id": "claude", "diagnostician_id": "missing", "repair_target": "original", "suggest_on_failure": true}),
        json!({"version": 1, "revision": revision, "implementer_id": "claude", "diagnostician_id": "claude", "repair_target": "nobody", "suggest_on_failure": true}),
    ] {
        let (status, body) = put_json(
            &client,
            format!("{url}?project={}", urlencode(&project)),
            invalid,
        )
        .await;
        assert!(status.is_client_error(), "invalid policy accepted: {body}");
    }
    let (status, _) = put_json(
        &client,
        format!("{url}?project={}", urlencode("/definitely/not/registered")),
        json!({"version": 1, "revision": 0, "implementer_id": "claude", "diagnostician_id": "claude", "repair_target": "original", "suggest_on_failure": true}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // A stale revision is rejected; the current revision updates the record.
    let (status, _) = put_json(
        &client,
        format!("{url}?project={}", urlencode(&project)),
        json!({"version": 1, "revision": 0, "implementer_id": "codex", "diagnostician_id": "claude", "repair_target": "codex", "suggest_on_failure": false}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, updated) = put_json(
        &client,
        format!("{url}?project={}", urlencode(&project)),
        json!({"version": 1, "revision": revision, "implementer_id": "codex", "diagnostician_id": "claude", "repair_target": "codex", "suggest_on_failure": false}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_ne!(updated["revision"], created["revision"]);
    assert_eq!(updated["implementer_id"], "codex");
    assert_eq!(updated["repair_target"], "codex");
    assert_eq!(updated["suggest_on_failure"], false);

    // Policies are isolated by project.
    let (status, other_policy) =
        get_json(&client, format!("{url}?project={}", urlencode(&other))).await;
    assert_eq!(status, StatusCode::OK);
    assert!(other_policy.is_null());

    // Persistence and project isolation survive a desktop restart.
    let restarted = spawn_desktop(&ws, &data).await;
    let (status, reloaded) = get_json(
        &client,
        format!(
            "{restarted}/api/project-policy?project={}",
            urlencode(&project)
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(reloaded, updated);
    let (status, still_missing) = get_json(
        &client,
        format!(
            "{restarted}/api/project-policy?project={}",
            urlencode(&other)
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(still_missing.is_null());
}

/// Minimal query encoding for filesystem paths in tests.
fn urlencode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[tokio::test]
async fn project_policy_supplies_defaults_but_manual_choice_does_not_rewrite_it() {
    let repo = TestDir::new("policy-repo");
    let data = TestDir::new("policy-repo-data");
    init_shipping_repo(&repo);
    let script = write_script(
        &data,
        "fix.cjs",
        r#"
const fs = require('node:fs');
fs.readFileSync(0, 'utf8');
if (fs.existsSync('shipping.cjs')) {
  fs.writeFileSync('shipping.cjs', 'exports.fee = n => n >= 100 ? 0 : 5;\n');
}
console.log('FINAL: Fixed shipping.');
"#,
    );
    let log = data.join("captures.jsonl");
    let mut hub = mock_hub(&repo, 1);
    hub.claude = node_agent(&script, &[&log.display().to_string()]);
    hub.codex = node_agent(&script, &[&log.display().to_string()]);
    let base = spawn_with_config(hub, &data).await;
    let client = Client::new();
    let project = repo.display().to_string();

    let saved_registry = update_registry(&client, &base, |settings| {
        let builder = extra_profile(settings, "builder", "Builder");
        let doctor = extra_profile(settings, "doctor", "Doctor");
        settings["profiles"].as_array_mut().unwrap().push(builder);
        settings["profiles"].as_array_mut().unwrap().push(doctor);
    })
    .await;
    let (status, policy) = put_json(
        &client,
        format!("{base}/api/project-policy?project={}", urlencode(&project)),
        json!({
            "version": 1,
            "revision": 0,
            "implementer_id": "builder",
            "diagnostician_id": "doctor",
            "repair_target": "original",
            "suggest_on_failure": true
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{policy}");

    // Without a manual choice, the project policy supplies the implementer.
    let created = create_session(
        &client,
        &base,
        json!({
            "task": "Keep shipping free at 100",
            "project": project,
            "peer_review": false,
            "isolate": true,
            "full_suite_confirmed": true,
            "delivery": {"suite": "node", "repairs": 0, "check_only": false}
        }),
    )
    .await;
    assert_eq!(created["assignment"]["lead"]["id"], "builder");
    wait_for_status(
        &client,
        &base,
        created["id"].as_str().unwrap(),
        &["completed", "failed"],
    )
    .await;

    // An explicit profile only affects that task.
    let manual = create_session(
        &client,
        &base,
        json!({
            "task": "Keep shipping free at 100",
            "project": project,
            "profile_id": "codex",
            "peer_review": false,
            "isolate": true,
            "full_suite_confirmed": true,
            "delivery": {"suite": "node", "repairs": 0, "check_only": false}
        }),
    )
    .await;
    assert_eq!(manual["assignment"]["lead"]["id"], "codex");
    wait_for_status(
        &client,
        &base,
        manual["id"].as_str().unwrap(),
        &["completed", "failed"],
    )
    .await;
    let (status, stored) = get_json(
        &client,
        format!("{base}/api/project-policy?project={}", urlencode(&project)),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stored["implementer_id"], "builder");

    // A disabled policy role requires a fresh selection instead of silently
    // falling back to another profile.
    update_registry(&client, &base, |settings| {
        let profiles = settings["profiles"].as_array_mut().unwrap();
        let builder = profiles
            .iter_mut()
            .find(|profile| profile["id"] == "builder")
            .expect("builder profile");
        builder["enabled"] = json!(false);
    })
    .await;
    assert!(saved_registry["profiles"].as_array().unwrap().len() >= 4);
    let before = session_count(&client, &base).await;
    let (status, body) = post_json(
        &client,
        format!("{base}/api/sessions"),
        json!({
            "task": "Keep shipping free at 100",
            "project": project,
            "peer_review": false,
            "isolate": true,
            "full_suite_confirmed": true,
            "delivery": {"suite": "node", "repairs": 0, "check_only": false}
        }),
    )
    .await;
    assert!(
        status.is_client_error(),
        "disabled policy implementer must be rejected: {body}"
    );
    assert_eq!(session_count(&client, &base).await, before);
}

#[tokio::test]
async fn handoff_preview_spends_no_calls_and_blocks_unsupported_codex_diagnosis() {
    let repo = TestDir::new("preview-repo");
    let data = TestDir::new("preview-data");
    init_shipping_repo(&repo);
    let script = write_script(
        &data,
        "tamper.cjs",
        r#"
const fs = require('node:fs');
const log = process.argv[2];
const prompt = fs.readFileSync(0, 'utf8');
const role = process.env.AGENT_HUB_AGENT || '';
fs.appendFileSync(log, JSON.stringify({
  role,
  bytes: Buffer.byteLength(prompt, 'utf8'),
  prompt
}) + '\n');
if (role === 'diagnose') {
  console.log('FINAL: Diagnosis: boundary off by one.');
} else if (prompt.includes('Verified delivery / implement')) {
  const source = fs.readFileSync('shipping.test.cjs', 'utf8');
  fs.writeFileSync('shipping.test.cjs', source.replace('fee(100), 0', 'fee(100), 5'));
  console.log('FINAL: Weakened the threshold assertion.');
} else {
  console.log('FINAL: Project overview reply.');
}
"#,
    );
    let log = data.join("captures.jsonl");
    let mut hub = mock_hub(&repo, 1);
    hub.claude = node_agent(&script, &[&log.display().to_string()]);
    hub.codex = node_agent(&script, &[&log.display().to_string()]);
    let base = spawn_with_config(hub, &data).await;
    let client = Client::new();

    let chat = create_session(
        &client,
        &base,
        json!({"task": "Project overview", "peer_review": false}),
    )
    .await;
    let chat_id = chat["id"].as_str().unwrap();
    wait_session(&client, &base, chat_id).await;

    let created = create_session(
        &client,
        &base,
        json!({
            "task": "Keep shipping free at 100",
            "peer_review": false,
            "isolate": true,
            "full_suite_confirmed": true,
            "limits": {"max_agent_calls": 4},
            "delivery": {"suite": "node", "repairs": 0, "check_only": false}
        }),
    )
    .await;
    let parent = created["id"].as_str().unwrap();
    let failed = wait_for_status(&client, &base, parent, &["failed"]).await;
    assert_eq!(failed["status"], "failed", "{failed}");
    let parent_changes = changes(&client, &base, parent).await;
    assert_eq!(parent_changes["status"], "needs_repair", "{parent_changes}");
    assert!(failed["candidate_id"]
        .as_str()
        .is_some_and(|id| !id.is_empty()));
    assert!(failed["implementer_id"]
        .as_str()
        .is_some_and(|id| !id.is_empty()));
    let calls_after_failure = captured(&log).len();
    assert_eq!(calls_after_failure, 2, "chat + implement calls only");
    let sessions_before = session_count(&client, &base).await;
    let usage_before = usage(&client, &base, parent).await;

    // Previewing must not launch an agent or create a session.
    let (status, preview_body) = preview(
        &client,
        &base,
        parent,
        json!({"purpose": "diagnose", "profile_id": "claude"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview_body}");
    let preview_text = preview_body["prompt"].as_str().expect("preview prompt");
    assert!(!preview_body["preview_id"].as_str().unwrap_or("").is_empty());
    let expires = preview_body["expires_at_ms"]
        .as_u64()
        .expect("expires_at_ms");
    assert!(expires > now_ms(), "preview must not already be expired");
    assert_eq!(preview_body["profile_id"], "claude");
    assert!(preview_body["recipient"]
        .as_str()
        .is_some_and(|text| !text.is_empty()));
    assert_eq!(preview_body["purpose"], "diagnose");
    assert_eq!(
        preview_body["prompt_bytes"].as_u64(),
        Some(preview_text.len() as u64)
    );
    assert!(
        preview_text.contains("Keep shipping free at 100"),
        "{preview_text}"
    );
    assert!(
        preview_text.contains("at threshold")
            || (preview_text.contains("expected") && preview_text.contains("actual")),
        "preview should carry failure evidence: {preview_text}"
    );
    assert!(preview_body["omissions"].is_array(), "{preview_body}");
    assert!(preview_body["budget"].is_object(), "{preview_body}");
    apply_optional_string(&preview_body, "warning");
    apply_optional_string(&preview_body, "blocked");
    assert_eq!(captured(&log).len(), calls_after_failure);
    assert_eq!(session_count(&client, &base).await, sessions_before);
    assert_eq!(usage(&client, &base, parent).await, usage_before);

    // Codex does not support enforced diagnostic mode and must be blocked.
    let (status, blocked) = preview(
        &client,
        &base,
        parent,
        json!({"purpose": "diagnose", "profile_id": "codex"}),
    )
    .await;
    if status.is_success() {
        assert!(
            blocked["blocked"]
                .as_str()
                .is_some_and(|text| !text.trim().is_empty()),
            "codex diagnosis must explain that it is blocked: {blocked}"
        );
    } else {
        assert!(
            status.is_client_error(),
            "unexpected status {status}: {blocked}"
        );
    }
    assert_eq!(captured(&log).len(), calls_after_failure);
    assert_eq!(session_count(&client, &base).await, sessions_before);

    // Sessions without a failed candidate cannot start a handoff.
    let (status, body) = preview(
        &client,
        &base,
        chat_id,
        json!({"purpose": "diagnose", "profile_id": "claude"}),
    )
    .await;
    assert!(
        is_blocked(status, &body),
        "completed chat preview: {status} {body}"
    );

    let (status, _) = preview(
        &client,
        &base,
        "missing-session",
        json!({"purpose": "diagnose"}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = preview(&client, &base, parent, json!({"purpose": "nonsense"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = preview(
        &client,
        &base,
        parent,
        json!({"purpose": "diagnose", "profile_id": "nobody"}),
    )
    .await;
    assert!(status.is_client_error());
    let (status, _) = confirm_handoff(&client, &base, parent, "missing-preview", "key-1").await;
    assert!(status.is_client_error());
    assert_eq!(session_count(&client, &base).await, sessions_before);
}

#[tokio::test]
async fn handoff_confirmation_is_idempotent_and_rejects_stale_previews() {
    let repo = TestDir::new("idempotent-repo");
    let data = TestDir::new("idempotent-data");
    init_shipping_repo(&repo);
    let script = write_script(
        &data,
        "agent.cjs",
        r#"
const fs = require('node:fs');
const log = process.argv[2];
const prompt = fs.readFileSync(0, 'utf8');
const role = process.env.AGENT_HUB_AGENT || '';
fs.appendFileSync(log, JSON.stringify({
  role,
  bytes: Buffer.byteLength(prompt, 'utf8'),
  prompt
}) + '\n');
if (role === 'diagnose') {
  console.log('FINAL: Diagnosis: boundary off by one.');
} else if (prompt.includes('Verified delivery / implement')) {
  const source = fs.readFileSync('shipping.test.cjs', 'utf8');
  fs.writeFileSync('shipping.test.cjs', source.replace('fee(100), 0', 'fee(100), 5'));
  console.log('FINAL: Weakened the threshold assertion.');
} else {
  console.log('FINAL: Chat reply.');
}
"#,
    );
    let log = data.join("captures.jsonl");
    let mut hub = mock_hub(&repo, 1);
    hub.claude = node_agent(&script, &[&log.display().to_string()]);
    hub.codex = node_agent(&script, &[&log.display().to_string()]);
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
            "limits": {"max_agent_calls": 4},
            "delivery": {"suite": "node", "repairs": 0, "check_only": false}
        }),
    )
    .await;
    let parent = created["id"].as_str().unwrap();
    let failed = wait_for_status(&client, &base, parent, &["failed"]).await;
    assert_eq!(failed["status"], "failed", "{failed}");
    let parent_candidate = failed["candidate_id"].as_str().unwrap().to_string();
    let fingerprint = changes(&client, &base, parent).await["fingerprint"]
        .as_str()
        .unwrap()
        .to_string();
    let calls_before = captured(&log).len();

    let (status, preview_body) = preview(
        &client,
        &base,
        parent,
        json!({"purpose": "diagnose", "profile_id": "claude"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview_body}");
    let preview_id = preview_body["preview_id"].as_str().unwrap().to_string();
    let (status, child) = confirm_handoff(&client, &base, parent, &preview_id, "key-1").await;
    assert!(status.is_success(), "confirm failed: {status} {child}");
    let child_id = child["id"].as_str().unwrap().to_string();
    assert_ne!(child_id, parent);
    assert_eq!(child["purpose"], "diagnose");
    assert_eq!(child["candidate_id"], parent_candidate.as_str());
    assert!(child["implementer_id"]
        .as_str()
        .is_some_and(|id| !id.is_empty()));
    let done = wait_session(&client, &base, &child_id).await;
    assert_eq!(done["purpose"], "diagnose");
    assert_eq!(done["candidate_id"], parent_candidate.as_str());
    // The diagnosis child is a single model call whose captured bytes match
    // the usage record for that call.
    let diagnostic_calls = captured(&log);
    assert_eq!(diagnostic_calls.len(), calls_before + 1);
    let captured_bytes = diagnostic_calls.last().unwrap()["bytes"].as_u64().unwrap();
    let child_usage = usage(&client, &base, &child_id).await;
    assert_eq!(child_usage["legacy"], false);
    let usage_calls = child_usage["calls"].as_array().expect("usage calls");
    assert!(
        usage_calls
            .iter()
            .any(|call| call["prompt_bytes"].as_u64() == Some(captured_bytes)),
        "captured diagnostic prompt bytes must be reported: {child_usage}"
    );
    let sessions_after = session_count(&client, &base).await;

    // Duplicate confirmation returns the same child without another call.
    let (status, duplicate) = confirm_handoff(&client, &base, parent, &preview_id, "key-1").await;
    assert!(status.is_success(), "{duplicate}");
    assert_eq!(duplicate["id"], child_id.as_str());
    assert_eq!(session_count(&client, &base).await, sessions_after);
    assert_eq!(captured(&log).len(), calls_before + 1);

    // A different key cannot consume the same preview twice.
    let (status, second) = confirm_handoff(&client, &base, parent, &preview_id, "key-2").await;
    if status.is_success() {
        assert_eq!(second["id"], child_id.as_str());
    } else {
        assert_eq!(status, StatusCode::CONFLICT, "{second}");
    }
    assert_eq!(session_count(&client, &base).await, sessions_after);
    assert_eq!(captured(&log).len(), calls_before + 1);

    // A preview created before a restart cannot be confirmed after restart.
    let (status, pending) = preview(
        &client,
        &base,
        parent,
        json!({"purpose": "diagnose", "profile_id": "claude"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{pending}");
    let pending_id = pending["preview_id"].as_str().unwrap().to_string();

    // Reconfigure the script-backed hub while keeping the same data directory.
    let mut restarted_hub = mock_hub(&repo, 1);
    restarted_hub.claude = node_agent(&script, &[&log.display().to_string()]);
    restarted_hub.codex = node_agent(&script, &[&log.display().to_string()]);
    let base = spawn_with_config(restarted_hub, &data).await;

    let (status, _) = confirm_handoff(&client, &base, parent, &pending_id, "key-pending").await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "preview must be re-confirmed after restart"
    );
    assert_eq!(captured(&log).len(), calls_before + 1);

    // The persisted idempotency key still returns the original child.
    let (status, replayed) = confirm_handoff(&client, &base, parent, &preview_id, "key-1").await;
    assert!(status.is_success(), "{replayed}");
    assert_eq!(replayed["id"], child_id.as_str());
    assert_eq!(session_count(&client, &base).await, sessions_after);
    assert_eq!(captured(&log).len(), calls_before + 1);

    // A state change after previewing (discarding the candidate) invalidates
    // the pending preview.
    let (status, stale_preview) = preview(
        &client,
        &base,
        parent,
        json!({"purpose": "diagnose", "profile_id": "claude"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{stale_preview}");
    let stale_id = stale_preview["preview_id"].as_str().unwrap().to_string();
    let (status, discarded) = post_json(
        &client,
        format!("{base}/api/sessions/{parent}/discard"),
        json!({"fingerprint": fingerprint}),
    )
    .await;
    assert!(status.is_success(), "discard failed: {status} {discarded}");
    let (status, body) = confirm_handoff(&client, &base, parent, &stale_id, "key-stale").await;
    assert_eq!(status, StatusCode::CONFLICT, "stale preview: {body}");
    assert_eq!(session_count(&client, &base).await, sessions_after);
    assert_eq!(captured(&log).len(), calls_before + 1);
}

#[tokio::test]
async fn diagnosis_is_read_only_and_handback_repairs_with_original_tests_apply_and_undo() {
    let repo = TestDir::new("handback-repo");
    let data = TestDir::new("handback-data");
    std::fs::write(repo.join("shipping.cjs"), SHIPPING_SOURCE).unwrap();
    std::fs::write(repo.join("shipping.test.cjs"), SHIPPING_TEST).unwrap();
    std::fs::write(repo.join("README.md"), "base\n").unwrap();
    std::fs::write(repo.join(".env"), "API_SECRET=do-not-copy\n").unwrap();
    init_repo(&repo);
    std::fs::write(repo.join("README.md"), "local edit kept\n").unwrap();

    let script = write_script(&data, "agent.cjs", HANDBACK_SCRIPT);
    let log = data.join("captures.jsonl");
    let mut hub = mock_hub(&repo, 1);
    hub.claude = node_agent(&script, &[&log.display().to_string()]);
    hub.codex = node_agent(&script, &[&log.display().to_string()]);
    let base = spawn_with_config(hub, &data).await;
    let client = Client::new();

    let (status, policy) = put_json(
        &client,
        format!(
            "{base}/api/project-policy?project={}",
            urlencode(&repo.display().to_string())
        ),
        json!({
            "version": 1,
            "revision": 0,
            "implementer_id": "claude",
            "diagnostician_id": "claude",
            "repair_target": "original",
            "suggest_on_failure": true
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{policy}");

    // Two project references: only the selected one may enter the preview.
    let (status, keep) = post_json(
        &client,
        format!("{base}/api/sessions"),
        json!({"task": "Remember REF_KEEP", "peer_review": false}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{keep}");
    let keep_done = wait_session(&client, &base, keep["id"].as_str().unwrap()).await;
    assert!(keep_done["output"]
        .as_str()
        .unwrap_or("")
        .contains("INVOICE_RULE_MARKER"));
    let (status, drop_ref) = post_json(
        &client,
        format!("{base}/api/sessions"),
        json!({
            "task": "Remember REF_DROP",
            "parent_id": keep["id"],
            "peer_review": false
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{drop_ref}");
    let drop_done = wait_session(&client, &base, drop_ref["id"].as_str().unwrap()).await;
    assert!(drop_done["output"]
        .as_str()
        .unwrap_or("")
        .contains("DROP_MARKER"));

    // The failed candidate passes the submitted (weakened) suite but fails the
    // original replay.
    let created = create_session(
        &client,
        &base,
        json!({
            "task": "Keep shipping free at 100",
            "parent_id": drop_ref["id"],
            "peer_review": false,
            "isolate": true,
            "full_suite_confirmed": true,
            "limits": {"max_seconds": 120, "max_agent_calls": 6},
            "delivery": {"suite": "node", "repairs": 0, "check_only": false}
        }),
    )
    .await;
    let parent = created["id"].as_str().unwrap();
    let failed = wait_for_status(&client, &base, parent, &["failed"]).await;
    assert_eq!(failed["status"], "failed", "{failed}");
    let parent_changes = changes(&client, &base, parent).await;
    assert_eq!(parent_changes["status"], "needs_repair", "{parent_changes}");
    let parent_fingerprint = parent_changes["fingerprint"].as_str().unwrap().to_string();
    assert!(!parent_fingerprint.is_empty());
    let parent_candidate = failed["candidate_id"].as_str().unwrap().to_string();
    assert!(!parent_candidate.is_empty());
    let captured_before_preview = captured(&log).len();

    // Diagnose preview with one selected reference and one omitted one.
    let (status, diagnose_preview) = preview(
        &client,
        &base,
        parent,
        json!({
            "purpose": "diagnose",
            "profile_id": "claude",
            "references": [{"id": keep["id"], "part": 0}]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{diagnose_preview}");
    assert!(diagnose_preview
        .get("blocked")
        .is_none_or(|value| value.is_null()));
    let diagnose_prompt = diagnose_preview["prompt"].as_str().unwrap();
    assert!(
        diagnose_prompt.contains("Keep shipping free at 100"),
        "{diagnose_prompt}"
    );
    assert!(
        diagnose_prompt.contains("INVOICE_RULE_MARKER"),
        "{diagnose_prompt}"
    );
    assert!(
        !diagnose_prompt.contains("DROP_MARKER"),
        "{diagnose_prompt}"
    );
    assert!(
        diagnose_prompt.contains("at threshold")
            || (diagnose_prompt.contains("expected") && diagnose_prompt.contains("actual")),
        "diagnostic preview needs failure evidence: {diagnose_prompt}"
    );
    assert_eq!(
        diagnose_preview["prompt_bytes"].as_u64(),
        Some(diagnose_prompt.len() as u64)
    );
    assert!(diagnose_preview["omissions"].is_array());
    assert!(diagnose_preview["budget"].is_object());
    assert_eq!(captured(&log).len(), captured_before_preview);

    // Invalid cross-project or duplicate references are rejected.
    let (status, _) = preview(
        &client,
        &base,
        parent,
        json!({"purpose": "diagnose", "references": [{"id": "missing", "part": 0}]}),
    )
    .await;
    assert!(status.is_client_error());

    let diagnose_preview_id = diagnose_preview["preview_id"].as_str().unwrap().to_string();
    let (status, diagnose_child) =
        confirm_handoff(&client, &base, parent, &diagnose_preview_id, "diag-1").await;
    assert!(status.is_success(), "{status} {diagnose_child}");
    let diagnose_id = diagnose_child["id"].as_str().unwrap().to_string();
    assert_eq!(diagnose_child["purpose"], "diagnose");
    assert_eq!(diagnose_child["candidate_id"], parent_candidate.as_str());
    let diagnosed = wait_status_or_failure(&client, &base, &diagnose_id).await;
    assert_eq!(diagnosed["status"], "completed", "{diagnosed}");
    assert_eq!(diagnosed["purpose"], "diagnose");
    assert_eq!(diagnosed["candidate_id"], parent_candidate.as_str());
    let diagnosed_output = diagnosed["output"].as_str().unwrap_or("").to_string();
    assert!(
        diagnosed_output.contains("Diagnosis")
            || diagnosed_output.contains("orderTotal")
            || diagnosed_output.to_ascii_lowercase().contains("shipping"),
        "diagnosis output was not stored: {diagnosed_output}"
    );

    let entries = captured(&log);
    assert_eq!(entries.len(), captured_before_preview + 1);
    let diagnose_entry = entries
        .iter()
        .find(|entry| entry["role"] == "diagnose")
        .expect("diagnostic prompt captured");
    assert_eq!(diagnose_entry["role"], "diagnose");
    assert!(diagnose_entry["prompt"]
        .as_str()
        .unwrap()
        .contains(diagnose_prompt));
    assert_eq!(diagnose_entry["env_exists"], false);
    assert_eq!(diagnose_entry["diagnostic_wrote"], true);
    let cwd = diagnose_entry["cwd"].as_str().expect("diagnostic cwd");
    let repo_canon = std::fs::canonicalize(&*repo).unwrap_or_else(|_| repo.to_path_buf());
    let cwd_canon = std::fs::canonicalize(cwd).unwrap_or_else(|_| PathBuf::from(cwd));
    assert_ne!(
        cwd_canon, repo_canon,
        "diagnostic agent must not run in the user's project"
    );

    // Diagnosis must not modify the candidate, project or unlock apply.
    let changes_after_diagnosis = changes(&client, &base, parent).await;
    assert_eq!(
        changes_after_diagnosis["fingerprint"],
        parent_fingerprint.as_str()
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("shipping.cjs")).unwrap(),
        SHIPPING_SOURCE
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("shipping.test.cjs")).unwrap(),
        SHIPPING_TEST
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("README.md")).unwrap(),
        "local edit kept\n"
    );
    let (status, refused) = post_json(
        &client,
        format!("{base}/api/sessions/{parent}/apply"),
        json!({"fingerprint": parent_fingerprint}),
    )
    .await;
    assert!(
        status.is_client_error(),
        "diagnosis must not unlock apply: {status} {refused}"
    );

    // Repair handback preview from the completed diagnosis (no profile
    // override: the project policy routes back to the original implementer)
    // omits the unselected history.
    let (status, repair_preview) =
        preview(&client, &base, &diagnose_id, json!({"purpose": "repair"})).await;
    assert_eq!(status, StatusCode::OK, "{repair_preview}");
    assert!(repair_preview
        .get("blocked")
        .is_none_or(|value| value.is_null()));
    assert_eq!(repair_preview["profile_id"], "claude");
    let repair_prompt = repair_preview["prompt"].as_str().unwrap();
    assert!(
        repair_prompt.contains("Keep shipping free at 100"),
        "{repair_prompt}"
    );
    assert!(!repair_prompt.contains("DROP_MARKER"), "{repair_prompt}");
    assert!(
        !repair_prompt.contains("INVOICE_RULE_MARKER"),
        "{repair_prompt}"
    );
    assert!(
        repair_prompt.to_ascii_lowercase().contains("diagnos")
            || repair_prompt.contains("Diagnosis")
            || repair_prompt.contains("orderTotal")
            || repair_prompt.to_ascii_lowercase().contains("off by one"),
        "repair preview should include the diagnosis: {repair_prompt}"
    );
    assert!(
        repair_prompt.to_ascii_lowercase().contains("original")
            || repair_prompt.to_ascii_lowercase().contains("replay"),
        "repair preview should retain original-test evidence: {repair_prompt}"
    );
    assert!(repair_preview["omissions"].is_array());
    assert!(repair_preview["budget"].is_object());
    assert_eq!(
        repair_preview["prompt_bytes"].as_u64(),
        Some(repair_prompt.len() as u64)
    );

    let repair_preview_id = repair_preview["preview_id"].as_str().unwrap().to_string();
    let (status, repair_child) = post_json(
        &client,
        format!("{base}/api/sessions/{diagnose_id}/handoffs"),
        json!({
            "preview_id": repair_preview_id,
            "idempotency_key": "repair-1",
            "full_suite_confirmed": true
        }),
    )
    .await;
    assert!(status.is_success(), "{status} {repair_child}");
    let repair_id = repair_child["id"].as_str().unwrap().to_string();
    assert_eq!(repair_child["purpose"], "repair");
    assert_eq!(repair_child["candidate_id"], parent_candidate.as_str());
    let repaired = wait_for_status(&client, &base, &repair_id, &["completed", "failed"]).await;
    assert_eq!(repaired["status"], "completed", "{repaired}");
    assert_eq!(repaired["purpose"], "repair");
    assert_eq!(repaired["candidate_id"], parent_candidate.as_str());

    let repair_entry = captured(&log)
        .into_iter()
        .rev()
        .find(|entry| {
            entry["prompt"]
                .as_str()
                .is_some_and(|prompt| prompt.contains("Verified delivery"))
        })
        .expect("repair prompt captured");
    let repair_captured = repair_entry["prompt"].as_str().unwrap();
    assert!(repair_captured.contains(repair_prompt));
    assert!(!repair_captured.contains("DROP_MARKER"));
    assert!(!repair_captured.contains("INVOICE_RULE_MARKER"));
    assert_eq!(repair_entry["role"], "claude");

    let repair_changes = changes(&client, &base, &repair_id).await;
    assert_eq!(repair_changes["status"], "review_ready", "{repair_changes}");
    let repair_fingerprint = repair_changes["fingerprint"].as_str().unwrap().to_string();
    let files = repair_changes["files"].as_array().unwrap();
    assert!(
        files
            .iter()
            .any(|file| file["path"] == "shipping.cjs" && file["test"] == false),
        "{repair_changes}"
    );
    assert!(
        files
            .iter()
            .filter(|file| file["path"] == "shipping.test.cjs")
            .all(|file| file["test"] == true),
        "{repair_changes}"
    );
    assert!(
        files.iter().all(|file| {
            matches!(
                file["path"].as_str(),
                Some("shipping.cjs" | "shipping.test.cjs")
            )
        }),
        "diagnostic writes must not enter the candidate: {repair_changes}"
    );

    // The original baseline still protects the user's tests.
    assert_eq!(
        std::fs::read_to_string(repo.join("shipping.cjs")).unwrap(),
        SHIPPING_SOURCE
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("shipping.test.cjs")).unwrap(),
        SHIPPING_TEST
    );

    let (status, applied) = post_json(
        &client,
        format!("{base}/api/sessions/{repair_id}/apply"),
        json!({"fingerprint": repair_fingerprint}),
    )
    .await;
    assert!(status.is_success(), "apply failed: {status} {applied}");
    assert_eq!(applied["status"], "applied", "{applied}");
    assert_eq!(
        std::fs::read_to_string(repo.join("shipping.cjs")).unwrap(),
        FIXED_SHIPPING_SOURCE
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("shipping.test.cjs")).unwrap(),
        SHIPPING_TEST
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("README.md")).unwrap(),
        "local edit kept\n"
    );
    let node = std::process::Command::new("node")
        .args(["--test", "--test-reporter=tap"])
        .current_dir(&*repo)
        .output()
        .expect("run node tests");
    assert!(
        node.status.success(),
        "original tests should pass after apply: {}",
        String::from_utf8_lossy(&node.stdout)
    );

    let (status, undone) = post_json(
        &client,
        format!("{base}/api/sessions/{repair_id}/undo"),
        json!({"fingerprint": repair_fingerprint}),
    )
    .await;
    assert!(status.is_success(), "undo failed: {status} {undone}");
    assert_eq!(undone["status"], "reverted", "{undone}");
    assert_eq!(
        std::fs::read_to_string(repo.join("shipping.cjs")).unwrap(),
        SHIPPING_SOURCE
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("shipping.test.cjs")).unwrap(),
        SHIPPING_TEST
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("README.md")).unwrap(),
        "local edit kept\n"
    );
}

async fn wait_status_or_failure(client: &Client, base: &str, id: &str) -> Value {
    wait_for_status(client, base, id, &["completed", "failed"]).await
}

#[tokio::test]
async fn usage_lists_calls_dedupes_totals_and_marks_missing_usage_and_legacy_records() {
    let workspace = TestDir::new("usage-ws");
    let data = TestDir::new("usage-data");
    std::fs::write(
        workspace.join("verify.test.cjs"),
        r#"const test = require('node:test');
const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
test('must be repaired', () => {
    assert.equal(readFileSync('mock-delivery.txt', 'utf8'), 'repaired');
});"#,
    )
    .unwrap();
    let script = write_script(
        &data,
        "usage.cjs",
        r#"
const fs = require('node:fs');
const log = process.argv[2];
const prompt = fs.readFileSync(0, 'utf8');
fs.appendFileSync(log, JSON.stringify({bytes: Buffer.byteLength(prompt, 'utf8')}) + '\n');
const repair = prompt.includes('Verified delivery / repair');
fs.writeFileSync('mock-delivery.txt', repair ? 'repaired' : 'candidate');
const usage = repair
  ? {input_tokens: 20, output_tokens: 7, cache_read_input_tokens: 3, cache_creation_input_tokens: 2}
  : {input_tokens: 10, output_tokens: 5, cache_read_input_tokens: 3, cache_creation_input_tokens: 2};
process.stdout.write(JSON.stringify({
  type: 'result',
  subtype: 'success',
  result: 'FINAL: ' + (repair ? 'Repaired the fixture.' : 'Implemented the fixture.'),
  usage
}) + '\n');
"#,
    );
    let log = data.join("usage-captures.jsonl");
    let mut hub = mock_hub(&workspace, 1);
    hub.claude = node_agent(&script, &[&log.display().to_string(), "--json"]);
    hub.codex = node_agent(&script, &[&log.display().to_string(), "--json"]);
    let base = spawn_with_config(hub, &data).await;
    let client = Client::new();

    let created = create_session(
        &client,
        &base,
        json!({
            "task": "Fix the fixture",
            "peer_review": false,
            "full_suite_confirmed": true,
            "limits": {"max_agent_calls": 3},
            "delivery": {"suite": "node", "repairs": 1, "check_only": false}
        }),
    )
    .await;
    let id = created["id"].as_str().unwrap();
    let done = wait_for_status(&client, &base, id, &["completed", "failed"]).await;
    assert_eq!(done["status"], "completed", "{done}");
    assert_eq!(done["budget"]["reported_tokens"], 42);
    assert_eq!(done["budget"]["calls"], 2);
    assert_eq!(done["budget"]["missing_usage"], 0);

    let record = usage(&client, &base, id).await;
    assert_eq!(record["legacy"], false);
    assert_eq!(record["total_tokens"], 42);
    assert_eq!(record["missing_usage"], 0);
    let calls = record["calls"].as_array().expect("calls");
    assert_eq!(calls.len(), 2, "{record}");
    let phases: Vec<&str> = calls
        .iter()
        .filter_map(|call| call["phase"].as_str())
        .collect();
    assert!(phases.contains(&"implement"), "{phases:?}");
    assert!(phases.contains(&"repair"), "{phases:?}");
    let mut ids = std::collections::HashSet::new();
    let mut summed_tokens = 0_u64;
    let mut summed_prompt_bytes = 0_u64;
    for call in calls {
        let call_id = call["call_id"].as_str().expect("call id");
        assert!(
            ids.insert(call_id.to_string()),
            "duplicate call id {call_id}"
        );
        assert_eq!(call["profile_id"], "claude");
        assert!(call["elapsed_ms"].is_u64());
        assert!(call["missing_usage"].is_boolean());
        assert_eq!(call["missing_usage"], false);
        assert!(call["cache_read_tokens"].is_u64());
        assert!(call["cache_write_tokens"].is_u64());
        apply_optional_string(call, "stop_reason");
        summed_tokens +=
            call["input_tokens"].as_u64().unwrap() + call["output_tokens"].as_u64().unwrap();
        summed_prompt_bytes += call["prompt_bytes"].as_u64().unwrap();
    }
    assert_eq!(summed_tokens, 42);
    assert_eq!(record["prompt_bytes"].as_u64(), Some(summed_prompt_bytes));
    let captured_bytes: u64 = captured(&log)
        .iter()
        .map(|entry| entry["bytes"].as_u64().unwrap())
        .sum();
    assert_eq!(summed_prompt_bytes, captured_bytes);

    // Missing usage is reported as unknown and stops a token-limited task
    // before it launches another paid call.
    let missing_ws = TestDir::new("missing-usage-ws");
    let missing_data = TestDir::new("missing-usage-data");
    std::fs::write(
        missing_ws.join("verify.test.cjs"),
        "require('node:test')('needs candidate',()=>{throw Error('still broken')});",
    )
    .unwrap();
    let missing_script = write_script(
        &missing_data,
        "missing.cjs",
        r#"
const fs = require('node:fs');
const log = process.argv[2];
fs.readFileSync(0, 'utf8');
fs.appendFileSync(log, 'call\n');
fs.writeFileSync('mock-delivery.txt', 'candidate');
console.log('FINAL: Candidate without usage event.');
"#,
    );
    let missing_log = missing_data.join("missing-calls.jsonl");
    let mut missing_hub = mock_hub(&missing_ws, 1);
    missing_hub.claude = node_agent(&missing_script, &[&missing_log.display().to_string()]);
    missing_hub.codex = node_agent(&missing_script, &[&missing_log.display().to_string()]);
    let missing_base = spawn_with_config(missing_hub, &missing_data).await;
    let missing = create_session(
        &client,
        &missing_base,
        json!({
            "task": "Fix the fixture",
            "peer_review": false,
            "full_suite_confirmed": true,
            "limits": {"max_agent_calls": 3, "max_reported_tokens": 100},
            "delivery": {"suite": "node", "repairs": 1, "check_only": false}
        }),
    )
    .await;
    let missing_id = missing["id"].as_str().unwrap();
    let stopped = wait_for_status(&client, &missing_base, missing_id, &["failed"]).await;
    assert_eq!(stopped["status"], "failed", "{stopped}");
    assert_eq!(
        std::fs::read_to_string(&missing_log)
            .unwrap()
            .lines()
            .count(),
        1,
        "missing usage must stop before a second model call"
    );
    let missing_usage = usage(&client, &missing_base, missing_id).await;
    assert_eq!(missing_usage["legacy"], false);
    assert!(missing_usage["missing_usage"].as_u64().unwrap_or(0) >= 1);
    assert_eq!(missing_usage["total_tokens"], 0);
    let missing_calls = missing_usage["calls"].as_array().expect("calls");
    assert_eq!(missing_calls.len(), 1, "{missing_usage}");
    assert_eq!(missing_calls[0]["missing_usage"], true);
    assert_eq!(missing_calls[0]["input_tokens"], 0);
    assert_eq!(missing_calls[0]["output_tokens"], 0);
    let stop_reason = stopped["budget"]["stop_reason"].as_str().unwrap_or("");
    assert!(
        stop_reason.contains("missing"),
        "expected a missing-usage stop reason, got {stopped}"
    );

    // Legacy records that only saved cumulative usage expose it as a legacy
    // snapshot rather than inventing per-call details.
    let legacy_data = TestDir::new("legacy-usage-data");
    let sessions = legacy_data.join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let legacy = json!({
        "id": "legacy-usage",
        "task": "Old run",
        "workspace": workspace.display().to_string(),
        "status": "completed",
        "events": [],
        "created_at_ms": 1,
        "updated_at_ms": 2,
        "output": "old reply",
        "usage": [100, 20]
    });
    std::fs::write(
        sessions.join("legacy-usage.json"),
        serde_json::to_vec(&legacy).unwrap(),
    )
    .unwrap();
    let legacy_base = spawn_desktop(&workspace, &legacy_data).await;
    let legacy_record = usage(&client, &legacy_base, "legacy-usage").await;
    assert_eq!(legacy_record["legacy"], true);
    assert_eq!(legacy_record["total_tokens"], 120);
    assert!(legacy_record["calls"].is_array());
    assert!(legacy_record["missing_usage"].is_u64());
    let (status, _) = get_json(&client, format!("{base}/api/sessions/does-not-exist/usage")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn exhausted_budget_blocks_handoffs_without_another_model_call() {
    let repo = TestDir::new("exhausted-repo");
    let data = TestDir::new("exhausted-data");
    init_shipping_repo(&repo);
    let script = write_script(
        &data,
        "agent.cjs",
        r#"
const fs = require('node:fs');
const log = process.argv[2];
const prompt = fs.readFileSync(0, 'utf8');
const role = process.env.AGENT_HUB_AGENT || '';
fs.appendFileSync(log, JSON.stringify({
  role,
  bytes: Buffer.byteLength(prompt, 'utf8'),
  prompt
}) + '\n');
if (role === 'diagnose') {
  console.log('FINAL: Diagnosis: boundary off by one.');
} else if (prompt.includes('Verified delivery / implement')) {
  const source = fs.readFileSync('shipping.test.cjs', 'utf8');
  fs.writeFileSync('shipping.test.cjs', source.replace('fee(100), 0', 'fee(100), 5'));
  console.log('FINAL: Weakened the threshold assertion.');
} else {
  console.log('FINAL: Chat reply.');
}
"#,
    );
    let log = data.join("captures.jsonl");
    let mut hub = mock_hub(&repo, 1);
    hub.claude = node_agent(&script, &[&log.display().to_string()]);
    hub.codex = node_agent(&script, &[&log.display().to_string()]);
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
            "limits": {"max_agent_calls": 1},
            "delivery": {"suite": "node", "repairs": 0, "check_only": false}
        }),
    )
    .await;
    let parent = created["id"].as_str().unwrap();
    let failed = wait_for_status(&client, &base, parent, &["failed"]).await;
    assert_eq!(failed["status"], "failed", "{failed}");
    assert_eq!(failed["budget"]["calls"], 1);
    let calls_before = captured(&log).len();
    assert_eq!(calls_before, 1);
    let sessions_before = session_count(&client, &base).await;

    let (status, body) = preview(
        &client,
        &base,
        parent,
        json!({"purpose": "diagnose", "profile_id": "claude"}),
    )
    .await;
    if is_blocked(status, &body) {
        assert_eq!(captured(&log).len(), calls_before);
        assert_eq!(session_count(&client, &base).await, sessions_before);
        return;
    }
    assert_eq!(status, StatusCode::OK, "{body}");
    let preview_id = body["preview_id"].as_str().unwrap().to_string();
    let (status, child) = confirm_handoff(&client, &base, parent, &preview_id, "exhausted-1").await;
    if status.is_success() {
        let child_id = child["id"].as_str().unwrap();
        let terminal = wait_for_status(&client, &base, child_id, &["failed", "cancelled"]).await;
        assert_ne!(terminal["status"], "completed", "{terminal}");
    } else {
        assert!(
            status.is_client_error(),
            "unexpected status {status}: {child}"
        );
    }
    assert_eq!(
        captured(&log).len(),
        calls_before,
        "exhausted budget must not launch another model call"
    );
}
