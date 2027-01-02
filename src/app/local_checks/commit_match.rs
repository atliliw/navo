//! Manual commit matching for saved staged-area local check reports.
//!
//! This handler only reads the local Git repository through the shared
//! snapshot module. It never executes checks or models, never rewrites the
//! original verdict or result, and records the latest explicit match on the
//! report.

use std::path::PathBuf;

use axum::extract::{Path as AxumPath, State};
use axum::Json;
use serde::Deserialize;

use super::{project_identity, resolve_project, ApiError, DesktopState};
use crate::app::local_reports;
use crate::workspace::local_snapshot::{self, CommitMatch, SnapshotSource};

#[derive(Debug, Deserialize)]
pub(super) struct MatchCommitBody {
    #[serde(default)]
    project: Option<PathBuf>,
}

/// Whether a report can be matched directly or must be reported as unsupported.
#[derive(Debug)]
enum MatchTarget {
    Eligible {
        base: String,
        verified_tree: String,
    },
    /// Legacy worktree reports and reports without a verified tree cannot be
    /// matched against a commit; the UI shows an explicit unsupported result.
    Unsupported,
}

/// Validate that a report can be matched and return its base commit and
/// verified tree digest.
fn match_input(report: &local_reports::StoredReport) -> Result<MatchTarget, ApiError> {
    if local_reports::is_active_status(&report.status) {
        return Err(ApiError::conflict(
            "Cannot match a commit while the local check is still active.",
        ));
    }
    // Only a completed run with an actual result represents a real assessment.
    // Failed, cancelled, interrupted or result-less reports have no verdict to
    // anchor a commit match to, while completed failing results remain valid.
    if report.status != "completed" || report.result.is_none() {
        return Err(ApiError::conflict(
            "Only completed local checks with a result can be matched to a commit.",
        ));
    }
    if report.source != SnapshotSource::Index {
        return Ok(MatchTarget::Unsupported);
    }
    let Some(verified_tree) = report
        .verified_tree
        .as_deref()
        .filter(|tree| !tree.is_empty())
        .map(str::to_owned)
    else {
        return Ok(MatchTarget::Unsupported);
    };
    Ok(MatchTarget::Eligible {
        base: report.head.clone(),
        verified_tree,
    })
}

/// Record the latest match without touching the original verdict fields.
fn apply_match(report: &mut local_reports::StoredReport, matched: CommitMatch) {
    report.last_commit_match = Some(matched);
    report.updated_at_ms = local_reports::now_ms();
}

