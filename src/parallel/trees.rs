//! Isolated temporary Git worktrees and byte-exact three-way merges for
//! parallel coding (P1-06).
//!
//! Each [`Tree`] is a real detached Git worktree created from the candidate's
//! HEAD without checking out files. Only the approved files are populated,
//! using the exact approved content (including uncommitted candidate edits).
//! Dropping a tree removes only its own worktree directory and Git metadata;
//! it never prunes or touches other worktrees.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};

use crate::delivery::api_patch::{self, ApprovedFile};
use crate::workspace::git::{self as workspace_git, run_git_os};

/// Temporary isolated worktree for one parallel coding participant.
#[derive(Debug)]
pub(super) struct Tree {
    /// Filesystem path of the linked worktree.
    root: PathBuf,
    /// Repository or candidate worktree used for Git commands and cleanup.
    candidate: PathBuf,
    /// Empty directory assigned to `core.hooksPath` for every Git call.
    hooks_dir: PathBuf,
    /// Keeps the parent temporary directory alive until after worktree removal.
    _container: tempfile::TempDir,
}

impl Tree {
    /// Create an independent detached worktree from `candidate` HEAD.
    ///
    /// The worktree is created with `--no-checkout`; approved files are then
    /// written verbatim so dirty candidate content is preserved exactly and
    /// no unapproved file is materialized.
    pub(super) fn create(candidate: &Path, files: &[ApprovedFile]) -> Result<Tree> {
        let normalized = validate_files(files)?;
        let candidate = workspace_git::canonical_or_absolute(candidate);
        let head = workspace_git::current_head(&candidate)
            .map_err(anyhow::Error::from)
            .with_context(|| format!("Cannot resolve candidate HEAD: {}", candidate.display()))?;

        let container = tempfile::Builder::new()
            .prefix("navo-parallel-tree-")
            .tempdir()
            .context("Cannot create a temporary directory for the parallel worktree")?;
        let hooks_dir = container.path().join("no-hooks");
        fs::create_dir(&hooks_dir).with_context(|| {
            format!("Cannot create hook-free directory {}", hooks_dir.display())
        })?;
        // Reuse the random temporary directory basename so every root has a
        // unique basename and Git cannot reuse another tree's admin directory.
        let basename = container
            .path()
            .file_name()
            .ok_or_else(|| anyhow!("Temporary directory has no basename"))?;
        let root = container.path().join(basename);

        let args = worktree_add_args(&hooks_dir, &root, &head);
        let output = run_git_os(&candidate, &args, &[]).context("Cannot run git worktree add")?;
        if !output.success {
            let detail = output.stderr_text();
            // Remove only a partial registration for this exact fresh path.
            force_cleanup(&candidate, &root, &hooks_dir);
            if detail.is_empty() {
                bail!("Cannot create isolated parallel worktree");
            }
            bail!("Cannot create isolated parallel worktree: {detail}");
        }

        let tree = Tree {
            root,
            candidate,
            hooks_dir,
            _container: container,
        };
        tree.populate(files, &normalized)?;
        Ok(tree)
    }

    /// Filesystem root of the isolated worktree.
    pub(super) fn root(&self) -> &Path {
        &self.root
    }

    /// Write every approved file into the worktree.
    fn populate(&self, files: &[ApprovedFile], normalized: &[String]) -> Result<()> {
        let root_canonical = fs::canonicalize(&self.root)
            .with_context(|| format!("Cannot resolve worktree root {}", self.root.display()))?;
        for (file, path) in files.iter().zip(normalized) {
            write_approved_file(&self.root, &root_canonical, path, file.content.as_bytes())?;
        }
        Ok(())
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        force_cleanup(&self.candidate, &self.root, &self.hooks_dir);
    }
}

