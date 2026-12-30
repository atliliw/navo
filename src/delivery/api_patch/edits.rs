//! Strict JSON patch parsing, validation and atomic candidate writes.

use std::collections::{BTreeSet, HashMap};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::Deserialize;

use super::{files, ApprovedFile};

/// Maximum accepted model answer size in bytes.
const MAX_ANSWER_BYTES: usize = 1024 * 1024;
/// Maximum number of edits accepted in one response.
const MAX_EDITS: usize = 200;
/// Maximum accepted plain summary length in bytes.
const MAX_SUMMARY_BYTES: usize = 16 * 1024;
/// Maximum accepted `before` context size in bytes.
const MAX_BEFORE_BYTES: usize = 256 * 1024;

#[derive(Debug, Deserialize)]
struct PatchAnswer {
    summary: String,
    edits: Vec<Edit>,
}

#[derive(Debug, Deserialize)]
struct Edit {
    path: String,
    before: String,
    after: String,
}

struct PendingWrite {
    path: String,
    target: PathBuf,
    temp: PathBuf,
    original: Vec<u8>,
    permissions: std::fs::Permissions,
}

/// Validate and apply one candidate patch response.
pub(super) fn apply(root: &Path, approved_files: &[ApprovedFile], answer: &str) -> Result<String> {
    if approved_files.is_empty() {
        bail!("No approved files are available for this task");
    }
    let root_canonical = files::canonical_root(root)?;
    let mut approved: HashMap<String, &ApprovedFile> = HashMap::new();
    let mut keys: HashMap<String, String> = HashMap::new();
    for file in approved_files {
        let normalized = files::normalize_relative_path(&file.path)?;
        if normalized != file.path {
            bail!("Approved file path is not normalized: {}", clip(&file.path));
        }
        let key = files::path_key(&file.path);
        if let Some(first) = keys.get(&key) {
            bail!(
                "Duplicate approved file path: {} conflicts with {}",
                clip(&file.path),
                clip(first)
            );
        }
        keys.insert(key, file.path.clone());
        if crate::delivery::context::contains_credentials_in_file(&file.path, &file.content) {
            bail!(
                "Selected file {} contains likely credentials and cannot be sent to a model",
                clip(&file.path)
            );
        }
        approved.insert(file.path.clone(), file);
    }

    // Re-check every approved digest before considering any model edit.
    let mut working: HashMap<String, String> = HashMap::new();
    for file in approved_files {
        let (_, bytes, _) = read_current(root, &root_canonical, &file.path, &file.sha256)?;
        let content = String::from_utf8(bytes)
            .map_err(|_| anyhow::anyhow!("Approved file is not UTF-8 text: {}", file.path))?;
        if crate::delivery::context::contains_credentials_in_file(&file.path, &content) {
            bail!(
                "Selected file {} contains likely credentials and cannot be sent to a model",
                clip(&file.path)
            );
        }
        working.insert(file.path.clone(), content);
    }

    let parsed = parse_answer(answer)?;
    if parsed.summary.len() > MAX_SUMMARY_BYTES {
        bail!("Patch summary exceeds the size limit of {MAX_SUMMARY_BYTES} bytes");
    }
    if parsed.edits.is_empty() {
        bail!("Patch response contains no edits");
    }
    if parsed.edits.len() > MAX_EDITS {
        bail!("Patch response contains more than {MAX_EDITS} edits");
    }

    let mut touched: BTreeSet<String> = BTreeSet::new();
    for edit in &parsed.edits {
        if !approved.contains_key(&edit.path) {
            bail!("Edit targets an unapproved file: {}", clip(&edit.path));
        }
        if edit.before.is_empty() {
            bail!("Edit for {} has an empty context", edit.path);
        }
        if edit.before.len() > MAX_BEFORE_BYTES {
            bail!("Edit context for {} exceeds the size limit", edit.path);
        }
        if edit.after.len() > files::MAX_FILE_BYTES {
            bail!("Replacement for {} exceeds the size limit", edit.path);
        }
        let (matches, position) = {
            let content = working
                .get(&edit.path)
                .expect("approved file must have working content");
            (
                count_overlapping(content, &edit.before),
                content.find(&edit.before),
            )
        };
        if matches == 0 {
            bail!("Edit context was not found in {}", edit.path);
        }
        if matches > 1 {
            bail!("Edit context is not unique in {}", edit.path);
        }
        let position = position.expect("a unique match has a position");
        let next = {
            let content = working
                .get(&edit.path)
                .expect("approved file must have working content");
            let mut next = String::with_capacity(
                content.len().saturating_sub(edit.before.len()) + edit.after.len(),
            );
            next.push_str(&content[..position]);
            next.push_str(&edit.after);
            next.push_str(&content[position + edit.before.len()..]);
            next
        };
        if next.len() > files::MAX_FILE_BYTES {
            bail!(
                "Edit for {} exceeds the file size limit of {} bytes",
                edit.path,
                files::MAX_FILE_BYTES
            );
        }
        working.insert(edit.path.clone(), next);
        touched.insert(edit.path.clone());
    }
    if touched.is_empty() {
        bail!("Patch response contains no usable edits");
    }

    // Re-check the current digest right before writing so a concurrent change
    // cannot be silently overwritten.
    let mut writes: Vec<PendingWrite> = Vec::with_capacity(touched.len());
    for path in &touched {
        if let Err(error) = prepare_write(
            root,
            &root_canonical,
            path,
            &approved,
            &working,
            &mut writes,
        ) {
            cleanup_temps(&writes);
            return Err(error);
        }
    }

    // Re-check every digest once more before any rename so a concurrent change
    // during temporary file preparation cannot be overwritten.
    for pending in &writes {
        let approved_file = approved
            .get(&pending.path)
            .copied()
            .expect("pending path must be approved");
        if let Err(error) =
            read_current(root, &root_canonical, &pending.path, &approved_file.sha256)
        {
            cleanup_temps(&writes);
            return Err(error);
        }
    }

    for (index, pending) in writes.iter().enumerate() {
        if let Err(error) = std::fs::rename(&pending.temp, &pending.target) {
            let failed_path = pending.path.clone();
            let _ = std::fs::remove_file(&pending.temp);
            for remaining in writes.iter().skip(index + 1) {
                let _ = std::fs::remove_file(&remaining.temp);
            }
            let mut rollback_errors = Vec::new();
            // Only the writes before `index` have been renamed into place.
            for done in writes[..index].iter().rev() {
                if let Err(restore_error) =
                    restore_file(&done.target, &done.original, &done.permissions)
                {
                    rollback_errors.push(format!("{}: {restore_error}", done.path));
                }
            }
            if rollback_errors.is_empty() {
                bail!("Cannot write {failed_path}: {error}; no changes were kept");
            }
            bail!(
                "Cannot write {failed_path}: {error}; rollback failed for {}",
                rollback_errors.join(", ")
            );
        }
    }

    let summary = parsed.summary.trim();
    if summary.is_empty() {
        let paths: Vec<&str> = touched.iter().map(String::as_str).collect();
        Ok(format!("Updated {}", paths.join(", ")))
    } else {
        Ok(summary.to_owned())
    }
}

