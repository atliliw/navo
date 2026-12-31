//! Persisted workspace journal.
//!
//! One JSON file per candidate records ownership, base commit, lifecycle
//! state, reviewed patch metadata, acceptance evidence and any in-flight file
//! write. Writes use an atomic temporary-file replacement so a crash leaves
//! either the previous or the next complete record.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::evidence::AcceptanceEvidence;
use super::patch::{FileStatus, PatchRecord};
use super::{now_ms, write_atomic, FileFingerprint, LifecycleState, RunWorkspace, WorkspaceError};
use crate::delivery::regression::VerificationReport;
use crate::delivery::targets::VerificationSpec;
use crate::delivery::Suite;

/// Current persisted journal schema version.
pub const JOURNAL_VERSION: u32 = 1;

/// One affected path with the exact content before and after a candidate
/// patch is applied to the user's working tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppliedFile {
    pub path: String,
    pub status: FileStatus,
    pub before: FileFingerprint,
    pub after: FileFingerprint,
}

/// Durable record of a completed apply while undo is still available.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppliedRecord {
    pub candidate_fingerprint: String,
    pub base_commit: String,
    pub head: String,
    pub applied_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reverted_at_ms: Option<u64>,
    pub patch_path: PathBuf,
    pub patch_sha256: String,
    pub reverse_patch_path: PathBuf,
    pub reverse_patch_sha256: String,
    pub files: Vec<AppliedFile>,
}

/// File-writing operation persisted before any user file is touched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PendingOperation {
    Apply {
        started_at_ms: u64,
        candidate_fingerprint: String,
        files: Vec<AppliedFile>,
        patch_path: PathBuf,
        patch_sha256: String,
    },
    Undo {
        started_at_ms: u64,
        candidate_fingerprint: String,
        files: Vec<AppliedFile>,
        patch_path: PathBuf,
        patch_sha256: String,
    },
}

impl PendingOperation {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Apply { .. } => "apply",
            Self::Undo { .. } => "undo",
        }
    }

    pub fn started_at_ms(&self) -> u64 {
        match self {
            Self::Apply { started_at_ms, .. } | Self::Undo { started_at_ms, .. } => *started_at_ms,
        }
    }

    pub fn candidate_fingerprint(&self) -> &str {
        match self {
            Self::Apply {
                candidate_fingerprint,
                ..
            }
            | Self::Undo {
                candidate_fingerprint,
                ..
            } => candidate_fingerprint,
        }
    }

    pub fn files(&self) -> &[AppliedFile] {
        match self {
            Self::Apply { files, .. } | Self::Undo { files, .. } => files,
        }
    }

    pub fn patch(&self) -> (&Path, &str) {
        match self {
            Self::Apply {
                patch_path,
                patch_sha256,
                ..
            }
            | Self::Undo {
                patch_path,
                patch_sha256,
                ..
            } => (patch_path, patch_sha256),
        }
    }
}

/// Last completed explicit recheck for this candidate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecheckRecord {
    pub revision: u32,
    pub fingerprint: String,
    pub idempotency_key: String,
    pub completed_at_ms: u64,
}

/// A partially written operation that requires manual inspection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManualInspection {
    pub operation: String,
    pub detected_at_ms: u64,
    pub detail: String,
    pub files: Vec<AppliedFile>,
}

/// Persistent record for one isolated candidate.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceJournal {
    pub version: u32,
    #[serde(with = "super::uuid_serde")]
    pub candidate_id: Uuid,
    #[serde(default)]
    pub session_id: Option<String>,
    /// Additional session ids created by repair handoffs that reuse this
    /// candidate's worktree.
    #[serde(default)]
    pub additional_session_ids: Vec<String>,
    #[serde(default)]
    pub suite: Option<Suite>,
    pub project: PathBuf,
    pub execution: PathBuf,
    pub base_commit: String,
    pub state: LifecycleState,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    /// Test-file paths touched by any attempt on this candidate, so review can
    /// keep showing protected test changes even after a later repair restores
    /// a test file to its base content.
    #[serde(default)]
    pub touched_test_paths: Vec<String>,
    #[serde(default)]
    pub patch: Option<PatchRecord>,
    #[serde(default)]
    pub evidence: Option<AcceptanceEvidence>,
    #[serde(default)]
    pub pending: Option<PendingOperation>,
    #[serde(default)]
    pub applied: Option<AppliedRecord>,
    #[serde(default)]
    pub manual_inspection: Option<ManualInspection>,
    #[serde(default)]
    pub last_error: Option<String>,
    /// Required verification policy for this candidate, when the plan has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_spec: Option<VerificationSpec>,
    /// Structured verification proof bound to `verification_fingerprint` and
    /// `verification_base_commit`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification: Option<VerificationReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_base_commit: Option<String>,
    /// Last explicit recheck idempotency record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recheck: Option<RecheckRecord>,
}

