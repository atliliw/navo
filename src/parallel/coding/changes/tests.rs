use super::*;
use std::fs;
use std::path::Path;
use std::process::Command;

fn sha256_text(text: &str) -> String {
    sha256_hex(text.as_bytes())
}

fn approved(path: &str, content: &str) -> ApprovedFile {
    ApprovedFile {
        path: path.to_owned(),
        sha256: sha256_text(content),
        content: content.to_owned(),
    }
}

fn new_placeholder(path: &str) -> ApprovedFile {
    ApprovedFile {
        path: path.to_owned(),
        sha256: String::new(),
        content: String::new(),
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .expect("git should run");
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn init_repo(dir: &Path) {
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["config", "user.name", "Test"]);
    git(dir, &["config", "user.email", "test@example.com"]);
    git(dir, &["config", "commit.gpgsign", "false"]);
    git(dir, &["config", "core.autocrlf", "false"]);
    fs::write(dir.join(".gitignore"), "ignored/\n").unwrap();
    git(dir, &["add", ".gitignore"]);
    git(dir, &["commit", "-q", "-m", "initial"]);
}

fn worker_fixture() -> (tempfile::TempDir, tempfile::TempDir, Vec<ApprovedFile>) {
    let candidate = tempfile::tempdir().unwrap();
    fs::create_dir_all(candidate.path().join("src")).unwrap();
    fs::write(
        candidate.path().join("src").join("a.js"),
        "export const a = 1;\n",
    )
    .unwrap();
    fs::write(
        candidate.path().join("src").join("b.js"),
        "export const b = 1;\n",
    )
    .unwrap();
    let selected = api_patch::approve(
        candidate.path(),
        &["src/a.js".to_owned(), "src/b.js".to_owned()],
    )
    .unwrap();

    let root = tempfile::tempdir().unwrap();
    fs::create_dir_all(root.path().join("src")).unwrap();
    fs::write(
        root.path().join("src").join("a.js"),
        "export const a = 1;\n",
    )
    .unwrap();
    fs::write(
        root.path().join("src").join("b.js"),
        "export const b = 1;\n",
    )
    .unwrap();
    (candidate, root, selected)
}

#[test]
fn worker_applies_edits_and_creates_and_returns_only_changed_and_new() {
    let (candidate, root, selected) = worker_fixture();
    let answer = r#"{
        "summary": "Update a and add a test",
        "edits": [{"path": "src/a.js", "before": "a = 1", "after": "a = 2"}],
        "creates": [{"path": "tests/unit/new.test.js", "content": "test('ok', () => {});\n"}]
    }"#;
    let changes = apply_worker(root.path(), candidate.path(), &selected, answer).unwrap();
    assert_eq!(changes.len(), 2);
    assert_eq!(
        changes.get("src/a.js").map(String::as_str),
        Some("export const a = 2;\n")
    );
    assert_eq!(
        changes.get("tests/unit/new.test.js").map(String::as_str),
        Some("test('ok', () => {});\n")
    );
    assert!(!changes.contains_key("src/b.js"));
    assert_eq!(
        fs::read_to_string(root.path().join("src").join("a.js")).unwrap(),
        "export const a = 2;\n"
    );
    assert_eq!(
        fs::read_to_string(root.path().join("tests").join("unit").join("new.test.js")).unwrap(),
        "test('ok', () => {});\n"
    );
    // Candidate workspace was not touched by worker application.
    assert_eq!(
        fs::read_to_string(candidate.path().join("src").join("a.js")).unwrap(),
        "export const a = 1;\n"
    );
    assert!(!candidate.path().join("tests").exists());

    // Fenced JSON and omitted arrays are supported.
    let creates_only = "```json\n{\"summary\":\"new\",\"creates\":[{\"path\":\"src/only.test.ts\",\"content\":\"export {};\\n\"}]}\n```";
    let changes = apply_worker(root.path(), candidate.path(), &selected, creates_only).unwrap();
    assert_eq!(changes.len(), 1);
    assert!(changes.contains_key("src/only.test.ts"));

    // Restore the isolated tree to its approved content for a new turn.
    fs::write(
        root.path().join("src").join("a.js"),
        "export const a = 1;\n",
    )
    .unwrap();
    let edits_only =
        r#"{"summary":"edit","edits":[{"path":"src/b.js","before":"b = 1","after":"b = 3"}]}"#;
    let changes = apply_worker(root.path(), candidate.path(), &selected, edits_only).unwrap();
    assert_eq!(changes.len(), 1);
    assert_eq!(
        changes.get("src/b.js").map(String::as_str),
        Some("export const b = 3;\n")
    );
}

