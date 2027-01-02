//! Read-only comparison between the worktree final contents and the staged
//! index contents relative to `HEAD`.
//!
//! The comparison is advisory: it never guesses content equality from file
//! names, sizes or timestamps, and it never reports identical contents when
//! either side has blocked or excluded paths. When both sources changed the
//! same path, the staged blobs are hashed in one Git process and compared with
//! the bounded worktree digests.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::Result;

use super::git_ops;
use super::index;
use super::scan;
use super::SourceComparison;

/// Wall-clock limit for one comparison pass.
const COMPARE_TIMEOUT: Duration = Duration::from_secs(120);
/// Maximum characters kept in an unavailable-comparison reason.
const MAX_REASON_CHARS: usize = 400;

struct PendingBlob {
    path: String,
    oid: String,
    size: u64,
    sha256: String,
}

/// Compare the worktree and staged-area changes relative to `HEAD`.
#[allow(dead_code)]
pub(super) fn compare_sources(root: &Path) -> Result<SourceComparison> {
    let worktree = scan::scan_snapshot(root)?;
    let staged = index::scan_index(root)?;
    compare_scanned(root, &worktree, &staged)
}

/// Compare two already scanned sources without rescanning the project.
pub(super) fn compare_scanned(
    root: &Path,
    worktree: &scan::ScanResult,
    staged: &index::IndexScan,
) -> Result<SourceComparison> {
    // Blocked or excluded paths are missing from the readable manifests. Never
    // declare the two versions identical while any such path exists, because
    // the comparison did not cover the full project tree.
    let mut blockers: Vec<String> = Vec::new();
    for entry in worktree
        .info
        .blocked
        .iter()
        .chain(staged.info.blocked.iter())
    {
        if !blockers.contains(entry) {
            blockers.push(entry.clone());
        }
    }
    if !blockers.is_empty() {
        let mut reason = format!(
            "Some files are blocked or excluded from comparison: {}",
            blockers.join("; ")
        );
        if reason.chars().count() > MAX_REASON_CHARS {
            reason = reason.chars().take(MAX_REASON_CHARS).collect();
            reason.push_str("...");
        }
        return Ok(SourceComparison {
            unavailable: Some(reason),
            ..Default::default()
        });
    }

    let mut candidates: BTreeSet<String> = worktree.manifest.files.keys().cloned().collect();
    candidates.extend(staged.changes.keys().cloned());

    let mut worktree_only = Vec::new();
    let mut index_only = Vec::new();
    let mut different = Vec::new();
    let mut pending: Vec<PendingBlob> = Vec::new();
    for path in candidates {
        let worktree_state = worktree.manifest.files.get(&path);
        let staged_state = staged.changes.get(&path);
        let worktree_changed = worktree_state.is_some();
        let staged_changed = staged_state.is_some();
        if worktree_changed && !staged_changed {
            worktree_only.push(path);
            continue;
        }
        if !worktree_changed && staged_changed {
            index_only.push(path);
            continue;
        }
        // Both sources changed this path relative to HEAD; compare the final
        // contents rather than assuming they are the same version.
        let worktree_final = match worktree_state {
            Some(state) => state.as_ref(),
            None => None,
        };
        let staged_final = match staged_state {
            Some(state) => state.as_ref(),
            None => None,
        };
        match (worktree_final, staged_final) {
            (None, None) => {}
            (Some(_), None) | (None, Some(_)) => different.push(path),
            (Some(digest), Some(entry)) => {
                let staged_size = staged.sizes.get(&path).copied();
                match staged_size {
                    Some(size) if size == digest.size => pending.push(PendingBlob {
                        path,
                        oid: entry.oid.clone(),
                        size,
                        sha256: digest.sha256.clone(),
                    }),
                    _ => different.push(path),
                }
            }
        }
    }

    if !pending.is_empty() {
        let deadline = Instant::now() + COMPARE_TIMEOUT;
        let (project_root, _) = git_ops::discover_repository(root, deadline)?;
        let filter_config = git_ops::filter_overrides(&project_root, deadline)?;
        let oids: Vec<String> = pending
            .iter()
            .map(|item| item.oid.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let results = git_ops::hash_blobs_batch(&project_root, &oids, &filter_config, deadline)?;
        let hashes: BTreeMap<String, Option<(u64, String)>> =
            oids.into_iter().zip(results).collect();
        for item in pending {
            let same = matches!(
                hashes.get(&item.oid),
                Some(Some((size, sha256))) if *size == item.size && sha256 == &item.sha256
            );
            if !same {
                different.push(item.path);
            }
        }
    }

    worktree_only.sort();
    index_only.sort();
    different.sort();
    let identical = worktree_only.is_empty() && index_only.is_empty() && different.is_empty();
    Ok(SourceComparison {
        worktree_only,
        index_only,
        different,
        identical,
        unavailable: None,
    })
}
