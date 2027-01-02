//! Materialize an approved snapshot into an independent local Git repository.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};

use super::git_ops;
use super::index;
use super::scan::{self, FileDigest, ScanManifest};
use super::SnapshotInfo;
use crate::workspace::git::strip_verbatim_prefix;
use crate::workspace::is_link_metadata;

/// Wall-clock limit for building one isolated working tree.
const MATERIALIZE_TIMEOUT: Duration = Duration::from_secs(600);

/// Build the isolated copy described by `expected`.
pub(super) fn materialize_snapshot(
    root: &Path,
    expected: &SnapshotInfo,
    dest: &Path,
) -> Result<()> {
    git_ops::validate_commit_id(&expected.head)?;

    // Validate the approved snapshot before creating anything at `dest`.
    let initial = scan::scan_snapshot(root)?;
    if initial.info != *expected {
        bail!("The working tree or staging state changed since the snapshot preview; preview again before verifying");
    }
    if !expected.blocked.is_empty() {
        bail!("This snapshot is blocked: {}", expected.blocked.join("; "));
    }

    let source_root = fs::canonicalize(root)
        .map(strip_verbatim_prefix)
        .with_context(|| format!("Cannot resolve project root {}", root.display()))?;
    let deadline = Instant::now() + MATERIALIZE_TIMEOUT;

    let raw_tree = git_ops::list_head_tree(&source_root, &expected.head, deadline)?;
    // `ls-tree -r -t` lists nested trees only, so add the root tree of HEAD.
    let root_tree = git_ops::head_tree_oid(&source_root, &expected.head, deadline)?;
    let mut object_ids: BTreeSet<String> = BTreeSet::new();
    object_ids.insert(expected.head.clone());
    object_ids.insert(root_tree);
    let mut base_files: Vec<(String, String, String)> = Vec::new();
    let mut base_paths: BTreeSet<String> = BTreeSet::new();
    let mut base_bytes = 0u64;
    for entry in raw_tree {
        if entry.kind == "tree" {
            object_ids.insert(entry.oid);
            continue;
        }
        let path = scan::validate_git_path(&entry.path).map_err(|reason| {
            anyhow!(
                "Unsafe tracked path in HEAD ({reason}): {}",
                entry.path.replace('\0', "\\0")
            )
        })?;
        if entry.kind != "blob" || (entry.mode != "100644" && entry.mode != "100755") {
            bail!("Unsupported tracked entry in HEAD: {path}");
        }
        let size = entry
            .size
            .ok_or_else(|| anyhow!("Missing tracked file size for {path}"))?;
        if !base_paths.insert(path.clone()) {
            bail!("Duplicate tracked path in HEAD: {path}");
        }
        base_bytes = base_bytes
            .checked_add(size)
            .ok_or_else(|| anyhow!("Snapshot baseline size overflow"))?;
        if base_files.len() >= scan::MAX_SNAPSHOT_FILES || base_bytes > scan::MAX_SNAPSHOT_BYTES {
            bail!("Snapshot baseline exceeds snapshot limits");
        }
        object_ids.insert(entry.oid.clone());
        base_files.push((path, entry.oid, entry.mode));
    }

    let object_format = git_ops::object_format(&source_root, &expected.head, deadline)?;
    let expected_len = if object_format == "sha256" { 64 } else { 40 };
    if expected.head.len() != expected_len {
        bail!("HEAD commit does not match the repository object format");
    }
    let dest = prepare_dest(&source_root, dest)?;
    create_git_scaffold(&dest, &expected.head, &object_format)?;
    let pack_base = dest.join(".git").join("objects").join("pack").join("pack");
    git_ops::pack_objects(&source_root, &pack_base, &object_ids, deadline)?;

    let actual_head = git_ops::head_commit(&dest, deadline)?;
    if actual_head != expected.head {
        bail!("Isolated repository was created at an unexpected commit");
    }
    git_ops::read_tree(&dest, &expected.head, deadline)?;
    git_ops::write_blobs_to_worktree(&dest, &base_files, deadline)?;

    // Re-check the source after the baseline is written, then overlay the
    // approved final disk state and verify both source and destination.
    let before_overlay = scan::scan_snapshot(&source_root)?;
    if before_overlay.info != initial.info || before_overlay.manifest != initial.manifest {
        bail!("The working tree changed while creating the isolated copy");
    }
    overlay_source_changes(&source_root, &dest, &before_overlay.manifest)?;
    verify_dest(&dest, &expected.head, &before_overlay.manifest, deadline)?;

    let after = scan::scan_snapshot(&source_root)?;
    if after.info != initial.info || after.manifest != initial.manifest {
        bail!("The working tree changed while creating the isolated copy");
    }
    Ok(())
}