#[test]
fn worker_normalizes_lf_edits_for_crlf_files_and_keeps_exact_matching() {
    let candidate = tempfile::tempdir().unwrap();
    fs::create_dir_all(candidate.path().join("src")).unwrap();
    let crlf_content = "const a = 1;\r\nconst b = 2;\r\nconst c = 3;\r\n";
    fs::write(candidate.path().join("src").join("win.js"), crlf_content).unwrap();
    let selected = api_patch::approve(candidate.path(), &["src/win.js".to_owned()]).unwrap();
    let root = tempfile::tempdir().unwrap();
    fs::create_dir_all(root.path().join("src")).unwrap();
    fs::write(root.path().join("src").join("win.js"), crlf_content).unwrap();

    // LF multi-line context and replacement are converted to CRLF so the
    // exact match succeeds and the file keeps its line endings.
    let answer = serde_json::json!({
        "summary": "crlf",
        "edits": [{
            "path": "src/win.js",
            "before": "const b = 2;\nconst c = 3;",
            "after": "const b = 20;\nconst c = 30;",
        }],
    })
    .to_string();
    let changes = apply_worker(root.path(), candidate.path(), &selected, &answer).unwrap();
    let expected = "const a = 1;\r\nconst b = 20;\r\nconst c = 30;\r\n";
    assert_eq!(
        changes.get("src/win.js").map(String::as_str),
        Some(expected)
    );
    assert_eq!(
        fs::read(root.path().join("src").join("win.js")).unwrap(),
        expected.as_bytes()
    );
    assert_eq!(
        fs::read(candidate.path().join("src").join("win.js")).unwrap(),
        crlf_content.as_bytes()
    );

    // Wrong contexts stay rejected, including mixed endings and standalone CR
    // that are deliberately left untouched.
    fs::write(root.path().join("src").join("win.js"), crlf_content).unwrap();
    for bad in [
        "const b = 2;\nconst missing = 9;",
        "const b = 2;\r\nconst c = 3;\n",
        "const b = 2;\rconst c = 3;",
    ] {
        let answer = serde_json::json!({
            "summary": "bad",
            "edits": [{"path": "src/win.js", "before": bad, "after": "x"}],
        })
        .to_string();
        assert!(
            apply_worker(root.path(), candidate.path(), &selected, &answer).is_err(),
            "context should be rejected: {bad:?}"
        );
    }
    assert_eq!(
        fs::read(root.path().join("src").join("win.js")).unwrap(),
        crlf_content.as_bytes()
    );
}

