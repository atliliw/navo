//! Read-only snapshot inventory, validation and fingerprinting.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use sha2::{Digest, Sha256};

use super::git_ops;
use super::SnapshotInfo;
use crate::delivery::Suite;
use crate::workspace::is_link_metadata;
use crate::workspace::patch::{exclusion_for, is_protected_test_path, ExclusionReason};

/// Maximum number of files in the baseline or final snapshot.
pub(super) const MAX_SNAPSHOT_FILES: usize = 20_000;
/// Maximum total bytes in the baseline or final snapshot.
pub(super) const MAX_SNAPSHOT_BYTES: u64 = 256 * 1024 * 1024;
/// Maximum bytes read for one changed or untracked file.
pub(super) const MAX_SINGLE_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum number of status records considered in one scan.
const MAX_STATUS_RECORDS: usize = 100_000;
/// Maximum normalized path length accepted in a snapshot.
const MAX_PATH_BYTES: usize = 4096;
/// Wall-clock limit for one inspection pass.
const INSPECT_TIMEOUT: Duration = Duration::from_secs(120);

/// Digest and size of a regular file in the final snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FileDigest {
    pub size: u64,
    pub sha256: String,
}

/// Final on-disk state for each path that differs from `HEAD`.
///
/// `None` marks a deleted path; `Some` marks an existing regular file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ScanManifest {
    pub files: BTreeMap<String, Option<FileDigest>>,
}

/// Complete result of one read-only scan.
pub(super) struct ScanResult {
    pub info: SnapshotInfo,
    pub manifest: ScanManifest,
}

#[derive(Clone)]
struct HeadFile {
    oid: String,
    size: u64,
}

enum DiskState {
    Missing,
    Present(FileDigest),
}

struct StatusRecord {
    x: u8,
    y: u8,
    path: Vec<u8>,
}

/// A same-size worktree file whose content must be compared with the HEAD
/// blob. Collected first so all HEAD blobs are hashed in one Git process.
struct PendingCompare {
    path: String,
    digest: FileDigest,
    oid: String,
}

