//! Integration tests for the 0.6.0 targeted verification and regression proof.
//!
//! These tests reuse the project-scope plan-review mock fixture pattern with
//! real Node test execution. The lead planner response carries a top-level
//! `verification` spec beside `assignments`; the plan view exposes it, PATCH
//! validates edits, and the final candidate review reports structured
//! before/after evidence. An unrelated sentinel test writes a marker file if
//! it ever runs, proving targeted plans never widen into a full suite.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, Uri};
use axum::response::{IntoResponse, Response};
use axum::Router;
use reqwest::Client;
use serde_json::{json, Value};

use super::super::{
    create_parallel_connection, get_json, header_text, init_repo, is_error, origin_of,
    parallel_provider_payload, post_json, spawn_desktop, wait_session, Captured, StatusCode,
    TestDir, LEAD_KEY, LEAD_MODEL, SHIPPING_SOURCE, W1_KEY, W1_MODEL, W2_KEY, W2_MODEL,
};
use super::git_stdout;

/// Verification task marker included in the lead prompt.
const VERIFICATION_TASK: &str = "VERIFICATION_060_TASK fix free shipping at 100";
/// Worker one edits the shipping fee threshold.
const VERIFICATION_W1_TASK: &str = "Update the shipping fee boundary";
/// Worker two adds the approved regression test file in the regression cases.
const VERIFICATION_W2_REGRESSION_TASK: &str =
    "Add a regression test for free shipping at the threshold";
/// Worker two normalizes an unrelated helper file in the targeted case.
const VERIFICATION_W2_TARGETED_TASK: &str = "Normalize the cart total helper";
/// Existing tracked test file and the separate new regression test file.
const BASE_TEST_PATH: &str = "shipping.test.js";
const REGRESSION_PATH: &str = "shipping.regression.test.js";
const REGRESSION_CASE_NAME: &str = "free shipping at threshold";
const SENTINEL_PATH: &str = "unrelated.test.js";
/// Untracked marker written by the sentinel test if Node ever executes it.
const SENTINEL_MARKER: &str = "VERIFICATION_060_SENTINEL_RAN";
const CART_SOURCE: &str = "exports.total = n => n;\n";
const SHIPPING_FIXED: &str = "exports.fee = n => n >= 100 ? 0 : 5;\n";
const CART_FIXED: &str = "exports.total = n => n * 1;\n";
const FILE_SECRET: &str = "VERIFICATION_FILE_SECRET=do-not-send\n";

/// Existing tests cover 99 and 101 so they pass on both the old and fixed fee.
const BASE_TEST_SOURCE: &str = r#"const test = require('node:test');
const assert = require('node:assert/strict');
const { fee } = require('./shipping.js');
test('below threshold pays fee', () => assert.equal(fee(99), 5));
test('above threshold is free', () => assert.equal(fee(101), 0));
"#;

/// Correct regression test: fails on the old fee and passes on the fixed fee.
const GOOD_REGRESSION_TEST: &str = r#"const test = require('node:test');
const assert = require('node:assert/strict');
const { fee } = require('./shipping.js');
test('free shipping at threshold', () => assert.equal(fee(100), 0));
"#;

/// False green regression test: 101 already passes on the old fee, so running
/// it cannot reproduce the missing 100 boundary.
const FALSE_GREEN_REGRESSION_TEST: &str = r#"const test = require('node:test');
const assert = require('node:assert/strict');
const { fee } = require('./shipping.js');
test('free shipping at threshold', () => assert.equal(fee(101), 0));
"#;

/// Worker one's exact replacement patch fixing the threshold comparison.
const W1_PATCH: &str = r#"{"summary":"Update fee boundary","edits":[{"path":"shipping.js","before":"n > 100 ? 0 : 5","after":"n >= 100 ? 0 : 5"}],"creates":[]}"#;

#[derive(Clone, Copy, PartialEq, Eq)]
enum VerificationScenario {
    /// Worker two creates a regression test asserting fee(100) == 0.
    GoodRegression,
    /// Worker two creates a regression test asserting fee(101) == 0 instead.
    FalseGreen,
    /// No regression case; only the existing shipping test file is targeted.
    Targeted,
}

/// Build the regression verification spec returned by the lead planner.
fn regression_spec() -> Value {
    json!({
        "scope": "targeted",
        "targets": [BASE_TEST_PATH, REGRESSION_PATH],
        "regression": {
            "case_id": "shipping-threshold",
            "worker_id": "w2",
            "expected": "fee(100) returns 0",
            "path": REGRESSION_PATH,
            "name": REGRESSION_CASE_NAME,
            "new_file": true
        },
        "reason": "Verify the free-shipping threshold regression."
    })
}

/// Build the targeted verification spec without a regression case.
fn targeted_spec() -> Value {
    json!({
        "scope": "targeted",
        "targets": [BASE_TEST_PATH],
        "regression": null,
        "reason": "Run only the existing shipping tests."
    })
}

fn expected_spec(scenario: VerificationScenario) -> Value {
    match scenario {
        VerificationScenario::GoodRegression | VerificationScenario::FalseGreen => {
            regression_spec()
        }
        VerificationScenario::Targeted => targeted_spec(),
    }
}

fn w2_task(scenario: VerificationScenario) -> &'static str {
    match scenario {
        VerificationScenario::Targeted => VERIFICATION_W2_TARGETED_TASK,
        _ => VERIFICATION_W2_REGRESSION_TASK,
    }
}

fn w2_patch(scenario: VerificationScenario) -> String {
    match scenario {
        VerificationScenario::GoodRegression => json!({
            "summary": "Add the boundary regression test",
            "edits": [],
            "creates": [{"path": REGRESSION_PATH, "content": GOOD_REGRESSION_TEST}]
        })
        .to_string(),
        VerificationScenario::FalseGreen => json!({
            "summary": "Add a regression test",
            "edits": [],
            "creates": [{"path": REGRESSION_PATH, "content": FALSE_GREEN_REGRESSION_TEST}]
        })
        .to_string(),
        VerificationScenario::Targeted => json!({
            "summary": "Normalize cart total",
            "edits": [{
                "path": "cart.js",
                "before": "exports.total = n => n;",
                "after": "exports.total = n => n * 1;"
            }],
            "creates": []
        })
        .to_string(),
    }
}