#[test]
fn worker_rejects_unsafe_paths_existing_targets_and_bad_edits_with_cleanup() {
    let (candidate, root, selected) = worker_fixture();
    init_repo(candidate.path());
    fs::write(candidate.path().join("src").join("existing.js"), "x\n").unwrap();

    let bad_paths = [
        "",
        "../escape.js",
        "src/../../escape.js",
        "/absolute.js",
        "src\\backslash.js",
        "src/./dot.js",
        "src/foo:stream.js",
        "src/CON.js",
        "src/aux.test.ts",
        "src/COM1.txt",
        "src/trailing./x.js",
        "src/trailing /x.js",
        "src/bad|name.js",
        ".git/config.js",
        ".env",
        "src/.hidden.js",
        "src/key.pem",
        ".github/workflows/ci.yml",
        ".github/workflows/ci.js",
        "package.json",
        "node_modules/pkg/index.js",
        "vendor/lib.js",
        "dist/app.js",
        "src/tool.sh",
        "Makefile",
        "jest.config.js",
        "src/existing.js",
        "src/a.js",
        "src/a.js/child.js",
        "ignored/new.test.js",
    ];
    for bad in bad_paths {
        let answer = serde_json::json!({
            "summary": "bad",
            "creates": [{"path": bad, "content": "export {};\n"}],
        })
        .to_string();
        let before = fs::read_dir(root.path()).unwrap().count();
        assert!(
            apply_worker(root.path(), candidate.path(), &selected, &answer).is_err(),
            "new path should be rejected: {bad}"
        );
        let after = fs::read_dir(root.path()).unwrap().count();
        assert_eq!(before, after, "rejected path must not write: {bad}");
    }

    // Duplicate and prefix-colliding new paths in one batch are rejected.
    for creates in [
        vec![
            serde_json::json!({"path": "src/dup.test.js", "content": "x\n"}),
            serde_json::json!({"path": "src/dup.test.js", "content": "y\n"}),
        ],
        vec![
            serde_json::json!({"path": "src/dup.test.js", "content": "x\n"}),
            serde_json::json!({"path": "src/dup.test.js/child.test.js", "content": "y\n"}),
        ],
    ] {
        let answer = serde_json::json!({"summary": "dup", "creates": creates}).to_string();
        assert!(apply_worker(root.path(), candidate.path(), &selected, &answer).is_err());
        assert!(!root.path().join("src").join("dup.test.js").exists());
    }

    // Valid create plus invalid edit cleans up the created file and dirs.
    let answer = r#"{
        "summary": "mixed",
        "edits": [{"path": "src/a.js", "before": "missing", "after": "x"}],
        "creates": [{"path": "src/newdir/created.test.js", "content": "x\n"}]
    }"#;
    assert!(apply_worker(root.path(), candidate.path(), &selected, answer).is_err());
    assert!(!root.path().join("src").join("newdir").exists());
    assert_eq!(
        fs::read_to_string(root.path().join("src").join("a.js")).unwrap(),
        "export const a = 1;\n"
    );

    // Validation rejects every create before writing any of a batch.
    let answer = r#"{
        "summary": "partial",
        "creates": [
            {"path": "src/ok.test.js", "content": "x\n"},
            {"path": "src/existing.js", "content": "y\n"}
        ]
    }"#;
    assert!(apply_worker(root.path(), candidate.path(), &selected, answer).is_err());
    assert!(!root.path().join("src").join("ok.test.js").exists());

    // Oversized or credential-bearing new content is rejected.
    let secret = serde_json::json!({
        "summary": "secret",
        "creates": [{"path": "src/secret.test.js", "content": "const api_key = \"sk-secretvalue1234567890\";\n"}],
    })
    .to_string();
    assert!(apply_worker(root.path(), candidate.path(), &selected, &secret).is_err());
    let oversized = serde_json::json!({
        "summary": "big",
        "creates": [{"path": "src/big.test.js", "content": "x".repeat(MAX_FILE_BYTES + 1)}],
    })
    .to_string();
    assert!(apply_worker(root.path(), candidate.path(), &selected, &oversized).is_err());
    assert!(!root.path().join("src").join("big.test.js").exists());
}

#[cfg(unix)]
#[test]
fn worker_rejects_new_file_through_symlinked_parent() {
    use std::os::unix::fs::symlink;
    let (candidate, root, selected) = worker_fixture();
    let outside = tempfile::tempdir().unwrap();
    symlink(outside.path(), root.path().join("linked")).unwrap();
    let answer = r#"{
        "summary": "escape",
        "creates": [{"path": "linked/escape.test.js", "content": "x\n"}]
    }"#;
    assert!(apply_worker(root.path(), candidate.path(), &selected, answer).is_err());
    assert!(!outside.path().join("escape.test.js").exists());
}

#[test]
fn final_applies_existing_edits_and_new_files_and_includes_new_test_in_patch() {
    let candidate = tempfile::tempdir().unwrap();
    init_repo(candidate.path());
    fs::create_dir_all(candidate.path().join("src")).unwrap();
    fs::write(
        candidate.path().join("src").join("a.js"),
        "export const a = 1;\n",
    )
    .unwrap();
    fs::write(
        candidate.path().join("src").join("b.js"),
        "export const b = 1;\n",
    )
    .unwrap();
    fs::write(candidate.path().join("src").join("empty.js"), "").unwrap();
    git(candidate.path(), &["add", "-A"]);
    git(candidate.path(), &["commit", "-q", "-m", "source"]);
    let head = git(candidate.path(), &["rev-parse", "HEAD"]);

    let existing = api_patch::approve(
        candidate.path(),
        &[
            "src/a.js".to_owned(),
            "src/b.js".to_owned(),
            "src/empty.js".to_owned(),
        ],
    )
    .unwrap();
    let mut bases = existing.clone();
    bases.push(new_placeholder("tests/new_feature_test.rs"));
    let contents = vec![
        "export const a = 2;\n".to_owned(),
        "export const b = 1;\n".to_owned(),
        "now filled\n".to_owned(),
        "fn new_feature_test() {}\n".to_owned(),
    ];
    apply_final(candidate.path(), &bases, &contents).unwrap();
    assert_eq!(
        fs::read_to_string(candidate.path().join("src").join("a.js")).unwrap(),
        "export const a = 2;\n"
    );
    assert_eq!(
        fs::read_to_string(candidate.path().join("src").join("b.js")).unwrap(),
        "export const b = 1;\n"
    );
    assert_eq!(
        fs::read_to_string(candidate.path().join("src").join("empty.js")).unwrap(),
        "now filled\n"
    );
    assert_eq!(
        fs::read_to_string(candidate.path().join("tests").join("new_feature_test.rs")).unwrap(),
        "fn new_feature_test() {}\n"
    );

    // Inspect the real workspace candidate patch to confirm the new test
    // file is included rather than excluded or ignored.
    let temp_root = tempfile::tempdir().unwrap();
    let build = crate::workspace::patch::build_candidate_patch(
        candidate.path(),
        &head,
        temp_root.path(),
        crate::delivery::Suite::Cargo,
        &crate::workspace::patch::PatchOptions::default(),
    )
    .unwrap();
    let added = build
        .files
        .iter()
        .find(|file| file.path == "tests/new_feature_test.rs")
        .expect("new test file must appear in candidate patch");
    assert_eq!(added.status, crate::workspace::patch::FileStatus::Added);
    assert!(added.is_test);
    assert!(build
        .excluded
        .iter()
        .all(|entry| entry.path != "tests/new_feature_test.rs"));
}

