//! Try the real local verification path without registering a project or
//! putting sample conversations in the user's history.
use super::{ApiError, DesktopState};
use crate::delivery::{deliver_with_baseline, Baselines, Check, Plan, Suite};
use crate::orchestrator::CollaborationEvent;
use crate::HubConfig;
use anyhow::{ensure, Context, Result};
use axum::{extract::State, http::StatusCode, Json};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ExampleRequest {}

#[derive(Serialize)]
pub(super) struct Example {
    before: Check,
    changed_test: [Check; 2],
    fixed_code: [Check; 2],
}

pub(super) async fn run(
    State(state): State<DesktopState>,
    Json(_): Json<ExampleRequest>,
) -> Result<Json<Example>, ApiError> {
    let _permit = state.sessions.lane.try_acquire().map_err(|_| {
        ApiError(
            StatusCode::CONFLICT,
            "Wait for the current run to finish.".into(),
        )
    })?;
    compare().await.map(Json).map_err(|err| {
        eprintln!("Navo example: {err:#}");
        ApiError::internal("Could not run the example. Check Node.js 22 or newer and restart Navo.")
    })
}

const TESTS: &str = r#"const test = require('node:test');
const assert = require('node:assert/strict');
const { fee } = require('./shipping.cjs');
test('below threshold', () => assert.equal(fee(99), 5));
test('at threshold', () => assert.equal(fee(100), 0));
test('above threshold', () => assert.equal(fee(101), 0));
"#;

async fn compare() -> Result<Example> {
    let dir = tempfile::Builder::new().prefix("navo-example-").tempdir()?;
    let mut hub = HubConfig::new(dir.path());
    hub.peer_review = false;
    hub.turn_timeout = Duration::from_secs(10);
    // Isolate sample snapshots so trying the example cannot evict a real baseline.
    let cache = Baselines::default();
    let code = dir.path().join("shipping.cjs");
    let tests = dir.path().join("shipping.test.cjs");
    std::fs::write(&code, "exports.fee = total => total > 100 ? 0 : 5;")?;
    std::fs::write(&tests, TESTS)?;
    let (digest, [before]) = check(&hub, &cache, None).await?;
    std::fs::write(&tests, TESTS.replace("fee(100), 0", "fee(100), 5"))?;
    let (_, changed_test) = check(&hub, &cache, Some(&digest)).await?;
    std::fs::write(&code, "exports.fee = total => total >= 100 ? 0 : 5;")?;
    std::fs::write(
        &tests,
        format!("{TESTS}test('zero', () => assert.equal(fee(0), 5));\n"),
    )?;
    let (_, fixed_code) = check(&hub, &cache, Some(&digest)).await?;
    Ok(Example {
        before,
        changed_test,
        fixed_code,
    })
}

async fn check<const N: usize>(
    hub: &HubConfig,
    cache: &Baselines,
    expected: Option<&str>,
) -> Result<(String, [Check; N])> {
    let events = Arc::new(Mutex::new(Vec::new()));
    let output = events.clone();
    let result = deliver_with_baseline(
        hub,
        "Shipping example",
        Plan {
            suite: Suite::Node,
            repairs: 0,
            check_only: true,
        },
        Arc::new(move |event| output.lock().unwrap().push(event)),
        cache,
        expected,
    )
    .await;
    let mut digest = None;
    let mut reports = Vec::new();
    for event in events.lock().unwrap().drain(..) {
        match event {
            CollaborationEvent::TestBaseline { digest: value, .. } => digest = Some(value),
            CollaborationEvent::Delivery {
                phase,
                report: Some(report),
                ..
            } if phase != "blocked" => reports.push(report),
            _ => {}
        }
    }
    // A genuine failing assertion is evidence. A broken runner or a partial
    // replay must never turn into a canned verdict.
    if reports.len() != N {
        result?;
        anyhow::bail!("Incomplete example");
    }
    ensure!(
        result.is_ok() == reports.last().is_some_and(|r| r.passed),
        "Inconsistent example"
    );
    Ok((
        digest.context("Missing original tests")?,
        reports.try_into().unwrap(),
    ))
}
