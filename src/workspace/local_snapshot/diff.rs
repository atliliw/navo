//! Bounded, on-demand text differences between the two versions of one path.
//!
//! Only readable, non-blocked paths are compared. File contents are read into
//! memory with strict size limits, never written anywhere, and returned as
//! short text lines for rendering as plain text nodes.

use std::fs;
use std::io::Read;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use sha2::{Digest, Sha256};

use super::git_ops;
use super::scan;
use super::{
    PreviewDiff, PreviewDiffCache, PreviewDiffError, PreviewDiffLine, TreeEntryRef, WorktreeDigest,
};
use crate::workspace::is_link_metadata;

const DIFF_TIMEOUT: Duration = Duration::from_secs(60);
/// Maximum bytes read for one side of a line diff.
const MAX_DIFF_BYTES: u64 = 256 * 1024;
/// Maximum lines on one side before the diff is declined.
const MAX_INPUT_LINES: usize = 10_000;
/// Maximum LCS table cells; larger inputs are declined instead of stalling.
const MAX_LCS_CELLS: usize = 1_000_000;
/// Maximum rendered lines in one response.
const MAX_DIFF_LINES: usize = 200;
/// Maximum characters shown for one line.
const MAX_LINE_CHARS: usize = 500;
/// Unchanged context lines around a hunk.
const CONTEXT_LINES: usize = 3;

enum SideContent {
    Absent,
    TooLarge,
    Bytes(Vec<u8>),
}

struct Op {
    kind: u8,
    old_line: Option<u64>,
    new_line: Option<u64>,
    text: String,
}

/// Compute one bounded line diff for a path in a comparison category.
/// Fill a diff response from the two validated side contents.
fn finish_diff(
    mut response: PreviewDiff,
    left: SideContent,
    right: SideContent,
) -> Result<PreviewDiff> {
    if matches!(left, SideContent::TooLarge) || matches!(right, SideContent::TooLarge) {
        response.unavailable = Some("This file is too large to display a line diff.".into());
        return Ok(response);
    }
    let left_bytes = match left {
        SideContent::Absent => Vec::new(),
        SideContent::Bytes(bytes) => bytes,
        SideContent::TooLarge => unreachable!(),
    };
    let right_bytes = match right {
        SideContent::Absent => Vec::new(),
        SideContent::Bytes(bytes) => bytes,
        SideContent::TooLarge => unreachable!(),
    };
    let is_binary = |bytes: &[u8]| bytes.contains(&0) || std::str::from_utf8(bytes).is_err();
    if is_binary(&left_bytes) || is_binary(&right_bytes) {
        response.binary = true;
        return Ok(response);
    }
    let left_text = String::from_utf8(left_bytes).context("Left diff side is not UTF-8 text")?;
    let right_text = String::from_utf8(right_bytes).context("Right diff side is not UTF-8 text")?;
    let old_lines = split_lines(&left_text);
    let new_lines = split_lines(&right_text);
    if old_lines.len() > MAX_INPUT_LINES || new_lines.len() > MAX_INPUT_LINES {
        response.unavailable = Some("This file has too many lines to display a line diff.".into());
        return Ok(response);
    }
    let Some(ops) = line_ops(&old_lines, &new_lines) else {
        response.unavailable =
            Some("This file has too many changed lines to display a line diff.".into());
        return Ok(response);
    };
    if !ops.iter().any(|op| op.kind != 0) {
        response.unavailable =
            Some("The versions differ, but no line-level text difference was found.".into());
        return Ok(response);
    }
    let (lines, truncated) = hunk_lines(&ops);
    response.lines = lines;
    response.truncated = truncated;
    Ok(response)
}