/// Inspect the project and build its snapshot metadata.
pub(super) fn scan_snapshot(root: &std::path::Path) -> Result<ScanResult> {
    let deadline = Instant::now() + INSPECT_TIMEOUT;
    let (project_root, head) = git_ops::discover_repository(root, deadline)?;
    // Discover configured filter drivers by name only, then disable them for
    // every read-only command so `git status` cannot run repository-configured
    // clean or process commands against the user's files.
    let filter_config = git_ops::filter_overrides(&project_root, deadline)?;

    let raw_tree = git_ops::list_head_tree_with(&project_root, &head, &filter_config, deadline)?;
    let mut head_files: BTreeMap<String, HeadFile> = BTreeMap::new();
    let mut unsupported_head_paths: BTreeSet<String> = BTreeSet::new();
    let mut blocked: BTreeSet<String> = BTreeSet::new();
    let mut head_bytes: u64 = 0;

    for entry in raw_tree {
        if entry.kind == "tree" {
            continue;
        }
        let path = match validate_git_path(&entry.path) {
            Ok(path) => path,
            Err(reason) => {
                blocked.insert(format!(
                    "Unsafe path in HEAD ({reason}): {}",
                    display_raw_path(&entry.path)
                ));
                continue;
            }
        };
        if entry.kind == "commit" || entry.mode == "160000" {
            blocked.insert(format!("Tracked submodule is not supported: {path}"));
            unsupported_head_paths.insert(path);
            continue;
        }
        if entry.mode == "120000" {
            blocked.insert(format!("Tracked symbolic link is not supported: {path}"));
            unsupported_head_paths.insert(path);
            continue;
        }
        if entry.kind != "blob" || (entry.mode != "100644" && entry.mode != "100755") {
            blocked.insert(format!("Unsupported tracked file type or mode: {path}"));
            unsupported_head_paths.insert(path);
            continue;
        }
        let size = match entry.size {
            Some(size) => size,
            None => {
                blocked.insert(format!("Cannot determine tracked file size: {path}"));
                unsupported_head_paths.insert(path);
                continue;
            }
        };
        if head_files.contains_key(&path) {
            blocked.insert(format!("Duplicate tracked path in HEAD: {path}"));
            continue;
        }
        head_files.insert(
            path,
            HeadFile {
                oid: entry.oid,
                size,
            },
        );
        head_bytes = head_bytes
            .checked_add(size)
            .ok_or_else(|| anyhow!("Snapshot baseline size overflow"))?;
        if head_files.len() > MAX_SNAPSHOT_FILES {
            bail!(
                "Snapshot baseline has more than {} files",
                MAX_SNAPSHOT_FILES
            );
        }
        if head_bytes > MAX_SNAPSHOT_BYTES {
            bail!(
                "Snapshot baseline exceeds the {} byte limit",
                MAX_SNAPSHOT_BYTES
            );
        }
    }
    reject_case_collisions(head_files.keys(), &mut blocked);

    // Sparse checkout, skip-worktree and assume-unchanged entries can hide
    // work-tree edits from `git status`; refuse them instead of reporting a
    // falsely clean snapshot.
    if git_ops::sparse_checkout_enabled(&project_root, deadline)? {
        blocked.insert("Sparse checkout is not supported for local snapshot checks".to_owned());
    }
    for (tag, path) in git_ops::hidden_index_entries(&project_root, &filter_config, deadline)? {
        let mut flags = Vec::new();
        if tag.eq_ignore_ascii_case(&b'S') {
            flags.push("skip-worktree");
        }
        if tag.is_ascii_lowercase() {
            flags.push("assume-unchanged");
        }
        blocked.insert(format!(
            "Index entry uses {} and can hide work-tree edits: {path}",
            flags.join(" and ")
        ));
    }

    let status = git_ops::status_bytes(&project_root, &filter_config, deadline)?;
    let records = parse_status_records(&status)?;
    if records.len() > MAX_STATUS_RECORDS {
        bail!("Working tree has too many status entries to inspect safely");
    }

    let mut staged: BTreeSet<String> = BTreeSet::new();
    let mut unstaged: BTreeSet<String> = BTreeSet::new();
    let mut untracked: BTreeSet<String> = BTreeSet::new();
    let mut partial: BTreeSet<String> = BTreeSet::new();
    let mut changed: BTreeSet<String> = BTreeSet::new();
    let mut manifest = ScanManifest {
        files: BTreeMap::new(),
    };
    let mut pending_compare: Vec<PendingCompare> = Vec::new();

    for record in records {
        if record.x == b'!' && record.y == b'!' {
            // Ignored build outputs stay out of the snapshot silently, but an
            // ignored credential file is still reported as a blocking
            // exclusion instead of disappearing without explanation.
            // Ignored paths never enter the snapshot. Decode strictly so a
            // non-UTF-8 name is skipped instead of being lossily reinterpreted.
            let Ok(raw_ignored) = std::str::from_utf8(&record.path) else {
                continue;
            };
            let ignored_path = raw_ignored
                .replace('\\', "/")
                .trim_end_matches('/')
                .to_owned();
            if !ignored_path.is_empty()
                && matches!(
                    exclusion_for(&ignored_path),
                    Some((ExclusionReason::Credential, _))
                )
            {
                blocked.insert(format!(
                    "Sensitive ignored file is excluded: {}",
                    display_raw_path(&ignored_path)
                ));
            }
            continue;
        }
        // Reject non-UTF-8 paths instead of lossily converting them to a
        // different string that might collide with a valid path.
        let raw_path = match std::str::from_utf8(&record.path) {
            Ok(path) => path,
            Err(_) => {
                blocked.insert(
                    "Working tree contains a non-UTF-8 path that cannot be inspected safely"
                        .to_owned(),
                );
                continue;
            }
        };
        let path = match validate_git_path(raw_path) {
            Ok(path) => path,
            Err(reason) => {
                blocked.insert(format!(
                    "Unsafe path in working tree ({reason}): {}",
                    display_raw_path(raw_path)
                ));
                continue;
            }
        };
        if record.x == b'?' && record.y == b'?' {
            process_untracked(
                &project_root,
                &path,
                &head_files,
                &unsupported_head_paths,
                &filter_config,
                &mut untracked,
                &mut changed,
                &mut manifest,
                &mut blocked,
                &mut pending_compare,
            )?;
            continue;
        }
        if is_conflict_status(record.x, record.y) {
            blocked.insert(format!("Unresolved merge conflict: {path}"));
            continue;
        }

        let is_staged = record.x != b' ' && record.x != b'?' && record.x != b'!';
        let is_unstaged = record.y != b' ' && record.y != b'?' && record.y != b'!';
        if is_staged {
            staged.insert(path.clone());
        }
        if is_unstaged {
            unstaged.insert(path.clone());
        }
        if is_staged && is_unstaged {
            partial.insert(path.clone());
        }
        if unsupported_head_paths.contains(&path) {
            continue;
        }

        let disk = match inspect_disk_entry(&project_root, &path, MAX_SINGLE_FILE_BYTES) {
            Ok(state) => state,
            Err(reason) => {
                blocked.insert(format!("Cannot snapshot {path}: {reason}"));
                continue;
            }
        };
        let head_entry = head_files.get(&path);
        match (head_entry, disk) {
            (None, DiskState::Missing) => {}
            (None, DiskState::Present(digest)) => {
                apply_final_change(
                    &path,
                    Some(digest),
                    &mut changed,
                    &mut manifest,
                    &mut blocked,
                );
            }
            (Some(_), DiskState::Missing) => {
                apply_final_change(&path, None, &mut changed, &mut manifest, &mut blocked);
            }
            (Some(head_file), DiskState::Present(digest)) => {
                if digest.size == head_file.size {
                    pending_compare.push(PendingCompare {
                        path: path.clone(),
                        digest,
                        oid: head_file.oid.clone(),
                    });
                } else {
                    apply_final_change(
                        &path,
                        Some(digest),
                        &mut changed,
                        &mut manifest,
                        &mut blocked,
                    );
                }
            }
        }
    }

    resolve_pending_compare(
        &project_root,
        &filter_config,
        deadline,
        pending_compare,
        &mut changed,
        &mut manifest,
        &mut blocked,
    )?;

    let final_files = build_final_files(&head_files, &manifest);
    let estimated_bytes = validate_final_files(&final_files)?;
    reject_case_collisions(final_files.keys(), &mut blocked);
    reject_file_directory_conflicts(&final_files, &mut blocked);

    let tests: Vec<String> = final_files
        .keys()
        .filter(|path| is_protected_test_path(path.as_str(), Suite::Node))
        .cloned()
        .collect();
    let modules: Vec<String> = final_files
        .keys()
        .filter(|path| path.as_str().to_ascii_lowercase().ends_with(".cjs"))
        .cloned()
        .collect();

    let staged: Vec<String> = staged.into_iter().collect();
    let unstaged: Vec<String> = unstaged.into_iter().collect();
    let untracked: Vec<String> = untracked.into_iter().collect();
    let partial: Vec<String> = partial.into_iter().collect();
    let changed: Vec<String> = changed.into_iter().collect();
    let blocked: Vec<String> = blocked.into_iter().collect();

    // Staging state is part of the preview identity, so two snapshots with the
    // same final files but different index content produce different digests.
    // An unmerged index may not always produce a raw cached diff; conflicts
    // are already blocking, so use a stable marker in that case.
    let cached_diff = match git_ops::cached_diff_raw(&project_root, &head, &filter_config, deadline)
    {
        Ok(diff) => diff,
        Err(_) if blocked.iter().any(|entry| entry.contains("conflict")) => {
            b"unmerged-index".to_vec()
        }
        Err(error) => return Err(error),
    };
    let fingerprint = snapshot_fingerprint(
        &head,
        &staged,
        &unstaged,
        &untracked,
        &partial,
        &changed,
        &blocked,
        &manifest,
        &cached_diff,
    );

    Ok(ScanResult {
        info: SnapshotInfo {
            head,
            fingerprint,
            staged,
            unstaged,
            untracked,
            partial,
            changed,
            tests,
            modules,
            blocked,
            estimated_bytes,
        },
        manifest,
    })
}

