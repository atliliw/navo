//! Read-only staged-area (Git index) snapshot inventory.
//!
//! The index is read with `git ls-files` commands that never refresh or write
//! it. The final staged tree is derived from the `HEAD` tree overlaid with the
//! exact index entries; intent-to-add placeholders, conflicts, hidden flags and
//! unsupported entries are reported as blockers instead of being guessed.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};

use super::git_ops;
use super::scan::{
    reject_case_collisions, reject_file_directory_conflicts, validate_git_path,
    MAX_SINGLE_FILE_BYTES, MAX_SNAPSHOT_BYTES, MAX_SNAPSHOT_FILES,
};
use super::{SnapshotInfo, TreeChange, TreeEntryRef};
use crate::delivery::Suite;
use crate::workspace::patch::{exclusion_for, is_protected_test_path, ExclusionReason};

/// Wall-clock limit for one staged-area inspection pass.
const INSPECT_TIMEOUT: Duration = Duration::from_secs(120);
/// Maximum bytes read for one staged text file used in preview suggestions.
const MAX_INDEX_TEXT_BYTES: usize = 4 * 1024 * 1024;
/// Git index flag bit marking an intent-to-add placeholder entry.
const CE_INTENT_TO_ADD: u64 = 1 << 29;

/// One supported staged regular-file entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct IndexEntry {
    pub mode: String,
    pub oid: String,
}

/// Complete staged-area scan result.
pub(super) struct IndexScan {
    pub info: SnapshotInfo,
    /// Staged path changes relative to `HEAD`; `None` marks a deletion.
    pub changes: BTreeMap<String, Option<IndexEntry>>,
    /// Final staged tree entries (HEAD tree overlaid with index entries).
    pub entries: BTreeMap<String, IndexEntry>,
    /// Blob size for every final staged tree entry.
    pub sizes: BTreeMap<String, u64>,
    /// Baseline HEAD tree entries with sizes for supported regular files.
    pub head_entries: BTreeMap<String, (TreeEntryRef, u64)>,
}

impl IndexScan {
    /// Convert staged changes into the bounded report representation.
    pub(super) fn changes_as_list(&self) -> Vec<TreeChange> {
        self.changes
            .iter()
            .map(|(path, state)| TreeChange {
                path: path.clone(),
                entry: state.as_ref().map(|entry| TreeEntryRef {
                    mode: entry.mode.clone(),
                    oid: entry.oid.clone(),
                }),
            })
            .collect()
    }
}

struct HeadBlob {
    mode: String,
    oid: String,
    size: u64,
}

struct IndexRecord {
    mode: String,
    oid: String,
    stage: u32,
    path_bytes: Vec<u8>,
}

#[derive(PartialEq, Eq)]
struct RawIndexState {
    head: String,
    stage_bytes: Vec<u8>,
    /// Paths with the intent-to-add flag only; stat cache data from
    /// `--debug` is intentionally excluded so a stat-only refresh does not
    /// look like a semantic index change.
    intent_paths: BTreeSet<Vec<u8>>,
    hidden: Vec<(u8, String)>,
    sparse: bool,
}

/// Inspect the staged area of the project at `root`.
pub(super) fn scan_index(root: &Path) -> Result<IndexScan> {
    let deadline = Instant::now() + INSPECT_TIMEOUT;
    let (project_root, head) = git_ops::discover_repository(root, deadline)?;
    let filter_config = git_ops::filter_overrides(&project_root, deadline)?;
    ensure_index_unlocked(&project_root, deadline)?;

    let raw = read_raw_state(&project_root, &filter_config, deadline)?;
    if raw.head != head {
        bail!("The repository HEAD changed while inspecting staged changes; preview again");
    }
    let missing_objects = missing_head_objects(&project_root, &head, &filter_config, deadline)?;
    let scanned = build_scan(
        &project_root,
        &raw,
        &filter_config,
        &missing_objects,
        deadline,
    )?;

    // Re-read the HEAD and the semantic index manifest to reject a mixed
    // snapshot when another process staged, unstaged or switched branches
    // during this inspection. Stat-only index refreshes do not change this
    // manifest and are therefore ignored.
    ensure_index_unlocked(&project_root, deadline)?;
    let after = read_raw_state(&project_root, &filter_config, deadline)?;
    if after != raw {
        bail!("The Git index or HEAD changed while inspecting staged changes; preview again");
    }
    Ok(scanned)
}

/// Refuse to read while another Git process holds the index lock.
fn ensure_index_unlocked(project_root: &Path, deadline: Instant) -> Result<()> {
    if git_ops::index_lock_exists(project_root, deadline)? {
        bail!("The Git index is locked by another Git process; wait for it to finish and preview again");
    }
    Ok(())
}

