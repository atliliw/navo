//! Read-only snapshots of a user's local working tree or staged index and
//! isolated copies used for verification.
//!
//! A local check validates either the final on-disk state of a Git project
//! against its current `HEAD` (the worktree source) or the exact file tree
//! recorded in the Git index (the staged-area source). Inspecting either
//! source is strictly read-only: it never refreshes or rewrites the user's
//! index, runs hooks, applies filters, fetches from a remote, or writes
//! project files.
//!
//! [`materialize`] and [`materialize_for`] build an independent, shallow Git
//! repository in a caller supplied directory. Only the requested `HEAD`
//! commit and the objects needed for its tree are packed locally, then the
//! approved content is written as ordinary files. The destination has no
//! alternates, hard links or hooks, and any drift in the source or mismatch
//! after copying is rejected.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::{Duration, Instant};

mod commit_match;
mod comparison;
mod diff;
mod git_ops;
mod index;
mod materialize;
mod scan;

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};

/// Which version of the local project a snapshot describes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SnapshotSource {
    /// Final contents on disk relative to `HEAD`, including staged and
    /// unstaged changes.
    #[default]
    Worktree,
    /// Contents recorded in the Git index (the staged area) relative to `HEAD`.
    Index,
}

/// Snapshot metadata for one source of a Git project.
///
/// The lists contain normalized, sorted, repository-relative paths using `/`.
/// For worktree snapshots `changed` contains every path whose final on-disk
/// state differs from `HEAD`, including deletions; it excludes paths that were
/// only staged and then reverted on disk. For index snapshots `staged` and
/// `changed` contain the paths whose index entry differs from `HEAD` and the
/// other status lists stay empty. `blocked` contains human-readable reasons
/// that make the snapshot unsafe or impossible to materialize.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotInfo {
    /// Full commit identifier of the project's current `HEAD`.
    pub head: String,
    /// Stable digest of the snapshot identity. For index snapshots this is
    /// the canonical digest of the complete staged file tree.
    pub fingerprint: String,
    /// Paths whose index entry differs from `HEAD`.
    pub staged: Vec<String>,
    /// Paths whose working tree differs from the index.
    pub unstaged: Vec<String>,
    /// Non-ignored untracked paths included in the snapshot.
    pub untracked: Vec<String>,
    /// Paths that are both staged and unstaged (partially staged changes).
    pub partial: Vec<String>,
    /// Paths whose final state differs from `HEAD`.
    pub changed: Vec<String>,
    /// Node test files available in the final snapshot.
    pub tests: Vec<String>,
    /// CommonJS (`.cjs`) modules available in the final snapshot.
    pub modules: Vec<String>,
    /// Reasons the snapshot cannot be used safely; empty when usable.
    pub blocked: Vec<String>,
    /// Estimated total size in bytes of the materialized working tree.
    pub estimated_bytes: u64,
}

/// Path-level differences between the worktree and staged-area contents.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceComparison {
    /// Paths whose change exists only in the worktree (the index matches `HEAD`).
    pub worktree_only: Vec<String>,
    /// Paths whose change exists only in the staged area (the worktree matches `HEAD`).
    pub index_only: Vec<String>,
    /// Paths changed on both sides with different final contents.
    pub different: Vec<String>,
    /// True when both sources describe the same final contents for all paths.
    pub identical: bool,
    /// Human-readable reason when the comparison could not be computed.
    pub unavailable: Option<String>,
}

/// Result of manually checking the latest local commit against a saved report.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitMatch {
    /// One of `unchanged_head`, `matched`, `tree_changed`, `base_changed`
    /// or `unsupported`.
    pub status: String,
    /// Current local `HEAD` commit identifier.
    pub commit: String,
    /// Baseline commit recorded by the original verification report.
    pub base: String,
    /// Whether the commit tree has the same content as the verified tree.
    pub tree_matches: bool,
    /// Whether the commit's only parent is the original baseline.
    pub parent_matches: bool,
    /// Paths that differ between the verified tree and the commit tree.
    pub changed_paths: Vec<String>,
}

