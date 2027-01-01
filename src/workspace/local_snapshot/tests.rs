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