fn read_raw_state(
    project_root: &Path,
    filter_config: &[std::ffi::OsString],
    deadline: Instant,
) -> Result<RawIndexState> {
    let head_output = git_ops::run_git_text(
        project_root,
        &["rev-parse", "--verify", "HEAD^{commit}"],
        None,
        deadline,
        "git rev-parse HEAD",
    )?;
    if !head_output.success {
        bail!("The repository HEAD changed while inspecting staged changes; preview again");
    }
    let head = git_ops::trimmed_stdout(&head_output).to_ascii_lowercase();
    git_ops::validate_commit_id(&head)?;
    let stage_bytes = git_ops::ls_files_stage(project_root, filter_config, deadline)?;
    let debug_bytes = git_ops::ls_files_debug(project_root, filter_config, deadline)?;
    let intent_paths = parse_intent_paths(&debug_bytes)?;
    let hidden = git_ops::hidden_index_entries(project_root, filter_config, deadline)?;
    let sparse = git_ops::sparse_checkout_enabled(project_root, deadline)?;
    Ok(RawIndexState {
        head,
        stage_bytes,
        intent_paths,
        hidden,
        sparse,
    })
}

/// Return the set of paths whose blob is a complete empty-blob placeholder for
/// an intent-to-add entry. We detect the intent flag rather than the empty blob
/// id so real empty files stay valid.
fn parse_intent_paths(bytes: &[u8]) -> Result<BTreeSet<Vec<u8>>> {
    let mut result = BTreeSet::new();
    let mut position = 0usize;
    while position < bytes.len() {
        let Some(nul) = bytes[position..].iter().position(|byte| *byte == 0) else {
            bail!("Unexpected git ls-files --debug output");
        };
        let path = bytes[position..position + nul].to_vec();
        position += nul + 1;
        let mut flags = 0u64;
        for line_index in 0..5 {
            let Some(newline) = bytes[position..].iter().position(|byte| *byte == b'\n') else {
                bail!("Unexpected git ls-files --debug output");
            };
            let line = &bytes[position..position + newline];
            position += newline + 1;
            if line_index == 4 {
                let text = std::str::from_utf8(line)
                    .context("Non-UTF-8 flags in git ls-files --debug output")?;
                let marker = "flags:";
                let start = text.find(marker).ok_or_else(|| {
                    anyhow::anyhow!("Missing flags in git ls-files --debug output")
                })? + marker.len();
                let hex = text[start..].trim();
                flags = u64::from_str_radix(hex, 16).with_context(|| {
                    format!("Invalid index flags in git ls-files output: {hex}")
                })?;
            }
        }
        if flags & CE_INTENT_TO_ADD != 0 {
            result.insert(path);
        }
    }
    Ok(result)
}

fn parse_stage_records(bytes: &[u8]) -> Result<Vec<IndexRecord>> {
    let mut records = Vec::new();
    for entry in bytes.split(|byte| *byte == 0) {
        if entry.is_empty() {
            continue;
        }
        let Some(tab) = entry.iter().position(|byte| *byte == b'\t') else {
            bail!("Unexpected git ls-files --stage entry");
        };
        let meta = std::str::from_utf8(&entry[..tab])
            .context("Non-UTF-8 metadata in git ls-files --stage entry")?;
        let mut fields = meta.split_whitespace();
        let mode = fields
            .next()
            .ok_or_else(|| anyhow::anyhow!("Missing mode in git ls-files entry"))?
            .to_owned();
        let oid = fields
            .next()
            .ok_or_else(|| anyhow::anyhow!("Missing object id in git ls-files entry"))?
            .to_ascii_lowercase();
        let stage_text = fields
            .next()
            .ok_or_else(|| anyhow::anyhow!("Missing stage in git ls-files entry"))?;
        if fields.next().is_some() {
            bail!("Unexpected git ls-files --stage entry");
        }
        let valid_oid = (oid.len() == 40 || oid.len() == 64)
            && oid.bytes().all(|byte| byte.is_ascii_hexdigit());
        if !valid_oid {
            bail!("Unsupported Git object identifier in index");
        }
        let stage = stage_text.parse::<u32>().with_context(|| {
            format!("Invalid stage number in git ls-files output: {stage_text}")
        })?;
        records.push(IndexRecord {
            mode,
            oid,
            stage,
            path_bytes: entry[tab + 1..].to_vec(),
        });
    }
    Ok(records)
}

