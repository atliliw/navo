//! Project-scope change application for parallel coding (P1-07).
//!
//! Workers return one JSON object with `edits` against files they selected to
//! read and `creates` for new safe source/test files. Existing edits reuse the
//! strict `delivery::api_patch` flow. New files are only accepted for safe
//! source/test paths: normalized relative paths, no links or junctions in
//! their parents, no Windows reserved names or alternate data streams, no
//! hidden metadata, dependency, automation or credential targets, no
//! collisions or prefix collisions, no existing file in the worker tree or
//! candidate workspace, and no Git-ignored path on the candidate. The whole
//! batch is validated before any write and partial writes are cleaned up.
//! Project working sets have no aggregate file-count or byte cap; response
//! size and per-file size, UTF-8, credential and path protections remain.
//!
//! Final merged results are applied once to the candidate. New files are
//! designated by an empty SHA-256 digest and empty base content; changed
//! existing files are replaced atomically directly so large merged working
//! sets do not pass through the model response size limit.

mod policy;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::ops::Bound;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::delivery::api_patch::{self, ApprovedFile};
use crate::delivery::context::contains_credentials_in_file;
use crate::workspace::{is_link_metadata, sha256_hex};

pub(super) use policy::is_safe_source_path;
use policy::{clip, path_key, paths_conflict, validate_new_path};

/// Maximum accepted model answer size in bytes.
const MAX_ANSWER_BYTES: usize = 1024 * 1024;
/// Maximum number of edits accepted in one worker response.
const MAX_EDITS: usize = 200;
/// Maximum accepted plain summary length in bytes.
const MAX_SUMMARY_BYTES: usize = 16 * 1024;
/// Maximum accepted `before` context size in bytes.
const MAX_BEFORE_BYTES: usize = 256 * 1024;
/// Maximum size of one existing or newly created text file.
const MAX_FILE_BYTES: usize = 1024 * 1024;