/// Validate one touched file again and prepare its temporary replacement.
fn prepare_write(
    root: &Path,
    root_canonical: &Path,
    path: &str,
    approved: &HashMap<String, &ApprovedFile>,
    working: &HashMap<String, String>,
    writes: &mut Vec<PendingWrite>,
) -> Result<()> {
    let approved_file = approved
        .get(path)
        .copied()
        .ok_or_else(|| anyhow::anyhow!("Approved file is missing: {path}"))?;
    let (target, original, permissions) =
        read_current(root, root_canonical, path, &approved_file.sha256)?;
    let new_bytes = working
        .get(path)
        .ok_or_else(|| anyhow::anyhow!("Edited file content is missing: {path}"))?
        .as_bytes();
    if new_bytes.len() > files::MAX_FILE_BYTES {
        bail!("Edited file exceeds the size limit: {path}");
    }
    let temp = write_temp(&target, new_bytes, &permissions)?;
    writes.push(PendingWrite {
        path: path.to_owned(),
        target,
        temp,
        original,
        permissions,
    });
    Ok(())
}

/// Remove temporary files created during candidate preparation.
fn cleanup_temps(writes: &[PendingWrite]) {
    for pending in writes {
        let _ = std::fs::remove_file(&pending.temp);
    }
}

/// Read one approved file, rejecting links, escapes, oversize content and a
/// digest that no longer matches the approved selection.
fn read_current(
    root: &Path,
    root_canonical: &Path,
    path: &str,
    expected_sha256: &str,
) -> Result<(PathBuf, Vec<u8>, std::fs::Permissions)> {
    let target = files::checked_target(root, root_canonical, path)?;
    let meta = std::fs::symlink_metadata(&target)
        .with_context(|| format!("Cannot inspect selected file {path}"))?;
    if !meta.is_file() || meta.len() > files::MAX_FILE_BYTES as u64 {
        bail!("Selected file is not usable: {path}");
    }
    let mut bytes = Vec::new();
    let file = std::fs::File::open(&target)
        .with_context(|| format!("Cannot read selected file {path}"))?;
    file.take(files::MAX_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("Cannot read selected file {path}"))?;
    if bytes.len() > files::MAX_FILE_BYTES {
        bail!("Selected file exceeds the size limit: {path}");
    }
    if !files::sha256_hex(&bytes).eq_ignore_ascii_case(expected_sha256) {
        bail!("File {path} changed since it was approved. Refresh the file selection.");
    }
    Ok((target, bytes, meta.permissions()))
}

