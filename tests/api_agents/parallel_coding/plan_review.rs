//! Plan review integration tests for P0-01 (review before dispatch) and P0-02
//! (restart recovery of a pending plan).
//!
//! These tests reuse the project-scope coding fixture and its deterministic
//! mock provider. Every provider request is captured, so each test can prove
//! that workers are never called before the user approves the saved plan and
//! that an approved plan executes exactly once.

use std::time::Duration;

use reqwest::Client;
use serde_json::{json, Value};

use super::super::{
    get_json, is_error, origin_of, post_json, spawn_desktop, wait_session, Captured, StatusCode,
    TestDir, LEAD_MODEL, SHIPPING_SOURCE, W1_MODEL, W2_MODEL,
};
use super::{
    copy_data_tree, git_stdout, setup_project_coding_fixture, ProjectCodingFixture,
    CODING_CART_SOURCE, CODING_FILE_SECRET, PROJECT_TASK, PROJECT_W1_TASK, PROJECT_W2_TASK,
};

const REVIEW_W1_TASK: &str = "PLAN_REVIEW_W1_TASK update the shipping fee boundary";
const REVIEW_W1_ACCEPTANCE: &str = "PLAN_REVIEW_W1_ACCEPTANCE fee(100) returns 0";
const REVIEW_W2_TASK: &str = "PLAN_REVIEW_W2_TASK update cart total and add a compatibility test";
const REVIEW_W2_ACCEPTANCE: &str =
    "PLAN_REVIEW_W2_ACCEPTANCE compatibility tests cover fee(100) and total(42)";

/// Build a project-scope parallel coding request that stops for plan review.
fn review_request(fixture: &ProjectCodingFixture, task: &str) -> Value {
    let mut request = fixture.session_request(task, 80);
    request["review_plan"] = json!(true);
    request
}

async fn create_review_session(client: &Client, base: &str, request: Value) -> String {
    let (status, created) = post_json(client, format!("{base}/api/sessions"), request).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    created["id"].as_str().expect("session id").to_owned()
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

/// Poll the plan endpoint until the planning phase stops for review.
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

/// Poll a review session until it reaches a terminal session status.
async fn wait_plan_session_done(client: &Client, base: &str, session_id: &str) -> Value {
    let url = format!("{base}/api/sessions/{session_id}");
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let (status, row) = get_json(client, url.clone()).await;
            assert_eq!(status, StatusCode::OK, "{row}");
            if matches!(
                row["status"].as_str(),
                Some("completed" | "failed" | "cancelled")
            ) {
                return row;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("session timeout")
}

fn assignment<'a>(plan: &'a Value, agent_id: &str) -> &'a Value {
    plan["assignments"]
        .as_array()
        .expect("plan assignments")
        .iter()
        .find(|item| item["agent_id"] == agent_id)
        .unwrap_or_else(|| panic!("missing assignment for {agent_id}: {plan}"))
}

fn assert_waiting_plan_shape(plan: &Value, session_id: &str) {
    assert_eq!(plan["session_id"], session_id, "{plan}");
    assert_eq!(plan["status"], "awaiting_review", "{plan}");
    assert!(
        plan["revision"]
            .as_u64()
            .is_some_and(|revision| revision >= 1),
        "{plan}"
    );
    let assignments = plan["assignments"].as_array().expect("plan assignments");
    assert_eq!(assignments.len(), 2, "{plan}");
    assert_eq!(assignment(plan, "w1")["task"], PROJECT_W1_TASK, "{plan}");
    assert_eq!(assignment(plan, "w2")["task"], PROJECT_W2_TASK, "{plan}");
    for agent_id in ["w1", "w2"] {
        let item = assignment(plan, agent_id);
        assert!(
            item.get("acceptance")
                .is_none_or(|value| value.is_null() || value.as_str().is_some()),
            "acceptance must be null or text before editing: {plan}"
        );
    }
    assert!(
        plan.get("execution_id").is_none_or(Value::is_null),
        "a waiting plan must not have an execution id: {plan}"
    );
}

fn edited_assignments() -> Value {
    json!([
        {
            "agent_id": "w1",
            "task": REVIEW_W1_TASK,
            "acceptance": REVIEW_W1_ACCEPTANCE
        },
        {
            "agent_id": "w2",
            "task": REVIEW_W2_TASK,
            "acceptance": REVIEW_W2_ACCEPTANCE
        }
    ])
}