/// Digest and size of one worktree file captured at preview time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeDigest {
    pub size: u64,
    pub sha256: String,
}

/// Metadata captured at preview time so on-demand diffs validate the original
/// preview version without rescanning the whole project.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewDiffCache {
    pub comparison: SourceComparison,
    pub head: String,
    /// Worktree final change state for paths in the comparison lists.
    pub worktree_changes: BTreeMap<String, Option<WorktreeDigest>>,
    /// Staged index change state for paths in the comparison lists.
    pub index_changes: BTreeMap<String, Option<TreeEntryRef>>,
    /// Final staged blob sizes for paths in the comparison lists.
    pub index_sizes: BTreeMap<String, u64>,
    /// Baseline HEAD entry and size for paths in the comparison lists.
    pub head_entries: BTreeMap<String, (TreeEntryRef, u64)>,
}

/// Result of inspecting both sources once for a preview response.
#[derive(Clone, Debug)]
pub struct PreviewInspection {
    pub snapshot: SnapshotInfo,
    pub comparison: SourceComparison,
    pub cache: PreviewDiffCache,
}

/// Failure while preparing an on-demand diff for a saved preview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreviewDiffError {
    /// The requested path no longer matches the version pinned by the preview.
    Stale(String),
    /// The request is invalid, blocked or otherwise cannot be served.
    Unavailable(String),
}

impl PreviewDiffError {
    pub fn message(&self) -> &str {
        match self {
            PreviewDiffError::Stale(message) | PreviewDiffError::Unavailable(message) => message,
        }
    }
}

/// One rendered line of an on-demand text diff.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewDiffLine {
    /// `context`, `add` or `remove`.
    pub kind: String,
    pub old_line: Option<u64>,
    pub new_line: Option<u64>,
    pub text: String,
}

/// Bounded text difference between the two versions of one changed path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewDiff {
    pub path: String,
    /// Comparison category: `worktree_only`, `index_only` or `different`.
    pub category: String,
    /// Which version is on the left: `head`, `worktree` or `index`.
    pub left: String,
    /// Which version is on the right: `head`, `worktree` or `index`.
    pub right: String,
    pub lines: Vec<PreviewDiffLine>,
    pub truncated: bool,
    pub binary: bool,
    pub unavailable: Option<String>,
}

/// One regular file entry recorded in a Git tree or index.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreeEntryRef {
    pub mode: String,
    pub oid: String,
}

/// One staged path change relative to the verified baseline commit.
///
/// `entry` is `None` for a staged deletion. Only paths, modes and object ids
/// are stored; file contents are never persisted in reports.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreeChange {
    pub path: String,
    pub entry: Option<TreeEntryRef>,
}

/// Inspect the worktree at `root` without modifying it (legacy entry point).
///
/// The project must be the root of a committed Git work tree. Unsafe paths,
/// links, conflicts, sensitive untracked files, and excluded tracked changes
/// are reported in [`SnapshotInfo::blocked`]; snapshot-wide limits return an
/// error instead of a partial inventory.
#[allow(dead_code)]
pub fn inspect(root: &Path) -> Result<SnapshotInfo> {
    Ok(scan::scan_snapshot(root)?.info)
}

/// Inspect the requested snapshot source without modifying the project.
#[allow(dead_code)]
pub fn inspect_for(root: &Path, source: SnapshotSource) -> Result<SnapshotInfo> {
    match source {
        SnapshotSource::Worktree => inspect(root),
        SnapshotSource::Index => Ok(index::scan_index(root)?.info),
    }
}

/// Inspect the requested source and return its content identity.
///
/// The identity covers the verified content and blockers but ignores staging
/// bookkeeping, so a worktree report stays fresh after the same changes are
/// staged without content edits.
pub fn inspect_with_identity(
    root: &Path,
    source: SnapshotSource,
) -> Result<(SnapshotInfo, String)> {
    match source {
        SnapshotSource::Worktree => {
            let scanned = scan::scan_snapshot(root)?;
            let identity = scan::worktree_content_hash(&scanned);
            Ok((scanned.info, identity))
        }
        SnapshotSource::Index => {
            let scanned = index::scan_index(root)?;
            let identity = index::content_identity(&scanned.info);
            Ok((scanned.info, identity))
        }
    }
}

