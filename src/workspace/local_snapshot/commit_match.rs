//! Manual, read-only comparison of the latest local commit with a saved
//! staged-area verification.
//!
//! The comparison only reads local Git metadata through the safe snapshot Git
//! helpers: replace refs are ignored, lazy fetches are disabled and no hook,
//! filter, checkout or object write runs. The result never changes the original
//! verification outcome.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::Result;

use super::git_ops;
use super::index::digest_tree_entries;
use super::{CommitMatch, TreeChange};

const MATCH_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_CHANGED_PATHS: usize = 500;

/// Compare the latest local `HEAD` with the verified staged tree.
pub(super) fn match_head(
    root: &Path,
    base: &str,
    verified_tree: &str,
    changes: Option<&[TreeChange]>,
) -> Result<CommitMatch> {
    let deadline = Instant::now() + MATCH_TIMEOUT;
    let (project_root, head) = git_ops::discover_repository(root, deadline)?;
    let head_lower = head.to_ascii_lowercase();
    let base_lower = base.to_ascii_lowercase();
    if !is_oid(&head_lower) || !is_oid(&base_lower) || !is_oid(verified_tree) {
        return Ok(unsupported(&head_lower, &base_lower));
    }

    if head_lower == base_lower {
        let tree_matches = read_tree_entries(&project_root, &head_lower, deadline)
            .ok()
            .flatten()
            .is_some_and(|entries| {
                digest_tree_entries(entries).eq_ignore_ascii_case(verified_tree)
            });
        return Ok(CommitMatch {
            status: "unchanged_head".into(),
            commit: head_lower,
            base: base_lower,
            tree_matches,
            parent_matches: false,
            changed_paths: Vec::new(),
        });
    }

    // The original baseline must still exist locally; rewritten or unfetched
    // history cannot be checked directly.
    if !commit_exists(&project_root, &base_lower, deadline)? {
        return Ok(unsupported(&head_lower, &base_lower));
    }
    let Some(parents) = git_ops::commit_parents(&project_root, &head_lower, deadline)? else {
        return Ok(unsupported(&head_lower, &base_lower));
    };
    if parents.len() != 1 {
        // Merge commits, root commits and missing history cannot be matched.
        return Ok(unsupported(&head_lower, &base_lower));
    }
    let parent_matches = parents[0].eq_ignore_ascii_case(&base_lower);

    let Some(commit_entries) = read_tree_entries(&project_root, &head_lower, deadline)? else {
        return Ok(unsupported(&head_lower, &base_lower));
    };
    let commit_digest = digest_tree_entries(commit_entries.clone());
    let tree_matches = commit_digest.eq_ignore_ascii_case(verified_tree);
    let status = if tree_matches && parent_matches {
        "matched"
    } else if tree_matches {
        "base_changed"
    } else {
        "tree_changed"
    };

    let mut changed_paths = Vec::new();
    if !tree_matches {
        if let Some(changes) = changes {
            if let Some(base_entries) = read_tree_entries(&project_root, &base_lower, deadline)? {
                changed_paths = diff_paths(&base_entries, changes, &commit_entries);
            }
        }
    }
    Ok(CommitMatch {
        status: status.into(),
        commit: head_lower,
        base: base_lower,
        tree_matches,
        parent_matches,
        changed_paths,
    })
}

fn unsupported(commit: &str, base: &str) -> CommitMatch {
    CommitMatch {
        status: "unsupported".into(),
        commit: commit.to_owned(),
        base: base.to_owned(),
        tree_matches: false,
        parent_matches: false,
        changed_paths: Vec::new(),
    }
}

fn is_oid(value: &str) -> bool {
    (value.len() == 40 || value.len() == 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Verify that the baseline commit object exists in the local repository.
fn commit_exists(root: &Path, commit: &str, deadline: Instant) -> Result<bool> {
    let reference = format!("{commit}^{{commit}}");
    let no_replace = [OsString::from("--no-replace-objects")];
    let output = git_ops::run_git(
        root,
        &no_replace,
        &[
            OsString::from("rev-parse"),
            OsString::from("--verify"),
            OsString::from(&reference),
        ],
        None,
        1024,
        deadline,
        "git rev-parse",
    )?;
    Ok(output.success)
}

/// Read all non-tree entries of a commit as `(path, mode, oid)`.
///
/// Returns `Ok(None)` when the revision cannot be read or contains a path
/// that cannot be represented safely.
fn read_tree_entries(
    root: &Path,
    commit: &str,
    deadline: Instant,
) -> Result<Option<Vec<(String, String, String)>>> {
    let no_replace = [OsString::from("--no-replace-objects")];
    let entries = match git_ops::list_head_tree_with(root, commit, &no_replace, deadline) {
        Ok(entries) => entries,
        Err(_) => return Ok(None),
    };
    let mut result = Vec::new();
    for entry in entries {
        if entry.kind == "tree" {
            continue;
        }
        result.push((entry.path, entry.mode, entry.oid.to_ascii_lowercase()));
    }
    Ok(Some(result))
}

/// Locate paths whose content differs between the verified tree (baseline
/// overlaid with the recorded staged changes) and the commit tree.
fn diff_paths(
    base: &[(String, String, String)],
    changes: &[TreeChange],
    commit: &[(String, String, String)],
) -> Vec<String> {
    let mut verified: BTreeMap<String, (String, String)> = base
        .iter()
        .map(|(path, mode, oid)| (path.clone(), (mode.clone(), oid.to_ascii_lowercase())))
        .collect();
    for change in changes {
        match &change.entry {
            Some(entry) => {
                verified.insert(
                    change.path.clone(),
                    (entry.mode.clone(), entry.oid.to_ascii_lowercase()),
                );
            }
            None => {
                verified.remove(&change.path);
            }
        }
    }
    let commit_map: BTreeMap<String, (String, String)> = commit
        .iter()
        .map(|(path, mode, oid)| (path.clone(), (mode.clone(), oid.to_ascii_lowercase())))
        .collect();
    let mut keys: BTreeSet<String> = verified.keys().cloned().collect();
    keys.extend(commit_map.keys().cloned());
    let mut changed = Vec::new();
    for key in keys {
        if verified.get(&key) != commit_map.get(&key) {
            changed.push(key);
            if changed.len() >= MAX_CHANGED_PATHS {
                break;
            }
        }
    }
    changed
}
