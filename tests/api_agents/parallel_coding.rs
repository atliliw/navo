//! Regression tests for P1-06 parallel coding.
//!
//! The lead plans one approved-file edit per worker, workers edit isolated
//! native Git worktrees concurrently, and Navo merges the changes into the
//! single isolated candidate. Clean merges are verified, applied and undone
//! through the existing candidate endpoints. A failed conflict resolution must
//! fail the session without touching the project root.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::Router;
use reqwest::Client;
use serde_json::{json, Value};

use super::{
    create_parallel_connection, get_json, header_text, init_repo, is_error,
    parallel_provider_payload, post_json, spawn_desktop, wait_session, Captured, TestDir, LEAD_KEY,
    LEAD_MODEL, SHIPPING_SOURCE, W1_KEY, W1_MODEL, W2_KEY, W2_MODEL,
};

const CODING_TASK: &str = "PARALLEL_CODING_TASK_beta update fee and cart total";
const CODING_W1_TASK: &str = "Update the shipping fee boundary";
const CODING_W2_TASK: &str = "Update the cart total helper";
const CODING_CART_SOURCE: &str = "exports.total = n => n;\n";
const CODING_CART_FIXED: &str = "exports.total = n => n * 1;\n";
const CODING_SHIPPING_FIXED: &str = "exports.fee = n => n >= 100 ? 0 : 5;\n";
const CODING_TEST: &str = r#"const test = require('node:test');
const assert = require('node:assert/strict');
const { fee } = require('./shipping.js');
const { total } = require('./cart.js');
test('below threshold', () => assert.equal(fee(99), 5));
test('at threshold', () => assert.equal(fee(100), 0));
test('above threshold', () => assert.equal(fee(101), 0));
test('cart total', () => assert.equal(total(42), 42));
"#;
const CODING_FILE_SECRET: &str = "CODING_FILE_SECRET=do-not-send\n";
const CODING_NOEDIT_MODEL: &str = "qa-parallel-noedit";
const CODING_LEAD_READONLY_MODEL: &str = "qa-parallel-lead-readonly";

/// Exact replacement JSON returned by worker one for its approved file.
const CODING_W1_PATCH: &str = r#"{"summary":"Update fee boundary","edits":[{"path":"shipping.js","before":"n > 100 ? 0 : 5","after":"n >= 100 ? 0 : 5"}]}"#;
/// Exact replacement JSON returned by worker two for the disjoint file case.
const CODING_W2_CART_PATCH: &str = r#"{"summary":"Normalize cart total","edits":[{"path":"cart.js","before":"exports.total = n => n;","after":"exports.total = n => n * 1;"}]}"#;
/// Exact replacement JSON returned by worker two for the conflict case. It is
/// individually valid and passes the tests but changes the same line as W1.
const CODING_W2_SHIPPING_PATCH: &str = r#"{"summary":"Shift fee boundary","edits":[{"path":"shipping.js","before":"n > 100 ? 0 : 5","after":"n > 99 ? 0 : 5"}]}"#;

#[derive(Clone, Copy, PartialEq, Eq)]
enum CodingScenario {
    /// Workers edit different approved files so the three-way merge is clean.
    DisjointFiles,
    /// Workers edit the same line so Git reports a merge conflict that the
    /// lead cannot resolve because its reply is not valid replacement JSON.
    ConflictingSameFile,
}

#[derive(Clone)]
struct CodingProviderState {
    scenario: CodingScenario,
    requests: Arc<Mutex<Vec<Captured>>>,
    /// Both workers must be in flight together for the barrier to pass.
    workers: Arc<tokio::sync::Barrier>,
}

