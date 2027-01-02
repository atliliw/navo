use super::*;
use std::fs;
use std::path::Path;
use std::process::Command;

fn git_output(cwd: &Path, args: &[&str]) -> std::process::Output {
    Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .expect("git should run")
}

fn git(cwd: &Path, args: &[&str]) -> String {
    let output = git_output(cwd, args);
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn init_repo(dir: &Path) -> String {
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["config", "user.name", "Test"]);
    git(dir, &["config", "user.email", "test@example.com"]);
    git(dir, &["config", "commit.gpgsign", "false"]);
    git(dir, &["config", "core.autocrlf", "false"]);
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::create_dir_all(dir.join("test")).unwrap();
    fs::write(
        dir.join("src").join("shipping.cjs"),
        "module.exports = 1;\n",
    )
    .unwrap();
    fs::write(dir.join("test").join("shipping.test.js"), "assert(1);\n").unwrap();
    fs::write(dir.join("old-name.txt"), "old\n").unwrap();
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", "initial"]);
    // Add a second commit so materialization exercises a real parent history
    // and a shallow boundary while keeping the full HEAD identifier.
    fs::write(dir.join("README.md"), "sample\n").unwrap();
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", "second"]);
    git(dir, &["rev-parse", "HEAD"])
}

fn source_snapshot(dir: &Path) -> (Vec<u8>, Vec<u8>) {
    let status = git_output(
        dir,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--no-renames",
        ],
    );
    assert!(status.status.success());
    let index = fs::read(dir.join(".git").join("index")).unwrap_or_default();
    (status.stdout, index)
}

#[test]
fn inspects_changes_and_materializes_an_independent_copy() {
    let project = tempfile::tempdir().unwrap();
    init_repo(project.path());
    let kitten = vec![0u8, 1, 2, 3, 0, 255, 10, 13];
    fs::create_dir_all(project.path().join("web")).unwrap();
    fs::write(project.path().join("web").join("kitten.png"), &kitten).unwrap();
    git(project.path(), &["add", "web/kitten.png"]);
    git(project.path(), &["commit", "-q", "-m", "asset"]);
    let head = git(project.path(), &["rev-parse", "HEAD"]);

    fs::write(project.path().join("src").join("staged.txt"), "staged\n").unwrap();
    git(project.path(), &["add", "src/staged.txt"]);
    fs::write(project.path().join("src").join("partial.txt"), "part\n").unwrap();
    git(project.path(), &["add", "src/partial.txt"]);
    fs::write(
        project.path().join("src").join("partial.txt"),
        "part edited\n",
    )
    .unwrap();
    fs::write(
        project.path().join("src").join("shipping.cjs"),
        "module.exports = 2;\n",
    )
    .unwrap();
    fs::write(
        project.path().join("test").join("new.test.cjs"),
        "assert(2);\n",
    )
    .unwrap();
    fs::rename(
        project.path().join("old-name.txt"),
        project.path().join("renamed.txt"),
    )
    .unwrap();

    let (status_before, index_before) = source_snapshot(project.path());
    let info = inspect(project.path()).unwrap();
    assert_eq!(info.head, head);
    assert!(info.fingerprint.len() == 64);
    assert!(info.staged.contains(&"src/staged.txt".to_owned()));
    assert!(info.staged.contains(&"src/partial.txt".to_owned()));
    assert!(info.unstaged.contains(&"src/partial.txt".to_owned()));
    assert!(info.unstaged.contains(&"src/shipping.cjs".to_owned()));
    assert_eq!(info.partial, vec!["src/partial.txt".to_owned()]);
    assert_eq!(
        info.untracked,
        vec!["renamed.txt".to_owned(), "test/new.test.cjs".to_owned()]
    );
    assert!(info.changed.contains(&"src/shipping.cjs".to_owned()));
    assert!(info.changed.contains(&"src/staged.txt".to_owned()));
    assert!(info.changed.contains(&"src/partial.txt".to_owned()));
    assert!(info.changed.contains(&"renamed.txt".to_owned()));
    assert!(info.changed.contains(&"test/new.test.cjs".to_owned()));
    assert!(info.changed.contains(&"old-name.txt".to_owned()));
    assert!(info.tests.contains(&"test/shipping.test.js".to_owned()));
    assert!(info.tests.contains(&"test/new.test.cjs".to_owned()));
    assert!(info.modules.contains(&"src/shipping.cjs".to_owned()));
    assert!(info.blocked.is_empty(), "{:?}", info.blocked);
    assert!(info.estimated_bytes > 0);

    let managed = tempfile::tempdir().unwrap();
    let dest = managed.path().join("copy");
    materialize(project.path(), &info, &dest).unwrap();

    assert_eq!(git(&dest, &["rev-parse", "HEAD"]), head);
    assert_eq!(
        fs::read_to_string(dest.join("src").join("shipping.cjs")).unwrap(),
        "module.exports = 2;\n"
    );
    assert_eq!(
        fs::read_to_string(dest.join("renamed.txt")).unwrap(),
        "old\n"
    );
    assert!(!dest.join("old-name.txt").exists());
    assert_eq!(
        fs::read_to_string(dest.join("src").join("partial.txt")).unwrap(),
        "part edited\n"
    );
    assert_eq!(
        fs::read(dest.join("web").join("kitten.png")).unwrap(),
        kitten
    );
    assert!(!dest
        .join(".git")
        .join("objects")
        .join("info")
        .join("alternates")
        .exists());
    assert!(!dest.join(".git").join("hooks").exists());
    assert!(dest.join(".git").join("shallow").exists());

    let (status_after, index_after) = source_snapshot(project.path());
    assert_eq!(status_before, status_after);
    assert_eq!(index_before, index_after);
    assert_eq!(inspect(project.path()).unwrap(), info);
}