/// Byte-exact three-way merge using `git merge-file -p` through temp files.
///
/// Returns `Ok(None)` when Git reports conflicts and otherwise returns the
/// exact merged UTF-8 text. Inputs and output are never trimmed or normalized.
pub(super) fn merge(base: &str, ours: &str, theirs: &str) -> Result<Option<String>> {
    let dir = tempfile::Builder::new()
        .prefix("navo-parallel-merge-")
        .tempdir()
        .context("Cannot create a temporary merge directory")?;
    let base_path = dir.path().join("base");
    let ours_path = dir.path().join("ours");
    let theirs_path = dir.path().join("theirs");
    fs::write(&base_path, base.as_bytes()).context("Cannot write merge base file")?;
    fs::write(&ours_path, ours.as_bytes()).context("Cannot write merge ours file")?;
    fs::write(&theirs_path, theirs.as_bytes()).context("Cannot write merge theirs file")?;

    let args = vec![
        OsString::from("-c"),
        OsString::from("merge.conflictStyle=merge"),
        OsString::from("-c"),
        OsString::from("merge.renormalize=false"),
        OsString::from("-c"),
        OsString::from("core.autocrlf=false"),
        OsString::from("merge-file"),
        OsString::from("-p"),
        OsString::from("--"),
        workspace_git::git_path(&ours_path).into_os_string(),
        workspace_git::git_path(&base_path).into_os_string(),
        workspace_git::git_path(&theirs_path).into_os_string(),
    ];
    let output = run_git_os(dir.path(), &args, &[]).context("Cannot run git merge-file")?;
    if output.success {
        let text =
            String::from_utf8(output.stdout).context("git merge-file produced non-UTF-8 output")?;
        return Ok(Some(text));
    }
    match output.status_code {
        // git merge-file exits with the number of conflicts (1..=127).
        Some(code) if (1..=127).contains(&code) => Ok(None),
        Some(code) => {
            let detail = output.stderr_text();
            if detail.is_empty() {
                Err(anyhow!("git merge-file failed with exit status {code}"))
            } else {
                Err(anyhow!(
                    "git merge-file failed with exit status {code}: {detail}"
                ))
            }
        }
        None => {
            let detail = output.stderr_text();
            if detail.is_empty() {
                Err(anyhow!("git merge-file was terminated"))
            } else {
                Err(anyhow!("git merge-file was terminated: {detail}"))
            }
        }
    }
}

/// Validate approved paths and reject duplicates before touching Git.
fn validate_files(files: &[ApprovedFile]) -> Result<Vec<String>> {
    let mut seen = HashSet::with_capacity(files.len());
    let mut normalized = Vec::with_capacity(files.len());
    for file in files {
        let path = api_patch::validate_path(&file.path)?;
        if path != file.path {
            bail!("Approved file path is not normalized: {}", file.path);
        }
        reject_windows_device_path(&path)?;
        if !seen.insert(path_key(&path)) {
            bail!("Duplicate approved file path: {path}");
        }
        normalized.push(path);
    }
    Ok(normalized)
}

/// Case-folded duplicate key on case-insensitive Windows filesystems.
fn path_key(path: &str) -> String {
    if cfg!(windows) {
        path.to_lowercase()
    } else {
        path.to_owned()
    }
}