#[derive(Debug, Deserialize)]
struct WorkerAnswer {
    summary: String,
    #[serde(default)]
    edits: Vec<Edit>,
    #[serde(default)]
    creates: Vec<Create>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct Edit {
    path: String,
    before: String,
    after: String,
}

#[derive(Debug, Clone, Deserialize)]
struct Create {
    path: String,
    content: String,
}

/// A validated new file ready to write into a tree.
struct PreparedCreate {
    path: String,
    content: String,
}

/// New file paths and directories created during a batch, for cleanup.
#[derive(Default)]
struct CreatedPaths {
    files: Vec<PathBuf>,
    dirs: Vec<PathBuf>,
}

/// An atomically replaced existing file whose original bytes allow rollback.
struct ReplacedFile {
    path: String,
    target: PathBuf,
    original: Vec<u8>,
    permissions: fs::Permissions,
}

/// Apply one worker response to the isolated worker worktree.
///
/// Existing file edits use `api_patch::apply`. New files are validated against
/// both `root` (worker tree) and `candidate` (candidate workspace), then
/// created without overwriting. Returns only changed existing paths and new
/// paths mapped to their final content. Any failure cleans up created files.
pub(super) fn apply_worker(
    root: &Path,
    candidate: &Path,
    selected: &[ApprovedFile],
    answer: &str,
) -> Result<HashMap<String, String>> {
    let root_canonical = fs::canonicalize(root)
        .with_context(|| format!("Worker worktree is unavailable: {}", root.display()))?;
    if !root_canonical.is_dir() {
        bail!("Worker worktree is not a directory");
    }
    let candidate_canonical = fs::canonicalize(candidate).with_context(|| {
        format!(
            "Candidate workspace is unavailable: {}",
            candidate.display()
        )
    })?;
    if !candidate_canonical.is_dir() {
        bail!("Candidate workspace is not a directory");
    }

    let selected_paths = validate_selected_paths(selected)?;
    let mut parsed = parse_worker_answer(answer)?;
    // Align worker-provided contexts and replacements with the selected file's
    // pure line-ending style before validation and api_patch application.
    normalize_worker_edits(selected, &mut parsed.edits);

    // Validate every new file before any write occurs.
    let mut prepared_creates = Vec::with_capacity(parsed.creates.len());
    for create in &parsed.creates {
        prepared_creates.push(prepare_new_file(&create.path, &create.content)?);
    }
    validate_new_path_set(candidate, Some(root), &selected_paths, &prepared_creates)?;

    // Validate every edit against the approved content in memory before writes.
    let working = if parsed.edits.is_empty() {
        None
    } else {
        Some(prepare_worker_edits(
            root,
            &root_canonical,
            selected,
            &selected_paths,
            &parsed.edits,
        )?)
    };

    // Write new files first, then apply existing edits through api_patch.
    let created = apply_creates(root, &prepared_creates)?;
    if !parsed.edits.is_empty() {
        let answer_json = serde_json::json!({
            "summary": parsed.summary.as_str(),
            "edits": parsed.edits,
        })
        .to_string();
        if let Err(err) = api_patch::apply(root, selected, &answer_json) {
            let cleanup = cleanup_created(&created);
            if cleanup.is_empty() {
                return Err(err.context("Worker edits could not be applied"));
            }
            bail!("{err:#}; cleanup failed for {}", cleanup.join(", "));
        }
    }

    let mut changes = HashMap::new();
    if let Some(working) = working {
        for file in selected {
            if let Some(final_content) = working.get(&file.path) {
                if final_content != &file.content {
                    changes.insert(file.path.clone(), final_content.clone());
                }
            }
        }
    }
    for create in &prepared_creates {
        changes.insert(create.path.clone(), create.content.clone());
    }
    Ok(changes)
}

/// Apply one automatic repair patch directly to the candidate workspace.
///
/// Repairs only edit existing merged files through the same strict structured
/// patch validation, path checks, credential filtering and atomic writes used
/// by worker patches. New files are rejected. Every file digest is re-checked
/// before writing, and a failed or no-op patch leaves the candidate unchanged.
/// Returns the plain summary and the sorted edited paths.
pub(super) fn apply_repair(
    candidate: &Path,
    files: &[ApprovedFile],
    answer: &str,
) -> Result<(String, Vec<String>)> {
    let candidate_canonical = fs::canonicalize(candidate).with_context(|| {
        format!(
            "Candidate workspace is unavailable: {}",
            candidate.display()
        )
    })?;
    if !candidate_canonical.is_dir() {
        bail!("Candidate workspace is not a directory");
    }
    let selected_paths = validate_selected_paths(files)?;
    let mut parsed = parse_worker_answer(answer)?;
    if !parsed.creates.is_empty() {
        bail!("Repair patch must only edit existing changed files");
    }
    if parsed.edits.is_empty() {
        bail!("Repair patch contains no edits");
    }
    normalize_worker_edits(files, &mut parsed.edits);
    let working = prepare_worker_edits(
        candidate,
        &candidate_canonical,
        files,
        &selected_paths,
        &parsed.edits,
    )?;
    let mut changed: Vec<String> = files
        .iter()
        .filter_map(|file| {
            working
                .get(&file.path)
                .filter(|content| content.as_str() != file.content.as_str())
                .map(|_| file.path.clone())
        })
        .collect();
    changed.sort();
    if changed.is_empty() {
        bail!("Repair patch did not change any file");
    }
    let answer_json = serde_json::json!({
        "summary": parsed.summary.as_str(),
        "edits": parsed.edits,
    })
    .to_string();
    let summary = api_patch::apply(candidate, files, &answer_json)
        .context("Repair patch could not be applied")?;
    Ok((summary, changed))
}

/// Apply final merged contents to the candidate workspace.
///
/// `bases` and `contents` are parallel lists. Existing entries carry a digest
/// and content; new entries are designated by an empty digest and empty
/// content and are created with their final content from `contents`.
pub(super) fn apply_final(
    candidate: &Path,
    bases: &[ApprovedFile],
    contents: &[String],
) -> Result<()> {
    if bases.len() != contents.len() {
        bail!("Approved file list and merged results do not match");
    }
    let candidate_canonical =
        fs::canonicalize(candidate).context("Candidate workspace is unavailable")?;
    if !candidate_canonical.is_dir() {
        bail!("Candidate workspace is not a directory");
    }

    let mut existing_bases: Vec<ApprovedFile> = Vec::new();
    let mut existing_finals: Vec<String> = Vec::new();
    let mut new_creates: Vec<PreparedCreate> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for (base, final_content) in bases.iter().zip(contents.iter()) {
        let normalized = api_patch::validate_path(&base.path)
            .map_err(|err| anyhow!("Invalid approved file path '{}': {err:#}", clip(&base.path)))?;
        if normalized != base.path {
            bail!("Approved file path is not normalized: {}", clip(&base.path));
        }
        if !is_safe_source_path(&normalized) {
            bail!(
                "Changed file is not a safe source or test file: {}",
                clip(&normalized)
            );
        }
        if !seen.insert(path_key(&normalized)) {
            bail!("Duplicate approved or new file path: {}", clip(&normalized));
        }
        if base.sha256.is_empty() {
            if !base.content.is_empty() {
                bail!(
                    "New file '{}' must have empty base content",
                    clip(&normalized)
                );
            }
            let prepared = prepare_new_file(&normalized, final_content)?;
            new_creates.push(prepared);
            continue;
        }

        validate_sha256(&normalized, &base.sha256)?;
        if base.content.len() > MAX_FILE_BYTES {
            bail!("Approved file {} exceeds the size limit", clip(&normalized));
        }
        if base.content.as_bytes().contains(&0) {
            bail!("Approved file {} is not UTF-8 text", clip(&normalized));
        }
        validate_content(&normalized, final_content)?;
        existing_bases.push(ApprovedFile {
            path: normalized,
            sha256: base.sha256.clone(),
            content: base.content.clone(),
        });
        existing_finals.push(final_content.clone());
    }

    let existing_paths: Vec<String> = existing_bases.iter().map(|b| b.path.clone()).collect();
    validate_new_path_set(candidate, None, &existing_paths, &new_creates)?;

    // Verify every existing approved file still matches the candidate before
    // touching the workspace. Project working sets may exceed manual approval
    // aggregate limits, so per-file approval is used here.
    if !existing_bases.is_empty() {
        let current = api_patch::approve_project(candidate, &existing_paths).map_err(|err| {
            anyhow!("Cannot validate approved files in candidate workspace: {err:#}")
        })?;
        if current.len() != existing_bases.len() {
            bail!("Approved files are unavailable in candidate workspace");
        }
        for (base, actual) in existing_bases.iter().zip(current.iter()) {
            if actual.path != base.path
                || !actual.sha256.eq_ignore_ascii_case(&base.sha256)
                || actual.content != base.content
            {
                bail!(
                    "Approved file '{}' changed or does not match the candidate workspace content or digest",
                    clip(&base.path)
                );
            }
        }
    }

    let changed_indices: Vec<usize> = existing_bases
        .iter()
        .zip(existing_finals.iter())
        .enumerate()
        .filter(|(_, (base, final_content))| final_content.as_str() != base.content.as_str())
        .map(|(index, _)| index)
        .collect();

    // Write new files first and track them for rollback.
    let created = apply_creates(candidate, &new_creates)?;

    // Replace every changed existing file atomically with its final content,
    // keeping the original bytes for rollback. This avoids routing large merged
    // contents through the model patch response size limit.
    let mut replaced: Vec<ReplacedFile> = Vec::new();
    for index in changed_indices {
        let base = &existing_bases[index];
        let final_content = &existing_finals[index];
        match replace_base_file(candidate, &candidate_canonical, base, final_content) {
            Ok(entry) => replaced.push(entry),
            Err(err) => {
                let cleanup = cleanup_all(&created, &replaced);
                if cleanup.is_empty() {
                    return Err(err);
                }
                bail!("{err:#}; cleanup failed for {}", cleanup.join(", "));
            }
        }
    }
    Ok(())
}

/// Validate selected approved paths, safe source extension and duplicates.
fn validate_selected_paths(selected: &[ApprovedFile]) -> Result<Vec<String>> {
    let mut seen = HashSet::with_capacity(selected.len());
    let mut paths = Vec::with_capacity(selected.len());
    for file in selected {
        let normalized = api_patch::validate_path(&file.path)
            .map_err(|err| anyhow!("Invalid approved file path '{}': {err:#}", clip(&file.path)))?;
        if normalized != file.path {
            bail!("Approved file path is not normalized: {}", clip(&file.path));
        }
        if !is_safe_source_path(&normalized) {
            bail!(
                "Selected file is not a safe source or test file: {}",
                clip(&file.path)
            );
        }
        if !seen.insert(path_key(&normalized)) {
            bail!("Duplicate approved file path: {}", clip(&file.path));
        }
        paths.push(normalized);
    }
    Ok(paths)
}

/// Pure line-ending style detected in a text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LineEndingStyle {
    Lf,
    CrLf,
}