/// Compare the saved index report's verified tree with the latest local HEAD.
pub(super) async fn match_commit(
    State(state): State<DesktopState>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<MatchCommitBody>,
) -> Result<Json<CommitMatch>, ApiError> {
    let project = resolve_project(&state, body.project.as_deref())?;
    let project_id = project_identity(&project);
    let local = state.sessions.local_checks.clone();
    let report = {
        let inner = local.lock();
        let report = inner
            .reports
            .get(&id)
            .ok_or_else(|| ApiError::not_found("Local check not found"))?;
        if report.project_id != project_id {
            return Err(ApiError::not_found("Local check not found"));
        }
        report.clone()
    };
    let (base, verified_tree) = match match_input(&report)? {
        MatchTarget::Eligible {
            base,
            verified_tree,
        } => (base, verified_tree),
        MatchTarget::Unsupported => {
            // Legacy reports and reports without a verified tree keep their
            // stored result unchanged and report the check as unsupported.
            return Ok(Json(CommitMatch {
                status: "unsupported".into(),
                commit: report.head.clone(),
                base: report.head.clone(),
                tree_matches: false,
                parent_matches: false,
                changed_paths: Vec::new(),
            }));
        }
    };
    let project_for_match = project.clone();
    let verified_changes = report.verified_changes.clone();
    let matched = tokio::task::spawn_blocking(move || {
        local_snapshot::match_head(
            &project_for_match,
            &base,
            &verified_tree,
            verified_changes.as_deref(),
        )
    })
    .await
    .map_err(|error| ApiError::internal(error.to_string()))?;
    let matched = matched.map_err(|error| {
        eprintln!("navo: local commit match failed: {error:#}");
        let temp = std::env::temp_dir();
        let message = super::sanitize_message(
            &format!("{error:#}"),
            &[project.as_path(), temp.as_path()],
            400,
        );
        ApiError::bad_request(format!("Cannot match local commit: {message}"))
    })?;
    let updated = {
        let mut inner = local.lock();
        let Some(report) = inner.reports.get_mut(&id) else {
            return Err(ApiError::not_found("Local check not found"));
        };
        apply_match(report, matched.clone());
        report.clone()
    };
    local.persist(&updated);
    Ok(Json(matched))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::delivery::Suite;

    fn report(
        source: SnapshotSource,
        verified_tree: Option<&str>,
        status: &str,
    ) -> local_reports::StoredReport {
        local_reports::StoredReport {
            version: 2,
            run_id: "run-1".into(),
            project_id: "project".into(),
            status: status.into(),
            head: "base123".into(),
            fingerprint: "fingerprint".into(),
            source,
            verified_tree: verified_tree.map(str::to_owned),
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
            snapshot_hash: "snapshot".into(),
            request_hash: "request".into(),
            idempotency_hash: "idem".into(),
            created_at_ms: 1,
            updated_at_ms: 1,
        }
    }

    fn matched(tree_matches: bool) -> CommitMatch {
        CommitMatch {
            status: if tree_matches {
                "matched".into()
            } else {
                "tree_changed".into()
            },
            commit: "abc1234".into(),
            base: "base123".into(),
            tree_matches,
            parent_matches: tree_matches,
            changed_paths: Vec::new(),
        }
    }

    fn local_result(outcome: &str) -> crate::delivery::local_check::LocalResult {
        crate::delivery::local_check::LocalResult {
            outcome: outcome.into(),
            before: "reproduced".into(),
            after: "still failing".into(),
            protected_passed: Some(false),
            tests: 1,
            elapsed_ms: 5,
            detail: "detail".into(),
        }
    }

    fn completed_report(
        source: SnapshotSource,
        verified_tree: Option<&str>,
        outcome: &str,
    ) -> local_reports::StoredReport {
        let mut report = report(source, verified_tree, "completed");
        report.result = Some(local_result(outcome));
        report
    }

    fn is_eligible(target: &MatchTarget) -> bool {
        matches!(target, MatchTarget::Eligible { .. })
    }

    #[test]
    fn accepts_only_saved_index_reports_with_a_verified_tree() {
        let eligible = completed_report(SnapshotSource::Index, Some("tree"), "failed");
        assert!(matches!(
            match_input(&eligible).unwrap(),
            MatchTarget::Eligible { base, verified_tree }
                if base == "base123" && verified_tree == "tree"
        ));
        assert!(!is_eligible(
            &match_input(&completed_report(SnapshotSource::Worktree, None, "failed")).unwrap()
        ));
        assert!(!is_eligible(
            &match_input(&completed_report(
                SnapshotSource::Worktree,
                Some("tree"),
                "failed"
            ))
            .unwrap()
        ));
        assert!(!is_eligible(
            &match_input(&completed_report(SnapshotSource::Index, None, "failed")).unwrap()
        ));
        assert!(!is_eligible(
            &match_input(&completed_report(SnapshotSource::Index, Some(""), "failed")).unwrap()
        ));
        let mut active = completed_report(SnapshotSource::Index, Some("tree"), "failed");
        active.status = "running".into();
        assert_eq!(
            match_input(&active).unwrap_err().0,
            axum::http::StatusCode::CONFLICT
        );
    }

    #[test]
    fn rejects_reports_without_a_completed_result() {
        for status in ["failed", "cancelled", "interrupted", "running"] {
            let report = report(SnapshotSource::Index, Some("tree"), status);
            assert_eq!(
                match_input(&report).unwrap_err().0,
                axum::http::StatusCode::CONFLICT,
                "status {status} without result must be rejected"
            );
            let mut report = report;
            report.result = Some(local_result("failed"));
            assert_eq!(
                match_input(&report).unwrap_err().0,
                axum::http::StatusCode::CONFLICT,
                "status {status} with result must still be rejected"
            );
        }
        // Completed status without a result is also rejected.
        let no_result = report(SnapshotSource::Index, Some("tree"), "completed");
        assert_eq!(
            match_input(&no_result).unwrap_err().0,
            axum::http::StatusCode::CONFLICT
        );
    }

    #[test]
    fn apply_match_keeps_original_verdict_and_result() {
        let mut report = completed_report(SnapshotSource::Index, Some("tree"), "failed");
        assert!(is_eligible(&match_input(&report).unwrap()));
        let original_result = report.result.clone();
        let original_status = report.status.clone();
        apply_match(&mut report, matched(true));
        assert_eq!(report.status, original_status);
        assert_eq!(report.result, original_result);
        assert_eq!(report.last_commit_match, Some(matched(true)));
    }
}