#[derive(Clone)]
struct VerificationProviderState {
    scenario: VerificationScenario,
    requests: Arc<Mutex<Vec<Captured>>>,
    /// Both workers must be in flight together for the barrier to pass.
    workers: Arc<tokio::sync::Barrier>,
    /// Counts selection turns per model so each participant advances through
    /// its deterministic search, open and finish sequence.
    selection_turns: Arc<Mutex<HashMap<String, usize>>>,
}

impl VerificationProviderState {
    fn new(scenario: VerificationScenario) -> Self {
        Self {
            scenario,
            requests: Arc::new(Mutex::new(Vec::new())),
            workers: Arc::new(tokio::sync::Barrier::new(2)),
            selection_turns: Arc::new(Mutex::new(HashMap::new())),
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

fn lead_explore_response(turn: usize) -> String {
    match turn {
        1 => json!({"search": "exports"}).to_string(),
        2 => json!({
            "open": [
                {"path": "shipping.js", "start": 1, "end": 1},
                {"path": BASE_TEST_PATH, "start": 1, "end": 4}
            ]
        })
        .to_string(),
        _ => json!({"finish": ["shipping.js", BASE_TEST_PATH]}).to_string(),
    }
}

fn worker_one_explore_response(turn: usize) -> String {
    match turn {
        1 => json!({"search": "exports.fee"}).to_string(),
        2 => json!({"open": [{"path": "shipping.js", "start": 1, "end": 1}]}).to_string(),
        _ => json!({"finish": ["shipping.js"]}).to_string(),
    }
}

fn worker_two_explore_response(scenario: VerificationScenario, turn: usize) -> String {
    match scenario {
        VerificationScenario::Targeted => match turn {
            1 => json!({"search": "exports.total"}).to_string(),
            2 => json!({"open": [{"path": "cart.js", "start": 1, "end": 1}]}).to_string(),
            _ => json!({"finish": ["cart.js"]}).to_string(),
        },
        _ => match turn {
            1 => json!({"search": "below threshold"}).to_string(),
            2 => json!({"open": [{"path": BASE_TEST_PATH, "start": 1, "end": 4}]}).to_string(),
            _ => json!({"finish": [BASE_TEST_PATH]}).to_string(),
        },
    }
}

fn plan_response(scenario: VerificationScenario) -> String {
    json!({
        "assignments": [
            {"agent": "w1", "task": VERIFICATION_W1_TASK},
            {"agent": "w2", "task": w2_task(scenario)}
        ],
        "verification": expected_spec(scenario)
    })
    .to_string()
}

/// Deterministic mock provider for targeted verification plan review.
///
/// The lead returns assignments plus a top-level verification spec, workers
/// overlap for selection and editing, and the lead finishes with an empty
/// integration review patch. No extra model call is made for verification.
async fn verification_provider_handler(
    State(state): State<VerificationProviderState>,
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
    let is_synthesis = prompt_text.contains("performing the final integration review")
        || prompt_text.contains("Integration review rules:");
    let is_worker = model == W1_MODEL || model == W2_MODEL;
    let text = if is_select {
        if is_worker {
            let reached = tokio::time::timeout(Duration::from_secs(10), state.workers.wait()).await;
            if reached.is_err() {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "{\"error\":\"verification worker barrier timeout\"}",
                )
                    .into_response();
            }
        }
        let turn = state.next_selection_turn(model);
        if model == LEAD_MODEL {
            lead_explore_response(turn)
        } else if model == W1_MODEL {
            worker_one_explore_response(turn)
        } else if model == W2_MODEL {
            worker_two_explore_response(state.scenario, turn)
        } else {
            "UNKNOWN_VERIFICATION_SELECTION_MODEL".to_string()
        }
    } else if is_plan {
        plan_response(state.scenario)
    } else if is_synthesis {
        json!({"summary": "VERIFICATION_060_SYNTHESIS", "edits": []}).to_string()
    } else if is_worker {
        let reached = tokio::time::timeout(Duration::from_secs(10), state.workers.wait()).await;
        if reached.is_err() {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                "{\"error\":\"verification worker edit barrier timeout\"}",
            )
                .into_response();
        }
        if model == W1_MODEL {
            W1_PATCH.to_string()
        } else {
            w2_patch(state.scenario)
        }
    } else if model == LEAD_MODEL {
        if prompt_text.contains("resolving a merge conflict") {
            "VERIFICATION_060_CONFLICT_UNRESOLVED".to_string()
        } else {
            json!({"summary": "VERIFICATION_060_SYNTHESIS", "edits": []}).to_string()
        }
    } else {
        "UNKNOWN_VERIFICATION_MODEL".to_string()
    };
    let (status, content_type, payload) = parallel_provider_payload(protocol, &text);
    Response::builder()
        .status(status)
        .header("content-type", content_type)
        .body(Body::from(payload))
        .unwrap()
}

async fn spawn_verification_provider(
    scenario: VerificationScenario,
) -> (String, VerificationProviderState) {
    let state = VerificationProviderState::new(scenario);
    let router = Router::<VerificationProviderState>::new()
        .fallback(verification_provider_handler)
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind verification mock provider");
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (format!("http://127.0.0.1:{port}"), state)
}

struct VerificationFixture {
    workspace: TestDir,
    data: TestDir,
    base: String,
    provider: VerificationProviderState,
    lead_connection: (String, u64),
    w1_connection: (String, u64),
    w2_connection: (String, u64),
    head: String,
}

impl VerificationFixture {
    fn revisions(&self) -> HashMap<String, u64> {
        [
            self.lead_connection.clone(),
            self.w1_connection.clone(),
            self.w2_connection.clone(),
        ]
        .into_iter()
        .collect()
    }

    /// Build a review-plan request for a targeted or regression verification.
    /// Ordinary full-suite requests must add `full_suite_confirmed: true`.
    fn request(&self, task: &str, verification_mode: Option<&str>) -> Value {
        let mut request = json!({
            "task": task,
            "profile_id": "lead",
            "parallel_ids": ["w1", "w2"],
            "peer_review": false,
            "reviewer_id": null,
            "workflow_id": null,
            "delivery": {"suite": "node", "repairs": 0, "check_only": false},
            "isolate": true,
            "project_scope": true,
            "review_plan": true,
            "connection_revisions": self.revisions(),
            "limits": {"max_agent_calls": 80}
        });
        if let Some(mode) = verification_mode {
            request["verification_mode"] = json!(mode);
        }
        request
    }