/// Normalize worker edit contexts and replacements to the line-ending style of
/// the selected file they target.
fn normalize_worker_edits(selected: &[ApprovedFile], edits: &mut [Edit]) {
    let by_path: HashMap<&str, &ApprovedFile> = selected
        .iter()
        .map(|file| (file.path.as_str(), file))
        .collect();
    for edit in edits {
        let Some(file) = by_path.get(edit.path.as_str()) else {
            continue;
        };
        let Some(style) = line_ending_style(&file.content) else {
            continue;
        };
        edit.before = normalize_line_endings(&edit.before, style);
        edit.after = normalize_line_endings(&edit.after, style);
    }
}

/// Classify a text as pure LF or pure CRLF. Mixed endings, standalone CR and
/// texts without line breaks return `None` so they are left unchanged.
fn line_ending_style(text: &str) -> Option<LineEndingStyle> {
    let bytes = text.as_bytes();
    let mut index = 0usize;
    let mut lf = 0usize;
    let mut crlf = 0usize;
    let mut cr = 0usize;
    while index < bytes.len() {
        match bytes[index] {
            b'\r' if bytes.get(index + 1) == Some(&b'\n') => {
                crlf += 1;
                index += 2;
            }
            b'\r' => {
                cr += 1;
                index += 1;
            }
            b'\n' => {
                lf += 1;
                index += 1;
            }
            _ => index += 1,
        }
    }
    if cr > 0 || (lf > 0 && crlf > 0) {
        return None;
    }
    if crlf > 0 {
        Some(LineEndingStyle::CrLf)
    } else if lf > 0 {
        Some(LineEndingStyle::Lf)
    } else {
        None
    }
}