/// Inspect the requested source and return the persisted report inputs: the
/// snapshot, optional staged path changes and content identity.
pub fn inspect_report_inputs(
    root: &Path,
    source: SnapshotSource,
) -> Result<(SnapshotInfo, Option<Vec<TreeChange>>, String)> {
    match source {
        SnapshotSource::Worktree => {
            let scanned = scan::scan_snapshot(root)?;
            let identity = scan::worktree_content_hash(&scanned);
            Ok((scanned.info, None, identity))
        }
        SnapshotSource::Index => {
            let scanned = index::scan_index(root)?;
            let identity = index::content_identity(&scanned.info);
            Ok((
                scanned.info.clone(),
                Some(scanned.changes_as_list()),
                identity,
            ))
        }
    }
}

/// Inspect the requested source and return the staged path changes needed to
/// locate commit differences later. The changes are only available for index
/// snapshots.
#[allow(dead_code)]
pub fn inspect_with_changes(
    root: &Path,
    source: SnapshotSource,
) -> Result<(SnapshotInfo, Option<Vec<TreeChange>>)> {
    let (info, changes, _) = inspect_report_inputs(root, source)?;
    Ok((info, changes))
}

/// Compare the worktree and staged-area final contents without modifying the
/// project.
#[allow(dead_code)]
pub fn compare_sources(root: &Path) -> Result<SourceComparison> {
    comparison::compare_sources(root)
}

/// Read a staged text file from the project's index without touching the
/// worktree.
pub fn read_index_text(root: &Path, path: &str) -> Result<String> {
    index::read_index_text(root, path)
}

/// Read one file from the selected snapshot source without touching the
/// worktree when reading from the index.
///
/// Returns `Ok(None)` when the path does not exist in that source. Rejects
/// unsafe paths, links, oversized files and non-regular entries.
pub fn read_snapshot_file(
    root: &Path,
    source: SnapshotSource,
    path: &str,
    max_bytes: u64,
) -> Result<Option<Vec<u8>>> {
    let normalized =
        scan::validate_git_path(path).map_err(|reason| anyhow!("Unsafe path: {reason}"))?;
    if normalized != path {
        bail!("Unsafe path for snapshot file read");
    }
    match source {
        SnapshotSource::Worktree => read_worktree_snapshot_file(root, path, max_bytes),
        SnapshotSource::Index => read_index_snapshot_file(root, path, max_bytes),
    }
}

