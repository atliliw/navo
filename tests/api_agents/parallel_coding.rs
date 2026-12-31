//! Regression tests for P1-06 parallel coding.
//!
//! The lead plans one approved-file edit per worker, workers edit isolated
//! native Git worktrees concurrently, and Navo merges the changes into the
//! single isolated candidate. Clean merges are verified, applied and undone
//! through the existing candidate endpoints. A failed conflict resolution must
//! fail the session without touching the project root. Project-scope runs also
//! exercise iterative search and ranged reads recorded as explore phases.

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

#[path = "parallel_coding/plan_review.rs"]
mod plan_review;
#[path = "parallel_coding/verification.rs"]
mod verification;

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
            "full_suite_confirmed": true,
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
            [
                "plan",
                "worker",
                "synthesis",
                "merge",
                "conflict",
                "explore",
                "repair"
            ]
            .contains(&phase.as_str()),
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
    // Non-explore phases own one unique turn per step. Explore progress events
    // are emitted many times during one selection turn, so every explore step
    // for a participant must share that participant's selection turn and must
    // not reuse any other phase turn.
    let mut phase_turns = HashSet::new();
    let mut explore_turns: HashMap<String, u64> = HashMap::new();
    for step in &steps {
        if step.phase == "explore" {
            match explore_turns.get(&step.agent) {
                Some(existing) => assert_eq!(
                    *existing, step.turn,
                    "explore steps for one selection must share a turn: {step:?}"
                ),
                None => {
                    explore_turns.insert(step.agent.clone(), step.turn);
                }
            }
        } else {
            assert!(
                phase_turns.insert(step.turn),
                "phase step turn {} is not unique: {step:?}",
                step.turn
            );
        }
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
        // Explore turns are recorded as completed selection records and may not
        // emit the queued/running transitions owned by long-running phases.
        if step.phase == "explore" {
            assert_eq!(
                step.states.last().map(String::as_str),
                Some("completed"),
                "explore step did not complete: {step:?}"
            );
        } else {
            assert!(running, "phase step never ran: {step:?}");
        }
    }
    for (agent, turn) in &explore_turns {
        assert!(
            !phase_turns.contains(turn),
            "explore turn {turn} for {agent} collides with another phase step: {steps:?}"
        );
    }
    steps
}

/// Explore search tasks start with `search` and carry a non-empty result or
/// query summary without embedding file contents.
fn is_search_explore_task(task: &str) -> bool {
    task.starts_with("search ") && task.trim().len() > "search".len()
}

/// Parse the hit count from a `search <hits>` explore task.
fn search_explore_hits(task: &str) -> Option<usize> {
    task.strip_prefix("search ")?.trim().parse().ok()
}

/// Explore open tasks name each opened path range as `path:start-end`.
fn open_explore_task(task: &str, path: &str, start: usize, end: usize) -> bool {
    task.starts_with("open ") && task.contains(&format!("{path}:{start}-{end}"))
}