/// Convert a pure-LF or pure-CRLF text to the target style. Mixed endings and
/// standalone CR are returned unchanged.
fn normalize_line_endings(text: &str, target: LineEndingStyle) -> String {
    match (line_ending_style(text), target) {
        (Some(LineEndingStyle::Lf), LineEndingStyle::CrLf) => text.replace('\n', "\r\n"),
        (Some(LineEndingStyle::CrLf), LineEndingStyle::Lf) => text.replace("\r\n", "\n"),
        _ => text.to_owned(),
    }
}

/// Validate edits in memory against the exact worker tree content.
fn prepare_worker_edits(
    root: &Path,
    root_canonical: &Path,
    selected: &[ApprovedFile],
    selected_paths: &[String],
    edits: &[Edit],
) -> Result<HashMap<String, String>> {
    if edits.len() > MAX_EDITS {
        bail!("Patch response contains more than {MAX_EDITS} edits");
    }

    let mut working: HashMap<String, String> = HashMap::with_capacity(selected.len());
    for (file, path) in selected.iter().zip(selected_paths.iter()) {
        let target = checked_existing_target(root, root_canonical, path, "worker worktree")?;
        let content = read_text_bounded(&target, path)?;
        if content != file.content {
            bail!(
                "Approved file {} does not match the worker worktree content",
                clip(path)
            );
        }
        if !sha256_hex(content.as_bytes()).eq_ignore_ascii_case(&file.sha256) {
            bail!(
                "Approved file {} does not match its approved digest in the worker worktree",
                clip(path)
            );
        }
        if contains_credentials_in_file(path, &content) {
            bail!(
                "Selected file {} contains likely credentials and cannot be edited",
                clip(path)
            );
        }
        working.insert(path.clone(), content);
    }

    let selected_set: HashSet<&str> = selected_paths.iter().map(String::as_str).collect();
    for edit in edits {
        if !selected_set.contains(edit.path.as_str()) {
            bail!("Edit targets an unapproved file: {}", clip(&edit.path));
        }
        if edit.before.is_empty() {
            bail!("Edit for {} has an empty context", clip(&edit.path));
        }
        if edit.before.len() > MAX_BEFORE_BYTES {
            bail!(
                "Edit context for {} exceeds the size limit",
                clip(&edit.path)
            );
        }
        if edit.after.len() > MAX_FILE_BYTES {
            bail!(
                "Replacement for {} exceeds the size limit",
                clip(&edit.path)
            );
        }
        let content = working
            .get(&edit.path)
            .ok_or_else(|| anyhow!("Approved file is missing: {}", clip(&edit.path)))?;
        let matches = count_overlapping(content, &edit.before);
        if matches == 0 {
            bail!("Edit context was not found in {}", clip(&edit.path));
        }
        if matches > 1 {
            bail!("Edit context is not unique in {}", clip(&edit.path));
        }
        let position = content
            .find(&edit.before)
            .ok_or_else(|| anyhow!("Edit context disappeared in {}", clip(&edit.path)))?;
        let mut next = String::with_capacity(
            content
                .len()
                .saturating_sub(edit.before.len())
                .saturating_add(edit.after.len()),
        );
        next.push_str(&content[..position]);
        next.push_str(&edit.after);
        next.push_str(&content[position + edit.before.len()..]);
        if next.len() > MAX_FILE_BYTES {
            bail!(
                "Edit for {} exceeds the file size limit of {MAX_FILE_BYTES} bytes",
                clip(&edit.path)
            );
        }
        if next.as_bytes().contains(&0) {
            bail!("Edit for {} produced binary content", clip(&edit.path));
        }
        if contains_credentials_in_file(&edit.path, &next) {
            bail!("Edit for {} contains likely credentials", clip(&edit.path));
        }
        working.insert(edit.path.clone(), next);
    }
    Ok(working)
}