impl CodingProviderState {
    fn new(scenario: CodingScenario) -> Self {
        Self {
            scenario,
            requests: Arc::new(Mutex::new(Vec::new())),
            workers: Arc::new(tokio::sync::Barrier::new(2)),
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

/// Identify a lead conflict-resolution prompt from the actual prompt text.
fn is_conflict_prompt(text: &str) -> bool {
    text.contains("resolving a merge conflict")
        || text.contains("Conflict file:")
        || text.contains("Patch instructions")
}

/// Deterministic mock provider for API-agent parallel coding.
///
/// The lead receives the ordinary parallel planner prompt first, workers
/// receive `api_patch::prompt` text and return exact replacement JSON, and any
/// conflict-resolution lead request also carries `api_patch::prompt` text but
/// gets an intentionally invalid reply.
async fn coding_provider_handler(
    State(state): State<CodingProviderState>,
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
        if is_conflict_prompt(&prompt_text) {
            // Conflict resolution expects exact replacement JSON. An
            // unstructured reply must fail validation and block delivery.
            "CONFLICT_UNRESOLVED".to_string()
        } else if prompt_text.contains("planning a parallel")
            || prompt_text.contains("Workers to assign")
        {
            json!({
                "assignments": [
                    {"agent": "w1", "task": CODING_W1_TASK},
                    {"agent": "w2", "task": CODING_W2_TASK}
                ]
            })
            .to_string()
        } else {
            // Plain-text synthesis over merged worker results.
            "PARALLEL_CODING_SYNTHESIS".to_string()
        }
    } else if model == W1_MODEL || model == W2_MODEL {
        // Workers must overlap; a sequential implementation times out here.
        let reached = tokio::time::timeout(Duration::from_secs(5), state.workers.wait()).await;
        if reached.is_err() {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                "{\"error\":\"parallel coding worker barrier timeout\"}",
            )
                .into_response();
        }
        if model == W1_MODEL {
            CODING_W1_PATCH.to_string()
        } else if state.scenario == CodingScenario::ConflictingSameFile {
            CODING_W2_SHIPPING_PATCH.to_string()
        } else {
            CODING_W2_CART_PATCH.to_string()
        }
    } else {
        "UNKNOWN_CODING_MODEL".to_string()
    };
    let (status, content_type, payload) = parallel_provider_payload(protocol, &text);
    Response::builder()
        .status(status)
        .header("content-type", content_type)
        .body(Body::from(payload))
        .unwrap()
}

async fn spawn_coding_provider(scenario: CodingScenario) -> (String, CodingProviderState) {
    let state = CodingProviderState::new(scenario);
    let router = Router::<CodingProviderState>::new()
        .fallback(coding_provider_handler)
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind coding mock provider");
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (format!("http://127.0.0.1:{port}"), state)
}

fn git_stdout(dir: &Path, args: &[&str]) -> String {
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

struct CodingFixture {
    workspace: TestDir,
    _data: TestDir,
    base: String,
    provider: CodingProviderState,
    lead_connection: (String, u64),
    w1_connection: (String, u64),
    w2_connection: (String, u64),
    api_files: Vec<Value>,
    head: String,
}

impl CodingFixture {
    fn revisions(&self) -> HashMap<String, u64> {
        [
            self.lead_connection.clone(),
            self.w1_connection.clone(),
            self.w2_connection.clone(),
        ]
        .into_iter()
        .collect()
    }

    /// Build a parallel verified-delivery request with approved file digests,
    /// pinned connection revisions and edit permission for every participant.
    fn session_request(&self, task: &str) -> Value {
        json!({
            "task": task,
            "profile_id": "lead",
            "parallel_ids": ["w1", "w2"],
            "peer_review": false,
            "reviewer_id": null,
            "workflow_id": null,
            "delivery": {"suite": "node", "repairs": 0, "check_only": false},
            "isolate": true,
            "api_files": self.api_files.clone(),
            "connection_revisions": self.revisions(),
            "limits": {"max_agent_calls": 20}
        })
    }

    fn digest(&self, path: &str) -> String {
        self.api_files
            .iter()
            .find(|file| file["path"] == path)
            .and_then(|file| file["sha256"].as_str())
            .expect("approved digest")
            .to_owned()
    }
}

/// Wire three API profiles on three protocols with edit permission plus two
/// read-only profiles used by validation checks.
async fn setup_coding_fixture(
    client: &Client,
    label: &str,
    scenario: CodingScenario,
) -> CodingFixture {
    let workspace = TestDir::new(&format!("{label}-ws"));
    let data = TestDir::new(&format!("{label}-data"));
    std::fs::write(workspace.join("shipping.js"), SHIPPING_SOURCE).unwrap();
    std::fs::write(workspace.join("cart.js"), CODING_CART_SOURCE).unwrap();
    std::fs::write(workspace.join("shipping.test.js"), CODING_TEST).unwrap();
    std::fs::write(workspace.join(".env"), CODING_FILE_SECRET).unwrap();
    init_repo(&workspace);
    let head = git_stdout(&workspace, &["rev-parse", "HEAD"]);
    let (provider_url, provider) = spawn_coding_provider(scenario).await;
    let base = spawn_desktop(&workspace, &data).await;
    let gateway = format!("{provider_url}/gw/v1");
    let lead_connection = create_parallel_connection(
        client,
        &base,
        "Coding Lead Conn",
        &gateway,
        "openai_chat",
        "bearer",
        LEAD_KEY,
    )
    .await;
    let w1_connection = create_parallel_connection(
        client,
        &base,
        "Coding Worker One Conn",
        &gateway,
        "openai_responses",
        "bearer",
        W1_KEY,
    )
    .await;
    let w2_connection = create_parallel_connection(
        client,
        &base,
        "Coding Worker Two Conn",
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
        let mut push_profile =
            |id: &str, name: &str, model: &str, connection_id: &str, allow_edits: bool| {
                profiles.push(json!({
                    "id": id,
                    "name": name,
                    "engine": "api",
                    "model": model,
                    "instructions": format!("{id}_ROLE_ONLY"),
                    "enabled": true,
                    "connection_id": connection_id,
                    "allow_edits": allow_edits
                }));
            };
        push_profile("lead", "Coding Lead", LEAD_MODEL, &lead_connection.0, true);
        push_profile("w1", "Worker One", W1_MODEL, &w1_connection.0, true);
        push_profile("w2", "Worker Two", W2_MODEL, &w2_connection.0, true);
        push_profile(
            "w_noedit",
            "Worker Read Only",
            CODING_NOEDIT_MODEL,
            &w1_connection.0,
            false,
        );
        push_profile(
            "lead_ro",
            "Lead Read Only",
            CODING_LEAD_READONLY_MODEL,
            &lead_connection.0,
            false,
        );
    }
    let (status, saved) = post_json(client, format!("{base}/api/registry"), registry).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let (status, approved) = post_json(
        client,
        format!("{base}/api/api-files"),
        json!({
            "project": workspace.display().to_string(),
            "paths": ["shipping.js", "cart.js"]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{approved}");
    let api_files: Vec<Value> = approved["files"]
        .as_array()
        .expect("approved files")
        .iter()
        .map(|file| json!({"path": file["path"], "sha256": file["sha256"]}))
        .collect();
    assert_eq!(api_files.len(), 2, "{approved}");
    CodingFixture {
        workspace,
        _data: data,
        base,
        provider,
        lead_connection,
        w1_connection,
        w2_connection,
        api_files,
        head,
    }
}

#[derive(Debug)]
struct CodingStep {
    phase: String,
    agent: String,
    name: String,
    task: String,
    turn: u64,
    states: Vec<String>,
}

/// Validate every `Parallel` event and group events into phase steps.
///
/// A phase step shares phase, agent, task and turn. Each step must end in
/// `completed` or `failed`, pass through `running`, and own a unique turn.
fn coding_steps(events: &[Value], created_at_ms: u64, updated_at_ms: u64) -> Vec<CodingStep> {
    let mut steps: Vec<CodingStep> = Vec::new();
    for event in events.iter().filter(|event| event["type"] == "parallel") {
        assert_eq!(event["type"], "parallel", "{event}");
        let state = event["state"].as_str().expect("parallel state").to_owned();
        assert!(
            ["queued", "running", "completed", "failed"].contains(&state.as_str()),
            "{event}"
        );
        let phase = event["phase"].as_str().expect("parallel phase").to_owned();
        assert!(
            ["plan", "worker", "synthesis", "merge", "conflict"].contains(&phase.as_str()),
            "{event}"
        );
        let agent = event["agent"].as_str().expect("parallel agent").to_owned();
        let name = event["name"].as_str().expect("parallel name").to_owned();
        let task = event["task"].as_str().expect("parallel task").to_owned();
        assert!(!agent.is_empty(), "{event}");
        assert!(!name.is_empty(), "{event}");
        assert!(event["task"].is_string(), "{event}");
        let at_ms = event["at_ms"].as_u64().expect("parallel at_ms");
        assert!(at_ms >= created_at_ms, "{event}");
        assert!(at_ms <= updated_at_ms.saturating_add(1_000), "{event}");
        let turn = event["turn"].as_u64().expect("parallel turn");
        assert!(turn >= 1, "{event}");
        if let Some(step) = steps.iter_mut().find(|step| {
            step.phase == phase && step.agent == agent && step.task == task && step.turn == turn
        }) {
            step.states.push(state);
        } else {
            steps.push(CodingStep {
                phase,
                agent,
                name,
                task,
                turn,
                states: vec![state],
            });
        }
    }
    assert!(!steps.is_empty(), "expected parallel events: {events:?}");
    let mut turns = HashSet::new();
    for step in &steps {
        assert!(
            turns.insert(step.turn),
            "phase step turn {} is not unique: {step:?}",
            step.turn
        );
        assert!(
            matches!(
                step.states.last().map(String::as_str),
                Some("completed") | Some("failed")
            ),
            "phase step did not terminate: {step:?}"
        );
        let mut running = false;
        for (index, state) in step.states.iter().enumerate() {
            match state.as_str() {
                "queued" => assert!(!running, "queued after running: {step:?}"),
                "running" => {
                    assert!(!running, "duplicate running state: {step:?}");
                    assert!(
                        index + 1 < step.states.len(),
                        "running without terminal state: {step:?}"
                    );
                    running = true;
                }
                "completed" | "failed" => assert_eq!(
                    index + 1,
                    step.states.len(),
                    "event after terminal state: {step:?}"
                ),
                other => panic!("unexpected parallel state {other}"),
            }
        }
        assert!(running, "phase step never ran: {step:?}");
    }
    steps
}

/// Merge and conflict tasks must identify at least one worker or file.
fn task_identifies_worker_or_file(task: &str) -> bool {
    let lower = task.to_lowercase();
    [
        "w1",
        "w2",
        "shipping.js",
        "cart.js",
        "worker one",
        "worker two",
    ]
    .iter()
    .any(|token| lower.contains(token))
}

/// Worker event tasks keep the assigned subtask and append its worktree label.
fn assert_worker_task_has_worktree_label(task: &str, subtask: &str) {
    assert!(task.contains(subtask), "worker task lost subtask: {task}");
    assert_ne!(
        task.trim(),
        subtask,
        "worker task must include a worktree label: {task}"
    );
}

#[tokio::test]
async fn parallel_coding_merges_two_worker_edits_in_isolated_worktrees_and_applies_undoes() {
    let client = Client::new();
    let fixture = setup_coding_fixture(&client, "coding-ok", CodingScenario::DisjointFiles).await;
    let (status, created) = post_json(
        &client,
        format!("{}/api/sessions", fixture.base),
        fixture.session_request(CODING_TASK),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["isolate"], true, "{created}");
    let session_id = created["id"].as_str().expect("session id").to_owned();
    let done = wait_session(&client, &fixture.base, &session_id).await;
    assert_eq!(done["status"], "completed", "{done}");

    // Both worker edits belong to the isolated candidate, not the project root.
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join("shipping.js")).unwrap(),
        SHIPPING_SOURCE
    );
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join("cart.js")).unwrap(),
        CODING_CART_SOURCE
    );
    let worktrees = git_stdout(&fixture.workspace, &["worktree", "list", "--porcelain"]);
    let worktree_count = worktrees
        .lines()
        .filter(|line| line.starts_with("worktree "))
        .count();
    assert!(
        worktree_count >= 2,
        "expected a native Git worktree for the candidate: {worktrees}"
    );

    let changes_url = format!("{}/api/sessions/{}/changes", fixture.base, session_id);
    let (status, changes) = get_json(&client, changes_url.clone()).await;
    assert_eq!(status, StatusCode::OK, "{changes}");
    assert_eq!(changes["status"], "review_ready", "{changes}");
    assert_eq!(changes["base_commit"], fixture.head.as_str(), "{changes}");
    let fingerprint = changes["fingerprint"]
        .as_str()
        .expect("candidate fingerprint")
        .to_owned();
    assert!(!fingerprint.is_empty(), "{changes}");
    let diff = changes["diff"].as_str().unwrap_or_default();
    assert!(diff.contains("shipping.js"), "{diff}");
    assert!(diff.contains("cart.js"), "{diff}");
    let files = changes["files"].as_array().expect("changed files");
    assert!(
        files
            .iter()
            .any(|file| file["path"] == "shipping.js" && file["test"] == false),
        "{changes}"
    );
    assert!(
        files
            .iter()
            .any(|file| file["path"] == "cart.js" && file["test"] == false),
        "{changes}"
    );
    assert!(
        changes["blocked_reasons"]
            .as_array()
            .expect("blocked reasons")
            .is_empty(),
        "{changes}"
    );

    let (status, applied) = post_json(
        &client,
        format!("{}/api/sessions/{}/apply", fixture.base, session_id),
        json!({"fingerprint": fingerprint}),
    )
    .await;
    assert!(status.is_success(), "apply failed: {status} {applied}");
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join("shipping.js")).unwrap(),
        CODING_SHIPPING_FIXED
    );
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join("cart.js")).unwrap(),
        CODING_CART_FIXED
    );
    let (_, applied_changes) = get_json(&client, changes_url.clone()).await;
    assert_eq!(applied_changes["status"], "applied", "{applied_changes}");

    let (status, undone) = post_json(
        &client,
        format!("{}/api/sessions/{}/undo", fixture.base, session_id),
        json!({"fingerprint": fingerprint}),
    )
    .await;
    assert!(status.is_success(), "undo failed: {status} {undone}");
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join("shipping.js")).unwrap(),
        SHIPPING_SOURCE
    );
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join("cart.js")).unwrap(),
        CODING_CART_SOURCE
    );
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join(".env")).unwrap(),
        CODING_FILE_SECRET
    );
    let (_, reverted) = get_json(&client, changes_url).await;
    assert_eq!(reverted["status"], "reverted", "{reverted}");

    // Provider calls: planner first, one concurrent worker call each, and no
    // conflict-resolution call for a clean three-way merge.
    let requests = fixture.provider.snapshot();
    let lead_requests: Vec<&Captured> = requests
        .iter()
        .filter(|request| request.body["model"].as_str() == Some(LEAD_MODEL))
        .collect();
    assert!(
        lead_requests
            .iter()
            .all(|request| !is_conflict_prompt(&request.raw)),
        "clean merge must not ask the lead to resolve a conflict: {lead_requests:?}"
    );
    assert!(
        lead_requests.iter().any(|request| {
            request.raw.contains("PARALLEL_CODING_TASK")
                && request.raw.contains("w1")
                && request.raw.contains("w2")
                && request.raw.contains("assignments")
        }),
        "missing ordinary parallel planner request: {lead_requests:?}"
    );
    let worker_one: Vec<&Captured> = requests
        .iter()
        .filter(|request| request.body["model"].as_str() == Some(W1_MODEL))
        .collect();
    assert_eq!(
        worker_one.len(),
        1,
        "worker one must call once: {requests:?}"
    );
    let worker_two: Vec<&Captured> = requests
        .iter()
        .filter(|request| request.body["model"].as_str() == Some(W2_MODEL))
        .collect();
    assert_eq!(
        worker_two.len(),
        1,
        "worker two must call once: {requests:?}"
    );
    for (request, task, digest, content) in [
        (
            worker_one[0],
            CODING_W1_TASK,
            fixture.digest("shipping.js"),
            "n > 100 ? 0 : 5",
        ),
        (
            worker_two[0],
            CODING_W2_TASK,
            fixture.digest("cart.js"),
            "exports.total = n => n;",
        ),
    ] {
        assert!(
            request.raw.contains("Patch instructions"),
            "worker prompt must use the exact replacement format: {}",
            request.raw
        );
        assert!(request.raw.contains("Approved files"), "{}", request.raw);
        assert!(request.raw.contains(task), "{}", request.raw);
        assert!(
            request.raw.contains(&digest),
            "worker prompt must include the approved digest: {}",
            request.raw
        );
        assert!(
            request.raw.contains(content),
            "worker prompt must include the approved file content: {}",
            request.raw
        );
    }
    let sensitive = [LEAD_KEY, W1_KEY, W2_KEY, "CODING_FILE_SECRET"];
    for request in &requests {
        for secret in sensitive {
            assert!(
                !request.raw.contains(secret),
                "request leaked {secret}: {}",
                request.raw
            );
        }
    }

    // Parallel history covers planning, concurrent workers and the merge step.
    let events = done["events"].as_array().expect("session events");
    let created_at_ms = done["created_at_ms"].as_u64().expect("created_at_ms");
    let updated_at_ms = done["updated_at_ms"].as_u64().expect("updated_at_ms");
    let steps = coding_steps(events, created_at_ms, updated_at_ms);
    let plan_steps: Vec<&CodingStep> = steps.iter().filter(|step| step.phase == "plan").collect();
    assert!(!plan_steps.is_empty(), "{steps:?}");
    for step in &plan_steps {
        assert_eq!(step.agent, "lead", "{step:?}");
        assert!(step.task.contains("PARALLEL_CODING_TASK"), "{step:?}");
        assert_eq!(
            step.states.last().map(String::as_str),
            Some("completed"),
            "{step:?}"
        );
    }
    for (worker_id, worker_name, subtask) in [
        ("w1", "Worker One", CODING_W1_TASK),
        ("w2", "Worker Two", CODING_W2_TASK),
    ] {
        let worker_steps: Vec<&CodingStep> = steps
            .iter()
            .filter(|step| step.phase == "worker" && step.agent == worker_id)
            .collect();
        assert_eq!(worker_steps.len(), 1, "{steps:?}");
        let step = worker_steps[0];
        assert_eq!(step.name, worker_name, "{step:?}");
        assert_eq!(
            step.states.last().map(String::as_str),
            Some("completed"),
            "{step:?}"
        );
        assert_worker_task_has_worktree_label(&step.task, subtask);
    }
    let merge_steps: Vec<&CodingStep> = steps.iter().filter(|step| step.phase == "merge").collect();
    assert!(
        !merge_steps.is_empty(),
        "expected merge phase events: {steps:?}"
    );
    for step in &merge_steps {
        assert_eq!(step.agent, "lead", "{step:?}");
        assert!(
            task_identifies_worker_or_file(&step.task),
            "merge task must identify a worker or file: {step:?}"
        );
    }
    assert!(
        merge_steps
            .iter()
            .any(|step| step.states.last().map(String::as_str) == Some("completed")),
        "expected a completed merge step: {steps:?}"
    );
    assert!(
        steps.iter().all(|step| step.phase != "worker"
            || step.states.last().map(String::as_str) == Some("completed")),
        "{steps:?}"
    );
}

