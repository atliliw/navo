//! Focused unit tests for the filtered project index and read parser.

use super::*;

use std::fs;
use std::path::Path;
use std::process::Command;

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
}

fn add_all(dir: &Path) {
    git(dir, &["add", "-A"]);
}

fn write_file(root: &Path, relative: &str, bytes: &[u8]) {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, bytes).unwrap();
}

#[test]
fn index_excludes_secret_unsafe_binary_and_oversized_paths() {
    let repo = tempfile::tempdir().unwrap();
    init_repo(repo.path());
    write_file(repo.path(), "src/good.js", b"export const good = 1;\n");
    write_file(
        repo.path(),
        "src/leak.js",
        b"const api_key = \"sk-secretvalue1234567890\";\n",
    );
    write_file(repo.path(), ".env", b"TOKEN=secret\n");
    write_file(repo.path(), "src/private.pem", b"-----BEGIN KEY-----\n");
    write_file(
        repo.path(),
        "node_modules/pkg/index.js",
        b"export const dependency = 1;\n",
    );
    write_file(repo.path(), "src/binary.js", &[0u8, 1, 2, 255]);
    write_file(
        repo.path(),
        "src/large.js",
        "x".repeat(MAX_INDEX_FILE_BYTES + 1).as_bytes(),
    );
    add_all(repo.path());

    let index = Index::build(repo.path(), "update good module").unwrap();
    let manifest = index.manifest();
    assert!(manifest.contains("src/good.js"), "{manifest}");
    for excluded in [
        "src/leak.js",
        ".env",
        "private.pem",
        "node_modules",
        "src/binary.js",
        "src/large.js",
    ] {
        assert!(
            !manifest.contains(excluded),
            "manifest must not contain {excluded}: {manifest}"
        );
    }
    assert_eq!(index.entries, vec!["src/good.js".to_string()]);
    assert!(index.by_path.contains_key("src/good.js"));
    assert!(!index.by_path.contains_key("src/leak.js"));
    assert!(manifest.len() <= MAX_MANIFEST_BYTES);
}

#[test]
fn index_ranks_task_relevant_paths_deterministically() {
    let repo = tempfile::tempdir().unwrap();
    init_repo(repo.path());
    for path in [
        "src/zeta/thing.js",
        "src/alpha/thing.js",
        "src/unrelated/cart.js",
        "src/shipping/calculator.js",
    ] {
        write_file(repo.path(), path, b"export const value = 1;\n");
    }
    add_all(repo.path());

    let first = Index::build(repo.path(), "fix shipping calculator").unwrap();
    let second = Index::build(repo.path(), "fix shipping calculator").unwrap();
    assert_eq!(first.manifest(), second.manifest());

    let manifest = first.manifest();
    let order = |path: &str| manifest.find(path).unwrap();
    assert!(order("src/shipping/calculator.js") < order("src/alpha/thing.js"));
    assert!(order("src/alpha/thing.js") < order("src/unrelated/cart.js"));
    assert!(order("src/unrelated/cart.js") < order("src/zeta/thing.js"));
}

#[test]
fn index_bounds_manifest_path_count_and_bytes() {
    let repo = tempfile::tempdir().unwrap();
    init_repo(repo.path());
    for number in 0..(MAX_INDEX_PATHS + 5) {
        write_file(repo.path(), &format!("a/{number:04}.js"), b"x\n");
    }
    add_all(repo.path());
    let index = Index::build(repo.path(), "no matching tokens").unwrap();
    assert_eq!(index.entries.len(), MAX_INDEX_PATHS);
    assert!(index.manifest().len() <= MAX_MANIFEST_BYTES);
    assert_eq!(index.manifest().matches("- a/").count(), MAX_INDEX_PATHS);

    let long_repo = tempfile::tempdir().unwrap();
    init_repo(long_repo.path());
    for number in 0..400 {
        let name = format!("src/file_{number:04}_{}.js", "x".repeat(80));
        write_file(long_repo.path(), &name, b"x\n");
    }
    add_all(long_repo.path());
    let long_index = Index::build(long_repo.path(), "no matching tokens").unwrap();
    assert!(long_index.manifest().len() <= MAX_MANIFEST_BYTES);
    assert!(long_index.entries.len() < 400);
    assert!(!long_index.entries.is_empty());
}