/// Parse one worker JSON answer, accepting one optional outer code fence.
fn parse_worker_answer(answer: &str) -> Result<WorkerAnswer> {
    if answer.len() > MAX_ANSWER_BYTES {
        bail!("Worker patch exceeds the size limit of {MAX_ANSWER_BYTES} bytes");
    }
    let trimmed = answer.trim();
    if trimmed.is_empty() {
        bail!("Worker patch response is empty");
    }
    let json_text = strip_fence(trimmed)?;
    let parsed: WorkerAnswer = serde_json::from_str(json_text).map_err(|error| {
        anyhow!("Worker patch must be one JSON object with summary, edits and creates: {error}")
    })?;
    if parsed.summary.len() > MAX_SUMMARY_BYTES {
        bail!("Worker patch summary exceeds the size limit of {MAX_SUMMARY_BYTES} bytes");
    }
    Ok(parsed)
}

/// Parse one optional outer Markdown fence around the JSON object.
fn strip_fence(text: &str) -> Result<&str> {
    if !text.starts_with("```") {
        return Ok(text);
    }
    if text.len() < 6 || !text.ends_with("```") {
        bail!("Worker patch has an unclosed code fence");
    }
    let inner = text[3..text.len() - 3].trim();
    let inner = match inner.split_once('\n') {
        Some((first, rest))
            if !first.trim().is_empty()
                && first.trim().chars().all(|ch| ch.is_ascii_alphanumeric()) =>
        {
            rest.trim()
        }
        _ => inner,
    };
    Ok(inner)
}

/// Prepare and validate one new file path and its bounded UTF-8 content.
fn prepare_new_file(raw_path: &str, content: &str) -> Result<PreparedCreate> {
    let path = validate_new_path(raw_path)?;
    validate_new_content(&path, content)?;
    Ok(PreparedCreate {
        path,
        content: content.to_owned(),
    })
}

/// Validate bounded UTF-8 text content for a new file.
fn validate_new_content(path: &str, content: &str) -> Result<()> {
    validate_content(path, content)
}

/// Validate bounded UTF-8 text content and credential patterns.
fn validate_content(path: &str, content: &str) -> Result<()> {
    if content.len() > MAX_FILE_BYTES {
        bail!(
            "Content for {} exceeds the size limit of {MAX_FILE_BYTES} bytes",
            clip(path)
        );
    }
    if content.as_bytes().contains(&0) {
        bail!("Content for {} is not UTF-8 text", clip(path));
    }
    if contains_credentials_in_file(path, content) {
        bail!(
            "Content for {} contains likely credentials and cannot be applied",
            clip(path)
        );
    }
    Ok(())
}

/// Validate a digest field before comparing it with the candidate workspace.
fn validate_sha256(path: &str, sha256: &str) -> Result<()> {
    if sha256.len() != 64 || !sha256.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!(
            "Approved file '{}' has an invalid SHA-256 digest",
            clip(path)
        );
    }
    Ok(())
}

/// Find a duplicate or parent/child prefix conflict for `key` in `existing`.
///
/// Returns the conflicting original path and whether it is an exact duplicate.
/// Ancestor lookups walk path components and descendant lookups use ordered
/// range lookup, so large batches avoid quadratic pairwise comparisons.
fn find_path_conflict(key: &str, existing: &BTreeMap<String, String>) -> Option<(String, bool)> {
    if let Some(other) = existing.get(key) {
        return Some((other.clone(), true));
    }
    for (position, byte) in key.bytes().enumerate() {
        if byte == b'/' {
            if let Some(other) = existing.get(&key[..position]) {
                return Some((other.clone(), false));
            }
        }
    }
    let prefix = format!("{key}/");
    if let Some((other_key, other_path)) = existing
        .range::<str, _>((Bound::Included(prefix.as_str()), Bound::Unbounded))
        .next()
    {
        if paths_conflict(key, other_key) {
            return Some((other_path.clone(), false));
        }
    }
    None
}

/// Validate all new files as one batch before any write: duplicates, prefix
/// collisions, absence on both trees, and Git ignore rules on candidate.
/// Per-file content size and path safety are enforced while preparing each
/// file; project batches have no aggregate count or byte cap.
fn validate_new_path_set(
    candidate: &Path,
    extra_root: Option<&Path>,
    base_paths: &[String],
    creates: &[PreparedCreate],
) -> Result<()> {
    let base_keys: BTreeMap<String, String> = base_paths
        .iter()
        .map(|path| (path_key(path), path.clone()))
        .collect();
    let mut accepted: BTreeMap<String, String> = BTreeMap::new();
    for create in creates {
        let key = path_key(&create.path);
        if let Some((other, duplicate)) = find_path_conflict(&key, &base_keys) {
            if duplicate {
                bail!(
                    "Duplicate new file path: {} conflicts with {}",
                    clip(&create.path),
                    clip(&other)
                );
            }
            bail!(
                "New file path conflicts with existing path {}: {}",
                clip(&other),
                clip(&create.path)
            );
        }
        if let Some((other, duplicate)) = find_path_conflict(&key, &accepted) {
            if duplicate {
                bail!(
                    "Duplicate new file path: {} conflicts with {}",
                    clip(&create.path),
                    clip(&other)
                );
            }
            bail!(
                "New file path conflicts with another new file {}: {}",
                clip(&other),
                clip(&create.path)
            );
        }
        validate_absent_within(candidate, &create.path, "candidate workspace")?;
        if let Some(root) = extra_root {
            validate_absent_within(root, &create.path, "worker worktree")?;
        }
        reject_ignored_on_candidate(candidate, &create.path)?;
        accepted.insert(key, create.path.clone());
    }
    Ok(())
}