/// Find `HEAD` blobs that are missing or unreadable before building a tree.
fn missing_head_objects(
    project_root: &Path,
    head: &str,
    filter_config: &[std::ffi::OsString],
    deadline: Instant,
) -> Result<BTreeSet<String>> {
    let raw_tree = git_ops::list_head_tree_with(project_root, head, filter_config, deadline)?;
    let mut missing = BTreeSet::new();
    for entry in raw_tree {
        if entry.kind == "blob" && entry.size.is_none() && entry.mode != "120000" {
            missing.insert(entry.oid.to_ascii_lowercase());
        }
    }
    Ok(missing)
}

fn build_scan(
    project_root: &Path,
    raw: &RawIndexState,
    filter_config: &[std::ffi::OsString],
    missing_head: &BTreeSet<String>,
    deadline: Instant,
) -> Result<IndexScan> {
    let mut blocked: BTreeSet<String> = BTreeSet::new();
    if raw.sparse {
        blocked.insert("Sparse checkout is not supported for local snapshot checks".to_owned());
    }
    for (tag, path) in &raw.hidden {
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

    let stage_records = parse_stage_records(&raw.stage_bytes)?;
    let mut index_entries: BTreeMap<String, IndexEntry> = BTreeMap::new();
    for record in stage_records {
        let raw_path = match std::str::from_utf8(&record.path_bytes) {
            Ok(path) => path,
            Err(_) => {
                blocked.insert(
                    "Staged area contains a non-UTF-8 path that cannot be inspected safely"
                        .to_owned(),
                );
                continue;
            }
        };
        if record.stage != 0 {
            blocked.insert(format!(
                "Unresolved merge conflict: {}",
                display_raw_path(raw_path)
            ));
            continue;
        }
        let path = match validate_git_path(raw_path) {
            Ok(path) => path,
            Err(reason) => {
                blocked.insert(format!(
                    "Unsafe path in staged area ({reason}): {}",
                    display_raw_path(raw_path)
                ));
                continue;
            }
        };
        if raw.intent_paths.contains(&record.path_bytes) {
            blocked.insert(format!(
                "Index contains an intent-to-add placeholder that is not a real staged file: {path}"
            ));
            continue;
        }
        match record.mode.as_str() {
            "100644" | "100755" => {}
            "120000" => {
                blocked.insert(format!("Staged symbolic link is not supported: {path}"));
                continue;
            }
            "160000" => {
                blocked.insert(format!("Staged submodule is not supported: {path}"));
                continue;
            }
            _ => {
                blocked.insert(format!("Unsupported staged file type or mode: {path}"));
                continue;
            }
        }
        if index_entries.contains_key(&path) {
            blocked.insert(format!("Duplicate staged path: {path}"));
            continue;
        }
        index_entries.insert(
            path,
            IndexEntry {
                mode: record.mode,
                oid: record.oid,
            },
        );
    }

    let raw_tree = git_ops::list_head_tree_with(project_root, &raw.head, filter_config, deadline)?;
    let mut head_entries: BTreeMap<String, HeadBlob> = BTreeMap::new();
    let mut head_bytes = 0u64;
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
            continue;
        }
        if entry.mode == "120000" {
            blocked.insert(format!("Tracked symbolic link is not supported: {path}"));
            continue;
        }
        if entry.kind != "blob" || (entry.mode != "100644" && entry.mode != "100755") {
            blocked.insert(format!("Unsupported tracked file type or mode: {path}"));
            continue;
        }
        if missing_head.contains(&entry.oid.to_ascii_lowercase()) {
            blocked.insert(format!("Missing Git object for {path}"));
            continue;
        }
        let size = match entry.size {
            Some(size) => size,
            None => {
                blocked.insert(format!("Cannot determine tracked file size: {path}"));
                continue;
            }
        };
        if head_entries.contains_key(&path) {
            blocked.insert(format!("Duplicate tracked path in HEAD: {path}"));
            continue;
        }
        head_entries.insert(
            path,
            HeadBlob {
                mode: entry.mode,
                oid: entry.oid.to_ascii_lowercase(),
                size,
            },
        );
        head_bytes = head_bytes
            .checked_add(size)
            .ok_or_else(|| anyhow::anyhow!("Snapshot baseline size overflow"))?;
        if head_entries.len() > MAX_SNAPSHOT_FILES {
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

    // Determine staged path changes relative to HEAD.
    let mut union: BTreeSet<String> = head_entries.keys().cloned().collect();
    union.extend(index_entries.keys().cloned());
    let mut changes: BTreeMap<String, Option<IndexEntry>> = BTreeMap::new();
    for path in union {
        let head = head_entries.get(&path);
        let staged = index_entries.get(&path);
        let differs = match (head, staged) {
            (Some(head), Some(staged)) => head.mode != staged.mode || head.oid != staged.oid,
            (Some(_), None) => true,
            (None, Some(_)) => true,
            (None, None) => false,
        };
        if !differs {
            continue;
        }
        if let Some((reason, _)) = exclusion_for(&path) {
            let message = match reason {
                ExclusionReason::Credential => {
                    format!("Sensitive changed file is excluded: {path}")
                }
                ExclusionReason::GeneratedDependency => {
                    format!("Changed generated dependency or output is excluded: {path}")
                }
                ExclusionReason::NavoArtifact => {
                    format!("Changed Navo artifact is excluded: {path}")
                }
            };
            blocked.insert(message);
            continue;
        }
        match staged {
            Some(entry) => {
                changes.insert(path, Some(entry.clone()));
            }
            None => {
                changes.insert(path, None);
            }
        }
    }

    // Resolve blob sizes for staged additions and modifications in one Git
    // process and reject missing or oversized objects conservatively.
    let mut oids: BTreeSet<String> = BTreeSet::new();
    for state in changes.values().flatten() {
        oids.insert(state.oid.clone());
    }
    let oid_list: Vec<String> = oids.into_iter().collect();
    let sizes_by_oid: BTreeMap<String, u64> = if oid_list.is_empty() {
        BTreeMap::new()
    } else {
        let results = git_ops::blob_sizes(project_root, &oid_list, filter_config, deadline)?;
        oid_list
            .into_iter()
            .zip(results)
            .filter_map(|(oid, size)| size.map(|size| (oid, size)))
            .collect()
    };
    let mut looked_up: BTreeMap<String, u64> = BTreeMap::new();
    let mut invalid_paths: Vec<String> = Vec::new();
    for (path, state) in &changes {
        let Some(entry) = state else {
            continue;
        };
        match sizes_by_oid.get(&entry.oid).copied() {
            None => {
                blocked.insert(format!("Missing Git object for {path}"));
                invalid_paths.push(path.clone());
            }
            Some(size) if size > MAX_SINGLE_FILE_BYTES => {
                blocked.insert(format!(
                    "Cannot snapshot {path}: file exceeds the {MAX_SINGLE_FILE_BYTES} byte single-file limit"
                ));
                invalid_paths.push(path.clone());
            }
            Some(size) => {
                looked_up.insert(path.clone(), size);
            }
        }
    }
    for path in invalid_paths {
        changes.remove(&path);
    }

    // Build the final staged tree from HEAD overlaid with valid staged changes.
    let mut entries: BTreeMap<String, IndexEntry> = head_entries
        .iter()
        .map(|(path, head)| {
            (
                path.clone(),
                IndexEntry {
                    mode: head.mode.clone(),
                    oid: head.oid.clone(),
                },
            )
        })
        .collect();
    let mut sizes: BTreeMap<String, u64> = head_entries
        .iter()
        .map(|(path, head)| (path.clone(), head.size))
        .collect();
    for (path, state) in &changes {
        match state {
            None => {
                entries.remove(path);
                sizes.remove(path);
            }
            Some(entry) => {
                entries.insert(path.clone(), entry.clone());
                if let Some(size) = looked_up.get(path) {
                    sizes.insert(path.clone(), *size);
                }
            }
        }
    }

    if entries.len() > MAX_SNAPSHOT_FILES {
        bail!(
            "Snapshot would contain more than {} files",
            MAX_SNAPSHOT_FILES
        );
    }
    let mut estimated_bytes = 0u64;
    for size in sizes.values() {
        estimated_bytes = estimated_bytes
            .checked_add(*size)
            .ok_or_else(|| anyhow::anyhow!("Snapshot size overflow"))?;
        if estimated_bytes > MAX_SNAPSHOT_BYTES {
            bail!("Snapshot exceeds the {} byte limit", MAX_SNAPSHOT_BYTES);
        }
    }
    reject_case_collisions(entries.keys(), &mut blocked);
    reject_file_directory_conflicts(&sizes, &mut blocked);

    let tests: Vec<String> = entries
        .keys()
        .filter(|path| is_protected_test_path(path.as_str(), Suite::Node))
        .cloned()
        .collect();
    let modules: Vec<String> = entries
        .keys()
        .filter(|path| path.as_str().to_ascii_lowercase().ends_with(".cjs"))
        .cloned()
        .collect();
    let changed: Vec<String> = changes.keys().cloned().collect();
    let fingerprint = compute_tree_digest(&entries);

    let head_tree_entries: BTreeMap<String, (TreeEntryRef, u64)> = head_entries
        .iter()
        .map(|(path, head)| {
            (
                path.clone(),
                (
                    TreeEntryRef {
                        mode: head.mode.clone(),
                        oid: head.oid.clone(),
                    },
                    head.size,
                ),
            )
        })
        .collect();
    Ok(IndexScan {
        info: SnapshotInfo {
            head: raw.head.clone(),
            fingerprint,
            staged: changed.clone(),
            unstaged: Vec::new(),
            untracked: Vec::new(),
            partial: Vec::new(),
            changed,
            tests,
            modules,
            blocked: blocked.into_iter().collect(),
            estimated_bytes,
        },
        changes,
        entries,
        sizes,
        head_entries: head_tree_entries,
    })
}

/// Canonical digest of a complete staged file tree.
///
/// Uses the same canonical form as commit tree inspection in [`super::commit_match`].
pub(super) fn compute_tree_digest(entries: &BTreeMap<String, IndexEntry>) -> String {
    digest_tree_entries(
        entries
            .iter()
            .map(|(path, entry)| (path.clone(), entry.mode.clone(), entry.oid.clone())),
    )
}

/// Canonical digest over `(path, mode, oid)` triplets sorted by path bytes.
pub(super) fn digest_tree_entries<I>(entries: I) -> String
where
    I: IntoIterator<Item = (String, String, String)>,
{
    let mut list: Vec<(String, String, String)> = entries.into_iter().collect();
    list.sort_by(|left, right| left.0.as_bytes().cmp(right.0.as_bytes()));
    let mut hasher = Sha256::new();
    hash_field(&mut hasher, b"navo-local-tree-v1");
    hasher.update((list.len() as u64).to_le_bytes());
    for (path, mode, oid) in list {
        hash_field(&mut hasher, path.as_bytes());
        hash_field(&mut hasher, mode.as_bytes());
        hash_field(&mut hasher, oid.to_ascii_lowercase().as_bytes());
    }
    format!("{:x}", hasher.finalize())
}

/// Digest of the verified staged content that ignores the worktree state.
pub(super) fn content_identity(info: &SnapshotInfo) -> String {
    let mut hasher = Sha256::new();
    hash_field(&mut hasher, b"navo-local-index-content-v1");
    hash_field(&mut hasher, info.head.as_bytes());
    hash_field(&mut hasher, info.fingerprint.as_bytes());
    hasher.update((info.blocked.len() as u64).to_le_bytes());
    for entry in &info.blocked {
        hash_field(&mut hasher, entry.as_bytes());
    }
    format!("{:x}", hasher.finalize())
}

fn hash_field(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

fn display_raw_path(raw: &str) -> String {
    let mut text: String = raw.chars().take(200).collect();
    if raw.chars().count() > 200 {
        text.push_str("...");
    }
    text.replace('\0', "\\0").replace(['\r', '\n'], " ")
}

/// Read the staged text of one file from the index without touching the disk.
pub(super) fn read_index_text(root: &Path, path: &str) -> Result<String> {
    let normalized = validate_git_path(path).map_err(|reason| anyhow::anyhow!("{reason}"))?;
    if normalized != path {
        bail!("Unsafe path in staged read request");
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    let (project_root, _) = git_ops::discover_repository(root, deadline)?;
    let filter_config = git_ops::filter_overrides(&project_root, deadline)?;
    let stage_bytes = git_ops::ls_files_stage(&project_root, &filter_config, deadline)?;
    let records = parse_stage_records(&stage_bytes)?;
    let mut target: Option<IndexRecord> = None;
    for record in records {
        if record.stage != 0 {
            continue;
        }
        let Ok(raw_path) = std::str::from_utf8(&record.path_bytes) else {
            continue;
        };
        if validate_git_path(raw_path).ok().as_deref() == Some(path) {
            target = Some(record);
            break;
        }
    }
    let record = target.ok_or_else(|| anyhow::anyhow!("File is not present in the staged area"))?;
    if record.mode != "100644" && record.mode != "100755" {
        bail!("Staged file is not a regular file");
    }
    let bytes = git_ops::read_blob_with(
        &project_root,
        &record.oid,
        MAX_INDEX_TEXT_BYTES,
        &filter_config,
        deadline,
    )?;
    if bytes.len() > MAX_INDEX_TEXT_BYTES {
        bail!("Staged file exceeds the preview text limit");
    }
    String::from_utf8(bytes).context("Staged file is not UTF-8 text")
}