/// Serve a pinned diff using metadata captured when the preview was created.
pub(super) fn cached_preview_diff(
    root: &Path,
    cache: &PreviewDiffCache,
    path: &str,
    category: &str,
) -> std::result::Result<PreviewDiff, PreviewDiffError> {
    let normalized = scan::validate_git_path(path)
        .map_err(|reason| PreviewDiffError::Unavailable(format!("Unsafe path: {reason}")))?;
    if normalized != path {
        return Err(PreviewDiffError::Unavailable(
            "Unsafe path for preview diff".into(),
        ));
    }
    if path.len() > 4096 {
        return Err(PreviewDiffError::Unavailable(
            "Path is too long for preview diff".into(),
        ));
    }
    let (left_label, right_label) = match category {
        "worktree_only" => ("head", "worktree"),
        "index_only" => ("head", "index"),
        "different" => ("worktree", "index"),
        _ => {
            return Err(PreviewDiffError::Unavailable(
                "Unsupported comparison category".into(),
            ))
        }
    };
    if let Some(reason) = cache.comparison.unavailable.as_deref() {
        return Err(PreviewDiffError::Unavailable(format!(
            "Comparison is unavailable: {reason}"
        )));
    }
    let listed = match category {
        "worktree_only" => cache
            .comparison
            .worktree_only
            .iter()
            .any(|item| item == path),
        "index_only" => cache.comparison.index_only.iter().any(|item| item == path),
        _ => cache.comparison.different.iter().any(|item| item == path),
    };
    if !listed {
        return Err(PreviewDiffError::Unavailable(
            "Path is not part of the selected comparison group".into(),
        ));
    }
    let deadline = Instant::now() + DIFF_TIMEOUT;
    let (project_root, head) = git_ops::discover_repository(root, deadline)
        .map_err(|error| PreviewDiffError::Unavailable(format!("{error:#}")))?;
    if !head.eq_ignore_ascii_case(&cache.head) {
        return Err(PreviewDiffError::Stale(
            "The project HEAD changed since the preview was created.".into(),
        ));
    }

    let worktree_side = validate_worktree_path(root, &project_root, cache, path, deadline)?;
    let index_entry = validate_index_path(&project_root, cache, path, deadline)?;

    let response = PreviewDiff {
        path: path.to_owned(),
        category: category.to_owned(),
        left: left_label.to_owned(),
        right: right_label.to_owned(),
        lines: Vec::new(),
        truncated: false,
        binary: false,
        unavailable: None,
    };
    let (left, right) = match (left_label, right_label) {
        ("head", "worktree") => (
            read_cached_head(&project_root, cache, path, deadline)?,
            worktree_side,
        ),
        ("head", "index") => (
            read_cached_head(&project_root, cache, path, deadline)?,
            read_validated_index(&project_root, &index_entry, deadline)?,
        ),
        ("worktree", "index") => (
            worktree_side,
            read_validated_index(&project_root, &index_entry, deadline)?,
        ),
        _ => unreachable!(),
    };
    finish_diff(response, left, right)
        .map_err(|error| PreviewDiffError::Unavailable(format!("{error:#}")))
}

fn stale<T>(message: &str) -> std::result::Result<T, PreviewDiffError> {
    Err(PreviewDiffError::Stale(message.to_owned()))
}

fn read_current_worktree_file(
    root: &Path,
    path: &str,
) -> std::result::Result<Option<Vec<u8>>, PreviewDiffError> {
    let parts: Vec<&str> = path.split('/').collect();
    let mut current = root.to_path_buf();
    for part in &parts[..parts.len().saturating_sub(1)] {
        current.push(*part);
        match fs::symlink_metadata(&current) {
            Ok(meta) if !is_link_metadata(&meta) && meta.is_dir() => {}
            Ok(_) => return stale("The worktree path changed since the preview was created."),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => {
                return Err(PreviewDiffError::Unavailable(
                    "Cannot inspect the worktree file for preview diff".into(),
                ))
            }
        }
    }
    if let Some(last) = parts.last() {
        current.push(*last);
    }
    match fs::symlink_metadata(&current) {
        Ok(meta) if !is_link_metadata(&meta) && meta.is_file() => {}
        Ok(_) => return stale("The worktree path changed since the preview was created."),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => {
            return Err(PreviewDiffError::Unavailable(
                "Cannot inspect the worktree file for preview diff".into(),
            ))
        }
    }
    fs::read(&current).map(Some).map_err(|_| {
        PreviewDiffError::Unavailable("Cannot read the worktree file for preview diff".into())
    })
}

fn stream_file_sha256(path: &Path) -> std::result::Result<String, PreviewDiffError> {
    let mut file = fs::File::open(path).map_err(|_| {
        PreviewDiffError::Unavailable("Cannot read the worktree file for preview diff".into())
    })?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|_| {
            PreviewDiffError::Unavailable("Cannot read the worktree file for preview diff".into())
        })?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn validate_worktree_digest(
    root: &Path,
    path: &str,
    digest: &WorktreeDigest,
) -> std::result::Result<SideContent, PreviewDiffError> {
    match read_current_worktree_file(root, path)? {
        None => stale("The worktree file changed since the preview was created."),
        Some(_) if digest.size > MAX_DIFF_BYTES => {
            let meta = fs::symlink_metadata(root.join(path)).map_err(|_| {
                PreviewDiffError::Unavailable(
                    "Cannot inspect the worktree file for preview diff".into(),
                )
            })?;
            if meta.len() != digest.size {
                return stale("The worktree file changed since the preview was created.");
            }
            let sha256 = stream_file_sha256(&root.join(path))?;
            if sha256 != digest.sha256 {
                return stale("The worktree file changed since the preview was created.");
            }
            Ok(SideContent::TooLarge)
        }
        Some(bytes) => {
            if bytes.len() as u64 != digest.size
                || crate::workspace::sha256_hex(&bytes) != digest.sha256
            {
                return stale("The worktree file changed since the preview was created.");
            }
            Ok(SideContent::Bytes(bytes))
        }
    }
}

