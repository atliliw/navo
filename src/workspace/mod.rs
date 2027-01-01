//! Isolated Git workspaces and reviewable candidate patches (P0-01 and P0-02).
//!
//! The engine separates a project's stable identity (history, memory and
//! original tests) from the directory where an agent and its test commands run.
//! Isolated runs use a detached Git worktree created from the recorded base
//! commit in an application-managed directory outside the project. Every
//! lifecycle transition, candidate fingerprint, acceptance decision and
//! file-writing operation is persisted to a journal so crashes can be
//! reconciled and stale approvals are rejected.
//!
//! Integration notes:
//! - Call [`WorkspaceManager::recover`] during startup before serving requests.
//! - Call [`WorkspaceManager::preview_isolation`] before starting a task and
//!   [`inspect_uncommitted_tests`] before isolating when uncommitted test
//!   changes exist.
//! - A failed isolation attempt must never fall back to the user's working
//!   directory. Only local checks should be offered.
//! - Worktrees isolate file changes, not Git hooks, commands or network access.

use std::fmt;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

mod engine;
pub mod evidence;
pub mod git;
pub mod journal;
pub mod lifecycle;
pub(crate) mod local_snapshot;
pub mod patch;
pub mod service;

pub use evidence::{
    apply_blocking_reasons, baseline_identity_root, evaluate_acceptance,
    evaluate_acceptance_with_verification, evidence_allows_apply, inspect_uncommitted_tests,
    stable_project_identity, AcceptanceEvidence, AcceptanceInput, AcceptanceVerdict,
    BaselineChoice, BaselineDecision, TestChange, UncommittedTestCheck,
};
pub use git::{
    discover_repository, is_git_available, list_worktrees, local_changes, RepositoryInfo,
    StatusSummary,
};
pub use journal::{
    AppliedFile, AppliedRecord, JournalStore, ManualInspection, PendingOperation, RecheckRecord,
    WorkspaceJournal, JOURNAL_VERSION,
};
pub use lifecycle::{LifecycleState, RecoveryOutcome, RecoveryReport, StateMachine};
pub use patch::{
    is_protected_test_path, ExcludedPath, ExclusionReason, FileStatus, PatchBuild, PatchFile,
    PatchOptions, PatchRecord,
};
pub use service::{
    ApplyOutcome, ApplyRequest, CreateRequest, DiscardOutcome, IsolatedWorkspace, IsolationPreview,
    RecheckLookup, RecheckTarget, UndoOutcome, UndoRequest, WorkspaceChanges, WorkspaceFileChange,
    WorkspaceManager,
};

/// Stable project identity, execution directory and base commit for one run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunWorkspace {
    /// Stable history, memory and original-test identity of the project.
    pub project: PathBuf,
    /// Working directory used by the agent and test commands.
    pub execution: PathBuf,
    /// Commit whose tree is checked out in the isolated worktree.
    pub base_commit: String,
    /// Server-generated identifier that owns the isolated worktree and journal.
    #[serde(with = "uuid_serde")]
    pub candidate_id: Uuid,
}

/// Serialize a `Uuid` as a string without requiring the crate's serde feature.
pub(crate) mod uuid_serde {
    use serde::{Deserialize, Deserializer, Serializer};
    use uuid::Uuid;

    pub fn serialize<S: Serializer>(value: &Uuid, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&value.to_string())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Uuid, D::Error> {
        let text = String::deserialize(deserializer)?;
        Uuid::parse_str(&text).map_err(serde::de::Error::custom)
    }
}

/// Serialize an optional `Uuid` as an optional string.
pub(crate) mod option_uuid_serde {
    use serde::{Deserialize, Deserializer, Serializer};
    use uuid::Uuid;

    pub fn serialize<S: Serializer>(
        value: &Option<Uuid>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(id) => serializer.serialize_some(&id.to_string()),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Uuid>, D::Error> {
        let text = Option::<String>::deserialize(deserializer)?;
        match text {
            Some(text) => Uuid::parse_str(&text)
                .map(Some)
                .map_err(serde::de::Error::custom),
            None => Ok(None),
        }
    }
}

/// Execution limits shared with the budget layer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunLimits {
    pub max_seconds: u64,
    pub max_agent_calls: u32,
    pub max_reported_tokens: Option<u64>,
}

