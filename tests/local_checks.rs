//! Focused HTTP integration tests for the 0.7.0 local-change verification API.
//!
//! Each test runs the real desktop router against a real temporary Git project
//! with no CLI agents configured. The fixtures are deliberately small and use
//! only Node's built-in test runner.

#[allow(dead_code)]
mod support;

use std::path::Path;
use std::time::Duration;

use navo::{build_router, DesktopState, HubConfig, SessionStore};
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use support::TestDir;

const OLD_FEE: &str = "exports.fee = n => n > 100 ? 0 : 5;\n";
const FIXED_FEE: &str = "exports.fee = n => n >= 100 ? 0 : 5;\n";
const GUARD_TEST: &str = r#"const test = require('node:test');
const assert = require('node:assert/strict');
const { fee } = require('./shipping.cjs');
test('below threshold', () => assert.equal(fee(99), 5));
test('above threshold', () => assert.equal(fee(101), 0));
"#;
const CORRECT_TEST: &str = r#"const test = require('node:test');
const assert = require('node:assert/strict');
const { fee } = require('./shipping.cjs');
test('free at 100', () => assert.equal(fee(100), 0));
"#;
const PASSING_101_TEST: &str = r#"const test = require('node:test');
const assert = require('node:assert/strict');
const { fee } = require('./shipping.cjs');
test('free at 100', () => assert.equal(fee(101), 0));
"#;

struct Fixture {
    project: TestDir,
    data: TestDir,
    base: String,
    client: Client,
}

impl Fixture {
    fn project_text(&self) -> String {
        self.project.display().to_string()
    }
}

async fn spawn_desktop(project: &Path, data_dir: &Path) -> String {
    let mut hub = HubConfig::new(project);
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

fn git(dir: &Path, args: &[&str]) -> std::process::Output {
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
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn git_text(dir: &Path, args: &[&str]) -> String {
    String::from_utf8(git(dir, args).stdout).expect("git output is UTF-8")
}

fn write_file(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create parent directories");
    }
    std::fs::write(path, content).expect("write fixture file");
}

fn init_repo(dir: &Path, files: &[(&str, &str)]) -> String {
    for (rel, content) in files {
        write_file(dir, rel, content);
    }
    git(dir, &["init", "-q"]);
    git(dir, &["config", "user.email", "test@example.invalid"]);
    git(dir, &["config", "user.name", "Navo Test"]);
    git(dir, &["config", "core.autocrlf", "false"]);
    git(dir, &["config", "core.quotepath", "false"]);
    git(dir, &["config", "commit.gpgsign", "false"]);
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", "base"]);
    git_text(dir, &["rev-parse", "HEAD"]).trim().to_owned()
}

async fn spawn_fixture(label: &str, files: &[(&str, &str)]) -> Fixture {
    let project = TestDir::new(&format!("{label}-project"));
    let data = TestDir::new(&format!("{label}-data"));
    init_repo(&project, files);
    let base = spawn_desktop(&project, &data).await;
    Fixture {
        project,
        data,
        base,
        client: Client::new(),
    }
}

fn apply_fix(fx: &Fixture) {
    write_file(&fx.project, "shipping.cjs", FIXED_FEE);
    write_file(&fx.project, "fix.test.cjs", CORRECT_TEST);
}

/// Capture every file in the project, including `.git`, so tests detect any
/// source, index, object or branch mutation made by the local-check API.
fn capture_tree(root: &Path) -> Vec<(String, Vec<u8>)> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
        let mut entries: Vec<_> = std::fs::read_dir(dir)
            .expect("read project directory")
            .map(|entry| entry.expect("directory entry").path())
            .collect();
        entries.sort();
        for path in entries {
            let rel = path
                .strip_prefix(root)
                .expect("path under project")
                .to_string_lossy()
                .replace('\\', "/");
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                out.push((rel, std::fs::read(&path).expect("read project file")));
            }
        }
    }
    let mut files = Vec::new();
    walk(root, root, &mut files);
    files
}

fn assert_unchanged(before: &[(String, Vec<u8>)], root: &Path) {
    let after = capture_tree(root);
    if before == after {
        return;
    }
    let changed: Vec<&str> = before
        .iter()
        .map(|(path, _)| path.as_str())
        .chain(after.iter().map(|(path, _)| path.as_str()))
        .filter(|path| {
            let old = before.iter().find(|(name, _)| name == *path);
            let new = after.iter().find(|(name, _)| name == *path);
            old != new
        })
        .collect();
    panic!("project tree changed at {changed:?}");
}

fn origin_of(url: &str) -> String {
    let scheme_end = url.find("://").map_or(0, |index| index + 3);
    let rest = &url[scheme_end..];
    let authority_end = rest.find('/').unwrap_or(rest.len());
    format!("{}{}", &url[..scheme_end], &rest[..authority_end])
}