#[tokio::test]
async fn parallel_coding_failed_conflict_resolution_leaves_project_root_unchanged() {
    let client = Client::new();
    let fixture = setup_coding_fixture(
        &client,
        "coding-conflict",
        CodingScenario::ConflictingSameFile,
    )
    .await;
    let (status, created) = post_json(
        &client,
        format!("{}/api/sessions", fixture.base),
        fixture.session_request(CODING_TASK),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let session_id = created["id"].as_str().expect("session id").to_owned();
    let done = wait_session(&client, &fixture.base, &session_id).await;
    assert_eq!(done["status"], "failed", "{done}");
    assert!(
        done["output"].is_null(),
        "failed conflict resolution must not fabricate output: {done}"
    );
    let error = done["error"].as_str().unwrap_or_default().to_lowercase();
    assert!(!error.trim().is_empty(), "{done}");
    assert!(
        error.contains("conflict") || error.contains("merge") || error.contains("resolv"),
        "error should describe the failed conflict resolution: {done}"
    );

    // The project root and unapproved files stay byte-for-byte unchanged.
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join("shipping.js")).unwrap(),
        SHIPPING_SOURCE
    );
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join("cart.js")).unwrap(),
        CODING_CART_SOURCE
    );
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join(".env")).unwrap(),
        CODING_FILE_SECRET
    );

    // Both workers ran concurrently and the lead received an api_patch prompt
    // for conflict resolution.
    let requests = fixture.provider.snapshot();
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.body["model"].as_str() == Some(W1_MODEL))
            .count(),
        1,
        "{requests:?}"
    );
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.body["model"].as_str() == Some(W2_MODEL))
            .count(),
        1,
        "{requests:?}"
    );
    let conflict_requests: Vec<&Captured> = requests
        .iter()
        .filter(|request| {
            request.body["model"].as_str() == Some(LEAD_MODEL) && is_conflict_prompt(&request.raw)
        })
        .collect();
    assert!(
        !conflict_requests.is_empty(),
        "conflict resolution must call the lead with the replacement JSON format: {requests:?}"
    );
    assert!(
        conflict_requests
            .iter()
            .any(|request| request.raw.contains("shipping.js")),
        "{conflict_requests:?}"
    );
    assert!(
        conflict_requests.iter().any(|request| {
            request.raw.contains("edits")
                && request.raw.contains("before")
                && request.raw.contains("after")
        }),
        "conflict resolution must request exact replacement JSON: {conflict_requests:?}"
    );

    // Event history reports the failed conflict step and no finished event.
    let events = done["events"].as_array().expect("session events");
    let created_at_ms = done["created_at_ms"].as_u64().expect("created_at_ms");
    let updated_at_ms = done["updated_at_ms"].as_u64().expect("updated_at_ms");
    let steps = coding_steps(events, created_at_ms, updated_at_ms);
    let plan_steps: Vec<&CodingStep> = steps.iter().filter(|step| step.phase == "plan").collect();
    assert!(!plan_steps.is_empty(), "{steps:?}");
    for step in &plan_steps {
        assert_eq!(step.agent, "lead", "{step:?}");
        assert_eq!(
            step.states.last().map(String::as_str),
            Some("completed"),
            "{step:?}"
        );
    }
    for (worker_id, subtask) in [("w1", CODING_W1_TASK), ("w2", CODING_W2_TASK)] {
        let worker_steps: Vec<&CodingStep> = steps
            .iter()
            .filter(|step| step.phase == "worker" && step.agent == worker_id)
            .collect();
        assert_eq!(worker_steps.len(), 1, "{steps:?}");
        assert_eq!(
            worker_steps[0].states.last().map(String::as_str),
            Some("completed"),
            "{steps:?}"
        );
        assert_worker_task_has_worktree_label(&worker_steps[0].task, subtask);
    }
    let conflict_steps: Vec<&CodingStep> = steps
        .iter()
        .filter(|step| step.phase == "conflict")
        .collect();
    assert!(
        !conflict_steps.is_empty(),
        "expected conflict resolution events: {steps:?}"
    );
    for step in &conflict_steps {
        assert_eq!(step.agent, "lead", "{step:?}");
        assert!(
            task_identifies_worker_or_file(&step.task),
            "conflict task must identify a worker or file: {step:?}"
        );
    }
    assert!(
        conflict_steps
            .iter()
            .any(|step| step.states.last().map(String::as_str) == Some("failed")),
        "conflict resolution must be recorded as failed: {steps:?}"
    );
    assert!(
        events.iter().all(|event| event["type"] != "finished"),
        "failed parallel coding must not emit Finished: {done}"
    );
    assert!(
        events.iter().any(|event| event["type"] == "failed"),
        "{done}"
    );

    // A failed candidate cannot be applied and must leave the root unchanged.
    let (status, changes) = get_json(
        &client,
        format!("{}/api/sessions/{}/changes", fixture.base, session_id),
    )
    .await;
    if status == StatusCode::OK {
        assert_ne!(changes["status"], "review_ready", "{changes}");
        assert_ne!(changes["status"], "applied", "{changes}");
        if let Some(fingerprint) = changes["fingerprint"].as_str() {
            if !fingerprint.is_empty() {
                let (apply_status, payload) = post_json(
                    &client,
                    format!("{}/api/sessions/{}/apply", fixture.base, session_id),
                    json!({"fingerprint": fingerprint}),
                )
                .await;
                assert!(
                    apply_status.is_client_error(),
                    "failed conflict candidate must not apply: {apply_status} {payload}"
                );
            }
        }
    }
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join("shipping.js")).unwrap(),
        SHIPPING_SOURCE
    );
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join("cart.js")).unwrap(),
        CODING_CART_SOURCE
    );
}

