//! Candidate patch generation, filtering and validation.
//!
//! A dedicated temporary Git index is populated with the worktree contents so
//! the user's index is never touched. Patches are generated per file, which
//! keeps arguments bounded for any path name and gives the review UI bounded
//! per-file previews. Unsupported content (links, submodules, binary files,
//! type changes, oversized files or patches) is rejected before any patch can
//! be accepted for apply.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::git::{self, literal_pathspec, run_git_os, string_args, validate_commit_id};
use super::{
    is_link_metadata, sha256_hex, validate_relative_path, write_atomic, FileFingerprint,
    WorkspaceError,
};
use crate::delivery::Suite;

/// Maximum accepted unified diff size in bytes.
pub const MAX_PATCH_BYTES: usize = 2 * 1024 * 1024;
/// Maximum number of files a candidate may change.
pub const MAX_PATCH_FILES: usize = 200;
/// Maximum accepted size of a single candidate file.
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;
/// Maximum bytes of per-file diff shown in the review payload.
pub const MAX_FILE_DIFF_PREVIEW_BYTES: usize = 16 * 1024;
/// Maximum combined bytes of all per-file diff previews.
pub const MAX_TOTAL_DIFF_PREVIEW_BYTES: usize = 256 * 1024;
/// Hard cap on total changed paths including excluded ones.
const MAX_CHANGED_PATHS: usize = 5_000;

/// Limits applied while building a candidate patch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchOptions {
    pub max_patch_bytes: usize,
    pub max_files: usize,
    pub max_file_bytes: u64,
    pub max_file_diff_preview_bytes: usize,
    pub max_total_diff_preview_bytes: usize,
}

impl Default for PatchOptions {
    fn default() -> Self {
        Self {
            max_patch_bytes: MAX_PATCH_BYTES,
            max_files: MAX_PATCH_FILES,
            max_file_bytes: MAX_FILE_BYTES,
            max_file_diff_preview_bytes: MAX_FILE_DIFF_PREVIEW_BYTES,
            max_total_diff_preview_bytes: MAX_TOTAL_DIFF_PREVIEW_BYTES,
        }
    }
}

impl PatchOptions {
    /// Smaller limits for unit tests and constrained environments.
    #[cfg(test)]
    pub(crate) fn tiny() -> Self {
        Self {
            max_patch_bytes: 16 * 1024,
            max_files: 4,
            max_file_bytes: 4 * 1024,
            // Small enough to truncate ordinary one-line test diffs reliably.
            max_file_diff_preview_bytes: 128,
            max_total_diff_preview_bytes: 1024,
        }
    }
}

/// Status of one path relative to the base commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileStatus {
    Added,
    Modified,
    Deleted,
}

impl FileStatus {
    /// Stable lowercase label used in review payloads.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Modified => "modified",
            Self::Deleted => "deleted",
        }
    }
}

/// Why a changed path is omitted from the candidate patch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExclusionReason {
    NavoArtifact,
    Credential,
    GeneratedDependency,
}

/// One changed path excluded from the deliverable patch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExcludedPath {
    pub path: String,
    pub reason: ExclusionReason,
    /// True when the excluded file existed during testing and therefore makes
    /// the tested content differ from the delivered patch.
    pub affects_acceptance: bool,
}

/// One file in a candidate patch with a bounded diff preview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchFile {
    pub path: String,
    pub status: FileStatus,
    pub is_test: bool,
    pub additions: u64,
    pub deletions: u64,
    /// Bounded unified diff preview for this file.
    pub diff: String,
    pub diff_truncated: bool,
    /// Expected file content after applying this patch to the base tree.
    pub content_fingerprint: FileFingerprint,
}

/// In-memory patch product before it is stored on disk.
#[derive(Debug, Clone)]
pub struct PatchBuild {
    pub patch: Vec<u8>,
    pub reverse_patch: Vec<u8>,
    pub fingerprint: String,
    pub files: Vec<PatchFile>,
    pub excluded: Vec<ExcludedPath>,
}

/// Persisted candidate patch metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchRecord {
    pub fingerprint: String,
    pub base_commit: String,
    pub patch_path: PathBuf,
    pub patch_sha256: String,
    pub reverse_patch_path: PathBuf,
    pub reverse_patch_sha256: String,
    pub patch_bytes: usize,
    pub generated_at_ms: u64,
    pub files: Vec<PatchFile>,
    pub excluded: Vec<ExcludedPath>,
}

impl PatchRecord {
    /// Relative paths of changed test files, shown separately during review.
    pub fn test_changes(&self) -> Vec<String> {
        self.files
            .iter()
            .filter(|file| file.is_test)
            .map(|file| file.path.clone())
            .collect()
    }