/// Fingerprint of a regular file, or the explicit absence of that file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileFingerprint {
    pub exists: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
}

impl FileFingerprint {
    /// Fingerprint used for a path that does not exist.
    pub fn absent() -> Self {
        Self {
            exists: false,
            sha256: None,
            size: None,
        }
    }

    /// Fingerprint of an in-memory byte slice.
    pub fn from_bytes(bytes: &[u8]) -> Self {
        Self {
            exists: true,
            sha256: Some(sha256_hex(bytes)),
            size: Some(bytes.len() as u64),
        }
    }

    /// Read and fingerprint a path under `root`.
    ///
    /// Links and directories are rejected because applying, undoing and
    /// reconciling patches only supports regular files.
    pub fn read(root: &Path, relative: &str) -> Result<Self, WorkspaceError> {
        validate_relative_path(relative)?;
        let target = root.join(relative);
        let meta = match std::fs::symlink_metadata(&target) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::absent());
            }
            Err(err) => {
                return Err(WorkspaceError::Internal(anyhow::anyhow!(
                    "cannot inspect {}: {err}",
                    target.display()
                )));
            }
        };
        if is_link_metadata(&meta) {
            return Err(WorkspaceError::Unsupported(format!(
                "Unsupported link at {}",
                relative
            )));
        }
        if !meta.is_file() {
            return Err(WorkspaceError::Unsupported(format!(
                "Unsupported non-file path at {}",
                relative
            )));
        }
        let mut bytes = Vec::new();
        std::fs::File::open(&target)
            .and_then(|mut file| file.by_ref().read_to_end(&mut bytes))
            .map_err(|err| {
                WorkspaceError::Internal(anyhow::anyhow!("cannot read {}: {err}", target.display()))
            })?;
        Ok(Self::from_bytes(&bytes))
    }

    /// True when both fingerprints describe the same file state.
    pub fn matches(&self, other: &Self) -> bool {
        self == other
    }
}

/// Error kind exposed for the UI when isolation cannot start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IsolationErrorKind {
    GitMissing,
    NotRepository,
    NotRepositoryRoot,
    NoCommits,
    PathOccupied,
    DiskFull,
    ManagedRootInsideProject,
    Unsupported,
    Other,
}

/// Reason an isolated workspace cannot be created or mutated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IsolationError {
    pub kind: IsolationErrorKind,
    pub reason: String,
}

impl IsolationError {
    pub fn new(kind: IsolationErrorKind, reason: impl Into<String>) -> Self {
        Self {
            kind,
            reason: reason.into(),
        }
    }
}

impl fmt::Display for IsolationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason)
    }
}

impl std::error::Error for IsolationError {}

/// Typed error returned by the workspace service.
#[derive(Debug)]
pub enum WorkspaceError {
    NotFound(String),
    Conflict(String),
    InvalidState(String),
    Unsupported(String),
    Isolation(IsolationError),
    Internal(anyhow::Error),
}

impl WorkspaceError {
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::NotFound(message.into())
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self::Conflict(message.into())
    }

    pub fn invalid_state(message: impl Into<String>) -> Self {
        Self::InvalidState(message.into())
    }

    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::Unsupported(message.into())
    }

    pub fn isolation(kind: IsolationErrorKind, reason: impl Into<String>) -> Self {
        Self::Isolation(IsolationError::new(kind, reason))
    }
}

impl fmt::Display for WorkspaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(message)
            | Self::Conflict(message)
            | Self::InvalidState(message)
            | Self::Unsupported(message) => f.write_str(message),
            Self::Isolation(error) => write!(f, "{}", error.reason),
            Self::Internal(error) => write!(f, "{error:#}"),
        }
    }
}

impl std::error::Error for WorkspaceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Isolation(error) => Some(error),
            Self::Internal(error) => Some(error.as_ref()),
            _ => None,
        }
    }
}

impl From<anyhow::Error> for WorkspaceError {
    fn from(error: anyhow::Error) -> Self {
        Self::Internal(error)
    }
}

impl From<std::io::Error> for WorkspaceError {
    fn from(error: std::io::Error) -> Self {
        Self::Internal(error.into())
    }
}

impl From<serde_json::Error> for WorkspaceError {
    fn from(error: serde_json::Error) -> Self {
        Self::Internal(error.into())
    }
}

