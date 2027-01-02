//! Privacy-minimal persistence and startup reconciliation for local checks.
//!
//! Only metadata needed to show history is stored: an opaque hash of the
//! project identity, relative selected targets, snapshot hashes and the
//! already-sanitized result. User source, logs, sample arguments and absolute
//! project paths are never written. Short-lived ownership leases under the
//! application data directory let startup find and safely remove a temporary
//! scratch directory that an interrupted run could not clean up itself.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::delivery::local_check::LocalResult;
use crate::delivery::Suite;
use crate::workspace::local_snapshot::{CommitMatch, SnapshotSource, TreeChange};

/// Schema version written for new reports. Older reports remain readable and
/// default their missing source fields to a legacy worktree report.
pub(super) const REPORT_VERSION: u32 = 3;
/// Schema version for saved replay conditions.
pub(crate) const REPLAY_VERSION: u32 = 1;
const REPORTS_DIR: &str = "reports";
const ACTIVE_DIR: &str = "active";
const SCRATCH_OWNER_FILE: &str = ".navo-verify-owner";
const SCRATCH_OWNER_CONTENT: &str = "navo-verification-scratch-v1";
/// Marker written by local checks into their own scratch directory so startup
/// cleanup can bind the directory to one interrupted run.
pub(super) const RUN_MARKER_FILE: &str = ".navo-local-check-owner";
const SCRATCH_PREFIX: &str = "navo-verify-";
const MAX_SCRATCH_NAME_CHARS: usize = 80;

fn default_version() -> u32 {
    REPORT_VERSION
}

fn default_created_at_ms() -> u64 {
    now_ms()
}

fn default_replay_version() -> u32 {
    REPLAY_VERSION
}

/// SHA-256 of the raw bytes of one protected replay test file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ReplayFileDigest {
    pub path: String,
    pub sha256: String,
}

/// Restricted replay condition saved only for explicitly opted-in Node named
/// test checks. It stores relative paths, the exact test name and content
/// digests; it never stores test source, sample inputs, logs or absolute paths.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ReplayCondition {
    #[serde(default = "default_replay_version")]
    pub version: u32,
    #[serde(default)]
    pub condition_digest: String,
    #[serde(default)]
    pub root_report_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_report_id: Option<String>,
    #[serde(default)]
    pub base_head: String,
    #[serde(default)]
    pub runner: String,
    #[serde(default)]
    pub runner_version: String,
    #[serde(default)]
    pub case_path: String,
    #[serde(default)]
    pub case_name: String,
    #[serde(default)]
    pub case_sha256: String,
    #[serde(default)]
    pub protected: Vec<ReplayFileDigest>,
}

/// Persisted metadata for one local check run.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct StoredReport {
    #[serde(default = "default_version")]
    pub version: u32,
    pub run_id: String,
    /// Opaque hash of the stable project identity, never the raw path.
    #[serde(default)]
    pub project_id: String,
    pub status: String,
    pub head: String,
    pub fingerprint: String,
    /// Which snapshot source was verified. Legacy reports were worktree runs.
    #[serde(default)]
    pub source: SnapshotSource,
    /// Full tree digest of the verified content when the source supports one.
    #[serde(default)]
    pub verified_tree: Option<String>,
    /// Staged path changes relative to the baseline, used only to locate
    /// differing paths during a later commit check. Paths, modes and object
    /// ids are stored; file contents are never persisted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_changes: Option<Vec<TreeChange>>,
    /// Most recent manual match against the local HEAD commit.
    #[serde(default)]
    pub last_commit_match: Option<CommitMatch>,
    /// Digest of the verified content that ignores staging bookkeeping. Used
    /// to keep worktree reports fresh after the same changes are staged.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub content_hash: String,
    /// SHA-256 of the exact validated selection (suite, targets, case/sample)
    /// so two reports on the same baseline can be shown side by side only when
    /// their verification scope is identical.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub selection_digest: String,
    /// Saved replay condition captured from the isolated execution copy when
    /// the user explicitly opted in for a Node named test case.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay: Option<ReplayCondition>,
    /// Privacy-safe reason when replay conditions were requested but could
    /// not be captured, or when a result cannot be replayed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay_error: Option<String>,
    pub suite: Suite,
    #[serde(default)]
    pub targets: Vec<String>,
    #[serde(default)]
    pub result: Option<LocalResult>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub cleanup_error: Option<String>,
    #[serde(default)]
    pub peak_bytes: u64,
    /// SHA-256 of the complete pinned snapshot identity.
    #[serde(default)]
    pub snapshot_hash: String,
    /// SHA-256 of the accepted request (project, preview id and selection).
    #[serde(default)]
    pub request_hash: String,
    /// SHA-256 of the client idempotency key.
    #[serde(default)]
    pub idempotency_hash: String,
    #[serde(default = "default_created_at_ms")]
    pub created_at_ms: u64,
    #[serde(default)]
    pub updated_at_ms: u64,
}