fn validate_worktree_path(
    root: &Path,
    project_root: &Path,
    cache: &PreviewDiffCache,
    path: &str,
    deadline: Instant,
) -> std::result::Result<SideContent, PreviewDiffError> {
    if let Some(state) = cache.worktree_changes.get(path) {
        return match state {
            None => match read_current_worktree_file(root, path)? {
                None => Ok(SideContent::Absent),
                Some(_) => stale("The worktree file changed since the preview was created."),
            },
            Some(digest) => validate_worktree_digest(root, path, digest),
        };
    }
    if let Some((entry, size)) = cache.head_entries.get(path) {
        let Some(bytes) = read_current_worktree_file(root, path)? else {
            return stale("The worktree file changed since the preview was created.");
        };
        if bytes.len() as u64 != *size {
            return stale("The worktree file changed since the preview was created.");
        }
        if *size > MAX_DIFF_BYTES {
            return Ok(SideContent::TooLarge);
        }
        let head_bytes =
            git_ops::read_blob_with(project_root, &entry.oid, *size as usize, &[], deadline)
                .map_err(|error| PreviewDiffError::Unavailable(format!("{error:#}")))?;
        if head_bytes.len() as u64 != *size || head_bytes != bytes {
            return stale("The worktree file changed since the preview was created.");
        }
        return Ok(SideContent::Bytes(bytes));
    }
    match read_current_worktree_file(root, path)? {
        None => Ok(SideContent::Absent),
        Some(_) => stale("The worktree path changed since the preview was created."),
    }
}

fn validate_index_path(
    project_root: &Path,
    cache: &PreviewDiffCache,
    path: &str,
    deadline: Instant,
) -> std::result::Result<Option<(TreeEntryRef, u64)>, PreviewDiffError> {
    let expected_entry: Option<TreeEntryRef> = if let Some(state) = cache.index_changes.get(path) {
        state.clone()
    } else {
        cache.head_entries.get(path).map(|(entry, _)| entry.clone())
    };
    let expected = match expected_entry {
        Some(entry) => {
            let size = cache
                .index_sizes
                .get(path)
                .copied()
                .or_else(|| cache.head_entries.get(path).map(|(_, size)| *size))
                .ok_or_else(|| {
                    PreviewDiffError::Unavailable(
                        "Missing staged file size for preview diff".into(),
                    )
                })?;
            Some((entry, size))
        }
        None => None,
    };
    let output = git_ops::ls_files_stage_path(project_root, path, deadline)
        .map_err(|error| PreviewDiffError::Unavailable(format!("{error:#}")))?;
    let mut records = output
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty());
    let first = records.next();
    if records.next().is_some() {
        return stale("The staged area changed since the preview was created.");
    }
    match (first, &expected) {
        (None, None) => Ok(None),
        (None, Some(_)) | (Some(_), None) => {
            stale("The staged area changed since the preview was created.")
        }
        (Some(record), Some((entry, _))) => {
            let Some(tab) = record.iter().position(|byte| *byte == b'\t') else {
                return stale("The staged area changed since the preview was created.");
            };
            let Ok(meta) = std::str::from_utf8(&record[..tab]) else {
                return stale("The staged area changed since the preview was created.");
            };
            let mut fields = meta.split_whitespace();
            let mode = fields.next().unwrap_or("");
            let oid = fields.next().unwrap_or("");
            let stage = fields.next().unwrap_or("");
            let Ok(record_path) = std::str::from_utf8(&record[tab + 1..]) else {
                return stale("The staged area changed since the preview was created.");
            };
            if stage != "0"
                || record_path != path
                || !mode.eq_ignore_ascii_case(&entry.mode)
                || !oid.eq_ignore_ascii_case(&entry.oid)
            {
                return stale("The staged area changed since the preview was created.");
            }
            Ok(expected)
        }
    }
}