#[tokio::test]
async fn parallel_coding_validates_delivery_scope_approval_and_edit_permissions() {
    let client = Client::new();
    let fixture =
        setup_coding_fixture(&client, "coding-validation", CodingScenario::DisjointFiles).await;
    let base = fixture.base.clone();
    let base_body = fixture.session_request(CODING_TASK);
    let mut cases: Vec<(&str, Value)> = Vec::new();

    let mut case = base_body.clone();
    case["delivery"]["repairs"] = json!(1);
    cases.push(("repairs not zero", case));
    let mut case = base_body.clone();
    case["delivery"]["check_only"] = json!(true);
    cases.push(("local test check_only delivery", case));
    let mut case = base_body.clone();
    case["isolate"] = json!(false);
    cases.push(("isolation disabled", case));
    let mut case = base_body.clone();
    case["peer_review"] = json!(true);
    cases.push(("peer review requested", case));
    let mut case = base_body.clone();
    case["reviewer_id"] = json!("w2");
    cases.push(("reviewer id present", case));
    let mut case = base_body.clone();
    case["api_files"] = json!([]);
    cases.push(("missing approved files", case));
    let mut case = base_body.clone();
    if let Some(file) = case["api_files"]
        .as_array_mut()
        .and_then(|files| files.first_mut())
    {
        file["sha256"] = json!("0".repeat(64));
    }
    cases.push(("stale approved digest", case));
    let mut case = base_body.clone();
    case["parallel_ids"] = json!(["w1", "w_noedit"]);
    cases.push(("worker cannot edit", case));
    let mut case = base_body.clone();
    case["profile_id"] = json!("lead_ro");
    cases.push(("lead cannot edit", case));
    let mut case = base_body.clone();
    case["connection_revisions"]
        .as_object_mut()
        .expect("connection revisions")
        .remove(&fixture.w2_connection.0);
    cases.push(("missing worker connection revision", case));

    for (label, case) in cases {
        let (status, payload) = post_json(&client, format!("{base}/api/sessions"), case).await;
        assert!(is_error(status, &payload), "{label}: {status} {payload}");
    }
    assert_eq!(
        fixture.provider.len(),
        0,
        "rejected parallel coding sessions must make no provider request"
    );
}