/// Explore finish tasks carry the count of finished selected paths.
fn finish_explore_task(task: &str, count: usize) -> bool {
    if !task.starts_with("finish ") {
        return false;
    }
    let count_text = count.to_string();
    task.split_whitespace()
        .skip(1)
        .any(|token| token.trim_matches(|ch: char| !ch.is_ascii_digit()) == count_text)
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
/// Number of generated source files in the project fixture. The lead opens
/// every fixture so project exploration exceeds the manual selection limits.
const PROJECT_FIXTURE_COUNT: usize = 64;
/// Number of single-window open actions the lead issues after its search.
/// These open shipping.js, cart.js and fixtures 1 through 23.
const PROJECT_SINGLE_OPEN_COUNT: usize = 25;
/// Number of generated fixtures opened by those single-window actions.
const PROJECT_SINGLE_FIXTURE_COUNT: usize = PROJECT_SINGLE_OPEN_COUNT - 2;
/// First generated fixture opened by the lead's first batched open action.
const PROJECT_FIRST_BATCH_START: usize = PROJECT_SINGLE_FIXTURE_COUNT + 1;
/// Last generated fixture opened by the lead's first batched open action.
const PROJECT_FIRST_BATCH_END: usize = 44;
/// First generated fixture opened by the lead's second batched open action.
const PROJECT_SECOND_BATCH_START: usize = PROJECT_FIRST_BATCH_END + 1;
/// Explicit large reported-token limit used by retry and recovery regressions.
/// Failed network attempts stay counted as unknown usage under this limit.
const PROJECT_LARGE_REPORTED_TOKENS: u64 = 1_000_000_000;
/// Tokens reported by each successful mock provider response.
const PROJECT_SUCCESS_TOKENS: u64 = 15;

/// Extract the cumulative opened paths listed in a captured lead chat prompt.
///
/// The lead uses the OpenAI chat protocol, so the full exploration prompt is
/// carried in the string message contents. The opened-window summary is a
/// compact bullet list of `- <path>: ...` entries.
fn lead_prompt_opened_paths(request: &Captured) -> Vec<String> {
    let prompt = request.body["messages"]
        .as_array()
        .map(|messages| {
            messages
                .iter()
                .filter_map(|message| message["content"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    let (_, after_header) = prompt
        .split_once("Opened file windows so far")
        .expect("lead selection prompt must include the opened-window summary");
    let (summary, _) = after_header
        .split_once("\nRespond with the next single JSON action object only.")
        .expect("lead selection prompt must include the next-action instruction");
    summary
        .lines()
        .filter_map(|line| {
            let entry = line.strip_prefix("- ")?;
            if entry.contains(" other opened path(s) omitted") {
                return None;
            }
            let (path, _) = entry.split_once(':')?;
            Some(path.to_owned())
        })
        .collect()
}

/// Every path opened by the lead in request order.
fn project_lead_opened_paths() -> Vec<String> {
    let mut paths = vec!["shipping.js".to_owned(), "cart.js".to_owned()];
    paths.extend((1..=PROJECT_FIXTURE_COUNT).map(project_fixture_path));
    paths
}

fn project_fixture_path(index: usize) -> String {
    format!("fixtures/generated_{index:02}.js")
}

fn project_fixture_marker(index: usize) -> String {
    format!("PROJECT_FIXTURE_SOURCE_MARKER_{index:02}")
}

fn project_fixture_content(index: usize) -> String {
    format!(
        "exports.fixture_{index:02} = '{}';\n",
        project_fixture_marker(index)
    )
}

fn open_range(path: &str, start: usize, end: usize) -> Value {
    json!({"path": path, "start": start, "end": end})
}

/// W1 edits only the file it independently selected to read.
const PROJECT_W1_PATCH: &str = r#"{"summary":"Update fee boundary","edits":[{"path":"shipping.js","before":"n > 100 ? 0 : 5","after":"n >= 100 ? 0 : 5"}],"creates":[]}"#;
/// W1's first patch is still wrong so verification must trigger automatic repair.
const PROJECT_W1_WRONG_PATCH: &str = r#"{"summary":"Move fee boundary","edits":[{"path":"shipping.js","before":"n > 100 ? 0 : 5","after":"n > 101 ? 0 : 5"}],"creates":[]}"#;
/// W2 edits cart.js and creates one new normal source file.
const PROJECT_W2_PATCH: &str = r#"{"summary":"Normalize cart total and add label","edits":[{"path":"cart.js","before":"exports.total = n => n;","after":"exports.total = n => n * 1;"}],"creates":[{"path":"extra.js","content":"exports.label = 'created';\n"}]}"#;
/// W2's first patch is wrong in the cross-module scenario.
const PROJECT_W2_WRONG_CART_PATCH: &str = r#"{"summary":"Change cart total and add label","edits":[{"path":"cart.js","before":"exports.total = n => n;","after":"exports.total = n => n + 1;"}],"creates":[{"path":"extra.js","content":"exports.label = 'created';\n"}]}"#;
/// W1 repair patch fixing its own shipping.js change.
const PROJECT_W1_REPAIR_PATCH: &str = r#"{"summary":"Restore fee threshold","edits":[{"path":"shipping.js","before":"n > 101 ? 0 : 5","after":"n >= 100 ? 0 : 5"}]}"#;
/// Lead cross-module repair patch fixing both changed modules.
const PROJECT_LEAD_REPAIR_PATCH: &str = r#"{"summary":"Repair fee and cart modules","edits":[{"path":"shipping.js","before":"n > 101 ? 0 : 5","after":"n >= 100 ? 0 : 5"},{"path":"cart.js","before":"exports.total = n => n + 1;","after":"exports.total = n => n * 1;"}]}"#;
/// Test file whose first failing test spans both changed modules.
const CROSS_MODULE_TEST: &str = r#"const test = require('node:test');
const assert = require('node:assert/strict');
const { fee } = require('./shipping.js');
const { total } = require('./cart.js');
test('cross module totals', () => { assert.equal(fee(100), 0); assert.equal(total(42), 42); });
test('below threshold', () => assert.equal(fee(99), 5));
test('above threshold', () => assert.equal(fee(101), 0));
"#;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProjectRepairMode {
    None,
    UniqueOwner,
    CrossModule,
    InvalidPatch,
}

#[derive(Clone)]
struct ProjectCodingProviderState {
    mode: ProjectRepairMode,
    requests: Arc<Mutex<Vec<Captured>>>,
    /// Reused by both workers so selection calls overlap and so do patches.
    workers: Arc<tokio::sync::Barrier>,
    /// Counts selection-prompt turns per model so each participant advances
    /// through its deterministic search, open, finish sequence.
    selection_turns: Arc<Mutex<HashMap<String, usize>>>,
    /// Remaining simulated transient 503 responses keyed by request kind.
    transient_failures: Arc<Mutex<HashMap<String, usize>>>,
}

impl ProjectCodingProviderState {
    fn new(mode: ProjectRepairMode) -> Self {
        Self {
            mode,
            requests: Arc::new(Mutex::new(Vec::new())),
            workers: Arc::new(tokio::sync::Barrier::new(2)),
            selection_turns: Arc::new(Mutex::new(HashMap::new())),
            transient_failures: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn fail_transient(&self, key: &str, times: usize) {
        self.transient_failures
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(key.to_owned(), times);
    }

    fn take_transient_failure(&self, key: &str) -> bool {
        let mut failures = self
            .transient_failures
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        match failures.get_mut(key) {
            Some(remaining) if *remaining > 0 => {
                *remaining -= 1;
                true
            }
            _ => false,
        }
    }

    fn snapshot(&self) -> Vec<Captured> {
        self.requests
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    fn next_selection_turn(&self, model: &str) -> usize {
        let mut turns = self
            .selection_turns
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let turn = turns.entry(model.to_owned()).or_insert(0);
        *turn += 1;
        *turn
    }
}

/// Iterative explore actions returned by the lead mock.
///
/// The lead searches, opens 25 distinct files one at a time (more than the
/// former 24-round cap), opens the remaining generated fixtures in two
/// distinct batch actions (more than 32 distinct batched files), then finishes
/// with every opened path (more than 32 selected files). Every action differs
/// from all earlier actions so the deterministic run is never considered
/// stalled.
fn project_lead_explore_response(turn: usize) -> String {
    let single_start = 2;
    let batch_start_turn = single_start + PROJECT_SINGLE_OPEN_COUNT;
    let second_batch_turn = batch_start_turn + 1;
    let finish_turn = second_batch_turn + 1;
    if turn == 1 {
        return json!({"search": "exports"}).to_string();
    }
    if turn >= single_start && turn < batch_start_turn {
        let index = turn - single_start;
        let path = match index {
            0 => "shipping.js".to_owned(),
            1 => "cart.js".to_owned(),
            other => project_fixture_path(other - 1),
        };
        return json!({"open": [open_range(&path, 1, 1)]}).to_string();
    }
    if turn == batch_start_turn {
        let ranges: Vec<Value> = (PROJECT_FIRST_BATCH_START..=PROJECT_FIRST_BATCH_END)
            .map(|index| open_range(&project_fixture_path(index), 1, 1))
            .collect();
        return json!({"open": ranges}).to_string();
    }
    if turn == second_batch_turn {
        let ranges: Vec<Value> = (PROJECT_SECOND_BATCH_START..=PROJECT_FIXTURE_COUNT)
            .map(|index| open_range(&project_fixture_path(index), 1, 1))
            .collect();
        return json!({"open": ranges}).to_string();
    }
    debug_assert!(turn == finish_turn);
    json!({"finish": project_lead_opened_paths()}).to_string()
}

/// Iterative explore actions returned by a worker mock.
///
/// Each worker scopes its search with a literal that only exists in its own
/// file, opens only that file, and finishes with its previous read path.
fn project_worker_explore_response(model: &str, turn: usize) -> String {
    let (file, literal) = if model == W1_MODEL {
        ("shipping.js", "exports.fee")
    } else {
        ("cart.js", "exports.total")
    };
    match turn {
        1 => json!({"search": literal}).to_string(),
        2 => json!({"open": [open_range(file, 1, 5)]}).to_string(),
        _ => json!({"finish": [file]}).to_string(),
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
    let is_lead_select = is_select
        && (prompt_text.contains("Project Lead") || prompt_text.contains("lead_ROLE_ONLY"));
    let is_plan = prompt_text.contains("Workers to assign")
        || prompt_text.contains("planning a project-scope");
    // Project-scope synthesis is the lead integration review prompt. Match its
    // actual prompt text so sticky restart delegation still dispatches by role.
    let is_synthesis = prompt_text.contains("performing the final integration review")
        || prompt_text.contains("Integration review rules:");
    let is_repair = prompt_text.contains("repairing a failed project-scope");
    if is_lead_select && state.take_transient_failure("lead_select") {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "{\"error\":\"simulated transient outage\"}",
        )
            .into_response();
    }
    let text = if is_lead_select {
        // Any recovered teammate answering the exact lead prompt advances the
        // same deterministic exploration sequence.
        let turn = state.next_selection_turn(LEAD_MODEL);
        project_lead_explore_response(turn)
    } else if is_repair && model == LEAD_MODEL {
        match state.mode {
            ProjectRepairMode::CrossModule => PROJECT_LEAD_REPAIR_PATCH.to_string(),
            _ => "UNEXPECTED_LEAD_REPAIR".to_string(),
        }
    } else if is_plan && !is_repair {
        // Planning belongs to the lead role. A sticky restart continuation
        // delegates every remaining lead invocation to the recovered teammate,
        // so answer by prompt role before model-based worker dispatch.
        json!({
            "assignments": [
                {"agent": "w1", "task": PROJECT_W1_TASK},
                {"agent": "w2", "task": PROJECT_W2_TASK}
            ]
        })
        .to_string()
    } else if is_synthesis && !is_repair {
        // Project-scope integration review expects structured JSON with an
        // empty edits list so the reviewed candidate stays unchanged. This is
        // also a lead-role call and must not wait on the worker barrier.
        json!({"summary": "PROJECT_SCOPE_SYNTHESIS", "edits": []}).to_string()
    } else if model == LEAD_MODEL {
        if is_select {
            let turn = state.next_selection_turn(model);
            project_lead_explore_response(turn)
        } else if prompt_text.contains("resolving a merge conflict") {
            "PROJECT_CONFLICT_UNRESOLVED".to_string()
        } else {
            // Project-scope integration review expects structured JSON with
            // an empty edits list so the reviewed candidate stays unchanged.
            json!({"summary": "PROJECT_SCOPE_SYNTHESIS", "edits": []}).to_string()
        }
    } else if model == W1_MODEL || model == W2_MODEL {
        if is_repair {
            if model == W1_MODEL && state.mode == ProjectRepairMode::UniqueOwner {
                PROJECT_W1_REPAIR_PATCH.to_string()
            } else if model == W1_MODEL && state.mode == ProjectRepairMode::InvalidPatch {
                "REPAIR_INVALID_PATCH".to_string()
            } else {
                "UNEXPECTED_WORKER_REPAIR".to_string()
            }
        } else {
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
                let turn = state.next_selection_turn(model);
                project_worker_explore_response(model, turn)
            } else if model == W1_MODEL {
                if state.mode == ProjectRepairMode::None {
                    PROJECT_W1_PATCH.to_string()
                } else {
                    PROJECT_W1_WRONG_PATCH.to_string()
                }
            } else if state.mode == ProjectRepairMode::CrossModule {
                PROJECT_W2_WRONG_CART_PATCH.to_string()
            } else {
                PROJECT_W2_PATCH.to_string()
            }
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

async fn spawn_project_coding_provider(
    mode: ProjectRepairMode,
) -> (String, ProjectCodingProviderState) {
    let state = ProjectCodingProviderState::new(mode);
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
    /// The call limit covers the lead's iterative exploration, planning and
    /// review calls plus both workers' selection and patch calls.
    fn session_request(&self, task: &str, max_agent_calls: u32) -> Value {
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
            "full_suite_confirmed": true,
            "connection_revisions": self.revisions(),
            "limits": {"max_agent_calls": max_agent_calls}
        })
    }

    fn session_request_with_repairs(&self, task: &str, max_agent_calls: u32, repairs: u8) -> Value {
        let mut request = self.session_request(task, max_agent_calls);
        request["delivery"]["repairs"] = json!(repairs);
        request
    }
}

/// Wire the same three API profiles as the manual fixture without approving
/// files up front; project scope discovers the filtered manifest itself.
async fn setup_project_coding_fixture(client: &Client, label: &str) -> ProjectCodingFixture {
    setup_project_coding_fixture_with_mode(client, label, ProjectRepairMode::None).await
}

async fn setup_project_coding_fixture_with_mode(
    client: &Client,
    label: &str,
    mode: ProjectRepairMode,
) -> ProjectCodingFixture {
    let workspace = TestDir::new(&format!("{label}-ws"));
    let data = TestDir::new(&format!("{label}-data"));
    std::fs::write(workspace.join("shipping.js"), SHIPPING_SOURCE).unwrap();
    std::fs::write(workspace.join("cart.js"), CODING_CART_SOURCE).unwrap();
    let test_content = if mode == ProjectRepairMode::CrossModule {
        CROSS_MODULE_TEST
    } else {
        CODING_TEST
    };
    std::fs::write(workspace.join("shipping.test.js"), test_content).unwrap();
    std::fs::write(workspace.join(".env"), CODING_FILE_SECRET).unwrap();
    std::fs::create_dir_all(workspace.join("fixtures")).unwrap();
    for index in 1..=PROJECT_FIXTURE_COUNT {
        std::fs::write(
            workspace.join(project_fixture_path(index)),
            project_fixture_content(index),
        )
        .unwrap();
    }
    init_repo(&workspace);
    let head = git_stdout(&workspace, &["rev-parse", "HEAD"]);
    let (provider_url, provider) = spawn_project_coding_provider(mode).await;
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
    // Lead rounds: one search, 25 single opens, two batched opens, one finish.
    let expected_lead_select_calls = 1 + PROJECT_SINGLE_OPEN_COUNT + 2 + 1;
    // The lead also plans and runs the integration review.
    let expected_lead_calls = expected_lead_select_calls + 2;
    // Each worker issues search, open, finish and one patch call.
    let expected_total_calls = expected_lead_calls + 4 * 2;
    let (status, created) = post_json(
        &client,
        format!("{}/api/sessions", fixture.base),
        fixture.session_request(PROJECT_TASK, 60),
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
    let lead_selects: Vec<&Captured> = lead_requests
        .iter()
        .filter(|request| request.raw.contains("selecting project files"))
        .copied()
        .collect();
    assert_eq!(
        lead_selects.len(),
        expected_lead_select_calls,
        "lead must search, open every window singly and in batches, then finish: {lead_requests:?}"
    );
    let lead_select = lead_selects[0];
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
        lead_select
            .raw
            .contains(&project_fixture_path(PROJECT_FIXTURE_COUNT)),
        "manifest should include generated fixture sources: {}",
        lead_select.raw
    );
    assert!(
        !lead_select.raw.contains(CODING_FILE_SECRET),
        "manifest must not expose secret contents: {}",
        lead_select.raw
    );
    // Exploration observations accumulate across every single and batched
    // open, so the final selection prompt before finish sees the first and the
    // last generated fixture contents even beyond the former 24-round cap.
    let last_lead_select = lead_selects[lead_selects.len() - 1];
    assert!(
        last_lead_select.raw.contains(&project_fixture_marker(1)),
        "final selection prompt must include the first opened fixture contents: {}",
        last_lead_select.raw
    );
    assert!(
        last_lead_select
            .raw
            .contains(&project_fixture_marker(PROJECT_FIXTURE_COUNT)),
        "final selection prompt must include the last opened fixture contents: {}",
        last_lead_select.raw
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
    assert_eq!(
        w1.len(),
        4,
        "worker one searches, opens, finishes then patches: {w1:?}"
    );
    assert_eq!(
        w2.len(),
        4,
        "worker two searches, opens, finishes then patches: {w2:?}"
    );
    let w1_selects: Vec<&Captured> = w1
        .iter()
        .filter(|request| request.raw.contains("selecting project files"))
        .copied()
        .collect();
    let w2_selects: Vec<&Captured> = w2
        .iter()
        .filter(|request| request.raw.contains("selecting project files"))
        .copied()
        .collect();
    assert_eq!(w1_selects.len(), 3, "worker one explore turns: {w1:?}");
    assert_eq!(w2_selects.len(), 3, "worker two explore turns: {w2:?}");
    assert_eq!(
        w1_selects
            .iter()
            .filter(|request| request.raw.contains("selecting project files"))
            .count(),
        3,
        "worker one selection counter must match explore turns"
    );
    assert!(
        w1_selects[0].raw.contains("shipping.js"),
        "{}",
        w1_selects[0].raw
    );
    assert!(
        w2_selects[0].raw.contains("cart.js"),
        "{}",
        w2_selects[0].raw
    );
    // Each worker scopes search and opened reads to its own file only.
    assert!(
        !w1_selects[1].raw.contains("exports.total = n => n;"),
        "worker one search must not reveal cart.js contents: {}",
        w1_selects[1].raw
    );
    assert!(
        w1_selects[2]
            .raw
            .contains("exports.fee = n => n > 100 ? 0 : 5;"),
        "worker one open result must include its own file: {}",
        w1_selects[2].raw
    );
    assert!(
        !w1_selects[2].raw.contains("exports.total = n => n;"),
        "worker one open must not reveal cart.js contents: {}",
        w1_selects[2].raw
    );
    assert!(
        !w2_selects[1]
            .raw
            .contains("exports.fee = n => n > 100 ? 0 : 5;"),
        "worker two search must not reveal shipping.js contents: {}",
        w2_selects[1].raw
    );
    assert!(
        w2_selects[2].raw.contains("exports.total = n => n;"),
        "worker two open result must include its own file: {}",
        w2_selects[2].raw
    );
    assert!(
        !w2_selects[2]
            .raw
            .contains("exports.fee = n => n > 100 ? 0 : 5;"),
        "worker two open must not reveal shipping.js contents: {}",
        w2_selects[2].raw
    );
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

    // Model call counters keyed by the selection prompt prove every iterative
    // search, open and finish turn was a real budgeted provider request.
    let selection_calls = |model: &str| -> usize {
        requests
            .iter()
            .filter(|request| {
                request.body["model"].as_str() == Some(model)
                    && request.raw.contains("selecting project files")
            })
            .count()
    };
    assert_eq!(
        selection_calls(LEAD_MODEL),
        expected_lead_select_calls,
        "every lead exploration round must be a real provider request"
    );
    assert_eq!(selection_calls(W1_MODEL), 3);
    assert_eq!(selection_calls(W2_MODEL), 3);
    assert_eq!(
        lead_requests.len(),
        expected_lead_calls,
        "lead exploration, plan and review"
    );
    assert_eq!(
        requests.len(),
        expected_total_calls,
        "every metered provider call is counted"
    );

    // Explore progress is recorded as repeated completed Parallel records on
    // the participant's selection turn; other phases keep unique turns.
    let events = done["events"].as_array().expect("session events");
    let created_at_ms = done["created_at_ms"].as_u64().expect("created_at_ms");
    let updated_at_ms = done["updated_at_ms"].as_u64().expect("updated_at_ms");
    let steps = coding_steps(events, created_at_ms, updated_at_ms);
    assert!(
        steps
            .iter()
            .all(|step| step.states.last().map(String::as_str) == Some("completed")),
        "all phases must complete in a clean project-scope run: {steps:?}"
    );
    assert!(
        steps
            .iter()
            .any(|step| step.phase == "plan" && step.agent == "lead"),
        "{steps:?}"
    );
    assert_eq!(
        steps.iter().filter(|step| step.phase == "worker").count(),
        2,
        "{steps:?}"
    );
    assert!(
        steps
            .iter()
            .any(|step| step.phase == "synthesis" && step.agent == "lead"),
        "{steps:?}"
    );

    // Every progress message is one completed explore step, so the phase
    // counts cover one lead search plus one open per requested window (clamped
    // to the actual single-line files) and each worker's search, open, finish.
    let count_phase =
        |phase: &str| -> usize { steps.iter().filter(|step| step.phase == phase).count() };
    let expected_lead_opens = project_lead_opened_paths();
    let expected_lead_explore_steps = 1 + expected_lead_opens.len() + 1;
    assert!(
        expected_lead_opens.len() > 32,
        "lead must open more than 32 distinct files"
    );
    let distinct_lead_opens: HashSet<&String> = expected_lead_opens.iter().collect();
    assert_eq!(
        distinct_lead_opens.len(),
        expected_lead_opens.len(),
        "every expected lead open must be distinct"
    );
    let batch_opened: HashSet<String> = (PROJECT_FIRST_BATCH_START..=PROJECT_FIXTURE_COUNT)
        .map(project_fixture_path)
        .collect();
    assert!(
        batch_opened.len() > 32,
        "batched open actions must cover more than 32 distinct files"
    );
    assert_eq!(
        count_phase("explore"),
        expected_lead_explore_steps + 2 * 3,
        "{steps:?}"
    );
    assert_eq!(count_phase("plan"), 1, "{steps:?}");
    assert_eq!(count_phase("worker"), 2, "{steps:?}");
    assert_eq!(count_phase("merge"), 3, "{steps:?}");
    assert_eq!(count_phase("synthesis"), 1, "{steps:?}");
    assert_eq!(count_phase("conflict"), 0, "{steps:?}");

    let mut lead_explore: Vec<&CodingStep> = steps
        .iter()
        .filter(|step| step.phase == "explore" && step.agent == "lead")
        .collect();
    lead_explore.sort_by_key(|step| step.turn);
    // Explore progress steps on the single selection turn share one turn id,
    // so measure iterative rounds from the actual lead provider request
    // sequence instead. Every prompt must show the cumulative distinct paths
    // opened by the preceding actions.
    let lead_opened_snapshots: Vec<Vec<String>> = lead_selects
        .iter()
        .map(|request| lead_prompt_opened_paths(request))
        .collect();
    assert!(
        lead_opened_snapshots.len() == expected_lead_select_calls
            && lead_opened_snapshots[0].is_empty()
            && lead_opened_snapshots[1].is_empty(),
        "initial search prompts must not list opened paths: {lead_opened_snapshots:?}"
    );
    let mut single_open_rounds = 0usize;
    let mut previous_opened: &[String] = &[];
    for (index, snapshot) in lead_opened_snapshots
        .iter()
        .enumerate()
        .skip(2)
        .take(PROJECT_SINGLE_OPEN_COUNT)
    {
        let opened = index - 1;
        assert_eq!(
            snapshot.as_slice(),
            &expected_lead_opens[..opened],
            "lead prompt after single open {opened} must show cumulative opened paths"
        );
        if snapshot.len() == previous_opened.len().saturating_add(1)
            && snapshot.starts_with(previous_opened)
        {
            single_open_rounds += 1;
        }
        previous_opened = snapshot.as_slice();
    }
    assert!(
        single_open_rounds > 24,
        "lead must exceed 24 distinct single-window exploration rounds in provider prompts: {lead_opened_snapshots:?}"
    );
    assert_eq!(
        lead_opened_snapshots[PROJECT_SINGLE_OPEN_COUNT + 2].as_slice(),
        &expected_lead_opens[..2 + PROJECT_FIRST_BATCH_END],
        "first batched open prompt must list cumulative single and batched paths"
    );
    assert_eq!(
        lead_opened_snapshots[PROJECT_SINGLE_OPEN_COUNT + 3].as_slice(),
        expected_lead_opens.as_slice(),
        "second batched open prompt must list every opened path"
    );
    // Lead opens shipping.js, cart.js and fixtures 1-23 one at a time, then
    // fixtures 24-44 and 45-64 in two batch actions; each window is one explore
    // step in request order.
    assert_eq!(
        lead_explore.len(),
        expected_lead_explore_steps,
        "lead must search, open every window, then finish: {steps:?}"
    );
    for step in &lead_explore {
        assert_eq!(step.name, "Project Lead", "{step:?}");
        assert!(
            !step.task.contains('\n'),
            "explore task leaks code: {step:?}"
        );
    }
    assert!(
        is_search_explore_task(&lead_explore[0].task),
        "{:?}",
        lead_explore[0]
    );
    let lead_hits = search_explore_hits(&lead_explore[0].task)
        .expect("lead search explore task must carry a hit count");
    assert!(
        lead_hits > 0,
        "lead search must report genuine hits: {:?}",
        lead_explore[0]
    );
    for (index, path) in expected_lead_opens.iter().enumerate() {
        let step = lead_explore[index + 1];
        assert!(
            open_explore_task(&step.task, path, 1, 1),
            "lead open must record the clamped 1-1 range for {path}: {step:?}"
        );
    }
    let lead_finish = lead_explore[expected_lead_opens.len() + 1];
    assert!(
        finish_explore_task(&lead_finish.task, expected_lead_opens.len()),
        "lead must finish with more than 32 selected files: {:?}",
        lead_finish
    );

    for (agent, name, file, other, subtask) in [
        (
            "w1",
            "Project Worker One",
            "shipping.js",
            "cart.js",
            PROJECT_W1_TASK,
        ),
        (
            "w2",
            "Project Worker Two",
            "cart.js",
            "shipping.js",
            PROJECT_W2_TASK,
        ),
    ] {
        let mut explore: Vec<&CodingStep> = steps
            .iter()
            .filter(|step| step.phase == "explore" && step.agent == agent)
            .collect();
        explore.sort_by_key(|step| step.turn);
        assert_eq!(explore.len(), 3, "{steps:?}");
        for step in &explore {
            assert_eq!(step.name, name, "{step:?}");
            assert!(
                !step.task.contains('\n'),
                "explore task leaks code: {step:?}"
            );
        }
        assert!(is_search_explore_task(&explore[0].task), "{:?}", explore[0]);
        let hits = search_explore_hits(&explore[0].task)
            .expect("worker search explore task must carry a hit count");
        assert!(
            hits > 0,
            "worker search must report genuine hits: {:?}",
            explore[0]
        );
        assert!(
            open_explore_task(&explore[1].task, file, 1, 1),
            "worker open must record the clamped 1-1 range for {file}: {:?}",
            explore[1]
        );
        assert!(!explore[1].task.contains(other), "{:?}", explore[1]);
        assert!(finish_explore_task(&explore[2].task, 1), "{:?}", explore[2]);
        assert_eq!(
            explore.len(),
            selection_calls(if agent == "w1" { W1_MODEL } else { W2_MODEL })
        );
        let worker_steps: Vec<&CodingStep> = steps
            .iter()
            .filter(|step| step.phase == "worker" && step.agent == agent)
            .collect();
        assert_eq!(worker_steps.len(), 1, "{steps:?}");
        assert_worker_task_has_worktree_label(&worker_steps[0].task, subtask);
    }

    // Budget and usage accounting include every iterative exploration call.
    let (status, usage) = get_json(
        &client,
        format!("{}/api/sessions/{}/usage", fixture.base, session_id),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{usage}");
    assert_eq!(usage["legacy"], false, "{usage}");
    let calls = usage["calls"].as_array().expect("usage calls");
    assert_eq!(calls.len(), requests.len(), "{usage}");
    let mut by_profile: HashMap<&str, usize> = HashMap::new();
    for call in calls {
        *by_profile
            .entry(call["profile_id"].as_str().unwrap_or_default())
            .or_default() += 1;
    }
    assert_eq!(
        by_profile.get("lead"),
        Some(&expected_lead_calls),
        "{usage}"
    );
    assert_eq!(by_profile.get("w1"), Some(&4), "{usage}");
    assert_eq!(by_profile.get("w2"), Some(&4), "{usage}");
    assert_eq!(
        done["budget"]["calls"].as_u64(),
        Some(expected_total_calls as u64),
        "{done}"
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

#[tokio::test]
async fn parallel_coding_project_scope_stops_at_call_limit_before_writes() {
    let client = Client::new();
    let fixture = setup_project_coding_fixture(&client, "project-budget").await;
    let call_limit: u32 = 3;
    let (status, created) = post_json(
        &client,
        format!("{}/api/sessions", fixture.base),
        fixture.session_request(PROJECT_TASK, call_limit),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let session_id = created["id"].as_str().expect("session id").to_owned();
    let done = wait_session(&client, &fixture.base, &session_id).await;
    assert_eq!(done["status"], "failed", "{done}");
    assert!(
        done["output"].is_null(),
        "budget stop must not fabricate output: {done}"
    );
    let error = done["error"].as_str().unwrap_or_default().to_lowercase();
    assert!(
        error.contains("call limit") || error.contains("limit reached"),
        "error should explain the call limit stop: {done}"
    );
    assert_eq!(
        done["budget"]["limits"]["max_agent_calls"].as_u64(),
        Some(call_limit as u64),
        "{done}"
    );
    assert_eq!(
        done["budget"]["calls"].as_u64(),
        Some(call_limit as u64),
        "{done}"
    );
    assert_eq!(
        done["budget"]["stop_reason"].as_str(),
        Some("max_agent_calls"),
        "{done}"
    );

    // The provider stopped during lead exploration: no plan and no worker
    // selection or patch call was made after the budget was exhausted.
    let requests = fixture.provider.snapshot();
    assert_eq!(requests.len(), call_limit as usize, "{requests:?}");
    assert!(
        requests.iter().all(|request| {
            request.body["model"].as_str() == Some(LEAD_MODEL)
                && request.raw.contains("selecting project files")
        }),
        "only lead exploration calls may run before the limit: {requests:?}"
    );
    assert!(
        requests
            .iter()
            .all(|request| !request.raw.contains("Workers to assign")),
        "planning must not start after the exploration budget is exhausted: {requests:?}"
    );

    // The project root and secret file stay byte-for-byte unchanged and no
    // worker edit or created file reaches the candidate or the root.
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
        "budget stop must not create files"
    );
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join(".env")).unwrap(),
        CODING_FILE_SECRET
    );
    let (status, changes) = get_json(
        &client,
        format!("{}/api/sessions/{}/changes", fixture.base, session_id),
    )
    .await;
    if status == StatusCode::OK {
        assert_ne!(changes["status"], "review_ready", "{changes}");
        assert_ne!(changes["status"], "applied", "{changes}");
    }

    // Explore progress records the completed actions before the stop on the
    // lead's single selection turn; no later parallel phase ran.
    let events = done["events"].as_array().expect("session events");
    let created_at_ms = done["created_at_ms"].as_u64().expect("created_at_ms");
    let updated_at_ms = done["updated_at_ms"].as_u64().expect("updated_at_ms");
    let steps = coding_steps(events, created_at_ms, updated_at_ms);
    assert_eq!(
        steps.len(),
        call_limit as usize,
        "each completed explore round is one progress step: {steps:?}"
    );
    assert!(
        steps.iter().all(|step| {
            step.phase == "explore" && step.agent == "lead" && step.name == "Project Lead"
        }),
        "budget stop must stay in lead exploration: {steps:?}"
    );
    assert!(is_search_explore_task(&steps[0].task), "{:?}", steps[0]);
    assert!(
        open_explore_task(&steps[1].task, "shipping.js", 1, 1),
        "{:?}",
        steps[1]
    );
    assert!(
        open_explore_task(&steps[2].task, "cart.js", 1, 1),
        "{:?}",
        steps[2]
    );
    assert!(
        events.iter().all(|event| event["type"] != "finished"),
        "budget-stopped run must not emit Finished: {done}"
    );
    assert!(
        events.iter().any(|event| event["type"] == "failed"),
        "{done}"
    );
}

/// Count provider calls that carry a project-scope repair prompt.
fn repair_requests<'a>(requests: &'a [Captured], model: &str) -> Vec<&'a Captured> {
    requests
        .iter()
        .filter(|request| {
            request.body["model"].as_str() == Some(model)
                && request.raw.contains("repairing a failed project-scope")
        })
        .collect()
}

#[tokio::test]
async fn parallel_coding_project_scope_repair_uses_unique_owner_and_preserves_other_changes() {
    let client = Client::new();
    let fixture = setup_project_coding_fixture_with_mode(
        &client,
        "project-repair-owner",
        ProjectRepairMode::UniqueOwner,
    )
    .await;
    let (status, created) = post_json(
        &client,
        format!("{}/api/sessions", fixture.base),
        fixture.session_request_with_repairs(PROJECT_TASK, 60, 1),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let session_id = created["id"].as_str().expect("session id").to_owned();
    let done = wait_session(&client, &fixture.base, &session_id).await;
    assert_eq!(done["status"], "completed", "{done}");

    // The project root stays untouched until the user applies the accepted candidate.
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join("shipping.js")).unwrap(),
        SHIPPING_SOURCE
    );
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join("cart.js")).unwrap(),
        CODING_CART_SOURCE
    );
    assert!(!fixture.workspace.join(PROJECT_NEW_PATH).exists());
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join(".env")).unwrap(),
        CODING_FILE_SECRET
    );

    // Initial run used 39 calls; exactly one additional call (w1 repair) was made.
    let requests = fixture.provider.snapshot();
    assert_eq!(
        requests.len(),
        40,
        "shared budget must count the repair call"
    );
    let w1_repairs = repair_requests(&requests, W1_MODEL);
    assert_eq!(
        w1_repairs.len(),
        1,
        "only w1 repairs its own file: {requests:?}"
    );
    let repair = w1_repairs[0];
    assert!(repair.raw.contains("Repair round: 1"), "{}", repair.raw);
    assert!(
        repair.raw.contains("unique patch owner w1") && repair.raw.contains("shipping.js"),
        "{}",
        repair.raw
    );
    assert!(repair.raw.contains("n > 101 ? 0 : 5"), "{}", repair.raw);
    assert!(
        !repair.raw.contains("not ok ") && !repair.raw.contains("# fail "),
        "repair must receive structured diagnostics, not raw runner logs: {}",
        repair.raw
    );
    assert!(repair_requests(&requests, W2_MODEL).is_empty());
    assert!(repair_requests(&requests, LEAD_MODEL).is_empty());
    for request in &requests {
        for secret in [LEAD_KEY, W1_KEY, W2_KEY, CODING_FILE_SECRET] {
            assert!(!request.raw.contains(secret), "request leaked {secret}");
        }
        assert!(!request.raw.contains(".env"), ".env path leaked");
    }

    // The candidate contains the repaired shipping change plus w2's cart and new file.
    let changes_url = format!("{}/api/sessions/{}/changes", fixture.base, session_id);
    let (status, changes) = get_json(&client, changes_url).await;
    assert_eq!(status, StatusCode::OK, "{changes}");
    assert_eq!(changes["status"], "review_ready", "{changes}");
    let fingerprint = changes["fingerprint"]
        .as_str()
        .expect("candidate fingerprint")
        .to_owned();
    let diff = changes["diff"].as_str().unwrap_or_default();
    for needle in ["shipping.js", "cart.js", PROJECT_NEW_PATH] {
        assert!(diff.contains(needle), "missing {needle} in {diff}");
    }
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

    // Parallel events show the real repairer, round and reason, followed by a retest.
    let events = done["events"].as_array().expect("session events");
    let created_at_ms = done["created_at_ms"].as_u64().expect("created_at_ms");
    let updated_at_ms = done["updated_at_ms"].as_u64().expect("updated_at_ms");
    let steps = coding_steps(events, created_at_ms, updated_at_ms);
    let repair_steps: Vec<&CodingStep> = steps.iter().filter(|s| s.phase == "repair").collect();
    assert_eq!(repair_steps.len(), 1, "{steps:?}");
    let step = repair_steps[0];
    assert_eq!(step.agent, "w1", "{step:?}");
    assert_eq!(step.name, "Project Worker One", "{step:?}");
    assert_eq!(
        step.states.last().map(String::as_str),
        Some("completed"),
        "{step:?}"
    );
    assert!(step.task.contains("repair round 1"), "{step:?}");
    assert!(step.task.contains("unique patch owner w1"), "{step:?}");
    assert!(step.task.contains("shipping.js"), "{step:?}");
    let tested = events
        .iter()
        .filter(|event| {
            event["type"] == "delivery" && event["phase"] == "tested" && event["report"].is_object()
        })
        .count();
    assert_eq!(
        tested, 2,
        "initial failure and repaired retest must be recorded"
    );

    // Shared budget and usage include the repair call under the repair phase.
    let (status, usage) = get_json(
        &client,
        format!("{}/api/sessions/{}/usage", fixture.base, session_id),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{usage}");
    let calls = usage["calls"].as_array().expect("usage calls");
    assert_eq!(calls.len(), 40, "{usage}");
    assert!(
        calls
            .iter()
            .any(|call| call["phase"] == "repair" && call["profile_id"] == "w1"),
        "repair call must be attributed to w1 in the ledger: {usage}"
    );
    assert_eq!(done["budget"]["calls"].as_u64(), Some(40), "{done}");
}

#[tokio::test]
async fn parallel_coding_project_scope_repair_falls_back_to_lead_for_cross_module_failure() {
    let client = Client::new();
    let fixture = setup_project_coding_fixture_with_mode(
        &client,
        "project-repair-cross",
        ProjectRepairMode::CrossModule,
    )
    .await;
    let (status, created) = post_json(
        &client,
        format!("{}/api/sessions", fixture.base),
        fixture.session_request_with_repairs(PROJECT_TASK, 60, 1),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let session_id = created["id"].as_str().expect("session id").to_owned();
    let done = wait_session(&client, &fixture.base, &session_id).await;
    assert_eq!(done["status"], "completed", "{done}");

    let requests = fixture.provider.snapshot();
    assert_eq!(
        requests.len(),
        40,
        "one lead repair call after initial 39 calls"
    );
    let lead_repairs = repair_requests(&requests, LEAD_MODEL);
    assert_eq!(lead_repairs.len(), 1, "{requests:?}");
    let repair = lead_repairs[0];
    assert!(repair.raw.contains("Repair round: 1"), "{}", repair.raw);
    assert!(
        repair.raw.contains("cross-module patch owners")
            && repair.raw.contains("shipping.js")
            && repair.raw.contains("cart.js"),
        "{}",
        repair.raw
    );
    assert!(
        repair.raw.contains("n > 101 ? 0 : 5")
            && repair.raw.contains("exports.total = n => n + 1;"),
        "lead repair must see current candidate contents: {}",
        repair.raw
    );
    assert!(
        !repair.raw.contains("not ok ") && !repair.raw.contains("# fail "),
        "{}",
        repair.raw
    );
    assert!(repair_requests(&requests, W1_MODEL).is_empty());
    assert!(repair_requests(&requests, W2_MODEL).is_empty());

    let events = done["events"].as_array().expect("session events");
    let created_at_ms = done["created_at_ms"].as_u64().expect("created_at_ms");
    let updated_at_ms = done["updated_at_ms"].as_u64().expect("updated_at_ms");
    let steps = coding_steps(events, created_at_ms, updated_at_ms);
    let repair_steps: Vec<&CodingStep> = steps.iter().filter(|s| s.phase == "repair").collect();
    assert_eq!(repair_steps.len(), 1, "{steps:?}");
    assert_eq!(repair_steps[0].agent, "lead", "{repair_steps:?}");
    assert_eq!(repair_steps[0].name, "Project Lead", "{repair_steps:?}");
    assert!(
        repair_steps[0].task.contains("cross-module"),
        "{repair_steps:?}"
    );
    assert_eq!(
        repair_steps[0].states.last().map(String::as_str),
        Some("completed"),
        "{repair_steps:?}"
    );

    let changes_url = format!("{}/api/sessions/{}/changes", fixture.base, session_id);
    let (status, changes) = get_json(&client, changes_url).await;
    assert_eq!(status, StatusCode::OK, "{changes}");
    assert_eq!(changes["status"], "review_ready", "{changes}");
    let fingerprint = changes["fingerprint"]
        .as_str()
        .expect("candidate fingerprint")
        .to_owned();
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
}

#[tokio::test]
async fn parallel_coding_project_scope_invalid_repair_stops_without_extra_attempt() {
    let client = Client::new();
    let fixture = setup_project_coding_fixture_with_mode(
        &client,
        "project-repair-invalid",
        ProjectRepairMode::InvalidPatch,
    )
    .await;
    let (status, created) = post_json(
        &client,
        format!("{}/api/sessions", fixture.base),
        fixture.session_request_with_repairs(PROJECT_TASK, 60, 2),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let session_id = created["id"].as_str().expect("session id").to_owned();
    let done = wait_session(&client, &fixture.base, &session_id).await;
    assert_eq!(done["status"], "failed", "{done}");
    let error = done["error"].as_str().unwrap_or_default().to_lowercase();
    assert!(
        error.contains("repair") && error.contains("invalid"),
        "invalid repair must stop with a clear reason: {done}"
    );

    // Invalid repair patches stop immediately even with a larger repair budget.
    let requests = fixture.provider.snapshot();
    assert_eq!(
        requests.len(),
        40,
        "no second repair round after invalid patch"
    );
    assert_eq!(
        repair_requests(&requests, W1_MODEL).len(),
        1,
        "{requests:?}"
    );
    assert!(repair_requests(&requests, W2_MODEL).is_empty());
    assert!(repair_requests(&requests, LEAD_MODEL).is_empty());
    assert_eq!(done["budget"]["calls"].as_u64(), Some(40), "{done}");

    // The project root stays byte-for-byte unchanged and no success is emitted.
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join("shipping.js")).unwrap(),
        SHIPPING_SOURCE
    );
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join("cart.js")).unwrap(),
        CODING_CART_SOURCE
    );
    assert!(!fixture.workspace.join(PROJECT_NEW_PATH).exists());
    let events = done["events"].as_array().expect("session events");
    let created_at_ms = done["created_at_ms"].as_u64().expect("created_at_ms");
    let updated_at_ms = done["updated_at_ms"].as_u64().expect("updated_at_ms");
    let steps = coding_steps(events, created_at_ms, updated_at_ms);
    assert!(
        steps.iter().any(|step| step.phase == "repair"
            && step.agent == "w1"
            && step.states.last().map(String::as_str) == Some("failed")),
        "{steps:?}"
    );
    assert!(
        events.iter().all(|event| event["type"] != "finished"),
        "{done}"
    );
    assert!(
        events.iter().any(|event| event["type"] == "failed"),
        "{done}"
    );
}

#[tokio::test]
async fn parallel_coding_project_scope_repair_respects_shared_call_budget() {
    let client = Client::new();
    let fixture = setup_project_coding_fixture_with_mode(
        &client,
        "project-repair-budget",
        ProjectRepairMode::UniqueOwner,
    )
    .await;
    let call_limit = 39; // Exactly the initial parallel coding calls; repair is blocked.
    let (status, created) = post_json(
        &client,
        format!("{}/api/sessions", fixture.base),
        fixture.session_request_with_repairs(PROJECT_TASK, call_limit, 1),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let session_id = created["id"].as_str().expect("session id").to_owned();
    let done = wait_session(&client, &fixture.base, &session_id).await;
    assert_eq!(done["status"], "failed", "{done}");
    assert_eq!(
        done["budget"]["stop_reason"].as_str(),
        Some("max_agent_calls"),
        "{done}"
    );
    assert_eq!(done["budget"]["calls"].as_u64(), Some(39), "{done}");
    let error = done["error"].as_str().unwrap_or_default().to_lowercase();
    assert!(
        error.contains("call limit") || error.contains("limit reached"),
        "{done}"
    );
    let requests = fixture.provider.snapshot();
    assert_eq!(
        requests.len(),
        39,
        "no repair provider call after budget stop"
    );
    assert!(repair_requests(&requests, W1_MODEL).is_empty());
    assert!(repair_requests(&requests, LEAD_MODEL).is_empty());
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join("shipping.js")).unwrap(),
        SHIPPING_SOURCE
    );
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join("cart.js")).unwrap(),
        CODING_CART_SOURCE
    );
}