/// Ensure `path` is absent below `root` and no existing ancestor is a link or
/// junction that could redirect a later write outside the tree.
fn validate_absent_within(root: &Path, path: &str, label: &str) -> Result<()> {
    let root_canonical = fs::canonicalize(root)
        .with_context(|| format!("{label} is unavailable: {}", root.display()))?;
    if !root_canonical.is_dir() {
        bail!("{label} is not a directory");
    }
    let parts: Vec<&str> = path.split('/').collect();
    let mut cursor = root.to_path_buf();
    for (index, part) in parts.iter().enumerate() {
        cursor.push(part);
        let last = index + 1 == parts.len();
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if is_link_metadata(&meta) {
                    bail!(
                        "Linked paths are not allowed for new file {} in {label}",
                        clip(path)
                    );
                }
                if last {
                    bail!("New file already exists in {label}: {}", clip(path));
                }
                if !meta.is_dir() {
                    bail!(
                        "New file path component is not a directory in {label}: {}",
                        clip(path)
                    );
                }
                let canonical = fs::canonicalize(&cursor).with_context(|| {
                    format!(
                        "Cannot resolve new file path component in {label}: {}",
                        clip(path)
                    )
                })?;
                if !canonical.starts_with(&root_canonical) {
                    bail!("New file path resolves outside {label}: {}", clip(path));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                // A missing ancestor means no later component can exist yet.
                return Ok(());
            }
            Err(err) => {
                bail!(
                    "Cannot inspect new file path {} in {label}: {err}",
                    clip(path)
                );
            }
        }
    }
    Ok(())
}

/// Reject a new path that Git would ignore in the candidate workspace.
fn reject_ignored_on_candidate(candidate: &Path, path: &str) -> Result<()> {
    let output = crate::workspace::git::run_git(
        candidate,
        &["check-ignore", "--no-index", "-q", "--", path],
        &[],
    )
    .map_err(|err| anyhow!("Cannot check ignored status for {}: {err}", clip(path)))?;
    if output.success {
        bail!(
            "New file path is ignored by Git in the candidate workspace: {}",
            clip(path)
        );
    }
    match output.status_code {
        Some(1) => Ok(()),
        Some(128)
            if output
                .stderr_text()
                .to_lowercase()
                .contains("not a git repository") =>
        {
            Ok(())
        }
        other => {
            let detail = output.stderr_text();
            if detail.is_empty() {
                Err(anyhow!(
                    "git check-ignore failed with status {other:?} for {}",
                    clip(path)
                ))
            } else {
                Err(anyhow!(
                    "git check-ignore failed for {}: {detail}",
                    clip(path)
                ))
            }
        }
    }
}

/// Validate an existing regular file target without following links.
fn checked_existing_target(
    root: &Path,
    root_canonical: &Path,
    path: &str,
    label: &str,
) -> Result<PathBuf> {
    let parts: Vec<&str> = path.split('/').collect();
    let mut cursor = root.to_path_buf();
    for (index, part) in parts.iter().enumerate() {
        cursor.push(part);
        let meta = match fs::symlink_metadata(&cursor) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                bail!("Selected file not found in {label}: {}", clip(path));
            }
            Err(err) => {
                bail!(
                    "Cannot inspect selected file {} in {label}: {err}",
                    clip(path)
                );
            }
        };
        if is_link_metadata(&meta) {
            bail!("Linked paths are not allowed in {label}: {}", clip(path));
        }
        let last = index + 1 == parts.len();
        if last {
            if !meta.is_file() {
                bail!(
                    "Selected path is not a regular file in {label}: {}",
                    clip(path)
                );
            }
        } else if !meta.is_dir() {
            bail!(
                "Selected path component is not a directory in {label}: {}",
                clip(path)
            );
        }
    }
    let canonical = fs::canonicalize(&cursor)
        .with_context(|| format!("Cannot resolve selected file {} in {label}", clip(path)))?;
    if !canonical.starts_with(root_canonical) {
        bail!("Selected file resolves outside {label}: {}", clip(path));
    }
    Ok(cursor)
}

