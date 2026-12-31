//! Plan review lifecycle, persistence coordination and HTTP handlers (P0-01, P0-02).
//!
//! A review-plan session runs only the lead exploration and planning phase on a
//! disposable snapshot of the project HEAD, then saves the validated assignments
//! and releases its preparation resources. Approval revalidates the pinned
//! commit, team, connection revisions, suite and budget, atomically records one
//! execution id and idempotency key, and dispatches the existing execution path
//! with the approved assignments so the lead is not called again.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, bail, Result};
use axum::extract::{Path as AxumPath, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::{OwnedMutexGuard, OwnedSemaphorePermit};

use super::plan_store::{
    PlanRecord, PlanStatus, PlanStatusHint, PlanStore, DISPATCH_UNKNOWN_REASON,
    PLANNING_INTERRUPTED_REASON, PLAN_RECORD_VERSION,
};
use super::{now_ms, ApiError, DesktopState, Excerpt, SessionStatus};
use crate::config::HubConfig;
use crate::delivery::targets::VerificationSpec;
use crate::delivery::Plan;
use crate::parallel::Assignment;
use crate::registry::Profile;
use crate::runtime::budget::{Budget, BudgetReport};

/// Per-plan asynchronous serialization plus durable record storage.
pub(crate) struct PlanManager {
    store: PlanStore,
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl PlanManager {
    /// Load durable plan records. Startup reconciliation runs once the session
    /// records and recovery journals are also available.
    pub(crate) fn load(data_dir: &Path) -> Self {
        Self {
            store: PlanStore::load(data_dir),
            locks: Mutex::new(HashMap::new()),
        }
    }

    /// Reconcile interrupted plan records against restored sessions and journals.
    pub(crate) fn reconcile_startup(
        &self,
        session_status: impl Fn(&str) -> Option<SessionStatus>,
        has_recovery: impl Fn(&str) -> bool,
    ) {
        self.store.reconcile_startup(session_status, has_recovery);
    }

    /// Shared durable store.
    pub(crate) fn store(&self) -> &PlanStore {
        &self.store
    }

    fn plan_lock(&self, session_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.locks.lock().unwrap_or_else(|error| error.into_inner());
        locks
            .entry(session_id.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    /// Serialize edits, approval and cancellation for one plan.
    pub(crate) async fn lock(&self, session_id: &str) -> OwnedMutexGuard<()> {
        self.plan_lock(session_id).lock_owned().await
    }
}

/// One approved plan ready to dispatch through the validated create path.
pub(crate) struct PlanApproval {
    pub(crate) plan_session_id: String,
    pub(crate) execution_id: String,
    pub(crate) assignments: Vec<Assignment>,
    pub(crate) team: Vec<Profile>,
    /// Budget snapshot including planning consumption and review wait time.
    pub(crate) budget: BudgetReport,
    pub(crate) project_head: String,
    pub(crate) workspace: String,
    pub(crate) registry_revision: u64,
    pub(crate) connection_revisions: HashMap<String, u64>,
    pub(crate) references: Vec<Excerpt>,
    /// Verification target policy approved with the plan, if any.
    pub(crate) verification: Option<VerificationSpec>,
    /// Project execution permit acquired before the approval claim.
    pub(crate) permit: Option<OwnedSemaphorePermit>,
}

/// Public JSON plan snapshot returned by GET, PATCH and approve.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct PlanView {
    pub session_id: String,
    pub status: PlanStatus,
    pub revision: u32,
    pub assignments: Vec<Assignment>,
    /// Optional verification target policy for targeted/regression plans.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verification: Option<VerificationSpec>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deadline_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub budget: Option<BudgetReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl PlanView {
    fn from_record(record: &PlanRecord) -> Self {
        Self {
            session_id: record.session_id.clone(),
            status: record.status,
            revision: record.revision,
            assignments: record.assignments.clone(),
            verification: record.verification.clone(),
            execution_id: record.execution_id.clone(),
            deadline_ms: record.deadline_ms,
            budget: record.budget.clone(),
            reason: record.reason.clone(),
        }
    }
}

/// Plan endpoint error. When a current plan snapshot exists it is merged into
/// the JSON body together with `error` so stale revisions return the current
/// revision without a silent merge.
pub(super) struct PlanError {
    status: StatusCode,
    message: String,
    view: Option<PlanView>,
}

impl PlanError {
    fn bad_request(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: message.into(),
            view: None,
        }
    }

    fn not_found(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            message: message.into(),
            view: None,
        }
    }

    fn conflict(message: impl Into<String>, view: PlanView) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            message: message.into(),
            view: Some(view),
        }
    }

    fn internal(message: impl Into<String>, view: Option<PlanView>) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: message.into(),
            view,
        }
    }
}

impl IntoResponse for PlanError {
    fn into_response(self) -> Response {
        let mut value = match &self.view {
            Some(view) => serde_json::to_value(view).unwrap_or_else(|_| json!({})),
            None => json!({}),
        };
        if let Some(object) = value.as_object_mut() {
            object.insert("error".into(), json!(self.message));
        } else {
            value = json!({ "error": self.message });
        }
        (self.status, Json(value)).into_response()
    }
}

/// Resolve the plan owned by or linked to one session id.
pub(crate) fn plan_for_session(state: &DesktopState, id: &str) -> Option<PlanRecord> {
    state.sessions.plan_for_session(id)
}

/// Lightweight effective status hint for frequent session list and detail
/// polls. Only the stored status, wall-clock deadline and planning session
/// status are used; definitive environment checks stay on /plan and writes.
pub(crate) fn hint_status(hint: &PlanStatusHint, session_status: &SessionStatus) -> PlanStatus {
    match hint.status {
        PlanStatus::AwaitingReview
            if hint
                .deadline_ms
                .is_some_and(|deadline| now_ms() >= deadline) =>
        {
            PlanStatus::Expired
        }
        PlanStatus::Planning if *session_status == SessionStatus::Failed => PlanStatus::Invalidated,
        status => status,
    }
}

/// Lightweight plan hint for one session id. This uses the indexed lookup and
/// never performs Git, registry or connection discovery or clones the full
/// plan record.
pub(crate) fn plan_hint_for_session(state: &DesktopState, id: &str) -> Option<PlanStatusHint> {
    state.sessions.plans.store().status_hint(id)
}