impl StoredReport {
    /// Whether this completed report has a saved replay condition.
    pub(super) fn replay_available(&self) -> bool {
        self.replay.is_some() && self.status == "completed" && self.result.is_some()
    }

    /// Public report shape returned by the HTTP API for detail responses.
    pub(super) fn view(&self) -> ReportView {
        self.view_with_replay(true)
    }

    /// History list entries expose replay availability only; full condition
    /// details are returned by the per-project detail endpoint.
    pub(super) fn view_summary(&self) -> ReportView {
        self.view_with_replay(false)
    }

    fn view_with_replay(&self, include_replay: bool) -> ReportView {
        ReportView {
            run_id: self.run_id.clone(),
            status: self.status.clone(),
            head: self.head.clone(),
            fingerprint: self.fingerprint.clone(),
            source: self.source,
            verified_tree: self.verified_tree.clone(),
            last_commit_match: self.last_commit_match.clone(),
            selection_digest: self.selection_digest.clone(),
            replay_available: self.replay_available(),
            replay_condition_digest: if self.replay_available() {
                self.replay
                    .as_ref()
                    .map(|replay| replay.condition_digest.clone())
            } else {
                None
            },
            replay: if include_replay {
                self.replay.clone()
            } else {
                None
            },
            replay_error: if include_replay {
                self.replay_error.clone()
            } else {
                None
            },
            suite: self.suite,
            targets: self.targets.clone(),
            result: self.result.clone(),
            error: self.error.clone(),
            cleanup_error: self.cleanup_error.clone(),
            peak_bytes: self.peak_bytes,
        }
    }
}

/// Flat report response shared by GET, cancel and list endpoints.
#[derive(Clone, Debug, Serialize)]
pub(super) struct ReportView {
    pub run_id: String,
    pub status: String,
    pub head: String,
    pub fingerprint: String,
    pub source: SnapshotSource,
    pub verified_tree: Option<String>,
    pub last_commit_match: Option<CommitMatch>,
    pub selection_digest: String,
    #[serde(default)]
    pub replay_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay_condition_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay: Option<ReplayCondition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay_error: Option<String>,
    pub suite: Suite,
    pub targets: Vec<String>,
    pub result: Option<LocalResult>,
    pub error: Option<String>,
    pub cleanup_error: Option<String>,
    pub peak_bytes: u64,
}

/// Ownership lease for a temporarily owned scratch directory.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Lease {
    pub run_id: String,
    /// Random directory name below the system temporary directory.
    pub scratch_name: String,
}

/// Milliseconds since the Unix epoch.
pub(super) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

/// Whether a status still has live work or cleanup to do.
pub(super) fn is_active_status(status: &str) -> bool {
    matches!(status, "queued" | "preparing" | "running" | "cleaning")
}

/// Whether a status is final and must never be resumed automatically.
pub(super) fn is_terminal_status(status: &str) -> bool {
    matches!(status, "completed" | "failed" | "cancelled" | "interrupted")
}

/// Safe identifier check for run, preview and lease names used in file paths.
pub(super) fn is_safe_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn root(data_dir: &Path) -> PathBuf {
    data_dir.join("local-checks")
}