#[test]
fn staged_then_reverted_has_no_final_changes() {
    let project = tempfile::tempdir().unwrap();
    git(project.path(), &["init", "-q", "-b", "main"]);
    git(project.path(), &["config", "user.name", "Test"]);
    git(
        project.path(),
        &["config", "user.email", "test@example.com"],
    );
    git(project.path(), &["config", "commit.gpgsign", "false"]);
    git(project.path(), &["config", "core.autocrlf", "false"]);
    fs::write(project.path().join("app.js"), "module.exports = 1;\n").unwrap();
    git(project.path(), &["add", "-A"]);
    git(project.path(), &["commit", "-q", "-m", "initial"]);
    let head = git(project.path(), &["rev-parse", "HEAD"]);

    fs::write(project.path().join("app.js"), "module.exports = 2;\n").unwrap();
    git(project.path(), &["add", "app.js"]);
    fs::write(project.path().join("app.js"), "module.exports = 1;\n").unwrap();

    let info = inspect(project.path()).unwrap();
    assert_eq!(info.head, head);
    assert_eq!(info.staged, vec!["app.js".to_owned()]);
    assert_eq!(info.unstaged, vec!["app.js".to_owned()]);
    assert_eq!(info.partial, vec!["app.js".to_owned()]);
    assert!(info.changed.is_empty());
    assert!(info.blocked.is_empty());

    let managed = tempfile::tempdir().unwrap();
    let dest = managed.path().join("copy");
    materialize(project.path(), &info, &dest).unwrap();
    assert_eq!(
        fs::read_to_string(dest.join("app.js")).unwrap(),
        "module.exports = 1;\n"
    );
    assert_eq!(git(&dest, &["rev-parse", "HEAD"]), head);
}

#[test]
fn rejects_missing_commits_conflicts_and_drift() {
    let unborn = tempfile::tempdir().unwrap();
    git(unborn.path(), &["init", "-q", "-b", "main"]);
    let error = inspect(unborn.path()).unwrap_err();
    assert!(error.to_string().contains("no commits"), "{error:#}");

    let conflict = tempfile::tempdir().unwrap();
    git(conflict.path(), &["init", "-q", "-b", "main"]);
    git(conflict.path(), &["config", "user.name", "Test"]);
    git(
        conflict.path(),
        &["config", "user.email", "test@example.com"],
    );
    git(conflict.path(), &["config", "commit.gpgsign", "false"]);
    git(conflict.path(), &["config", "core.autocrlf", "false"]);
    fs::write(conflict.path().join("a.txt"), "base\n").unwrap();
    git(conflict.path(), &["add", "-A"]);
    git(conflict.path(), &["commit", "-q", "-m", "base"]);
    git(conflict.path(), &["checkout", "-q", "-b", "other"]);
    fs::write(conflict.path().join("a.txt"), "other\n").unwrap();
    git(conflict.path(), &["add", "-A"]);
    git(conflict.path(), &["commit", "-q", "-m", "other"]);
    git(conflict.path(), &["checkout", "-q", "main"]);
    fs::write(conflict.path().join("a.txt"), "main\n").unwrap();
    git(conflict.path(), &["add", "-A"]);
    git(conflict.path(), &["commit", "-q", "-m", "main"]);
    let merge = git_output(conflict.path(), &["merge", "other"]);
    assert!(!merge.status.success());
    let info = inspect(conflict.path()).unwrap();
    assert!(
        info.blocked
            .iter()
            .any(|entry| entry.contains("conflict") && entry.contains("a.txt")),
        "{:?}",
        info.blocked
    );
    let managed = tempfile::tempdir().unwrap();
    let error = materialize(conflict.path(), &info, &managed.path().join("copy")).unwrap_err();
    assert!(error.to_string().contains("blocked"), "{error:#}");

    let drift = tempfile::tempdir().unwrap();
    let head = init_repo(drift.path());
    assert_eq!(head.len(), 40);
    let info = inspect(drift.path()).unwrap();
    fs::write(drift.path().join("README.md"), "changed after preview\n").unwrap();
    let managed = tempfile::tempdir().unwrap();
    let dest = managed.path().join("copy");
    let error = materialize(drift.path(), &info, &dest).unwrap_err();
    assert!(error.to_string().contains("changed"), "{error:#}");
    assert!(!dest.exists());
}