/// Derive the current status of a record from deadline and environment state.
/// GET /plan uses this without writing; PATCH and approve persist terminal
/// transitions through `reconcile_and_persist`.
fn effective_status(state: &DesktopState, record: &PlanRecord) -> (PlanStatus, Option<String>) {
    let now = now_ms();
    match record.status {
        PlanStatus::AwaitingReview => {
            if record.deadline_ms.is_some_and(|deadline| now >= deadline) {
                return (
                    PlanStatus::Expired,
                    Some("Plan expired before approval.".to_string()),
                );
            }
            if let Some(reason) = invalidation_reason(state, record) {
                return (PlanStatus::Invalidated, Some(reason));
            }
            if let Some(reason) = budget_invalidation_reason(record) {
                return (PlanStatus::Invalidated, Some(reason));
            }
            (record.status, record.reason.clone())
        }
        PlanStatus::Planning => {
            if state.sessions.session_status(&record.session_id) == Some(SessionStatus::Failed) {
                return (
                    PlanStatus::Invalidated,
                    Some(PLANNING_INTERRUPTED_REASON.to_string()),
                );
            }
            (record.status, record.reason.clone())
        }
        _ => (record.status, record.reason.clone()),
    }
}

/// Persist an effective terminal transition discovered while reading a plan.
fn reconcile_and_persist(state: &DesktopState, record: &mut PlanRecord) -> Result<(), PlanError> {
    let (status, reason) = effective_status(state, record);
    if status == record.status && reason == record.reason {
        return Ok(());
    }
    record.status = status;
    record.reason = reason;
    record.updated_at_ms = now_ms();
    state
        .sessions
        .plans
        .store()
        .save(record.clone())
        .map_err(|error| PlanError::internal(format!("Cannot save plan state: {error:#}"), None))?;
    Ok(())
}

/// Return a stable invalidation reason when the pinned environment changed.
fn invalidation_reason(state: &DesktopState, record: &PlanRecord) -> Option<String> {
    match crate::workspace::discover_repository(Path::new(&record.workspace)) {
        Ok(repo) if repo.head == record.project_head => {}
        Ok(_) => {
            return Some(
                "Project commit changed since the plan was generated. Generate a new plan."
                    .to_string(),
            )
        }
        Err(_) => {
            return Some("Project is unavailable or is no longer a Git repository.".to_string())
        }
    }
    {
        let guard = state
            .sessions
            .registry
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let Ok(registry) = guard.as_ref() else {
            return Some("Agent configuration is unavailable.".to_string());
        };
        if registry.revision != record.registry_revision {
            return Some("Agent configuration changed since the plan was generated.".to_string());
        }
        for stored in &record.team {
            let Some(current) = registry
                .profiles
                .iter()
                .find(|profile| profile.id == stored.id)
            else {
                return Some("Team profiles changed since the plan was generated.".to_string());
            };
            if !super::recovery::same_profile(stored, current) {
                return Some("Team profiles changed since the plan was generated.".to_string());
            }
        }
    }
    if let Some(lead) = record.team.first() {
        let workers: Vec<Profile> = record.team.iter().skip(1).cloned().collect();
        if crate::parallel::coding::validate_edit_permissions(lead, &workers).is_err() {
            return Some("Team permissions no longer allow parallel coding.".to_string());
        }
    }
    for (connection_id, revision) in &record.connection_revisions {
        let Ok(connection) = crate::connections::get(&state.data_dir, connection_id) else {
            return Some("Connection changed since the plan was generated.".to_string());
        };
        if connection.revision != *revision {
            return Some("Connection changed since the plan was generated.".to_string());
        }
    }
    for profile in &record.team {
        if profile.engine != "api" {
            continue;
        }
        let connection_id = profile.connection_id.trim();
        if connection_id.is_empty() || !record.connection_revisions.contains_key(connection_id) {
            return Some("Team connection is no longer pinned.".to_string());
        }
        let Ok(connection) = crate::connections::get(&state.data_dir, connection_id) else {
            return Some("Connection changed since the plan was generated.".to_string());
        };
        if !connection.enabled {
            return Some(format!(
                "Connection \"{}\" is disabled.",
                connection.name.trim()
            ));
        }
        if connection.auth_mode != "none" && !connection.has_key {
            return Some(format!(
                "Credentials for connection \"{}\" are unavailable.",
                connection.name.trim()
            ));
        }
    }
    None
}

/// Validate the persisted planning budget without review wait adjustments.
fn budget_invalidation_reason(record: &PlanRecord) -> Option<String> {
    let Some(budget) = &record.budget else {
        return Some("No plan budget snapshot is available.".to_string());
    };
    super::recovery::validate_prior_budget(budget)
        .err()
        .map(|reason| format!("Budget cannot fund execution: {reason}"))
}

/// Result of preparing the prior budget for an approved execution.
#[derive(Debug, PartialEq, Eq)]
enum BudgetCheck {
    Ready(BudgetReport),
    Expired,
    Invalid(String),
}

/// Build the prior budget snapshot for execution, charging review wait time
/// against the original wall-clock deadline and keeping planning consumption.
fn execution_budget(record: &PlanRecord, now_ms: u64) -> BudgetCheck {
    let Some(mut prior) = record.budget.clone() else {
        return BudgetCheck::Invalid("No plan budget snapshot is available.".to_string());
    };
    if let Some(deadline) = record.deadline_ms {
        if now_ms >= deadline {
            return BudgetCheck::Expired;
        }
        if let Some(max_seconds) = prior.limits.max_seconds {
            let max_ms = max_seconds.saturating_mul(1000);
            let remaining = deadline.saturating_sub(now_ms);
            let consumed = max_ms.saturating_sub(remaining);
            prior.elapsed_ms = prior.elapsed_ms.max(consumed);
        }
    }
    if let Err(reason) = super::recovery::validate_prior_budget(&prior) {
        return BudgetCheck::Invalid(format!("Budget cannot fund execution: {reason}"));
    }
    BudgetCheck::Ready(prior)
}

/// Decision for one approval attempt against the stored plan.
#[derive(Debug, PartialEq, Eq)]
enum ApprovalDecision {
    Proceed,
    Idempotent,
    Conflict(String),
}

/// Decide whether an approve request may claim dispatch, is an idempotent retry
/// returning the original execution id, or must fail without side effects.
fn approval_decision(
    record: &PlanRecord,
    revision: u32,
    idempotency_key: &str,
    now: u64,
) -> ApprovalDecision {
    match record.status {
        PlanStatus::AwaitingReview => {
            if record.deadline_ms.is_some_and(|deadline| now >= deadline) {
                return ApprovalDecision::Conflict("Plan expired before approval.".into());
            }
            if record.revision != revision {
                return ApprovalDecision::Conflict(format!(
                    "Plan revision is {}; reload before approving.",
                    record.revision
                ));
            }
            ApprovalDecision::Proceed
        }
        PlanStatus::Starting | PlanStatus::Running | PlanStatus::Approved => {
            if record.status == PlanStatus::Starting && record.dispatch_unknown {
                return ApprovalDecision::Conflict(
                    record
                        .reason
                        .clone()
                        .unwrap_or_else(|| DISPATCH_UNKNOWN_REASON.to_string()),
                );
            }
            if record.idempotency_key.as_deref() == Some(idempotency_key) {
                if record.approved_revision == Some(revision) || record.revision == revision {
                    ApprovalDecision::Idempotent
                } else {
                    ApprovalDecision::Conflict(format!(
                        "Plan revision is {}; reload before approving.",
                        record.revision
                    ))
                }
            } else {
                ApprovalDecision::Conflict("Plan has already been approved for execution.".into())
            }
        }
        PlanStatus::Planning => ApprovalDecision::Conflict("Plan is still being prepared.".into()),
        PlanStatus::Cancelled | PlanStatus::Expired | PlanStatus::Invalidated => {
            ApprovalDecision::Conflict(
                record
                    .reason
                    .clone()
                    .unwrap_or_else(|| format!("Plan is {}.", record.status.as_str())),
            )
        }
    }
}