const PROJECT_TASK: &str = "PARALLEL_PROJECT_SCOPE_TASK update fee and cart total and add a label";
const PROJECT_W1_TASK: &str = "Update the shipping fee boundary";
const PROJECT_W2_TASK: &str = "Update the cart total helper and add a label module";
const PROJECT_NEW_PATH: &str = "extra.js";
const PROJECT_NEW_CONTENT: &str = "exports.label = 'created';\n";
/// W1 edits only the file it independently selected to read.
const PROJECT_W1_PATCH: &str = r#"{"summary":"Update fee boundary","edits":[{"path":"shipping.js","before":"n > 100 ? 0 : 5","after":"n >= 100 ? 0 : 5"}],"creates":[]}"#;
/// W2 edits cart.js and creates one new normal source file.
const PROJECT_W2_PATCH: &str = r#"{"summary":"Normalize cart total and add label","edits":[{"path":"cart.js","before":"exports.total = n => n;","after":"exports.total = n => n * 1;"}],"creates":[{"path":"extra.js","content":"exports.label = 'created';\n"}]}"#;

#[derive(Clone)]
struct ProjectCodingProviderState {
    requests: Arc<Mutex<Vec<Captured>>>,
    /// Reused by both workers so selection calls overlap and so do patches.
    workers: Arc<tokio::sync::Barrier>,
}