    /// Exclusions that make the tested content differ from the patch.
    pub fn blocking_exclusions(&self) -> Vec<&ExcludedPath> {
        self.excluded
            .iter()
            .filter(|entry| entry.affects_acceptance)
            .collect()
    }

    pub fn has_blocking_exclusions(&self) -> bool {
        self.excluded.iter().any(|entry| entry.affects_acceptance)
    }

    pub fn file(&self, path: &str) -> Option<&PatchFile> {
        self.files.iter().find(|file| file.path == path)
    }

    /// Whether the candidate contains no diff at all.
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }
}

/// True when `path` matches the original-test protection rules of `suite`.
///
/// This mirrors the detection rules used by the delivery baseline so review
/// separates the same files that replay protection treats as tests.
pub fn is_protected_test_path(path: &str, suite: Suite) -> bool {
    let parts: Vec<&str> = path
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    let Some(name) = parts.last().copied() else {
        return false;
    };
    let in_dir = |dir: &str| parts[..parts.len().saturating_sub(1)].contains(&dir);
    match suite {
        Suite::Node => {
            let Some((stem, ext)) = name.rsplit_once('.') else {
                return false;
            };
            matches!(ext, "js" | "mjs" | "cjs" | "ts" | "mts" | "cts")
                && (in_dir("test")
                    || stem == "test"
                    || stem.starts_with("test-")
                    || stem.ends_with(".test")
                    || stem.ends_with("-test")
                    || stem.ends_with("_test"))
        }
        Suite::Python => name.starts_with("test") && name.ends_with(".py"),
        Suite::Cargo => in_dir("tests") && name.ends_with(".rs"),
    }
}

/// Exclusions always applied to candidate patches and local test baselines.
pub(crate) fn exclusion_for(path: &str) -> Option<(ExclusionReason, bool)> {
    let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    let name = *parts.last()?;
    if parts
        .iter()
        .any(|part| matches!(*part, ".agent-hub" | ".navo" | ".navo-workspace"))
        || name == ".navo-owner.json"
    {
        return Some((ExclusionReason::NavoArtifact, false));
    }
    if parts.iter().any(|part| {
        matches!(
            *part,
            "node_modules"
                | "target"
                | ".venv"
                | "venv"
                | "__pycache__"
                | ".pytest_cache"
                | ".mypy_cache"
                | ".tox"
                | ".next"
                | ".cache"
                | ".turbo"
        )
    }) {
        return Some((ExclusionReason::GeneratedDependency, true));
    }
    if is_credential_path(&parts) {
        return Some((ExclusionReason::Credential, true));
    }
    None
}

fn is_credential_path(parts: &[&str]) -> bool {
    let Some(name) = parts.last().copied() else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        ".npmrc" | ".netrc" | ".pypirc" | ".git-credentials" | "credentials" | "credentials.json"
    ) {
        return true;
    }
    if lower == ".env" || lower.starts_with(".env.") {
        return true;
    }
    if let Some((_, ext)) = lower.rsplit_once('.') {
        if matches!(ext, "pem" | "key" | "p12" | "pfx" | "jks" | "keystore") {
            return true;
        }
    }
    if matches!(
        lower.as_str(),
        "id_rsa" | "id_dsa" | "id_ecdsa" | "id_ed25519"
    ) {
        return true;
    }
    parts
        .iter()
        .any(|part| matches!(*part, ".ssh" | ".aws" | ".gnupg"))
}

/// Fingerprint of a candidate patch over its fixed base commit.
pub(crate) fn fingerprint_candidate_patch(base_commit: &str, patch: &[u8]) -> String {
    let mut hash = Sha256::new();
    hash.update(b"navo-candidate-patch-v1\0");
    hash.update(base_commit.as_bytes());
    hash.update([0]);
    hash.update(patch);
    format!("{:x}", hash.finalize())
}

