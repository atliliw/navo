//! P1-01: no-model regression demo built on the shipping example.
//!
//! The demo creates a tiny disposable Git repository whose baseline commit
//! charges shipping at exactly 100. It then runs the shared regression engine
//! against two candidate working trees:
//!
//! - Candidate A changes the comparison to 101 and adds a test that only checks
//!   101. Every test passes, but the new test also passes on the old code, so
//!   the result must be "not reproduced" rather than "fixed".
//! - Candidate B changes the boundary to 100 and adds a test for 100. The new
//!   test fails on the old code and passes on the candidate, so the result is
//!   "fixed".
//!
//! No model is called, no session is persisted, and the fixture is removed as
//! soon as the request finishes.

use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Serialize;

use crate::delivery::regression::compare;
use crate::delivery::run_targeted_check;
use crate::delivery::targets::{RegressionSpec, VerificationSpec};
use crate::delivery::Suite;

/// Upper bound for one candidate comparison. The fixture has no dependencies
/// and only runs two small Node test files twice.
const DEMO_TIMEOUT: Duration = Duration::from_secs(30);

/// The protected targeted check runs the two baseline tests plus the named
/// regression test in one Node invocation.
const EXPECTED_PROTECTED_TESTS: u64 = 3;

const CODE_FILE: &str = "shipping.cjs";
const EXISTING_TEST_FILE: &str = "shipping.test.cjs";
const REGRESSION_TEST_FILE: &str = "shipping.regression.test.cjs";
const CASE_ID: &str = "shipping-100-free";
const WORKER_ID: &str = "regression-worker";
const EXPECTED: &str = "At 100 the shipping fee is 0 (orders of 100 or more ship free).";
const CASE_REASON: &str =
    "Check whether the new test for the shipping fee reproduces the 100 boundary bug.";

/// The old implementation charges 5 at exactly 100; the old tests only cover
/// 99 and 101, so they pass on this buggy baseline.
const BASELINE_CODE: &str = "exports.fee = total => total > 100 ? 0 : 5;\n";

const EXISTING_TESTS: &str = r#"const test = require('node:test');
const assert = require('node:assert/strict');
const { fee } = require('./shipping.cjs');

test('99 still costs 5', () => {
  assert.equal(fee(99), 5);
});

test('101 ships free', () => {
  assert.equal(fee(101), 0);
});
"#;

/// Candidate A looks fixed because all tests pass, but the production change
/// is behaviorally identical at the boundary and the new test never checks 100.
const GREEN_101_CODE: &str = "exports.fee = total => total >= 101 ? 0 : 5;\n";

const GREEN_101_TEST: &str = r#"const test = require('node:test');
const assert = require('node:assert/strict');
const { fee } = require('./shipping.cjs');

test('orders at 101 ship free', () => {
  assert.equal(fee(101), 0);
});
"#;

/// Candidate B is the real fix and includes a test for the missing boundary.
const FIXED_100_CODE: &str = "exports.fee = total => total >= 100 ? 0 : 5;\n";

const FIXED_100_TEST: &str = r#"const test = require('node:test');
const assert = require('node:assert/strict');
const { fee } = require('./shipping.cjs');

test('orders at 100 ship free', () => {
  assert.equal(fee(100), 0);
});
"#;

#[derive(Clone, Copy)]
struct DemoCase {
    id: &'static str,
    code: &'static str,
    test_source: &'static str,
    test_name: &'static str,
    reason: &'static str,
}

const CASES: [DemoCase; 2] = [
    DemoCase {
        id: "green_at_101",
        code: GREEN_101_CODE,
        test_source: GREEN_101_TEST,
        test_name: "orders at 101 ship free",
        reason: CASE_REASON,
    },
    DemoCase {
        id: "fixed_at_100",
        code: FIXED_100_CODE,
        test_source: FIXED_100_TEST,
        test_name: "orders at 100 ship free",
        reason: CASE_REASON,
    },
];

#[derive(Serialize)]
struct DemoResponse {
    /// Always `live`; the browser labels its static fallback as recorded.
    kind: &'static str,
    model_calls: u32,
    candidates: Vec<DemoCandidate>,
}

#[derive(Serialize)]
struct DemoCandidate {
    id: &'static str,
    code: &'static str,
    test_source: &'static str,
    /// Serialized `VerificationReport` from the shared regression engine.
    verification: serde_json::Value,
}

/// Run the two-candidate shipping regression demo without any model calls.
pub(super) async fn demo() -> Response {
    if crate::config::locate(&format!("node{}", std::env::consts::EXE_SUFFIX)).is_none() {
        return failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "node_unavailable",
            "Node.js 22 or newer is required for the regression demo.",
        );
    }
    if crate::config::locate(&format!("git{}", std::env::consts::EXE_SUFFIX)).is_none() {
        return failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "git_unavailable",
            "Git is required for the regression demo.",
        );
    }
    match run_demo().await {
        Ok(result) => Json(result).into_response(),
        Err(error) => {
            eprintln!("Navo regression demo: {error:#}");
            failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "demo_failed",
                concat!(
                    "Could not run the regression demo. ",
                    "Check Node.js 22 or newer and Git, then try again."
                ),
            )
        }
    }
}