impl ProjectCodingProviderState {
    fn new() -> Self {
        Self {
            requests: Arc::new(Mutex::new(Vec::new())),
            workers: Arc::new(tokio::sync::Barrier::new(2)),
        }
    }

    fn snapshot(&self) -> Vec<Captured> {
        self.requests
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }
}

/// Deterministic mock provider for project-scope parallel coding.
///
/// The lead chooses reads, plans, and synthesizes; both workers independently
/// choose different files to read, rendezvous concurrently, and then return
/// structured edits and creates.
async fn project_coding_provider_handler(
    State(state): State<ProjectCodingProviderState>,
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
    let is_select = prompt_text.contains("selecting project files");
    let is_plan = prompt_text.contains("Workers to assign")
        || prompt_text.contains("planning a project-scope");
    let text = if model == LEAD_MODEL {
        if is_select {
            json!({"read": ["shipping.js", "cart.js"]}).to_string()
        } else if is_plan {
            json!({
                "assignments": [
                    {"agent": "w1", "task": PROJECT_W1_TASK},
                    {"agent": "w2", "task": PROJECT_W2_TASK}
                ]
            })
            .to_string()
        } else if prompt_text.contains("resolving a merge conflict") {
            "PROJECT_CONFLICT_UNRESOLVED".to_string()
        } else {
            // Project-scope integration review expects structured JSON with
            // an empty edits list so the reviewed candidate stays unchanged.
            json!({"summary": "PROJECT_SCOPE_SYNTHESIS", "edits": []}).to_string()
        }
    } else if model == W1_MODEL || model == W2_MODEL {
        // Both workers must overlap for selection and again for editing.
        let reached = tokio::time::timeout(Duration::from_secs(10), state.workers.wait()).await;
        if reached.is_err() {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                "{\"error\":\"project coding worker barrier timeout\"}",
            )
                .into_response();
        }
        if is_select {
            if model == W1_MODEL {
                json!({"read": ["shipping.js"]}).to_string()
            } else {
                json!({"read": ["cart.js"]}).to_string()
            }
        } else if model == W1_MODEL {
            PROJECT_W1_PATCH.to_string()
        } else {
            PROJECT_W2_PATCH.to_string()
        }
    } else {
        "UNKNOWN_PROJECT_CODING_MODEL".to_string()
    };
    let (status, content_type, payload) = parallel_provider_payload(protocol, &text);
    Response::builder()
        .status(status)
        .header("content-type", content_type)
        .body(Body::from(payload))
        .unwrap()
}

