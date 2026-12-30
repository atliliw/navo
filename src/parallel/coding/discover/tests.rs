//! Focused unit tests for the filtered project index, exploration prompt and
//! final working-set selection.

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

fn test_profile() -> Profile {
    Profile {
        id: "lead".into(),
        name: "Lead".into(),
        engine: "claude".into(),
        model: "test-model".into(),
        instructions: "Follow project conventions.".into(),
        enabled: true,
        connection_id: String::new(),
        allow_edits: true,
    }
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
    assert!(index.catalog.contains("src/good.js"));
    for excluded in [".env", "src/private.pem", "node_modules/pkg/index.js"] {
        assert!(
            !index.catalog.contains(excluded),
            "catalog must not contain unsafe path {excluded}"
        );
    }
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
fn index_bounds_manifest_sample_and_keeps_full_catalog() {
    let repo = tempfile::tempdir().unwrap();
    init_repo(repo.path());
    let total = MAX_INDEX_PATHS + 5;
    for number in 0..total {
        write_file(repo.path(), &format!("a/{number:04}.js"), b"x\n");
    }
    add_all(repo.path());
    let index = Index::build(repo.path(), "no matching tokens").unwrap();
    let manifest = index.manifest();
    let entries = manifest.matches("- a/").count();
    assert!(entries > 0);
    assert!(entries <= MAX_INDEX_PATHS);
    assert!(entries < total);
    assert!(manifest.len() <= MAX_MANIFEST_BYTES - MAX_METADATA_TOTAL_BYTES);
    let last = format!("a/{:04}.js", total - 1);
    assert!(!manifest.contains(&last));
    assert!(index.catalog.contains("a/0000.js"));
    assert!(index.catalog.contains(&last));

    let long_repo = tempfile::tempdir().unwrap();
    init_repo(long_repo.path());
    for number in 0..400 {
        let name = format!("src/file_{number:04}_{}.js", "x".repeat(80));
        write_file(long_repo.path(), &name, b"x\n");
    }
    add_all(long_repo.path());
    let long_index = Index::build(long_repo.path(), "no matching tokens").unwrap();
    let long_manifest = long_index.manifest();
    let long_entries = long_manifest.matches("- src/").count();
    assert!(long_entries > 0);
    assert!(long_entries < 400);
    assert!(long_manifest.len() <= MAX_MANIFEST_BYTES - MAX_METADATA_TOTAL_BYTES);
    let last_name = format!("src/file_0399_{}.js", "x".repeat(80));
    assert!(!long_manifest.contains(&last_name));
    assert!(long_index.catalog.contains(&last_name));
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
            !index.catalog.contains(read_only),
            "metadata must not be searchable as a source file: {read_only}"
        );
    }
    assert!(index.catalog.contains("src/app.js"));
    assert!(manifest.len() <= MAX_MANIFEST_BYTES);
}

#[test]
fn select_prompt_instructs_iterative_search_open_finish_without_legacy_read() {
    let profile = test_profile();
    let manifest = "Available project files (path and size in bytes):\n- src/a.js (10 bytes)\n";
    let prompt = select_prompt(&profile, "raise both values", manifest);
    assert!(prompt.contains("selecting project files"), "{prompt}");
    assert!(prompt.contains("raise both values"), "{prompt}");
    assert!(prompt.contains(manifest.trim()), "{prompt}");
    assert!(prompt.contains("Follow project conventions."), "{prompt}");
    assert!(prompt.contains("\"search\""), "{prompt}");
    assert!(prompt.contains("\"open\""), "{prompt}");
    assert!(prompt.contains("\"finish\""), "{prompt}");
    assert!(
        prompt.contains("search first, then open relevant ranges in related files, then finish"),
        "{prompt}"
    );
    assert!(prompt.contains("concise working set"), "{prompt}");
    assert!(
        prompt.contains("shown as excerpts") || prompt.contains("shown excerpted"),
        "{prompt}"
    );
    assert!(!prompt.contains("32 files"), "{prompt}");
    assert!(!prompt.contains("2 MiB"), "{prompt}");
    assert!(!prompt.contains("24 rounds"), "{prompt}");
    assert!(
        !prompt.contains("\"read\""),
        "new prompt must not show the legacy read action: {prompt}"
    );
}