impl WorkspaceJournal {
    /// Public identity of the isolated run.
    pub fn run_workspace(&self) -> RunWorkspace {
        RunWorkspace {
            project: self.project.clone(),
            execution: self.execution.clone(),
            base_commit: self.base_commit.clone(),
            candidate_id: self.candidate_id,
        }
    }

    /// Record an update timestamp.
    pub fn touch(&mut self) {
        self.updated_at_ms = now_ms().max(self.created_at_ms);
    }

    /// Clear transient approval state when candidate content changes.
    pub fn invalidate_evidence(&mut self) {
        self.evidence = None;
    }

    /// True when this candidate belongs to `session_id`.
    pub fn matches_session(&self, session_id: &str) -> bool {
        self.session_id.as_deref() == Some(session_id)
            || self
                .additional_session_ids
                .iter()
                .any(|id| id == session_id)
    }

    /// Attach another session id to this candidate for handoff repairs.
    pub fn associate_session(&mut self, session_id: &str) {
        if self.matches_session(session_id) {
            return;
        }
        if self.session_id.is_none() {
            self.session_id = Some(session_id.to_owned());
        } else {
            self.additional_session_ids.push(session_id.to_owned());
        }
    }

    /// Remember every protected test path touched by a generated patch.
    pub fn record_touched_tests(&mut self, paths: impl IntoIterator<Item = String>) {
        for path in paths {
            if !self.touched_test_paths.contains(&path) {
                self.touched_test_paths.push(path);
            }
        }
        self.touched_test_paths.sort();
    }
}

/// File-backed journal store rooted in an application-managed directory.
#[derive(Debug, Clone)]
pub struct JournalStore {
    root: PathBuf,
}

impl JournalStore {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn path_for(&self, candidate_id: Uuid) -> PathBuf {
        self.root.join(format!("{candidate_id}.json"))
    }

    pub fn exists(&self, candidate_id: Uuid) -> bool {
        self.path_for(candidate_id).is_file()
    }

    pub fn save(&self, journal: &WorkspaceJournal) -> Result<(), WorkspaceError> {
        if journal.version != JOURNAL_VERSION {
            return Err(WorkspaceError::invalid_state(format!(
                "Unsupported workspace journal version {}",
                journal.version
            )));
        }
        let bytes = serde_json::to_vec_pretty(journal)?;
        write_atomic(&self.path_for(journal.candidate_id), &bytes)
    }

    pub fn load(&self, candidate_id: Uuid) -> Result<WorkspaceJournal, WorkspaceError> {
        match self.try_load(candidate_id)? {
            Some(journal) => Ok(journal),
            None => Err(WorkspaceError::not_found(format!(
                "Workspace candidate {candidate_id} was not found"
            ))),
        }
    }