fn reports_dir(data_dir: &Path) -> PathBuf {
    root(data_dir).join(REPORTS_DIR)
}

fn active_dir(data_dir: &Path) -> PathBuf {
    root(data_dir).join(ACTIVE_DIR)
}

fn report_path(data_dir: &Path, run_id: &str) -> Result<PathBuf> {
    anyhow::ensure!(is_safe_id(run_id), "invalid local check id");
    Ok(reports_dir(data_dir).join(format!("{run_id}.json")))
}

fn lease_path(data_dir: &Path, run_id: &str) -> Result<PathBuf> {
    anyhow::ensure!(is_safe_id(run_id), "invalid local check id");
    Ok(active_dir(data_dir).join(format!("{run_id}.json")))
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .context("local check storage path has no parent")?;
    fs::create_dir_all(parent)?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .context("local check storage path has no file name")?;
    let temp = parent.join(format!(".{name}.{}.tmp", uuid::Uuid::new_v4()));
    fs::write(&temp, bytes)?;
    if let Err(error) = fs::rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(error.into());
    }
    Ok(())
}

/// Persist one report atomically.
pub(super) fn persist_report(data_dir: &Path, report: &StoredReport) -> Result<()> {
    let path = report_path(data_dir, &report.run_id)?;
    let bytes = serde_json::to_vec_pretty(report)?;
    write_atomic(&path, &bytes)
}

/// Remove one report file, ignoring files that are already absent.
pub(super) fn delete_report_file(data_dir: &Path, run_id: &str) -> Result<()> {
    let path = report_path(data_dir, run_id)?;
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Persist one scratch ownership lease.
pub(super) fn write_lease(data_dir: &Path, lease: &Lease) -> Result<()> {
    let path = lease_path(data_dir, &lease.run_id)?;
    let bytes = serde_json::to_vec_pretty(lease)?;
    write_atomic(&path, &bytes)
}

/// Remove one scratch ownership lease.
pub(super) fn remove_lease(data_dir: &Path, run_id: &str) -> Result<()> {
    let path = lease_path(data_dir, run_id)?;
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn load_reports(data_dir: &Path) -> Vec<StoredReport> {
    let mut reports = Vec::new();
    let Ok(entries) = fs::read_dir(reports_dir(data_dir)) else {
        return reports;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        match serde_json::from_slice::<StoredReport>(&bytes) {
            Ok(report) if is_safe_id(&report.run_id) => reports.push(report),
            Ok(_) => eprintln!("navo: ignored local check report with an invalid id"),
            Err(error) => eprintln!("navo: ignored unreadable local check report: {error}"),
        }
    }
    reports
}

fn load_leases(data_dir: &Path) -> Vec<Lease> {
    let mut leases = Vec::new();
    let Ok(entries) = fs::read_dir(active_dir(data_dir)) else {
        return leases;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        match serde_json::from_slice::<Lease>(&bytes) {
            Ok(lease) if is_safe_id(&lease.run_id) && is_safe_scratch_name(&lease.scratch_name) => {
                leases.push(lease);
            }
            Ok(_) => eprintln!("navo: ignored local check lease with invalid ownership data"),
            Err(error) => eprintln!("navo: ignored unreadable local check lease: {error}"),
        }
    }
    leases
}

/// Load reports, mark unfinished runs interrupted, and safely clean up any
/// scratch directories whose ownership records still verify.
pub(super) fn reconcile_startup(data_dir: &Path) -> Vec<StoredReport> {
    let mut reports: HashMap<String, StoredReport> = HashMap::new();
    for mut report in load_reports(data_dir) {
        if !is_terminal_status(&report.status) {
            report.status = "interrupted".into();
            if report.error.is_none() {
                report.error = Some("Service interrupted before completion.".into());
            }
            if report.result.is_some() {
                report.result = None;
            }
            report.updated_at_ms = now_ms();
            if let Err(error) = persist_report(data_dir, &report) {
                eprintln!("navo: cannot persist interrupted local check report: {error:#}");
            }
        }
        reports.insert(report.run_id.clone(), report);
    }
    for lease in load_leases(data_dir) {
        match cleanup_orphaned_scratch(&lease) {
            Ok(()) => {
                if let Err(error) = remove_lease(data_dir, &lease.run_id) {
                    eprintln!("navo: cannot remove local check lease: {error:#}");
                }
                if let Some(report) = reports.get_mut(&lease.run_id) {
                    if report.cleanup_error.is_some() {
                        report.cleanup_error = None;
                        report.updated_at_ms = now_ms();
                        if let Err(error) = persist_report(data_dir, report) {
                            eprintln!("navo: cannot persist local check cleanup state: {error:#}");
                        }
                    }
                }
            }
            Err(message) => {
                let message = format!("Leftover temporary files could not be cleaned: {message}");
                if let Some(report) = reports.get_mut(&lease.run_id) {
                    if report.cleanup_error.as_deref() != Some(message.as_str()) {
                        report.cleanup_error = Some(message);
                        report.updated_at_ms = now_ms();
                        if let Err(error) = persist_report(data_dir, report) {
                            eprintln!("navo: cannot persist local check cleanup state: {error:#}");
                        }
                    }
                }
            }
        }
    }
    let mut reports: Vec<StoredReport> = reports.into_values().collect();
    reports.sort_by(|left, right| {
        right
            .created_at_ms
            .cmp(&left.created_at_ms)
            .then_with(|| left.run_id.cmp(&right.run_id))
    });
    reports
}

fn is_safe_scratch_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_SCRATCH_NAME_CHARS
        && name.starts_with(SCRATCH_PREFIX)
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn canonical_paths_equal(left: &Path, right: &Path) -> bool {
    if cfg!(windows) {
        left.to_string_lossy()
            .eq_ignore_ascii_case(&right.to_string_lossy())
    } else {
        left == right
    }
}

fn marker_matches(path: &Path, expected: &str) -> Result<bool, String> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(_) => return Err("Cannot inspect temporary ownership record".into()),
    };
    if crate::workspace::is_link_metadata(&meta) || !meta.is_file() {
        return Ok(false);
    }
    match fs::read_to_string(path) {
        Ok(text) => Ok(text.trim() == expected),
        Err(_) => Err("Cannot read temporary ownership record".into()),
    }
}