async fn get_json(client: &Client, url: String) -> (StatusCode, Value) {
    let response = client.get(url).send().await.expect("GET request");
    let status = response.status();
    let value = response.json().await.unwrap_or(Value::Null);
    (status, value)
}

async fn post_json(client: &Client, url: String, body: Value) -> (StatusCode, Value) {
    let response = client
        .post(url.clone())
        .header("Origin", origin_of(&url))
        .json(&body)
        .send()
        .await
        .expect("POST request");
    let status = response.status();
    let value = response.json().await.unwrap_or(Value::Null);
    (status, value)
}

async fn post_raw(client: &Client, url: String, body: &str) -> (StatusCode, Value) {
    let response = client
        .post(url.clone())
        .header("Origin", origin_of(&url))
        .header("Content-Type", "application/json")
        .body(body.to_owned())
        .send()
        .await
        .expect("raw POST request");
    let status = response.status();
    let value = response.json().await.unwrap_or(Value::Null);
    (status, value)
}

fn field_str<'a>(value: &'a Value, key: &str) -> &'a str {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("missing string field {key}: {value}"))
}

fn string_array(value: &Value) -> Vec<String> {
    value
        .as_array()
        .unwrap_or_else(|| panic!("expected array: {value}"))
        .iter()
        .map(|item| {
            item.as_str()
                .unwrap_or_else(|| panic!("expected string item: {value}"))
                .to_owned()
        })
        .collect()
}

fn assert_array_field(value: &Value, key: &str) {
    let _ = string_array(
        value
            .get(key)
            .unwrap_or_else(|| panic!("missing {key}: {value}")),
    );
}

fn assert_preview_shape(preview: &Value) {
    let _ = field_str(preview, "head");
    let _ = field_str(preview, "fingerprint");
    let _ = field_str(preview, "preview_id");
    assert!(preview
        .get("free_bytes")
        .is_some_and(|value| value.is_null() || value.is_u64()));
    for key in [
        "staged",
        "unstaged",
        "untracked",
        "partial",
        "changed",
        "tests",
        "modules",
        "blocked",
        "suggested_targets",
    ] {
        assert_array_field(preview, key);
    }
    assert!(preview["estimated_bytes"].is_u64(), "{preview}");
    let case = &preview["suggested_case"];
    assert!(
        case.is_null() || (case["path"].is_string() && case["name"].is_string()),
        "unexpected suggested_case: {case}"
    );
}

fn assert_result_shape(result: &Value) {
    for key in [
        "outcome",
        "before",
        "after",
        "protected_passed",
        "tests",
        "elapsed_ms",
        "detail",
    ] {
        assert!(
            result.get(key).is_some(),
            "missing result field {key}: {result}"
        );
    }
    let outcome = field_str(result, "outcome");
    assert!(
        [
            "fixed",
            "sample_only",
            "not_reproduced",
            "still_failing",
            "regressed",
            "inconclusive",
            "target_passed",
            "target_failed",
            "protected_failed",
        ]
        .contains(&outcome),
        "unknown outcome {outcome}"
    );
    for key in ["before", "after"] {
        let state = field_str(result, key);
        assert!(
            ["passed", "assertion_failed", "not_run", "unknown"].contains(&state),
            "unknown {key} state {state}"
        );
    }
    assert!(
        result["protected_passed"].is_null() || result["protected_passed"].is_boolean(),
        "{result}"
    );
    assert!(result["tests"].is_u64(), "{result}");
    assert!(result["elapsed_ms"].is_u64(), "{result}");
    assert!(result["detail"].is_string(), "{result}");
}

fn assert_report_shape(report: &Value) {
    for key in [
        "run_id",
        "status",
        "head",
        "fingerprint",
        "suite",
        "targets",
        "result",
        "error",
        "cleanup_error",
        "peak_bytes",
    ] {
        assert!(
            report.get(key).is_some(),
            "missing report field {key}: {report}"
        );
    }
    assert!(report["run_id"].is_string(), "{report}");
    let status = field_str(report, "status");
    assert!(
        [
            "queued",
            "preparing",
            "running",
            "cleaning",
            "completed",
            "failed",
            "cancelled",
            "interrupted",
        ]
        .contains(&status),
        "unknown status {status}"
    );
    assert!(report["targets"].is_array(), "{report}");
    assert!(
        report["peak_bytes"].is_null() || report["peak_bytes"].is_u64(),
        "{report}"
    );
    if !report["result"].is_null() {
        assert_result_shape(&report["result"]);
    }
}

fn assert_result(result: &Value, outcome: &str, before: &str, after: &str) {
    assert_result_shape(result);
    assert_eq!(field_str(result, "outcome"), outcome, "{result}");
    assert_eq!(field_str(result, "before"), before, "{result}");
    assert_eq!(field_str(result, "after"), after, "{result}");
}

async fn start_preview(client: &Client, base: &str, project: &str) -> Value {
    let (status, preview) = post_json(
        client,
        format!("{base}/api/local-checks/preview"),
        json!({ "project": project }),
    )
    .await;
    assert!(status.is_success(), "preview failed {status}: {preview}");
    assert_preview_shape(&preview);
    preview
}