fn persist_terminal(
    state: &DesktopState,
    session_id: &str,
    status: PlanStatus,
    reason: &str,
) -> Result<PlanRecord, PlanError> {
    let now = now_ms();
    state
        .sessions
        .plans
        .store()
        .update(session_id, |record| {
            record.status = status;
            record.reason = Some(reason.to_string());
            record.dispatch_unknown = false;
            record.updated_at_ms = now;
            Ok(())
        })
        .map_err(|error| PlanError::internal(format!("Cannot save plan state: {error:#}"), None))
}

/// Validate that a regression test is owned by one of the saved workers.
fn validate_verification_member(
    spec: &VerificationSpec,
    workers: &[Profile],
) -> std::result::Result<(), String> {
    let Some(regression) = &spec.regression else {
        return Ok(());
    };
    if !workers
        .iter()
        .any(|worker| worker.id == regression.worker_id)
    {
        return Err(format!(
            "Regression worker '{}' is not a member of the saved team",
            regression.worker_id
        ));
    }
    Ok(())
}

/// Structural verification checks that do not inspect test path syntax or the
/// filesystem. Target path safety, target shape and existence are checked by
/// `validate_at` at approval so a saved plan with invalid paths stays editable.
fn validate_verification_shape(
    spec: &VerificationSpec,
    suite: crate::delivery::Suite,
) -> std::result::Result<(), String> {
    use crate::delivery::Suite;
    if spec.scope != "targeted" && spec.scope != "suite" {
        return Err("Verification scope must be \"targeted\" or \"suite\"".into());
    }
    if spec.reason.chars().count() > 2_000 || spec.reason.contains('\0') {
        return Err("Verification reason is invalid".into());
    }
    match suite {
        Suite::Python => {
            if spec.scope != "suite" {
                return Err("Targeted verification is not supported for Python".into());
            }
            if !spec.targets.is_empty() {
                return Err("Suite verification cannot list targets".into());
            }
            if spec.regression.is_some() {
                return Err("Regression verification is only supported for Node".into());
            }
        }
        Suite::Node => {
            if spec.scope == "suite" {
                if !spec.targets.is_empty() {
                    return Err("Suite verification cannot list targets".into());
                }
                if spec.regression.is_some() {
                    return Err("Regression verification requires targeted scope".into());
                }
            } else if spec.targets.is_empty() {
                return Err("Targeted verification requires at least one Node test file".into());
            } else if spec.targets.len() > 64 {
                return Err("Too many verification targets (maximum 64)".into());
            }
        }
        Suite::Cargo => {
            if spec.scope == "suite" {
                if !spec.targets.is_empty() {
                    return Err("Suite verification cannot list targets".into());
                }
                if spec.regression.is_some() {
                    return Err("Regression verification is not supported for Cargo".into());
                }
            } else {
                if spec.regression.is_some() {
                    return Err(
                        "Regression verification is not supported for Cargo; use targeted verification"
                            .into(),
                    );
                }
                if spec.targets.len() != 1 {
                    return Err(
                        "Cargo targeted verification requires exactly one package:test target"
                            .into(),
                    );
                }
            }
        }
    }
    Ok(())
}

/// Syntax and policy validation shared by plan preparation and PATCH edits.
///
/// Target existence and project-root path safety are checked only at approval
/// (`validate_at`) so a plan with an invalid target stays editable.
fn validate_verification_syntax(
    spec: &VerificationSpec,
    suite: crate::delivery::Suite,
    mode: Option<&str>,
    workers: &[Profile],
    full_suite_confirmed: bool,
) -> std::result::Result<(), String> {
    // Targeted and regression plans are scoped to their approved targets and
    // may never widen to the full suite, even when the session request carried
    // a full-suite confirmation flag for some other reason.
    if matches!(mode, Some("targeted" | "regression")) && spec.scope == "suite" {
        return Err("Targeted or regression verification cannot widen to the full suite".into());
    }
    validate_verification_shape(spec, suite)?;
    validate_verification_member(spec, workers)?;
    if spec.scope == "suite" && !full_suite_confirmed {
        return Err(
            "Full-suite verification requires explicit confirmation on the session request".into(),
        );
    }
    if let Some(mode) = mode {
        match mode {
            "regression" => {
                if suite != crate::delivery::Suite::Node {
                    return Err("Regression verification requires the Node test suite".into());
                }
                if spec.regression.is_none() {
                    return Err(
                        "Regression verification requires a regression test specification".into(),
                    );
                }
            }
            "targeted" => {
                if spec.regression.is_some() {
                    return Err("verification.regression is only allowed in regression mode".into());
                }
            }
            other => return Err(format!("Unsupported verification mode '{other}'")),
        }
    }
    Ok(())
}

/// Validate that a saved plan is still authorized to run its tests at approval.
///
/// Scoped modes require a saved specification and can never widen to the full
/// suite. Legacy plans without a specification run the full suite and therefore
/// need the same explicit one-time consent as a fresh full-suite request.
fn validate_approval_verification(record: &PlanRecord) -> std::result::Result<(), String> {
    let workers: Vec<Profile> = record.team.iter().skip(1).cloned().collect();
    match record.verification_mode.as_deref() {
        Some(mode) => {
            let Some(spec) = record.verification.as_ref() else {
                return Err("Requested verification mode has no saved verification plan.".into());
            };
            validate_verification_syntax(
                spec,
                record.delivery.suite,
                Some(mode),
                &workers,
                record.full_suite_confirmed,
            )
        }
        None => {
            if let Some(spec) = record.verification.as_ref() {
                validate_verification_syntax(
                    spec,
                    record.delivery.suite,
                    None,
                    &workers,
                    record.full_suite_confirmed,
                )
            } else if !record.full_suite_confirmed {
                Err(
                    "Full-suite verification requires explicit confirmation on the session request"
                        .into(),
                )
            } else {
                Ok(())
            }
        }
    }
}