/// Build the candidate patch for a worktree against `base_commit`.
///
/// `temp_root` must be an application-managed directory outside the project;
/// a disposable index file is created there. No file inside the project,
/// worktree or Git metadata is modified.
pub(crate) fn build_candidate_patch(
    worktree: &Path,
    base_commit: &str,
    temp_root: &Path,
    suite: Suite,
    options: &PatchOptions,
) -> Result<PatchBuild, WorkspaceError> {
    validate_commit_id(base_commit)?;
    std::fs::create_dir_all(temp_root)?;
    let index_dir = tempfile::Builder::new()
        .prefix("navo-index-")
        .tempdir_in(temp_root)
        .map_err(|err| {
            WorkspaceError::Internal(anyhow::anyhow!(
                "Cannot create temporary Git index directory: {err}"
            ))
        })?;
    // Git for Windows rejects verbatim `\\?\` paths, so pass an ordinary
    // drive or UNC path in GIT_INDEX_FILE.
    let index_path = git::git_path(&index_dir.path().join("index"));
    let envs = [("GIT_INDEX_FILE", index_path.as_os_str().to_os_string())];

    // Populate a private index with the base tree, then stage the worktree
    // contents into that same index. The user's index is never referenced.
    run_patch_git(
        worktree,
        &string_args(&["read-tree", base_commit]),
        &envs,
        "git read-tree",
    )?;
    // Test runners create cache and build output directories in the worktree.
    // Keep those transient outputs out of the private index so they are never
    // mistaken for candidate content or rejected for exceeding patch limits.
    let mut add_args = string_args(&["add", "-A", "--", "."]);
    for directory in [
        "target",
        "__pycache__",
        ".pytest_cache",
        ".mypy_cache",
        ".tox",
        ".next",
        ".cache",
        ".turbo",
    ] {
        add_args.push(OsString::from(format!(":(exclude,glob)**/{directory}/**")));
    }
    run_patch_git(worktree, &add_args, &envs, "git add")?;

    let changed_output = run_patch_git(
        worktree,
        &string_args(&[
            "diff",
            "--cached",
            "--name-only",
            "-z",
            "--no-renames",
            base_commit,
            "--",
            ".",
        ]),
        &envs,
        "git diff --name-only",
    )?;
    let mut changed_paths = Vec::new();
    for raw in split_nul(&changed_output.stdout) {
        let path = path_from_bytes(raw);
        validate_relative_path(&path)?;
        changed_paths.push(path);
    }
    changed_paths.sort();
    changed_paths.dedup();
    if changed_paths.len() > MAX_CHANGED_PATHS {
        return Err(WorkspaceError::unsupported(format!(
            "Candidate changed more than {MAX_CHANGED_PATHS} paths"
        )));
    }

    let mut included = Vec::new();
    let mut excluded = Vec::new();
    for path in changed_paths {
        match exclusion_for(&path) {
            Some((reason, affects_acceptance)) => excluded.push(ExcludedPath {
                path,
                reason,
                affects_acceptance,
            }),
            None => included.push(path),
        }
    }
    if included.len() > options.max_files {
        return Err(WorkspaceError::unsupported(format!(
            "Candidate patch touches {} files, above the limit of {}",
            included.len(),
            options.max_files
        )));
    }

    let included_set: BTreeSet<&str> = included.iter().map(String::as_str).collect();
    let candidate_modes = read_modes(worktree, &envs, false, base_commit, &included_set)?;
    let base_modes = read_modes(worktree, &envs, true, base_commit, &included_set)?;
    for path in &included {
        if let Some(mode) = candidate_modes.get(path) {
            validate_mode(path, mode)?;
        }
        if let Some(mode) = base_modes.get(path) {
            validate_mode(path, mode)?;
        }
        if let (Some(base_mode), Some(candidate_mode)) =
            (base_modes.get(path), candidate_modes.get(path))
        {
            if base_mode != candidate_mode {
                // Content fingerprints cannot distinguish mode-only changes,
                // which would make crash recovery and undo checks ambiguous.
                return Err(WorkspaceError::unsupported(format!(
                    "Unsupported file mode change in candidate: {path}"
                )));
            }
        }
        validate_worktree_entry(worktree, path, options.max_file_bytes)?;
    }

    let statuses = read_name_status(worktree, &envs, base_commit, &included_set)?;
    let numstats = read_numstat(worktree, &envs, base_commit, &included_set)?;

    let mut patch = Vec::new();
    let mut reverse_patch = Vec::new();
    let mut files = Vec::with_capacity(included.len());
    let mut preview_left = options.max_total_diff_preview_bytes;

    for path in included {
        let status = statuses.get(&path).copied().ok_or_else(|| {
            WorkspaceError::Internal(anyhow::anyhow!(
                "Missing diff status for changed path {path}"
            ))
        })?;
        let (additions, deletions) = numstats.get(&path).copied().unwrap_or((0, 0));
        let content_fingerprint = FileFingerprint::read(worktree, &path)?;
        match status {
            FileStatus::Deleted => {
                if content_fingerprint.exists {
                    return Err(WorkspaceError::Internal(anyhow::anyhow!(
                        "Deleted candidate path still exists: {path}"
                    )));
                }
            }
            FileStatus::Added | FileStatus::Modified => {
                if !content_fingerprint.exists {
                    return Err(WorkspaceError::Internal(anyhow::anyhow!(
                        "Candidate path is missing: {path}"
                    )));
                }
            }
        }

        let forward = run_patch_git(
            worktree,
            &diff_args(base_commit, &path, false),
            &envs,
            "git diff",
        )?;
        if looks_binary(&forward.stdout) {
            return Err(WorkspaceError::unsupported(format!(
                "Unsupported binary file in candidate: {path}"
            )));
        }
        if patch.len() + forward.stdout.len() > options.max_patch_bytes {
            return Err(WorkspaceError::unsupported(format!(
                "Candidate patch exceeds the size limit of {} bytes",
                options.max_patch_bytes
            )));
        }
        patch.extend_from_slice(&forward.stdout);

        let reverse = run_patch_git(
            worktree,
            &diff_args(base_commit, &path, true),
            &envs,
            "git diff --reverse",
        )?;
        reverse_patch.extend_from_slice(&reverse.stdout);

        let full_text = String::from_utf8_lossy(&forward.stdout);
        let (preview, truncated) = bounded_preview(
            &full_text,
            options.max_file_diff_preview_bytes.min(preview_left),
        );
        preview_left = preview_left.saturating_sub(preview.len());
        let hidden = truncated || full_text.len() > preview.len();
        files.push(PatchFile {
            path: path.clone(),
            status,
            is_test: is_protected_test_path(&path, suite),
            additions,
            deletions,
            diff: preview,
            diff_truncated: hidden,
            content_fingerprint,
        });
    }

    if reverse_patch.len() > options.max_patch_bytes {
        return Err(WorkspaceError::unsupported(format!(
            "Candidate reverse patch exceeds the size limit of {} bytes",
            options.max_patch_bytes
        )));
    }
    let fingerprint = fingerprint_candidate_patch(base_commit, &patch);
    Ok(PatchBuild {
        patch,
        reverse_patch,
        fingerprint,
        files,
        excluded,
    })
}