async fn submit(
    client: &Client,
    base: &str,
    project: &str,
    preview_id: &str,
    key: &str,
    selection: Value,
) -> (StatusCode, Value) {
    post_json(
        client,
        format!("{base}/api/local-checks"),
        json!({
            "project": project,
            "preview_id": preview_id,
            "idempotency_key": key,
            "selection": selection,
        }),
    )
    .await
}

async fn submit_ok(
    client: &Client,
    base: &str,
    project: &str,
    preview_id: &str,
    key: &str,
    selection: Value,
) -> Value {
    let (status, created) = submit(client, base, project, preview_id, key, selection).await;
    assert!(status.is_success(), "submit failed {status}: {created}");
    assert!(!field_str(&created, "run_id").is_empty());
    assert!(created["status"].is_string(), "{created}");
    created
}

/// Submit an invalid selection through the public HTTP API and verify it is
/// rejected with a client error before any run is created.
async fn assert_selection_rejected(
    client: &Client,
    base: &str,
    project: &str,
    key: &str,
    selection: Value,
) {
    let preview = start_preview(client, base, project).await;
    let preview_id = field_str(&preview, "preview_id").to_owned();
    let (status, payload) =
        submit(client, base, project, &preview_id, key, selection.clone()).await;
    assert!(
        status.is_client_error(),
        "unsafe selection accepted for {key} ({status}): {payload}; selection={selection}"
    );
}