/// Verify ownership markers and remove one orphaned scratch directory without
/// following links. Error strings intentionally omit absolute paths.
fn cleanup_orphaned_scratch(lease: &Lease) -> Result<(), String> {
    if !is_safe_scratch_name(&lease.scratch_name) || !is_safe_id(&lease.run_id) {
        return Err("Temporary ownership record is invalid".into());
    }
    let temp = std::env::temp_dir();
    let candidate = temp.join(&lease.scratch_name);
    let meta = match fs::symlink_metadata(&candidate) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err("Cannot inspect leftover temporary files".into()),
    };
    if crate::workspace::is_link_metadata(&meta) || !meta.is_dir() {
        return Err("Leftover temporary path is not an owned directory".into());
    }
    let canonical = fs::canonicalize(&candidate)
        .map_err(|_| "Cannot resolve leftover temporary directory".to_string())?;
    let temp_canonical =
        fs::canonicalize(&temp).map_err(|_| "Cannot resolve temporary directory".to_string())?;
    let parent_ok = canonical
        .parent()
        .is_some_and(|parent| canonical_paths_equal(parent, &temp_canonical));
    let name_ok =
        canonical.file_name().and_then(|name| name.to_str()) == Some(lease.scratch_name.as_str());
    if !parent_ok || !name_ok {
        return Err("Leftover temporary directory has an unexpected location".into());
    }
    let owner_ok = marker_matches(&canonical.join(SCRATCH_OWNER_FILE), SCRATCH_OWNER_CONTENT)?;
    let run_ok = marker_matches(&canonical.join(RUN_MARKER_FILE), &lease.run_id)?;
    if !owner_ok || !run_ok {
        return Err("Leftover temporary directory ownership record does not match".into());
    }
    let markers = [
        canonical.join(SCRATCH_OWNER_FILE),
        canonical.join(RUN_MARKER_FILE),
    ];
    remove_tree(&canonical, &markers)
        .map_err(|_| "Could not remove leftover temporary files".to_string())
}