#[test]
fn ignores_outputs_blocks_sensitive_files_and_keeps_unchanged_binary_assets() {
    let project = tempfile::tempdir().unwrap();
    git(project.path(), &["init", "-q", "-b", "main"]);
    git(project.path(), &["config", "user.name", "Test"]);
    git(
        project.path(),
        &["config", "user.email", "test@example.com"],
    );
    git(project.path(), &["config", "commit.gpgsign", "false"]);
    git(project.path(), &["config", "core.autocrlf", "false"]);
    fs::create_dir_all(project.path().join("web")).unwrap();
    let kitten = vec![0u8, 1, 2, 3, 4, 5, 0, 255];
    fs::write(project.path().join("web").join("kitten.png"), &kitten).unwrap();
    fs::write(project.path().join(".gitignore"), "ignored/\n").unwrap();
    fs::write(project.path().join("app.js"), "module.exports = 1;\n").unwrap();
    git(project.path(), &["add", "-A"]);
    git(project.path(), &["commit", "-q", "-m", "initial"]);

    fs::create_dir_all(project.path().join("ignored")).unwrap();
    fs::write(project.path().join("ignored").join("out.js"), "ignored\n").unwrap();
    fs::create_dir_all(project.path().join("node_modules").join("pkg")).unwrap();
    fs::write(
        project
            .path()
            .join("node_modules")
            .join("pkg")
            .join("index.js"),
        "generated\n",
    )
    .unwrap();

    let info = inspect(project.path()).unwrap();
    assert!(info.blocked.is_empty(), "{:?}", info.blocked);
    assert!(info.changed.is_empty());
    assert!(info.untracked.is_empty());
    let managed = tempfile::tempdir().unwrap();
    let dest = managed.path().join("copy");
    materialize(project.path(), &info, &dest).unwrap();
    assert_eq!(
        fs::read(dest.join("web").join("kitten.png")).unwrap(),
        kitten
    );
    assert!(!dest.join("node_modules").exists());
    assert!(!dest.join("ignored").exists());

    fs::write(project.path().join(".env"), "TOKEN=local-secret\n").unwrap();
    let blocked = inspect(project.path()).unwrap();
    assert!(
        blocked
            .blocked
            .iter()
            .any(|entry| entry.contains("Sensitive") && entry.contains(".env")),
        "{:?}",
        blocked.blocked
    );
    assert!(!blocked.changed.iter().any(|path| path == ".env"));
    let managed = tempfile::tempdir().unwrap();
    let error = materialize(project.path(), &blocked, &managed.path().join("copy")).unwrap_err();
    assert!(error.to_string().contains("blocked"), "{error:#}");
}

#[test]
fn rejects_unsafe_paths_links_and_oversized_files() {
    assert!(super::scan::validate_git_path("../escape").is_err());
    assert!(super::scan::validate_git_path("a/../b").is_err());
    assert!(super::scan::validate_git_path(".git/config").is_err());
    assert!(super::scan::validate_git_path("C:/Windows/system.ini").is_err());
    assert!(super::scan::validate_git_path("").is_err());
    assert_eq!(
        super::scan::validate_git_path("src\\nested\\file.js").unwrap(),
        "src/nested/file.js"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let project = tempfile::tempdir().unwrap();
        git(project.path(), &["init", "-q", "-b", "main"]);
        git(project.path(), &["config", "user.name", "Test"]);
        git(
            project.path(),
            &["config", "user.email", "test@example.com"],
        );
        git(project.path(), &["config", "commit.gpgsign", "false"]);
        git(project.path(), &["config", "core.autocrlf", "false"]);
        fs::write(project.path().join("target.txt"), "target\n").unwrap();
        symlink("target.txt", project.path().join("link.txt")).unwrap();
        git(project.path(), &["add", "-A"]);
        git(project.path(), &["commit", "-q", "-m", "link"]);
        let info = inspect(project.path()).unwrap();
        assert!(
            info.blocked
                .iter()
                .any(|entry| entry.contains("symbolic link") && entry.contains("link.txt")),
            "{:?}",
            info.blocked
        );
    }

    let project = tempfile::tempdir().unwrap();
    let head = init_repo(project.path());
    assert!(!head.is_empty());
    let large = project.path().join("oversized.bin");
    let file = fs::File::create(&large).unwrap();
    file.set_len(super::scan::MAX_SINGLE_FILE_BYTES + 1)
        .unwrap();
    let info = inspect(project.path()).unwrap();
    assert!(
        info.blocked
            .iter()
            .any(|entry| entry.contains("limit") && entry.contains("oversized.bin")),
        "{:?}",
        info.blocked
    );
}