fn failure(status: StatusCode, code: &'static str, error: &'static str) -> Response {
    (
        status,
        Json(serde_json::json!({ "code": code, "error": error })),
    )
        .into_response()
}

fn spec_for(case: &DemoCase) -> VerificationSpec {
    VerificationSpec {
        scope: "targeted".to_owned(),
        targets: vec![
            EXISTING_TEST_FILE.to_owned(),
            REGRESSION_TEST_FILE.to_owned(),
        ],
        regression: Some(RegressionSpec {
            case_id: CASE_ID.to_owned(),
            worker_id: WORKER_ID.to_owned(),
            expected: EXPECTED.to_owned(),
            path: REGRESSION_TEST_FILE.to_owned(),
            name: case.test_name.to_owned(),
            new_file: true,
        }),
        reason: case.reason.to_owned(),
        ..Default::default()
    }
}

async fn run_demo() -> Result<DemoResponse> {
    // Two disposable directories: one tiny Git repo, plus a support directory
    // holding an empty template and an empty config so host hooks and Git
    // settings cannot affect the fixture.
    let support = tempfile::Builder::new()
        .prefix("navo-regression-demo-support-")
        .tempdir()
        .context("cannot create demo support directory")?;
    let template = support.path().join("template");
    fs::create_dir(&template).context("cannot create empty Git template directory")?;
    let config = support.path().join("gitconfig");
    fs::write(&config, "").context("cannot create empty Git config file")?;

    let repo = tempfile::Builder::new()
        .prefix("navo-regression-demo-")
        .tempdir()
        .context("cannot create disposable demo repository")?;
    let root = repo.path();
    init_fixture(root, &template, &config)?;

    let mut candidates = Vec::with_capacity(CASES.len());
    for case in CASES.iter() {
        apply_candidate(root, case)?;
        let spec = spec_for(case);
        let mut report = compare(root, &spec, DEMO_TIMEOUT)
            .await
            .with_context(|| format!("regression compare failed for candidate {}", case.id))?;
        // `regression::compare` only runs the named regression case. Execute the
        // approved protected targets through the shared targeted check so the
        // report marks protection as passed only when every expected protected
        // test actually passed. Keep the comparison's real assertion results.
        let protected = run_targeted_check(root, Suite::Node, DEMO_TIMEOUT, &spec)
            .await
            .with_context(|| format!("protected check failed for candidate {}", case.id))?;
        report.protected_passed = protected.passed && protected.tests == EXPECTED_PROTECTED_TESTS;
        let verification =
            serde_json::to_value(&report).context("cannot serialize regression report")?;
        candidates.push(DemoCandidate {
            id: case.id,
            code: case.code,
            test_source: case.test_source,
            verification,
        });
    }
    Ok(DemoResponse {
        kind: "live",
        model_calls: 0,
        candidates,
    })
}

/// Create the baseline commit. The candidate changes stay uncommitted so the
/// engine can compare `HEAD` with each candidate working tree.
fn init_fixture(root: &Path, template_dir: &Path, config_file: &Path) -> Result<()> {
    fs::write(root.join(CODE_FILE), BASELINE_CODE)
        .context("cannot write baseline shipping code")?;
    fs::write(root.join(EXISTING_TEST_FILE), EXISTING_TESTS)
        .context("cannot write baseline shipping tests")?;
    run_git(root, template_dir, config_file, &["init", "--quiet"])?;
    run_git(
        root,
        template_dir,
        config_file,
        &["add", "--", CODE_FILE, EXISTING_TEST_FILE],
    )?;
    run_git(
        root,
        template_dir,
        config_file,
        &[
            "commit",
            "--quiet",
            "--no-verify",
            "-m",
            "Baseline shipping fee",
        ],
    )?;
    Ok(())
}

fn apply_candidate(root: &Path, case: &DemoCase) -> Result<()> {
    fs::write(root.join(CODE_FILE), case.code).context("cannot write candidate code")?;
    fs::write(root.join(REGRESSION_TEST_FILE), case.test_source)
        .context("cannot write candidate regression test")?;
    Ok(())
}