/// Build the isolated copy for a staged-area snapshot.
///
/// The destination keeps the original `HEAD` commit as its baseline commit,
/// records the complete staged tree as its index and writes the same staged
/// tree as ordinary worktree files. No worktree content from the source is
/// copied, and staged additions that match `.gitignore` stay tracked in the
/// isolated index.
pub(super) fn materialize_index_snapshot(
    root: &Path,
    expected: &SnapshotInfo,
    dest: &Path,
) -> Result<()> {
    git_ops::validate_commit_id(&expected.head)?;

    let initial = index::scan_index(root)?;
    if initial.info != *expected {
        bail!(
            "The staging area changed since the snapshot preview; preview again before verifying"
        );
    }
    if !expected.blocked.is_empty() {
        bail!("This snapshot is blocked: {}", expected.blocked.join("; "));
    }

    let source_root = fs::canonicalize(root)
        .map(strip_verbatim_prefix)
        .with_context(|| format!("Cannot resolve project root {}", root.display()))?;
    let deadline = Instant::now() + MATERIALIZE_TIMEOUT;

    // Collect the HEAD commit, its full tree and every blob referenced by the
    // final staged tree so the isolated pack is fully self-contained.
    let raw_tree = git_ops::list_head_tree(&source_root, &expected.head, deadline)?;
    let root_tree = git_ops::head_tree_oid(&source_root, &expected.head, deadline)?;
    let mut object_ids: BTreeSet<String> = BTreeSet::new();
    object_ids.insert(expected.head.clone());
    object_ids.insert(root_tree);
    for entry in raw_tree {
        if entry.kind == "tree" {
            object_ids.insert(entry.oid);
            continue;
        }
        let path = scan::validate_git_path(&entry.path).map_err(|reason| {
            anyhow!(
                "Unsafe tracked path in HEAD ({reason}): {}",
                entry.path.replace('\0', "\\0")
            )
        })?;
        if entry.kind != "blob" || (entry.mode != "100644" && entry.mode != "100755") {
            bail!("Unsupported tracked entry in HEAD: {path}");
        }
        if entry.size.is_none() {
            bail!("Missing tracked file size for {path}");
        }
        object_ids.insert(entry.oid.to_ascii_lowercase());
    }
    for entry in initial.entries.values() {
        object_ids.insert(entry.oid.to_ascii_lowercase());
    }

    let object_format = git_ops::object_format(&source_root, &expected.head, deadline)?;
    let expected_len = if object_format == "sha256" { 64 } else { 40 };
    if expected.head.len() != expected_len {
        bail!("HEAD commit does not match the repository object format");
    }
    let dest = prepare_dest(&source_root, dest)?;
    create_git_scaffold(&dest, &expected.head, &object_format)?;
    let pack_base = dest.join(".git").join("objects").join("pack").join("pack");
    git_ops::pack_objects(&source_root, &pack_base, &object_ids, deadline)?;

    let actual_head = git_ops::head_commit(&dest, deadline)?;
    if actual_head != expected.head {
        bail!("Isolated repository was created at an unexpected commit");
    }

    // Build the isolated index from the complete staged tree, then write the
    // same files into its worktree as raw bytes.
    let index_entries: Vec<(String, String, String)> = initial
        .entries
        .iter()
        .map(|(path, entry)| (entry.mode.clone(), entry.oid.clone(), path.clone()))
        .collect();
    git_ops::write_index_entries(&dest, &index_entries, deadline)?;
    let worktree_entries: Vec<(String, String, String)> = initial
        .entries
        .iter()
        .map(|(path, entry)| (path.clone(), entry.oid.clone(), entry.mode.clone()))
        .collect();
    git_ops::write_blobs_to_worktree(&dest, &worktree_entries, deadline)?;
    verify_index_dest(&dest, &expected.head, &initial, deadline)?;

    // Confirm the staged source did not change while the isolated copy was
    // being prepared.
    let after = index::scan_index(&source_root)?;
    if after.info != initial.info || after.changes != initial.changes {
        bail!("The staging area changed while creating the isolated copy");
    }
    Ok(())
}