#[test]
fn disables_external_filters_without_running_them() {
    let project = tempfile::tempdir().unwrap();
    git(project.path(), &["init", "-q", "-b", "main"]);
    git(project.path(), &["config", "user.name", "Test"]);
    git(
        project.path(),
        &["config", "user.email", "test@example.com"],
    );
    git(project.path(), &["config", "commit.gpgsign", "false"]);
    git(project.path(), &["config", "core.autocrlf", "false"]);
    fs::write(
        project.path().join(".gitattributes"),
        "*.txt filter=navo_test\n",
    )
    .unwrap();
    fs::write(project.path().join("note.txt"), "before\n").unwrap();
    git(project.path(), &["add", "-A"]);
    git(project.path(), &["commit", "-q", "-m", "initial"]);

    // Point the driver at a command that does not exist and mark it required.
    // If status or diff executed the filter, the Git command would fail.
    git(
        project.path(),
        &[
            "config",
            "filter.navo_test.clean",
            "navo-missing-filter-command",
        ],
    );
    git(
        project.path(),
        &[
            "config",
            "filter.navo_test.process",
            "navo-missing-filter-process",
        ],
    );
    git(
        project.path(),
        &["config", "filter.navo_test.required", "true"],
    );
    fs::write(project.path().join("note.txt"), "after\n").unwrap();

    let info = inspect(project.path()).unwrap();
    assert!(info.blocked.is_empty(), "{:?}", info.blocked);
    assert_eq!(info.changed, vec!["note.txt".to_owned()]);

    let managed = tempfile::tempdir().unwrap();
    let dest = managed.path().join("copy");
    materialize(project.path(), &info, &dest).unwrap();
    assert_eq!(
        fs::read_to_string(dest.join("note.txt")).unwrap(),
        "after\n"
    );
}

#[test]
fn blocks_sparse_checkout_and_hidden_index_flags() {
    let make_repo = || {
        let project = tempfile::tempdir().unwrap();
        git(project.path(), &["init", "-q", "-b", "main"]);
        git(project.path(), &["config", "user.name", "Test"]);
        git(
            project.path(),
            &["config", "user.email", "test@example.com"],
        );
        git(project.path(), &["config", "commit.gpgsign", "false"]);
        git(project.path(), &["config", "core.autocrlf", "false"]);
        fs::write(project.path().join("tracked.txt"), "base\n").unwrap();
        git(project.path(), &["add", "-A"]);
        git(project.path(), &["commit", "-q", "-m", "initial"]);
        project
    };

    // An assume-unchanged file hides a real work-tree edit from status.
    let assume = make_repo();
    git(
        assume.path(),
        &["update-index", "--assume-unchanged", "tracked.txt"],
    );
    fs::write(assume.path().join("tracked.txt"), "hidden edit\n").unwrap();
    let info = inspect(assume.path()).unwrap();
    assert!(
        info.blocked
            .iter()
            .any(|entry| entry.contains("assume-unchanged") && entry.contains("tracked.txt")),
        "{:?}",
        info.blocked
    );
    assert!(info.changed.is_empty());
    let managed = tempfile::tempdir().unwrap();
    let error = materialize(assume.path(), &info, &managed.path().join("copy")).unwrap_err();
    assert!(error.to_string().contains("blocked"), "{error:#}");

    // A skip-worktree entry is rejected for the same reason.
    let skip = make_repo();
    git(
        skip.path(),
        &["update-index", "--skip-worktree", "tracked.txt"],
    );
    fs::write(skip.path().join("tracked.txt"), "hidden edit\n").unwrap();
    let info = inspect(skip.path()).unwrap();
    assert!(
        info.blocked
            .iter()
            .any(|entry| entry.contains("skip-worktree") && entry.contains("tracked.txt")),
        "{:?}",
        info.blocked
    );

    // Sparse checkout configuration itself is rejected.
    let sparse = make_repo();
    git(sparse.path(), &["config", "core.sparseCheckout", "true"]);
    let info = inspect(sparse.path()).unwrap();
    assert!(
        info.blocked
            .iter()
            .any(|entry| entry.to_ascii_lowercase().contains("sparse checkout")),
        "{:?}",
        info.blocked
    );
}

fn init_files_repo(dir: &Path, files: &[(&str, &str)]) -> String {
    for (rel, content) in files {
        let path = dir.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["config", "user.name", "Test"]);
    git(dir, &["config", "user.email", "test@example.com"]);
    git(dir, &["config", "commit.gpgsign", "false"]);
    git(dir, &["config", "core.autocrlf", "false"]);
    git(dir, &["config", "core.quotepath", "false"]);
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", "base"]);
    git(dir, &["rev-parse", "HEAD"])
}