async fn patch_assignments(
    client: &Client,
    base: &str,
    session_id: &str,
    revision: u64,
    assignments: Value,
) -> (StatusCode, Value) {
    patch_json(
        client,
        format!("{base}/api/sessions/{session_id}/plan"),
        json!({"revision": revision, "assignments": assignments}),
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

fn calls_for<'a>(requests: &'a [Captured], model: &str) -> Vec<&'a Captured> {
    requests
        .iter()
        .filter(|request| request.body["model"].as_str() == Some(model))
        .collect()
}

/// Prompt marker used by project-scope worker file selection requests.
const WORKER_SELECTION_MARKER: &str = "selecting project files";
/// Prompt heading used by both project-scope and manual worker patch requests.
const WORKER_PATCH_MARKER: &str = "## Patch instructions";

fn assert_no_worker_calls(fixture: &ProjectCodingFixture) {
    let requests = fixture.provider.snapshot();
    let workers: Vec<&str> = requests
        .iter()
        .filter_map(|request| match request.body["model"].as_str() {
            Some(model) if model == W1_MODEL || model == W2_MODEL => Some(model),
            _ => None,
        })
        .collect();
    assert!(
        workers.is_empty(),
        "workers must not be called before approval: called models {workers:?}"
    );
}

/// Worker patch prompts are issued once per worker for one execution.
fn assert_single_worker_execution(requests: &[Captured]) {
    for (model, worker) in [(W1_MODEL, "w1"), (W2_MODEL, "w2")] {
        let patch_calls = calls_for(requests, model)
            .into_iter()
            .filter(|request| {
                // Selection requests are exploration turns; every remaining
                // worker request must be the real edit patch prompt.
                !request.raw.contains(WORKER_SELECTION_MARKER)
                    && request.raw.contains(WORKER_PATCH_MARKER)
            })
            .count();
        assert_eq!(
            patch_calls, 1,
            "worker {worker} patch prompt must run exactly once (got {patch_calls})"
        );
    }
}

/// Validate an approval response and return its execution session id.
fn approved_execution_id(approved: &Value, session_id: &str) -> String {
    assert_eq!(approved["session_id"], session_id, "{approved}");
    assert!(
        matches!(
            approved["status"].as_str(),
            Some("starting" | "running" | "approved")
        ),
        "approval must record an active execution: {approved}"
    );
    let execution_id = approved["execution_id"]
        .as_str()
        .expect("approve must return an execution id");
    assert!(!execution_id.is_empty(), "{approved}");
    assert_ne!(execution_id, session_id, "{approved}");
    execution_id.to_owned()
}

/// Assert the final candidate exposes the real merged file-to-contributor map.
async fn assert_execution_attribution(client: &Client, base: &str, session_id: &str) {
    let (status, changes) =
        get_json(client, format!("{base}/api/sessions/{session_id}/changes")).await;
    assert_eq!(status, StatusCode::OK, "{changes}");
    assert_eq!(
        changes["attribution"]["contributors"],
        json!({
            "shipping.js": ["w1"],
            "cart.js": ["w2"],
            "extra.js": ["w2"]
        }),
        "unexpected attribution mapping: {changes}"
    );
}

fn value_contains_u64(value: &Value, needle: u64) -> bool {
    match value {
        Value::Number(number) => number.as_u64() == Some(needle),
        Value::Array(items) => items.iter().any(|item| value_contains_u64(item, needle)),
        Value::Object(map) => map.values().any(|item| value_contains_u64(item, needle)),
        _ => false,
    }
}

