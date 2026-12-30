//! Safe path validation and file approval for API patch tasks.

use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};

use super::ApprovedFile;
use crate::workspace::{is_link_metadata, patch::exclusion_for, ExclusionReason};

/// Maximum number of files approved for one API patch task.
pub(super) const MAX_APPROVED_FILES: usize = 32;
/// Maximum size of one approved text file.
pub(super) const MAX_FILE_BYTES: usize = 1024 * 1024;
/// Maximum combined size of all approved files.
pub(super) const MAX_TOTAL_APPROVED_BYTES: usize = 2 * 1024 * 1024;
/// Maximum accepted relative path length.
pub(super) const MAX_PATH_BYTES: usize = 512;

/// Lowercase hexadecimal SHA-256 digest.
pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    let mut hash = Sha256::new();
    hash.update(bytes);
    format!("{:x}", hash.finalize())
}

/// Normalize a normalized relative path for duplicate target detection.
///
/// Windows resolves paths case-insensitively, so selections that differ only
/// by casing refer to the same file and must be rejected as duplicates.
pub(super) fn path_key(path: &str) -> String {
    if cfg!(windows) {
        path.to_lowercase()
    } else {
        path.to_owned()
    }
}

/// Validate and normalize a project-relative path using `/` separators.
///
/// The returned path never contains `.` or `..` components, drive prefixes,
/// alternate data streams, backslashes, Git metadata or Navo artifacts.
pub(super) fn normalize_relative_path(raw: &str) -> Result<String> {
    if raw.is_empty() {
        bail!("Selected file path must not be empty");
    }
    if raw.len() > MAX_PATH_BYTES {
        bail!("Selected file path is too long");
    }
    if raw.contains('\0') {
        bail!("Selected file path contains a null character");
    }
    if raw.contains('\\') {
        bail!("Selected file paths must use '/' separators");
    }
    if raw.starts_with('/') {
        bail!("Selected file path must be relative to the project");
    }
    let mut parts = Vec::new();
    for part in raw.split('/') {
        if part.is_empty() {
            bail!("Selected file path contains an empty component");
        }
        if part == "." || part == ".." {
            bail!("Selected file path contains an unsupported component");
        }
        if part.chars().any(|ch| ch == ':' || ch.is_control()) {
            bail!("Selected file path contains an unsupported character");
        }
        if part.eq_ignore_ascii_case(".git") {
            bail!("Git metadata files cannot be selected");
        }
        parts.push(part);
    }
    if parts.is_empty() {
        bail!("Selected file path must not be empty");
    }
    let normalized = parts.join("/");
    if let Some((reason, _)) = exclusion_for(&normalized) {
        let label = match reason {
            ExclusionReason::Credential => "credential or secret file",
            ExclusionReason::GeneratedDependency => "generated dependency directory",
            ExclusionReason::NavoArtifact => "Navo workspace artifact",
        };
        bail!("Selected file is excluded ({label}): {normalized}");
    }
    Ok(normalized)
}

/// Canonical project root, rejecting missing or non-directory roots.
pub(super) fn canonical_root(root: &Path) -> Result<PathBuf> {
    let canonical = std::fs::canonicalize(root).context("Project root is unavailable")?;
    if !canonical.is_dir() {
        bail!("Project root is not a directory");
    }
    Ok(canonical)
}

/// Validate every existing component below `root` and return the target path.
///
/// Intermediate links and junctions are rejected before the target is read.
/// The final canonical path must stay inside the canonical project root.
pub(super) fn checked_target(
    root: &Path,
    root_canonical: &Path,
    normalized: &str,
) -> Result<PathBuf> {
    let parts: Vec<&str> = normalized.split('/').collect();
    let mut cursor = root.to_path_buf();
    for (index, part) in parts.iter().enumerate() {
        cursor.push(part);
        let meta = match std::fs::symlink_metadata(&cursor) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                bail!("Selected file not found: {normalized}");
            }
            Err(err) => {
                bail!("Cannot inspect selected file {normalized}: {err}");
            }
        };
        if is_link_metadata(&meta) {
            bail!("Linked paths are not allowed: {normalized}");
        }
        let last = index + 1 == parts.len();
        if last {
            if !meta.is_file() {
                bail!("Selected path is not a regular file: {normalized}");
            }
        } else if !meta.is_dir() {
            bail!("Selected path is not a file: {normalized}");
        }
    }
    let canonical = std::fs::canonicalize(&cursor)
        .with_context(|| format!("Cannot resolve selected file {normalized}"))?;
    if !canonical.starts_with(root_canonical) {
        bail!("Selected file resolves outside the project: {normalized}");
    }
    Ok(cursor)
}

/// Read and digest one validated file.
pub(super) fn approve_one(root: &Path, normalized: &str) -> Result<ApprovedFile> {
    let root_canonical = canonical_root(root)?;
    let target = checked_target(root, &root_canonical, normalized)?;
    let meta = std::fs::symlink_metadata(&target)
        .with_context(|| format!("Cannot inspect selected file {normalized}"))?;
    if meta.len() > MAX_FILE_BYTES as u64 {
        bail!("Selected file {normalized} exceeds the size limit of {MAX_FILE_BYTES} bytes");
    }
    let mut bytes = Vec::new();
    let file = std::fs::File::open(&target)
        .with_context(|| format!("Cannot read selected file {normalized}"))?;
    file.take(MAX_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("Cannot read selected file {normalized}"))?;
    if bytes.len() > MAX_FILE_BYTES {
        bail!("Selected file {normalized} exceeds the size limit of {MAX_FILE_BYTES} bytes");
    }
    if bytes.contains(&0) {
        bail!("Selected file is not UTF-8 text: {normalized}");
    }
    let content = String::from_utf8(bytes)
        .map_err(|_| anyhow::anyhow!("Selected file is not UTF-8 text: {normalized}"))?;
    if crate::delivery::context::contains_credentials_in_file(normalized, &content) {
        bail!(
            "Selected file {normalized} contains likely credentials and cannot be sent to a model"
        );
    }
    let sha256 = sha256_hex(content.as_bytes());
    Ok(ApprovedFile {
        path: normalized.to_owned(),
        sha256,
        content,
    })
}

/// Enforce combined content bounds after approving every selected file.
pub(super) fn check_approved_limits(files: &[ApprovedFile]) -> Result<()> {
    let total: usize = files.iter().map(|file| file.content.len()).sum();
    if total > MAX_TOTAL_APPROVED_BYTES {
        bail!("Selected files exceed the combined limit of {MAX_TOTAL_APPROVED_BYTES} bytes");
    }
    Ok(())
}