#[test]
fn index_snapshot_uses_only_staged_content_for_preview_and_materialization() {
    let project = tempfile::tempdir().unwrap();
    let base = init_files_repo(
        project.path(),
        &[
            ("app.js", "v1\n"),
            ("keep.txt", "keep\n"),
            ("old.txt", "old\n"),
            (".gitignore", "ignored/\n"),
        ],
    );
    // Partially staged file: the index holds v2 while the disk holds v3.
    fs::write(project.path().join("app.js"), "v2\n").unwrap();
    git(project.path(), &["add", "app.js"]);
    fs::write(project.path().join("app.js"), "v3\n").unwrap();
    // A real empty file is a valid staged addition.
    fs::write(project.path().join("empty.txt"), "").unwrap();
    git(project.path(), &["add", "empty.txt"]);
    // A force-added ignored file must stay in the staged snapshot.
    fs::create_dir_all(project.path().join("ignored")).unwrap();
    fs::write(project.path().join("ignored").join("out.js"), "out\n").unwrap();
    git(project.path(), &["add", "-f", "ignored/out.js"]);
    // Staged deletion and rename (represented as delete plus add).
    git(project.path(), &["rm", "-q", "old.txt"]);
    git(project.path(), &["mv", "keep.txt", "renamed.txt"]);

    let info = inspect_for(project.path(), SnapshotSource::Index).unwrap();
    assert_eq!(info.head, base);
    assert!(info.blocked.is_empty(), "{:?}", info.blocked);
    assert_eq!(
        info.changed,
        vec![
            "app.js".to_owned(),
            "empty.txt".to_owned(),
            "ignored/out.js".to_owned(),
            "keep.txt".to_owned(),
            "old.txt".to_owned(),
            "renamed.txt".to_owned(),
        ]
    );
    assert_eq!(info.staged, info.changed);
    assert!(info.unstaged.is_empty());
    assert!(info.untracked.is_empty());
    assert!(info.partial.is_empty());

    let comparison = compare_sources(project.path()).unwrap();
    assert_eq!(comparison.different, vec!["app.js".to_owned()]);
    assert!(comparison.worktree_only.is_empty(), "{comparison:?}");
    assert!(comparison.index_only.is_empty(), "{comparison:?}");
    assert!(!comparison.identical);

    let managed = tempfile::tempdir().unwrap();
    let dest = managed.path().join("copy");
    materialize_for(project.path(), &info, &dest, SnapshotSource::Index).unwrap();
    assert_eq!(git(&dest, &["rev-parse", "HEAD"]), base);
    assert_eq!(fs::read_to_string(dest.join("app.js")).unwrap(), "v2\n");
    assert_eq!(fs::read_to_string(dest.join("empty.txt")).unwrap(), "");
    assert_eq!(
        fs::read_to_string(dest.join("ignored").join("out.js")).unwrap(),
        "out\n"
    );
    assert_eq!(
        fs::read_to_string(dest.join("renamed.txt")).unwrap(),
        "keep\n"
    );
    assert!(!dest.join("old.txt").exists());
    assert!(!dest.join("keep.txt").exists());
    let status = git(&dest, &["status", "--porcelain=v1", "--no-renames"]);
    assert!(status.contains("A  ignored/out.js"), "{status}");
    assert!(status.contains("D  old.txt"), "{status}");
    assert!(
        status.contains("R  keep.txt -> renamed.txt") || status.contains("D  keep.txt"),
        "{status}"
    );
}

#[test]
fn staged_change_reverted_on_disk_stays_staged_only() {
    let project = tempfile::tempdir().unwrap();
    init_files_repo(project.path(), &[("app.js", "v1\n")]);
    fs::write(project.path().join("app.js"), "v2\n").unwrap();
    git(project.path(), &["add", "app.js"]);
    fs::write(project.path().join("app.js"), "v1\n").unwrap();

    let worktree = inspect_for(project.path(), SnapshotSource::Worktree).unwrap();
    assert!(worktree.changed.is_empty(), "{:?}", worktree.changed);
    let index = inspect_for(project.path(), SnapshotSource::Index).unwrap();
    assert_eq!(index.changed, vec!["app.js".to_owned()]);
    let comparison = compare_sources(project.path()).unwrap();
    assert_eq!(comparison.index_only, vec!["app.js".to_owned()]);
    assert!(comparison.worktree_only.is_empty());
    assert!(comparison.different.is_empty());

    let managed = tempfile::tempdir().unwrap();
    let dest = managed.path().join("copy");
    materialize_for(project.path(), &index, &dest, SnapshotSource::Index).unwrap();
    assert_eq!(fs::read_to_string(dest.join("app.js")).unwrap(), "v2\n");
}