async fn wait_report(client: &Client, base: &str, id: &str) -> Value {
    let url = format!("{base}/api/local-checks/{id}");
    tokio::time::timeout(Duration::from_secs(90), async {
        loop {
            let (status, report) = get_json(client, url.clone()).await;
            assert!(status.is_success(), "report failed {status}: {report}");
            assert_report_shape(&report);
            let state = field_str(&report, "status");
            if matches!(state, "completed" | "failed" | "cancelled" | "interrupted") {
                return report;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("local check timed out")
}

async fn list_reports(client: &Client, base: &str, project: &str) -> Vec<Value> {
    let response = client
        .get(format!("{base}/api/local-checks"))
        .query(&[("project", project)])
        .send()
        .await
        .expect("list reports");
    assert!(response.status().is_success());
    response.json().await.expect("report list JSON")
}

fn node_selection(targets: &[&str], regression: Option<(&str, &str)>) -> Value {
    let mut selection = json!({ "suite": "node", "targets": targets });
    if let Some((path, name)) = regression {
        selection["regression"] = json!({ "path": path, "name": name });
    }
    selection
}

fn sample_selection(
    targets: &[&str],
    module: &str,
    export: &str,
    args: Value,
    expected: Value,
) -> Value {
    json!({
        "suite": "node",
        "targets": targets,
        "sample": {
            "module": module,
            "export": export,
            "args": args,
            "expected": expected,
        },
    })
}

#[tokio::test]
async fn preview_snapshot_preserves_source_and_index() {
    let fx = spawn_fixture(
        "preview",
        &[
            ("shipping.cjs", OLD_FEE),
            ("shipping.test.cjs", GUARD_TEST),
            ("notes.txt", "one\n"),
        ],
    )
    .await;
    write_file(&fx.project, "shipping.cjs", FIXED_FEE);
    write_file(&fx.project, "fix.test.cjs", CORRECT_TEST);
    write_file(&fx.project, "notes.txt", "staged line\n");
    git(&fx.project, &["add", "notes.txt"]);
    write_file(&fx.project, "notes.txt", "staged line\nunstaged line\n");

    let head = git_text(&fx.project, &["rev-parse", "HEAD"])
        .trim()
        .to_owned();
    let before = capture_tree(&fx.project);
    let preview = start_preview(&fx.client, &fx.base, &fx.project_text()).await;
    assert_eq!(field_str(&preview, "head"), head.as_str());
    assert!(!field_str(&preview, "fingerprint").is_empty());
    assert!(string_array(&preview["staged"]).contains(&"notes.txt".to_string()));
    let unstaged = string_array(&preview["unstaged"]);
    assert!(unstaged.contains(&"shipping.cjs".to_string()));
    assert!(unstaged.contains(&"notes.txt".to_string()));
    assert!(string_array(&preview["partial"]).contains(&"notes.txt".to_string()));
    assert!(string_array(&preview["untracked"]).contains(&"fix.test.cjs".to_string()));
    let changed = string_array(&preview["changed"]);
    for path in ["notes.txt", "shipping.cjs", "fix.test.cjs"] {
        assert!(
            changed.contains(&path.to_string()),
            "changed missing {path}"
        );
    }
    let tests = string_array(&preview["tests"]);
    assert!(tests.contains(&"shipping.test.cjs".to_string()));
    assert!(tests.contains(&"fix.test.cjs".to_string()));
    assert!(string_array(&preview["modules"]).contains(&"shipping.cjs".to_string()));
    assert!(string_array(&preview["blocked"]).is_empty());
    assert!(preview["estimated_bytes"].as_u64().unwrap() > 0);
    assert_unchanged(&before, &fx.project);
}

#[tokio::test]
async fn keyed_duplicate_runs_report_fixed_and_leave_project_and_models_untouched() {
    let fx = spawn_fixture(
        "keyed",
        &[("shipping.cjs", OLD_FEE), ("shipping.test.cjs", GUARD_TEST)],
    )
    .await;
    apply_fix(&fx);
    let before = capture_tree(&fx.project);
    let project = fx.project_text();
    let preview = start_preview(&fx.client, &fx.base, &project).await;
    let preview_id = field_str(&preview, "preview_id").to_owned();
    let selection = node_selection(
        &["shipping.test.cjs"],
        Some(("fix.test.cjs", "free at 100")),
    );
    let body = json!({
        "project": project.as_str(),
        "preview_id": preview_id,
        "idempotency_key": "key-fixed-1",
        "selection": selection,
    });
    let url = format!("{}/api/local-checks", fx.base);
    let (first, second) = tokio::join!(
        post_json(&fx.client, url.clone(), body.clone()),
        post_json(&fx.client, url.clone(), body)
    );
    assert!(
        first.0.is_success(),
        "first submit failed {}: {}",
        first.0,
        first.1
    );
    assert!(
        second.0.is_success(),
        "second submit failed {}: {}",
        second.0,
        second.1
    );
    let run_id = field_str(&first.1, "run_id").to_owned();
    assert_eq!(field_str(&second.1, "run_id"), run_id.as_str());

    let report = wait_report(&fx.client, &fx.base, &run_id).await;
    assert_eq!(field_str(&report, "status"), "completed", "{report}");
    assert_result(&report["result"], "fixed", "assertion_failed", "passed");
    assert_eq!(report["result"]["protected_passed"], json!(true));
    assert!(report["result"]["tests"].as_u64().unwrap() >= 1);
    let detail = field_str(&report["result"], "detail");
    assert!(!detail.contains(&fx.project_text()));
    assert!(!detail.contains(&fx.data.display().to_string()));

    assert_unchanged(&before, &fx.project);
    let reports = list_reports(&fx.client, &fx.base, &project).await;
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert_eq!(field_str(&reports[0], "run_id"), run_id.as_str());

    let (status, sessions) = get_json(&fx.client, format!("{}/api/sessions", fx.base)).await;
    assert!(status.is_success());
    assert_eq!(sessions, json!([]));
    let sessions_dir = fx.data.join("sessions");
    if sessions_dir.exists() {
        assert_eq!(std::fs::read_dir(sessions_dir).unwrap().count(), 0);
    }

    let freshness_url = format!("{}/api/local-checks/{run_id}/freshness", fx.base);
    let (status, fresh) = post_json(
        &fx.client,
        freshness_url.clone(),
        json!({ "project": project.as_str() }),
    )
    .await;
    assert!(status.is_success(), "{fresh}");
    assert_eq!(fresh, json!({ "fresh": true }));

    write_file(
        &fx.project,
        "shipping.cjs",
        &format!("{FIXED_FEE}// edited after the run\n"),
    );
    let (status, stale) = post_json(
        &fx.client,
        freshness_url,
        json!({ "project": project.as_str() }),
    )
    .await;
    assert!(status.is_success(), "{stale}");
    assert_eq!(stale, json!({ "fresh": false }));

    let response = fx
        .client
        .delete(format!("{}/api/local-checks/{run_id}", fx.base))
        .header("Origin", origin_of(&fx.base))
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success());
    assert!(list_reports(&fx.client, &fx.base, &project)
        .await
        .is_empty());
}

#[tokio::test]
async fn old_passes_101_is_not_reproduced_and_edit_requires_new_preview() {
    let fx = spawn_fixture(
        "not-reproduced",
        &[("shipping.cjs", OLD_FEE), ("shipping.test.cjs", GUARD_TEST)],
    )
    .await;
    write_file(&fx.project, "shipping.cjs", FIXED_FEE);
    write_file(&fx.project, "fix.test.cjs", PASSING_101_TEST);
    let project = fx.project_text();
    let selection = node_selection(
        &["shipping.test.cjs"],
        Some(("fix.test.cjs", "free at 100")),
    );
    let preview = start_preview(&fx.client, &fx.base, &project).await;
    let preview_id = field_str(&preview, "preview_id").to_owned();
    let created = submit_ok(
        &fx.client,
        &fx.base,
        &project,
        &preview_id,
        "key-101",
        selection.clone(),
    )
    .await;
    let first_id = field_str(&created, "run_id").to_owned();
    let report = wait_report(&fx.client, &fx.base, &first_id).await;
    assert_eq!(field_str(&report, "status"), "completed", "{report}");
    assert_result(&report["result"], "not_reproduced", "passed", "passed");
    assert_eq!(report["result"]["protected_passed"], json!(true));

    write_file(&fx.project, "fix.test.cjs", CORRECT_TEST);
    let before = capture_tree(&fx.project);
    let (status, rejected) = submit(
        &fx.client,
        &fx.base,
        &project,
        &preview_id,
        "key-101-stale",
        selection,
    )
    .await;
    assert!(
        status.is_client_error(),
        "stale preview accepted: {status} {rejected}"
    );

    let (status, fresh) = post_json(
        &fx.client,
        format!("{}/api/local-checks/{first_id}/freshness", fx.base),
        json!({ "project": project.as_str() }),
    )
    .await;
    assert!(status.is_success());
    assert_eq!(fresh, json!({ "fresh": false }));

    let preview = start_preview(&fx.client, &fx.base, &project).await;
    let preview_id = field_str(&preview, "preview_id").to_owned();
    let selection = node_selection(
        &["shipping.test.cjs"],
        Some(("fix.test.cjs", "free at 100")),
    );
    let created = submit_ok(
        &fx.client,
        &fx.base,
        &project,
        &preview_id,
        "key-fixed",
        selection,
    )
    .await;
    let second_id = field_str(&created, "run_id").to_owned();
    assert_ne!(first_id, second_id);
    let report = wait_report(&fx.client, &fx.base, &second_id).await;
    assert_eq!(field_str(&report, "status"), "completed", "{report}");
    assert_result(&report["result"], "fixed", "assertion_failed", "passed");
    assert_eq!(report["result"]["protected_passed"], json!(true));
    assert_unchanged(&before, &fx.project);
}

#[tokio::test]
async fn sample_runs_inject_assertions_and_keep_input_as_data() {
    let throwing = "const assert = require('node:assert');\n\
exports.boom = () => { throw new assert.AssertionError({ actual: 1, expected: 2, operator: '==' }); };\n";
    let fx = spawn_fixture(
        "sample",
        &[
            ("shipping.cjs", OLD_FEE),
            ("shipping.test.cjs", GUARD_TEST),
            ("echo.cjs", "exports.echo = value => value;\n"),
            ("throws.cjs", throwing),
        ],
    )
    .await;
    write_file(&fx.project, "shipping.cjs", FIXED_FEE);
    let project = fx.project_text();

    let preview = start_preview(&fx.client, &fx.base, &project).await;
    let preview_id = field_str(&preview, "preview_id").to_owned();
    let selection = sample_selection(
        &["shipping.test.cjs"],
        "shipping.cjs",
        "fee",
        json!([100]),
        json!(0),
    );
    let created = submit_ok(
        &fx.client,
        &fx.base,
        &project,
        &preview_id,
        "sample-fixed",
        selection,
    )
    .await;
    let id = field_str(&created, "run_id").to_owned();
    let report = wait_report(&fx.client, &fx.base, &id).await;
    assert_eq!(field_str(&report, "status"), "completed", "{report}");
    assert_result(&report["result"], "fixed", "assertion_failed", "passed");
    assert_eq!(report["result"]["protected_passed"], json!(true));

    let preview = start_preview(&fx.client, &fx.base, &project).await;
    let preview_id = field_str(&preview, "preview_id").to_owned();
    let selection = sample_selection(&[], "shipping.cjs", "fee", json!([100]), json!(0));
    let created = submit_ok(
        &fx.client,
        &fx.base,
        &project,
        &preview_id,
        "sample-only",
        selection,
    )
    .await;
    let id = field_str(&created, "run_id").to_owned();
    let report = wait_report(&fx.client, &fx.base, &id).await;
    assert_eq!(field_str(&report, "status"), "completed", "{report}");
    assert_result(
        &report["result"],
        "sample_only",
        "assertion_failed",
        "passed",
    );

    let payload = "quote\"); process.exit(7); // line\n\u{8fd0}\u{8d39}😀";
    let preview = start_preview(&fx.client, &fx.base, &project).await;
    let preview_id = field_str(&preview, "preview_id").to_owned();
    let selection = sample_selection(&[], "echo.cjs", "echo", json!([payload]), json!(payload));
    let created = submit_ok(
        &fx.client,
        &fx.base,
        &project,
        &preview_id,
        "sample-data",
        selection,
    )
    .await;
    let id = field_str(&created, "run_id").to_owned();
    let report = wait_report(&fx.client, &fx.base, &id).await;
    assert_eq!(field_str(&report, "status"), "completed", "{report}");
    assert_result(&report["result"], "not_reproduced", "passed", "passed");

    let preview = start_preview(&fx.client, &fx.base, &project).await;
    let preview_id = field_str(&preview, "preview_id").to_owned();
    let selection = sample_selection(&[], "throws.cjs", "boom", json!([]), json!(0));
    let created = submit_ok(
        &fx.client,
        &fx.base,
        &project,
        &preview_id,
        "sample-throws",
        selection,
    )
    .await;
    let id = field_str(&created, "run_id").to_owned();
    let report = wait_report(&fx.client, &fx.base, &id).await;
    assert_eq!(field_str(&report, "status"), "completed", "{report}");
    assert_result(&report["result"], "inconclusive", "unknown", "unknown");
}

#[tokio::test]
async fn selection_validation_rejects_unsafe_or_ambiguous_scopes() {
    let fx = spawn_fixture(
        "validate",
        &[("shipping.cjs", OLD_FEE), ("shipping.test.cjs", GUARD_TEST)],
    )
    .await;
    apply_fix(&fx);
    let project = fx.project_text();

    let cases = [
        (
            "both-regression-and-sample",
            json!({
                "suite": "node",
                "targets": ["shipping.test.cjs"],
                "regression": { "path": "fix.test.cjs", "name": "free at 100" },
                "sample": {
                    "module": "shipping.cjs",
                    "export": "fee",
                    "args": [100],
                    "expected": 0
                }
            }),
        ),
        (
            "traversal-target",
            node_selection(&["../shipping.test.cjs"], None),
        ),
        (
            "missing-target",
            node_selection(&["missing.test.cjs"], None),
        ),
        (
            "regression-path-is-module",
            node_selection(
                &["shipping.test.cjs"],
                Some(("shipping.cjs", "free at 100")),
            ),
        ),
        (
            "regression-traversal-path",
            node_selection(
                &["shipping.test.cjs"],
                Some(("../fix.test.cjs", "free at 100")),
            ),
        ),
        (
            "sample-traversal-module",
            sample_selection(&[], "../outside.cjs", "fee", json!([100]), json!(0)),
        ),
        (
            "sample-missing-module",
            sample_selection(&[], "missing.cjs", "fee", json!([100]), json!(0)),
        ),
        (
            "sample-invalid-export",
            sample_selection(&[], "shipping.cjs", "not valid", json!([100]), json!(0)),
        ),
        (
            "sample-args-not-array",
            sample_selection(&[], "shipping.cjs", "fee", json!(100), json!(0)),
        ),
        (
            "sample-missing-module-field",
            json!({
                "suite": "node",
                "targets": [],
                "sample": { "export": "fee", "args": [100], "expected": 0 }
            }),
        ),
        (
            "sample-export-not-string",
            json!({
                "suite": "node",
                "targets": [],
                "sample": { "module": "shipping.cjs", "export": 7, "args": [100], "expected": 0 }
            }),
        ),
        ("missing-suite", json!({ "targets": ["shipping.test.cjs"] })),
        (
            "unknown-suite",
            json!({ "suite": "unknown-suite", "targets": [] }),
        ),
        (
            "targets-not-array",
            json!({ "suite": "node", "targets": "shipping.test.cjs" }),
        ),
        (
            "target-not-string",
            json!({ "suite": "node", "targets": [42] }),
        ),
        (
            "regression-not-object",
            json!({
                "suite": "node",
                "targets": ["shipping.test.cjs"],
                "regression": "fix.test.cjs"
            }),
        ),
        (
            "regression-missing-name",
            json!({
                "suite": "node",
                "targets": ["shipping.test.cjs"],
                "regression": { "path": "fix.test.cjs" }
            }),
        ),
        ("selection-not-object", json!("node")),
        (
            "cargo-multiple-targets",
            json!({ "suite": "cargo", "targets": ["a:test", "b:test"] }),
        ),
        (
            "cargo-malformed-target",
            json!({ "suite": "cargo", "targets": ["package"] }),
        ),
    ];
    for (key, selection) in cases {
        assert_selection_rejected(&fx.client, &fx.base, &project, key, selection).await;
    }
    assert!(
        list_reports(&fx.client, &fx.base, &project)
            .await
            .is_empty(),
        "rejected selections must not create run reports"
    );

    let preview = start_preview(&fx.client, &fx.base, &project).await;
    let preview_id = field_str(&preview, "preview_id").to_owned();
    let valid = node_selection(
        &["shipping.test.cjs"],
        Some(("fix.test.cjs", "free at 100")),
    );
    let created = submit_ok(
        &fx.client,
        &fx.base,
        &project,
        &preview_id,
        "valid-regression",
        valid,
    )
    .await;
    let run_id = field_str(&created, "run_id").to_owned();
    let report = wait_report(&fx.client, &fx.base, &run_id).await;
    assert_eq!(field_str(&report, "status"), "completed", "{report}");
    assert_result(&report["result"], "fixed", "assertion_failed", "passed");
    assert_eq!(report["result"]["protected_passed"], json!(true));

    let preview = start_preview(&fx.client, &fx.base, &project).await;
    let preview_id = field_str(&preview, "preview_id").to_owned();
    let sample_only = sample_selection(&[], "shipping.cjs", "fee", json!([100]), json!(0));
    let created = submit_ok(
        &fx.client,
        &fx.base,
        &project,
        &preview_id,
        "valid-sample",
        sample_only,
    )
    .await;
    let run_id = field_str(&created, "run_id").to_owned();
    let report = wait_report(&fx.client, &fx.base, &run_id).await;
    assert_eq!(field_str(&report, "status"), "completed", "{report}");
    assert_result(
        &report["result"],
        "sample_only",
        "assertion_failed",
        "passed",
    );
}

#[tokio::test]
async fn malformed_json_and_bad_selections_are_rejected() {
    let fx = spawn_fixture(
        "malformed",
        &[("shipping.cjs", OLD_FEE), ("shipping.test.cjs", GUARD_TEST)],
    )
    .await;
    apply_fix(&fx);
    let project = fx.project_text();
    let preview = start_preview(&fx.client, &fx.base, &project).await;
    let preview_id = field_str(&preview, "preview_id").to_owned();
    let origin = origin_of(&fx.base);

    let response = fx
        .client
        .post(format!("{}/api/local-checks/preview", fx.base))
        .header("Origin", origin.clone())
        .header("Content-Type", "application/json")
        .body("{not-json")
        .send()
        .await
        .unwrap();
    assert!(response.status().is_client_error());

    let (status, _) = post_raw(
        &fx.client,
        format!("{}/api/local-checks", fx.base),
        "{\"project\":",
    )
    .await;
    assert!(status.is_client_error());

    let both = json!({
        "suite": "node",
        "targets": ["shipping.test.cjs"],
        "regression": { "path": "fix.test.cjs", "name": "free at 100" },
        "sample": { "module": "shipping.cjs", "export": "fee", "args": [100], "expected": 0 }
    });
    let (status, payload) = submit(
        &fx.client,
        &fx.base,
        &project,
        &preview_id,
        "bad-both",
        both,
    )
    .await;
    assert!(
        status.is_client_error(),
        "ambiguous selection accepted: {payload}"
    );

    let traversal = sample_selection(&[], "../outside.cjs", "fee", json!([100]), json!(0));
    let (status, payload) = submit(
        &fx.client,
        &fx.base,
        &project,
        &preview_id,
        "bad-path",
        traversal,
    )
    .await;
    assert!(status.is_client_error(), "traversal accepted: {payload}");

    let (status, _) = post_raw(
        &fx.client,
        format!("{}/api/local-checks/{}/freshness", fx.base, "missing-id"),
        "{bad",
    )
    .await;
    assert!(status.is_client_error());
    assert!(list_reports(&fx.client, &fx.base, &project)
        .await
        .is_empty());
}

#[tokio::test]
async fn cancellation_stops_work_without_reporting_success() {
    let slow = "const test = require('node:test');\n\
test('slow guard', async () => {\n\
  await new Promise((resolve) => setTimeout(resolve, 30000));\n\
});\n";
    let fx = spawn_fixture(
        "cancel",
        &[("shipping.cjs", OLD_FEE), ("slow.test.cjs", slow)],
    )
    .await;
    write_file(&fx.project, "shipping.cjs", FIXED_FEE);
    let project = fx.project_text();
    let preview = start_preview(&fx.client, &fx.base, &project).await;
    let preview_id = field_str(&preview, "preview_id").to_owned();
    let selection = node_selection(&[], Some(("slow.test.cjs", "slow guard")));
    let created = submit_ok(
        &fx.client,
        &fx.base,
        &project,
        &preview_id,
        "key-cancel",
        selection,
    )
    .await;
    let run_id = field_str(&created, "run_id").to_owned();
    let url = format!("{}/api/local-checks/{run_id}", fx.base);

    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let (status, report) = get_json(&fx.client, url.clone()).await;
            assert!(status.is_success());
            assert_report_shape(&report);
            match field_str(&report, "status") {
                "running" => break,
                "queued" | "preparing" | "cleaning" => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                other => panic!("run ended before cancellation: {other}: {report}"),
            }
        }
    })
    .await
    .expect("run never reached running");
    tokio::time::sleep(Duration::from_millis(150)).await;

    let (status, cancelled) = post_json(&fx.client, format!("{url}/cancel"), json!({})).await;
    assert!(status.is_success(), "cancel failed {status}: {cancelled}");
    assert_eq!(cancelled["run_id"], json!(run_id.as_str()));
    assert_report_shape(&cancelled);

    let report = wait_report(&fx.client, &fx.base, &run_id).await;
    assert_eq!(field_str(&report, "status"), "cancelled", "{report}");
    if !report["result"].is_null() {
        let outcome = field_str(&report["result"], "outcome");
        assert!(
            !matches!(outcome, "fixed" | "sample_only" | "target_passed"),
            "cancel claimed success: {report}"
        );
    }
    let reports = list_reports(&fx.client, &fx.base, &project).await;
    assert!(reports.iter().any(|row| {
        row["run_id"] == json!(run_id.as_str()) && row["status"] == json!("cancelled")
    }));
}