/// Persist patch artifacts and return the journal record.
pub(crate) fn store_patch(
    build: &PatchBuild,
    artifact_dir: &Path,
    base_commit: &str,
    generated_at_ms: u64,
) -> Result<PatchRecord, WorkspaceError> {
    // Persist ordinary drive or UNC paths so later Git calls and crash
    // recovery never hand a verbatim Windows path to Git.
    let artifact_dir = git::git_path(artifact_dir);
    let patch_path = artifact_dir.join("candidate.patch");
    let reverse_patch_path = artifact_dir.join("reverse.patch");
    write_atomic(&patch_path, &build.patch)?;
    write_atomic(&reverse_patch_path, &build.reverse_patch)?;
    Ok(PatchRecord {
        fingerprint: build.fingerprint.clone(),
        base_commit: base_commit.to_owned(),
        patch_path,
        patch_sha256: sha256_hex(&build.patch),
        reverse_patch_path,
        reverse_patch_sha256: sha256_hex(&build.reverse_patch),
        patch_bytes: build.patch.len(),
        generated_at_ms,
        files: build.files.clone(),
        excluded: build.excluded.clone(),
    })
}

/// Read a stored patch after verifying its persisted digest.
pub(crate) fn read_verified_patch(
    path: &Path,
    expected_sha256: &str,
) -> Result<Vec<u8>, WorkspaceError> {
    let bytes = std::fs::read(path).map_err(|err| {
        WorkspaceError::Conflict(format!(
            "Candidate patch data is unavailable at {}: {err}",
            path.display()
        ))
    })?;
    if sha256_hex(&bytes) != expected_sha256 {
        return Err(WorkspaceError::Conflict(
            "Candidate patch data does not match its recorded fingerprint".into(),
        ));
    }
    Ok(bytes)
}

fn run_patch_git(
    cwd: &Path,
    args: &[OsString],
    envs: &[(&str, OsString)],
    context: &str,
) -> Result<git::GitOutput, WorkspaceError> {
    let output = run_git_os(cwd, args, envs)?;
    if output.success {
        Ok(output)
    } else {
        Err(WorkspaceError::Internal(anyhow::anyhow!(
            "{context} failed: {}",
            output.stderr_text()
        )))
    }
}

fn split_nul(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes
        .split(|byte| *byte == 0)
        .filter(|part| !part.is_empty())
}