#[test]
fn index_includes_bounded_read_only_metadata_and_skips_unsafe_metadata() {
    let repo = tempfile::tempdir().unwrap();
    init_repo(repo.path());
    write_file(
        repo.path(),
        "package.json",
        b"{\"name\":\"demo\",\"scripts\":{\"test\":\"node --test\"}}\n",
    );
    write_file(repo.path(), "Cargo.toml", b"[package]\nname = \"demo\"\n");
    let long_readme = format!("# Demo\n{}", "a".repeat(MAX_METADATA_FILE_BYTES * 2));
    write_file(repo.path(), "README.md", long_readme.as_bytes());
    write_file(
        repo.path(),
        "pyproject.toml",
        b"token = \"sk-secretvalue1234567890\"\n",
    );
    write_file(repo.path(), "src/app.js", b"export const app = 1;\n");
    add_all(repo.path());

    let index = Index::build(repo.path(), "update app").unwrap();
    let manifest = index.manifest();
    assert!(
        manifest.contains("Project metadata (read-only context; not selectable)"),
        "{manifest}"
    );
    assert!(manifest.contains("### File: package.json"), "{manifest}");
    assert!(manifest.contains("\"name\":\"demo\""), "{manifest}");
    assert!(manifest.contains("### File: Cargo.toml"), "{manifest}");
    assert!(manifest.contains("### File: README.md"), "{manifest}");
    assert!(
        manifest.contains(", excerpt)"),
        "long README must be excerpted: {manifest}"
    );
    assert!(!manifest.contains("sk-secretvalue1234567890"), "{manifest}");
    assert!(!manifest.contains("### File: pyproject.toml"), "{manifest}");
    for read_only in ["package.json", "Cargo.toml", "README.md"] {
        assert!(
            index.read_only_paths.contains(&path_key(read_only)),
            "metadata should be tracked as read-only: {read_only}"
        );
        assert!(
            !index.by_path.contains_key(read_only),
            "metadata must not be selectable: {read_only}"
        );
    }
    assert!(manifest.len() <= MAX_MANIFEST_BYTES);
}

#[test]
fn parse_read_selection_accepts_fenced_and_prose_json_and_dedupes() {
    assert_eq!(
        parse_read_selection(r#"{"read":["src/a.js","src/a.js"," src/b.js "]}"#).unwrap(),
        vec!["src/a.js".to_string(), "src/b.js".to_string()]
    );
    assert_eq!(
        parse_read_selection("```json\n{\"read\":[\"src/a.js\"]}\n```").unwrap(),
        vec!["src/a.js".to_string()]
    );
    assert_eq!(
        parse_read_selection("Here is the selection:\n{\"read\":[\"src/c.js\"]}\nThanks").unwrap(),
        vec!["src/c.js".to_string()]
    );
    assert_eq!(
        parse_read_selection("{\"read\":[]}").unwrap(),
        Vec::<String>::new()
    );
}

#[test]
fn parse_read_selection_rejects_invalid_and_unbounded_responses() {
    for raw in [
        "",
        "not json",
        "[]",
        "{}",
        r#"{"read":"src/a.js"}"#,
        r#"{"read":[1]}"#,
        r#"{"read":[""]}"#,
        r#"{"read":["a\u0000b"]}"#,
    ] {
        assert!(parse_read_selection(raw).is_err(), "should reject: {raw}");
    }

    let too_many = serde_json::json!({
        "read": (0..=MAX_SELECTED_FILES)
            .map(|number| format!("src/file_{number}.js"))
            .collect::<Vec<_>>()
    })
    .to_string();
    assert!(parse_read_selection(&too_many).is_err());

    let long_path = "a".repeat(MAX_SELECTION_PATH_BYTES + 1);
    let too_long = serde_json::json!({"read": [long_path]}).to_string();
    assert!(parse_read_selection(&too_long).is_err());

    let oversized = format!(
        "{{\"read\":[]}}{}",
        " ".repeat(MAX_SELECTION_RESPONSE_BYTES)
    );
    assert!(parse_read_selection(&oversized).is_err());
}