fn read_worktree_snapshot_file(
    root: &Path,
    relative: &str,
    max_bytes: u64,
) -> Result<Option<Vec<u8>>> {
    let parts: Vec<&str> = relative.split('/').collect();
    let mut current = root.to_path_buf();
    for part in &parts[..parts.len().saturating_sub(1)] {
        current.push(*part);
        match std::fs::symlink_metadata(&current) {
            Ok(meta) => {
                if crate::workspace::is_link_metadata(&meta) || !meta.is_dir() {
                    bail!("Path is not a regular directory while reading {relative}");
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error).with_context(|| format!("Cannot inspect path for {relative}"))
            }
        }
    }
    if let Some(last) = parts.last() {
        current.push(*last);
    }
    match std::fs::symlink_metadata(&current) {
        Ok(meta) => {
            if crate::workspace::is_link_metadata(&meta) || !meta.is_file() {
                bail!("Path is not a regular file while reading {relative}");
            }
            if meta.len() > max_bytes {
                bail!("File is too large to inspect safely: {relative}");
            }
            let bytes = std::fs::read(&current)
                .with_context(|| format!("Cannot read snapshot file {relative}"))?;
            if bytes.len() as u64 > max_bytes {
                bail!("File is too large to inspect safely: {relative}");
            }
            Ok(Some(bytes))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => {
            Err(error).with_context(|| format!("Cannot inspect snapshot file {relative}"))
        }
    }
}

fn read_index_snapshot_file(
    root: &Path,
    relative: &str,
    max_bytes: u64,
) -> Result<Option<Vec<u8>>> {
    let deadline = Instant::now() + Duration::from_secs(120);
    let (project_root, _) = git_ops::discover_repository(root, deadline)?;
    let output = git_ops::ls_files_stage_path(&project_root, relative, deadline)?;
    let mut records = output
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty());
    let Some(record) = records.next() else {
        return Ok(None);
    };
    if records.next().is_some() {
        bail!("Ambiguous staged entry for {relative}");
    }
    let tab = record
        .iter()
        .position(|byte| *byte == b'\t')
        .ok_or_else(|| anyhow!("Unexpected git ls-files entry for {relative}"))?;
    let meta =
        std::str::from_utf8(&record[..tab]).context("Non-UTF-8 metadata in git ls-files entry")?;
    let mut fields = meta.split_whitespace();
    let mode = fields.next().unwrap_or("");
    let oid = fields.next().unwrap_or("").to_ascii_lowercase();
    let stage = fields.next().unwrap_or("");
    if stage != "0" {
        bail!("Unmerged staged entry for {relative}");
    }
    if mode != "100644" && mode != "100755" {
        bail!("Staged entry is not a regular file: {relative}");
    }
    let valid_oid =
        (oid.len() == 40 || oid.len() == 64) && oid.bytes().all(|byte| byte.is_ascii_hexdigit());
    if !valid_oid {
        bail!("Unsupported staged object id for {relative}");
    }
    let record_path =
        std::str::from_utf8(&record[tab + 1..]).context("Non-UTF-8 path in staged entry")?;
    let normalized = scan::validate_git_path(record_path).map_err(|reason| anyhow!("{reason}"))?;
    if normalized != relative {
        bail!("Unexpected staged path while reading {relative}");
    }
    let sizes = git_ops::blob_sizes(&project_root, std::slice::from_ref(&oid), &[], deadline)?;
    let size = sizes
        .first()
        .copied()
        .flatten()
        .ok_or_else(|| anyhow!("Missing staged object for {relative}"))?;
    if size > max_bytes {
        bail!("File is too large to inspect safely: {relative}");
    }
    let bytes = git_ops::read_blob_with(&project_root, &oid, size as usize, &[], deadline)?;
    if bytes.len() as u64 != size {
        bail!("Staged file changed while reading {relative}");
    }
    Ok(Some(bytes))
}

/// Inspect both sources once and capture the preview response data plus the
/// metadata needed for pinned on-demand diffs.
pub fn inspect_preview(root: &Path, source: SnapshotSource) -> Result<PreviewInspection> {
    match source {
        SnapshotSource::Worktree => {
            let worktree = scan::scan_snapshot(root)?;
            let snapshot = worktree.info.clone();
            let head = snapshot.head.clone();
            match index::scan_index(root) {
                Ok(staged) => match comparison::compare_scanned(root, &worktree, &staged) {
                    Ok(comparison) => {
                        let cache =
                            build_diff_cache(&comparison, &head, Some((&worktree, &staged)));
                        Ok(PreviewInspection {
                            snapshot,
                            comparison,
                            cache,
                        })
                    }
                    Err(error) => Ok(unavailable_preview(snapshot, &head, &error)),
                },
                Err(error) => Ok(unavailable_preview(snapshot, &head, &error)),
            }
        }
        SnapshotSource::Index => {
            let staged = index::scan_index(root)?;
            let snapshot = staged.info.clone();
            let head = snapshot.head.clone();
            match scan::scan_snapshot(root) {
                Ok(worktree) => match comparison::compare_scanned(root, &worktree, &staged) {
                    Ok(comparison) => {
                        let cache =
                            build_diff_cache(&comparison, &head, Some((&worktree, &staged)));
                        Ok(PreviewInspection {
                            snapshot,
                            comparison,
                            cache,
                        })
                    }
                    Err(error) => Ok(unavailable_preview(snapshot, &head, &error)),
                },
                Err(error) => Ok(unavailable_preview(snapshot, &head, &error)),
            }
        }
    }
}