fn path_from_bytes(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn diff_args(base_commit: &str, path: &str, reverse: bool) -> Vec<OsString> {
    let mut args = vec![OsString::from("diff"), OsString::from("--cached")];
    if reverse {
        args.push(OsString::from("-R"));
    }
    for flag in [
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--no-renames",
        "--full-index",
    ] {
        args.push(OsString::from(flag));
    }
    args.push(OsString::from(base_commit));
    args.push(OsString::from("--"));
    args.push(literal_pathspec(path));
    args
}

fn read_modes(
    cwd: &Path,
    envs: &[(&str, OsString)],
    from_tree: bool,
    base_commit: &str,
    wanted: &BTreeSet<&str>,
) -> Result<BTreeMap<String, String>, WorkspaceError> {
    let args = if from_tree {
        let mut args = vec![
            OsString::from("ls-tree"),
            OsString::from("-r"),
            OsString::from("-z"),
            OsString::from(base_commit),
        ];
        args.push(OsString::from("--"));
        args.push(OsString::from("."));
        args
    } else {
        vec![
            OsString::from("ls-files"),
            OsString::from("--stage"),
            OsString::from("-z"),
        ]
    };
    let context = if from_tree {
        "git ls-tree"
    } else {
        "git ls-files --stage"
    };
    let output = run_patch_git(cwd, &args, envs, context)?;
    let mut modes = BTreeMap::new();
    for entry in split_nul(&output.stdout) {
        let Some(tab) = entry.iter().position(|byte| *byte == b'\t') else {
            continue;
        };
        let path = path_from_bytes(&entry[tab + 1..]);
        if !wanted.contains(path.as_str()) {
            continue;
        }
        let head = String::from_utf8_lossy(&entry[..tab]);
        let mode = head.split_whitespace().next().unwrap_or("").to_owned();
        modes.insert(path, mode);
    }
    Ok(modes)
}

/// Reject file modes that the patch engine does not support.
pub(crate) fn validate_mode(path: &str, mode: &str) -> Result<(), WorkspaceError> {
    match mode {
        "100644" | "100755" => Ok(()),
        "120000" => Err(WorkspaceError::unsupported(format!(
            "Unsupported symbolic link in candidate: {path}"
        ))),
        "160000" => Err(WorkspaceError::unsupported(format!(
            "Unsupported submodule in candidate: {path}"
        ))),
        other => Err(WorkspaceError::unsupported(format!(
            "Unsupported file mode {other} for {path}"
        ))),
    }
}

fn validate_worktree_entry(
    root: &Path,
    path: &str,
    max_file_bytes: u64,
) -> Result<(), WorkspaceError> {
    let target = root.join(path);
    let meta = match std::fs::symlink_metadata(&target) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            return Err(WorkspaceError::Internal(anyhow::anyhow!(
                "Cannot inspect candidate path {path}: {err}"
            )));
        }
    };
    if is_link_metadata(&meta) {
        return Err(WorkspaceError::unsupported(format!(
            "Unsupported symbolic link in candidate: {path}"
        )));
    }
    if !meta.is_file() {
        return Err(WorkspaceError::unsupported(format!(
            "Unsupported non-file path in candidate: {path}"
        )));
    }
    if meta.len() > max_file_bytes {
        return Err(WorkspaceError::unsupported(format!(
            "Candidate file {path} exceeds the size limit of {max_file_bytes} bytes"
        )));
    }
    Ok(())
}

fn read_name_status(
    cwd: &Path,
    envs: &[(&str, OsString)],
    base_commit: &str,
    wanted: &BTreeSet<&str>,
) -> Result<BTreeMap<String, FileStatus>, WorkspaceError> {
    let output = run_patch_git(
        cwd,
        &string_args(&[
            "diff",
            "--cached",
            "--name-status",
            "-z",
            "--no-renames",
            base_commit,
            "--",
            ".",
        ]),
        envs,
        "git diff --name-status",
    )?;
    let tokens: Vec<&[u8]> = split_nul(&output.stdout).collect();
    let mut statuses = BTreeMap::new();
    let mut index = 0;
    while index < tokens.len() {
        let token = tokens[index];
        let (status_bytes, path_bytes, advance) =
            if let Some(tab) = token.iter().position(|byte| *byte == b'\t') {
                (&token[..tab], &token[tab + 1..], 1)
            } else {
                let Some(next) = tokens.get(index + 1) else {
                    break;
                };
                (token, *next, 2)
            };
        let status_text = String::from_utf8_lossy(status_bytes);
        let path = path_from_bytes(path_bytes);
        index += advance;
        if !wanted.contains(path.as_str()) {
            continue;
        }
        let file_status = decode_status(&path, &status_text)?;
        statuses.insert(path, file_status);
    }
    Ok(statuses)
}