#[test]
fn index_snapshot_blocks_placeholders_hidden_flags_lock_and_missing_objects() {
    let project = tempfile::tempdir().unwrap();
    init_files_repo(project.path(), &[("a.txt", "alpha\n")]);

    // Index lock: refuse without deleting it.
    let lock = project.path().join(".git").join("index.lock");
    fs::write(&lock, "locked\n").unwrap();
    let error = inspect_for(project.path(), SnapshotSource::Index).unwrap_err();
    assert!(error.to_string().contains("locked"), "{error:#}");
    assert!(lock.exists());
    fs::remove_file(&lock).unwrap();

    // Intent-to-add placeholder is blocked and never becomes a staged file.
    fs::write(project.path().join("placeholder.txt"), "draft\n").unwrap();
    git(project.path(), &["add", "-N", "placeholder.txt"]);
    let info = inspect_for(project.path(), SnapshotSource::Index).unwrap();
    assert!(
        info.blocked
            .iter()
            .any(|entry| entry.contains("intent-to-add") && entry.contains("placeholder.txt")),
        "{:?}",
        info.blocked
    );
    assert!(!info.changed.contains(&"placeholder.txt".to_owned()));
    git(project.path(), &["reset", "-q", "--", "placeholder.txt"]);
    fs::remove_file(project.path().join("placeholder.txt")).unwrap();

    // Hidden index flags are conservative blockers.
    git(
        project.path(),
        &["update-index", "--skip-worktree", "a.txt"],
    );
    let info = inspect_for(project.path(), SnapshotSource::Index).unwrap();
    assert!(
        info.blocked
            .iter()
            .any(|entry| entry.contains("skip-worktree") && entry.contains("a.txt")),
        "{:?}",
        info.blocked
    );
    git(
        project.path(),
        &["update-index", "--no-skip-worktree", "a.txt"],
    );

    // Missing staged object id is blocked.
    let fake = "1".repeat(40);
    git(
        project.path(),
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("100644,{fake},ghost.txt"),
        ],
    );
    let info = inspect_for(project.path(), SnapshotSource::Index).unwrap();
    assert!(
        info.blocked
            .iter()
            .any(|entry| entry.contains("Missing Git object") && entry.contains("ghost.txt")),
        "{:?}",
        info.blocked
    );
    assert!(!info.changed.contains(&"ghost.txt".to_owned()));
    git(
        project.path(),
        &["update-index", "--force-remove", "ghost.txt"],
    );

    // Staged symbolic link mode is blocked.
    let blob = git(project.path(), &["rev-parse", "HEAD:a.txt"]);
    git(
        project.path(),
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("120000,{blob},link.txt"),
        ],
    );
    let info = inspect_for(project.path(), SnapshotSource::Index).unwrap();
    assert!(
        info.blocked
            .iter()
            .any(|entry| entry.contains("symbolic link") && entry.contains("link.txt")),
        "{:?}",
        info.blocked
    );
    git(
        project.path(),
        &["update-index", "--force-remove", "link.txt"],
    );
}

#[test]
fn index_snapshot_blocks_merge_conflicts_and_sparse_checkout() {
    let project = tempfile::tempdir().unwrap();
    init_files_repo(project.path(), &[("a.txt", "base\n")]);
    git(project.path(), &["checkout", "-q", "-b", "other"]);
    fs::write(project.path().join("a.txt"), "other\n").unwrap();
    git(project.path(), &["add", "-A"]);
    git(project.path(), &["commit", "-q", "-m", "other"]);
    git(project.path(), &["checkout", "-q", "main"]);
    fs::write(project.path().join("a.txt"), "main\n").unwrap();
    git(project.path(), &["add", "-A"]);
    git(project.path(), &["commit", "-q", "-m", "main"]);
    let merge = git_output(project.path(), &["merge", "other"]);
    assert!(!merge.status.success());
    let info = inspect_for(project.path(), SnapshotSource::Index).unwrap();
    assert!(
        info.blocked
            .iter()
            .any(|entry| entry.contains("conflict") && entry.contains("a.txt")),
        "{:?}",
        info.blocked
    );

    let sparse = tempfile::tempdir().unwrap();
    init_files_repo(sparse.path(), &[("a.txt", "alpha\n")]);
    git(sparse.path(), &["config", "core.sparseCheckout", "true"]);
    let info = inspect_for(sparse.path(), SnapshotSource::Index).unwrap();
    assert!(
        info.blocked
            .iter()
            .any(|entry| entry.to_ascii_lowercase().contains("sparse checkout")),
        "{:?}",
        info.blocked
    );
}