    fn sentinel_marker(&self) -> std::path::PathBuf {
        self.workspace.join(SENTINEL_MARKER)
    }

    fn assert_sentinel_not_run(&self) {
        assert!(
            !self.sentinel_marker().exists(),
            "the unrelated sentinel test must never run"
        );
    }
}

async fn setup_verification_fixture(
    client: &Client,
    label: &str,
    scenario: VerificationScenario,
) -> VerificationFixture {
    let workspace = TestDir::new(&format!("{label}-ws"));
    let data = TestDir::new(&format!("{label}-data"));
    std::fs::write(workspace.join("shipping.js"), SHIPPING_SOURCE).unwrap();
    std::fs::write(workspace.join("cart.js"), CART_SOURCE).unwrap();
    std::fs::write(workspace.join(BASE_TEST_PATH), BASE_TEST_SOURCE).unwrap();
    // The sentinel writes an absolute marker outside the temp execution copies
    // if Node discovers and runs it in any suite.
    let marker = workspace.join(SENTINEL_MARKER);
    let marker_js = serde_json::to_string(&marker.to_string_lossy().to_string()).unwrap();
    let sentinel = format!(
        "const test = require('node:test');\n\
         const fs = require('node:fs');\n\
         const assert = require('node:assert/strict');\n\
         test('unrelated sentinel must not run', () => {{\n\
           fs.writeFileSync({marker_js}, 'ran');\n\
           assert.equal(1, 1);\n\
         }});\n"
    );
    std::fs::write(workspace.join(SENTINEL_PATH), sentinel).unwrap();
    std::fs::write(workspace.join(".env"), FILE_SECRET).unwrap();
    init_repo(&workspace);
    let head = git_stdout(&workspace, &["rev-parse", "HEAD"]);
    let (provider_url, provider) = spawn_verification_provider(scenario).await;
    let base = spawn_desktop(&workspace, &data).await;
    let gateway = format!("{provider_url}/gw/v1");
    let lead_connection = create_parallel_connection(
        client,
        &base,
        "Verification Lead Conn",
        &gateway,
        "openai_chat",
        "bearer",
        LEAD_KEY,
    )
    .await;
    let w1_connection = create_parallel_connection(
        client,
        &base,
        "Verification Worker One Conn",
        &gateway,
        "openai_responses",
        "bearer",
        W1_KEY,
    )
    .await;
    let w2_connection = create_parallel_connection(
        client,
        &base,
        "Verification Worker Two Conn",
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
                "Verification Lead",
                LEAD_MODEL,
                &lead_connection.0,
                "lead_ROLE_ONLY",
            ),
            (
                "w1",
                "Verification Worker One",
                W1_MODEL,
                &w1_connection.0,
                "w1_ROLE_ONLY",
            ),
            (
                "w2",
                "Verification Worker Two",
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
    VerificationFixture {
        workspace,
        data,
        base,
        provider,
        lead_connection,
        w1_connection,
        w2_connection,
        head,
    }
}

/// Assert the shared VerificationSpec fields match, ignoring target ordering.
fn assert_spec_matches(actual: &Value, expected: &Value) {
    assert_eq!(actual["scope"], expected["scope"], "{actual}");
    let actual_targets: BTreeSet<&str> = actual["targets"]
        .as_array()
        .unwrap_or_else(|| panic!("missing targets: {actual}"))
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let expected_targets: BTreeSet<&str> = expected["targets"]
        .as_array()
        .expect("expected targets")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(actual_targets, expected_targets, "{actual}");
    assert_eq!(actual["reason"], expected["reason"], "{actual}");
    match expected.get("regression") {
        Some(regression) if !regression.is_null() => {
            let actual_regression = &actual["regression"];
            for field in ["case_id", "worker_id", "expected", "path", "name"] {
                assert_eq!(
                    actual_regression[field], regression[field],
                    "regression {field} mismatch: {actual}"
                );
            }
            assert_eq!(
                actual_regression["new_file"], regression["new_file"],
                "regression new_file mismatch: {actual}"
            );
        }
        _ => assert!(
            actual.get("regression").is_none_or(Value::is_null),
            "targeted spec must not claim a regression case: {actual}"
        ),
    }
}

fn value_contains_u64(value: &Value, needle: u64) -> bool {
    match value {
        Value::Number(number) => number.as_u64() == Some(needle),
        Value::Array(items) => items.iter().any(|item| value_contains_u64(item, needle)),
        Value::Object(map) => map.values().any(|item| value_contains_u64(item, needle)),
        _ => false,
    }
}

async fn patch_json(client: &Client, url: String, body: Value) -> (StatusCode, Value) {
    let origin = origin_of(&url);
    let response = client
        .patch(url)
        .header("Origin", origin)
        .json(&body)
        .send()
        .await
        .unwrap();
    let status = response.status();
    let value = response.json().await.unwrap_or(Value::Null);
    (status, value)
}

async fn get_plan(client: &Client, base: &str, session_id: &str) -> Value {
    let (status, plan) = get_json(client, format!("{base}/api/sessions/{session_id}/plan")).await;
    assert_eq!(status, StatusCode::OK, "{plan}");
    plan
}

async fn wait_plan_awaiting_review(client: &Client, base: &str, session_id: &str) -> Value {
    let url = format!("{base}/api/sessions/{session_id}/plan");
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let (status, plan) = get_json(client, url.clone()).await;
            if status == StatusCode::NOT_FOUND {
                tokio::time::sleep(Duration::from_millis(25)).await;
                continue;
            }
            assert_eq!(status, StatusCode::OK, "{plan}");
            let state = plan["status"].as_str().unwrap_or_default();
            if state == "awaiting_review" {
                return plan;
            }
            assert!(
                !matches!(state, "failed" | "cancelled" | "expired" | "invalidated"),
                "plan ended before review: {plan}"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("plan review timeout")
}

async fn patch_plan_verification(
    client: &Client,
    base: &str,
    session_id: &str,
    revision: u64,
    assignments: Value,
    verification: Value,
) -> (StatusCode, Value) {
    patch_json(
        client,
        format!("{base}/api/sessions/{session_id}/plan"),
        json!({
            "revision": revision,
            "assignments": assignments,
            "verification": verification
        }),
    )
    .await
}

async fn approve_plan(
    client: &Client,
    base: &str,
    session_id: &str,
    revision: u64,
    idempotency_key: &str,
) -> (StatusCode, Value) {
    post_json(
        client,
        format!("{base}/api/sessions/{session_id}/plan/approve"),
        json!({"revision": revision, "idempotency_key": idempotency_key}),
    )
    .await
}

async fn create_review_session(client: &Client, base: &str, request: Value) -> (StatusCode, Value) {
    post_json(client, format!("{base}/api/sessions"), request).await
}

fn assert_no_worker_calls(fixture: &VerificationFixture) {
    let requests = fixture.provider.snapshot();
    assert!(
        requests.iter().all(|request| {
            request.body["model"].as_str() != Some(W1_MODEL)
                && request.body["model"].as_str() != Some(W2_MODEL)
        }),
        "workers must not be called before approval: {requests:?}"
    );
}

/// Send one valid regression plan through approval and wait for execution.
async fn run_regression_session(
    client: &Client,
    fixture: &VerificationFixture,
    label: &str,
) -> (String, Value, u64) {
    let (status, created) = create_review_session(
        client,
        &fixture.base,
        fixture.request(VERIFICATION_TASK, Some("regression")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let plan_session = created["id"].as_str().expect("session id").to_owned();
    let plan = wait_plan_awaiting_review(client, &fixture.base, &plan_session).await;
    let revision = plan["revision"].as_u64().expect("plan revision");
    let (status, approved) = approve_plan(
        client,
        &fixture.base,
        &plan_session,
        revision,
        &format!("{label}-approve"),
    )
    .await;
    assert!(status.is_success(), "{status} {approved}");
    let execution_id = approved["execution_id"]
        .as_str()
        .expect("execution id")
        .to_owned();
    let done = wait_session(client, &fixture.base, &execution_id).await;
    (execution_id, done, revision)
}

#[tokio::test]
async fn verification_060_regression_good_reproduces_fixes_and_applies() {
    let client = Client::new();
    let fixture = setup_verification_fixture(
        &client,
        "verification-060-good",
        VerificationScenario::GoodRegression,
    )
    .await;
    let (status, created) = create_review_session(
        &client,
        &fixture.base,
        fixture.request(VERIFICATION_TASK, Some("regression")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let plan_session = created["id"].as_str().expect("session id").to_owned();
    let plan = wait_plan_awaiting_review(&client, &fixture.base, &plan_session).await;
    assert_eq!(plan["status"], "awaiting_review", "{plan}");
    assert_spec_matches(&plan["verification"], &regression_spec());
    assert_no_worker_calls(&fixture);

    // The lead planner request was captured with the task marker, proving the
    // top-level verification spec comes from the lead's planning response.
    let requests = fixture.provider.snapshot();
    assert!(
        requests.iter().any(|request| {
            request.body["model"].as_str() == Some(LEAD_MODEL)
                && request.raw.contains(VERIFICATION_TASK)
                && request.raw.contains("Workers to assign")
        }),
        "missing lead planning request: {requests:?}"
    );

    let revision = plan["revision"].as_u64().expect("plan revision");
    let (status, approved) = approve_plan(
        &client,
        &fixture.base,
        &plan_session,
        revision,
        "verification-060-good-approve",
    )
    .await;
    assert!(status.is_success(), "{status} {approved}");
    let execution_id = approved["execution_id"]
        .as_str()
        .expect("execution id")
        .to_owned();
    let done = wait_session(&client, &fixture.base, &execution_id).await;
    assert_eq!(done["status"], "completed", "{done}");
    fixture.assert_sentinel_not_run();
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join("shipping.js")).unwrap(),
        SHIPPING_SOURCE
    );
    assert!(
        !fixture.workspace.join(REGRESSION_PATH).exists(),
        "candidate files must not touch the project before apply"
    );

    let changes_url = format!("{}/api/sessions/{}/changes", fixture.base, execution_id);
    let (status, changes) = get_json(&client, changes_url.clone()).await;
    assert_eq!(status, StatusCode::OK, "{changes}");
    assert_eq!(changes["status"], "review_ready", "{changes}");
    assert_eq!(changes["base_commit"], fixture.head.as_str(), "{changes}");
    let verification = &changes["verification"];
    assert_spec_matches(&verification["spec"], &regression_spec());
    assert_eq!(
        verification["outcome"], "fixed",
        "the regression must reproduce on the old commit and pass on the candidate: {changes}"
    );
    assert_eq!(verification["before"], "assertion_failed", "{changes}");
    assert_eq!(verification["after"], "passed", "{changes}");
    assert_eq!(verification["protected_passed"], true, "{changes}");
    assert!(
        verification["elapsed_ms"].is_u64(),
        "elapsed_ms must be reported: {changes}"
    );
    assert!(
        verification["test_digest"]
            .as_str()
            .is_some_and(|digest| !digest.is_empty()),
        "test_digest must identify the exact regression test: {changes}"
    );
    assert!(verification["detail"].is_string(), "{changes}");
    assert!(
        changes["blocked_reasons"]
            .as_array()
            .expect("blocked reasons")
            .is_empty(),
        "{changes}"
    );

    let fingerprint = changes["fingerprint"]
        .as_str()
        .expect("candidate fingerprint")
        .to_owned();
    assert!(!fingerprint.is_empty(), "{changes}");
    let (status, applied) = post_json(
        &client,
        format!("{}/api/sessions/{}/apply", fixture.base, execution_id),
        json!({"fingerprint": fingerprint}),
    )
    .await;
    assert!(status.is_success(), "apply failed: {status} {applied}");
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join("shipping.js")).unwrap(),
        SHIPPING_FIXED
    );
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join(REGRESSION_PATH)).unwrap(),
        GOOD_REGRESSION_TEST
    );
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join(".env")).unwrap(),
        FILE_SECRET
    );
    fixture.assert_sentinel_not_run();

    for request in fixture.provider.snapshot() {
        for secret in [LEAD_KEY, W1_KEY, W2_KEY, "VERIFICATION_FILE_SECRET"] {
            assert!(
                !request.raw.contains(secret),
                "request leaked {secret}: {}",
                request.raw
            );
        }
    }
}