fn remove_tree(path: &Path, markers: &[PathBuf]) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if crate::workspace::is_link_metadata(&meta) {
        return remove_link(path, &meta);
    }
    if meta.is_dir() {
        let mut entries = Vec::new();
        for entry in fs::read_dir(path)? {
            entries.push(entry?.path());
        }
        let mut kept = Vec::new();
        for child in entries {
            if markers
                .iter()
                .any(|marker| canonical_paths_equal(marker, &child))
            {
                kept.push(child);
            } else {
                remove_tree(&child, &[])?;
            }
        }
        // Ownership markers are removed last so an interrupted cleanup remains
        // verifiable and retryable on the next startup.
        for marker in kept {
            let marker_meta = fs::symlink_metadata(&marker)?;
            if crate::workspace::is_link_metadata(&marker_meta) {
                remove_link(&marker, &marker_meta)?;
            } else if marker_meta.is_file() {
                remove_file_owned(&marker, &marker_meta)?;
            } else {
                remove_tree(&marker, &[])?;
            }
        }
        fs::remove_dir(path)
    } else {
        remove_file_owned(path, &meta)
    }
}

/// Remove a regular file inside an already validated owned scratch tree.
///
/// Windows Git objects can carry a read-only attribute; clear it only on a
/// plain regular file after the directory ownership checks above succeeded.
fn remove_file_owned(path: &Path, meta: &fs::Metadata) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) => {
            #[cfg(windows)]
            if meta.permissions().readonly() {
                let mut permissions = meta.permissions();
                permissions.set_readonly(false);
                let _ = fs::set_permissions(path, permissions);
                if fs::remove_file(path).is_ok() {
                    return Ok(());
                }
            }
            let _ = meta;
            Err(error)
        }
    }
}