fn decode_status(path: &str, status: &str) -> Result<FileStatus, WorkspaceError> {
    let mut chars = status.chars();
    match chars.next() {
        Some('A') => Ok(FileStatus::Added),
        Some('M') => Ok(FileStatus::Modified),
        Some('D') => Ok(FileStatus::Deleted),
        Some('T') => Err(WorkspaceError::unsupported(format!(
            "Unsupported file type change in candidate: {path}"
        ))),
        Some('R') | Some('C') => Err(WorkspaceError::unsupported(format!(
            "Unsupported rename or copy in candidate: {path}"
        ))),
        _ => Err(WorkspaceError::unsupported(format!(
            "Unsupported diff status {status} for {path}"
        ))),
    }
}

fn read_numstat(
    cwd: &Path,
    envs: &[(&str, OsString)],
    base_commit: &str,
    wanted: &BTreeSet<&str>,
) -> Result<BTreeMap<String, (u64, u64)>, WorkspaceError> {
    let output = run_patch_git(
        cwd,
        &string_args(&[
            "diff",
            "--cached",
            "--numstat",
            "-z",
            "--no-renames",
            base_commit,
            "--",
            ".",
        ]),
        envs,
        "git diff --numstat",
    )?;
    let mut stats = BTreeMap::new();
    for entry in split_nul(&output.stdout) {
        let Some(first) = entry.iter().position(|byte| *byte == b'\t') else {
            continue;
        };
        let rest = &entry[first + 1..];
        let Some(second) = rest.iter().position(|byte| *byte == b'\t') else {
            continue;
        };
        let additions = &entry[..first];
        let deletions = &rest[..second];
        let path = path_from_bytes(&rest[second + 1..]);
        if !wanted.contains(path.as_str()) {
            continue;
        }
        if additions == b"-" || deletions == b"-" {
            return Err(WorkspaceError::unsupported(format!(
                "Unsupported binary file in candidate: {path}"
            )));
        }
        let adds = std::str::from_utf8(additions)
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .ok_or_else(|| {
                WorkspaceError::Internal(anyhow::anyhow!("Invalid numstat entry for {path}"))
            })?;
        let dels = std::str::from_utf8(deletions)
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .ok_or_else(|| {
                WorkspaceError::Internal(anyhow::anyhow!("Invalid numstat entry for {path}"))
            })?;
        stats.insert(path, (adds, dels));
    }
    Ok(stats)
}

fn looks_binary(patch: &[u8]) -> bool {
    if patch.starts_with(b"GIT binary patch") {
        return true;
    }
    patch
        .split(|byte| *byte == b'\n')
        .any(|line| line.starts_with(b"Binary files ") || line.starts_with(b"GIT binary patch"))
}

#[cfg(test)]
fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