/// Read a bounded UTF-8 file that has already been path-checked.
fn read_text_bounded(target: &Path, path: &str) -> Result<String> {
    let meta = fs::symlink_metadata(target)
        .with_context(|| format!("Cannot inspect selected file {}", clip(path)))?;
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES as u64 {
        bail!("Selected file is not usable: {}", clip(path));
    }
    let mut bytes = Vec::new();
    let file = fs::File::open(target)
        .with_context(|| format!("Cannot read selected file {}", clip(path)))?;
    file.take(MAX_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("Cannot read selected file {}", clip(path)))?;
    if bytes.len() > MAX_FILE_BYTES {
        bail!("Selected file exceeds the size limit: {}", clip(path));
    }
    if bytes.contains(&0) {
        bail!("Selected file is not UTF-8 text: {}", clip(path));
    }
    String::from_utf8(bytes).map_err(|_| anyhow!("Selected file is not UTF-8 text: {}", clip(path)))
}

/// Write a batch of validated new files, cleaning up on any failure.
fn apply_creates(root: &Path, creates: &[PreparedCreate]) -> Result<CreatedPaths> {
    let mut created = CreatedPaths::default();
    for create in creates {
        if let Err(err) = write_new_file(root, &create.path, &create.content, &mut created) {
            let cleanup = cleanup_created(&created);
            if cleanup.is_empty() {
                return Err(err);
            }
            bail!("{err:#}; cleanup failed for {}", cleanup.join(", "));
        }
    }
    Ok(created)
}

/// Create one validated new file without overwriting or following links.
fn write_new_file(
    root: &Path,
    path: &str,
    content: &str,
    created: &mut CreatedPaths,
) -> Result<()> {
    let root_canonical = fs::canonicalize(root)
        .with_context(|| format!("Workspace root is unavailable: {}", root.display()))?;
    let parts: Vec<&str> = path.split('/').collect();
    let mut cursor = root.to_path_buf();
    for (index, part) in parts.iter().enumerate() {
        cursor.push(part);
        let last = index + 1 == parts.len();
        if last {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&cursor)
                .with_context(|| format!("Cannot create new file {}", clip(path)))?;
            created.files.push(cursor.clone());
            if let Err(err) = file.write_all(content.as_bytes()) {
                return Err(err).context(format!("Cannot write new file {}", clip(path)));
            }
            if let Err(err) = file.sync_all() {
                return Err(err).context(format!("Cannot sync new file {}", clip(path)));
            }
            drop(file);
            let parent = cursor
                .parent()
                .ok_or_else(|| anyhow!("New file path has no parent: {}", clip(path)))?;
            let parent_canonical = fs::canonicalize(parent)
                .with_context(|| format!("Cannot resolve parent for new file {}", clip(path)))?;
            if !parent_canonical.starts_with(&root_canonical) {
                bail!(
                    "New file path resolves outside the workspace: {}",
                    clip(path)
                );
            }
            return Ok(());
        }
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if is_link_metadata(&meta) {
                    bail!("Linked paths are not allowed for new file: {}", clip(path));
                }
                if !meta.is_dir() {
                    bail!("New file path component is not a directory: {}", clip(path));
                }
                let canonical = fs::canonicalize(&cursor).with_context(|| {
                    format!("Cannot resolve new file directory for {}", clip(path))
                })?;
                if !canonical.starts_with(&root_canonical) {
                    bail!(
                        "New file path resolves outside the workspace: {}",
                        clip(path)
                    );
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => match fs::create_dir(&cursor)
            {
                Ok(()) => created.dirs.push(cursor.clone()),
                Err(create_err) if create_err.kind() == std::io::ErrorKind::AlreadyExists => {
                    let meta = fs::symlink_metadata(&cursor).with_context(|| {
                        format!("Cannot inspect new file directory for {}", clip(path))
                    })?;
                    if is_link_metadata(&meta) || !meta.is_dir() {
                        bail!("New file path component is not a directory: {}", clip(path));
                    }
                    let canonical = fs::canonicalize(&cursor).with_context(|| {
                        format!("Cannot resolve new file directory for {}", clip(path))
                    })?;
                    if !canonical.starts_with(&root_canonical) {
                        bail!(
                            "New file path resolves outside the workspace: {}",
                            clip(path)
                        );
                    }
                }
                Err(create_err) => {
                    return Err(create_err).with_context(|| {
                        format!("Cannot create directory for new file {}", clip(path))
                    });
                }
            },
            Err(err) => {
                bail!("Cannot inspect new file path {}: {err}", clip(path));
            }
        }
    }
    bail!("Invalid new file path: {}", clip(path));
}