#[tokio::test]
async fn parallel_coding_plan_review_restart_and_approval_keep_worker_calls_zero_before_approval() {
    let client = Client::new();
    let fixture = setup_project_coding_fixture(&client, "plan-review-restart").await;
    let session_id = create_review_session(
        &client,
        &fixture.base,
        review_request(&fixture, PROJECT_TASK),
    )
    .await;
    let plan = wait_plan_awaiting_review(&client, &fixture.base, &session_id).await;
    assert_waiting_plan_shape(&plan, &session_id);
    assert_no_worker_calls(&fixture);

    // Reading the plan must be side-effect free and must not emit worker work.
    let calls_before_restart = fixture.provider.snapshot().len();
    let fetched = get_plan(&client, &fixture.base, &session_id).await;
    assert_eq!(fetched["status"], plan["status"], "{fetched}");
    assert_eq!(fetched["revision"], plan["revision"], "{fetched}");
    assert_eq!(fetched["assignments"], plan["assignments"], "{fetched}");
    let (status, session) = get_json(
        &client,
        format!("{}/api/sessions/{session_id}", fixture.base),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{session}");
    assert!(
        session.get("delivery").is_none_or(Value::is_null),
        "planning parent must not expose a verified delivery: {session}"
    );
    let events = session["events"].as_array().expect("session events");
    assert!(
        events
            .iter()
            .all(|event| event["type"] != "parallel" || event["phase"] != "worker"),
        "waiting plan must not queue worker events: {session}"
    );
    assert_eq!(
        fixture.provider.snapshot().len(),
        calls_before_restart,
        "reading the plan must not call the provider"
    );

    // Allow the durable plan checkpoint to settle before copying the data dir.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let restarted_data = TestDir::new("plan-review-restart-copy");
    copy_data_tree(&fixture._data, &restarted_data);
    let restarted_base = spawn_desktop(&fixture.workspace, &restarted_data).await;

    let restored = get_plan(&client, &restarted_base, &session_id).await;
    assert_eq!(restored["session_id"], session_id.as_str(), "{restored}");
    assert_eq!(restored["status"], "awaiting_review", "{restored}");
    assert_eq!(restored["revision"], plan["revision"], "{restored}");
    assert_eq!(restored["assignments"], plan["assignments"], "{restored}");
    assert_eq!(
        fixture.provider.snapshot().len(),
        calls_before_restart,
        "restart and plan loading must not call the provider"
    );
    assert_no_worker_calls(&fixture);

    let revision = restored["revision"].as_u64().expect("plan revision");
    let (status, approved) = approve_plan(
        &client,
        &restarted_base,
        &session_id,
        revision,
        "plan-review-restart-approve",
    )
    .await;
    assert!(status.is_success(), "{status} {approved}");
    let execution_id = approved_execution_id(&approved, &session_id);
    assert_eq!(approved["revision"].as_u64(), Some(revision), "{approved}");
    assert_eq!(
        approved["assignments"], restored["assignments"],
        "{approved}"
    );

    // Approval dispatches a separate execution session; wait for that session,
    // not the already completed planning session.
    let done = wait_plan_session_done(&client, &restarted_base, &execution_id).await;
    assert_eq!(done["id"], execution_id.as_str(), "{done}");
    assert_eq!(done["status"], "completed", "{done}");
    assert!(
        done["delivery"].is_object(),
        "approved execution child must preserve delivery: {done}"
    );
    assert_execution_attribution(&client, &restarted_base, &execution_id).await;
    let requests = fixture.provider.snapshot();
    assert_single_worker_execution(&requests);
    for (model, task) in [(W1_MODEL, PROJECT_W1_TASK), (W2_MODEL, PROJECT_W2_TASK)] {
        let calls = calls_for(&requests, model);
        assert!(
            calls.iter().any(|call| call.raw.contains(task)),
            "worker {model} must receive the restored assignment"
        );
    }
}

#[tokio::test]
async fn parallel_coding_plan_review_edit_includes_acceptance_in_worker_prompt() {
    let client = Client::new();
    let fixture = setup_project_coding_fixture(&client, "plan-review-edit").await;
    let session_id = create_review_session(
        &client,
        &fixture.base,
        review_request(&fixture, PROJECT_TASK),
    )
    .await;
    let plan = wait_plan_awaiting_review(&client, &fixture.base, &session_id).await;
    assert_waiting_plan_shape(&plan, &session_id);
    let revision = plan["revision"].as_u64().expect("plan revision");
    let calls_before_edit = fixture.provider.snapshot().len();

    let (status, patched) = patch_assignments(
        &client,
        &fixture.base,
        &session_id,
        revision,
        edited_assignments(),
    )
    .await;
    assert!(status.is_success(), "{status} {patched}");
    assert_no_worker_calls(&fixture);
    assert_eq!(
        fixture.provider.snapshot().len(),
        calls_before_edit,
        "editing the plan must not call the provider"
    );

    let updated = get_plan(&client, &fixture.base, &session_id).await;
    assert_eq!(updated["status"], "awaiting_review", "{updated}");
    let updated_revision = updated["revision"].as_u64().expect("updated revision");
    assert!(updated_revision > revision, "{updated}");
    let w1 = assignment(&updated, "w1");
    let w2 = assignment(&updated, "w2");
    assert_eq!(w1["task"], REVIEW_W1_TASK, "{updated}");
    assert_eq!(w1["acceptance"], REVIEW_W1_ACCEPTANCE, "{updated}");
    assert_eq!(w2["task"], REVIEW_W2_TASK, "{updated}");
    assert_eq!(w2["acceptance"], REVIEW_W2_ACCEPTANCE, "{updated}");

    let (status, approved) = approve_plan(
        &client,
        &fixture.base,
        &session_id,
        updated_revision,
        "plan-review-edit-approve",
    )
    .await;
    assert!(status.is_success(), "{status} {approved}");
    let execution_id = approved_execution_id(&approved, &session_id);
    assert_eq!(
        approved["revision"].as_u64(),
        Some(updated_revision),
        "{approved}"
    );
    assert_eq!(approved["assignments"], edited_assignments(), "{approved}");

    let done = wait_plan_session_done(&client, &fixture.base, &execution_id).await;
    assert_eq!(done["id"], execution_id.as_str(), "{done}");
    assert_eq!(done["status"], "completed", "{done}");
    assert_execution_attribution(&client, &fixture.base, &execution_id).await;
    let requests = fixture.provider.snapshot();
    assert_single_worker_execution(&requests);
    for (model, task, acceptance, original_task) in [
        (
            W1_MODEL,
            REVIEW_W1_TASK,
            REVIEW_W1_ACCEPTANCE,
            PROJECT_W1_TASK,
        ),
        (
            W2_MODEL,
            REVIEW_W2_TASK,
            REVIEW_W2_ACCEPTANCE,
            PROJECT_W2_TASK,
        ),
    ] {
        let calls = calls_for(&requests, model);
        assert!(!calls.is_empty(), "expected worker calls for {model}");
        assert!(
            calls
                .iter()
                .any(|call| call.raw.contains(task) && call.raw.contains(acceptance)),
            "worker prompt must include the edited task and acceptance"
        );
        assert!(
            calls.iter().all(|call| !call.raw.contains(original_task)),
            "worker prompt must not use the replaced task"
        );
    }

    // The candidate is isolated; the project root stays unchanged until apply.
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
async fn parallel_coding_plan_review_rejects_stale_patch() {
    let client = Client::new();
    let fixture = setup_project_coding_fixture(&client, "plan-review-stale-patch").await;
    let session_id = create_review_session(
        &client,
        &fixture.base,
        review_request(&fixture, PROJECT_TASK),
    )
    .await;
    let plan = wait_plan_awaiting_review(&client, &fixture.base, &session_id).await;
    assert_waiting_plan_shape(&plan, &session_id);
    let revision = plan["revision"].as_u64().expect("plan revision");
    let calls_before_patch = fixture.provider.snapshot().len();

    let (status, patched) = patch_assignments(
        &client,
        &fixture.base,
        &session_id,
        revision,
        edited_assignments(),
    )
    .await;
    assert!(status.is_success(), "{status} {patched}");
    let edited = get_plan(&client, &fixture.base, &session_id).await;
    let current_revision = edited["revision"].as_u64().expect("current revision");
    assert!(current_revision > revision, "{edited}");

    let stale_assignments = json!([
        {
            "agent_id": "w1",
            "task": "STALE_W1_TASK",
            "acceptance": "STALE_W1_ACCEPTANCE"
        },
        {
            "agent_id": "w2",
            "task": "STALE_W2_TASK",
            "acceptance": "STALE_W2_ACCEPTANCE"
        }
    ]);
    let (status, stale) = patch_assignments(
        &client,
        &fixture.base,
        &session_id,
        revision,
        stale_assignments,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");
    assert!(
        value_contains_u64(&stale, current_revision),
        "stale PATCH must expose the current revision {current_revision}: {stale}"
    );

    // The stale write must not replace the saved assignments or call models.
    let after = get_plan(&client, &fixture.base, &session_id).await;
    assert_eq!(
        after["revision"].as_u64(),
        Some(current_revision),
        "{after}"
    );
    assert_eq!(assignment(&after, "w1")["task"], REVIEW_W1_TASK, "{after}");
    assert_eq!(assignment(&after, "w2")["task"], REVIEW_W2_TASK, "{after}");
    assert_eq!(
        fixture.provider.snapshot().len(),
        calls_before_patch,
        "stale PATCH must not call the provider"
    );
    assert_no_worker_calls(&fixture);
}

#[tokio::test]
async fn parallel_coding_plan_review_double_approve_starts_one_execution() {
    let client = Client::new();
    let fixture = setup_project_coding_fixture(&client, "plan-review-double-approve").await;
    let session_id = create_review_session(
        &client,
        &fixture.base,
        review_request(&fixture, PROJECT_TASK),
    )
    .await;
    let plan = wait_plan_awaiting_review(&client, &fixture.base, &session_id).await;
    assert_waiting_plan_shape(&plan, &session_id);
    let revision = plan["revision"].as_u64().expect("plan revision");
    let approve_url = format!("{}/api/sessions/{session_id}/plan/approve", fixture.base);
    let body_a = json!({"revision": revision, "idempotency_key": "plan-review-approve-a"});
    let body_b = json!({"revision": revision, "idempotency_key": "plan-review-approve-b"});

    // Two tabs approve the same revision concurrently with distinct keys.
    let (first, second) = tokio::join!(
        post_json(&client, approve_url.clone(), body_a),
        post_json(&client, approve_url.clone(), body_b)
    );
    let mut execution_id: Option<String> = None;
    let mut winning_key: Option<&str> = None;
    let mut conflict_payloads = Vec::new();
    let mut successes = 0;
    for (index, (status, payload)) in [first, second].into_iter().enumerate() {
        if status.is_success() {
            successes += 1;
            let id = approved_execution_id(&payload, &session_id);
            assert_eq!(
                payload["revision"].as_u64(),
                Some(revision),
                "concurrent approval must reference the approved revision: {payload}"
            );
            match &execution_id {
                Some(existing) => assert_eq!(
                    existing, &id,
                    "concurrent approvals must share one execution: {payload}"
                ),
                None => {
                    execution_id = Some(id);
                    winning_key = Some(if index == 0 {
                        "plan-review-approve-a"
                    } else {
                        "plan-review-approve-b"
                    });
                }
            }
        } else {
            assert_eq!(status, StatusCode::CONFLICT, "{status} {payload}");
            assert!(is_error(status, &payload), "{status} {payload}");
            assert_eq!(payload["session_id"], session_id.as_str(), "{payload}");
            conflict_payloads.push(payload);
        }
    }
    assert_eq!(successes, 1, "exactly one concurrent approval must win");
    let execution_id = execution_id.expect("execution id");
    let winning_key = winning_key.expect("winning idempotency key");
    for payload in &conflict_payloads {
        assert!(
            payload.get("execution_id").is_none_or(|value| {
                value.is_null() || value.as_str() == Some(execution_id.as_str())
            }),
            "concurrent conflict must not name another execution: {payload}"
        );
    }

    // Retrying the winning idempotency key returns the original execution id.
    let (status, retried) =
        approve_plan(&client, &fixture.base, &session_id, revision, winning_key).await;
    assert!(status.is_success(), "{status} {retried}");
    assert_eq!(
        approved_execution_id(&retried, &session_id),
        execution_id,
        "idempotent retry must reuse the original execution: {retried}"
    );

    let done = wait_plan_session_done(&client, &fixture.base, &execution_id).await;
    assert_eq!(done["id"], execution_id.as_str(), "{done}");
    assert_eq!(done["status"], "completed", "{done}");
    assert_execution_attribution(&client, &fixture.base, &execution_id).await;
    let requests = fixture.provider.snapshot();
    assert_single_worker_execution(&requests);
    let plan_calls = calls_for(&requests, LEAD_MODEL)
        .into_iter()
        .filter(|request| request.raw.contains("Workers to assign"))
        .count();
    assert_eq!(
        plan_calls, 1,
        "approval must execute the saved plan without re-planning"
    );
}

#[tokio::test]
async fn parallel_coding_plan_review_cancel_blocks_worker_execution() {
    let client = Client::new();
    let fixture = setup_project_coding_fixture(&client, "plan-review-cancel").await;
    let session_id = create_review_session(
        &client,
        &fixture.base,
        review_request(&fixture, PROJECT_TASK),
    )
    .await;
    let plan = wait_plan_awaiting_review(&client, &fixture.base, &session_id).await;
    assert_waiting_plan_shape(&plan, &session_id);
    let revision = plan["revision"].as_u64().expect("plan revision");
    let calls_before_cancel = fixture.provider.snapshot().len();
    assert_no_worker_calls(&fixture);

    let (status, cancelled) = post_json(
        &client,
        format!("{}/api/sessions/{session_id}/cancel", fixture.base),
        json!({}),
    )
    .await;
    assert!(status.is_success(), "{status} {cancelled}");

    let ended = get_plan(&client, &fixture.base, &session_id).await;
    assert_eq!(ended["status"], "cancelled", "{ended}");
    let (status, session) = get_json(
        &client,
        format!("{}/api/sessions/{session_id}", fixture.base),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{session}");
    assert_eq!(session["status"], "cancelled", "{session}");

    // Approving a cancelled plan must fail without dispatching any worker.
    let (status, rejected) = approve_plan(
        &client,
        &fixture.base,
        &session_id,
        revision,
        "plan-review-cancel-approve",
    )
    .await;
    assert!(is_error(status, &rejected), "{status} {rejected}");
    assert_eq!(
        fixture.provider.snapshot().len(),
        calls_before_cancel,
        "cancel and rejected approval must not call the provider"
    );
    assert_no_worker_calls(&fixture);
}

#[tokio::test]
async fn parallel_coding_plan_review_approval_rejected_after_head_drift() {
    let client = Client::new();
    let fixture = setup_project_coding_fixture(&client, "plan-review-head-drift").await;
    let session_id = create_review_session(
        &client,
        &fixture.base,
        review_request(&fixture, PROJECT_TASK),
    )
    .await;
    let plan = wait_plan_awaiting_review(&client, &fixture.base, &session_id).await;
    assert_waiting_plan_shape(&plan, &session_id);
    let revision = plan["revision"].as_u64().expect("plan revision");
    let calls_before_drift = fixture.provider.snapshot().len();
    assert_no_worker_calls(&fixture);

    // Advance the project HEAD after the plan was generated.
    std::fs::write(fixture.workspace.join("notes.txt"), "HEAD_DRIFT\n").unwrap();
    git_stdout(&fixture.workspace, &["add", "notes.txt"]);
    git_stdout(&fixture.workspace, &["commit", "-q", "-m", "advance head"]);
    let drifted_head = git_stdout(&fixture.workspace, &["rev-parse", "HEAD"]);
    assert_ne!(drifted_head, fixture.head);

    let (status, rejected) = approve_plan(
        &client,
        &fixture.base,
        &session_id,
        revision,
        "plan-review-head-drift-approve",
    )
    .await;
    assert!(
        is_error(status, &rejected),
        "approval after HEAD drift must fail: {status} {rejected}"
    );
    assert_eq!(
        fixture.provider.snapshot().len(),
        calls_before_drift,
        "HEAD drift rejection must not call the provider"
    );
    assert_no_worker_calls(&fixture);

    let invalidated = get_plan(&client, &fixture.base, &session_id).await;
    assert_eq!(invalidated["status"], "invalidated", "{invalidated}");
    assert!(
        invalidated["reason"]
            .as_str()
            .is_some_and(|reason| !reason.trim().is_empty()),
        "invalidated plan must explain why: {invalidated}"
    );
}

#[tokio::test]
async fn parallel_coding_plan_review_direct_flow_runs_without_approval() {
    let client = Client::new();
    for (label, review_plan) in [
        ("plan-review-direct-default", None),
        ("plan-review-direct-false", Some(false)),
    ] {
        let fixture = setup_project_coding_fixture(&client, label).await;
        let mut request = fixture.session_request(PROJECT_TASK, 80);
        if let Some(value) = review_plan {
            request["review_plan"] = json!(value);
        }
        let (status, created) =
            post_json(&client, format!("{}/api/sessions", fixture.base), request).await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let session_id = created["id"].as_str().expect("session id");
        let done = wait_session(&client, &fixture.base, session_id).await;
        assert_eq!(done["status"], "completed", "{done}");
        assert_execution_attribution(&client, &fixture.base, session_id).await;
        let requests = fixture.provider.snapshot();
        assert_single_worker_execution(&requests);
        let plan_calls = calls_for(&requests, LEAD_MODEL)
            .into_iter()
            .filter(|request| request.raw.contains("Workers to assign"))
            .count();
        assert_eq!(
            plan_calls, 1,
            "direct flow plans once without an approval step"
        );
    }
}