#[test]
fn finish_selects_more_than_thirty_two_files_without_aggregate_cap() {
    let repo = tempfile::tempdir().unwrap();
    init_repo(repo.path());
    let paths: Vec<String> = (0..40)
        .map(|number| format!("src/file_{number:02}.js"))
        .collect();
    for (number, path) in paths.iter().enumerate() {
        write_file(
            repo.path(),
            path,
            format!("export const value{number} = {number};\n").as_bytes(),
        );
    }
    add_all(repo.path());
    let index = Index::build(repo.path(), "list values").unwrap();

    let selected = index.finish(repo.path(), paths.clone()).unwrap();
    assert_eq!(selected.len(), 40);
    assert_eq!(selected[39].path, "src/file_39.js");
    assert_eq!(selected[39].content, "export const value39 = 39;\n");

    // Repeated paths are deduplicated while preserving request order, so the
    // approved selection still equals the original 40 unique files.
    let mut duplicated = paths.clone();
    duplicated.push("src/file_00.js".to_string());
    let deduplicated = index.finish(repo.path(), duplicated).unwrap();
    assert_eq!(deduplicated.len(), 40);
    assert_eq!(
        deduplicated
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>(),
        paths.iter().map(String::as_str).collect::<Vec<_>>()
    );
    assert_eq!(deduplicated, selected);
}

#[test]
fn finish_selects_more_than_two_mib_combined_without_aggregate_cap() {
    let repo = tempfile::tempdir().unwrap();
    init_repo(repo.path());
    let chunk = "export const line = 1;\n".repeat(40_000);
    let paths: Vec<String> = (0..3)
        .map(|number| format!("src/large_{number}.js"))
        .collect();
    for path in &paths {
        write_file(repo.path(), path, chunk.as_bytes());
    }
    assert!(chunk.len() * paths.len() > 2 * 1024 * 1024);
    add_all(repo.path());
    let index = Index::build(repo.path(), "large values").unwrap();

    let selected = index.finish(repo.path(), paths.clone()).unwrap();
    assert_eq!(selected.len(), 3);
    let total: usize = selected.iter().map(|file| file.content.len()).sum();
    assert!(total > 2 * 1024 * 1024);
    for file in &selected {
        assert_eq!(file.content.len(), chunk.len());
        assert_eq!(file.sha256.len(), 64);
    }

    // Manual API patch approval keeps its aggregate byte limit.
    let error = api_patch::approve(repo.path(), &paths)
        .unwrap_err()
        .to_string();
    assert!(error.contains("combined limit"), "{error}");
}

#[test]
fn finish_rejects_unsafe_late_file_beyond_former_count_limit() {
    let repo = tempfile::tempdir().unwrap();
    init_repo(repo.path());
    let paths: Vec<String> = (0..40)
        .map(|number| format!("src/file_{number:02}.js"))
        .collect();
    for (number, path) in paths.iter().enumerate().take(39) {
        write_file(
            repo.path(),
            path,
            format!("export const value{number} = {number};\n").as_bytes(),
        );
    }
    // The unsafe file sits past the former 32-file cap, so rejection must
    // come from per-file content approval rather than an aggregate count check.
    write_file(
        repo.path(),
        &paths[39],
        b"const api_key = \"sk-secretvalue1234567890\";\n",
    );
    add_all(repo.path());
    let index = Index::build(repo.path(), "list values").unwrap();
    assert!(index.catalog.contains(&paths[39]));

    let error = index.finish(repo.path(), paths.clone()).unwrap_err();
    assert!(
        error.to_string().contains("credentials"),
        "unsafe late file must be rejected: {error:#}"
    );

    // Without the unsafe late file the rest of the selection succeeds.
    let selected = index.finish(repo.path(), paths[..39].to_vec()).unwrap();
    assert_eq!(selected.len(), 39);
}

