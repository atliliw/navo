//! Focused HTTP integration tests for Navo 0.9.0 saved replay conditions
//! and original-condition replay validation.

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
const CHANGED_TEST: &str = r#"const test = require('node:test');
const assert = require('node:assert/strict');
const { fee } = require('./shipping.cjs');
test('free at 100', () => assert.equal(fee(101), 0));
"#;

struct Fixture {
    project: TestDir,
    data: TestDir,
    base: String,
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
    assert_eq!(before, &capture_tree(root)[..], "project tree changed");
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

fn fix_selection() -> Value {
    json!({
        "suite": "node",
        "targets": ["shipping.test.cjs"],
        "regression": { "path": "fix.test.cjs", "name": "free at 100" },
        "sample": null,
    })
}

async fn preview_request(
    client: &Client,
    url: &str,
    project: &str,
    source: Option<&str>,
    replay_from: Option<&str>,
) -> (StatusCode, Value) {
    let mut body = json!({ "project": project });
    if let Some(source) = source {
        body["source"] = json!(source);
    }
    if let Some(replay_from) = replay_from {
        body["replay_from"] = json!(replay_from);
    }
    post_json(client, format!("{url}/api/local-checks/preview"), body).await
}

async fn start_preview(fx: &Fixture, source: Option<&str>, replay_from: Option<&str>) -> Value {
    let project = fx.project_text();
    let (status, preview) =
        preview_request(&fx.client, &fx.url, &project, source, replay_from).await;
    assert!(status.is_success(), "preview failed {status}: {preview}");
    preview
}

async fn submit_request(
    fx: &Fixture,
    preview_id: &str,
    key: &str,
    source: Option<&str>,
    replay_from: Option<&str>,
    selection: Value,
    save_replay: bool,
) -> (StatusCode, Value) {
    let project = fx.project_text();
    let mut body = json!({
        "project": project,
        "preview_id": preview_id,
        "idempotency_key": key,
        "selection": selection,
    });
    if let Some(source) = source {
        body["source"] = json!(source);
    }
    if let Some(replay_from) = replay_from {
        body["replay_from"] = json!(replay_from);
    }
    if save_replay {
        body["save_replay"] = json!(true);
    }
    post_json(&fx.client, format!("{}/api/local-checks", fx.url), body).await
}

async fn wait_report(fx: &Fixture, id: &str) -> Value {
    let url = format!("{}/api/local-checks/{id}", fx.url);
    tokio::time::timeout(Duration::from_secs(90), async {
        loop {
            let (status, report) = get_json(&fx.client, url.clone()).await;
            assert!(status.is_success(), "report failed {status}: {report}");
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

async fn run_check(
    fx: &Fixture,
    source: Option<&str>,
    key: &str,
    selection: Value,
    save_replay: bool,
) -> (String, Value) {
    let preview = start_preview(fx, source, None).await;
    let preview_id = field_str(&preview, "preview_id").to_owned();
    let (status, created) =
        submit_request(fx, &preview_id, key, source, None, selection, save_replay).await;
    assert!(status.is_success(), "submit failed {status}: {created}");
    let run_id = field_str(&created, "run_id").to_owned();
    let report = wait_report(fx, &run_id).await;
    (run_id, report)
}

async fn detail_report(fx: &Fixture, id: &str) -> Value {
    let project = fx.project_text();
    let response = fx
        .client
        .get(format!(
            "{}/api/local-checks/{id}?project={}",
            fx.url,
            urlencode(&project)
        ))
        .send()
        .await
        .expect("detail request");
    assert!(response.status().is_success());
    response.json().await.expect("detail JSON")
}

fn urlencode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~' | b':' | b'/') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

async fn list_reports(fx: &Fixture) -> Vec<Value> {
    let project = fx.project_text();
    let response = fx
        .client
        .get(format!("{}/api/local-checks", fx.url))
        .query(&[("project", project)])
        .send()
        .await
        .expect("list reports");
    assert!(response.status().is_success());
    response.json().await.expect("list JSON")
}

#[tokio::test]
async fn replay_conditions_require_opt_in_validate_content_and_run_again() {
    let fx = spawn_fixture(
        "replay-flow",
        &[
            ("shipping.cjs", OLD_FEE),
            ("shipping.test.cjs", GUARD_TEST),
            ("fix.test.cjs", CORRECT_TEST),
        ],
    )
    .await;
    let project = fx.project_text();
    let selection = fix_selection();
    write_file(&fx.project, "shipping.cjs", BAD_FEE);

    // Without explicit opt-in no replay condition or test name is saved.
    let (plain_id, plain) = run_check(&fx, None, "plain-fail", selection.clone(), false).await;
    assert_eq!(field_str(&plain, "status"), "completed");
    assert_eq!(field_str(&plain["result"], "outcome"), "still_failing");
    assert_eq!(plain["replay_available"], json!(false));
    assert!(plain.get("replay").is_none_or(Value::is_null));
    let (status, replay_preview) =
        preview_request(&fx.client, &fx.url, &project, None, Some(&plain_id)).await;
    assert!(status.is_success(), "{replay_preview}");
    assert_eq!(replay_preview["replay"]["available"], json!(false));
    assert_eq!(
        field_str(&replay_preview["replay"]["differences"][0], "kind"),
        "no_condition"
    );
    let no_condition_preview = field_str(&replay_preview, "preview_id").to_owned();
    let (status, rejected) = submit_request(
        &fx,
        &no_condition_preview,
        "no-condition-submit",
        None,
        Some(&plain_id),
        selection.clone(),
        false,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{rejected}");

    // Opt-in saves restricted condition fields only after a completed result.
    let (original_id, original) = run_check(&fx, None, "saved-fail", selection.clone(), true).await;
    assert_eq!(original["replay_available"], json!(true));
    let detail = detail_report(&fx, &original_id).await;
    let replay = &detail["replay"];
    assert_eq!(field_str(replay, "case_path"), "fix.test.cjs");
    assert_eq!(field_str(replay, "case_name"), "free at 100");
    assert_eq!(field_str(replay, "base_head"), fx.base.as_str());
    assert_eq!(field_str(replay, "runner"), "node");
    assert!(field_str(replay, "runner_version").starts_with('v'));
    assert_eq!(field_str(replay, "root_report_id"), original_id.as_str());
    assert!(replay["previous_report_id"].is_null());
    let protected = replay["protected"].as_array().expect("protected list");
    assert_eq!(protected.len(), 1);
    assert_eq!(field_str(&protected[0], "path"), "shipping.test.cjs");
    assert_eq!(field_str(&protected[0], "sha256").len(), 64);
    let saved_text = serde_json::to_string(&detail).unwrap();
    assert!(!saved_text.contains("free at 100', () =>"));
    assert!(!saved_text.contains(&project));

    // History list exposes availability only, not condition details.
    let rows = list_reports(&fx).await;
    let row = rows
        .iter()
        .find(|row| field_str(row, "run_id") == original_id)
        .unwrap();
    assert_eq!(row["replay_available"], json!(true));
    assert!(row.get("replay").is_none() || row["replay"].is_null());
    assert!(!serde_json::to_string(row).unwrap().contains("fix.test.cjs"));

    // Same path and test name with changed assertions is rejected before tests.
    write_file(&fx.project, "fix.test.cjs", CHANGED_TEST);
    let changed = start_preview(&fx, None, Some(&original_id)).await;
    assert_eq!(changed["source"], json!("worktree"));
    assert_eq!(changed["replay"]["available"], json!(false));
    let differences = changed["replay"]["differences"].as_array().unwrap();
    assert!(differences.iter().any(|item| {
        field_str(item, "kind") == "case_changed" && field_str(item, "path") == "fix.test.cjs"
    }));
    let changed_preview_id = field_str(&changed, "preview_id").to_owned();
    let (status, rejected) = submit_request(
        &fx,
        &changed_preview_id,
        "changed-test",
        None,
        Some(&original_id),
        selection.clone(),
        false,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{rejected}");
    assert_eq!(list_reports(&fx).await.len(), 2);

    // Modified protected test, missing case and changed HEAD are all reported.
    write_file(&fx.project, "fix.test.cjs", CORRECT_TEST);
    write_file(
        &fx.project,
        "shipping.test.cjs",
        &format!("{GUARD_TEST}// changed\n"),
    );
    let protected = start_preview(&fx, None, Some(&original_id)).await;
    assert_eq!(protected["replay"]["available"], json!(false));
    assert!(protected["replay"]["differences"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| field_str(item, "kind") == "protected_changed"
            && field_str(item, "path") == "shipping.test.cjs"));
    write_file(&fx.project, "shipping.test.cjs", GUARD_TEST);
    std::fs::remove_file(fx.project.join("fix.test.cjs")).unwrap();
    let missing = start_preview(&fx, None, Some(&original_id)).await;
    assert!(missing["replay"]["differences"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| field_str(item, "kind") == "case_missing"
            && field_str(item, "path") == "fix.test.cjs"));

    // Restore the test, fix only the implementation: replay succeeds.
    write_file(&fx.project, "fix.test.cjs", CORRECT_TEST);
    write_file(&fx.project, "shipping.cjs", FIXED_FEE);
    let valid = start_preview(&fx, None, Some(&original_id)).await;
    assert_eq!(valid["replay"]["available"], json!(true));
    assert_eq!(valid["replay"]["source"], json!("worktree"));
    assert_eq!(valid["replay"]["selection"], selection.clone());
    let valid_preview_id = field_str(&valid, "preview_id").to_owned();

    // Dropping replay_from or changing the selection cannot bypass the token.
    let (status, omitted) = submit_request(
        &fx,
        &valid_preview_id,
        "omitted-replay",
        None,
        None,
        selection.clone(),
        false,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{omitted}");
    let mut swapped = selection.clone();
    swapped["targets"] = json!([]);
    let (status, swapped_result) = submit_request(
        &fx,
        &valid_preview_id,
        "swapped-selection",
        None,
        Some(&original_id),
        swapped,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{swapped_result}");

    // Editing the test after preview is caught at confirmation time.
    let confirm_preview = start_preview(&fx, None, Some(&original_id)).await;
    assert_eq!(confirm_preview["replay"]["available"], json!(true));
    let confirm_preview_id = field_str(&confirm_preview, "preview_id").to_owned();
    write_file(&fx.project, "fix.test.cjs", CHANGED_TEST);
    let (status, stale) = submit_request(
        &fx,
        &confirm_preview_id,
        "changed-after-preview",
        None,
        Some(&original_id),
        selection.clone(),
        false,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");
    write_file(&fx.project, "fix.test.cjs", CORRECT_TEST);

    // Successful replay writes an independent report and keeps the failure.
    let before_replay = capture_tree(&fx.project);
    let replay_preview = start_preview(&fx, None, Some(&original_id)).await;
    let replay_preview_id = field_str(&replay_preview, "preview_id").to_owned();
    let (status, created) = submit_request(
        &fx,
        &replay_preview_id,
        "replay-fixed",
        None,
        Some(&original_id),
        selection.clone(),
        false,
    )
    .await;
    assert!(status.is_success(), "{created}");
    let replay_id = field_str(&created, "run_id").to_owned();
    let replayed = wait_report(&fx, &replay_id).await;
    assert_eq!(field_str(&replayed["result"], "outcome"), "fixed");
    assert_eq!(field_str(&replayed, "source"), "worktree");
    assert_eq!(replayed["replay_available"], json!(true));
    assert_eq!(
        field_str(&replayed["replay"], "root_report_id"),
        original_id.as_str()
    );
    assert_eq!(
        field_str(&replayed["replay"], "previous_report_id"),
        original_id.as_str()
    );
    assert_eq!(
        field_str(&replayed["replay"], "condition_digest"),
        field_str(replay, "condition_digest")
    );
    let original_after = detail_report(&fx, &original_id).await;
    assert_eq!(
        field_str(&original_after["result"], "outcome"),
        "still_failing"
    );
    assert_unchanged(&before_replay, &fx.project);
    let (status, _) = preview_request(&fx.client, &fx.url, &project, None, Some(&replay_id)).await;
    assert!(status.is_success());

    // Changing HEAD makes the saved baseline mismatch.
    git(&fx.project, &["add", "-A"]);
    git(&fx.project, &["commit", "-q", "-m", "fixed"]);
    let baseline = start_preview(&fx, None, Some(&original_id)).await;
    assert_eq!(baseline["replay"]["available"], json!(false));
    assert!(baseline["replay"]["differences"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| field_str(item, "kind") == "baseline_changed"));
}

#[tokio::test]
async fn replay_can_verify_the_staged_source_independently_and_parent_delete_invalidates() {
    let fx = spawn_fixture(
        "replay-index",
        &[
            ("shipping.cjs", OLD_FEE),
            ("shipping.test.cjs", GUARD_TEST),
            ("fix.test.cjs", CORRECT_TEST),
        ],
    )
    .await;
    let project = fx.project_text();
    let selection = fix_selection();
    write_file(&fx.project, "shipping.cjs", BAD_FEE);
    let (original_id, original) = run_check(&fx, None, "wt-fail", selection.clone(), true).await;
    assert_eq!(field_str(&original["result"], "outcome"), "still_failing");

    // Stage the implementation fix and the unchanged test, then replay the
    // original condition explicitly against the staged area.
    write_file(&fx.project, "shipping.cjs", FIXED_FEE);
    git(&fx.project, &["add", "shipping.cjs"]);
    let before = capture_tree(&fx.project);
    let staged = start_preview(&fx, Some("index"), Some(&original_id)).await;
    assert_eq!(staged["source"], json!("index"));
    assert_eq!(staged["replay"]["available"], json!(true));
    assert_eq!(staged["replay"]["source"], json!("index"));
    assert_eq!(staged["replay"]["selection"], selection.clone());
    let preview_id = field_str(&staged, "preview_id").to_owned();
    let (status, created) = submit_request(
        &fx,
        &preview_id,
        "idx-replay",
        Some("index"),
        Some(&original_id),
        selection.clone(),
        false,
    )
    .await;
    assert!(status.is_success(), "{created}");
    let run_id = field_str(&created, "run_id").to_owned();
    let report = wait_report(&fx, &run_id).await;
    assert_eq!(field_str(&report["result"], "outcome"), "fixed");
    assert_eq!(field_str(&report, "source"), "index");
    assert_eq!(
        field_str(&report["replay"], "previous_report_id"),
        original_id.as_str()
    );
    assert_eq!(
        field_str(&report["replay"], "root_report_id"),
        original_id.as_str()
    );
    // The original worktree failure stays intact and no worktree result moved.
    let original_after = detail_report(&fx, &original_id).await;
    assert_eq!(field_str(&original_after, "source"), "worktree");
    assert_eq!(
        field_str(&original_after["result"], "outcome"),
        "still_failing"
    );
    assert_unchanged(&before, &fx.project);

    // Deleting the parent invalidates a pending replay preview token.
    let pending = start_preview(&fx, Some("index"), Some(&original_id)).await;
    assert_eq!(pending["replay"]["available"], json!(true));
    let pending_id = field_str(&pending, "preview_id").to_owned();
    let response = fx
        .client
        .delete(format!("{}/api/local-checks/{original_id}", fx.url))
        .header("Origin", origin_of(&fx.url))
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success());
    let (status, rejected) = submit_request(
        &fx,
        &pending_id,
        "after-parent-delete",
        Some("index"),
        Some(&original_id),
        selection.clone(),
        false,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{rejected}");

    // Clearing history removes saved conditions with the reports.
    let response = fx
        .client
        .delete(format!("{}/api/local-checks/{run_id}", fx.url))
        .header("Origin", origin_of(&fx.url))
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success());
    assert!(list_reports(&fx).await.is_empty());
    let detail_url = format!("{}/api/local-checks/{run_id}", fx.url);
    let (status, _) = get_json(&fx.client, detail_url).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let _ = project;
    let _ = fx.data;
}

#[tokio::test]
async fn sample_and_cargo_runs_never_save_replay_conditions() {
    let fx = spawn_fixture(
        "replay-sample",
        &[("shipping.cjs", OLD_FEE), ("shipping.test.cjs", GUARD_TEST)],
    )
    .await;
    let selection = json!({
        "suite": "node",
        "targets": ["shipping.test.cjs"],
        "sample": { "module": "shipping.cjs", "export": "fee", "args": [100], "expected": 0 },
    });
    let (_, report) = run_check(&fx, None, "sample-run", selection, true).await;
    assert_eq!(field_str(&report, "status"), "completed");
    assert_eq!(report["replay_available"], json!(false));
    let detail = detail_report(&fx, field_str(&report, "run_id")).await;
    assert!(detail.get("replay").is_none() || detail["replay"].is_null());
    let text = serde_json::to_string(&detail).unwrap();
    assert!(!text.contains("shipping.cjs"));
    assert!(!text.contains("[100]"));
}

#[tokio::test]
async fn failed_replay_can_be_retried_and_keeps_root_evidence_links() {
    let fx = spawn_fixture(
        "replay-retry",
        &[
            ("shipping.cjs", OLD_FEE),
            ("shipping.test.cjs", GUARD_TEST),
            ("fix.test.cjs", CORRECT_TEST),
        ],
    )
    .await;
    let selection = fix_selection();
    write_file(&fx.project, "shipping.cjs", BAD_FEE);
    let (original_id, original) =
        run_check(&fx, None, "retry-original", selection.clone(), true).await;
    assert_eq!(field_str(&original["result"], "outcome"), "still_failing");

    // Replaying while the implementation still fails creates a new attempt
    // that remains replayable with the original root report link.
    let preview = start_preview(&fx, None, Some(&original_id)).await;
    let preview_id = field_str(&preview, "preview_id").to_owned();
    let (status, created) = submit_request(
        &fx,
        &preview_id,
        "retry-fail-1",
        None,
        Some(&original_id),
        selection.clone(),
        false,
    )
    .await;
    assert!(status.is_success(), "{created}");
    let first_child_id = field_str(&created, "run_id").to_owned();
    let first_child = wait_report(&fx, &first_child_id).await;
    assert_eq!(
        field_str(&first_child["result"], "outcome"),
        "still_failing"
    );
    assert_eq!(
        field_str(&first_child["replay"], "root_report_id"),
        original_id.as_str()
    );
    assert_eq!(
        field_str(&first_child["replay"], "previous_report_id"),
        original_id.as_str()
    );

    // Retry from the failed replay attempt after fixing only the implementation.
    write_file(&fx.project, "shipping.cjs", FIXED_FEE);
    let preview = start_preview(&fx, None, Some(&first_child_id)).await;
    assert_eq!(preview["replay"]["available"], json!(true));
    let preview_id = field_str(&preview, "preview_id").to_owned();
    let (status, created) = submit_request(
        &fx,
        &preview_id,
        "retry-fixed-2",
        None,
        Some(&first_child_id),
        selection,
        false,
    )
    .await;
    assert!(status.is_success(), "{created}");
    let second_child_id = field_str(&created, "run_id").to_owned();
    let second_child = wait_report(&fx, &second_child_id).await;
    assert_eq!(field_str(&second_child["result"], "outcome"), "fixed");
    assert_eq!(
        field_str(&second_child["replay"], "root_report_id"),
        original_id.as_str()
    );
    assert_eq!(
        field_str(&second_child["replay"], "previous_report_id"),
        first_child_id.as_str()
    );
    assert_eq!(
        field_str(&second_child["replay"], "condition_digest"),
        field_str(&original["replay"], "condition_digest")
    );

    // All attempts remain in history; the original failure is unchanged.
    assert_eq!(list_reports(&fx).await.len(), 3);
    let original_after = detail_report(&fx, &original_id).await;
    assert_eq!(
        field_str(&original_after["result"], "outcome"),
        "still_failing"
    );
    let first_after = detail_report(&fx, &first_child_id).await;
    assert_eq!(
        field_str(&first_after["result"], "outcome"),
        "still_failing"
    );

    // Detail responses are scoped to the requested project.
    let other = TestDir::new("replay-other-project");
    let other_query = urlencode(&other.display().to_string());
    let response = fx
        .client
        .get(format!(
            "{}/api/local-checks/{original_id}?project={other_query}",
            fx.url
        ))
        .send()
        .await
        .unwrap();
    assert!(response.status().is_client_error());
}

#[tokio::test]
async fn replay_condition_survives_restart_and_is_removed_with_history() {
    let fx = spawn_fixture(
        "replay-restart",
        &[
            ("shipping.cjs", OLD_FEE),
            ("shipping.test.cjs", GUARD_TEST),
            ("fix.test.cjs", CORRECT_TEST),
        ],
    )
    .await;
    let selection = fix_selection();
    write_file(&fx.project, "shipping.cjs", BAD_FEE);
    let (original_id, _) = run_check(&fx, None, "restart-run", selection, true).await;
    let url = spawn_desktop(&fx.project, &fx.data).await;
    let project = fx.project_text();
    let response = fx
        .client
        .post(format!("{url}/api/local-checks/preview"))
        .header("Origin", origin_of(&url))
        .json(&json!({
            "project": project,
            "replay_from": original_id,
        }))
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success());
    let preview: Value = response.json().await.unwrap();
    assert_eq!(preview["replay"]["available"], json!(true));
    assert_eq!(preview["replay"]["source"], json!("worktree"));
    assert_eq!(preview["replay"]["condition"]["case_path"], "fix.test.cjs");

    let detail = fx
        .client
        .get(format!(
            "{}/api/local-checks/{original_id}?project={}",
            url,
            urlencode(&project)
        ))
        .send()
        .await
        .unwrap();
    assert!(detail.status().is_success());
    let detail: Value = detail.json().await.unwrap();
    assert_eq!(detail["replay"]["case_name"], "free at 100");

    let deleted = fx
        .client
        .delete(format!("{}/api/local-checks/{original_id}", url))
        .header("Origin", origin_of(&url))
        .send()
        .await
        .unwrap();
    assert!(deleted.status().is_success());
    let after = fx
        .client
        .post(format!("{url}/api/local-checks/preview"))
        .header("Origin", origin_of(&url))
        .json(&json!({ "project": project, "replay_from": original_id }))
        .send()
        .await
        .unwrap();
    assert!(after.status().is_client_error());
    let rows = fx
        .client
        .get(format!("{url}/api/local-checks"))
        .query(&[("project", project)])
        .send()
        .await
        .unwrap();
    let rows: Value = rows.json().await.unwrap();
    assert_eq!(rows, json!([]));
}

#[cfg(windows)]
#[tokio::test]
async fn failed_report_file_deletion_is_reported_and_keeps_record() {
    let fx = spawn_fixture(
        "delete-failure",
        &[
            ("shipping.cjs", OLD_FEE),
            ("shipping.test.cjs", GUARD_TEST),
            ("fix.test.cjs", CORRECT_TEST),
        ],
    )
    .await;
    let (run_id, _) = run_check(&fx, None, "delete-fail-run", fix_selection(), false).await;
    let path = fx
        .data
        .join("local-checks")
        .join("reports")
        .join(format!("{run_id}.json"));
    // Hold the report open without delete sharing so the disk delete fails.
    use std::os::windows::fs::OpenOptionsExt;
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(
            windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ
                | windows_sys::Win32::Storage::FileSystem::FILE_SHARE_WRITE,
        )
        .open(&path)
        .unwrap();
    let response = fx
        .client
        .delete(format!("{}/api/local-checks/{run_id}", fx.url))
        .header("Origin", origin_of(&fx.url))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(list_reports(&fx).await.len(), 1);
    let detail_url = format!("{}/api/local-checks/{run_id}", fx.url);
    let (status, _) = get_json(&fx.client, detail_url).await;
    assert!(status.is_success());

    drop(held);
    let response = fx
        .client
        .delete(format!("{}/api/local-checks/{run_id}", fx.url))
        .header("Origin", origin_of(&fx.url))
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success());
    assert!(list_reports(&fx).await.is_empty());
    assert!(!path.exists());
}