/// Reject Windows device names that would bypass ordinary file creation.
fn reject_windows_device_path(path: &str) -> Result<()> {
    #[cfg(windows)]
    {
        for part in path.split('/') {
            let trimmed = part.trim_end_matches(['.', ' ']);
            let stem = trimmed.split('.').next().unwrap_or("");
            let upper = stem.to_ascii_uppercase();
            let is_numbered = upper.len() == 4
                && (upper.starts_with("COM") || upper.starts_with("LPT"))
                && matches!(upper.as_bytes()[3], b'1'..=b'9');
            if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL") || is_numbered {
                bail!("Approved file path uses a reserved Windows device name: {path}");
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = path;
    }
    Ok(())
}

/// Arguments for a detached, no-checkout worktree with hooks disabled.
fn worktree_add_args(hooks_dir: &Path, root: &Path, head: &str) -> Vec<OsString> {
    vec![
        OsString::from("-c"),
        git_config_path("core.hooksPath=", hooks_dir),
        OsString::from("-c"),
        OsString::from("core.fsmonitor=false"),
        OsString::from("worktree"),
        OsString::from("add"),
        OsString::from("--detach"),
        OsString::from("--no-checkout"),
        OsString::from("--quiet"),
        workspace_git::git_path(root).into_os_string(),
        OsString::from(head),
    ]
}

/// Build one `-c key=path` argument without a lossy path conversion.
fn git_config_path(prefix: &str, path: &Path) -> OsString {
    let mut value = OsString::from(prefix);
    value.push(workspace_git::git_path(path));
    value
}

/// Write one validated approved file, rejecting links and traversal.
fn write_approved_file(root: &Path, root_canonical: &Path, path: &str, bytes: &[u8]) -> Result<()> {
    let parts: Vec<&str> = path.split('/').collect();
    let mut cursor = root.to_path_buf();
    for (index, part) in parts.iter().enumerate() {
        cursor.push(part);
        let is_last = index + 1 == parts.len();
        if !is_last {
            ensure_directory_component(&cursor, path)?;
            continue;
        }
        ensure_new_target(&cursor, path)?;
        let parent = cursor
            .parent()
            .ok_or_else(|| anyhow!("Approved file path has no parent: {path}"))?;
        let parent_canonical = fs::canonicalize(parent)
            .with_context(|| format!("Cannot resolve parent directory for {path}"))?;
        if !parent_canonical.starts_with(root_canonical) {
            bail!("Approved file path resolves outside the worktree: {path}");
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&cursor)
            .with_context(|| format!("Cannot create approved file in worktree: {path}"))?;
        file.write_all(bytes)
            .with_context(|| format!("Cannot write approved file in worktree: {path}"))?;
        return Ok(());
    }
    Ok(())
}

/// Ensure one intermediate directory exists and is not a link.
fn ensure_directory_component(cursor: &Path, path: &str) -> Result<()> {
    match fs::symlink_metadata(cursor) {
        Ok(meta) => {
            if crate::workspace::is_link_metadata(&meta) {
                bail!("Linked paths are not allowed in approved file paths: {path}");
            }
            if !meta.is_dir() {
                bail!("Approved file path component is not a directory: {path}");
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir(cursor)
                .with_context(|| format!("Cannot create directory for approved file: {path}"))?;
            Ok(())
        }
        Err(error) => Err(anyhow!("Cannot inspect approved file path {path}: {error}")),
    }
}

/// Reject an existing target and any symbolic link before creating the file.
fn ensure_new_target(cursor: &Path, path: &str) -> Result<()> {
    match fs::symlink_metadata(cursor) {
        Ok(meta) => {
            if crate::workspace::is_link_metadata(&meta) {
                bail!("Linked target paths are not allowed: {path}");
            }
            bail!("Approved file already exists in worktree: {path}");
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(anyhow!(
            "Cannot inspect approved file target {path}: {error}"
        )),
    }
}

/// Remove this worktree through Git and never delete Git metadata manually.
///
/// A successful removal owns all metadata cleanup. On failure only the
/// temporary root directory we created is deleted; admin metadata is left for
/// Git so another registered worktree can never be affected.
fn force_cleanup(candidate: &Path, root: &Path, hooks_dir: &Path) {
    if remove_with_git(candidate, root, hooks_dir) {
        return;
    }
    remove_tree_dir(root);
}

/// Remove only the registered worktree at `root`; never run `worktree prune`.
fn remove_with_git(candidate: &Path, root: &Path, hooks_dir: &Path) -> bool {
    let args = vec![
        OsString::from("-c"),
        git_config_path("core.hooksPath=", hooks_dir),
        OsString::from("-c"),
        OsString::from("core.fsmonitor=false"),
        OsString::from("worktree"),
        OsString::from("remove"),
        OsString::from("--force"),
        OsString::from("--force"),
        workspace_git::git_path(root).into_os_string(),
    ];
    matches!(
        run_git_os(candidate, &args, &[]),
        Ok(output) if output.success
    )
}

/// Remove a directory tree, clearing Windows read-only attributes on retry.
fn remove_tree_dir(path: &Path) {
    if !path_exists(path) {
        return;
    }
    if fs::remove_dir_all(path).is_ok() {
        return;
    }
    // Only Windows blocks deletion of read-only files; elsewhere Unix
    // permission bits are not a deletion gate and clearing them would widen
    // access, so skip the fallback entirely.
    #[cfg(windows)]
    {
        clear_readonly(path);
        let _ = fs::remove_dir_all(path);
    }
}

/// Make files and directories writable so Windows cleanup can remove them.
///
/// Uses `symlink_metadata` and stops at links so the traversal never follows
/// a link out of the temporary directory.
#[cfg(windows)]
#[expect(
    clippy::permissions_set_readonly_false,
    reason = "Windows cleanup must clear the read-only attribute from temporary files before removal"
)]
fn clear_readonly(path: &Path) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if crate::workspace::is_link_metadata(&meta) {
        return;
    }
    if meta.is_dir() {
        if let Ok(entries) = fs::read_dir(path) {
            for entry in entries.flatten() {
                clear_readonly(&entry.path());
            }
        }
    }
    let mut permissions = meta.permissions();
    if permissions.readonly() {
        permissions.set_readonly(false);
        let _ = fs::set_permissions(path, permissions);
    }
}