/// Bound a UTF-8 preview to at most `limit` bytes without splitting a character.
fn bounded_preview(text: &str, limit: usize) -> (String, bool) {
    if text.len() <= limit {
        return (text.to_owned(), false);
    }
    let mut end = limit;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].to_owned(), true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;

    fn git(cwd: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(cwd)
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .expect("git should run");
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    fn init_repo(dir: &Path) -> String {
        git(dir, &["init", "-q", "-b", "main"]);
        git(dir, &["config", "user.name", "Test"]);
        git(dir, &["config", "user.email", "test@example.com"]);
        git(dir, &["config", "commit.gpgsign", "false"]);
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::create_dir_all(dir.join("test")).unwrap();
        fs::write(dir.join("src").join("lib.js"), "export const a = 1;\n").unwrap();
        fs::write(dir.join("src").join("remove.js"), "remove me\n").unwrap();
        fs::write(dir.join("test").join("lib.test.js"), "assert(1);\n").unwrap();
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-q", "-m", "initial"]);
        git(dir, &["rev-parse", "HEAD"])
    }

    fn build(
        repo: &Path,
        head: &str,
        options: &PatchOptions,
    ) -> Result<PatchBuild, WorkspaceError> {
        let temp = tempfile::tempdir().unwrap();
        build_candidate_patch(repo, head, temp.path(), Suite::Node, options)
    }

    #[test]
    fn detects_protected_test_files_for_each_suite() {
        for path in ["test/a.js", "lib/test-sum.mjs", "a.test.cjs", "a_test.js"] {
            assert!(is_protected_test_path(path, Suite::Node));
        }
        assert!(!is_protected_test_path("src/testing.js", Suite::Node));
        assert!(is_protected_test_path("pkg/test_api.py", Suite::Python));
        assert!(is_protected_test_path("crate/tests/api.rs", Suite::Cargo));
        assert!(!is_protected_test_path("crate/src/lib.rs", Suite::Cargo));
    }

    #[test]
    fn classifies_navo_credential_and_dependency_exclusions() {
        let navo = exclusion_for(".agent-hub/runs/run.log").unwrap();
        assert_eq!(navo.0, ExclusionReason::NavoArtifact);
        assert!(!navo.1);
        for path in [
            ".env",
            "config/.env.local",
            "node_modules/pkg/index.js",
            "target/debug/a",
        ] {
            let (_, affects) = exclusion_for(path).unwrap();
            assert!(affects, "{path} should affect acceptance");
        }
        assert!(exclusion_for("src/lib.rs").is_none());
    }

    #[test]
    fn builds_add_modify_delete_patch_and_bounds_previews() {
        let repo = tempfile::tempdir().unwrap();
        let head = init_repo(repo.path());
        fs::write(
            repo.path().join("src").join("lib.js"),
            "export const a = 2;\n",
        )
        .unwrap();
        fs::remove_file(repo.path().join("src").join("remove.js")).unwrap();
        fs::write(
            repo.path().join("src").join("new \u{4e2d}\u{6587}.js"),
            "export const b = 3;\n",
        )
        .unwrap();
        fs::write(repo.path().join("test").join("lib.test.js"), "assert(2);\n").unwrap();

        let options = PatchOptions::default();
        let built = build(repo.path(), &head, &options).unwrap();
        assert_eq!(built.files.len(), 4);
        let status = |path: &str| {
            built
                .files
                .iter()
                .find(|file| file.path == path)
                .map(|file| file.status)
        };
        assert_eq!(status("src/lib.js"), Some(FileStatus::Modified));
        assert_eq!(status("src/remove.js"), Some(FileStatus::Deleted));
        assert_eq!(
            status("src/new \u{4e2d}\u{6587}.js"),
            Some(FileStatus::Added)
        );
        assert_eq!(status("test/lib.test.js"), Some(FileStatus::Modified));
        let test_file = built
            .files
            .iter()
            .find(|file| file.path == "test/lib.test.js")
            .unwrap();
        assert!(test_file.is_test);
        assert!(built
            .patch
            .windows(b"new \xe4\xb8\xad\xe6\x96\x87.js".len())
            .any(|w| w == "new \u{4e2d}\u{6587}.js".as_bytes()));
        assert!(!built.reverse_patch.is_empty());
        assert_eq!(
            built.fingerprint,
            fingerprint_candidate_patch(&head, &built.patch)
        );

        let tiny = build(repo.path(), &head, &PatchOptions::tiny()).unwrap();
        assert!(tiny.files.iter().any(|file| file.diff_truncated));
        for file in &tiny.files {
            assert!(file.diff.len() <= PatchOptions::tiny().max_file_diff_preview_bytes);
        }
    }

    #[test]
    fn excludes_credentials_dependencies_and_navo_artifacts() {
        let repo = tempfile::tempdir().unwrap();
        let head = init_repo(repo.path());
        fs::write(
            repo.path().join("src").join("lib.js"),
            "export const a = 9;\n",
        )
        .unwrap();
        fs::write(repo.path().join(".env"), "TOKEN=secret\n").unwrap();
        fs::create_dir_all(repo.path().join("node_modules").join("pkg")).unwrap();
        fs::write(
            repo.path()
                .join("node_modules")
                .join("pkg")
                .join("index.js"),
            "generated\n",
        )
        .unwrap();
        fs::create_dir_all(repo.path().join(".agent-hub").join("runs")).unwrap();
        fs::write(
            repo.path().join(".agent-hub").join("runs").join("log.txt"),
            "navo\n",
        )
        .unwrap();

        let built = build(repo.path(), &head, &PatchOptions::default()).unwrap();
        assert_eq!(built.files.len(), 1);
        assert_eq!(built.files[0].path, "src/lib.js");
        assert_eq!(built.excluded.len(), 3);
        let excluded = |path: &str| {
            built
                .excluded
                .iter()
                .find(|entry| entry.path == path)
                .unwrap()
        };
        assert_eq!(excluded(".env").reason, ExclusionReason::Credential);
        assert!(excluded(".env").affects_acceptance);
        assert_eq!(
            excluded("node_modules/pkg/index.js").reason,
            ExclusionReason::GeneratedDependency
        );
        assert!(excluded("node_modules/pkg/index.js").affects_acceptance);
        assert_eq!(
            excluded(".agent-hub/runs/log.txt").reason,
            ExclusionReason::NavoArtifact
        );
        assert!(!excluded(".agent-hub/runs/log.txt").affects_acceptance);
        assert!(!contains_bytes(&built.patch, b"node_modules"));
        assert!(!contains_bytes(&built.patch, b"TOKEN=secret"));
    }

    #[test]
    fn rejects_binary_files_and_unsupported_modes() {
        let repo = tempfile::tempdir().unwrap();
        let head = init_repo(repo.path());
        fs::write(
            repo.path().join("src").join("blob.bin"),
            [0u8, 1, 2, 3, 0, 255],
        )
        .unwrap();
        let err = build(repo.path(), &head, &PatchOptions::default()).unwrap_err();
        assert!(err.to_string().to_lowercase().contains("binary"), "{err}");

        assert!(validate_mode("link", "120000").is_err());
        assert!(validate_mode("sub", "160000").is_err());
        assert!(validate_mode("src/lib.js", "100644").is_ok());
        assert!(validate_mode("src/run.sh", "100755").is_ok());
    }

    #[test]
    fn rejects_oversized_patches_and_too_many_files() {
        let repo = tempfile::tempdir().unwrap();
        let head = init_repo(repo.path());
        let mut options = PatchOptions::tiny();
        options.max_file_bytes = 16;
        fs::write(
            repo.path().join("src").join("lib.js"),
            format!("export const a = \"{}\";\n", "x".repeat(200)),
        )
        .unwrap();
        let err = build(repo.path(), &head, &options).unwrap_err();
        assert!(
            err.to_string().to_lowercase().contains("size limit"),
            "{err}"
        );

        let repo2 = tempfile::tempdir().unwrap();
        let head2 = init_repo(repo2.path());
        let mut options2 = PatchOptions::tiny();
        options2.max_files = 1;
        fs::write(repo2.path().join("src").join("lib.js"), "changed\n").unwrap();
        fs::write(repo2.path().join("src").join("extra.js"), "new\n").unwrap();
        let err = build(repo2.path(), &head2, &options2).unwrap_err();
        assert!(err.to_string().contains("above the limit"), "{err}");
    }

    #[test]
    fn stores_patch_artifacts_with_matching_digests() {
        let repo = tempfile::tempdir().unwrap();
        let head = init_repo(repo.path());
        fs::write(
            repo.path().join("src").join("lib.js"),
            "export const a = 5;\n",
        )
        .unwrap();
        let built = build(repo.path(), &head, &PatchOptions::default()).unwrap();
        let artifacts = tempfile::tempdir().unwrap();
        let record = store_patch(&built, artifacts.path(), &head, 123).unwrap();
        assert_eq!(record.fingerprint, built.fingerprint);
        assert_eq!(record.test_changes(), Vec::<String>::new());
        assert_eq!(
            read_verified_patch(&record.patch_path, &record.patch_sha256).unwrap(),
            built.patch
        );
        assert_eq!(
            read_verified_patch(&record.reverse_patch_path, &record.reverse_patch_sha256).unwrap(),
            built.reverse_patch
        );
        assert!(read_verified_patch(&record.patch_path, "bad").is_err());
    }

    fn verbatim_path(path: &Path) -> PathBuf {
        #[cfg(windows)]
        {
            let text = path.display().to_string();
            if text.starts_with(r"\\?\") {
                return PathBuf::from(text);
            }
            PathBuf::from(format!(r"\\?\{text}"))
        }
        #[cfg(not(windows))]
        {
            path.to_path_buf()
        }
    }

    #[test]
    fn builds_and_stores_patches_with_verbatim_paths() {
        let repo = tempfile::tempdir().unwrap();
        let head = init_repo(repo.path());
        fs::write(
            repo.path().join("src").join("lib.js"),
            "export const a = 7;\n",
        )
        .unwrap();
        let temp = tempfile::tempdir().unwrap();
        let built = build_candidate_patch(
            &verbatim_path(repo.path()),
            &head,
            &verbatim_path(temp.path()),
            Suite::Node,
            &PatchOptions::default(),
        )
        .unwrap();
        assert_eq!(built.files.len(), 1);
        assert_eq!(built.files[0].path, "src/lib.js");

        let artifacts = tempfile::tempdir().unwrap();
        let record = store_patch(&built, &verbatim_path(artifacts.path()), &head, 7).unwrap();
        #[cfg(windows)]
        {
            let patch_text = record.patch_path.display().to_string();
            let reverse_text = record.reverse_patch_path.display().to_string();
            assert!(!patch_text.starts_with(r"\\?\"), "{patch_text}");
            assert!(!reverse_text.starts_with(r"\\?\"), "{reverse_text}");
        }
        assert_eq!(
            read_verified_patch(&record.patch_path, &record.patch_sha256).unwrap(),
            built.patch
        );
    }
}