/// Verify that the isolated index and worktree exactly match the staged tree.
fn verify_index_dest(
    dest: &Path,
    head: &str,
    scanned: &index::IndexScan,
    deadline: Instant,
) -> Result<()> {
    let actual_head = git_ops::head_commit(dest, deadline)?;
    if actual_head != head {
        bail!("Isolated repository HEAD does not match the expected commit");
    }
    let status = git_ops::run_git_text_config(
        dest,
        &[],
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--no-renames",
        ],
        None,
        deadline,
        "git status",
    )?;
    let output = git_ops::require_success(status, "git status")?;
    let mut staged_paths: BTreeSet<String> = BTreeSet::new();
    for entry in output.stdout.split(|byte| *byte == 0) {
        if entry.is_empty() {
            continue;
        }
        if entry.len() < 4 || entry[2] != b' ' {
            bail!("Unexpected git status entry in the isolated copy");
        }
        let x = entry[0];
        let y = entry[1];
        let path = std::str::from_utf8(&entry[3..])
            .context("Non-UTF-8 path in isolated copy status")?
            .to_owned();
        if matches!(x, b'?' | b'!') || matches!(y, b'?' | b'!') {
            bail!("Isolated copy contains an unexpected untracked path: {path}");
        }
        if y != b' ' {
            bail!("Isolated copy worktree differs from the staged index: {path}");
        }
        if x != b' ' {
            staged_paths.insert(path);
        }
    }
    let expected: BTreeSet<String> = scanned.changes.keys().cloned().collect();
    if staged_paths != expected {
        bail!("Isolated copy does not represent the verified staged tree");
    }
    let diff = git_ops::run_git_text_config(
        dest,
        &[],
        &["diff", "--quiet", "--no-ext-diff", "--no-textconv"],
        None,
        deadline,
        "git diff",
    )?;
    if !diff.success {
        bail!("Isolated copy worktree differs from the staged index");
    }
    Ok(())
}

/// Validate that `dest` is new, outside the project, and create it.
fn prepare_dest(root: &Path, dest: &Path) -> Result<PathBuf> {
    let root_canonical = strip_verbatim_prefix(
        fs::canonicalize(root)
            .with_context(|| format!("Cannot resolve project root {}", root.display()))?,
    );
    let dest_absolute = lexical_absolute(dest);
    if is_same_or_within(&root_canonical, &dest_absolute) {
        bail!("The isolated copy must be outside the project directory");
    }
    match fs::symlink_metadata(dest) {
        Ok(_) => bail!("The isolated copy destination already exists"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error)
                .with_context(|| format!("Cannot inspect destination {}", dest.display()))
        }
    }

    // Check the nearest existing ancestor before creating any parent directory
    // so a symlinked parent cannot trick us into writing inside the project.
    if let Some(parent) = dest.parent() {
        let mut probe = if parent.as_os_str().is_empty() {
            PathBuf::from(".")
        } else {
            parent.to_path_buf()
        };
        loop {
            match fs::symlink_metadata(&probe) {
                Ok(_) => {
                    let canonical = strip_verbatim_prefix(
                        fs::canonicalize(&probe)
                            .with_context(|| format!("Cannot resolve {}", probe.display()))?,
                    );
                    if is_same_or_within(&root_canonical, &canonical) {
                        bail!("The isolated copy must be outside the project directory");
                    }
                    break;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    let next = match probe.parent() {
                        Some(parent) => parent.to_path_buf(),
                        None => bail!("Cannot resolve the destination parent directory"),
                    };
                    if next == probe {
                        bail!("Cannot resolve the destination parent directory");
                    }
                    probe = if next.as_os_str().is_empty() {
                        PathBuf::from(".")
                    } else {
                        next
                    };
                }
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("Cannot inspect {}", probe.display()))
                }
            }
        }
    }

    if let Some(parent) = dest.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).with_context(|| {
                format!("Cannot create destination parent {}", parent.display())
            })?;
        }
    }
    let parent_dir = dest
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let parent_canonical = strip_verbatim_prefix(
        fs::canonicalize(&parent_dir)
            .with_context(|| format!("Cannot resolve {}", parent_dir.display()))?,
    );
    if is_same_or_within(&root_canonical, &parent_canonical) {
        bail!("The isolated copy must be outside the project directory");
    }
    let file_name = dest
        .file_name()
        .ok_or_else(|| anyhow!("The isolated copy path has no directory name"))?;
    let final_dest = parent_canonical.join(file_name);
    match fs::symlink_metadata(&final_dest) {
        Ok(_) => bail!("The isolated copy destination already exists"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error)
                .with_context(|| format!("Cannot inspect destination {}", final_dest.display()))
        }
    }
    fs::create_dir(&final_dest)
        .with_context(|| format!("Cannot create isolated copy {}", final_dest.display()))?;
    Ok(final_dest)
}