/// Hash all pending HEAD blobs in one Git process and apply files whose
/// content differs from the HEAD version.
fn resolve_pending_compare(
    project_root: &Path,
    filter_config: &[OsString],
    deadline: Instant,
    pending: Vec<PendingCompare>,
    changed: &mut BTreeSet<String>,
    manifest: &mut ScanManifest,
    blocked: &mut BTreeSet<String>,
) -> Result<()> {
    if pending.is_empty() {
        return Ok(());
    }
    let oids: Vec<String> = pending
        .iter()
        .map(|item| item.oid.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let results = git_ops::hash_blobs_batch(project_root, &oids, filter_config, deadline)?;
    let hashes: BTreeMap<String, Option<(u64, String)>> = oids.into_iter().zip(results).collect();
    for item in pending {
        let matches = matches!(
            hashes.get(&item.oid),
            Some(Some((size, sha256))) if *size == item.digest.size && sha256 == &item.digest.sha256
        );
        if !matches {
            apply_final_change(&item.path, Some(item.digest), changed, manifest, blocked);
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn process_untracked(
    root: &std::path::Path,
    path: &str,
    head_files: &BTreeMap<String, HeadFile>,
    unsupported_head_paths: &BTreeSet<String>,
    _config_overrides: &[OsString],
    untracked: &mut BTreeSet<String>,
    changed: &mut BTreeSet<String>,
    manifest: &mut ScanManifest,
    blocked: &mut BTreeSet<String>,
    pending_compare: &mut Vec<PendingCompare>,
) -> Result<()> {
    match exclusion_for(path) {
        Some((ExclusionReason::NavoArtifact, _))
        | Some((ExclusionReason::GeneratedDependency, _)) => return Ok(()),
        Some((ExclusionReason::Credential, _)) => {
            blocked.insert(format!("Sensitive untracked file is excluded: {path}"));
            return Ok(());
        }
        None => {}
    }
    if unsupported_head_paths.contains(path) {
        return Ok(());
    }
    let disk = match inspect_disk_entry(root, path, MAX_SINGLE_FILE_BYTES) {
        Ok(state) => state,
        Err(reason) => {
            blocked.insert(format!("Cannot snapshot untracked path {path}: {reason}"));
            return Ok(());
        }
    };
    let DiskState::Present(digest) = disk else {
        return Ok(());
    };
    untracked.insert(path.to_owned());
    match head_files.get(path) {
        Some(head_file) if digest.size == head_file.size => {
            pending_compare.push(PendingCompare {
                path: path.to_owned(),
                digest,
                oid: head_file.oid.clone(),
            });
        }
        _ => apply_final_change(path, Some(digest), changed, manifest, blocked),
    }
    Ok(())
}

fn apply_final_change(
    path: &str,
    state: Option<FileDigest>,
    changed: &mut BTreeSet<String>,
    manifest: &mut ScanManifest,
    blocked: &mut BTreeSet<String>,
) {
    if let Some((reason, _)) = exclusion_for(path) {
        let message = match reason {
            ExclusionReason::Credential => format!("Sensitive changed file is excluded: {path}"),
            ExclusionReason::GeneratedDependency => {
                format!("Changed generated dependency or output is excluded: {path}")
            }
            ExclusionReason::NavoArtifact => {
                format!("Changed Navo artifact is excluded: {path}")
            }
        };
        blocked.insert(message);
        return;
    }
    changed.insert(path.to_owned());
    manifest.files.insert(path.to_owned(), state);
}

fn build_final_files(
    head_files: &BTreeMap<String, HeadFile>,
    manifest: &ScanManifest,
) -> BTreeMap<String, u64> {
    let mut files = BTreeMap::new();
    for (path, head_file) in head_files {
        match manifest.files.get(path) {
            Some(Some(digest)) => {
                files.insert(path.clone(), digest.size);
            }
            Some(None) => {}
            None => {
                files.insert(path.clone(), head_file.size);
            }
        }
    }
    for (path, state) in &manifest.files {
        if head_files.contains_key(path) {
            continue;
        }
        if let Some(digest) = state {
            files.insert(path.clone(), digest.size);
        }
    }
    files
}

fn validate_final_files(files: &BTreeMap<String, u64>) -> Result<u64> {
    if files.len() > MAX_SNAPSHOT_FILES {
        bail!(
            "Snapshot would contain more than {} files",
            MAX_SNAPSHOT_FILES
        );
    }
    let mut total = 0u64;
    for size in files.values() {
        total = total
            .checked_add(*size)
            .ok_or_else(|| anyhow!("Snapshot size overflow"))?;
        if total > MAX_SNAPSHOT_BYTES {
            bail!("Snapshot exceeds the {} byte limit", MAX_SNAPSHOT_BYTES);
        }
    }
    Ok(total)
}

pub(super) fn reject_case_collisions<'a, I>(paths: I, blocked: &mut BTreeSet<String>)
where
    I: IntoIterator<Item = &'a String>,
{
    let mut seen: BTreeMap<String, String> = BTreeMap::new();
    for path in paths {
        let key = path.to_lowercase();
        match seen.get(&key) {
            Some(previous) if previous != path => {
                blocked.insert(format!(
                    "Case-insensitive path collision: {previous} and {path}"
                ));
            }
            Some(_) => {}
            None => {
                seen.insert(key, path.clone());
            }
        }
    }
}

pub(super) fn reject_file_directory_conflicts(
    files: &BTreeMap<String, u64>,
    blocked: &mut BTreeSet<String>,
) {
    for path in files.keys() {
        let parts: Vec<&str> = path.split('/').collect();
        let mut prefix = String::new();
        for part in &parts[..parts.len().saturating_sub(1)] {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(*part);
            if files.contains_key(&prefix) {
                blocked.insert(format!(
                    "Path conflict between file and directory: {prefix} and {path}"
                ));
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn snapshot_fingerprint(
    head: &str,
    staged: &[String],
    unstaged: &[String],
    untracked: &[String],
    partial: &[String],
    changed: &[String],
    blocked: &[String],
    manifest: &ScanManifest,
    cached_diff: &[u8],
) -> String {
    let mut hash = Sha256::new();
    hash_bytes(&mut hash, b"navo-local-snapshot-v1");
    hash_bytes(&mut hash, head.as_bytes());
    for list in [staged, unstaged, untracked, partial, changed, blocked] {
        hash_bytes(&mut hash, &(list.len() as u64).to_le_bytes());
        for item in list {
            hash_bytes(&mut hash, item.as_bytes());
        }
    }
    hash_bytes(&mut hash, &(cached_diff.len() as u64).to_le_bytes());
    hash_bytes(&mut hash, cached_diff);
    hash_bytes(&mut hash, &(manifest.files.len() as u64).to_le_bytes());
    for (path, state) in &manifest.files {
        hash_bytes(&mut hash, path.as_bytes());
        match state {
            None => hash_bytes(&mut hash, &[0]),
            Some(digest) => {
                hash_bytes(&mut hash, &[1]);
                hash_bytes(&mut hash, &digest.size.to_le_bytes());
                hash_bytes(&mut hash, digest.sha256.as_bytes());
            }
        }
    }
    format!("{:x}", hash.finalize())
}

fn hash_bytes(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

/// Digest of the verified worktree content that ignores staging bookkeeping.
///
/// The digest covers the baseline commit, every final changed file digest or
/// deletion, and the blocker list. Moving the same changes between the
/// worktree and the index does not change it, while any content edit, new
/// untracked draft or new blocker does.
pub(super) fn worktree_content_hash(scan: &ScanResult) -> String {
    let mut hasher = Sha256::new();
    hash_bytes(&mut hasher, b"navo-local-worktree-content-v1");
    hash_bytes(&mut hasher, scan.info.head.as_bytes());
    hash_bytes(
        &mut hasher,
        &(scan.manifest.files.len() as u64).to_le_bytes(),
    );
    for (path, state) in &scan.manifest.files {
        hash_bytes(&mut hasher, path.as_bytes());
        match state {
            None => hash_bytes(&mut hasher, &[0]),
            Some(digest) => {
                hash_bytes(&mut hasher, &[1]);
                hash_bytes(&mut hasher, &digest.size.to_le_bytes());
                hash_bytes(&mut hasher, digest.sha256.as_bytes());
            }
        }
    }
    hash_bytes(&mut hasher, &(scan.info.blocked.len() as u64).to_le_bytes());
    for entry in &scan.info.blocked {
        hash_bytes(&mut hasher, entry.as_bytes());
    }
    format!("{:x}", hasher.finalize())
}

fn parse_status_records(bytes: &[u8]) -> Result<Vec<StatusRecord>> {
    let mut records = Vec::new();
    for entry in bytes.split(|byte| *byte == 0) {
        if entry.is_empty() {
            continue;
        }
        if entry.len() < 4 || entry[2] != b' ' {
            bail!("Unexpected git status entry");
        }
        records.push(StatusRecord {
            x: entry[0],
            y: entry[1],
            path: entry[3..].to_vec(),
        });
    }
    Ok(records)
}

fn is_conflict_status(x: u8, y: u8) -> bool {
    x == b'U' || y == b'U' || (x == b'A' && y == b'A') || (x == b'D' && y == b'D')
}

/// Normalize a Git-reported path and reject unsafe or non-portable names.
pub(super) fn validate_git_path(raw: &str) -> std::result::Result<String, &'static str> {
    if raw.is_empty() || raw.contains('\0') {
        return Err("empty path");
    }
    if raw.len() > MAX_PATH_BYTES {
        return Err("path is too long");
    }
    // Windows Git reports separators as `/`, but normalize backslashes too so
    // traversal-like names are always evaluated component by component.
    let normalized = raw.replace('\\', "/");
    if normalized.starts_with('/') || normalized.ends_with('/') {
        return Err("absolute or trailing separator");
    }
    if normalized.len() >= 2 && normalized.as_bytes()[1] == b':' {
        return Err("drive-qualified path");
    }
    for segment in normalized.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err("empty or traversal component");
        }
        if segment.eq_ignore_ascii_case(".git") {
            return Err(".git component");
        }
        if segment.chars().any(|ch| ch.is_control()) {
            return Err("control character");
        }
        if cfg!(windows)
            && (segment.ends_with('.') || segment.ends_with(' ') || segment.contains(':'))
        {
            return Err("Windows-invalid path component");
        }
        if cfg!(windows) && is_windows_reserved_name(segment) {
            return Err("Windows reserved path component");
        }
    }
    Ok(normalized)
}

fn is_windows_reserved_name(segment: &str) -> bool {
    let stem = segment
        .split('.')
        .next()
        .unwrap_or(segment)
        .trim_end_matches(' ');
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn display_raw_path(raw: &str) -> String {
    let mut text: String = raw.chars().take(200).collect();
    if raw.chars().count() > 200 {
        text.push_str("...");
    }
    text.replace('\0', "\\0")
        .replace(|ch| ch == '\r' || ch == '\n', " ")
}

fn inspect_disk_entry(
    root: &std::path::Path,
    relative: &str,
    max_bytes: u64,
) -> std::result::Result<DiskState, String> {
    let parts: Vec<&str> = relative.split('/').collect();
    let mut current = root.to_path_buf();
    for part in &parts[..parts.len().saturating_sub(1)] {
        current.push(*part);
        match fs::symlink_metadata(&current) {
            Ok(meta) => {
                if is_link_metadata(&meta) {
                    return Err(format!("link or reparse point in path at {part}"));
                }
                if !meta.is_dir() {
                    return Err(format!("non-directory parent at {part}"));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(DiskState::Missing);
            }
            Err(error) => return Err(format!("cannot inspect parent: {error}")),
        }
    }
    if let Some(last) = parts.last() {
        current.push(*last);
    }
    let meta = match fs::symlink_metadata(&current) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(DiskState::Missing);
        }
        Err(error) => return Err(format!("cannot inspect path: {error}")),
    };
    if is_link_metadata(&meta) {
        return Err("symbolic link or reparse point".to_owned());
    }
    if !meta.is_file() {
        return Err("not a regular file".to_owned());
    }
    if meta.len() > max_bytes {
        return Err(format!(
            "file exceeds the {max_bytes} byte single-file limit"
        ));
    }
    let file = fs::File::open(&current).map_err(|error| format!("cannot open file: {error}"))?;
    let mut hasher = Sha256::new();
    let mut reader = std::io::BufReader::new(file);
    let mut buffer = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let read = reader
            .read(&mut buffer)
            .map_err(|error| format!("cannot read file: {error}"))?;
        if read == 0 {
            break;
        }
        total = total
            .checked_add(read as u64)
            .ok_or_else(|| "file size overflow".to_owned())?;
        if total > max_bytes {
            return Err(format!(
                "file exceeds the {max_bytes} byte single-file limit"
            ));
        }
        hasher.update(&buffer[..read]);
    }
    Ok(DiskState::Present(FileDigest {
        size: total,
        sha256: format!("{:x}", hasher.finalize()),
    }))
}