fn unavailable_preview(
    snapshot: SnapshotInfo,
    head: &str,
    error: &anyhow::Error,
) -> PreviewInspection {
    let comparison = SourceComparison {
        unavailable: Some(format!("{error:#}")),
        ..Default::default()
    };
    PreviewInspection {
        snapshot,
        cache: PreviewDiffCache {
            comparison: comparison.clone(),
            head: head.to_owned(),
            ..Default::default()
        },
        comparison,
    }
}

fn build_diff_cache(
    comparison: &SourceComparison,
    head: &str,
    scanned: Option<(&scan::ScanResult, &index::IndexScan)>,
) -> PreviewDiffCache {
    let mut cache = PreviewDiffCache {
        comparison: comparison.clone(),
        head: head.to_owned(),
        ..Default::default()
    };
    let Some((worktree, staged)) = scanned else {
        return cache;
    };
    if comparison.unavailable.is_some() {
        return cache;
    }
    let mut relevant: BTreeSet<String> = BTreeSet::new();
    relevant.extend(comparison.worktree_only.iter().cloned());
    relevant.extend(comparison.index_only.iter().cloned());
    relevant.extend(comparison.different.iter().cloned());
    for path in relevant {
        if let Some(state) = worktree.manifest.files.get(&path) {
            cache.worktree_changes.insert(
                path.clone(),
                state.as_ref().map(|digest| WorktreeDigest {
                    size: digest.size,
                    sha256: digest.sha256.clone(),
                }),
            );
        }
        if let Some(state) = staged.changes.get(&path) {
            cache.index_changes.insert(
                path.clone(),
                state.as_ref().map(|entry| TreeEntryRef {
                    mode: entry.mode.clone(),
                    oid: entry.oid.clone(),
                }),
            );
        }
        if let Some(size) = staged.sizes.get(&path) {
            cache.index_sizes.insert(path.clone(), *size);
        }
        if let Some((entry, size)) = staged.head_entries.get(&path) {
            cache
                .head_entries
                .insert(path.clone(), (entry.clone(), *size));
        }
    }
    cache
}

/// Serve a pinned diff for a saved preview using cached metadata.
///
/// Only the requested path is re-checked against the preview state; no full
/// project scan runs. Changed paths return [`PreviewDiffError::Stale`].
pub fn cached_preview_diff(
    root: &Path,
    cache: &PreviewDiffCache,
    path: &str,
    category: &str,
) -> std::result::Result<PreviewDiff, PreviewDiffError> {
    diff::cached_preview_diff(root, cache, path, category)
}

/// Manually compare the latest local commit with a saved staged-area report.
///
/// `base` is the original baseline commit, `verified_tree` is the canonical
/// digest of the verified staged tree and `verified_changes` are the staged
/// changes used to locate differing paths when available.
pub fn match_head(
    root: &Path,
    base: &str,
    verified_tree: &str,
    verified_changes: Option<&[TreeChange]>,
) -> Result<CommitMatch> {
    commit_match::match_head(root, base, verified_tree, verified_changes)
}

/// Materialize the approved worktree snapshot into a new, independent Git
/// repository (legacy entry point).
///
/// `dest` must not exist. The source is inspected again and must match
/// `expected` both before and after copying; any drift is rejected. The
/// destination keeps `expected.head` as its `HEAD` and overlays the final disk
/// changes from the source snapshot. Cleanup of `dest` remains the caller's
/// responsibility.
#[allow(dead_code)]
pub fn materialize(root: &Path, expected: &SnapshotInfo, dest: &Path) -> Result<()> {
    materialize::materialize_snapshot(root, expected, dest)
}

/// Materialize the approved snapshot for the selected source into a new,
/// independent Git repository.
pub fn materialize_for(
    root: &Path,
    expected: &SnapshotInfo,
    dest: &Path,
    source: SnapshotSource,
) -> Result<()> {
    match source {
        SnapshotSource::Worktree => materialize::materialize_snapshot(root, expected, dest),
        SnapshotSource::Index => materialize::materialize_index_snapshot(root, expected, dest),
    }
}

#[cfg(test)]
mod tests;