/// Resolve `.` and `..` lexically without touching the filesystem.
fn lexical_absolute(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            std::path::Component::Prefix(_) | std::path::Component::RootDir => {
                normalized.push(component.as_os_str());
            }
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            std::path::Component::Normal(part) => normalized.push(part),
        }
    }
    normalized
}

fn path_key(path: &Path) -> String {
    let normalized = strip_verbatim_prefix(lexical_absolute(path));
    #[cfg(windows)]
    {
        let mut key = normalized
            .to_string_lossy()
            .replace('/', "\\")
            .to_ascii_lowercase();
        while key.len() > 3 && key.ends_with('\\') {
            key.pop();
        }
        key
    }
    #[cfg(not(windows))]
    {
        let mut key = normalized.to_string_lossy().into_owned();
        while key.len() > 1 && key.ends_with('/') {
            key.pop();
        }
        key
    }
}

fn is_same_or_within(parent: &Path, candidate: &Path) -> bool {
    let parent_key = path_key(parent);
    let candidate_key = path_key(candidate);
    if parent_key.is_empty() {
        return false;
    }
    if candidate_key == parent_key {
        return true;
    }
    let separator = if cfg!(windows) { '\\' } else { '/' };
    if parent_key.ends_with(separator) {
        candidate_key.starts_with(&parent_key)
    } else {
        let prefix = format!("{parent_key}{separator}");
        candidate_key.starts_with(&prefix)
    }
}

/// Create a minimal independent `.git` directory without templates or hooks.
fn create_git_scaffold(dest: &Path, head: &str, object_format: &str) -> Result<()> {
    let git_dir = dest.join(".git");
    fs::create_dir_all(git_dir.join("objects").join("pack"))
        .with_context(|| format!("Cannot create Git object directory in {}", dest.display()))?;
    fs::create_dir_all(git_dir.join("refs").join("heads"))
        .with_context(|| format!("Cannot create Git refs directory in {}", dest.display()))?;
    fs::create_dir_all(git_dir.join("info"))
        .with_context(|| format!("Cannot create Git info directory in {}", dest.display()))?;

    fs::write(git_dir.join("HEAD"), format!("{head}\n"))
        .with_context(|| "Cannot write isolated HEAD")?;

    // Override any user-level hooks path and keep filter/line-ending settings
    // inert even if a later command runs in the isolated copy.
    let hooks_dir = crate::workspace::git::git_path(&git_dir.join("navo-no-hooks"));
    let hooks_text = hooks_dir
        .to_string_lossy()
        .replace('\\', "/")
        .replace('"', "\\\"");
    let version = if object_format == "sha256" { 1 } else { 0 };
    let mut config = String::from("[core]\n");
    config.push_str(&format!("\trepositoryformatversion = {version}\n"));
    config.push_str("\tbare = false\n");
    config.push_str(&format!(
        "\tfilemode = {}\n",
        if cfg!(windows) { "false" } else { "true" }
    ));
    config.push_str("\tlogallrefupdates = false\n");
    config.push_str("\tignorecase = false\n");
    config.push_str("\tautocrlf = false\n");
    config.push_str("\teol = lf\n");
    config.push_str("\tsafecrlf = false\n");
    config.push_str(&format!("\thooksPath = \"{hooks_text}\"\n"));
    if object_format == "sha256" {
        config.push_str("[extensions]\n\tobjectFormat = sha256\n");
    }
    fs::write(git_dir.join("config"), config)
        .with_context(|| "Cannot write isolated Git configuration")?;

    // `info/attributes` has the highest precedence and disables filters and
    // conversions for any command that later reads the isolated worktree.
    fs::write(
        git_dir.join("info").join("attributes"),
        "* -filter -ident -text -working-tree-encoding\n",
    )
    .with_context(|| "Cannot write isolated Git attributes")?;

    // The pack contains only the pinned HEAD commit and its trees/blobs. Always
    // mark the pinned commit as a shallow boundary so Git never expects missing
    // ancestor commits, including shallow source clones where `rev-list` may
    // report no parents for HEAD.
    fs::write(git_dir.join("shallow"), format!("{head}\n"))
        .with_context(|| "Cannot write isolated shallow boundary")?;
    Ok(())
}

