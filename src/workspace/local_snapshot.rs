//! Read-only snapshots of a user's local working tree and isolated copies.
//!
//! A local check validates the final on-disk state of a Git project against
//! its current `HEAD`, covering staged and unstaged changes together. Inspecting
//! the source is strictly read-only: it never refreshes the user's index, runs
//! hooks, applies filters, fetches from a remote, or writes project files.
//!
//! [`materialize`] builds an independent, shallow Git repository in a caller
//! supplied directory. Only the requested `HEAD` commit and its tree are packed
//! locally, then the approved final disk changes are overlaid as ordinary
//! files. The destination has no alternates, hard links or hooks, and any drift
//! in the source or mismatch after copying is rejected.

use std::path::Path;

mod git_ops;
mod materialize;
mod scan;

use anyhow::Result;
use serde::{Deserialize, Serialize};

/// Snapshot metadata for the current working tree of a Git project.
///
/// The lists contain normalized, sorted, repository-relative paths using `/`.
/// `changed` contains every path whose final on-disk state differs from
/// `HEAD`, including deletions; it excludes paths that were only staged and
/// then reverted on disk. `blocked` contains human-readable reasons that make
/// the snapshot unsafe or impossible to materialize.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotInfo {
    /// Full commit identifier of the project's current `HEAD`.
    pub head: String,
    /// Stable digest of `HEAD`, staging state, and the final changed files.
    pub fingerprint: String,
    /// Paths whose index entry differs from `HEAD`.
    pub staged: Vec<String>,
    /// Paths whose working tree differs from the index.
    pub unstaged: Vec<String>,
    /// Non-ignored untracked paths included in the snapshot.
    pub untracked: Vec<String>,
    /// Paths that are both staged and unstaged (partially staged changes).
    pub partial: Vec<String>,
    /// All paths whose final on-disk state differs from `HEAD`.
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

/// Inspect the project at `root` without modifying it.
///
/// The project must be the root of a committed Git work tree. Unsafe paths,
/// links, conflicts, sensitive untracked files, and excluded tracked changes
/// are reported in [`SnapshotInfo::blocked`]; snapshot-wide limits return an
/// error instead of a partial inventory.
pub fn inspect(root: &Path) -> Result<SnapshotInfo> {
    Ok(scan::scan_snapshot(root)?.info)
}

/// Materialize the approved snapshot into a new, independent Git repository.
///
/// `dest` must not exist. The source is inspected again and must match
/// `expected` both before and after copying; any drift is rejected. The
/// destination keeps `expected.head` as its `HEAD` and overlays the final disk
/// changes from the source snapshot. Cleanup of `dest` remains the caller's
/// responsibility.
pub fn materialize(root: &Path, expected: &SnapshotInfo, dest: &Path) -> Result<()> {
    materialize::materialize_snapshot(root, expected, dest)
}

#[cfg(test)]
mod tests;