#[tokio::test]
async fn verification_060_regression_false_green_is_not_reproduced_and_apply_denied() {
    let client = Client::new();
    let fixture = setup_verification_fixture(
        &client,
        "verification-060-false-green",
        VerificationScenario::FalseGreen,
    )
    .await;
    let (execution_id, done, _) =
        run_regression_session(&client, &fixture, "verification-060-false-green").await;
    assert!(
        matches!(done["status"].as_str(), Some("completed" | "failed")),
        "false-green run must reach a terminal status to review: {done}"
    );
    fixture.assert_sentinel_not_run();

    let changes_url = format!("{}/api/sessions/{execution_id}/changes", fixture.base);
    let (status, changes) = get_json(&client, changes_url.clone()).await;
    assert_eq!(status, StatusCode::OK, "{changes}");
    let verification = &changes["verification"];
    assert_spec_matches(&verification["spec"], &regression_spec());
    assert_eq!(
        verification["outcome"], "not_reproduced",
        "a test that passes on the old commit cannot prove the fix: {changes}"
    );
    assert_eq!(verification["before"], "passed", "{changes}");
    assert_eq!(verification["after"], "passed", "{changes}");
    assert_eq!(verification["protected_passed"], true, "{changes}");
    assert!(
        changes["blocked_reasons"]
            .as_array()
            .is_some_and(|reasons| !reasons.is_empty()),
        "missing regression proof must block apply: {changes}"
    );
    let fingerprint = changes["fingerprint"]
        .as_str()
        .expect("candidate fingerprint")
        .to_owned();
    assert!(!fingerprint.is_empty(), "{changes}");

    // Directly calling apply with the reviewed fingerprint must not bypass
    // the missing approval proof.
    let (apply_status, apply_payload) = post_json(
        &client,
        format!("{}/api/sessions/{execution_id}/apply", fixture.base),
        json!({"fingerprint": fingerprint}),
    )
    .await;
    assert!(
        is_error(apply_status, &apply_payload),
        "direct apply bypass must be denied: {apply_status} {apply_payload}"
    );
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join("shipping.js")).unwrap(),
        SHIPPING_SOURCE
    );
    assert!(
        !fixture.workspace.join(REGRESSION_PATH).exists(),
        "denied apply must not write the candidate regression file"
    );
    fixture.assert_sentinel_not_run();
}