#[test]
fn commit_match_handles_partial_commit_hook_rewrite_base_change_merge_and_missing_base() {
    let project = tempfile::tempdir().unwrap();
    let base = init_files_repo(project.path(), &[("a.txt", "a1\n"), ("b.txt", "b1\n")]);
    fs::write(project.path().join("a.txt"), "a2\n").unwrap();
    fs::write(project.path().join("b.txt"), "b2\n").unwrap();
    fs::write(project.path().join("c.txt"), "c1\n").unwrap();
    git(project.path(), &["add", "a.txt", "b.txt", "c.txt"]);
    let (index, changes) = inspect_with_changes(project.path(), SnapshotSource::Index).unwrap();
    let changes = changes.unwrap();
    let verified_tree = index.fingerprint.clone();

    let unchanged = match_head(project.path(), &base, &verified_tree, Some(&changes)).unwrap();
    assert_eq!(unchanged.status, "unchanged_head");
    assert_eq!(unchanged.commit, base);
    assert_eq!(unchanged.base, base);

    // Commit only one path: the commit tree is missing the other staged changes.
    git(
        project.path(),
        &["commit", "-q", "-m", "partial", "--", "a.txt"],
    );
    let partial_head = git(project.path(), &["rev-parse", "HEAD"]);
    let partial = match_head(project.path(), &base, &verified_tree, Some(&changes)).unwrap();
    assert_eq!(partial.status, "tree_changed", "{partial:?}");
    assert_eq!(partial.commit, partial_head);
    assert_eq!(partial.base, base);
    assert!(!partial.tree_matches);
    assert!(partial.parent_matches);
    assert_eq!(
        partial.changed_paths,
        vec!["b.txt".to_owned(), "c.txt".to_owned()]
    );

    // Commit the rest: the full tree matches the verified tree but the parent
    // is the partial commit rather than the original baseline.
    git(project.path(), &["commit", "-q", "-m", "rest"]);
    let rest_head = git(project.path(), &["rev-parse", "HEAD"]);
    let base_changed = match_head(project.path(), &base, &verified_tree, Some(&changes)).unwrap();
    assert_eq!(base_changed.status, "base_changed", "{base_changed:?}");
    assert_eq!(base_changed.commit, rest_head);
    assert_eq!(base_changed.base, base);
    assert!(base_changed.tree_matches);
    assert!(!base_changed.parent_matches);
    assert!(base_changed.changed_paths.is_empty());

    // Normal commit from a verified staged tree matches exactly.
    fs::write(project.path().join("d.txt"), "d1\n").unwrap();
    git(project.path(), &["add", "d.txt"]);
    let (index, changes) = inspect_with_changes(project.path(), SnapshotSource::Index).unwrap();
    let changes = changes.unwrap();
    let verified_tree = index.fingerprint.clone();
    git(project.path(), &["commit", "-q", "-m", "matched"]);
    let matched_head = git(project.path(), &["rev-parse", "HEAD"]);
    let matched = match_head(project.path(), &rest_head, &verified_tree, Some(&changes)).unwrap();
    assert_eq!(matched.status, "matched", "{matched:?}");
    assert_eq!(matched.commit, matched_head);
    assert_eq!(matched.base, rest_head);
    assert!(matched.tree_matches);
    assert!(matched.parent_matches);
    assert!(matched.changed_paths.is_empty());

    // A hook-style rewrite changes committed content relative to the index.
    fs::write(project.path().join("e.txt"), "e1\n").unwrap();
    git(project.path(), &["add", "e.txt"]);
    let (index, changes) = inspect_with_changes(project.path(), SnapshotSource::Index).unwrap();
    let changes = changes.unwrap();
    let verified_tree = index.fingerprint.clone();
    fs::write(project.path().join("e.txt"), "e2-rewritten\n").unwrap();
    git(
        project.path(),
        &["commit", "-q", "-m", "rewrite", "--", "e.txt"],
    );
    let rewritten_head = git(project.path(), &["rev-parse", "HEAD"]);
    let rewritten = match_head(
        project.path(),
        &matched_head,
        &verified_tree,
        Some(&changes),
    )
    .unwrap();
    assert_eq!(rewritten.status, "tree_changed", "{rewritten:?}");
    assert_eq!(rewritten.commit, rewritten_head);
    assert!(rewritten.parent_matches);
    assert!(!rewritten.tree_matches);
    assert_eq!(rewritten.changed_paths, vec!["e.txt".to_owned()]);

    // Missing baseline commits cannot be checked directly.
    let missing_base = "f".repeat(40);
    let missing = match_head(
        project.path(),
        &missing_base,
        &verified_tree,
        Some(&changes),
    )
    .unwrap();
    assert_eq!(missing.status, "unsupported", "{missing:?}");

    // Merge commits cannot be checked directly.
    git(project.path(), &["checkout", "-q", "-b", "side"]);
    fs::write(project.path().join("side.txt"), "side\n").unwrap();
    git(project.path(), &["add", "side.txt"]);
    git(project.path(), &["commit", "-q", "-m", "side"]);
    git(project.path(), &["checkout", "-q", "main"]);
    fs::write(project.path().join("main.txt"), "main\n").unwrap();
    git(project.path(), &["add", "main.txt"]);
    git(project.path(), &["commit", "-q", "-m", "main"]);
    git(project.path(), &["merge", "-q", "--no-edit", "side"]);
    let merged = match_head(
        project.path(),
        &rewritten_head,
        &verified_tree,
        Some(&changes),
    )
    .unwrap();
    assert_eq!(merged.status, "unsupported", "{merged:?}");
}

#[test]
fn comparison_is_unavailable_when_either_source_has_blocked_or_excluded_paths() {
    let project = tempfile::tempdir().unwrap();
    init_files_repo(project.path(), &[("app.js", "v1\n")]);
    fs::write(project.path().join("app.js"), "v2\n").unwrap();
    git(project.path(), &["add", "app.js"]);

    // Identical staged and worktree versions compare as identical when the
    // whole tree is readable.
    let identical = compare_sources(project.path()).unwrap();
    assert!(identical.identical, "{identical:?}");
    assert!(identical.unavailable.is_none());

    // An excluded sensitive draft in the worktree must never be reported as
    // "identical versions" because that file was not compared.
    fs::write(project.path().join(".env"), "TOKEN=local-secret\n").unwrap();
    let blocked = compare_sources(project.path()).unwrap();
    assert!(!blocked.identical, "{blocked:?}");
    assert!(
        blocked
            .unavailable
            .as_deref()
            .is_some_and(|reason| reason.contains("blocked or excluded")),
        "{blocked:?}"
    );
    assert!(blocked.worktree_only.is_empty());
    assert!(blocked.index_only.is_empty());
    assert!(blocked.different.is_empty());

    // A blocked staged path is also never silently treated as identical.
    fs::remove_file(project.path().join(".env")).unwrap();
    fs::write(project.path().join(".env"), "TOKEN=staged-secret\n").unwrap();
    git(project.path(), &["add", "-f", ".env"]);
    let blocked_index = compare_sources(project.path()).unwrap();
    assert!(!blocked_index.identical, "{blocked_index:?}");
    assert!(
        blocked_index
            .unavailable
            .as_deref()
            .is_some_and(|reason| reason.contains("blocked or excluded")),
        "{blocked_index:?}"
    );
}