async fn spawn_project_coding_provider() -> (String, ProjectCodingProviderState) {
    let state = ProjectCodingProviderState::new();
    let router = Router::<ProjectCodingProviderState>::new()
        .fallback(project_coding_provider_handler)
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind project coding mock provider");
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (format!("http://127.0.0.1:{port}"), state)
}

struct ProjectCodingFixture {
    workspace: TestDir,
    _data: TestDir,
    base: String,
    provider: ProjectCodingProviderState,
    lead_connection: (String, u64),
    w1_connection: (String, u64),
    w2_connection: (String, u64),
    head: String,
}

impl ProjectCodingFixture {
    fn revisions(&self) -> HashMap<String, u64> {
        [
            self.lead_connection.clone(),
            self.w1_connection.clone(),
            self.w2_connection.clone(),
        ]
        .into_iter()
        .collect()
    }

    /// Project-scope parallel coding request without digest-pinned api_files.
    fn session_request(&self, task: &str) -> Value {
        json!({
            "task": task,
            "profile_id": "lead",
            "parallel_ids": ["w1", "w2"],
            "peer_review": false,
            "reviewer_id": null,
            "workflow_id": null,
            "delivery": {"suite": "node", "repairs": 0, "check_only": false},
            "isolate": true,
            "project_scope": true,
            "connection_revisions": self.revisions(),
            "limits": {"max_agent_calls": 20}
        })
    }
}

/// Wire the same three API profiles as the manual fixture without approving
/// files up front; project scope discovers the filtered manifest itself.
async fn setup_project_coding_fixture(client: &Client, label: &str) -> ProjectCodingFixture {
    let workspace = TestDir::new(&format!("{label}-ws"));
    let data = TestDir::new(&format!("{label}-data"));
    std::fs::write(workspace.join("shipping.js"), SHIPPING_SOURCE).unwrap();
    std::fs::write(workspace.join("cart.js"), CODING_CART_SOURCE).unwrap();
    std::fs::write(workspace.join("shipping.test.js"), CODING_TEST).unwrap();
    std::fs::write(workspace.join(".env"), CODING_FILE_SECRET).unwrap();
    init_repo(&workspace);
    let head = git_stdout(&workspace, &["rev-parse", "HEAD"]);
    let (provider_url, provider) = spawn_project_coding_provider().await;
    let base = spawn_desktop(&workspace, &data).await;
    let gateway = format!("{provider_url}/gw/v1");
    let lead_connection = create_parallel_connection(
        client,
        &base,
        "Project Lead Conn",
        &gateway,
        "openai_chat",
        "bearer",
        LEAD_KEY,
    )
    .await;
    let w1_connection = create_parallel_connection(
        client,
        &base,
        "Project Worker One Conn",
        &gateway,
        "openai_responses",
        "bearer",
        W1_KEY,
    )
    .await;
    let w2_connection = create_parallel_connection(
        client,
        &base,
        "Project Worker Two Conn",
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
        for (id, name, model, connection, instructions) in [
            (
                "lead",
                "Project Lead",
                LEAD_MODEL,
                &lead_connection.0,
                "lead_ROLE_ONLY",
            ),
            (
                "w1",
                "Project Worker One",
                W1_MODEL,
                &w1_connection.0,
                "w1_ROLE_ONLY",
            ),
            (
                "w2",
                "Project Worker Two",
                W2_MODEL,
                &w2_connection.0,
                "w2_ROLE_ONLY",
            ),
        ] {
            profiles.push(json!({
                "id": id,
                "name": name,
                "engine": "api",
                "model": model,
                "instructions": instructions,
                "enabled": true,
                "connection_id": connection,
                "allow_edits": true
            }));
        }
    }
    let (status, saved) = post_json(client, format!("{base}/api/registry"), registry).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    ProjectCodingFixture {
        workspace,
        _data: data,
        base,
        provider,
        lead_connection,
        w1_connection,
        w2_connection,
        head,
    }
}