#[tokio::test]
async fn verification_060_scope_validation_rejects_invalid_edits_and_stale_revisions() {
    let client = Client::new();
    let fixture = setup_verification_fixture(
        &client,
        "verification-060-scope",
        VerificationScenario::GoodRegression,
    )
    .await;
    let (status, created) = create_review_session(
        &client,
        &fixture.base,
        fixture.request(VERIFICATION_TASK, Some("regression")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let plan_session = created["id"].as_str().expect("session id").to_owned();
    let plan = wait_plan_awaiting_review(&client, &fixture.base, &plan_session).await;
    let revision = plan["revision"].as_u64().expect("plan revision");
    let assignments = plan["assignments"].clone();
    let original_spec = plan["verification"].clone();
    assert_spec_matches(&original_spec, &regression_spec());
    let calls_before_edits = fixture.provider.len();

    let mut invalid_cases: Vec<(&str, Value)> = Vec::new();
    let mut spec = original_spec.clone();
    spec["scope"] = json!("suite");
    invalid_cases.push((
        "suite scope without confirmation on a regression plan",
        spec,
    ));
    let mut spec = original_spec.clone();
    spec["scope"] = json!("everything");
    invalid_cases.push(("unsupported verification scope", spec));
    let mut spec = original_spec.clone();
    spec.as_object_mut().unwrap().remove("regression");
    invalid_cases.push(("missing regression case on a regression mode plan", spec));
    let mut spec = original_spec.clone();
    spec["regression"]["worker_id"] = json!("ghost");
    invalid_cases.push(("regression worker outside the team", spec));

    for (label, bad_spec) in invalid_cases {
        let (status, payload) = patch_plan_verification(
            &client,
            &fixture.base,
            &plan_session,
            revision,
            assignments.clone(),
            bad_spec,
        )
        .await;
        assert!(
            is_error(status, &payload),
            "{label} must be rejected: {status} {payload}"
        );
        let current = get_plan(&client, &fixture.base, &plan_session).await;
        assert_eq!(
            current["revision"].as_u64(),
            Some(revision),
            "{label} must not advance the revision: {current}"
        );
        assert_eq!(
            current["verification"], original_spec,
            "{label} must not change the saved verification: {current}"
        );
    }
    assert_eq!(
        fixture.provider.len(),
        calls_before_edits,
        "rejected verification edits must not call the provider"
    );

    // A valid verification edit saves and increments the plan revision.
    let mut edited_spec = original_spec.clone();
    edited_spec["reason"] = json!("Updated verification scope reason.");
    let (status, patched) = patch_plan_verification(
        &client,
        &fixture.base,
        &plan_session,
        revision,
        assignments.clone(),
        edited_spec.clone(),
    )
    .await;
    assert!(status.is_success(), "{status} {patched}");
    let current_revision = patched["revision"].as_u64().expect("updated revision");
    assert!(current_revision > revision, "{patched}");
    assert_eq!(patched["verification"], edited_spec, "{patched}");
    let saved = get_plan(&client, &fixture.base, &plan_session).await;
    assert_eq!(
        saved["revision"].as_u64(),
        Some(current_revision),
        "{saved}"
    );
    assert_eq!(saved["verification"], edited_spec, "{saved}");

    // A stale edit using the old revision is rejected and changes nothing.
    let mut stale_spec = original_spec.clone();
    stale_spec["reason"] = json!("Stale verification scope reason.");
    let (status, stale) = patch_plan_verification(
        &client,
        &fixture.base,
        &plan_session,
        revision,
        assignments,
        stale_spec,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");
    assert!(
        value_contains_u64(&stale, current_revision),
        "stale PATCH must expose the current revision {current_revision}: {stale}"
    );
    let after_stale = get_plan(&client, &fixture.base, &plan_session).await;
    assert_eq!(
        after_stale["revision"].as_u64(),
        Some(current_revision),
        "{after_stale}"
    );
    assert_eq!(after_stale["verification"], edited_spec, "{after_stale}");
    assert_eq!(
        fixture.provider.len(),
        calls_before_edits,
        "stale verification edit must not call the provider"
    );
}

#[tokio::test]
async fn verification_060_invalid_targets_are_rejected_and_never_executed() {
    let client = Client::new();
    let fixture = setup_verification_fixture(
        &client,
        "verification-060-target-validation",
        VerificationScenario::GoodRegression,
    )
    .await;
    let (status, created) = create_review_session(
        &client,
        &fixture.base,
        fixture.request(VERIFICATION_TASK, Some("regression")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let plan_session = created["id"].as_str().expect("session id").to_owned();
    let plan = wait_plan_awaiting_review(&client, &fixture.base, &plan_session).await;
    assert_spec_matches(&plan["verification"], &regression_spec());
    let calls_before = fixture.provider.len();

    let mut invalid_targets: Vec<(&str, Value)> = Vec::new();
    for (label, bad_target) in [
        ("absolute target", "/outside.test.js"),
        ("traversal target", "../outside.test.js"),
        ("wildcard target", "*.test.js"),
        ("source file target", "shipping.js"),
        ("missing unapproved test target", "ghost.test.js"),
    ] {
        let mut spec = regression_spec();
        spec["targets"]
            .as_array_mut()
            .expect("targets")
            .push(json!(bad_target));
        invalid_targets.push((label, spec));
    }
    let mut spec = regression_spec();
    spec["regression"]["path"] = json!("other.regression.test.js");
    invalid_targets.push(("regression path missing from targets", spec));
    let mut spec = regression_spec();
    spec["regression"]["path"] = json!("../outside.test.js");
    spec["targets"]
        .as_array_mut()
        .expect("targets")
        .push(json!("../outside.test.js"));
    invalid_targets.push(("regression path traversal", spec));

    for (index, (label, bad_spec)) in invalid_targets.into_iter().enumerate() {
        let plan = get_plan(&client, &fixture.base, &plan_session).await;
        assert_eq!(plan["status"], "awaiting_review", "{label}: {plan}");
        let revision = plan["revision"].as_u64().expect("plan revision");
        let (patch_status, patched) = patch_plan_verification(
            &client,
            &fixture.base,
            &plan_session,
            revision,
            plan["assignments"].clone(),
            bad_spec,
        )
        .await;
        if patch_status.is_success() {
            // Target path safety and existence are validated before approval;
            // the invalid plan stays awaiting review and never dispatches.
            let bad_revision = patched["revision"].as_u64().expect("edited revision");
            let (approve_status, approved) = approve_plan(
                &client,
                &fixture.base,
                &plan_session,
                bad_revision,
                &format!("verification-060-invalid-target-{index}"),
            )
            .await;
            assert!(
                is_error(approve_status, &approved),
                "{label} must not be approved: {approve_status} {approved}"
            );
            let still_waiting = get_plan(&client, &fixture.base, &plan_session).await;
            assert_eq!(
                still_waiting["status"], "awaiting_review",
                "{label}: {still_waiting}"
            );
            // Restore the valid plan so the next invalid case starts cleanly.
            let (restore_status, restored) = patch_plan_verification(
                &client,
                &fixture.base,
                &plan_session,
                bad_revision,
                still_waiting["assignments"].clone(),
                regression_spec(),
            )
            .await;
            assert!(
                restore_status.is_success(),
                "{label} restore failed: {restore_status} {restored}"
            );
        } else {
            assert!(
                is_error(patch_status, &patched),
                "{label} must be rejected: {patch_status} {patched}"
            );
            let unchanged = get_plan(&client, &fixture.base, &plan_session).await;
            assert_eq!(
                unchanged["revision"].as_u64(),
                Some(revision),
                "{label}: {unchanged}"
            );
        }
    }
    assert_no_worker_calls(&fixture);
    assert_eq!(
        fixture.provider.len(),
        calls_before,
        "invalid targets must never dispatch workers or extra provider calls"
    );
    fixture.assert_sentinel_not_run();
}

#[tokio::test]
async fn verification_060_targeted_runs_only_selected_tests_without_sentinel() {
    let client = Client::new();
    let fixture = setup_verification_fixture(
        &client,
        "verification-060-targeted",
        VerificationScenario::Targeted,
    )
    .await;
    let (status, created) = create_review_session(
        &client,
        &fixture.base,
        fixture.request(VERIFICATION_TASK, Some("targeted")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let plan_session = created["id"].as_str().expect("session id").to_owned();
    let plan = wait_plan_awaiting_review(&client, &fixture.base, &plan_session).await;
    assert_spec_matches(&plan["verification"], &targeted_spec());
    let revision = plan["revision"].as_u64().expect("plan revision");
    let assignments = plan["assignments"].clone();
    let original_spec = plan["verification"].clone();
    let calls_before = fixture.provider.len();

    // A targeted plan cannot be widened to the suite scope through PATCH.
    let mut widened = original_spec.clone();
    widened["scope"] = json!("suite");
    widened["targets"] = json!([BASE_TEST_PATH, SENTINEL_PATH]);
    let (status, rejected) = patch_plan_verification(
        &client,
        &fixture.base,
        &plan_session,
        revision,
        assignments,
        widened,
    )
    .await;
    assert!(
        is_error(status, &rejected),
        "targeted plan must not widen to suite scope: {status} {rejected}"
    );
    let unchanged = get_plan(&client, &fixture.base, &plan_session).await;
    assert_eq!(
        unchanged["revision"].as_u64(),
        Some(revision),
        "{unchanged}"
    );
    assert_eq!(unchanged["verification"], original_spec, "{unchanged}");
    assert_eq!(fixture.provider.len(), calls_before);

    let (status, approved) = approve_plan(
        &client,
        &fixture.base,
        &plan_session,
        revision,
        "verification-060-targeted-approve",
    )
    .await;
    assert!(status.is_success(), "{status} {approved}");
    let execution_id = approved["execution_id"]
        .as_str()
        .expect("execution id")
        .to_owned();
    let done = wait_session(&client, &fixture.base, &execution_id).await;
    assert_eq!(done["status"], "completed", "{done}");
    fixture.assert_sentinel_not_run();
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join("shipping.js")).unwrap(),
        SHIPPING_SOURCE
    );

    let (status, changes) = get_json(
        &client,
        format!("{}/api/sessions/{}/changes", fixture.base, execution_id),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{changes}");
    assert_eq!(changes["status"], "review_ready", "{changes}");
    let verification = &changes["verification"];
    assert_spec_matches(&verification["spec"], &targeted_spec());
    assert_eq!(verification["outcome"], "target_passed", "{changes}");
    assert_eq!(verification["before"], "not_run", "{changes}");
    assert_eq!(verification["after"], "passed", "{changes}");
    assert_eq!(verification["protected_passed"], true, "{changes}");
    assert!(
        verification["test_digest"]
            .as_str()
            .is_some_and(|digest| !digest.is_empty()),
        "{changes}"
    );
    assert!(
        changes["blocked_reasons"]
            .as_array()
            .expect("blocked reasons")
            .is_empty(),
        "{changes}"
    );

    let fingerprint = changes["fingerprint"]
        .as_str()
        .expect("candidate fingerprint")
        .to_owned();
    let (status, applied) = post_json(
        &client,
        format!("{}/api/sessions/{}/apply", fixture.base, execution_id),
        json!({"fingerprint": fingerprint}),
    )
    .await;
    assert!(status.is_success(), "apply failed: {status} {applied}");
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join("shipping.js")).unwrap(),
        SHIPPING_FIXED
    );
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join("cart.js")).unwrap(),
        CART_FIXED
    );
    fixture.assert_sentinel_not_run();
}

/// Rechecking a targeted candidate re-runs only the approved test files on the
/// same fingerprint. It must not call any model, must not widen to the full
/// suite (the sentinel never runs), and must replay the stored result for the
/// same idempotency key without re-running verification.
#[tokio::test]
async fn verification_060_targeted_recheck_replays_idempotently_without_model_calls() {
    let client = Client::new();
    let fixture = setup_verification_fixture(
        &client,
        "verification-060-targeted-recheck",
        VerificationScenario::Targeted,
    )
    .await;
    let (status, created) = create_review_session(
        &client,
        &fixture.base,
        fixture.request(VERIFICATION_TASK, Some("targeted")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let plan_session = created["id"].as_str().expect("session id").to_owned();
    let plan = wait_plan_awaiting_review(&client, &fixture.base, &plan_session).await;
    assert_spec_matches(&plan["verification"], &targeted_spec());
    let revision = plan["revision"].as_u64().expect("plan revision");
    let (status, approved) = approve_plan(
        &client,
        &fixture.base,
        &plan_session,
        revision,
        "verification-060-targeted-recheck-approve",
    )
    .await;
    assert!(status.is_success(), "{status} {approved}");
    let execution_id = approved["execution_id"]
        .as_str()
        .expect("execution id")
        .to_owned();
    let done = wait_session(&client, &fixture.base, &execution_id).await;
    assert_eq!(done["status"], "completed", "{done}");

    let changes_url = format!("{}/api/sessions/{}/changes", fixture.base, execution_id);
    let (status, changes) = get_json(&client, changes_url.clone()).await;
    assert_eq!(status, StatusCode::OK, "{changes}");
    assert_eq!(changes["status"], "review_ready", "{changes}");
    assert_eq!(
        changes["verification"]["outcome"], "target_passed",
        "{changes}"
    );
    let fingerprint = changes["fingerprint"]
        .as_str()
        .expect("candidate fingerprint")
        .to_owned();
    assert!(!fingerprint.is_empty(), "{changes}");
    let model_calls_before = fixture.provider.len();
    let budget_calls_before = done["budget"]["calls"].as_u64();

    // The plan revision is read through the linked execution id; GET has no
    // side effects and recheck must match the approved revision exactly.
    let plan_view = get_plan(&client, &fixture.base, &execution_id).await;
    let recheck_revision = plan_view["revision"]
        .as_u64()
        .expect("approved plan revision");
    let recheck_body = json!({
        "revision": recheck_revision,
        "fingerprint": fingerprint,
        "idempotency_key": "verification-060-targeted-recheck",
    });
    let recheck_url = format!("{}/api/sessions/{}/recheck", fixture.base, execution_id);
    let (status, first) = post_json(&client, recheck_url.clone(), recheck_body.clone()).await;
    assert!(status.is_success(), "recheck failed: {status} {first}");
    assert_eq!(first["status"], "review_ready", "{first}");
    assert_eq!(first["fingerprint"], fingerprint.as_str(), "{first}");
    let report = &first["verification"];
    assert_spec_matches(&report["spec"], &targeted_spec());
    assert_eq!(report["outcome"], "target_passed", "{first}");
    assert_eq!(report["before"], "not_run", "{first}");
    assert_eq!(report["after"], "passed", "{first}");
    assert_eq!(report["protected_passed"], true, "{first}");
    assert!(
        report["test_digest"]
            .as_str()
            .is_some_and(|digest| !digest.is_empty()),
        "{first}"
    );
    assert!(
        first["blocked_reasons"]
            .as_array()
            .expect("blocked reasons")
            .is_empty(),
        "{first}"
    );
    fixture.assert_sentinel_not_run();

    // Targeted recheck stays inside the approved targets and adds no model
    // calls: both the provider request count and the session call count match.
    assert_eq!(
        fixture.provider.len(),
        model_calls_before,
        "targeted recheck must not call any model"
    );
    let session_url = format!("{}/api/sessions/{}", fixture.base, execution_id);
    let (status, after_first) = get_json(&client, session_url.clone()).await;
    assert_eq!(status, StatusCode::OK, "{after_first}");
    assert_eq!(
        after_first["budget"]["calls"].as_u64(),
        budget_calls_before,
        "recheck must not change the recorded model call count: {after_first}"
    );

    // Repeating the same idempotency key returns the stored report verbatim
    // (including its recorded elapsed time) instead of running tests again.
    let (status, replay) = post_json(&client, recheck_url, recheck_body).await;
    assert!(
        status.is_success(),
        "replayed recheck failed: {status} {replay}"
    );
    assert_eq!(replay["status"], "review_ready", "{replay}");
    assert_eq!(replay["fingerprint"], fingerprint.as_str(), "{replay}");
    assert_eq!(
        replay["verification"], first["verification"],
        "same-key replay must return the cached verification report: {replay}"
    );
    assert_eq!(
        fixture.provider.len(),
        model_calls_before,
        "replayed recheck must not call any model"
    );
    let (status, after_replay) = get_json(&client, session_url).await;
    assert_eq!(status, StatusCode::OK, "{after_replay}");
    assert_eq!(
        after_replay["budget"]["calls"].as_u64(),
        budget_calls_before,
        "same-key replay must not change the recorded model call count: {after_replay}"
    );
    fixture.assert_sentinel_not_run();

    // Recheck leaves the project folder untouched and applies nothing.
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join("shipping.js")).unwrap(),
        SHIPPING_SOURCE
    );
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join("cart.js")).unwrap(),
        CART_SOURCE
    );
    assert!(!fixture.workspace.join(SENTINEL_MARKER).exists());
}

