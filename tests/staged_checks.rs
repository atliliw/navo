//! Focused HTTP integration tests for the 0.8.0 staged snapshot and commit match flow.
//!
//! Each test drives the real desktop router against a real temporary Git project
//! with Node's built-in test runner only; no CLI agents are configured.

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
// Passes both guard thresholds (99 and 101) but fails the new case at 100.
const BAD_FEE: &str = "exports.fee = n => n === 100 ? 5 : n > 100 ? 0 : 5;\n";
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
test('free at 101', () => assert.equal(fee(101), 0));
"#;

struct Fixture {
    project: TestDir,
    data: TestDir,
    /// Git baseline commit created by `init_repo`.
    base: String,
    /// HTTP base URL of the spawned desktop service.
    url: String,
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
    let base = init_repo(&project, files);
    let url = spawn_desktop(&project, &data).await;
    Fixture {
        project,
        data,
        base,
        url,
        client: Client::new(),
    }
}

/// Capture every file in the project, including `.git`, so tests detect any
/// source, index, object, ref or stash mutation made by the local-check API.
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
    let source = field_str(preview, "source");
    assert!(matches!(source, "worktree" | "index"), "{source}");
    let comparison = preview
        .get("comparison")
        .unwrap_or_else(|| panic!("missing comparison: {preview}"));
    for key in ["worktree_only", "index_only", "different"] {
        assert_array_field(comparison, key);
    }
    assert!(comparison["identical"].is_boolean(), "{comparison}");
    assert!(
        comparison
            .get("unavailable")
            .is_some_and(|value| value.is_null() || value.is_string()),
        "{comparison}"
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
}

fn assert_match_shape(matched: &Value) {
    let _ = field_str(matched, "status");
    let _ = field_str(matched, "commit");
    let _ = field_str(matched, "base");
    assert!(matched["tree_matches"].is_boolean(), "{matched}");
    assert!(matched["parent_matches"].is_boolean(), "{matched}");
    assert_array_field(matched, "changed_paths");
    let status = field_str(matched, "status");
    assert!(
        [
            "unchanged_head",
            "matched",
            "tree_changed",
            "base_changed",
            "unsupported",
        ]
        .contains(&status),
        "unknown commit match status {status}"
    );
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
        "source",
        "verified_tree",
        "last_commit_match",
    ] {
        assert!(
            report.get(key).is_some(),
            "missing report field {key}: {report}"
        );
    }
    assert!(report["run_id"].is_string(), "{report}");
    let source = field_str(report, "source");
    assert!(matches!(source, "worktree" | "index"), "{source}");
    assert!(
        report["verified_tree"].is_null() || report["verified_tree"].is_string(),
        "{report}"
    );
    if !report["last_commit_match"].is_null() {
        assert_match_shape(&report["last_commit_match"]);
    }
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

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

fn assert_comparison(
    comparison: &Value,
    worktree_only: &[&str],
    index_only: &[&str],
    different: &[&str],
    identical: bool,
) {
    assert_eq!(
        string_array(&comparison["worktree_only"]),
        strings(worktree_only),
        "{comparison}"
    );
    assert_eq!(
        string_array(&comparison["index_only"]),
        strings(index_only),
        "{comparison}"
    );
    assert_eq!(
        string_array(&comparison["different"]),
        strings(different),
        "{comparison}"
    );
    assert_eq!(comparison["identical"], json!(identical), "{comparison}");
    assert!(comparison["unavailable"].is_null(), "{comparison}");
}

async fn preview_request(
    client: &Client,
    base: &str,
    project: &str,
    source: Option<&str>,
) -> (StatusCode, Value) {
    let mut body = json!({ "project": project });
    if let Some(source) = source {
        body["source"] = json!(source);
    }
    post_json(client, format!("{base}/api/local-checks/preview"), body).await
}

async fn start_preview(client: &Client, base: &str, project: &str, source: Option<&str>) -> Value {
    let (status, preview) = preview_request(client, base, project, source).await;
    assert!(status.is_success(), "preview failed {status}: {preview}");
    assert_preview_shape(&preview);
    preview
}

async fn submit_request(
    client: &Client,
    base: &str,
    project: &str,
    preview_id: &str,
    key: &str,
    selection: Value,
    source: Option<&str>,
) -> (StatusCode, Value) {
    let mut body = json!({
        "project": project,
        "preview_id": preview_id,
        "idempotency_key": key,
        "selection": selection,
    });
    if let Some(source) = source {
        body["source"] = json!(source);
    }
    post_json(client, format!("{base}/api/local-checks"), body).await
}