#[test]
fn manual_api_patch_approve_still_rejects_more_than_thirty_two_files() {
    let repo = tempfile::tempdir().unwrap();
    init_repo(repo.path());
    let paths: Vec<String> = (0..33)
        .map(|number| format!("src/file_{number:02}.js"))
        .collect();
    for (number, path) in paths.iter().enumerate() {
        write_file(
            repo.path(),
            path,
            format!("export const value{number} = {number};\n").as_bytes(),
        );
    }
    add_all(repo.path());

    let error = api_patch::approve(repo.path(), &paths)
        .unwrap_err()
        .to_string();
    assert!(error.contains("at most 32 files"), "{error}");
}

#[test]
fn finish_accepts_catalog_paths_beyond_manifest_sample() {
    let repo = tempfile::tempdir().unwrap();
    init_repo(repo.path());
    for number in 0..180 {
        let name = format!("src/module_{number:03}_{}.js", "x".repeat(60));
        write_file(
            repo.path(),
            &name,
            format!("export const value = {number};\n").as_bytes(),
        );
    }
    add_all(repo.path());
    let index = Index::build(repo.path(), "no matching tokens").unwrap();

    let last = format!("src/module_179_{}.js", "x".repeat(60));
    let manifest = index.manifest();
    assert!(!manifest.contains(&last), "sample should omit late paths");
    assert!(index.catalog.contains(&last));
    let approved = index.finish(repo.path(), vec![last.clone()]).unwrap();
    assert_eq!(approved.len(), 1);
    assert_eq!(approved[0].path, last);
    assert_eq!(approved[0].content, "export const value = 179;\n");

    // Untracked files are rejected even when they exist on disk.
    write_file(
        repo.path(),
        "src/untracked.js",
        b"export const extra = 1;\n",
    );
    let error = index
        .finish(repo.path(), vec!["src/untracked.js".to_string()])
        .unwrap_err();
    assert!(
        error.to_string().contains("not in the project catalog"),
        "{error:#}"
    );
}

#[test]
fn finish_handles_metadata_and_rejects_invalid_or_unsafe_selections() {
    let repo = tempfile::tempdir().unwrap();
    init_repo(repo.path());
    write_file(repo.path(), "package.json", b"{\"name\":\"demo\"}\n");
    write_file(repo.path(), "src/a.js", b"export const a = 1;\n");
    write_file(repo.path(), "src/binary.js", &[0u8, 1, 2, 255]);
    write_file(
        repo.path(),
        "src/leak.js",
        b"const api_key = \"sk-secretvalue1234567890\";\n",
    );
    add_all(repo.path());
    let index = Index::build(repo.path(), "update app").unwrap();

    // Read-only metadata paths are ignored rather than selected for editing.
    assert!(index
        .finish(repo.path(), vec!["package.json".to_string()])
        .unwrap()
        .is_empty());
    let approved = index
        .finish(
            repo.path(),
            vec!["package.json".to_string(), "src/a.js".to_string()],
        )
        .unwrap();
    assert_eq!(approved.len(), 1);
    assert_eq!(approved[0].path, "src/a.js");
    assert!(index.finish(repo.path(), Vec::new()).unwrap().is_empty());

    let long_path = format!("src/{}.js", "a".repeat(MAX_SELECTION_PATH_BYTES));
    for bad in [
        String::new(),
        "src/bad\u{0000}.js".to_string(),
        "/abs/src/a.js".to_string(),
        "src\\a.js".to_string(),
        "./src/a.js".to_string(),
        long_path,
        "src/missing.js".to_string(),
    ] {
        assert!(
            index.finish(repo.path(), vec![bad.clone()]).is_err(),
            "should reject invalid path: {bad}"
        );
    }

    // Catalog membership is path-based; content approval still rejects
    // binary and credential-looking files.
    for unsafe_path in ["src/binary.js", "src/leak.js"] {
        assert!(index.catalog.contains(unsafe_path));
        assert!(
            index
                .finish(repo.path(), vec![unsafe_path.to_string()])
                .is_err(),
            "should reject unsafe content: {unsafe_path}"
        );
    }
}