#[tokio::test]
async fn verification_060_ordinary_full_suite_requires_explicit_confirmation() {
    let client = Client::new();
    let fixture = setup_verification_fixture(
        &client,
        "verification-060-confirm",
        VerificationScenario::GoodRegression,
    )
    .await;

    // A legacy ordinary review request without confirmation must stop before
    // any provider call or plan preparation.
    let (legacy_status, legacy) = create_review_session(
        &client,
        &fixture.base,
        fixture.request(VERIFICATION_TASK, None),
    )
    .await;
    assert!(
        is_error(legacy_status, &legacy),
        "ordinary full suite requires full_suite_confirmed: {legacy_status} {legacy}"
    );
    let mut declined = fixture.request(VERIFICATION_TASK, None);
    declined["full_suite_confirmed"] = json!(false);
    let (status, payload) = create_review_session(&client, &fixture.base, declined).await;
    assert!(
        is_error(status, &payload),
        "declined full suite confirmation must be rejected: {status} {payload}"
    );

    // A direct ordinary full-suite request without a review plan also needs
    // explicit confirmation.
    let mut direct = fixture.request(VERIFICATION_TASK, None);
    direct["review_plan"] = json!(false);
    let (status, payload) = create_review_session(&client, &fixture.base, direct).await;
    assert!(
        is_error(status, &payload),
        "direct ordinary full suite requires full_suite_confirmed: {status} {payload}"
    );

    // Regression mode is Node only and rejects unknown verification modes.
    let mut cargo_regression = fixture.request(VERIFICATION_TASK, Some("regression"));
    cargo_regression["delivery"]["suite"] = json!("cargo");
    let (status, payload) = create_review_session(&client, &fixture.base, cargo_regression).await;
    assert!(
        is_error(status, &payload),
        "regression mode is Node only: {status} {payload}"
    );
    let unknown_mode = fixture.request(VERIFICATION_TASK, Some("full"));
    let (status, payload) = create_review_session(&client, &fixture.base, unknown_mode).await;
    assert!(
        is_error(status, &payload),
        "unknown verification mode must be rejected: {status} {payload}"
    );

    assert_eq!(
        fixture.provider.len(),
        0,
        "rejected full-suite and mode requests must make no provider call"
    );
    fixture.assert_sentinel_not_run();
}