async fn submit_ok(
    client: &Client,
    base: &str,
    project: &str,
    preview_id: &str,
    key: &str,
    selection: Value,
    source: Option<&str>,
) -> Value {
    let (status, created) =
        submit_request(client, base, project, preview_id, key, selection, source).await;
    assert!(status.is_success(), "submit failed {status}: {created}");
    assert!(!field_str(&created, "run_id").is_empty());
    created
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

async fn get_report(client: &Client, base: &str, id: &str) -> Value {
    let (status, report) = get_json(client, format!("{base}/api/local-checks/{id}")).await;
    assert!(status.is_success(), "report failed {status}: {report}");
    assert_report_shape(&report);
    report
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

async fn freshness(client: &Client, base: &str, project: &str, id: &str) -> bool {
    let (status, body) = post_json(
        client,
        format!("{base}/api/local-checks/{id}/freshness"),
        json!({ "project": project }),
    )
    .await;
    assert!(status.is_success(), "{body}");
    body.get("fresh")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| panic!("missing fresh bool: {body}"))
}

async fn match_commit(client: &Client, base: &str, project: &str, id: &str) -> (StatusCode, Value) {
    post_json(
        client,
        format!("{base}/api/local-checks/{id}/match-commit"),
        json!({ "project": project }),
    )
    .await
}

async fn match_commit_ok(client: &Client, base: &str, project: &str, id: &str) -> Value {
    let (status, matched) = match_commit(client, base, project, id).await;
    assert!(
        status.is_success(),
        "match-commit failed {status}: {matched}"
    );
    assert_match_shape(&matched);
    matched
}

async fn assert_no_sessions(client: &Client, base: &str, data: &Path) {
    let (status, sessions) = get_json(client, format!("{base}/api/sessions")).await;
    assert!(status.is_success());
    assert_eq!(sessions, json!([]));
    let dir = data.join("sessions");
    if dir.exists() {
        assert_eq!(std::fs::read_dir(dir).unwrap().count(), 0);
    }
}

fn node_selection(targets: &[&str], regression: Option<(&str, &str)>) -> Value {
    let mut selection = json!({ "suite": "node", "targets": targets });
    if let Some((path, name)) = regression {
        selection["regression"] = json!({ "path": path, "name": name });
    }
    selection
}

fn fix_selection() -> Value {
    node_selection(
        &["shipping.test.cjs"],
        Some(("fix.test.cjs", "free at 100")),
    )
}

async fn run_check(
    fx: &Fixture,
    source: Option<&str>,
    key: &str,
    selection: Value,
) -> (String, Value) {
    let project = fx.project_text();
    let preview = start_preview(&fx.client, &fx.url, &project, source).await;
    let preview_id = field_str(&preview, "preview_id").to_owned();
    let created = submit_ok(
        &fx.client,
        &fx.url,
        &project,
        &preview_id,
        key,
        selection,
        source,
    )
    .await;
    let run_id = field_str(&created, "run_id").to_owned();
    let report = wait_report(&fx.client, &fx.url, &run_id).await;
    (run_id, report)
}

#[tokio::test]
async fn preview_reports_source_and_comparison_for_partial_staging() {
    let fx = spawn_fixture(
        "preview-src",
        &[("shipping.cjs", OLD_FEE), ("shipping.test.cjs", GUARD_TEST)],
    )
    .await;
    // Stage a broken implementation, then fix it on disk without staging.
    write_file(&fx.project, "shipping.cjs", BAD_FEE);
    write_file(&fx.project, "fix.test.cjs", CORRECT_TEST);
    git(&fx.project, &["add", "shipping.cjs", "fix.test.cjs"]);
    write_file(&fx.project, "shipping.cjs", FIXED_FEE);
    let before = capture_tree(&fx.project);
    let project = fx.project_text();

    let worktree = start_preview(&fx.client, &fx.url, &project, None).await;
    assert_eq!(field_str(&worktree, "source"), "worktree");
    assert_comparison(&worktree["comparison"], &[], &[], &["shipping.cjs"], false);
    let staged = string_array(&worktree["staged"]);
    assert!(staged.contains(&"fix.test.cjs".to_string()));
    assert!(staged.contains(&"shipping.cjs".to_string()));
    assert!(string_array(&worktree["partial"]).contains(&"shipping.cjs".to_string()));

    let index = start_preview(&fx.client, &fx.url, &project, Some("index")).await;
    assert_eq!(field_str(&index, "source"), "index");
    assert_comparison(&index["comparison"], &[], &[], &["shipping.cjs"], false);
    let changed = string_array(&index["changed"]);
    assert_eq!(changed, strings(&["fix.test.cjs", "shipping.cjs"]));
    assert_eq!(string_array(&index["staged"]), changed);
    for key in ["unstaged", "untracked", "partial"] {
        assert!(string_array(&index[key]).is_empty(), "index {key}: {index}");
    }
    let tests = string_array(&index["tests"]);
    assert!(tests.contains(&"shipping.test.cjs".to_string()));
    assert!(tests.contains(&"fix.test.cjs".to_string()));
    assert!(string_array(&index["modules"]).contains(&"shipping.cjs".to_string()));
    assert!(string_array(&index["blocked"]).is_empty());
    assert_unchanged(&before, &fx.project);
}

#[tokio::test]
async fn forgotten_implementation_and_partial_staging_run_exactly_the_selected_source() {
    let fx = spawn_fixture(
        "staged-runs",
        &[("shipping.cjs", OLD_FEE), ("shipping.test.cjs", GUARD_TEST)],
    )
    .await;
    let project = fx.project_text();

    // Forgotten implementation: the fix exists on disk, but only the new test is staged.
    write_file(&fx.project, "shipping.cjs", FIXED_FEE);
    write_file(&fx.project, "fix.test.cjs", CORRECT_TEST);
    git(&fx.project, &["add", "fix.test.cjs"]);
    let before = capture_tree(&fx.project);
    let index = start_preview(&fx.client, &fx.url, &project, Some("index")).await;
    assert_eq!(
        string_array(&index["changed"]),
        strings(&["fix.test.cjs"]),
        "{index}"
    );
    assert_comparison(&index["comparison"], &["shipping.cjs"], &[], &[], false);

    let (_, worktree_report) = run_check(&fx, None, "forgotten-wt", fix_selection()).await;
    assert_result(
        &worktree_report["result"],
        "fixed",
        "assertion_failed",
        "passed",
    );
    assert_eq!(worktree_report["result"]["protected_passed"], json!(true));

    let (_, index_report) = run_check(&fx, Some("index"), "forgotten-idx", fix_selection()).await;
    // Only a test file is staged, so no source fix is present in that version.
    assert_result(
        &index_report["result"],
        "inconclusive",
        "not_run",
        "not_run",
    );
    assert_eq!(index_report["result"]["protected_passed"], json!(null));
    assert_unchanged(&before, &fx.project);

    // Partial staging: the bad implementation is staged while the disk holds the fix.
    write_file(&fx.project, "shipping.cjs", BAD_FEE);
    git(&fx.project, &["add", "shipping.cjs"]);
    write_file(&fx.project, "shipping.cjs", FIXED_FEE);
    let before = capture_tree(&fx.project);
    let index = start_preview(&fx.client, &fx.url, &project, Some("index")).await;
    assert_comparison(&index["comparison"], &[], &[], &["shipping.cjs"], false);
    let (_, staged_bad) = run_check(&fx, Some("index"), "partial-idx", fix_selection()).await;
    assert_result(
        &staged_bad["result"],
        "still_failing",
        "assertion_failed",
        "assertion_failed",
    );
    let (_, disk_fixed) = run_check(&fx, None, "partial-wt", fix_selection()).await;
    assert_result(&disk_fixed["result"], "fixed", "assertion_failed", "passed");
    assert_eq!(disk_fixed["result"]["protected_passed"], json!(true));
    assert_unchanged(&before, &fx.project);

    let reports = list_reports(&fx.client, &fx.url, &project).await;
    assert_eq!(reports.len(), 4, "{reports:?}");
    assert_no_sessions(&fx.client, &fx.url, &fx.data).await;
}

#[tokio::test]
async fn staged_test_contents_differ_from_changed_disk() {
    let fx = spawn_fixture(
        "staged-test",
        &[("shipping.cjs", OLD_FEE), ("shipping.test.cjs", GUARD_TEST)],
    )
    .await;
    // Stage a correct fix and test, then change both on disk without staging.
    write_file(&fx.project, "shipping.cjs", FIXED_FEE);
    write_file(&fx.project, "fix.test.cjs", CORRECT_TEST);
    git(&fx.project, &["add", "shipping.cjs", "fix.test.cjs"]);
    write_file(&fx.project, "shipping.cjs", BAD_FEE);
    write_file(&fx.project, "fix.test.cjs", PASSING_101_TEST);
    let project = fx.project_text();

    let worktree = start_preview(&fx.client, &fx.url, &project, None).await;
    assert_eq!(
        field_str(&worktree["suggested_case"], "name"),
        "free at 101",
        "{worktree}"
    );
    assert_comparison(
        &worktree["comparison"],
        &[],
        &[],
        &["fix.test.cjs", "shipping.cjs"],
        false,
    );

    let index = start_preview(&fx.client, &fx.url, &project, Some("index")).await;
    assert_eq!(
        field_str(&index["suggested_case"], "name"),
        "free at 100",
        "{index}"
    );
    assert_eq!(
        string_array(&index["changed"]),
        strings(&["fix.test.cjs", "shipping.cjs"])
    );
    assert!(string_array(&index["unstaged"]).is_empty());
    assert_comparison(
        &index["comparison"],
        &[],
        &[],
        &["fix.test.cjs", "shipping.cjs"],
        false,
    );

    // The on-disk test file is the version with the "free at 101" case.
    let disk_selection = node_selection(
        &["shipping.test.cjs"],
        Some(("fix.test.cjs", "free at 101")),
    );
    let (_, worktree_report) = run_check(&fx, None, "disk-test-wt", disk_selection).await;
    assert_result(
        &worktree_report["result"],
        "not_reproduced",
        "passed",
        "passed",
    );
    let (_, index_report) = run_check(&fx, Some("index"), "staged-test-idx", fix_selection()).await;
    assert_result(
        &index_report["result"],
        "fixed",
        "assertion_failed",
        "passed",
    );
    assert_eq!(index_report["result"]["protected_passed"], json!(true));
}

#[tokio::test]
async fn index_preview_and_freshness_ignore_unrelated_unstaged_edits() {
    let fx = spawn_fixture(
        "index-stable",
        &[
            ("shipping.cjs", OLD_FEE),
            ("shipping.test.cjs", GUARD_TEST),
            ("notes.txt", "one\n"),
        ],
    )
    .await;
    write_file(&fx.project, "shipping.cjs", FIXED_FEE);
    write_file(&fx.project, "fix.test.cjs", CORRECT_TEST);
    git(&fx.project, &["add", "shipping.cjs", "fix.test.cjs"]);
    let project = fx.project_text();

    // With disk equal to the index there is no comparison difference.
    let initial = start_preview(&fx.client, &fx.url, &project, Some("index")).await;
    assert_eq!(field_str(&initial, "source"), "index");
    assert_comparison(&initial["comparison"], &[], &[], &[], true);
    let initial_id = field_str(&initial, "preview_id").to_owned();
    let fingerprint = field_str(&initial, "fingerprint").to_owned();

    // Unrelated unstaged edits must not change the index digest or preview token.
    write_file(&fx.project, "notes.txt", "draft\n");
    write_file(&fx.project, "scratch.txt", "scratch\n");
    let edited = start_preview(&fx.client, &fx.url, &project, Some("index")).await;
    assert_eq!(field_str(&edited, "fingerprint"), fingerprint);
    assert_comparison(
        &edited["comparison"],
        &["notes.txt", "scratch.txt"],
        &[],
        &[],
        false,
    );
    for key in ["unstaged", "untracked", "partial"] {
        assert!(
            string_array(&edited[key]).is_empty(),
            "index {key}: {edited}"
        );
    }
    assert_eq!(
        string_array(&edited["changed"]),
        strings(&["fix.test.cjs", "shipping.cjs"])
    );

    let before = capture_tree(&fx.project);
    let created = submit_ok(
        &fx.client,
        &fx.url,
        &project,
        &initial_id,
        "index-unrelated",
        fix_selection(),
        Some("index"),
    )
    .await;
    let run_id = field_str(&created, "run_id").to_owned();
    let report = wait_report(&fx.client, &fx.url, &run_id).await;
    assert_result(&report["result"], "fixed", "assertion_failed", "passed");
    assert!(freshness(&fx.client, &fx.url, &project, &run_id).await);
    assert_unchanged(&before, &fx.project);

    // A worktree preview becomes stale when the disk changes.
    let worktree = start_preview(&fx.client, &fx.url, &project, None).await;
    let worktree_id = field_str(&worktree, "preview_id").to_owned();
    write_file(&fx.project, "notes.txt", "draft two\n");
    let (status, stale_worktree) = submit_request(
        &fx.client,
        &fx.url,
        &project,
        &worktree_id,
        "stale-wt",
        fix_selection(),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale_worktree}");

    // Staging new content invalidates both an index preview and existing freshness.
    let stale_index = start_preview(&fx.client, &fx.url, &project, Some("index")).await;
    let stale_id = field_str(&stale_index, "preview_id").to_owned();
    write_file(&fx.project, "shipping.cjs", BAD_FEE);
    git(&fx.project, &["add", "shipping.cjs"]);
    let before = capture_tree(&fx.project);
    let (status, rejected) = submit_request(
        &fx.client,
        &fx.url,
        &project,
        &stale_id,
        "stale-index",
        fix_selection(),
        Some("index"),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{rejected}");
    assert!(!freshness(&fx.client, &fx.url, &project, &run_id).await);
    assert_unchanged(&before, &fx.project);
}

#[tokio::test]
async fn source_tokens_must_match_and_legacy_requests_default_to_worktree() {
    let fx = spawn_fixture(
        "source-token",
        &[
            ("shipping.cjs", OLD_FEE),
            ("shipping.test.cjs", GUARD_TEST),
            ("notes.txt", "one\n"),
        ],
    )
    .await;
    write_file(&fx.project, "shipping.cjs", FIXED_FEE);
    write_file(&fx.project, "fix.test.cjs", CORRECT_TEST);
    git(&fx.project, &["add", "shipping.cjs", "fix.test.cjs"]);
    let before = capture_tree(&fx.project);
    let project = fx.project_text();

    // Legacy calls that omit source default to the worktree.
    let legacy = start_preview(&fx.client, &fx.url, &project, None).await;
    assert_eq!(field_str(&legacy, "source"), "worktree");
    assert_comparison(&legacy["comparison"], &[], &[], &[], true);
    let legacy_id = field_str(&legacy, "preview_id").to_owned();
    let (status, mismatch) = submit_request(
        &fx.client,
        &fx.url,
        &project,
        &legacy_id,
        "wrong-source-1",
        fix_selection(),
        Some("index"),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{mismatch}");

    let index = start_preview(&fx.client, &fx.url, &project, Some("index")).await;
    assert_eq!(field_str(&index, "source"), "index");
    let index_id = field_str(&index, "preview_id").to_owned();
    let (status, mismatch) = submit_request(
        &fx.client,
        &fx.url,
        &project,
        &index_id,
        "wrong-source-2",
        fix_selection(),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{mismatch}");

    let (status, invalid) = preview_request(&fx.client, &fx.url, &project, Some("staged")).await;
    assert!(
        status.is_client_error(),
        "invalid source accepted: {invalid}"
    );
    assert!(list_reports(&fx.client, &fx.url, &project).await.is_empty());

    // Legacy submit without source produces a legacy worktree report.
    let legacy_submit = start_preview(&fx.client, &fx.url, &project, None).await;
    let legacy_submit_id = field_str(&legacy_submit, "preview_id").to_owned();
    let created = submit_ok(
        &fx.client,
        &fx.url,
        &project,
        &legacy_submit_id,
        "legacy-submit",
        fix_selection(),
        None,
    )
    .await;
    let run_id = field_str(&created, "run_id").to_owned();
    let report = wait_report(&fx.client, &fx.url, &run_id).await;
    assert_eq!(field_str(&report, "source"), "worktree");
    assert!(report["verified_tree"].is_null(), "{report}");
    assert!(report["last_commit_match"].is_null(), "{report}");
    assert_result(&report["result"], "fixed", "assertion_failed", "passed");

    // An explicit index submit records the verified index tree.
    let (_, index_report) = run_check(&fx, Some("index"), "index-submit", fix_selection()).await;
    assert_eq!(field_str(&index_report, "source"), "index");
    // Both reports verified the same exact selection on the same baseline.
    let worktree_digest = field_str(&report, "selection_digest");
    assert!(!worktree_digest.is_empty());
    assert_eq!(
        field_str(&index_report, "selection_digest"),
        worktree_digest
    );
    assert!(
        !field_str(&index_report, "verified_tree").is_empty(),
        "{index_report}"
    );
    assert!(index_report["last_commit_match"].is_null());
    assert_result(
        &index_report["result"],
        "fixed",
        "assertion_failed",
        "passed",
    );

    assert_unchanged(&before, &fx.project);
    assert_no_sessions(&fx.client, &fx.url, &fx.data).await;
}

#[tokio::test]
async fn match_commit_reports_exact_tree_without_executing_or_touching_project() {
    let fx = spawn_fixture(
        "match-exact",
        &[
            ("shipping.cjs", OLD_FEE),
            ("shipping.test.cjs", GUARD_TEST),
            ("notes.txt", "one\n"),
        ],
    )
    .await;
    // Keep an existing stash to verify Git state stays untouched.
    write_file(&fx.project, "notes.txt", "draft\n");
    git(&fx.project, &["add", "notes.txt"]);
    git(&fx.project, &["stash", "push", "-q", "-m", "keep"]);
    let stash_before = git_text(&fx.project, &["stash", "list"]);
    assert!(!stash_before.trim().is_empty());

    write_file(&fx.project, "shipping.cjs", FIXED_FEE);
    write_file(&fx.project, "fix.test.cjs", CORRECT_TEST);
    git(&fx.project, &["add", "shipping.cjs", "fix.test.cjs"]);
    let project = fx.project_text();
    let before = capture_tree(&fx.project);
    let (run_id, report) = run_check(&fx, Some("index"), "match-run", fix_selection()).await;
    assert_result(&report["result"], "fixed", "assertion_failed", "passed");
    assert_eq!(field_str(&report, "source"), "index");
    let verified_tree = field_str(&report, "verified_tree").to_owned();
    assert!(!verified_tree.is_empty());
    assert!(report["last_commit_match"].is_null());
    assert_unchanged(&before, &fx.project);

    // Before committing, the latest HEAD is still the verified base.
    let unchanged = match_commit_ok(&fx.client, &fx.url, &project, &run_id).await;
    assert_eq!(field_str(&unchanged, "status"), "unchanged_head");
    assert_eq!(field_str(&unchanged, "commit"), fx.base.as_str());
    assert_eq!(field_str(&unchanged, "base"), fx.base.as_str());
    assert_unchanged(&before, &fx.project);

    git(&fx.project, &["commit", "-q", "-m", "fix"]);
    let head = git_text(&fx.project, &["rev-parse", "HEAD"])
        .trim()
        .to_owned();
    assert_ne!(head, fx.base);
    let before_match = capture_tree(&fx.project);
    let matched = match_commit_ok(&fx.client, &fx.url, &project, &run_id).await;
    assert_eq!(field_str(&matched, "status"), "matched", "{matched}");
    assert_eq!(field_str(&matched, "commit"), head.as_str());
    assert_eq!(field_str(&matched, "base"), fx.base.as_str());
    assert_eq!(matched["tree_matches"], json!(true));
    assert_eq!(matched["parent_matches"], json!(true));
    assert!(
        string_array(&matched["changed_paths"]).is_empty(),
        "{matched}"
    );
    assert_unchanged(&before_match, &fx.project);

    let stored = get_report(&fx.client, &fx.url, &run_id).await;
    assert_eq!(field_str(&stored, "source"), "index");
    assert_eq!(field_str(&stored, "verified_tree"), verified_tree);
    assert_result(&stored["result"], "fixed", "assertion_failed", "passed");
    let recorded = &stored["last_commit_match"];
    assert_eq!(field_str(recorded, "status"), "matched");
    assert_eq!(field_str(recorded, "commit"), head.as_str());
    assert_eq!(field_str(recorded, "base"), fx.base.as_str());
    assert_eq!(recorded["tree_matches"], json!(true));
    assert_eq!(recorded["parent_matches"], json!(true));
    assert!(list_reports(&fx.client, &fx.url, &project)
        .await
        .iter()
        .all(|row| row["run_id"] == json!(run_id.as_str())));
    assert_no_sessions(&fx.client, &fx.url, &fx.data).await;

    // A later commit does not rewrite the recorded match until explicitly requested.
    write_file(&fx.project, "notes.txt", "later\n");
    git(&fx.project, &["commit", "-q", "-am", "later"]);
    let head2 = git_text(&fx.project, &["rev-parse", "HEAD"])
        .trim()
        .to_owned();
    assert_ne!(head2, head);
    let stored = get_report(&fx.client, &fx.url, &run_id).await;
    assert_eq!(
        field_str(&stored["last_commit_match"], "commit"),
        head.as_str()
    );
    let latest = match_commit_ok(&fx.client, &fx.url, &project, &run_id).await;
    assert_eq!(field_str(&latest, "commit"), head2.as_str());
    assert!(!matches!(
        field_str(&latest, "status"),
        "matched" | "unchanged_head"
    ));
    assert_eq!(git_text(&fx.project, &["stash", "list"]), stash_before);
}

#[tokio::test]
async fn failed_proof_stays_failed_and_extra_committed_content_is_tree_changed() {
    let fx = spawn_fixture(
        "match-extra",
        &[("shipping.cjs", OLD_FEE), ("shipping.test.cjs", GUARD_TEST)],
    )
    .await;
    let project = fx.project_text();

    // Failed index proof: the staged implementation is still broken.
    write_file(&fx.project, "shipping.cjs", BAD_FEE);
    write_file(&fx.project, "fix.test.cjs", CORRECT_TEST);
    git(&fx.project, &["add", "shipping.cjs", "fix.test.cjs"]);
    let (failed_id, failed) = run_check(&fx, Some("index"), "failed-run", fix_selection()).await;
    assert_result(
        &failed["result"],
        "still_failing",
        "assertion_failed",
        "assertion_failed",
    );
    let failed_tree = field_str(&failed, "verified_tree").to_owned();
    assert!(!failed_tree.is_empty());
    git(&fx.project, &["commit", "-q", "-m", "broken"]);
    let head1 = git_text(&fx.project, &["rev-parse", "HEAD"])
        .trim()
        .to_owned();
    let matched = match_commit_ok(&fx.client, &fx.url, &project, &failed_id).await;
    assert_eq!(field_str(&matched, "status"), "matched", "{matched}");
    assert_eq!(field_str(&matched, "commit"), head1.as_str());
    assert_eq!(field_str(&matched, "base"), fx.base.as_str());
    assert_eq!(matched["tree_matches"], json!(true));
    assert_eq!(matched["parent_matches"], json!(true));
    let stored_failed = get_report(&fx.client, &fx.url, &failed_id).await;
    assert_result(
        &stored_failed["result"],
        "still_failing",
        "assertion_failed",
        "assertion_failed",
    );
    assert_eq!(
        field_str(&stored_failed["last_commit_match"], "status"),
        "matched"
    );

    // Another index run with the real fix, then commit an extra file with it.
    write_file(&fx.project, "shipping.cjs", FIXED_FEE);
    git(&fx.project, &["add", "shipping.cjs"]);
    let (fixed_id, fixed) = run_check(&fx, Some("index"), "fixed-run", fix_selection()).await;
    assert_result(&fixed["result"], "fixed", "assertion_failed", "passed");
    assert_eq!(field_str(&fixed, "head"), head1.as_str());
    let fixed_tree = field_str(&fixed, "verified_tree").to_owned();
    assert_ne!(fixed_tree, failed_tree);

    write_file(&fx.project, "extra.txt", "extra\n");
    git(&fx.project, &["add", "extra.txt"]);
    git(&fx.project, &["commit", "-q", "-m", "fix and extra"]);
    let head2 = git_text(&fx.project, &["rev-parse", "HEAD"])
        .trim()
        .to_owned();
    assert_ne!(head2, head1);
    let before_match = capture_tree(&fx.project);
    let extra_match = match_commit_ok(&fx.client, &fx.url, &project, &fixed_id).await;
    assert_eq!(
        field_str(&extra_match, "status"),
        "tree_changed",
        "{extra_match}"
    );
    assert_eq!(field_str(&extra_match, "commit"), head2.as_str());
    assert_eq!(field_str(&extra_match, "base"), head1.as_str());
    assert_eq!(extra_match["tree_matches"], json!(false));
    assert_eq!(extra_match["parent_matches"], json!(true));
    assert_eq!(
        string_array(&extra_match["changed_paths"]),
        strings(&["extra.txt"])
    );
    assert_unchanged(&before_match, &fx.project);

    let stored_fixed = get_report(&fx.client, &fx.url, &fixed_id).await;
    assert_result(
        &stored_fixed["result"],
        "fixed",
        "assertion_failed",
        "passed",
    );
    assert_eq!(
        field_str(&stored_fixed["last_commit_match"], "status"),
        "tree_changed"
    );
    assert_eq!(
        field_str(&stored_fixed["last_commit_match"], "commit"),
        head2.as_str()
    );
    let stored_failed = get_report(&fx.client, &fx.url, &failed_id).await;
    assert_result(
        &stored_failed["result"],
        "still_failing",
        "assertion_failed",
        "assertion_failed",
    );
    let reports = list_reports(&fx.client, &fx.url, &project).await;
    assert_eq!(reports.len(), 2, "{reports:?}");
    assert_no_sessions(&fx.client, &fx.url, &fx.data).await;
}

#[tokio::test]
async fn history_restart_keeps_report_match_and_legacy_records() {
    let fx = spawn_fixture(
        "restart",
        &[("shipping.cjs", OLD_FEE), ("shipping.test.cjs", GUARD_TEST)],
    )
    .await;
    write_file(&fx.project, "shipping.cjs", FIXED_FEE);
    write_file(&fx.project, "fix.test.cjs", CORRECT_TEST);
    git(&fx.project, &["add", "shipping.cjs", "fix.test.cjs"]);
    let project = fx.project_text();
    let (run_id, report) = run_check(&fx, Some("index"), "restart-run", fix_selection()).await;
    assert_result(&report["result"], "fixed", "assertion_failed", "passed");
    let verified_tree = field_str(&report, "verified_tree").to_owned();
    assert!(!verified_tree.is_empty());
    git(&fx.project, &["commit", "-q", "-m", "fix"]);
    let head = git_text(&fx.project, &["rev-parse", "HEAD"])
        .trim()
        .to_owned();
    let matched = match_commit_ok(&fx.client, &fx.url, &project, &run_id).await;
    assert_eq!(field_str(&matched, "status"), "matched", "{matched}");
    assert_eq!(field_str(&matched, "commit"), head.as_str());

    // Restart the desktop service against the same project data directory.
    let base2 = spawn_desktop(&fx.project, &fx.data).await;
    let restored = get_report(&fx.client, &base2, &run_id).await;
    assert_eq!(field_str(&restored, "source"), "index");
    assert_eq!(field_str(&restored, "verified_tree"), verified_tree);
    assert_result(&restored["result"], "fixed", "assertion_failed", "passed");
    let recorded = &restored["last_commit_match"];
    assert_eq!(field_str(recorded, "status"), "matched");
    assert_eq!(field_str(recorded, "commit"), head.as_str());
    assert_eq!(field_str(recorded, "base"), fx.base.as_str());
    let reports = list_reports(&fx.client, &base2, &project).await;
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert_eq!(field_str(&reports[0], "run_id"), run_id.as_str());
    let before = capture_tree(&fx.project);
    let rematched = match_commit_ok(&fx.client, &base2, &project, &run_id).await;
    assert_eq!(field_str(&rematched, "status"), "matched", "{rematched}");
    assert_eq!(field_str(&rematched, "commit"), head.as_str());
    assert_unchanged(&before, &fx.project);
    assert_no_sessions(&fx.client, &base2, &fx.data).await;

    // A persisted legacy report without the new fields loads as worktree-only.
    let path = fx
        .data
        .join("local-checks")
        .join("reports")
        .join(format!("{run_id}.json"));
    let mut raw: Value =
        serde_json::from_slice(&std::fs::read(&path).expect("read report")).expect("report JSON");
    for key in ["source", "verified_tree", "last_commit_match"] {
        let _ = raw.as_object_mut().expect("report object").remove(key);
    }
    std::fs::write(&path, serde_json::to_vec_pretty(&raw).expect("encode")).expect("write report");
    let base3 = spawn_desktop(&fx.project, &fx.data).await;
    let legacy = get_report(&fx.client, &base3, &run_id).await;
    assert_eq!(field_str(&legacy, "source"), "worktree");
    assert!(legacy["verified_tree"].is_null(), "{legacy}");
    assert!(legacy["last_commit_match"].is_null(), "{legacy}");
    assert_result(&legacy["result"], "fixed", "assertion_failed", "passed");
    let legacy_match = match_commit_ok(&fx.client, &base3, &project, &run_id).await;
    assert_eq!(
        field_str(&legacy_match, "status"),
        "unsupported",
        "{legacy_match}"
    );
}

#[tokio::test]
async fn fully_staging_unchanged_worktree_content_keeps_worktree_report_fresh() {
    let fx = spawn_fixture(
        "stage-fresh",
        &[("shipping.cjs", OLD_FEE), ("shipping.test.cjs", GUARD_TEST)],
    )
    .await;
    write_file(&fx.project, "shipping.cjs", FIXED_FEE);
    write_file(&fx.project, "fix.test.cjs", CORRECT_TEST);
    let (run_id, report) = run_check(&fx, None, "stage-fresh-wt", fix_selection()).await;
    assert_result(&report["result"], "fixed", "assertion_failed", "passed");
    let project = fx.project_text();
    assert!(freshness(&fx.client, &fx.url, &project, &run_id).await);

    // Staging the exact same content does not invalidate the worktree report.
    git(&fx.project, &["add", "shipping.cjs", "fix.test.cjs"]);
    assert!(freshness(&fx.client, &fx.url, &project, &run_id).await);

    // A real content edit still invalidates it.
    write_file(&fx.project, "shipping.cjs", BAD_FEE);
    assert!(!freshness(&fx.client, &fx.url, &project, &run_id).await);
}

#[tokio::test]
async fn preview_comparison_is_unavailable_when_a_source_has_excluded_files() {
    let fx = spawn_fixture(
        "compare-blocked",
        &[("shipping.cjs", OLD_FEE), ("shipping.test.cjs", GUARD_TEST)],
    )
    .await;
    write_file(&fx.project, "shipping.cjs", FIXED_FEE);
    write_file(&fx.project, "fix.test.cjs", CORRECT_TEST);
    git(&fx.project, &["add", "shipping.cjs", "fix.test.cjs"]);
    let project = fx.project_text();

    let identical = start_preview(&fx.client, &fx.url, &project, Some("index")).await;
    assert_eq!(identical["comparison"]["identical"], json!(true));
    assert!(identical["comparison"]["unavailable"].is_null());

    // An excluded sensitive draft makes the comparison incomplete; it must not
    // be presented as identical versions.
    write_file(&fx.project, ".env", "TOKEN=local-secret\n");
    let blocked = start_preview(&fx.client, &fx.url, &project, Some("index")).await;
    assert_eq!(field_str(&blocked, "source"), "index");
    assert!(string_array(&blocked["blocked"]).is_empty(), "{blocked}");
    assert_eq!(
        blocked["comparison"]["identical"],
        json!(false),
        "{blocked}"
    );
    assert!(
        field_str(&blocked["comparison"], "unavailable").contains("blocked or excluded"),
        "{blocked}"
    );
    assert!(string_array(&blocked["comparison"]["worktree_only"]).is_empty());
    assert!(string_array(&blocked["comparison"]["index_only"]).is_empty());
    assert!(string_array(&blocked["comparison"]["different"]).is_empty());
}

#[tokio::test]
async fn preview_diff_api_returns_bounded_text_lines_without_touching_project() {
    let fx = spawn_fixture(
        "preview-diff",
        &[("shipping.cjs", OLD_FEE), ("shipping.test.cjs", GUARD_TEST)],
    )
    .await;
    write_file(&fx.project, "shipping.cjs", BAD_FEE);
    write_file(&fx.project, "fix.test.cjs", CORRECT_TEST);
    git(&fx.project, &["add", "shipping.cjs", "fix.test.cjs"]);
    write_file(&fx.project, "shipping.cjs", FIXED_FEE);
    let project = fx.project_text();
    let preview = start_preview(&fx.client, &fx.url, &project, Some("index")).await;
    assert_eq!(
        string_array(&preview["comparison"]["different"]),
        strings(&["shipping.cjs"])
    );
    let preview_id = field_str(&preview, "preview_id").to_owned();
    let before = capture_tree(&fx.project);

    let (status, diff) = post_json(
        &fx.client,
        format!("{}/api/local-checks/preview-diff", fx.url),
        json!({
            "project": project,
            "preview_id": preview_id,
            "path": "shipping.cjs",
            "category": "different",
        }),
    )
    .await;
    assert!(status.is_success(), "{diff}");
    assert_eq!(field_str(&diff, "path"), "shipping.cjs");
    assert_eq!(field_str(&diff, "category"), "different");
    assert_eq!(field_str(&diff, "left"), "worktree");
    assert_eq!(field_str(&diff, "right"), "index");
    assert_eq!(diff["binary"], json!(false));
    assert!(diff["unavailable"].is_null(), "{diff}");
    let lines = diff["lines"].as_array().expect("diff lines");
    assert!(!lines.is_empty());
    assert!(lines.iter().any(|line| line["kind"] == json!("remove")
        && line["text"]
            .as_str()
            .is_some_and(|text| text.contains("n >= 100"))));
    assert!(lines.iter().any(|line| line["kind"] == json!("add")
        && line["text"]
            .as_str()
            .is_some_and(|text| text.contains("n === 100"))));
    assert_unchanged(&before, &fx.project);

    // A path outside the selected category or an unsafe path is rejected.
    let (status, rejected) = post_json(
        &fx.client,
        format!("{}/api/local-checks/preview-diff", fx.url),
        json!({
            "project": project,
            "preview_id": preview_id,
            "path": "shipping.test.cjs",
            "category": "different",
        }),
    )
    .await;
    assert!(status.is_client_error(), "{rejected}");
    let (status, rejected) = post_json(
        &fx.client,
        format!("{}/api/local-checks/preview-diff", fx.url),
        json!({
            "project": project,
            "preview_id": preview_id,
            "path": "../escape",
            "category": "different",
        }),
    )
    .await;
    assert!(status.is_client_error(), "{rejected}");

    // A diff request without the original preview token is rejected.
    let (status, rejected) = post_json(
        &fx.client,
        format!("{}/api/local-checks/preview-diff", fx.url),
        json!({ "project": project, "path": "shipping.cjs", "category": "different" }),
    )
    .await;
    assert!(status.is_client_error(), "{rejected}");

    // Editing the file after the preview must not show content that differs
    // from the original preview; the pinned request returns a conflict.
    write_file(&fx.project, "shipping.cjs", OLD_FEE);
    let (status, stale) = post_json(
        &fx.client,
        format!("{}/api/local-checks/preview-diff", fx.url),
        json!({
            "project": project,
            "preview_id": preview_id,
            "path": "shipping.cjs",
            "category": "different",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");

    // Refreshing the preview produces a new token and diff for the new state.
    write_file(&fx.project, "shipping.cjs", FIXED_FEE);
    let refreshed = start_preview(&fx.client, &fx.url, &project, Some("index")).await;
    let refreshed_id = field_str(&refreshed, "preview_id").to_owned();
    assert_ne!(refreshed_id, preview_id);
    let (status, fresh_diff) = post_json(
        &fx.client,
        format!("{}/api/local-checks/preview-diff", fx.url),
        json!({
            "project": project,
            "preview_id": refreshed_id,
            "path": "shipping.cjs",
            "category": "different",
        }),
    )
    .await;
    assert!(status.is_success(), "{fresh_diff}");
    assert!(fresh_diff["lines"]
        .as_array()
        .is_some_and(|lines| lines.iter().any(|line| line["kind"] == json!("add")
            && line["text"]
                .as_str()
                .is_some_and(|text| text.contains("n === 100")))));
    assert_unchanged(&before, &fx.project);
    assert_no_sessions(&fx.client, &fx.url, &fx.data).await;
}