/// Build a project-scope request with an explicit large reported-token limit
/// so transient failed attempts are exercised under a configured token budget.
fn project_request_with_token_limit(
    fixture: &ProjectCodingFixture,
    task: &str,
    max_agent_calls: u32,
) -> Value {
    let mut request = fixture.session_request(task, max_agent_calls);
    request["limits"]["max_reported_tokens"] = json!(PROJECT_LARGE_REPORTED_TOKENS);
    request
}

/// Assert every transient network failure remains counted as a physical call
/// with unknown/missing usage, while successful calls report their tokens.
fn assert_failed_attempts_counted_unknown(done: &Value, expected_failed: usize) {
    let budget = &done["budget"];
    let ledger = budget["ledger"].as_array().expect("budget ledger");
    assert_eq!(
        budget["calls"].as_u64(),
        Some(ledger.len() as u64),
        "failed network attempts must still be counted: {done}"
    );
    assert_eq!(
        budget["missing_usage"].as_u64(),
        Some(expected_failed as u64),
        "{done}"
    );
    let failed: Vec<&Value> = ledger
        .iter()
        .filter(|call| call["missing_usage"] == true)
        .collect();
    assert_eq!(
        failed.len(),
        expected_failed,
        "failed network attempts must remain unknown usage: {done}"
    );
    for call in &failed {
        assert_eq!(call["profile_id"], "lead", "{done}");
        assert_eq!(call["phase"], "plan", "{done}");
        assert_eq!(call["usage_reason"], "transport_error", "{done}");
        assert_eq!(call["input_tokens"], 0, "{done}");
        assert_eq!(call["output_tokens"], 0, "{done}");
        assert_eq!(call["transient_retry"], true, "{done}");
    }
    let successful = ledger.len().saturating_sub(expected_failed) as u64;
    assert_eq!(
        budget["reported_tokens"].as_u64(),
        Some(successful * PROJECT_SUCCESS_TOKENS),
        "only successful calls may report tokens: {done}"
    );
    assert!(
        budget.get("stop_reason").is_none_or(Value::is_null),
        "completed retry and recovery runs must not record a stop reason: {done}"
    );
}