#[test]
fn worktree_content_identity_ignores_staging_but_detects_content_edits() {
    let project = tempfile::tempdir().unwrap();
    init_files_repo(project.path(), &[("app.js", "v1\n")]);
    fs::write(project.path().join("app.js"), "v2\n").unwrap();
    let (_, before) = inspect_with_identity(project.path(), SnapshotSource::Worktree).unwrap();

    // Moving the identical content into the index keeps the content identity.
    git(project.path(), &["add", "app.js"]);
    let (_, staged) = inspect_with_identity(project.path(), SnapshotSource::Worktree).unwrap();
    assert_eq!(before, staged);

    // Editing the content or adding an untracked draft changes the identity.
    fs::write(project.path().join("app.js"), "v3\n").unwrap();
    let (_, edited) = inspect_with_identity(project.path(), SnapshotSource::Worktree).unwrap();
    assert_ne!(staged, edited);
    fs::write(project.path().join("app.js"), "v2\n").unwrap();
    fs::write(project.path().join("draft.txt"), "draft\n").unwrap();
    let (_, drafted) = inspect_with_identity(project.path(), SnapshotSource::Worktree).unwrap();
    assert_ne!(staged, drafted);
}

#[test]
fn cached_preview_diff_validates_original_preview_and_reports_stale_changes() {
    let project = tempfile::tempdir().unwrap();
    init_files_repo(
        project.path(),
        &[("app.js", "line one\nline two\nline three\n")],
    );
    fs::write(
        project.path().join("app.js"),
        "line one\nline two staged\nline three\n",
    )
    .unwrap();
    git(project.path(), &["add", "app.js"]);
    fs::write(
        project.path().join("app.js"),
        "line one\nline two disk\nline three\n",
    )
    .unwrap();

    let inspection = inspect_preview(project.path(), SnapshotSource::Index).unwrap();
    assert_eq!(inspection.comparison.different, vec!["app.js".to_owned()]);
    let cache = inspection.cache;
    let different = cached_preview_diff(project.path(), &cache, "app.js", "different").unwrap();
    assert_eq!(different.left, "worktree");
    assert_eq!(different.right, "index");
    assert!(!different.binary);
    assert!(different.unavailable.is_none());
    assert!(different
        .lines
        .iter()
        .any(|line| line.kind == "remove" && line.text == "line two disk"));
    assert!(different
        .lines
        .iter()
        .any(|line| line.kind == "add" && line.text == "line two staged"));
    assert!(different
        .lines
        .iter()
        .any(|line| line.kind == "context" && line.text == "line one"));

    // A category that does not contain the path or an unsafe path is rejected.
    assert!(matches!(
        cached_preview_diff(project.path(), &cache, "app.js", "worktree_only"),
        Err(PreviewDiffError::Unavailable(_))
    ));
    assert!(matches!(
        cached_preview_diff(project.path(), &cache, "app.js", "other"),
        Err(PreviewDiffError::Unavailable(_))
    ));
    assert!(matches!(
        cached_preview_diff(project.path(), &cache, "../escape", "different"),
        Err(PreviewDiffError::Unavailable(_))
    ));

    // Changing the worktree after the preview makes the pinned diff stale.
    fs::write(
        project.path().join("app.js"),
        "line one\nline two changed again\nline three\n",
    )
    .unwrap();
    assert!(matches!(
        cached_preview_diff(project.path(), &cache, "app.js", "different"),
        Err(PreviewDiffError::Stale(_))
    ));

    // Refresh the preview after reverting the worktree to HEAD: index-only diff.
    fs::write(
        project.path().join("app.js"),
        "line one\nline two\nline three\n",
    )
    .unwrap();
    let inspection = inspect_preview(project.path(), SnapshotSource::Index).unwrap();
    let cache = inspection.cache;
    let index_only = cached_preview_diff(project.path(), &cache, "app.js", "index_only").unwrap();
    assert_eq!(index_only.left, "head");
    assert_eq!(index_only.right, "index");

    // Modifying the staged index after the preview also makes it stale.
    fs::write(
        project.path().join("app.js"),
        "line one\nline two staged later\nline three\n",
    )
    .unwrap();
    git(project.path(), &["add", "app.js"]);
    assert!(matches!(
        cached_preview_diff(project.path(), &cache, "app.js", "index_only"),
        Err(PreviewDiffError::Stale(_))
    ));

    // Blocked or excluded paths make the comparison unavailable for diffing.
    fs::write(project.path().join(".env"), "TOKEN=secret\n").unwrap();
    let inspection = inspect_preview(project.path(), SnapshotSource::Index).unwrap();
    assert!(inspection.comparison.unavailable.is_some());
    assert!(matches!(
        cached_preview_diff(project.path(), &inspection.cache, "app.js", "index_only"),
        Err(PreviewDiffError::Unavailable(_))
    ));
}