/// Replace an existing approved file atomically, tracking its original bytes.
fn replace_base_file(
    candidate: &Path,
    candidate_canonical: &Path,
    base: &ApprovedFile,
    final_content: &str,
) -> Result<ReplacedFile> {
    let target = checked_existing_target(
        candidate,
        candidate_canonical,
        &base.path,
        "candidate workspace",
    )?;
    let meta = fs::symlink_metadata(&target)
        .with_context(|| format!("Cannot inspect selected file {}", clip(&base.path)))?;
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES as u64 {
        bail!("Selected file is not usable: {}", clip(&base.path));
    }
    let mut original = Vec::new();
    let file = fs::File::open(&target)
        .with_context(|| format!("Cannot read selected file {}", clip(&base.path)))?;
    file.take(MAX_FILE_BYTES as u64 + 1)
        .read_to_end(&mut original)
        .with_context(|| format!("Cannot read selected file {}", clip(&base.path)))?;
    if original.len() > MAX_FILE_BYTES {
        bail!("Selected file exceeds the size limit: {}", clip(&base.path));
    }
    if !sha256_hex(&original).eq_ignore_ascii_case(&base.sha256) {
        bail!(
            "File {} changed since it was approved. Refresh the file selection.",
            clip(&base.path)
        );
    }
    let permissions = meta.permissions();
    let temp = write_temp_beside(&target, final_content.as_bytes(), &permissions)?;
    // Re-check the digest right before replacing so a concurrent change is
    // never silently overwritten.
    let mut current = Vec::new();
    let recheck = fs::File::open(&target).and_then(|file| {
        file.take(MAX_FILE_BYTES as u64 + 1)
            .read_to_end(&mut current)
    });
    if recheck.is_err() || !sha256_hex(&current).eq_ignore_ascii_case(&base.sha256) {
        let _ = fs::remove_file(&temp);
        bail!(
            "File {} changed since it was approved. Refresh the file selection.",
            clip(&base.path)
        );
    }
    if let Err(err) = fs::rename(&temp, &target) {
        let _ = fs::remove_file(&temp);
        bail!("Cannot write {}: {err}", clip(&base.path));
    }
    Ok(ReplacedFile {
        path: base.path.clone(),
        target,
        original,
        permissions,
    })
}

/// Write bytes into a unique temporary file beside `target`.
fn write_temp_beside(
    target: &Path,
    bytes: &[u8],
    permissions: &fs::Permissions,
) -> Result<PathBuf> {
    let parent = target
        .parent()
        .ok_or_else(|| anyhow!("Selected file has no parent directory"))?;
    let temp = parent.join(format!(".navo-parallel-{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .with_context(|| format!("Cannot create temporary file in {}", parent.display()))?;
        file.write_all(bytes)
            .with_context(|| format!("Cannot write temporary file in {}", parent.display()))?;
        file.sync_all()
            .with_context(|| format!("Cannot sync temporary file in {}", parent.display()))?;
        drop(file);
        fs::set_permissions(&temp, permissions.clone())
            .with_context(|| format!("Cannot set permissions in {}", parent.display()))?;
        Ok(())
    })();
    match result {
        Ok(()) => Ok(temp),
        Err(err) => {
            let _ = fs::remove_file(&temp);
            Err(err)
        }
    }
}

/// Remove created files and directories in reverse creation order.
fn cleanup_created(created: &CreatedPaths) -> Vec<String> {
    let mut errors = Vec::new();
    for file in created.files.iter().rev() {
        match fs::remove_file(file) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => errors.push(format!("{}: {err}", file.display())),
        }
    }
    for dir in created.dirs.iter().rev() {
        match fs::remove_dir(dir) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => errors.push(format!("{}: {err}", dir.display())),
        }
    }
    errors
}

/// Clean up created files and restore replaced empty existing files.
fn cleanup_all(created: &CreatedPaths, replaced: &[ReplacedFile]) -> Vec<String> {
    let mut errors = cleanup_created(created);
    for entry in replaced.iter().rev() {
        let outcome = (|| -> Result<()> {
            let temp = write_temp_beside(&entry.target, &entry.original, &entry.permissions)?;
            if let Err(err) = fs::rename(&temp, &entry.target) {
                let _ = fs::remove_file(&temp);
                return Err(err.into());
            }
            Ok(())
        })();
        if let Err(err) = outcome {
            errors.push(format!("{}: {err}", entry.path));
        }
    }
    errors
}

/// Count overlapping occurrences so ambiguous contexts are rejected.
fn count_overlapping(haystack: &str, needle: &str) -> usize {
    if needle.is_empty() {
        return 0;
    }
    let step = needle
        .chars()
        .next()
        .map(char::len_utf8)
        .unwrap_or(1)
        .max(1);
    let mut count = 0usize;
    let mut start = 0usize;
    while start < haystack.len() {
        let Some(offset) = haystack[start..].find(needle) else {
            break;
        };
        count += 1;
        if count > 1 {
            break;
        }
        start += offset + step;
    }
    count
}