    pub fn try_load(&self, candidate_id: Uuid) -> Result<Option<WorkspaceJournal>, WorkspaceError> {
        let path = self.path_for(candidate_id);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => {
                return Err(WorkspaceError::Internal(anyhow::anyhow!(
                    "Cannot read workspace journal {}: {err}",
                    path.display()
                )));
            }
        };
        let journal: WorkspaceJournal = serde_json::from_str(&text)?;
        if journal.version != JOURNAL_VERSION {
            return Err(WorkspaceError::invalid_state(format!(
                "Unsupported workspace journal version {}",
                journal.version
            )));
        }
        if journal.candidate_id != candidate_id {
            return Err(WorkspaceError::invalid_state(
                "Workspace journal identifier does not match its file name",
            ));
        }
        Ok(Some(journal))
    }

    /// Load every valid journal, oldest first.
    pub fn list(&self) -> Result<Vec<WorkspaceJournal>, WorkspaceError> {
        let entries = match std::fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => {
                return Err(WorkspaceError::Internal(anyhow::anyhow!(
                    "Cannot list workspace journals: {err}"
                )));
            }
        };
        let mut journals = Vec::new();
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|value| value.to_str()) != Some("json") {
                continue;
            }
            let stem = match path.file_stem().and_then(|value| value.to_str()) {
                Some(stem) => stem,
                None => continue,
            };
            let Ok(candidate_id) = Uuid::parse_str(stem) else {
                continue;
            };
            if let Some(journal) = self.try_load(candidate_id)? {
                journals.push(journal);
            }
        }
        journals.sort_by(|left, right| {
            left.created_at_ms
                .cmp(&right.created_at_ms)
                .then_with(|| left.candidate_id.cmp(&right.candidate_id))
        });
        Ok(journals)
    }

    /// Find the candidate associated with one session id.
    pub fn find_by_session(
        &self,
        session_id: &str,
    ) -> Result<Option<WorkspaceJournal>, WorkspaceError> {
        Ok(self
            .list()?
            .into_iter()
            .filter(|journal| journal.matches_session(session_id))
            .max_by_key(|journal| journal.updated_at_ms))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::patch::FileStatus;

    fn sample(id: Uuid, root: &Path) -> WorkspaceJournal {
        WorkspaceJournal {
            version: JOURNAL_VERSION,
            candidate_id: id,
            session_id: Some("session-1".into()),
            additional_session_ids: Vec::new(),
            suite: Some(Suite::Node),
            project: root.join("project"),
            execution: root.join("worktrees").join(id.to_string()),
            base_commit: "a".repeat(40),
            state: LifecycleState::ReviewReady,
            created_at_ms: 10,
            updated_at_ms: 20,
            touched_test_paths: Vec::new(),
            patch: None,
            evidence: None,
            pending: None,
            applied: None,
            manual_inspection: None,
            last_error: None,
            verification_spec: None,
            verification: None,
            verification_fingerprint: None,
            verification_base_commit: None,
            recheck: None,
        }
    }

    #[test]
    fn saves_loads_and_overwrites_journals_atomically() {
        let data = tempfile::tempdir().unwrap();
        let store = JournalStore::new(data.path().join("journals"));
        let id = Uuid::new_v4();
        let mut journal = sample(id, data.path());
        store.save(&journal).unwrap();
        assert!(store.exists(id));
        assert_eq!(store.load(id).unwrap().state, LifecycleState::ReviewReady);

        let file = AppliedFile {
            path: "src/lib.rs".into(),
            status: FileStatus::Modified,
            before: FileFingerprint::absent(),
            after: FileFingerprint::from_bytes(b"new"),
        };
        journal.pending = Some(PendingOperation::Apply {
            started_at_ms: 30,
            candidate_fingerprint: "fp".into(),
            files: vec![file.clone()],
            patch_path: data.path().join("candidate.patch"),
            patch_sha256: "sha".into(),
        });
        journal.state = LifecycleState::Applied;
        store.save(&journal).unwrap();

        let loaded = store.load(id).unwrap();
        assert_eq!(loaded.state, LifecycleState::Applied);
        let pending = loaded.pending.unwrap();
        assert_eq!(pending.kind(), "apply");
        assert_eq!(pending.files().len(), 1);
        assert_eq!(pending.files()[0], file);
        assert_eq!(pending.patch().1, "sha");
        let raw = std::fs::read_to_string(store.path_for(id)).unwrap();
        assert!(raw.contains("\"kind\": \"apply\""));
    }

    #[test]
    fn lists_valid_journals_and_returns_not_found_for_unknown_ids() {
        let data = tempfile::tempdir().unwrap();
        let store = JournalStore::new(data.path().join("journals"));
        let first = Uuid::new_v4();
        let second = Uuid::new_v4();
        let mut a = sample(first, data.path());
        a.created_at_ms = 20;
        let mut b = sample(second, data.path());
        b.created_at_ms = 10;
        store.save(&a).unwrap();
        store.save(&b).unwrap();
        let listed = store.list().unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].candidate_id, second);
        assert!(matches!(
            store.load(Uuid::new_v4()).unwrap_err(),
            WorkspaceError::NotFound(_)
        ));
    }

    #[test]
    fn rejects_unsupported_journal_versions() {
        let data = tempfile::tempdir().unwrap();
        let store = JournalStore::new(data.path().join("journals"));
        let id = Uuid::new_v4();
        let mut journal = sample(id, data.path());
        journal.version = JOURNAL_VERSION + 1;
        std::fs::create_dir_all(store.root()).unwrap();
        std::fs::write(store.path_for(id), serde_json::to_vec(&journal).unwrap()).unwrap();
        assert!(matches!(
            store.load(id).unwrap_err(),
            WorkspaceError::InvalidState(_)
        ));
    }
}