/// Run Git without host hooks, repository-overriding environment variables or
/// persistent configuration. The fixture supplies its own commit identity.
fn run_git(root: &Path, template_dir: &Path, config_file: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env_remove("GIT_CONFIG_COUNT")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", config_file)
        .env("GIT_TEMPLATE_DIR", template_dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_AUTHOR_NAME", "Navo Demo")
        .env("GIT_AUTHOR_EMAIL", "demo@navo.invalid")
        .env("GIT_COMMITTER_NAME", "Navo Demo")
        .env("GIT_COMMITTER_EMAIL", "demo@navo.invalid")
        .stdin(Stdio::null())
        .output()
        .context("cannot launch git for the regression demo")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("git {} failed: {}", args.join(" "), stderr.trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specs_are_targeted_node_regression_checks() {
        for case in CASES.iter() {
            let spec = spec_for(case);
            assert_eq!(spec.scope, "targeted");
            assert_eq!(spec.targets, vec![EXISTING_TEST_FILE, REGRESSION_TEST_FILE]);
            assert_eq!(spec.reason, case.reason);
            let regression = spec.regression.as_ref().expect("regression spec");
            assert_eq!(regression.case_id, CASE_ID);
            assert_eq!(regression.worker_id, WORKER_ID);
            assert_eq!(regression.expected, EXPECTED);
            assert_eq!(regression.path, REGRESSION_TEST_FILE);
            assert_eq!(regression.name, case.test_name);
            assert!(regression.new_file);
        }
    }

    #[test]
    fn candidate_a_passes_at_101_without_checking_100() {
        assert_ne!(GREEN_101_CODE, BASELINE_CODE);
        assert!(GREEN_101_TEST.contains("fee(101)"));
        assert!(!GREEN_101_TEST.contains("fee(100)"));
        assert!(EXISTING_TESTS.contains("fee(99)"));
        assert!(EXISTING_TESTS.contains("fee(101)"));
        assert!(!EXISTING_TESTS.contains("fee(100)"));
    }

    #[test]
    fn candidate_b_changes_the_boundary_and_checks_100() {
        assert_ne!(FIXED_100_CODE, BASELINE_CODE);
        assert!(FIXED_100_TEST.contains("fee(100)"));
        assert_eq!(
            FIXED_100_CODE,
            "exports.fee = total => total >= 100 ? 0 : 5;\n"
        );
    }

    #[test]
    fn verification_spec_uses_the_agreed_json_names() {
        let value = serde_json::to_value(spec_for(&CASES[0])).expect("serialize spec");
        assert_eq!(value["scope"], "targeted");
        assert_eq!(value["targets"][0], EXISTING_TEST_FILE);
        assert_eq!(value["targets"][1], REGRESSION_TEST_FILE);
        assert_eq!(value["regression"]["case_id"], CASE_ID);
        assert_eq!(value["regression"]["worker_id"], WORKER_ID);
        assert_eq!(value["regression"]["expected"], EXPECTED);
        assert_eq!(value["regression"]["path"], REGRESSION_TEST_FILE);
        assert_eq!(value["regression"]["name"], CASES[0].test_name);
        assert_eq!(value["regression"]["new_file"], true);
        assert!(value["reason"].is_string());
    }

    #[test]
    fn response_carries_both_candidates_and_no_model_calls() {
        let response = DemoResponse {
            kind: "live",
            model_calls: 0,
            candidates: CASES
                .iter()
                .map(|case| DemoCandidate {
                    id: case.id,
                    code: case.code,
                    test_source: case.test_source,
                    verification: serde_json::json!({}),
                })
                .collect(),
        };
        let value = serde_json::to_value(response).expect("serialize response");
        assert_eq!(value["kind"], "live");
        assert_eq!(value["model_calls"], 0);
        assert_eq!(value["candidates"][0]["id"], "green_at_101");
        assert_eq!(value["candidates"][1]["id"], "fixed_at_100");
    }

    #[tokio::test]
    async fn actual_demo_runs_protected_checks_for_both_candidates() {
        let node = format!("node{}", std::env::consts::EXE_SUFFIX);
        let git = format!("git{}", std::env::consts::EXE_SUFFIX);
        if crate::config::locate(&node).is_none() || crate::config::locate(&git).is_none() {
            return;
        }
        let response = run_demo().await.expect("regression demo should complete");
        let value = serde_json::to_value(&response).expect("serialize demo response");
        let candidates = value["candidates"].as_array().expect("candidate list");
        assert_eq!(candidates.len(), 2);

        let green = &candidates[0];
        assert_eq!(green["id"], "green_at_101");
        assert_eq!(green["verification"]["outcome"], "not_reproduced");
        assert_eq!(green["verification"]["before"], "passed");
        assert_eq!(green["verification"]["after"], "passed");
        assert_eq!(green["verification"]["protected_passed"], true);

        let fixed = &candidates[1];
        assert_eq!(fixed["id"], "fixed_at_100");
        assert_eq!(fixed["verification"]["outcome"], "fixed");
        assert_eq!(fixed["verification"]["before"], "assertion_failed");
        assert_eq!(fixed["verification"]["after"], "passed");
        assert_eq!(fixed["verification"]["protected_passed"], true);
    }
}