fn remove_link(path: &Path, meta: &fs::Metadata) -> io::Result<()> {
    #[cfg(windows)]
    {
        if meta.is_dir() {
            return fs::remove_dir(path).or_else(|_| fs::remove_file(path));
        }
        let _ = meta;
        fs::remove_file(path)
    }
    #[cfg(not(windows))]
    {
        let _ = meta;
        fs::remove_file(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(run_id: &str, status: &str) -> StoredReport {
        StoredReport {
            version: REPORT_VERSION,
            run_id: run_id.to_owned(),
            project_id: "project-hash".into(),
            status: status.into(),
            head: "abc123".into(),
            fingerprint: "fingerprint".into(),
            source: SnapshotSource::Worktree,
            verified_tree: None,
            verified_changes: None,
            last_commit_match: None,
            content_hash: String::new(),
            selection_digest: String::new(),
            replay: None,
            replay_error: None,
            suite: Suite::Node,
            targets: vec!["shipping.test.cjs".into()],
            result: None,
            error: None,
            cleanup_error: None,
            peak_bytes: 0,
            snapshot_hash: "snapshot-hash".into(),
            request_hash: "request-hash".into(),
            idempotency_hash: "idempotency-hash".into(),
            created_at_ms: 1,
            updated_at_ms: 1,
        }
    }

    fn fake_scratch(run_id: &str) -> (PathBuf, String) {
        let name = format!("{SCRATCH_PREFIX}test-{}", uuid::Uuid::new_v4());
        let root = std::env::temp_dir().join(&name);
        fs::create_dir(&root).unwrap();
        fs::write(
            root.join(SCRATCH_OWNER_FILE),
            format!("{SCRATCH_OWNER_CONTENT}\n"),
        )
        .unwrap();
        fs::write(root.join(RUN_MARKER_FILE), format!("{run_id}\n")).unwrap();
        (root, name)
    }

    #[test]
    fn report_roundtrip_contains_only_metadata_fields() {
        let dir = tempfile::tempdir().unwrap();
        let stored = report("run-1", "completed");
        persist_report(dir.path(), &stored).unwrap();
        let text = fs::read_to_string(reports_dir(dir.path()).join("run-1.json")).unwrap();
        assert!(text.contains("run-1"));
        assert!(text.contains("shipping.test.cjs"));
        let loaded = load_reports(dir.path());
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].run_id, "run-1");
        delete_report_file(dir.path(), "run-1").unwrap();
        assert!(load_reports(dir.path()).is_empty());
    }

    #[test]
    fn legacy_report_without_source_fields_defaults_to_worktree() {
        let legacy = r#"{
            "version": 1,
            "run_id": "run-old",
            "project_id": "project-hash",
            "status": "completed",
            "head": "abc123",
            "fingerprint": "fingerprint",
            "suite": "node",
            "targets": ["shipping.test.cjs"],
            "created_at_ms": 1,
            "updated_at_ms": 1
        }"#;
        let loaded: StoredReport = serde_json::from_str(legacy).unwrap();
        assert_eq!(loaded.source, SnapshotSource::Worktree);
        assert!(loaded.verified_tree.is_none());
        assert!(loaded.last_commit_match.is_none());
        let view = loaded.view();
        assert_eq!(view.source, SnapshotSource::Worktree);
        assert!(view.verified_tree.is_none());
    }

    #[test]
    fn report_roundtrip_preserves_source_and_last_commit_match() {
        let dir = tempfile::tempdir().unwrap();
        let mut stored = report("run-index", "completed");
        stored.source = SnapshotSource::Index;
        stored.verified_tree = Some("tree-digest".into());
        stored.last_commit_match = Some(CommitMatch {
            status: "matched".into(),
            commit: "abc1234".into(),
            base: "base123".into(),
            tree_matches: true,
            parent_matches: true,
            changed_paths: Vec::new(),
        });
        persist_report(dir.path(), &stored).unwrap();
        let loaded = load_reports(dir.path());
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].source, SnapshotSource::Index);
        assert_eq!(loaded[0].verified_tree.as_deref(), Some("tree-digest"));
        assert_eq!(loaded[0].last_commit_match, stored.last_commit_match);
    }

    #[test]
    fn reconcile_marks_unfinished_interrupted_and_cleans_owned_scratch() {
        let dir = tempfile::tempdir().unwrap();
        persist_report(dir.path(), &report("run-1", "running")).unwrap();
        let (root, name) = fake_scratch("run-1");
        fs::write(root.join("work.txt"), b"scratch").unwrap();
        write_lease(
            dir.path(),
            &Lease {
                run_id: "run-1".into(),
                scratch_name: name,
            },
        )
        .unwrap();

        let reports = reconcile_startup(dir.path());
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].status, "interrupted");
        assert!(reports[0].error.is_some());
        assert!(reports[0].cleanup_error.is_none());
        assert!(!root.exists());
        assert!(load_leases(dir.path()).is_empty());
    }

    #[test]
    fn reconcile_refuses_unowned_directory_and_reports_cleanup_error() {
        let dir = tempfile::tempdir().unwrap();
        persist_report(dir.path(), &report("run-2", "cleaning")).unwrap();
        let scratch = tempfile::Builder::new()
            .prefix(SCRATCH_PREFIX)
            .tempdir_in(std::env::temp_dir())
            .unwrap();
        let root = scratch.path().to_path_buf();
        fs::write(root.join("keep.txt"), b"unowned").unwrap();
        let name = root.file_name().unwrap().to_str().unwrap().to_owned();
        write_lease(
            dir.path(),
            &Lease {
                run_id: "run-2".into(),
                scratch_name: name,
            },
        )
        .unwrap();

        let reports = reconcile_startup(dir.path());
        assert_eq!(reports[0].status, "interrupted");
        assert!(reports[0].cleanup_error.is_some());
        assert!(root.join("keep.txt").exists());
        assert_eq!(load_leases(dir.path()).len(), 1);
        let _ = fs::remove_dir_all(&root);
    }
}