/// GET /api/sessions/{id}/plan
pub(super) async fn get_plan(
    State(state): State<DesktopState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<PlanView>, PlanError> {
    let Some(record) = plan_for_session(&state, &id) else {
        return Err(PlanError::not_found("plan not found"));
    };
    // Reads stay side-effect free: expiry and invalidation are derived from
    // the stored record and current environment without writing the plan.
    let (status, reason) = effective_status(&state, &record);
    let mut view = PlanView::from_record(&record);
    view.status = status;
    view.reason = reason;
    Ok(Json(view))
}

/// Request body for PATCH /api/sessions/{id}/plan.
#[derive(Debug, Deserialize)]
pub(super) struct PatchPlanBody {
    revision: u32,
    assignments: Vec<Assignment>,
    /// Optional edited verification targets. Omitted keeps the stored spec.
    #[serde(default)]
    verification: Option<VerificationSpec>,
}

/// PATCH /api/sessions/{id}/plan
pub(super) async fn patch_plan(
    State(state): State<DesktopState>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<PatchPlanBody>,
) -> Result<Json<PlanView>, PlanError> {
    let Some(initial) = plan_for_session(&state, &id) else {
        return Err(PlanError::not_found("plan not found"));
    };
    let _guard = state.sessions.plans.lock(&initial.session_id).await;
    let Some(mut record) = state.sessions.plans.store().get(&initial.session_id) else {
        return Err(PlanError::not_found("plan not found"));
    };
    reconcile_and_persist(&state, &mut record)?;
    if record.status != PlanStatus::AwaitingReview {
        return Err(PlanError::conflict(
            "Plan can no longer be edited.",
            PlanView::from_record(&record),
        ));
    }
    if body.revision != record.revision {
        return Err(PlanError::conflict(
            format!(
                "Plan revision is {}; reload before saving.",
                record.revision
            ),
            PlanView::from_record(&record),
        ));
    }
    let workers: Vec<Profile> = record.team.iter().skip(1).cloned().collect();
    let normalized = crate::parallel::validate_assignments(&body.assignments, &workers)
        .map_err(|message| PlanError::bad_request(message))?;
    if let Some(spec) = &body.verification {
        validate_verification_syntax(
            spec,
            record.delivery.suite,
            record.verification_mode.as_deref(),
            &workers,
            record.full_suite_confirmed,
        )
        .map_err(PlanError::bad_request)?;
    }
    let updated = state
        .sessions
        .plans
        .store()
        .update(&record.session_id, |stored| {
            if stored.status != PlanStatus::AwaitingReview || stored.revision != body.revision {
                bail!("Plan changed while saving");
            }
            stored.assignments = normalized.clone();
            if let Some(spec) = body.verification.clone() {
                stored.verification = Some(spec);
            }
            // Every edit, including target or criterion changes, produces a
            // new revision so stale approvals and evidence cannot reuse it.
            stored.revision = stored.revision.saturating_add(1);
            stored.updated_at_ms = now_ms();
            Ok(())
        })
        .map_err(|error| {
            PlanError::internal(
                format!("Cannot save plan: {error:#}"),
                Some(PlanView::from_record(&record)),
            )
        })?;
    Ok(Json(PlanView::from_record(&updated)))
}

/// Roll back an approval claim if the request future is dropped before the
/// execution session is created, so an aborted request never strands the plan
/// in `starting` without a session.
struct ApprovalClaimGuard {
    state: DesktopState,
    plan_session_id: String,
    execution_id: String,
    armed: bool,
}

impl ApprovalClaimGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for ApprovalClaimGuard {
    fn drop(&mut self) {
        if !self.armed || self.state.sessions.get(&self.execution_id).is_some() {
            return;
        }
        let now = now_ms();
        let _ = self
            .state
            .sessions
            .plans
            .store()
            .update(&self.plan_session_id, |stored| {
                if stored.status == PlanStatus::Starting
                    && stored.execution_id.as_deref() == Some(self.execution_id.as_str())
                {
                    stored.status = PlanStatus::AwaitingReview;
                    stored.execution_id = None;
                    stored.idempotency_key = None;
                    stored.approved_revision = None;
                    stored.dispatch_unknown = false;
                    stored.reason = None;
                    stored.updated_at_ms = now;
                }
                Ok(())
            });
    }
}

/// Request body for POST /api/sessions/{id}/plan/approve.
#[derive(Debug, Deserialize)]
pub(super) struct ApprovePlanBody {
    revision: u32,
    idempotency_key: String,
}

/// POST /api/sessions/{id}/plan/approve
pub(super) async fn approve_plan(
    State(state): State<DesktopState>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<ApprovePlanBody>,
) -> Result<Json<PlanView>, PlanError> {
    let Some(initial) = plan_for_session(&state, &id) else {
        return Err(PlanError::not_found("plan not found"));
    };
    let _guard = state.sessions.plans.lock(&initial.session_id).await;
    let Some(mut record) = state.sessions.plans.store().get(&initial.session_id) else {
        return Err(PlanError::not_found("plan not found"));
    };
    reconcile_and_persist(&state, &mut record)?;
    let key = body.idempotency_key.trim().to_string();
    if key.is_empty() || key.len() > 200 {
        return Err(PlanError::bad_request(
            "idempotency_key must be a non-empty string of at most 200 characters",
        ));
    }
    let now = now_ms();
    match approval_decision(&record, body.revision, &key, now) {
        ApprovalDecision::Idempotent => {
            return Ok(Json(PlanView::from_record(&record)));
        }
        ApprovalDecision::Conflict(message) => {
            return Err(PlanError::conflict(message, PlanView::from_record(&record)));
        }
        ApprovalDecision::Proceed => {}
    }

    // Revalidate saved verification authorization and targets right before
    // approval. Invalid targets keep the plan awaiting review and editable,
    // while missing consent or a missing specification never widens a run.
    if let Err(reason) = validate_approval_verification(&record) {
        return Err(PlanError::conflict(reason, PlanView::from_record(&record)));
    }
    if let Some(spec) = &record.verification {
        if let Err(error) =
            spec.validate_at(record.delivery.suite, Path::new(&record.workspace), true)
        {
            return Err(PlanError::conflict(
                format!("Verification targets are invalid: {error:#}"),
                PlanView::from_record(&record),
            ));
        }
    }

    // Acquire the project execution right before changing any plan state. A
    // busy project keeps the plan awaiting review so another attempt can work.
    let permit = match state.sessions.lane.clone().try_acquire_owned() {
        Ok(permit) => permit,
        Err(_) => {
            return Err(PlanError::conflict(
                "Project is busy. The plan remains awaiting review.",
                PlanView::from_record(&record),
            ));
        }
    };

    let prior = match execution_budget(&record, now) {
        BudgetCheck::Ready(prior) => prior,
        BudgetCheck::Expired => {
            let updated = persist_terminal(
                &state,
                &record.session_id,
                PlanStatus::Expired,
                "Plan expired before approval.",
            )?;
            return Err(PlanError::conflict(
                "Plan expired before approval.",
                PlanView::from_record(&updated),
            ));
        }
        BudgetCheck::Invalid(reason) => {
            let updated =
                persist_terminal(&state, &record.session_id, PlanStatus::Invalidated, &reason)?;
            return Err(PlanError::conflict(reason, PlanView::from_record(&updated)));
        }
    };
    if let Err(error) = super::workspaces::check_available(
        &state.data_dir,
        Path::new(&record.workspace),
        record.delivery.suite,
        record.new_baseline,
    ) {
        let reason = format!("Test baseline is no longer valid: {}", error.1);
        let updated =
            persist_terminal(&state, &record.session_id, PlanStatus::Invalidated, &reason)?;
        return Err(PlanError::conflict(reason, PlanView::from_record(&updated)));
    }

    let execution_id = uuid::Uuid::new_v4().to_string();
    let approved_revision = record.revision;
    let claimed = state
        .sessions
        .plans
        .store()
        .update(&record.session_id, |stored| {
            if approval_decision(stored, body.revision, &key, now) != ApprovalDecision::Proceed {
                bail!("Plan changed before approval");
            }
            stored.status = PlanStatus::Starting;
            stored.execution_id = Some(execution_id.clone());
            stored.idempotency_key = Some(key.clone());
            stored.approved_revision = Some(approved_revision);
            stored.dispatch_unknown = false;
            stored.reason = None;
            stored.updated_at_ms = now;
            Ok(())
        })
        .map_err(|error| {
            PlanError::internal(
                format!("Cannot save approval: {error:#}"),
                Some(PlanView::from_record(&record)),
            )
        })?;
    let mut claim_guard = ApprovalClaimGuard {
        state: state.clone(),
        plan_session_id: claimed.session_id.clone(),
        execution_id: execution_id.clone(),
        armed: true,
    };
    // The plan was saved before approval, so the planning session is finished
    // even if its completion write has not landed yet. This keeps the linked
    // approval child acceptable to the existing history parent validation.
    state
        .sessions
        .complete_planning_session(&claimed.session_id);

    let lead = claimed
        .team
        .first()
        .cloned()
        .ok_or_else(|| PlanError::internal("Plan team is missing", None))?;
    let workers: Vec<Profile> = claimed.team.iter().skip(1).cloned().collect();
    let raw_request = json!({
        "task": claimed.task.clone(),
        "profile_id": lead.id,
        "peer_review": false,
        "parallel_ids": workers.iter().map(|worker| worker.id.clone()).collect::<Vec<_>>(),
        "delivery": claimed.delivery,
        "project": claimed.workspace.clone(),
        "isolate": true,
        "project_scope": true,
        "review_plan": true,
        "verification_mode": claimed.verification_mode.clone(),
        "full_suite_confirmed": claimed.full_suite_confirmed,
        "new_baseline": claimed.new_baseline,
        "connection_revisions": claimed.connection_revisions.clone(),
        "revision": claimed.registry_revision,
        "limits": prior.limits,
    });
    let approval = PlanApproval {
        plan_session_id: claimed.session_id.clone(),
        execution_id: execution_id.clone(),
        assignments: claimed.assignments.clone(),
        team: claimed.team.clone(),
        budget: prior,
        project_head: claimed.project_head.clone(),
        workspace: claimed.workspace.clone(),
        registry_revision: claimed.registry_revision,
        connection_revisions: claimed.connection_revisions.clone(),
        references: claimed.references.clone(),
        verification: claimed.verification.clone(),
        permit: Some(permit),
    };
    let created = Box::pin(super::create_session_inner(
        state.clone(),
        raw_request,
        None,
        Some(approval),
    ))
    .await;
    claim_guard.disarm();
    match created {
        Ok(_) => {
            let latest = state
                .sessions
                .plans
                .store()
                .get(&claimed.session_id)
                .unwrap_or(claimed);
            Ok(Json(PlanView::from_record(&latest)))
        }
        Err(error) => {
            // The session record is only appended after validation succeeds.
            // If it exists, dispatch began and approval must stay recorded.
            if state.sessions.get(&execution_id).is_some() {
                let latest = state
                    .sessions
                    .plans
                    .store()
                    .get(&claimed.session_id)
                    .unwrap_or(claimed);
                return Ok(Json(PlanView::from_record(&latest)));
            }
            let internal = error.0 == StatusCode::INTERNAL_SERVER_ERROR;
            let updated = state
                .sessions
                .plans
                .store()
                .update(&claimed.session_id, |stored| {
                    if stored.status == PlanStatus::Starting
                        && stored.execution_id.as_deref() == Some(execution_id.as_str())
                    {
                        if internal {
                            stored.status = PlanStatus::AwaitingReview;
                            stored.execution_id = None;
                            stored.idempotency_key = None;
                            stored.approved_revision = None;
                            stored.reason = None;
                        } else {
                            stored.status = PlanStatus::Invalidated;
                            stored.reason = Some(error.1.clone());
                            stored.execution_id = None;
                            stored.idempotency_key = None;
                            stored.approved_revision = None;
                        }
                        stored.updated_at_ms = now_ms();
                    }
                    Ok(())
                })
                .unwrap_or(claimed);
            Err(PlanError {
                status: error.0,
                message: error.1,
                view: Some(PlanView::from_record(&updated)),
            })
        }
    }
}

/// Mark an execution-backed plan running once the execution task starts.
pub(crate) fn mark_plan_running(sessions: &super::SessionStore, plan_session_id: &str) {
    let Some(record) = sessions.plans.store().get(plan_session_id) else {
        return;
    };
    if record.status != PlanStatus::Starting {
        return;
    }
    let now = now_ms();
    if let Err(error) = sessions.plans.store().update(plan_session_id, |stored| {
        if stored.status == PlanStatus::Starting {
            stored.status = PlanStatus::Running;
            stored.dispatch_unknown = false;
            stored.reason = None;
            stored.updated_at_ms = now;
        }
        Ok(())
    }) {
        eprintln!("navo: cannot mark plan running: {error:#}");
    }
}

/// Finish an execution-backed plan after its task ends. Cancellation is never
/// overwritten by a terminal approved state.
pub(crate) fn finish_plan_execution(
    sessions: &super::SessionStore,
    plan_session_id: &str,
    cancelled: bool,
    report: Option<BudgetReport>,
) {
    let Some(record) = sessions.plans.store().get(plan_session_id) else {
        return;
    };
    if !matches!(record.status, PlanStatus::Starting | PlanStatus::Running) {
        return;
    }
    let now = now_ms();
    if let Err(error) = sessions.plans.store().update(plan_session_id, |stored| {
        if matches!(stored.status, PlanStatus::Starting | PlanStatus::Running) {
            stored.status = if cancelled {
                PlanStatus::Cancelled
            } else {
                PlanStatus::Approved
            };
            stored.dispatch_unknown = false;
            if let Some(report) = report {
                stored.budget = Some(report);
            }
            stored.updated_at_ms = now;
        }
        Ok(())
    }) {
        eprintln!("navo: cannot finish plan execution: {error:#}");
    }
}

/// Record a failed planning preparation as invalidated.
pub(crate) fn mark_planning_failed(
    sessions: &super::SessionStore,
    session_id: &str,
    message: &str,
) {
    let Some(record) = sessions.plans.store().get(session_id) else {
        return;
    };
    if record.status != PlanStatus::Planning {
        return;
    }
    let reason: String = {
        let mut bounded = message.chars().take(500).collect::<String>();
        if bounded.is_empty() {
            bounded = "Planning failed.".to_string();
        }
        bounded
    };
    let now = now_ms();
    if let Err(error) = sessions.plans.store().update(session_id, |stored| {
        if stored.status == PlanStatus::Planning {
            stored.status = PlanStatus::Invalidated;
            stored.reason = Some(reason.clone());
            stored.updated_at_ms = now;
        }
        Ok(())
    }) {
        eprintln!("navo: cannot record plan failure: {error:#}");
    }
}

/// Cancel a plan that is still active (used when a preparation/execution task
/// is cancelled through its stop signal).
pub(crate) fn cancel_active_plan(sessions: &super::SessionStore, plan_session_id: &str) {
    let Some(record) = sessions.plans.store().get(plan_session_id) else {
        return;
    };
    if !matches!(
        record.status,
        PlanStatus::Planning
            | PlanStatus::AwaitingReview
            | PlanStatus::Starting
            | PlanStatus::Running
    ) {
        return;
    }
    let now = now_ms();
    if let Err(error) = sessions.plans.store().update(plan_session_id, |stored| {
        if matches!(
            stored.status,
            PlanStatus::Planning
                | PlanStatus::AwaitingReview
                | PlanStatus::Starting
                | PlanStatus::Running
        ) {
            stored.status = PlanStatus::Cancelled;
            stored.dispatch_unknown = false;
            stored.updated_at_ms = now;
        }
        Ok(())
    }) {
        eprintln!("navo: cannot cancel plan: {error:#}");
    }
}

/// Cancel a session that owns or is linked to a reviewed plan.
pub(crate) async fn cancel_plan_session(
    state: &DesktopState,
    request_id: &str,
    plan_session_id: &str,
) -> Result<StatusCode, ApiError> {
    let _guard = state.sessions.plans.lock(plan_session_id).await;
    let Some(record) = state.sessions.plans.store().get(plan_session_id) else {
        return Err(ApiError::conflict("Task is no longer active"));
    };
    let (effective, effective_reason) = effective_status(state, &record);
    let active_plan = matches!(
        effective,
        PlanStatus::Planning
            | PlanStatus::AwaitingReview
            | PlanStatus::Starting
            | PlanStatus::Running
    );
    if active_plan {
        let now = now_ms();
        state
            .sessions
            .plans
            .store()
            .update(plan_session_id, |stored| {
                if matches!(
                    stored.status,
                    PlanStatus::Planning
                        | PlanStatus::AwaitingReview
                        | PlanStatus::Starting
                        | PlanStatus::Running
                ) {
                    stored.status = PlanStatus::Cancelled;
                    stored.dispatch_unknown = false;
                    stored.updated_at_ms = now;
                }
                Ok(())
            })
            .map_err(|error| ApiError::internal(format!("Cannot cancel plan: {error:#}")))?;
    } else if matches!(effective, PlanStatus::Expired | PlanStatus::Invalidated)
        && record.status != effective
    {
        // An explicit mutating cancel also persists a freshly discovered
        // terminal expiry or invalidation instead of leaving the stored record
        // in an active status.
        state
            .sessions
            .plans
            .store()
            .update(plan_session_id, |stored| {
                if matches!(
                    stored.status,
                    PlanStatus::Planning | PlanStatus::AwaitingReview
                ) {
                    stored.status = effective;
                    stored.reason = effective_reason.clone();
                    stored.dispatch_unknown = false;
                    stored.updated_at_ms = now_ms();
                }
                Ok(())
            })
            .map_err(|error| ApiError::internal(format!("Cannot cancel plan: {error:#}")))?;
    }

    let mut targets: Vec<String> = Vec::new();
    let mut candidates = vec![
        Some(plan_session_id.to_string()),
        record.execution_id.clone(),
        Some(request_id.to_string()),
    ];
    candidates.extend(record.continuation_ids.iter().cloned().map(Some));
    for candidate in candidates {
        if let Some(target) = candidate {
            if !targets.contains(&target) {
                targets.push(target);
            }
        }
    }
    let mut stopped = false;
    for target in &targets {
        let tx = state
            .sessions
            .stops
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(target);
        if let Some(tx) = tx {
            let _ = tx.send(());
            stopped = true;
        }
        if let Some(handle) = state
            .sessions
            .steers
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(target)
        {
            handle.close();
        }
        state.sessions.recoveries.clear_session(target);
    }
    if !active_plan && !stopped {
        return Err(ApiError::conflict("Task is no longer active"));
    }
    // Mark the plan session itself cancelled once its plan is cancelled (for
    // example while the saved plan awaited review).
    if active_plan {
        let updated = {
            let mut map = state.sessions.lock();
            if let Some(session) = map.get_mut(plan_session_id) {
                if matches!(
                    session.status,
                    SessionStatus::Completed | SessionStatus::Queued | SessionStatus::Running
                ) {
                    session.status = SessionStatus::Cancelled;
                    session.live.clear();
                    session.updated_at_ms = now_ms();
                    Some(session.clone())
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some(session) = updated {
            state.sessions.persist(&session);
        }
    }
    Ok(StatusCode::ACCEPTED)
}

/// Input needed to run the lead planning phase for review.
pub(crate) struct PreparationInput {
    pub plans: Arc<PlanManager>,
    pub data_dir: PathBuf,
    pub session_id: String,
    pub project: PathBuf,
    pub project_head: String,
    pub task: String,
    pub lead: Profile,
    pub workers: Vec<Profile>,
    pub hub: HubConfig,
    pub sink: crate::orchestrator::EventSink,
    pub budget: Budget,
    /// Requested verification mode (`targeted` or `regression`), if any.
    pub verification_mode: Option<String>,
    /// Whether the user explicitly confirmed full-suite scope.
    pub full_suite_confirmed: bool,
    /// Suite used to validate the planned verification targets.
    pub suite: crate::delivery::Suite,
}

/// RAII guard removing the disposable planning snapshot worktree.
struct SnapshotGuard {
    project: PathBuf,
    path: PathBuf,
    armed: bool,
}

impl SnapshotGuard {
    fn create(
        project: &Path,
        project_head: &str,
        data_dir: &Path,
        _session_id: &str,
    ) -> Result<Self> {
        let root = data_dir.join("workspaces").join("plan-snapshots");
        // Use a compact random basename instead of session id plus full UUID:
        // Windows Git rejects long worktree paths with "$GIT_DIR too big", and
        // a 16-hex-character suffix still keeps snapshot names unique.
        let suffix = uuid::Uuid::new_v4().simple().to_string();
        let path = root.join(format!("p{}", &suffix[..16]));
        crate::workspace::git::add_detached_worktree(project, project_head, &path)
            .map_err(|error| anyhow!("Cannot create disposable plan snapshot: {error}"))?;
        Ok(Self {
            project: project.to_path_buf(),
            path,
            armed: true,
        })
    }

    fn cleanup(&mut self) {
        if !self.armed {
            return;
        }
        self.armed = false;
        match crate::workspace::git::remove_worktree(&self.project, &self.path) {
            Ok(true) => {}
            Ok(false) => {
                let _ = std::fs::remove_dir_all(&self.path);
            }
            Err(error) => {
                eprintln!("navo: cannot remove plan snapshot worktree: {error}");
                let _ = std::fs::remove_dir_all(&self.path);
            }
        }
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::remove_dir(parent);
        }
    }
}

impl Drop for SnapshotGuard {
    fn drop(&mut self) {
        self.cleanup();
    }
}

/// Run preparation behind a boxed future so callers (such as `tokio::spawn`)
/// do not have to name or poll a deeply nested future type.
pub(crate) fn run_preparation(
    input: PreparationInput,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send>> {
    Box::pin(run_preparation_inner(input))
}

/// Run the lead selection/planning phase on a disposable HEAD snapshot, save
/// the validated plan, and release the snapshot only after the save succeeds.
async fn run_preparation_inner(input: PreparationInput) -> Result<()> {
    let now = now_ms();
    let deadline_ms = input
        .budget
        .remaining()
        .map(|remaining| now.saturating_add(remaining.as_millis() as u64));
    input.plans.store().update(&input.session_id, |record| {
        if record.status != PlanStatus::Planning {
            bail!("Plan is no longer being prepared");
        }
        record.deadline_ms = deadline_ms;
        record.updated_at_ms = now;
        Ok(())
    })?;
    let snapshot = SnapshotGuard::create(
        &input.project,
        &input.project_head,
        &input.data_dir,
        &input.session_id,
    )?;
    let mut plan_hub = input.hub.clone();
    plan_hub.workspace = snapshot.path.clone();
    plan_hub.project_scope = true;
    plan_hub.api_files.clear();
    let prepared = crate::parallel::coding::prepare_plan_with_verification(
        &plan_hub,
        &input.task,
        &input.lead,
        &input.workers,
        input.sink.clone(),
        input.verification_mode.as_deref(),
    )
    .await?;
    let normalized = crate::parallel::validate_assignments(&prepared.assignments, &input.workers)
        .map_err(anyhow::Error::msg)?;
    let verification = match (input.verification_mode.as_deref(), prepared.verification) {
        (Some(mode), Some(spec)) => {
            validate_verification_syntax(
                &spec,
                input.suite,
                Some(mode),
                &input.workers,
                input.full_suite_confirmed,
            )
            .map_err(anyhow::Error::msg)?;
            Some(spec)
        }
        (Some(_), None) => bail!("Lead planner did not return a verification plan"),
        (None, _) => None,
    };
    let report = input.budget.report();
    input.plans.store().update(&input.session_id, |record| {
        if record.status != PlanStatus::Planning {
            bail!("Plan changed while planning");
        }
        record.assignments = normalized.clone();
        record.verification = verification.clone();
        record.revision = 1;
        record.status = PlanStatus::AwaitingReview;
        record.budget = Some(report.clone());
        record.reason = None;
        record.updated_at_ms = now_ms();
        Ok(())
    })?;
    // Release the disposable worktree only after the plan was saved durably.
    drop(snapshot);
    Ok(())
}

/// Build an initial planning record for a review-plan session.
pub(crate) fn initial_plan_record(
    session_id: &str,
    workspace: &str,
    project_head: &str,
    task: &str,
    delivery: Plan,
    references: Vec<Excerpt>,
    team: Vec<Profile>,
    registry_revision: u64,
    connection_revisions: HashMap<String, u64>,
    new_baseline: bool,
    budget: Option<BudgetReport>,
    verification_mode: Option<String>,
    full_suite_confirmed: bool,
) -> PlanRecord {
    let now = now_ms();
    PlanRecord {
        version: PLAN_RECORD_VERSION,
        session_id: session_id.to_string(),
        status: PlanStatus::Planning,
        revision: 0,
        assignments: Vec::new(),
        workspace: workspace.to_string(),
        project_head: project_head.to_string(),
        task: task.to_string(),
        delivery,
        references,
        team,
        registry_revision,
        connection_revisions,
        budget,
        deadline_ms: None,
        new_baseline,
        verification: None,
        verification_mode,
        full_suite_confirmed,
        execution_id: None,
        continuation_ids: Vec::new(),
        idempotency_key: None,
        approved_revision: None,
        reason: None,
        dispatch_unknown: false,
        created_at_ms: now,
        updated_at_ms: now,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(id: &str, engine: &str) -> Profile {
        Profile {
            id: id.into(),
            name: id.into(),
            engine: engine.into(),
            model: if engine == "api" {
                "model-a".into()
            } else {
                String::new()
            },
            instructions: String::new(),
            enabled: true,
            connection_id: if engine == "api" {
                "conn-1".into()
            } else {
                String::new()
            },
            allow_edits: true,
        }
    }

    fn record(status: PlanStatus, revision: u32, budget: Option<BudgetReport>) -> PlanRecord {
        PlanRecord {
            version: PLAN_RECORD_VERSION,
            session_id: "plan-session".into(),
            status,
            revision,
            assignments: Vec::new(),
            workspace: "C:/repo".into(),
            project_head: "abc123".into(),
            task: "Task".into(),
            delivery: Plan {
                suite: crate::delivery::Suite::Node,
                repairs: 0,
                check_only: false,
            },
            references: Vec::new(),
            team: vec![
                profile("lead", "api"),
                profile("w1", "api"),
                profile("w2", "cli"),
            ],
            registry_revision: 1,
            connection_revisions: HashMap::from([("conn-1".to_string(), 1)]),
            budget,
            deadline_ms: None,
            new_baseline: false,
            verification: None,
            verification_mode: None,
            full_suite_confirmed: false,
            execution_id: None,
            continuation_ids: Vec::new(),
            idempotency_key: None,
            approved_revision: None,
            reason: None,
            dispatch_unknown: false,
            created_at_ms: 1,
            updated_at_ms: 1,
        }
    }

    #[test]
    fn plan_status_wire_names_match_the_frontend_contract() {
        assert_eq!(PlanStatus::Planning.as_str(), "planning");
        assert_eq!(PlanStatus::AwaitingReview.as_str(), "awaiting_review");
        assert_eq!(PlanStatus::Starting.as_str(), "starting");
        assert_eq!(PlanStatus::Running.as_str(), "running");
        assert_eq!(PlanStatus::Approved.as_str(), "approved");
        assert_eq!(PlanStatus::Expired.as_str(), "expired");
        assert_eq!(PlanStatus::Invalidated.as_str(), "invalidated");
        assert_eq!(PlanStatus::Cancelled.as_str(), "cancelled");
    }

    #[test]
    fn approval_is_idempotent_only_for_the_original_key_and_revision() {
        let mut plan = record(PlanStatus::AwaitingReview, 3, None);
        assert_eq!(
            approval_decision(&plan, 3, "key-1", 100),
            ApprovalDecision::Proceed
        );
        assert!(matches!(
            approval_decision(&plan, 2, "key-1", 100),
            ApprovalDecision::Conflict(_)
        ));

        plan.status = PlanStatus::Starting;
        plan.revision = 3;
        plan.approved_revision = Some(3);
        plan.idempotency_key = Some("key-1".into());
        plan.execution_id = Some("exec-1".into());
        assert_eq!(
            approval_decision(&plan, 3, "key-1", 100),
            ApprovalDecision::Idempotent
        );
        assert!(matches!(
            approval_decision(&plan, 3, "key-2", 100),
            ApprovalDecision::Conflict(_)
        ));
        assert!(matches!(
            approval_decision(&plan, 2, "key-1", 100),
            ApprovalDecision::Conflict(_)
        ));

        plan.status = PlanStatus::Approved;
        assert_eq!(
            approval_decision(&plan, 3, "key-1", 100),
            ApprovalDecision::Idempotent
        );
    }

    #[test]
    fn unknown_starting_dispatch_blocks_even_same_key_retries() {
        let mut plan = record(PlanStatus::Starting, 1, None);
        plan.idempotency_key = Some("key-1".into());
        plan.approved_revision = Some(1);
        plan.execution_id = Some("exec-1".into());
        plan.dispatch_unknown = true;
        plan.reason = Some(DISPATCH_UNKNOWN_REASON.into());
        match approval_decision(&plan, 1, "key-1", 100) {
            ApprovalDecision::Conflict(message) => assert!(message.contains("unknown")),
            other => panic!("unexpected decision: {other:?}"),
        }
    }

    #[test]
    fn expired_deadline_and_terminal_states_reject_approval() {
        let mut plan = record(PlanStatus::AwaitingReview, 1, None);
        plan.deadline_ms = Some(1_000);
        assert!(matches!(
            approval_decision(&plan, 1, "key", 1_000),
            ApprovalDecision::Conflict(message) if message.contains("expired")
        ));
        for status in [
            PlanStatus::Expired,
            PlanStatus::Invalidated,
            PlanStatus::Cancelled,
            PlanStatus::Planning,
        ] {
            plan.status = status;
            plan.deadline_ms = None;
            assert!(matches!(
                approval_decision(&plan, 1, "key", 500),
                ApprovalDecision::Conflict(_)
            ));
        }
    }

    #[test]
    fn execution_budget_keeps_planning_usage_and_charges_review_wait() {
        let mut plan = record(
            PlanStatus::AwaitingReview,
            1,
            Some(BudgetReport {
                limits: crate::runtime::budget::RunLimits {
                    max_seconds: Some(60),
                    ..Default::default()
                },
                elapsed_ms: 5_000,
                calls: 1,
                ..BudgetReport::default()
            }),
        );
        plan.deadline_ms = Some(10_000 + 60_000);
        match execution_budget(&plan, 10_000 + 25_000) {
            BudgetCheck::Ready(prior) => {
                assert_eq!(prior.elapsed_ms, 25_000);
                assert_eq!(prior.calls, 1);
            }
            other => panic!("unexpected budget check: {other:?}"),
        }
        assert_eq!(
            execution_budget(&plan, 10_000 + 60_000),
            BudgetCheck::Expired
        );
    }

    #[test]
    fn execution_budget_rejects_missing_budget_and_exhausted_calls() {
        let plan = record(PlanStatus::AwaitingReview, 1, None);
        assert!(matches!(
            execution_budget(&plan, 100),
            BudgetCheck::Invalid(_)
        ));
        let mut exhausted = record(
            PlanStatus::AwaitingReview,
            1,
            Some(BudgetReport {
                limits: crate::runtime::budget::RunLimits {
                    max_agent_calls: Some(1),
                    ..Default::default()
                },
                calls: 1,
                ..BudgetReport::default()
            }),
        );
        exhausted.deadline_ms = None;
        assert!(matches!(
            execution_budget(&exhausted, 100),
            BudgetCheck::Invalid(_)
        ));
    }

    fn verification_spec(scope: &str, regression: bool) -> VerificationSpec {
        VerificationSpec {
            scope: scope.into(),
            targets: vec!["shipping.test.js".into()],
            regression: regression.then(|| crate::delivery::targets::RegressionSpec {
                case_id: "shipping-100".into(),
                worker_id: "w1".into(),
                expected: "fee(100) is 0".into(),
                path: "shipping.test.js".into(),
                name: "free shipping at 100".into(),
                new_file: false,
            }),
            reason: "covers the shipping fee".into(),
            ..Default::default()
        }
    }

    #[test]
    fn scoped_modes_never_widen_to_suite_even_with_full_suite_confirmation() {
        let workers = vec![profile("w1", "api"), profile("w2", "cli")];
        let suite = crate::delivery::Suite::Node;
        for (mode, spec) in [
            ("targeted", verification_spec("suite", false)),
            ("regression", verification_spec("suite", true)),
        ] {
            let error = validate_verification_syntax(&spec, suite, Some(mode), &workers, true)
                .expect_err("suite scope must be refused for scoped modes");
            assert!(error.contains("widen"), "{mode}: {error}");
        }
        assert!(validate_verification_syntax(
            &verification_spec("targeted", false),
            suite,
            Some("targeted"),
            &workers,
            false,
        )
        .is_ok());
        assert!(validate_verification_syntax(
            &verification_spec("targeted", true),
            suite,
            Some("regression"),
            &workers,
            false,
        )
        .is_ok());
    }

    #[test]
    fn approval_requires_spec_for_mode_and_consent_for_legacy_full_suite() {
        let mut plan = record(PlanStatus::AwaitingReview, 1, None);
        // Legacy full-suite plans without recorded consent must not dispatch.
        assert!(validate_approval_verification(&plan)
            .unwrap_err()
            .contains("confirmation"));
        plan.full_suite_confirmed = true;
        assert!(validate_approval_verification(&plan).is_ok());

        // A requested scoped mode always requires its saved specification.
        plan.verification_mode = Some("targeted".into());
        assert!(validate_approval_verification(&plan)
            .unwrap_err()
            .contains("no saved verification plan"));
        plan.verification = Some(verification_spec("targeted", false));
        plan.full_suite_confirmed = false;
        assert!(validate_approval_verification(&plan).is_ok());

        // Regression mode still refuses a suite-scoped spec even with the flag.
        plan.verification_mode = Some("regression".into());
        plan.verification = Some(verification_spec("suite", true));
        plan.full_suite_confirmed = true;
        assert!(validate_approval_verification(&plan)
            .unwrap_err()
            .contains("widen"));
    }
}