#[test]
fn final_rejects_invalid_new_paths_stale_bases_and_invalid_batches() {
    let candidate = tempfile::tempdir().unwrap();
    init_repo(candidate.path());
    fs::create_dir_all(candidate.path().join("src")).unwrap();
    fs::write(
        candidate.path().join("src").join("a.js"),
        "export const a = 1;\n",
    )
    .unwrap();
    fs::write(candidate.path().join("src").join("existing.js"), "x\n").unwrap();
    let base = approved("src/a.js", "export const a = 1;\n");

    let bad_new = [
        "src/existing.js",
        ".github/workflows/ci.yml",
        ".github/workflows/ci.js",
        "package.json",
        "node_modules/x/index.js",
        "vendor/x.js",
        "src/CON.js",
        "src/foo:bar.js",
        "../escape.js",
        "ignored/new.test.js",
        "src/key.pem",
        "src/tool.sh",
    ];
    for path in bad_new {
        let bases = vec![base.clone(), new_placeholder(path)];
        let contents = vec![
            "export const a = 2;\n".to_owned(),
            "export {};\n".to_owned(),
        ];
        let before = fs::read_to_string(candidate.path().join("src").join("a.js")).unwrap();
        assert!(
            apply_final(candidate.path(), &bases, &contents).is_err(),
            "new path should be rejected: {path}"
        );
        assert_eq!(
            fs::read_to_string(candidate.path().join("src").join("a.js")).unwrap(),
            before
        );
    }

    // New placeholder must have empty base content and content limits hold.
    let mut placeholder = new_placeholder("src/new.test.js");
    placeholder.content = "not empty".into();
    let err = apply_final(
        candidate.path(),
        &[base.clone(), placeholder],
        &["export const a = 1;\n".into(), "x\n".into()],
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("empty base content"), "{err}");

    let err = apply_final(
        candidate.path(),
        &[base.clone(), new_placeholder("src/new.test.js")],
        &["export const a = 1;\n".into(), "a\0b".into()],
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("UTF-8"), "{err}");

    let err = apply_final(
        candidate.path(),
        &[base.clone(), new_placeholder("src/new.test.js")],
        &[
            "export const a = 1;\n".into(),
            "x".repeat(MAX_FILE_BYTES + 1),
        ],
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("size limit"), "{err}");

    // Duplicate and prefix collisions are rejected.
    let err = apply_final(
        candidate.path(),
        &[
            new_placeholder("src/new.test.js"),
            new_placeholder("src/new.test.js"),
        ],
        &["x\n".into(), "y\n".into()],
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("Duplicate"), "{err}");
    let err = apply_final(
        candidate.path(),
        &[
            new_placeholder("src/new.test.js"),
            new_placeholder("src/new.test.js/child.test.js"),
        ],
        &["x\n".into(), "y\n".into()],
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("conflicts"), "{err}");

    // Digest, length and stale-content checks reject before any write.
    let err = apply_final(
        candidate.path(),
        std::slice::from_ref(&base),
        &["export const a = 2;\n".into(), "extra".into()],
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("do not match"), "{err}");

    let mut invalid_digest = base.clone();
    invalid_digest.sha256 = "xyz".into();
    assert!(apply_final(
        candidate.path(),
        &[invalid_digest],
        &["export const a = 2;\n".into()]
    )
    .is_err());

    let mut stale = base.clone();
    stale.content = "old\n".into();
    stale.sha256 = sha256_text("old\n");
    let err = apply_final(candidate.path(), &[stale], &["new\n".into()])
        .unwrap_err()
        .to_string();
    assert!(err.contains("does not match"), "{err}");

    // Non-source existing bases are rejected.
    let err = apply_final(
        candidate.path(),
        &[new_placeholder("notes.txt")],
        &["x\n".into()],
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("safe source"), "{err}");
    assert_eq!(
        fs::read_to_string(candidate.path().join("src").join("a.js")).unwrap(),
        "export const a = 1;\n"
    );
}