fn read_cached_head(
    project_root: &Path,
    cache: &PreviewDiffCache,
    path: &str,
    deadline: Instant,
) -> std::result::Result<SideContent, PreviewDiffError> {
    let Some((entry, size)) = cache.head_entries.get(path) else {
        return Ok(SideContent::Absent);
    };
    if *size > MAX_DIFF_BYTES {
        return Ok(SideContent::TooLarge);
    }
    let bytes = git_ops::read_blob_with(project_root, &entry.oid, *size as usize, &[], deadline)
        .map_err(|error| PreviewDiffError::Unavailable(format!("{error:#}")))?;
    if bytes.len() as u64 != *size {
        return Err(PreviewDiffError::Unavailable(
            "Baseline file changed while preparing the diff".into(),
        ));
    }
    Ok(SideContent::Bytes(bytes))
}

fn read_validated_index(
    project_root: &Path,
    expected: &Option<(TreeEntryRef, u64)>,
    deadline: Instant,
) -> std::result::Result<SideContent, PreviewDiffError> {
    let Some((entry, size)) = expected else {
        return Ok(SideContent::Absent);
    };
    if *size > MAX_DIFF_BYTES {
        return Ok(SideContent::TooLarge);
    }
    let bytes = git_ops::read_blob_with(project_root, &entry.oid, *size as usize, &[], deadline)
        .map_err(|error| PreviewDiffError::Unavailable(format!("{error:#}")))?;
    if bytes.len() as u64 != *size {
        return Err(PreviewDiffError::Unavailable(
            "Staged file changed while preparing the diff".into(),
        ));
    }
    Ok(SideContent::Bytes(bytes))
}

fn split_lines(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = text
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line).to_owned())
        .collect();
    if lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    lines
}

fn line_ops(old: &[String], new: &[String]) -> Option<Vec<Op>> {
    let m = old.len();
    let n = new.len();
    if (m + 1).saturating_mul(n + 1) > MAX_LCS_CELLS {
        return None;
    }
    let width = n + 1;
    let mut table = vec![0u32; (m + 1) * (n + 1)];
    for i in (0..m).rev() {
        for j in (0..n).rev() {
            table[i * width + j] = if old[i] == new[j] {
                table[(i + 1) * width + j + 1] + 1
            } else {
                table[(i + 1) * width + j].max(table[i * width + j + 1])
            };
        }
    }
    let mut ops = Vec::new();
    let (mut i, mut j) = (0usize, 0usize);
    while i < m && j < n {
        if old[i] == new[j] {
            ops.push(Op {
                kind: 0,
                old_line: Some(i as u64 + 1),
                new_line: Some(j as u64 + 1),
                text: old[i].clone(),
            });
            i += 1;
            j += 1;
        } else if table[(i + 1) * width + j] >= table[i * width + j + 1] {
            ops.push(Op {
                kind: 1,
                old_line: Some(i as u64 + 1),
                new_line: None,
                text: old[i].clone(),
            });
            i += 1;
        } else {
            ops.push(Op {
                kind: 2,
                old_line: None,
                new_line: Some(j as u64 + 1),
                text: new[j].clone(),
            });
            j += 1;
        }
    }
    while i < m {
        ops.push(Op {
            kind: 1,
            old_line: Some(i as u64 + 1),
            new_line: None,
            text: old[i].clone(),
        });
        i += 1;
    }
    while j < n {
        ops.push(Op {
            kind: 2,
            old_line: None,
            new_line: Some(j as u64 + 1),
            text: new[j].clone(),
        });
        j += 1;
    }
    Some(ops)
}

fn hunk_lines(ops: &[Op]) -> (Vec<PreviewDiffLine>, bool) {
    let mut included = vec![false; ops.len()];
    for (index, op) in ops.iter().enumerate() {
        if op.kind == 0 {
            continue;
        }
        let start = index.saturating_sub(CONTEXT_LINES);
        let end = (index + CONTEXT_LINES + 1).min(ops.len());
        for slot in &mut included[start..end] {
            *slot = true;
        }
    }
    let mut lines = Vec::new();
    let mut truncated = false;
    for (index, op) in ops.iter().enumerate() {
        if !included[index] {
            continue;
        }
        if lines.len() >= MAX_DIFF_LINES {
            truncated = true;
            break;
        }
        let kind = match op.kind {
            0 => "context",
            1 => "remove",
            _ => "add",
        };
        let mut text: String = op.text.chars().take(MAX_LINE_CHARS).collect();
        if op.text.chars().count() > MAX_LINE_CHARS {
            text.push('…');
        }
        lines.push(PreviewDiffLine {
            kind: kind.to_owned(),
            old_line: op.old_line,
            new_line: op.new_line,
            text,
        });
    }
    (lines, truncated)
}