/// True when any filesystem entry, including a broken link, exists at `path`.
fn path_exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    use sha2::{Digest, Sha256};

    fn git(cwd: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(cwd)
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

    fn try_git(cwd: &Path, args: &[&str]) -> std::process::Output {
        Command::new("git")
            .arg("-C")
            .arg(cwd)
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .expect("git should run")
    }

    fn init_repo(dir: &Path) -> String {
        git(dir, &["init", "-q", "-b", "main"]);
        git(dir, &["config", "user.name", "Test"]);
        git(dir, &["config", "user.email", "test@example.com"]);
        git(dir, &["config", "commit.gpgsign", "false"]);
        git(dir, &["config", "core.autocrlf", "false"]);
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("lib.js"), "export const value = 1;\n").unwrap();
        fs::write(
            dir.join("src").join("keep.txt"),
            "unapproved tracked file\n",
        )
        .unwrap();
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-q", "-m", "initial"]);
        git(dir, &["rev-parse", "HEAD"])
    }

    fn approved(path: &str, content: &str) -> ApprovedFile {
        let mut hash = Sha256::new();
        hash.update(content.as_bytes());
        ApprovedFile {
            path: path.to_owned(),
            sha256: format!("{:x}", hash.finalize()),
            content: content.to_owned(),
        }
    }

    fn worktree_paths(repo: &Path) -> Vec<PathBuf> {
        git(repo, &["worktree", "list", "--porcelain"])
            .lines()
            .filter_map(|line| line.trim_end_matches('\r').strip_prefix("worktree "))
            .map(PathBuf::from)
            .collect()
    }

    fn contains_worktree(repo: &Path, path: &Path) -> bool {
        worktree_paths(repo)
            .iter()
            .any(|candidate| crate::workspace::git::same_path(candidate, path))
    }

    #[test]
    fn creates_detached_no_checkout_worktree_with_exact_approved_content_and_cleans_up() {
        let repo = tempfile::tempdir().unwrap();
        let head = init_repo(repo.path());
        let dirty_crlf = "export const value = 2;\r\n// dirty without final newline";
        let untracked = "notes\r\nsecond line\n";
        fs::write(repo.path().join("lib.js"), dirty_crlf).unwrap();
        fs::write(repo.path().join("notes.txt"), untracked).unwrap();

        let files = api_patch::approve(repo.path(), &["lib.js".to_owned(), "notes.txt".to_owned()])
            .unwrap();
        // Change the candidate after approval; the tree must use approved content.
        fs::write(repo.path().join("lib.js"), "changed after approval\n").unwrap();
        fs::write(repo.path().join("notes.txt"), "changed notes\n").unwrap();

        let tree = Tree::create(repo.path(), &files).unwrap();
        let root = tree.root().to_path_buf();
        assert!(root.is_dir());
        assert!(root.join(".git").is_file());
        assert_eq!(
            fs::read(root.join("lib.js")).unwrap(),
            dirty_crlf.as_bytes()
        );
        assert_eq!(
            fs::read(root.join("notes.txt")).unwrap(),
            untracked.as_bytes()
        );
        // No checkout happened: unapproved tracked files and directories are absent.
        assert!(!root.join("src").exists());
        assert!(!root.join("new.txt").exists());
        assert_eq!(git(&root, &["rev-parse", "HEAD"]), head);
        assert!(
            !try_git(&root, &["symbolic-ref", "-q", "HEAD"])
                .status
                .success(),
            "worktree HEAD must be detached"
        );
        assert!(contains_worktree(repo.path(), &root));
        assert_eq!(
            fs::read_to_string(repo.path().join("lib.js")).unwrap(),
            "changed after approval\n"
        );

        let removed_root = root.clone();
        drop(tree);
        assert!(!removed_root.exists(), "worktree directory must be removed");
        assert!(
            !contains_worktree(repo.path(), &removed_root),
            "worktree registration must be removed"
        );
        assert_eq!(
            fs::read_to_string(repo.path().join("lib.js")).unwrap(),
            "changed after approval\n"
        );
    }

    #[test]
    fn independent_trees_cleanup_only_their_own_worktree() {
        let repo = tempfile::tempdir().unwrap();
        init_repo(repo.path());
        let files = api_patch::approve(repo.path(), &["lib.js".to_owned()]).unwrap();
        let first = Tree::create(repo.path(), &files).unwrap();
        let second = Tree::create(repo.path(), &files).unwrap();
        let first_root = first.root().to_path_buf();
        let second_root = second.root().to_path_buf();
        assert!(!crate::workspace::git::same_path(&first_root, &second_root));
        assert_eq!(worktree_paths(repo.path()).len(), 3);

        drop(first);
        assert!(!first_root.exists());
        assert!(!contains_worktree(repo.path(), &first_root));
        assert!(second_root.exists());
        assert!(contains_worktree(repo.path(), &second_root));
        assert_eq!(
            fs::read_to_string(second_root.join("lib.js")).unwrap(),
            "export const value = 1;\n"
        );

        drop(second);
        assert!(!second_root.exists());
        assert!(!contains_worktree(repo.path(), &second_root));
        assert_eq!(worktree_paths(repo.path()).len(), 1);
    }

    #[test]
    fn failed_population_removes_its_worktree_without_pruning_others() {
        let repo = tempfile::tempdir().unwrap();
        init_repo(repo.path());
        let sibling = Tree::create(repo.path(), &[approved("lib.js", "existing\n")]).unwrap();
        let sibling_root = sibling.root().to_path_buf();
        assert_eq!(worktree_paths(repo.path()).len(), 2);

        // The first file blocks creating a directory with the same name.
        let conflicting = vec![
            approved("blocker", "file\n"),
            approved("blocker/child.txt", "child\n"),
        ];
        let error = Tree::create(repo.path(), &conflicting).unwrap_err();
        assert!(!error.to_string().is_empty());
        assert!(sibling_root.exists());
        assert!(contains_worktree(repo.path(), &sibling_root));
        assert_eq!(worktree_paths(repo.path()).len(), 2);

        drop(sibling);
        assert!(!sibling_root.exists());
        assert_eq!(worktree_paths(repo.path()).len(), 1);
    }

    #[test]
    fn rejects_unsafe_or_duplicate_paths_before_creating_a_worktree() {
        let repo = tempfile::tempdir().unwrap();
        init_repo(repo.path());
        let outside = tempfile::tempdir().unwrap();
        let bad_paths = [
            "",
            "../escape.txt",
            "src/../../escape.txt",
            "/tmp/escape.txt",
            "src\\lib.js",
            "src/./keep.txt",
            "src//keep.txt",
            ".git/config",
            ".git/hooks/post-checkout",
            "src/.git/keep.txt",
            ".env",
        ];
        for bad in bad_paths {
            let result = Tree::create(repo.path(), &[approved(bad, "x\n")]);
            assert!(result.is_err(), "path must be rejected: {bad}");
        }
        let duplicate = vec![approved("lib.js", "a\n"), approved("lib.js", "b\n")];
        assert!(Tree::create(repo.path(), &duplicate).is_err());
        #[cfg(windows)]
        {
            let cased = vec![approved("lib.js", "a\n"), approved("Lib.js", "b\n")];
            assert!(Tree::create(repo.path(), &cased).is_err());
        }
        #[cfg(windows)]
        {
            assert!(Tree::create(repo.path(), &[approved("src/CON", "x\n")]).is_err());
        }
        assert_eq!(worktree_paths(repo.path()).len(), 1);
        assert!(fs::read_dir(outside.path()).unwrap().next().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn refuses_to_write_through_symlinked_directories_or_targets() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root_canonical = fs::canonicalize(root.path()).unwrap();

        symlink(outside.path(), root.path().join("dir")).unwrap();
        let error =
            write_approved_file(root.path(), &root_canonical, "dir/escape.txt", b"x").unwrap_err();
        assert!(!error.to_string().is_empty());
        assert!(!outside.path().join("escape.txt").exists());

        fs::write(outside.path().join("victim.txt"), "original\n").unwrap();
        symlink(
            outside.path().join("victim.txt"),
            root.path().join("target.txt"),
        )
        .unwrap();
        let error = write_approved_file(root.path(), &root_canonical, "target.txt", b"overwrite")
            .unwrap_err();
        assert!(!error.to_string().is_empty());
        assert_eq!(
            fs::read_to_string(outside.path().join("victim.txt")).unwrap(),
            "original\n"
        );
    }

    #[test]
    fn merge_returns_byte_exact_clean_result_for_crlf_and_no_final_newline() {
        let base = "line1\r\nline2\r\nline3\r\nline4\r\nline5";
        let ours = "OURS\r\nline2\r\nline3\r\nline4\r\nline5";
        let theirs = "line1\r\nline2\r\nline3\r\nline4\r\nTHEIRS";
        let merged = merge(base, ours, theirs).unwrap().expect("clean merge");
        assert_eq!(merged, "OURS\r\nline2\r\nline3\r\nline4\r\nTHEIRS");

        let only_theirs = "line1\nline2\ncaf\u{e9}\n";
        let unchanged = "line1\nline2\nline3\n";
        assert_eq!(
            merge(unchanged, unchanged, only_theirs).unwrap(),
            Some(only_theirs.to_owned())
        );
        assert_eq!(
            merge("a\r\nb\r\n", "a\r\nB\r\n", "a\r\nb\r\n").unwrap(),
            Some("a\r\nB\r\n".to_owned())
        );
    }

    #[test]
    fn merge_returns_none_on_conflict_and_accepts_identical_edits() {
        let base = "one\ntwo\nthree\n";
        let ours = "one\nours\nthree\n";
        let theirs = "one\ntheirs\nthree\n";
        assert_eq!(merge(base, ours, theirs).unwrap(), None);
        assert_eq!(merge(base, ours, ours).unwrap(), Some(ours.to_owned()));
    }
}