#[test]
fn final_validates_whole_batch_before_creating_any_new_file() {
    let candidate = tempfile::tempdir().unwrap();
    init_repo(candidate.path());
    fs::create_dir_all(candidate.path().join("src")).unwrap();
    fs::write(
        candidate.path().join("src").join("a.js"),
        "export const a = 1;\n",
    )
    .unwrap();
    let base = approved("src/a.js", "export const a = 1;\n");
    // First new file is valid; the second targets an existing candidate file.
    let bases = vec![
        base.clone(),
        new_placeholder("src/ok.test.js"),
        new_placeholder("src/a.js"),
    ];
    let contents = vec![
        "export const a = 2;\n".to_owned(),
        "ok\n".to_owned(),
        "bad\n".to_owned(),
    ];
    assert!(apply_final(candidate.path(), &bases, &contents).is_err());
    assert!(!candidate.path().join("src").join("ok.test.js").exists());
    assert_eq!(
        fs::read_to_string(candidate.path().join("src").join("a.js")).unwrap(),
        "export const a = 1;\n"
    );
}

#[test]
fn worker_supports_more_than_32_created_files_within_response_size() {
    let (candidate, root, selected) = worker_fixture();
    init_repo(candidate.path());
    let creates: Vec<serde_json::Value> = (0..40)
        .map(|index| {
            serde_json::json!({
                "path": format!("tests/large/new_{index}.test.js"),
                "content": format!("test('ok {index}', () => {{}});\n"),
            })
        })
        .collect();
    let answer = serde_json::json!({"summary": "many creates", "creates": creates}).to_string();
    assert!(answer.len() <= MAX_ANSWER_BYTES);
    let changes = apply_worker(root.path(), candidate.path(), &selected, &answer).unwrap();
    assert_eq!(changes.len(), 40);
    for index in 0..40 {
        let path = root
            .path()
            .join("tests")
            .join("large")
            .join(format!("new_{index}.test.js"));
        assert!(
            path.is_file(),
            "created file must exist: {}",
            path.display()
        );
    }
}

#[test]
fn worker_keeps_response_size_and_per_file_limits() {
    let (candidate, root, selected) = worker_fixture();
    let oversized_answer = format!(
        "{{\"summary\":\"{}\",\"creates\":[]}}",
        "x".repeat(MAX_ANSWER_BYTES + 1)
    );
    let err = apply_worker(root.path(), candidate.path(), &selected, &oversized_answer)
        .unwrap_err()
        .to_string();
    assert!(err.contains("size limit"), "{err}");

    let err = prepare_new_file("src/big.test.js", &"x".repeat(MAX_FILE_BYTES + 1))
        .err()
        .expect("oversized file must be rejected")
        .to_string();
    assert!(err.contains("size limit"), "{err}");
}

#[test]
fn final_supports_more_than_32_large_new_files_without_aggregate_limits() {
    let candidate = tempfile::tempdir().unwrap();
    init_repo(candidate.path());
    let mut bases = Vec::new();
    let mut contents = Vec::new();
    let mut total_bytes = 0usize;
    for index in 0..40 {
        let content = format!("// new file {index}\n{}\n", "x".repeat(64 * 1024));
        total_bytes += content.len();
        bases.push(new_placeholder(&format!("src/new_{index}.test.js")));
        contents.push(content);
    }
    assert!(bases.len() > 32);
    assert!(total_bytes > 2 * 1024 * 1024);
    apply_final(candidate.path(), &bases, &contents).unwrap();
    for (index, content) in contents.iter().enumerate() {
        let path = candidate
            .path()
            .join("src")
            .join(format!("new_{index}.test.js"));
        assert_eq!(fs::read_to_string(path).unwrap(), *content);
    }
}