/// Recursively copy a durable data directory into a disposable test directory.
fn copy_data_tree(source: &Path, target: &Path) {
    std::fs::create_dir_all(target).expect("create copied data directory");
    for entry in std::fs::read_dir(source).expect("read durable data directory") {
        let entry = entry.expect("durable data entry");
        let from = entry.path();
        let to = target.join(entry.file_name());
        if from.is_dir() {
            copy_data_tree(&from, &to);
        } else {
            std::fs::copy(&from, &to).expect("copy durable data file");
        }
    }
}

/// Poll session detail until one paused API request is exposed.
async fn wait_pending_recovery(client: &Client, base: &str, id: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(15), async {
        let url = format!("{base}/api/sessions/{id}");
        loop {
            let (status, row) = get_json(client, url.clone()).await;
            assert_eq!(status, StatusCode::OK, "{row}");
            let pending = row["pending_recoveries"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            if !pending.is_empty() {
                return row;
            }
            if matches!(
                row["status"].as_str(),
                Some("failed" | "cancelled" | "completed")
            ) {
                panic!("session ended before exposing a pending recovery: {row}");
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("pending recovery timeout")
}

#[tokio::test]
async fn parallel_coding_project_scope_retries_transient_failures_twice_then_succeeds() {
    let client = Client::new();
    let fixture = setup_project_coding_fixture(&client, "project-retry").await;
    fixture.provider.fail_transient("lead_select", 2);
    let (status, created) = post_json(
        &client,
        format!("{}/api/sessions", fixture.base),
        project_request_with_token_limit(&fixture, PROJECT_TASK, 80),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let session_id = created["id"].as_str().expect("session id").to_owned();
    let done = wait_session(&client, &fixture.base, &session_id).await;
    assert_eq!(done["status"], "completed", "{done}");
    assert!(
        done["pending_recoveries"]
            .as_array()
            .is_some_and(|pending| pending.is_empty()),
        "{done}"
    );
    let requests = fixture.provider.snapshot();
    assert_eq!(
        requests.len(),
        41,
        "39 successful calls plus exactly two transient retries: {requests:?}"
    );
    assert_eq!(done["budget"]["calls"].as_u64(), Some(41), "{done}");
    assert_eq!(
        done["budget"]["limits"]["max_reported_tokens"].as_u64(),
        Some(PROJECT_LARGE_REPORTED_TOKENS),
        "{done}"
    );
    // Both failed network attempts remain counted as unknown usage under the
    // explicit token limit without blocking the bounded retries.
    assert_failed_attempts_counted_unknown(&done, 2);
    let (status, usage) = get_json(
        &client,
        format!("{}/api/sessions/{session_id}/usage", fixture.base),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{usage}");
    assert_eq!(usage["legacy"], false, "{usage}");
    assert_eq!(
        usage["calls"].as_array().expect("usage calls").len(),
        41,
        "{usage}"
    );
    assert_eq!(usage["missing_usage"].as_u64(), Some(2), "{usage}");
    assert_eq!(usage["failed_without_usage"].as_u64(), Some(2), "{usage}");
    assert_eq!(
        usage["interrupted_without_usage"].as_u64(),
        Some(0),
        "{usage}"
    );
    assert_eq!(usage["unreported_usage"].as_u64(), Some(0), "{usage}");
    assert_eq!(
        usage["total_tokens"].as_u64(),
        Some(39 * PROJECT_SUCCESS_TOKENS),
        "{usage}"
    );
}

#[tokio::test]
async fn parallel_coding_project_scope_pauses_then_recovers_with_teammate() {
    let client = Client::new();
    let fixture = setup_project_coding_fixture(&client, "project-recover").await;
    fixture.provider.fail_transient("lead_select", 3);
    let (status, created) = post_json(
        &client,
        format!("{}/api/sessions", fixture.base),
        project_request_with_token_limit(&fixture, PROJECT_TASK, 80),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let session_id = created["id"].as_str().expect("session id").to_owned();
    let paused = wait_pending_recovery(&client, &fixture.base, &session_id).await;
    let pending = paused["pending_recoveries"][0].clone();
    let recovery_id = pending["id"].as_str().expect("recovery id").to_owned();
    assert!(pending["id"].is_string(), "{paused}");
    assert_eq!(pending["agent_id"], "lead", "{paused}");
    let option_ids: Vec<&str> = pending["options"]
        .as_array()
        .expect("recovery options")
        .iter()
        .map(|option| option["id"].as_str().expect("option id"))
        .collect();
    assert_eq!(option_ids, vec!["lead", "w1", "w2"], "{paused}");
    for option in pending["options"].as_array().expect("recovery options") {
        assert!(
            !option["name"]
                .as_str()
                .unwrap_or_default()
                .trim()
                .is_empty(),
            "{paused}"
        );
    }

    // Unapproved profiles are rejected without dropping the pending request.
    let (status, rejected) = post_json(
        &client,
        format!("{}/api/sessions/{session_id}/recover", fixture.base),
        json!({"recovery_id": recovery_id, "profile_id": "ghost"}),
    )
    .await;
    assert!(is_error(status, &rejected), "{status} {rejected}");
    let (_, still_pending) = get_json(
        &client,
        format!("{}/api/sessions/{session_id}", fixture.base),
    )
    .await;
    assert_eq!(still_pending["pending_recoveries"][0]["id"], recovery_id);

    // Recover with an approved editable API teammate.
    let (status, recovered) = post_json(
        &client,
        format!("{}/api/sessions/{session_id}/recover", fixture.base),
        json!({"recovery_id": recovery_id, "profile_id": "w1"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{recovered}");
    assert_eq!(recovered["profile_id"], "w1", "{recovered}");

    // The same recovery id is stale once resolved.
    let (status, stale) = post_json(
        &client,
        format!("{}/api/sessions/{session_id}/recover", fixture.base),
        json!({"recovery_id": recovery_id, "profile_id": "lead"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");

    let done = wait_session(&client, &fixture.base, &session_id).await;
    assert_eq!(done["status"], "completed", "{done}");
    assert!(
        done["pending_recoveries"]
            .as_array()
            .is_some_and(|pending| pending.is_empty()),
        "{done}"
    );
    let requests = fixture.provider.snapshot();
    assert_eq!(
        requests.len(),
        42,
        "39 successful calls plus three exhausted attempts: {requests:?}"
    );
    assert_eq!(
        done["budget"]["limits"]["max_reported_tokens"].as_u64(),
        Some(PROJECT_LARGE_REPORTED_TOKENS),
        "{done}"
    );
    // All three exhausted attempts stay in the call count with unknown usage
    // even though an explicit reported-token limit is active.
    assert_failed_attempts_counted_unknown(&done, 3);

    // The usage ledger records the actual executor and preserves the original role.
    let (status, usage) = get_json(
        &client,
        format!("{}/api/sessions/{session_id}/usage", fixture.base),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{usage}");
    assert_eq!(usage["legacy"], false, "{usage}");
    let calls = usage["calls"].as_array().expect("usage calls");
    assert_eq!(calls.len(), 42, "{usage}");
    assert_eq!(usage["missing_usage"].as_u64(), Some(3), "{usage}");
    assert_eq!(usage["failed_without_usage"].as_u64(), Some(3), "{usage}");
    assert_eq!(
        usage["interrupted_without_usage"].as_u64(),
        Some(0),
        "{usage}"
    );
    assert_eq!(usage["unreported_usage"].as_u64(), Some(0), "{usage}");
    assert_eq!(
        usage["total_tokens"].as_u64(),
        Some(39 * PROJECT_SUCCESS_TOKENS),
        "{usage}"
    );
    assert!(
        calls
            .iter()
            .any(|call| { call["profile_id"] == "w1" && call["original_profile_id"] == "lead" }),
        "recovered call must audit actual executor w1 for original lead: {usage}"
    );
}

#[tokio::test]
async fn parallel_coding_project_scope_restart_while_paused_recovers_into_linked_child() {
    let client = Client::new();
    let fixture = setup_project_coding_fixture(&client, "project-restart").await;
    fixture.provider.fail_transient("lead_select", 3);
    let (status, created) = post_json(
        &client,
        format!("{}/api/sessions", fixture.base),
        project_request_with_token_limit(&fixture, PROJECT_TASK, 80),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let session_id = created["id"].as_str().expect("session id").to_owned();

    let paused = wait_pending_recovery(&client, &fixture.base, &session_id).await;
    let pending = paused["pending_recoveries"][0].clone();
    let recovery_id = pending["id"].as_str().expect("recovery id").to_owned();
    assert_eq!(pending["agent_id"], "lead", "{paused}");
    assert_eq!(
        fixture.provider.snapshot().len(),
        3,
        "the paused session must have made its three transient attempts"
    );
    // Allow any durable pause checkpoint to finish persisting before copying.
    tokio::time::sleep(Duration::from_millis(50)).await;

    // Simulate a Navo restart from the same durable data while the original
    // paused server keeps running against its own data directory.
    let restarted_data = TestDir::new("project-restart-copy");
    copy_data_tree(&fixture._data, &restarted_data);
    let restarted_base = spawn_desktop(&fixture.workspace, &restarted_data).await;

    let (status, after_restart) = get_json(
        &client,
        format!("{restarted_base}/api/sessions/{session_id}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{after_restart}");
    assert_eq!(
        after_restart["restart_recoverable"], true,
        "restarted service must expose the paused session as restart recoverable: {after_restart}"
    );
    let restored_pending = after_restart["pending_recoveries"]
        .as_array()
        .expect("restarted pending recoveries");
    let restored = restored_pending
        .iter()
        .find(|entry| entry["id"] == recovery_id.as_str())
        .unwrap_or_else(|| {
            panic!("restarted service must expose the existing recovery id: {after_restart}")
        });
    assert_eq!(restored["agent_id"], "lead", "{after_restart}");
    let restored_options: Vec<&str> = restored["options"]
        .as_array()
        .expect("restored recovery options")
        .iter()
        .map(|option| option["id"].as_str().expect("option id"))
        .collect();
    assert_eq!(
        restored_options,
        vec!["lead", "w1", "w2"],
        "{after_restart}"
    );

    // Resolve the restored recovery through a linked child rerun.
    let recover_url = format!("{restarted_base}/api/sessions/{session_id}/recover");
    let (status, recovered) = post_json(
        &client,
        recover_url.clone(),
        json!({"recovery_id": recovery_id, "profile_id": "w1"}),
    )
    .await;
    assert!(status.is_success(), "{status} {recovered}");
    let child_id = recovered["session_id"]
        .as_str()
        .expect("recover must return the linked child session id")
        .to_owned();
    assert_ne!(child_id, session_id, "{recovered}");

    // The same recovery id is stale once consumed and must not start another child.
    let (status, stale) = post_json(
        &client,
        recover_url.clone(),
        json!({"recovery_id": recovery_id, "profile_id": "lead"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");

    let child = wait_session(&client, &restarted_base, &child_id).await;
    assert_eq!(child["status"], "completed", "{child}");
    assert_eq!(child["parent_id"], session_id.as_str(), "{child}");

    // The linked child inherits the three failed attempts and reruns the full
    // project-scope workflow, with every provider call counted exactly once.
    let requests = fixture.provider.snapshot();
    assert_eq!(
        requests.len(),
        42,
        "3 paused failed attempts plus 39 successful rerun calls: {requests:?}"
    );
    assert_eq!(child["budget"]["calls"].as_u64(), Some(42), "{child}");
    assert_eq!(
        child["budget"]["inherited_calls"].as_u64(),
        Some(3),
        "{child}"
    );
    assert_eq!(
        child["budget"]["limits"]["max_reported_tokens"].as_u64(),
        Some(PROJECT_LARGE_REPORTED_TOKENS),
        "{child}"
    );
    assert_failed_attempts_counted_unknown(&child, 3);
    let ledger = child["budget"]["ledger"].as_array().expect("child ledger");
    assert_eq!(ledger.len(), 42, "{child}");
    let mut unique_ids = HashSet::new();
    assert!(
        ledger
            .iter()
            .all(|call| unique_ids.insert(call["call_id"].as_str().unwrap_or_default().to_owned())),
        "inherited and rerun calls must not double-spend ledger entries: {child}"
    );
    assert!(
        ledger.iter().skip(3).any(|call| call["profile_id"] == "w1"),
        "the recover profile must execute the rerun request: {child}"
    );

    // The original paused session was not rerun or charged a second time.
    let (status, original) = get_json(
        &client,
        format!("{restarted_base}/api/sessions/{session_id}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{original}");
    assert!(
        original["budget"]["calls"]
            .as_u64()
            .is_none_or(|calls| calls <= 3),
        "paused session must not be charged for the child rerun: {original}"
    );
    assert!(
        original["pending_recoveries"]
            .as_array()
            .is_some_and(|pending| pending.is_empty()),
        "consumed recovery must not remain pending: {original}"
    );
    assert_eq!(
        fixture.provider.snapshot().len(),
        42,
        "no extra provider calls after stale recovery rejection"
    );
    let (status, stale_done) = post_json(
        &client,
        recover_url,
        json!({"recovery_id": recovery_id, "profile_id": "w1"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale_done}");
    assert_eq!(fixture.provider.snapshot().len(), 42, "{stale_done}");

    // Child usage reports only the rerun calls; the inherited failed attempts
    // remain in the linked child's inherited budget ledger above.
    let (status, usage) = get_json(
        &client,
        format!("{restarted_base}/api/sessions/{child_id}/usage"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{usage}");
    assert_eq!(usage["legacy"], false, "{usage}");
    let calls = usage["calls"].as_array().expect("usage calls");
    assert_eq!(calls.len(), 39, "{usage}");
    // Sticky restart delegation applies to every lead-role invocation, so all
    // 29 selections, the planner and the integration review must audit w1 as
    // the actual executor while preserving lead as the original profile.
    let delegated: Vec<&Value> = calls
        .iter()
        .filter(|call| call["original_profile_id"] == "lead")
        .collect();
    assert_eq!(
        delegated.len(),
        31,
        "every delegated lead-role call must be recorded in child usage: {usage}"
    );
    assert!(
        delegated.iter().all(|call| call["profile_id"] == "w1"),
        "delegated lead-role calls must audit actual executor w1: {usage}"
    );
    assert_eq!(
        delegated
            .iter()
            .filter(|call| call["phase"] == "plan")
            .count(),
        30,
        "delegated selections and planner must be recorded under plan: {usage}"
    );
    assert_eq!(
        delegated
            .iter()
            .filter(|call| call["phase"] == "synthesis")
            .count(),
        1,
        "delegated integration review must be recorded under synthesis: {usage}"
    );
    assert_eq!(usage["missing_usage"].as_u64(), Some(0), "{usage}");
    assert_eq!(usage["failed_without_usage"].as_u64(), Some(0), "{usage}");
    assert_eq!(
        usage["total_tokens"].as_u64(),
        Some(39 * PROJECT_SUCCESS_TOKENS),
        "{usage}"
    );

    // The project root remains untouched until the completed candidate is applied.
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
}

#[tokio::test]
async fn parallel_coding_project_scope_cancel_during_pause_clears_pending_recovery() {
    let client = Client::new();
    let fixture = setup_project_coding_fixture(&client, "project-cancel").await;
    fixture.provider.fail_transient("lead_select", 10);
    let (status, created) = post_json(
        &client,
        format!("{}/api/sessions", fixture.base),
        fixture.session_request(PROJECT_TASK, 80),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let session_id = created["id"].as_str().expect("session id").to_owned();
    let paused = wait_pending_recovery(&client, &fixture.base, &session_id).await;
    let recovery_id = paused["pending_recoveries"][0]["id"]
        .as_str()
        .expect("recovery id")
        .to_owned();
    let (status, _) = post_json(
        &client,
        format!("{}/api/sessions/{session_id}/cancel", fixture.base),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let done = wait_session(&client, &fixture.base, &session_id).await;
    assert_eq!(done["status"], "cancelled", "{done}");
    assert!(
        done["pending_recoveries"]
            .as_array()
            .is_some_and(|pending| pending.is_empty()),
        "{done}"
    );
    let (status, stale) = post_json(
        &client,
        format!("{}/api/sessions/{session_id}/recover", fixture.base),
        json!({"recovery_id": recovery_id, "profile_id": "lead"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");
    let requests = fixture.provider.snapshot();
    assert_eq!(
        requests.len(),
        3,
        "cancelled wait must not replay the paused request: {requests:?}"
    );
}

#[tokio::test]
async fn parallel_coding_project_scope_does_not_retry_after_budget_exhaustion() {
    let client = Client::new();
    let fixture = setup_project_coding_fixture(&client, "project-retry-budget").await;
    fixture.provider.fail_transient("lead_select", 10);
    let (status, created) = post_json(
        &client,
        format!("{}/api/sessions", fixture.base),
        fixture.session_request(PROJECT_TASK, 2),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let session_id = created["id"].as_str().expect("session id").to_owned();
    let done = wait_session(&client, &fixture.base, &session_id).await;
    assert_eq!(done["status"], "failed", "{done}");
    assert_eq!(
        done["budget"]["stop_reason"].as_str(),
        Some("max_agent_calls"),
        "{done}"
    );
    assert!(
        done["pending_recoveries"]
            .as_array()
            .is_some_and(|pending| pending.is_empty()),
        "budget exhaustion must not pause for recovery: {done}"
    );
    let requests = fixture.provider.snapshot();
    assert_eq!(
        requests.len(),
        2,
        "no replay past the call budget: {requests:?}"
    );
}