#[tokio::test]
async fn unselected_test_sentinel_never_runs() {
    let marker_dir = TestDir::new("sentinel-marker");
    let marker = marker_dir.join("sentinel-ran.txt");
    let sentinel = format!(
        "const fs = require('node:fs');\n\
fs.writeFileSync({}, 'ran');\n\
const test = require('node:test');\n\
test('sentinel', () => {{}});\n",
        serde_json::to_string(&marker.display().to_string()).unwrap()
    );
    let fx = spawn_fixture(
        "sentinel",
        &[
            ("shipping.cjs", OLD_FEE),
            ("shipping.test.cjs", GUARD_TEST),
            ("sentinel.test.cjs", &sentinel),
        ],
    )
    .await;
    apply_fix(&fx);
    let project = fx.project_text();
    let preview = start_preview(&fx.client, &fx.base, &project).await;
    let preview_id = field_str(&preview, "preview_id").to_owned();
    let selection = node_selection(
        &["shipping.test.cjs"],
        Some(("fix.test.cjs", "free at 100")),
    );
    let created = submit_ok(
        &fx.client,
        &fx.base,
        &project,
        &preview_id,
        "key-sentinel",
        selection,
    )
    .await;
    let run_id = field_str(&created, "run_id").to_owned();
    let report = wait_report(&fx.client, &fx.base, &run_id).await;
    assert_eq!(field_str(&report, "status"), "completed", "{report}");
    assert_result(&report["result"], "fixed", "assertion_failed", "passed");
    assert_eq!(report["result"]["protected_passed"], json!(true));
    assert!(!marker.exists(), "unselected sentinel test executed");
}