#[test]
fn final_supports_working_sets_beyond_old_file_and_byte_limits() {
    let candidate = tempfile::tempdir().unwrap();
    fs::create_dir_all(candidate.path().join("src")).unwrap();
    let mut paths = Vec::new();
    let mut total_bytes = 0usize;
    for index in 0..40 {
        let content = format!(
            "export const value = {index};\n// {}\n",
            "y".repeat(64 * 1024)
        );
        total_bytes += content.len();
        fs::write(
            candidate
                .path()
                .join("src")
                .join(format!("large_{index}.js")),
            &content,
        )
        .unwrap();
        paths.push(format!("src/large_{index}.js"));
    }
    assert!(paths.len() > 32);
    assert!(total_bytes > 2 * 1024 * 1024);
    let bases = api_patch::approve_project(candidate.path(), &paths).unwrap();
    let contents: Vec<String> = bases
        .iter()
        .enumerate()
        .map(|(index, base)| {
            let marker = base.content.find("//").unwrap_or(base.content.len());
            format!(
                "export const value = {};\n{}",
                index + 1,
                &base.content[marker..]
            )
        })
        .collect();
    apply_final(candidate.path(), &bases, &contents).unwrap();
    for (index, path) in paths.iter().enumerate() {
        let written = fs::read_to_string(candidate.path().join(path)).unwrap();
        assert_eq!(written, contents[index]);
        assert!(written.starts_with(&format!("export const value = {};", index + 1)));
    }
}

#[test]
fn safe_source_path_rejects_hidden_dependency_and_automation_paths() {
    let rejected = [
        ".git/config.js",
        "src/.hidden.js",
        ".github/workflows/ci.js",
        "vendor/lib.js",
        "node_modules/pkg/index.js",
        "jest.config.js",
        "vite.config.ts",
        "requirements-dev.txt",
    ];
    for path in rejected {
        assert!(
            !is_safe_source_path(path),
            "path should not be safe: {path}"
        );
    }
    assert!(is_safe_source_path("src/lib.rs"));
    assert!(is_safe_source_path("tests/new_feature_test.rs"));
}

#[test]
fn apply_repair_edits_current_candidate_and_rejects_noop_create_and_stale_patch() {
    let candidate = tempfile::tempdir().unwrap();
    fs::create_dir_all(candidate.path().join("src")).unwrap();
    fs::write(
        candidate.path().join("src").join("a.js"),
        "export const a = 1;\n",
    )
    .unwrap();
    let files = api_patch::approve(candidate.path(), &["src/a.js".to_owned()]).unwrap();
    let valid =
        r#"{"summary":"Fix value","edits":[{"path":"src/a.js","before":"a = 1","after":"a = 2"}]}"#;
    let (summary, changed) = apply_repair(candidate.path(), &files, valid).unwrap();
    assert_eq!(summary, "Fix value");
    assert_eq!(changed, vec!["src/a.js"]);
    assert_eq!(
        fs::read_to_string(candidate.path().join("src").join("a.js")).unwrap(),
        "export const a = 2;\n"
    );

    // The stale approved digest from before the repair rejects the next patch.
    let stale =
        r#"{"summary":"Again","edits":[{"path":"src/a.js","before":"a = 2","after":"a = 3"}]}"#;
    assert!(apply_repair(candidate.path(), &files, stale).is_err());
    assert_eq!(
        fs::read_to_string(candidate.path().join("src").join("a.js")).unwrap(),
        "export const a = 2;\n"
    );

    let fresh = api_patch::approve(candidate.path(), &["src/a.js".to_owned()]).unwrap();
    let noop =
        r#"{"summary":"Nothing","edits":[{"path":"src/a.js","before":"a = 2","after":"a = 2"}]}"#;
    let err = apply_repair(candidate.path(), &fresh, noop)
        .unwrap_err()
        .to_string();
    assert!(err.contains("did not change"), "{err}");
    let create = r#"{"summary":"New","edits":[{"path":"src/a.js","before":"a = 2","after":"a = 3"}],"creates":[{"path":"src/b.js","content":"export const b = 1;\n"}]}"#;
    let err = apply_repair(candidate.path(), &fresh, create)
        .unwrap_err()
        .to_string();
    assert!(err.contains("only edit existing"), "{err}");
    assert_eq!(
        fs::read_to_string(candidate.path().join("src").join("a.js")).unwrap(),
        "export const a = 2;\n"
    );
    assert!(!candidate.path().join("src").join("b.js").exists());
}