fn overlay_source_changes(source_root: &Path, dest: &Path, manifest: &ScanManifest) -> Result<()> {
    // Deletions first so file-to-directory and directory-to-file replacements
    // can be applied in either direction.
    for (path, state) in &manifest.files {
        if state.is_some() {
            continue;
        }
        let target = dest.join(path);
        match fs::symlink_metadata(&target) {
            Ok(meta) => {
                if is_link_metadata(&meta) {
                    bail!("Unsafe link in isolated copy before deleting {path}");
                }
                if meta.is_dir() {
                    bail!("Cannot replace a directory while applying snapshot deletion: {path}");
                }
                fs::remove_file(&target)
                    .with_context(|| format!("Cannot remove snapshot deletion {path}"))?;
                prune_empty_parents(dest, path);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("Cannot inspect isolated path {path}"))
            }
        }
    }

    for (path, state) in &manifest.files {
        let Some(digest) = state else {
            continue;
        };
        let bytes = read_source_file_verified(source_root, path, digest)?;
        let target = dest.join(path);
        match fs::symlink_metadata(&target) {
            Ok(meta) => {
                if is_link_metadata(&meta) || meta.is_dir() {
                    bail!("Cannot overlay changed path {path}: destination is not a regular file");
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("Cannot inspect isolated path {path}"))
            }
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("Cannot create directory for {path}"))?;
        }
        fs::write(&target, &bytes)
            .with_context(|| format!("Cannot write snapshot change {path}"))?;
        #[cfg(unix)]
        {
            let source_meta = fs::metadata(source_root.join(path))
                .with_context(|| format!("Cannot read permissions for {path}"))?;
            fs::set_permissions(&target, source_meta.permissions())
                .with_context(|| format!("Cannot set permissions for {path}"))?;
        }
    }
    Ok(())
}

fn read_source_file_verified(
    source_root: &Path,
    relative: &str,
    digest: &FileDigest,
) -> Result<Vec<u8>> {
    let parts: Vec<&str> = relative.split('/').collect();
    let mut current = source_root.to_path_buf();
    for part in &parts[..parts.len().saturating_sub(1)] {
        current.push(*part);
        let meta = fs::symlink_metadata(&current)
            .with_context(|| format!("Cannot inspect source path for {relative}"))?;
        if is_link_metadata(&meta) || !meta.is_dir() {
            bail!("Source path contains a link or non-directory while copying {relative}");
        }
    }
    if let Some(last) = parts.last() {
        current.push(*last);
    }
    let meta = fs::symlink_metadata(&current)
        .with_context(|| format!("Cannot inspect source file {relative}"))?;
    if is_link_metadata(&meta) || !meta.is_file() {
        bail!("Source path is not a regular file while copying {relative}");
    }
    if meta.len() != digest.size {
        bail!("Snapshot changed while copying {relative}");
    }
    let bytes =
        fs::read(&current).with_context(|| format!("Cannot read source file {relative}"))?;
    if bytes.len() as u64 != digest.size || crate::workspace::sha256_hex(&bytes) != digest.sha256 {
        bail!("Snapshot changed while copying {relative}");
    }
    Ok(bytes)
}

fn prune_empty_parents(dest: &Path, relative: &str) {
    let mut current = Path::new(relative).parent();
    while let Some(parent) = current {
        if parent.as_os_str().is_empty() {
            break;
        }
        let directory = dest.join(parent);
        if fs::remove_dir(&directory).is_err() {
            break;
        }
        current = parent.parent();
    }
}

fn verify_dest(dest: &Path, head: &str, manifest: &ScanManifest, deadline: Instant) -> Result<()> {
    let actual_head = git_ops::head_commit(dest, deadline)?;
    if actual_head != head {
        bail!("Isolated repository HEAD does not match the expected commit");
    }
    for (path, state) in &manifest.files {
        let target = dest.join(path);
        match state {
            None => match fs::symlink_metadata(&target) {
                Ok(_) => bail!("Deleted path still exists in isolated copy: {path}"),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("Cannot inspect isolated path {path}"))
                }
            },
            Some(digest) => {
                let meta = fs::symlink_metadata(&target)
                    .with_context(|| format!("Missing file in isolated copy: {path}"))?;
                if is_link_metadata(&meta) || !meta.is_file() {
                    bail!("Isolated copy path is not a regular file: {path}");
                }
                if meta.len() != digest.size {
                    bail!("Isolated copy size does not match the snapshot: {path}");
                }
                let bytes = fs::read(&target)
                    .with_context(|| format!("Cannot read isolated copy file {path}"))?;
                if crate::workspace::sha256_hex(&bytes) != digest.sha256 {
                    bail!("Isolated copy content does not match the snapshot: {path}");
                }
            }
        }
    }
    Ok(())
}