/// SHA-256 digest rendered as lowercase hexadecimal.
pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let mut hash = Sha256::new();
    hash.update(bytes);
    format!("{:x}", hash.finalize())
}

/// Validate that a repository-relative path stays inside its root.
pub(crate) fn validate_relative_path(path: &str) -> Result<(), WorkspaceError> {
    if path.is_empty() || path.contains('\0') {
        return Err(WorkspaceError::Unsupported("Invalid empty path".into()));
    }
    let candidate = Path::new(path);
    if candidate.is_absolute() {
        return Err(WorkspaceError::Unsupported(format!(
            "Unsupported absolute path: {path}"
        )));
    }
    let mut saw_normal = false;
    for component in candidate.components() {
        match component {
            Component::Normal(_) => saw_normal = true,
            Component::CurDir => {}
            _ => {
                return Err(WorkspaceError::Unsupported(format!(
                    "Unsupported path component in {path}"
                )));
            }
        }
    }
    if !saw_normal {
        return Err(WorkspaceError::Unsupported("Invalid empty path".into()));
    }
    if path == ".git" || path.starts_with(".git/") {
        return Err(WorkspaceError::Unsupported(
            "Paths inside .git are not allowed".into(),
        ));
    }
    Ok(())
}

/// Detect common out-of-space error codes (ENOSPC, Windows disk-full codes).
pub(crate) fn is_disk_full_io(err: &std::io::Error) -> bool {
    matches!(err.raw_os_error(), Some(28) | Some(39) | Some(112))
}

/// Detect disk-full text reported by Git or the operating system.
pub(crate) fn is_disk_full_io_text(text: &str) -> bool {
    let lower = text.to_lowercase();
    lower.contains("no space left on device")
        || lower.contains("not enough space on the disk")
        || lower.contains("there is not enough space")
        || lower.contains("disk is full")
        || lower.contains("disk full")
}

/// True when file metadata describes a symbolic link, junction or reparse point.
pub(crate) fn is_link_metadata(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_type().is_symlink() || meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

/// Map storage failures, reporting a full disk as an isolation error kind.
fn map_storage_error(err: std::io::Error) -> WorkspaceError {
    if is_disk_full_io(&err) || is_disk_full_io_text(&err.to_string()) {
        WorkspaceError::isolation(
            IsolationErrorKind::DiskFull,
            "Not enough disk space to store workspace data.",
        )
    } else {
        WorkspaceError::Internal(err.into())
    }
}

/// Write bytes atomically inside an application-managed directory.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), WorkspaceError> {
    use std::io::Write;
    let parent = path
        .parent()
        .ok_or_else(|| WorkspaceError::Internal(anyhow::anyhow!("missing parent directory")))?;
    std::fs::create_dir_all(parent).map_err(map_storage_error)?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| WorkspaceError::Internal(anyhow::anyhow!("invalid artifact name")))?;
    let temp = parent.join(format!(".{file_name}.{}.tmp", Uuid::new_v4()));
    {
        let mut file = std::fs::File::create(&temp).map_err(map_storage_error)?;
        file.write_all(bytes).map_err(map_storage_error)?;
        file.sync_all().map_err(map_storage_error)?;
    }
    if let Err(err) = std::fs::rename(&temp, path) {
        let _ = std::fs::remove_file(&temp);
        return Err(map_storage_error(err));
    }
    Ok(())
}

/// Milliseconds since the Unix epoch, or zero before the epoch.
pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_paths_that_escape_the_workspace() {
        assert!(validate_relative_path("src/lib.rs").is_ok());
        assert!(validate_relative_path("src/../secret").is_err());
        assert!(validate_relative_path("/etc/passwd").is_err());
        assert!(validate_relative_path(".git/config").is_err());
        assert!(validate_relative_path("").is_err());
    }

    #[test]
    fn fingerprints_missing_and_existing_files() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            FileFingerprint::read(dir.path(), "missing.txt").unwrap(),
            FileFingerprint::absent()
        );
        std::fs::write(dir.path().join("a.txt"), b"hello").unwrap();
        let fingerprint = FileFingerprint::read(dir.path(), "a.txt").unwrap();
        assert!(fingerprint.exists);
        assert_eq!(fingerprint.size, Some(5));
        assert_eq!(fingerprint.sha256, Some(sha256_hex(b"hello")));
        assert_ne!(fingerprint, FileFingerprint::from_bytes(b"other"));
    }
}