#[tokio::test]
async fn verification_060_candidate_edit_invalidates_proof_and_blocks_apply_and_recheck() {
    let client = Client::new();
    let fixture = setup_verification_fixture(
        &client,
        "verification-060-stale-candidate",
        VerificationScenario::GoodRegression,
    )
    .await;
    let (execution_id, done, _) =
        run_regression_session(&client, &fixture, "verification-060-stale-candidate").await;
    assert_eq!(done["status"], "completed", "{done}");

    let (status, changes) = get_json(
        &client,
        format!("{}/api/sessions/{}/changes", fixture.base, execution_id),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{changes}");
    assert_eq!(changes["verification"]["outcome"], "fixed", "{changes}");
    let fingerprint = changes["fingerprint"]
        .as_str()
        .expect("candidate fingerprint")
        .to_owned();

    // Change one candidate file after proof was recorded.
    let worktrees = fixture.data.join("workspaces").join("worktrees");
    let candidate = std::fs::read_dir(&worktrees)
        .expect("read candidate worktrees")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.is_dir() && path.join("shipping.js").is_file())
        .expect("candidate worktree with shipping.js");
    let target = candidate.join("shipping.js");
    let current = std::fs::read_to_string(&target).expect("read candidate shipping.js");
    assert!(current.contains("n >= 100"), "{current}");
    std::fs::write(&target, format!("{current}\n// changed after proof\n")).unwrap();
    let calls_before = fixture.provider.len();

    // The old proof cannot be applied to the changed candidate.
    let (apply_status, apply_payload) = post_json(
        &client,
        format!("{}/api/sessions/{execution_id}/apply", fixture.base),
        json!({"fingerprint": fingerprint}),
    )
    .await;
    assert!(
        is_error(apply_status, &apply_payload),
        "apply after candidate change must fail: {apply_status} {apply_payload}"
    );
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join("shipping.js")).unwrap(),
        SHIPPING_SOURCE
    );

    // Recheck with a stale revision is a conflict and makes no new model calls.
    let plan_revision = get_plan(&client, &fixture.base, &execution_id).await["revision"]
        .as_u64()
        .unwrap_or(1);
    let (recheck_status, recheck_payload) = post_json(
        &client,
        format!("{}/api/sessions/{execution_id}/recheck", fixture.base),
        json!({
            "revision": plan_revision.saturating_add(1),
            "fingerprint": fingerprint,
            "idempotency_key": "verification-060-stale-recheck"
        }),
    )
    .await;
    assert!(
        is_error(recheck_status, &recheck_payload),
        "stale recheck must be rejected: {recheck_status} {recheck_payload}"
    );
    assert_eq!(
        fixture.provider.len(),
        calls_before,
        "stale recheck must not call the provider"
    );
}