#[tokio::test]
async fn unicode_paths_and_case_names_round_trip() {
    let module = "exports.fee = n => n > 100 ? 0 : 5; // \u{8fd0}\u{8d39}\n";
    let fixed = "exports.fee = n => n >= 100 ? 0 : 5; // \u{8fd0}\u{8d39}\n";
    let guard = "const test = require('node:test');
const assert = require('node:assert/strict');
const { fee } = require('./\u{8fd0}\u{8d39}.cjs');
test('\u{4f4e}\u{4e8e}\u{9608}\u{503c}', () => assert.equal(fee(99), 5));
test('\u{9ad8}\u{4e8e}\u{9608}\u{503c}', () => assert.equal(fee(101), 0));
";
    let added = "const test = require('node:test');
const assert = require('node:assert/strict');
const { fee } = require('./\u{8fd0}\u{8d39}.cjs');
test('\u{6ee1}\u{4e00}\u{767e}\u{514d}\u{8fd0}\u{8d39}', () => assert.equal(fee(100), 0));
";
    let fx = spawn_fixture(
        "unicode",
        &[
            ("\u{8fd0}\u{8d39}.cjs", module),
            ("\u{8fd0}\u{8d39}.test.cjs", guard),
        ],
    )
    .await;
    write_file(&fx.project, "\u{8fd0}\u{8d39}.cjs", fixed);
    write_file(
        &fx.project,
        "\u{65b0}\u{589e}\u{6d4b}\u{8bd5}.test.cjs",
        added,
    );
    let before = capture_tree(&fx.project);
    let project = fx.project_text();
    let preview = start_preview(&fx.client, &fx.base, &project).await;
    let changed = string_array(&preview["changed"]);
    assert!(changed.contains(&"\u{8fd0}\u{8d39}.cjs".to_string()));
    assert!(changed.contains(&"\u{65b0}\u{589e}\u{6d4b}\u{8bd5}.test.cjs".to_string()));
    let tests = string_array(&preview["tests"]);
    assert!(tests.contains(&"\u{8fd0}\u{8d39}.test.cjs".to_string()));
    assert!(tests.contains(&"\u{65b0}\u{589e}\u{6d4b}\u{8bd5}.test.cjs".to_string()));
    let preview_id = field_str(&preview, "preview_id").to_owned();
    let selection = node_selection(
        &["\u{8fd0}\u{8d39}.test.cjs"],
        Some((
            "\u{65b0}\u{589e}\u{6d4b}\u{8bd5}.test.cjs",
            "\u{6ee1}\u{4e00}\u{767e}\u{514d}\u{8fd0}\u{8d39}",
        )),
    );
    let created = submit_ok(
        &fx.client,
        &fx.base,
        &project,
        &preview_id,
        "key-unicode",
        selection,
    )
    .await;
    let run_id = field_str(&created, "run_id").to_owned();
    let report = wait_report(&fx.client, &fx.base, &run_id).await;
    assert_eq!(field_str(&report, "status"), "completed", "{report}");
    assert_result(&report["result"], "fixed", "assertion_failed", "passed");
    assert_eq!(report["result"]["protected_passed"], json!(true));
    assert_unchanged(&before, &fx.project);
}
