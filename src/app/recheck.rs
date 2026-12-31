//! Explicit targeted/regression verification recheck endpoint.
//!
//! Recheck only re-runs the approved verification targets on an existing
//! same-fingerprint isolated candidate. It never calls a paid model, never
//! widens the approved test range, and records the result through the normal
//! workspace evidence and lifecycle gates. Repeating the same idempotency key
//! returns the stored review view without running tests again.

use std::path::PathBuf;
use std::time::Duration;

use axum::extract::{Path as AxumPath, State};
use axum::Json;
use serde::Deserialize;

use super::plan_store::PlanStatus;
use super::workspaces::{self, ChangesView};
use super::{ApiError, DesktopState};
use crate::delivery::regression::VerificationReport;
use crate::workspace::{AcceptanceInput, RecheckLookup, WorkspaceManager};

/// Maximum default recheck timeout when no project-scope budget applies.
const DEFAULT_RECHECK_TIMEOUT: Duration = Duration::from_secs(300);

/// Request body for `POST /api/sessions/{id}/recheck`.
#[derive(Debug, Deserialize)]
pub(super) struct RecheckRequest {
    pub revision: u32,
    pub fingerprint: String,
    pub idempotency_key: String,
}

fn map_join_error(error: tokio::task::JoinError) -> ApiError {
    ApiError::internal(error.to_string())
}

/// POST /api/sessions/{id}/recheck
pub(super) async fn recheck(
    State(state): State<DesktopState>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<RecheckRequest>,
) -> Result<Json<ChangesView>, ApiError> {
    let key = body.idempotency_key.trim().to_string();
    if key.is_empty() || key.len() > 200 {
        return Err(ApiError::bad_request(
            "idempotency_key must be a non-empty string of at most 200 characters",
        ));
    }
    // Reuse the workspace action lane so a concurrent apply/recheck returns a
    // deterministic conflict instead of running twice.
    let _permit = workspaces::action_permit(&state).await?;
    let record = workspaces::action_project(&state, &id)?;
    let project = PathBuf::from(&record.workspace);
    let plan = state.sessions.plan_for_session(&id);
    let plan_spec = plan.as_ref().and_then(|plan| plan.verification.clone());
    if let Some(plan) = &plan {
        if plan.revision != body.revision {
            return Err(ApiError::conflict(format!(
                "Plan revision is {}; reload before rechecking.",
                plan.revision
            )));
        }
        if plan
            .deadline_ms
            .is_some_and(|deadline| super::now_ms() >= deadline)
        {
            return Err(ApiError::conflict(
                "Plan expired; confirm a new budget before rechecking.",
            ));
        }
        if matches!(
            plan.status,
            PlanStatus::Planning
                | PlanStatus::Expired
                | PlanStatus::Invalidated
                | PlanStatus::Cancelled
        ) {
            return Err(ApiError::conflict(format!(
                "Plan is {} and cannot be rechecked.",
                plan.status.as_str()
            )));
        }
        for profile in &plan.team {
            if !profile.enabled {
                return Err(ApiError::conflict(format!(
                    "Agent \"{}\" is disabled",
                    profile.name.trim()
                )));
            }
        }
        if let Some(lead) = plan.team.first() {
            let workers: Vec<_> = plan.team.iter().skip(1).cloned().collect();
            if let Err(message) = crate::parallel::coding::validate_edit_permissions(lead, &workers)
            {
                return Err(ApiError::conflict(message));
            }
        }
    }

    let lookup = tokio::task::spawn_blocking({
        let project = project.clone();
        let id = id.clone();
        let key = key.clone();
        let fingerprint = body.fingerprint.clone();
        move || WorkspaceManager::recheck_target(&project, &id, body.revision, &fingerprint, &key)
    })
    .await
    .map_err(map_join_error)?
    .map_err(workspaces::map_workspace_error)?;
    let Some(lookup) = lookup else {
        return Err(ApiError::not_found("No candidate changes for this session"));
    };
    let target = match lookup {
        RecheckLookup::Cached(view) => {
            return Ok(Json(workspaces::attach_attribution(
                workspaces::to_changes_view(view),
                &state.data_dir,
                &id,
            )));
        }
        RecheckLookup::Ready(target) => target,
    };

    // The project HEAD must still match the pinned candidate base commit.
    let head = crate::workspace::discover_repository(&project)
        .map_err(workspaces::map_workspace_error)?
        .head;
    if head != target.base_commit {
        return Err(ApiError::conflict(
            "Project HEAD moved since the isolated run started; recheck refused.",
        ));
    }
    let spec = match plan_spec {
        Some(spec) if spec == target.spec => spec,
        Some(_) => {
            return Err(ApiError::conflict(
                "Verification plan changed since the candidate was approved.",
            ))
        }
        None => target.spec.clone(),
    };
    // Target permission/containment checks run before launching any process.
    {
        let spec = spec.clone();
        let execution = target.execution.clone();
        let suite = target.suite;
        tokio::task::spawn_blocking(move || spec.validate_at(suite, &execution, false))
            .await
            .map_err(map_join_error)?
            .map_err(|error| {
                ApiError::conflict(format!("Verification targets are not allowed: {error:#}"))
            })?;
    }

    let timeout = recheck_timeout(&state, &plan);
    let result = crate::delivery::recheck_candidate(
        &target.execution,
        &project,
        &target.base_commit,
        target.suite,
        spec.clone(),
        timeout,
    )
    .await;
    let (report, input) = match result {
        Ok(result) => result,
        Err(error) => {
            // Verification failures still produce a structured blocked report
            // with a concrete reason instead of silently changing state.
            let message = format!("{error:#}");
            let report = VerificationReport {
                spec: spec.clone(),
                outcome: "inconclusive".into(),
                before: "unknown".into(),
                after: "not_run".into(),
                detail: message,
                elapsed_ms: 0,
                test_digest: String::new(),
                protected_passed: false,
                ..Default::default()
            };
            let input = AcceptanceInput {
                current_tests_passed: false,
                original_tests_passed: None,
                original_replay_required: false,
                original_test_digest: None,
            };
            (report, input)
        }
    };
    let fingerprint = body.fingerprint.clone();
    let revision = body.revision;
    let session_id = id.clone();
    let project_for_record = project.clone();
    let key_for_record = key.clone();
    let view = tokio::task::spawn_blocking(move || {
        WorkspaceManager::record_recheck(
            &project_for_record,
            &session_id,
            revision,
            &fingerprint,
            &key_for_record,
            report,
            input,
        )
    })
    .await
    .map_err(map_join_error)?
    .map_err(workspaces::map_workspace_error)?;
    Ok(Json(workspaces::attach_attribution(
        workspaces::to_changes_view(view),
        &state.data_dir,
        &id,
    )))
}

fn recheck_timeout(state: &DesktopState, plan: &Option<super::plan_store::PlanRecord>) -> Duration {
    let base = state.hub.turn_timeout.min(DEFAULT_RECHECK_TIMEOUT);
    match plan.as_ref().and_then(|plan| plan.deadline_ms) {
        Some(deadline) => {
            let remaining = deadline.saturating_sub(super::now_ms());
            if remaining == 0 {
                Duration::from_secs(0)
            } else {
                base.min(Duration::from_millis(remaining))
            }
        }
        None => base,
    }
}