#[tokio::test]
async fn parallel_coding_project_scope_discovers_reads_edits_creates_and_applies_undoes() {
    let client = Client::new();
    let fixture = setup_project_coding_fixture(&client, "project-scope").await;
    let (status, created) = post_json(
        &client,
        format!("{}/api/sessions", fixture.base),
        fixture.session_request(PROJECT_TASK),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["isolate"], true, "{created}");
    let session_id = created["id"].as_str().expect("session id").to_owned();
    let done = wait_session(&client, &fixture.base, &session_id).await;
    assert_eq!(done["status"], "completed", "{done}");

    // The project root stays untouched until the user applies the candidate.
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join("shipping.js")).unwrap(),
        SHIPPING_SOURCE
    );
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join("cart.js")).unwrap(),
        CODING_CART_SOURCE
    );
    assert!(
        !fixture.workspace.join(PROJECT_NEW_PATH).exists(),
        "new file must only exist in the candidate before apply"
    );
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join(".env")).unwrap(),
        CODING_FILE_SECRET
    );

    let changes_url = format!("{}/api/sessions/{}/changes", fixture.base, session_id);
    let (status, changes) = get_json(&client, changes_url.clone()).await;
    assert_eq!(status, StatusCode::OK, "{changes}");
    assert_eq!(changes["status"], "review_ready", "{changes}");
    assert_eq!(changes["base_commit"], fixture.head.as_str(), "{changes}");
    let fingerprint = changes["fingerprint"]
        .as_str()
        .expect("candidate fingerprint")
        .to_owned();
    let diff = changes["diff"].as_str().unwrap_or_default();
    assert!(diff.contains("shipping.js"), "{diff}");
    assert!(diff.contains("cart.js"), "{diff}");
    assert!(diff.contains(PROJECT_NEW_PATH), "{diff}");
    let files = changes["files"].as_array().expect("changed files");
    for path in ["shipping.js", "cart.js", PROJECT_NEW_PATH] {
        assert!(
            files.iter().any(|file| file["path"] == path),
            "expected {path} in candidate changes: {changes}"
        );
    }
    assert!(
        changes["blocked_reasons"]
            .as_array()
            .expect("blocked reasons")
            .is_empty(),
        "{changes}"
    );

    let (status, applied) = post_json(
        &client,
        format!("{}/api/sessions/{}/apply", fixture.base, session_id),
        json!({"fingerprint": fingerprint}),
    )
    .await;
    assert!(status.is_success(), "apply failed: {status} {applied}");
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join("shipping.js")).unwrap(),
        CODING_SHIPPING_FIXED
    );
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join("cart.js")).unwrap(),
        CODING_CART_FIXED
    );
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join(PROJECT_NEW_PATH)).unwrap(),
        PROJECT_NEW_CONTENT
    );
    let (_, applied_changes) = get_json(&client, changes_url.clone()).await;
    assert_eq!(applied_changes["status"], "applied", "{applied_changes}");

    let (status, undone) = post_json(
        &client,
        format!("{}/api/sessions/{}/undo", fixture.base, session_id),
        json!({"fingerprint": fingerprint}),
    )
    .await;
    assert!(status.is_success(), "undo failed: {status} {undone}");
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join("shipping.js")).unwrap(),
        SHIPPING_SOURCE
    );
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join("cart.js")).unwrap(),
        CODING_CART_SOURCE
    );
    assert!(
        !fixture.workspace.join(PROJECT_NEW_PATH).exists(),
        "undo must remove the created file"
    );
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join(".env")).unwrap(),
        CODING_FILE_SECRET
    );
    let (_, reverted) = get_json(&client, changes_url).await;
    assert_eq!(reverted["status"], "reverted", "{reverted}");

    // Real discovery calls: the lead chooses reads before planning, and each
    // worker independently chooses its own read set before patching.
    let requests = fixture.provider.snapshot();
    for request in &requests {
        for secret in [LEAD_KEY, W1_KEY, W2_KEY, CODING_FILE_SECRET, ".env"] {
            assert!(
                !request.raw.contains(secret),
                "request leaked {secret}: {}",
                request.raw
            );
        }
    }
    let lead_requests: Vec<&Captured> = requests
        .iter()
        .filter(|request| request.body["model"].as_str() == Some(LEAD_MODEL))
        .collect();
    let lead_select = lead_requests
        .iter()
        .find(|request| request.raw.contains("selecting project files"))
        .expect("lead must independently request project files to read");
    assert!(
        lead_select.raw.contains("shipping.js"),
        "{}",
        lead_select.raw
    );
    assert!(lead_select.raw.contains("cart.js"), "{}", lead_select.raw);
    assert!(
        lead_select.raw.contains("shipping.test.js"),
        "manifest should include tracked test files: {}",
        lead_select.raw
    );
    assert!(
        !lead_select.raw.contains(CODING_FILE_SECRET),
        "manifest must not expose secret contents: {}",
        lead_select.raw
    );
    assert!(
        lead_requests.iter().any(|request| {
            request.raw.contains(PROJECT_TASK) && request.raw.contains("Workers to assign")
        }),
        "lead must plan after its discovery read: {lead_requests:?}"
    );

    // The final lead integration review must see the actual changed and new
    // code produced by both workers so it can verify the merged result.
    let final_lead = lead_requests
        .iter()
        .find(|request| {
            !request.raw.contains("selecting project files")
                && !(request.raw.contains(PROJECT_TASK)
                    && request.raw.contains("Workers to assign"))
        })
        .expect("lead must run an integration review after the workers finish");
    for needle in [
        "shipping.js",
        "cart.js",
        PROJECT_NEW_PATH,
        CODING_SHIPPING_FIXED.trim(),
        CODING_CART_FIXED.trim(),
        PROJECT_NEW_CONTENT.trim(),
    ] {
        assert!(
            final_lead.raw.contains(needle),
            "final lead integration review must include {needle}: {}",
            final_lead.raw
        );
    }

    let worker_requests = |model: &str| -> Vec<&Captured> {
        requests
            .iter()
            .filter(|request| request.body["model"].as_str() == Some(model))
            .collect()
    };
    let w1 = worker_requests(W1_MODEL);
    let w2 = worker_requests(W2_MODEL);
    assert_eq!(w1.len(), 2, "worker one selects then patches: {w1:?}");
    assert_eq!(w2.len(), 2, "worker two selects then patches: {w2:?}");
    let w1_select = w1
        .iter()
        .find(|request| request.raw.contains("selecting project files"))
        .expect("worker one read selection");
    let w2_select = w2
        .iter()
        .find(|request| request.raw.contains("selecting project files"))
        .expect("worker two read selection");
    assert!(w1_select.raw.contains("shipping.js"), "{}", w1_select.raw);
    assert!(w2_select.raw.contains("cart.js"), "{}", w2_select.raw);
    let w1_patch = w1
        .iter()
        .find(|request| !request.raw.contains("selecting project files"))
        .expect("worker one patch");
    let w2_patch = w2
        .iter()
        .find(|request| !request.raw.contains("selecting project files"))
        .expect("worker two patch");
    assert!(
        w1_patch.raw.contains("exports.fee = n => n > 100 ? 0 : 5;"),
        "worker one prompt should include its selected content: {}",
        w1_patch.raw
    );
    assert!(
        !w1_patch.raw.contains("exports.total = n => n;"),
        "worker one must not receive files it did not select: {}",
        w1_patch.raw
    );
    assert!(
        w2_patch.raw.contains("exports.total = n => n;"),
        "worker two prompt should include its selected content: {}",
        w2_patch.raw
    );
    assert!(
        w2_patch.raw.contains("creates"),
        "worker prompt must allow safe new files: {}",
        w2_patch.raw
    );
    for request in requests.iter() {
        assert!(
            !request.raw.contains(".env"),
            ".env path must stay out of prompts: {}",
            request.raw
        );
        assert!(
            !request.raw.contains("CODING_FILE_SECRET"),
            "secret content must stay out of prompts: {}",
            request.raw
        );
    }
}