/// Write bytes into a unique temporary file beside the target.
fn write_temp(target: &Path, bytes: &[u8], permissions: &std::fs::Permissions) -> Result<PathBuf> {
    let parent = target
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Selected file has no parent directory"))?;
    let temp = parent.join(format!(".navo-api-{}.tmp", uuid::Uuid::new_v4()));
    match write_new_temp(&temp, bytes, permissions) {
        Ok(()) => Ok(temp),
        Err(error) => {
            let _ = std::fs::remove_file(&temp);
            Err(error)
        }
    }
}

fn write_new_temp(temp: &Path, bytes: &[u8], permissions: &std::fs::Permissions) -> Result<()> {
    let parent = temp
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Temporary file has no parent directory"))?;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(temp)
        .with_context(|| format!("Cannot create temporary file in {}", parent.display()))?;
    file.write_all(bytes)
        .with_context(|| format!("Cannot write temporary file in {}", parent.display()))?;
    file.sync_all()
        .with_context(|| format!("Cannot sync temporary file in {}", parent.display()))?;
    drop(file);
    std::fs::set_permissions(temp, permissions.clone())
        .with_context(|| format!("Cannot set permissions in {}", parent.display()))?;
    Ok(())
}

/// Restore original bytes atomically after a partial multi-file write.
fn restore_file(target: &Path, original: &[u8], permissions: &std::fs::Permissions) -> Result<()> {
    let temp = write_temp(target, original, permissions)?;
    if let Err(error) = std::fs::rename(&temp, target) {
        let _ = std::fs::remove_file(&temp);
        return Err(error.into());
    }
    Ok(())
}

/// Parse the model answer as one JSON object, optionally inside one fence.
fn parse_answer(answer: &str) -> Result<PatchAnswer> {
    if answer.len() > MAX_ANSWER_BYTES {
        bail!("Patch response exceeds the size limit of {MAX_ANSWER_BYTES} bytes");
    }
    let trimmed = answer.trim();
    if trimmed.is_empty() {
        bail!("Patch response is empty");
    }
    let json_text = strip_fence(trimmed)?;
    serde_json::from_str::<PatchAnswer>(json_text).map_err(|error| {
        anyhow::anyhow!("Patch response must be one JSON object with summary and edits: {error}")
    })
}

fn strip_fence(text: &str) -> Result<&str> {
    if !text.starts_with("```") {
        return Ok(text);
    }
    if text.len() < 6 || !text.ends_with("```") {
        bail!("Patch response has an unclosed code fence");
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

/// Count overlapping occurrences so ambiguous repeated contexts are rejected.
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

/// Bound paths and strings echoed in error messages.
fn clip(text: &str) -> String {
    const MAX_ERROR_PATH_CHARS: usize = 120;
    if text.chars().count() <= MAX_ERROR_PATH_CHARS {
        return text.to_owned();
    }
    let clipped: String = text.chars().take(MAX_ERROR_PATH_CHARS).collect();
    format!("{clipped}...")
}
