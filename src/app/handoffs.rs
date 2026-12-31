//! Handoff preview and confirmed child creation (P0-02, P0-03 and P0-05).
//!
//! A preview is built purely from server-side state and never starts a model.
//! Confirmation revalidates the preview binding inside a lock, persists the
//! idempotency key with the child session and only then starts execution with
//! the exact preview prompt. Repairs resume the original candidate and inherit
//! the parent's budget; diagnosis children stay read-only and never settle or
//! modify the candidate worktree. API handoffs pin the connection revision,
//! endpoint, model and approved candidate files before preview and recheck
//! them at confirmation and after acquiring the execution lane.

mod execute;

use std::collections::HashMap;
use std::path::Path;

use axum::extract::{Path as AxumPath, State};
use axum::http::StatusCode;
use axum::Json;
use serde::{Deserialize, Serialize};

use super::{
    as_conflict, now_ms, project_policy, recall, resolve_project, workspaces, ApiError,
    CollaborationEvent, DesktopState, Excerpt, SessionRecord, SessionStatus,
};
use crate::config::HubConfig;
use crate::delivery::api_patch::{self, ApprovedFile};
use crate::delivery::context::{self, HandoffEvidence, HandoffPrompt, Purpose};
use crate::delivery::Plan;
use crate::registry::{Assignment, Profile, Registry};
use crate::runtime::budget::BudgetReport;
use crate::workspace::{WorkspaceChanges, WorkspaceManager};

/// Preview lifetime. Previews also disappear on restart and must be confirmed
/// again after that.
const PREVIEW_TTL_MS: u64 = 5 * 60 * 1000;
const MAX_PREVIEWS: usize = 64;
const MAX_IDEMPOTENCY_KEY_CHARS: usize = 200;

/// Body of `POST /api/sessions/{id}/handoff-preview`.
#[derive(Debug, Deserialize)]
pub(super) struct PreviewRequest {
    pub purpose: String,
    #[serde(default)]
    pub profile_id: Option<String>,
    #[serde(default)]
    pub references: Vec<super::Selection>,
    /// Candidate-relative files approved for an API repair prompt.
    #[serde(default)]
    pub api_paths: Vec<String>,
}

/// Response of `POST /api/sessions/{id}/handoff-preview`.
#[derive(Debug, Clone, Serialize)]
pub(super) struct PreviewResponse {
    pub preview_id: String,
    pub expires_at_ms: u64,
    pub profile_id: String,
    pub recipient: String,
    pub purpose: String,
    pub prompt: String,
    pub prompt_bytes: usize,
    pub omissions: Vec<String>,
    pub budget: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocked: Option<String>,
    /// Final request endpoint shown before confirming an API handoff.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    /// Connection revision pinned by this preview.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connection_revision: Option<u64>,
}

/// Body of `POST /api/sessions/{id}/handoffs`.
#[derive(Debug, Deserialize)]
pub(super) struct ConfirmRequest {
    pub preview_id: String,
    pub idempotency_key: String,
    /// One-shot consent for a legacy broad repair to run the full test suite.
    #[serde(default)]
    pub full_suite_confirmed: bool,
}

/// In-memory preview store. Previews are deliberately not persisted so a
/// restart always forces the user to confirm the handoff again.
#[derive(Default)]
pub(super) struct HandoffStore {
    previews: HashMap<String, StoredPreview>,
}

#[derive(Debug, Clone)]
struct StoredPreview {
    response: PreviewResponse,
    parent_id: String,
    parent_status: SessionStatus,
    project: String,
    workspace: String,
    owner_id: String,
    candidate_id: String,
    candidate_fingerprint: String,
    test_digest: String,
    profile: Profile,
    /// Registry revision that produced the previewed profile.
    registry_revision: u64,
    purpose: String,
    implementer_id: String,
    task: String,
    plan: Plan,
    references: Vec<Excerpt>,
    expires_at_ms: u64,
    api: Option<ApiBinding>,
}

/// Pinned API endpoint, revision and approved files for one preview.
#[derive(Debug, Clone)]
pub(super) struct ApiBinding {
    pub connection_id: String,
    pub connection_revision: u64,
    pub endpoint: String,
    pub protocol: String,
    pub model: String,
    pub files: Vec<ApprovedFile>,
}

fn supported_protocol(protocol: &str) -> bool {
    matches!(
        protocol,
        "openai_chat" | "openai_responses" | "anthropic_messages"
    )
}

/// Report why a pinned connection no longer matches the previewed binding.
fn connection_problem(
    api: &ApiBinding,
    connection: &crate::connections::Connection,
    has_secret: bool,
) -> Option<String> {
    if api.connection_id != connection.id {
        return Some(
            "The agent connection changed since the preview. Generate a new preview.".to_owned(),
        );
    }
    if !connection.enabled {
        return Some(
            "The agent connection is disabled. Enable it and generate a new preview.".to_owned(),
        );
    }
    if connection.revision != api.connection_revision {
        return Some(
            "The agent connection changed since the preview. Generate a new preview.".to_owned(),
        );
    }
    if connection.endpoint != api.endpoint || connection.protocol != api.protocol {
        return Some(
            "The agent connection endpoint or protocol changed since the preview. Generate a new preview."
                .to_owned(),
        );
    }
    if !supported_protocol(&connection.protocol) {
        return Some("The agent connection protocol is not supported.".to_owned());
    }
    if connection.auth_mode != "none" && !has_secret {
        return Some(
            "The agent connection credentials are unavailable. Save the connection key and generate a new preview."
                .to_owned(),
        );
    }
    None
}

fn approved_files_match(stored: &[ApprovedFile], current: &[ApprovedFile]) -> bool {
    stored.len() == current.len()
        && stored.iter().zip(current).all(|(left, right)| {
            left.path == right.path && left.sha256 == right.sha256 && left.content == right.content
        })
}

/// Recheck a pinned API connection and its approved files. Called at confirm
/// time and again after the execution lane is acquired.
fn validate_api_binding(
    state: &DesktopState,
    owner: &SessionRecord,
    profile: &Profile,
    purpose: &str,
    api: &ApiBinding,
) -> Result<(), String> {
    if profile.engine != "api" {
        return Err(
            "Agent configuration changed since the preview. Generate a new preview.".into(),
        );
    }
    if profile.connection_id != api.connection_id || profile.model != api.model {
        return Err(
            "Agent configuration changed since the preview. Generate a new preview.".into(),
        );
    }
    if purpose == "repair" {
        if !profile.allow_edits {
            return Err(
                "This API agent is read-only. Enable candidate edits before repairing.".into(),
            );
        }
        if api.files.is_empty() {
            return Err("Approved repair files are missing. Generate a new preview.".into());
        }
    } else if !api.files.is_empty() {
        return Err(
            "A diagnosis handoff cannot carry repair files. Generate a new preview.".into(),
        );
    }
    let connection =
        crate::connections::get(&state.data_dir, &api.connection_id).map_err(|_| {
            "Agent connection is no longer available. Generate a new preview.".to_owned()
        })?;
    let secret = crate::connections::secret(&state.data_dir, &connection);
    let secret_valid = secret.is_ok();
    let has_secret = matches!(secret, Ok(Some(value)) if !value.trim().is_empty());
    if !secret_valid && connection.auth_mode != "none" {
        return Err(
            "Agent connection credentials cannot be validated. Generate a new preview.".to_owned(),
        );
    }
    if let Some(problem) = connection_problem(api, &connection, has_secret) {
        return Err(problem);
    }
    if purpose == "repair" {
        let root = workspaces::candidate_root(state, owner).map_err(|err| err.1)?;
        let paths: Vec<String> = api.files.iter().map(|file| file.path.clone()).collect();
        let current = api_patch::approve(&root, &paths)
            .map_err(|err| format!("Approved repair files are no longer available: {err:#}"))?;
        if !approved_files_match(&api.files, &current) {
            return Err(
                "Approved repair files changed since the preview. Generate a new preview."
                    .to_owned(),
            );
        }
    }
    Ok(())
}

/// Apply the pinned API files and connection revision to a hub used for
/// availability checks or execution.
fn apply_api_hub(hub: &mut HubConfig, data_dir: &Path, api: Option<&ApiBinding>) {
    hub.data_dir = data_dir.to_owned();
    hub.api_files = api.map(|api| api.files.clone()).unwrap_or_default();
    hub.connection_revisions = match api {
        Some(api) => HashMap::from([(api.connection_id.clone(), api.connection_revision)]),
        None => HashMap::new(),
    };
}

/// Append the approved files and structured patch instructions to the base
/// handoff prompt. API prompts are never clipped or silently redacted: an
/// oversized or credential-bearing prompt is rejected so the preview always
/// matches the exact bytes sent to the provider.
fn api_repair_prompt(
    base: &HandoffPrompt,
    files: &[ApprovedFile],
) -> Result<(String, Vec<String>), String> {
    if base.blocked.is_some() {
        return Err(
            "Required handoff evidence exceeds the preview size limit. Reduce the task or remove references and generate a new preview."
                .to_owned(),
        );
    }
    for file in files {
        if context::contains_credentials(&file.content) {
            return Err(format!(
                "Approved file {} contains likely credentials and cannot be sent to a model. Remove the secret or choose another file.",
                file.path
            ));
        }
    }
    let prompt = api_patch::prompt(&base.prompt, files);
    if prompt.len() > context::MAX_PROMPT_BYTES {
        return Err(format!(
            "The approved files and handoff evidence exceed the {} byte preview limit. Select fewer or smaller files and generate a new preview.",
            context::MAX_PROMPT_BYTES
        ));
    }
    if context::contains_credentials(&prompt) {
        return Err(
            "The repair prompt contains likely credentials and cannot be sent to a model."
                .to_owned(),
        );
    }
    let mut omissions = base.omissions.clone();
    let note = "Approved repair files are included verbatim in the prompt.".to_owned();
    if !omissions.iter().any(|existing| existing == &note) {
        omissions.push(note);
    }
    Ok((prompt, omissions))
}

impl HandoffStore {
    fn purge(&mut self, now: u64) {
        self.previews
            .retain(|_, preview| preview.expires_at_ms > now);
    }

    fn insert(&mut self, id: String, preview: StoredPreview) {
        while self.previews.len() >= MAX_PREVIEWS {
            let Some(oldest) = self
                .previews
                .iter()
                .min_by_key(|(_, preview)| preview.expires_at_ms)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            self.previews.remove(&oldest);
        }
        self.previews.insert(id, preview);
    }
}

fn test_digest(events: &[CollaborationEvent]) -> String {
    events
        .iter()
        .rev()
        .find_map(|event| match event {
            CollaborationEvent::TestBaseline { digest, files } if *files > 0 => {
                Some(digest.clone())
            }
            _ => None,
        })
        .unwrap_or_default()
}

fn candidate_changes(
    project: &Path,
    session: &SessionRecord,
) -> Result<WorkspaceChanges, ApiError> {
    WorkspaceManager::changes(project, &session.id)
        .map_err(workspaces::map_workspace_error)?
        .ok_or_else(|| ApiError::bad_request("Previous session has no isolated candidate changes"))
}

/// Maximum number of sessions inspected while walking one candidate chain.
const MAX_CHAIN_DEPTH: usize = 32;

/// Walk back through the isolated candidate handoff chain rooted at `start`.
///
/// Handoff children (`diagnose` / `repair`) point at the session they were
/// confirmed against. The walk includes those children and the first
/// non-handoff isolated candidate owner, then stops. Ordinary chat turns,
/// earlier unrelated tasks and sessions from another candidate or workspace
/// are never included.
fn candidate_handoff_chain(state: &DesktopState, start: &SessionRecord) -> Vec<SessionRecord> {
    let mut chain = Vec::new();
    let mut cursor = Some(start.clone());
    let mut depth = 0usize;
    while let Some(row) = cursor {
        if depth >= MAX_CHAIN_DEPTH || row.workspace != start.workspace {
            break;
        }
        depth += 1;
        if !start.candidate_id.is_empty()
            && !row.candidate_id.is_empty()
            && row.candidate_id != start.candidate_id
        {
            break;
        }
        let isolated_candidate = row.isolate && row.delivery.is_some_and(|plan| !plan.check_only);
        let is_handoff = matches!(row.purpose.as_deref(), Some("diagnose" | "repair"));
        if is_handoff {
            if !isolated_candidate {
                break;
            }
            let next = row
                .parent_id
                .as_deref()
                .and_then(|parent_id| state.sessions.get(parent_id));
            chain.push(row);
            cursor = next;
            continue;
        }
        // The first non-handoff session is the candidate owner. Include it
        // only when it is an isolated verified task, then stop without walking
        // into ordinary chat or unrelated ancestors.
        if isolated_candidate {
            chain.push(row);
        }
        break;
    }
    chain
}

/// Walk from the selected session to the session that owns the candidate
/// journal. A diagnosis child has no journal binding of its own, so ordinary
/// diagnosis records are never mistaken for candidate owners.
fn find_candidate_owner(
    state: &DesktopState,
    project: &Path,
    start: &SessionRecord,
) -> Result<(SessionRecord, WorkspaceChanges), ApiError> {
    for row in candidate_handoff_chain(state, start) {
        if let Some(changes) =
            WorkspaceManager::changes(project, &row.id).map_err(workspaces::map_workspace_error)?
        {
            return Ok((row, changes));
        }
    }
    Err(ApiError::bad_request(
        "Previous session has no isolated candidate changes",
    ))
}

/// Guidance returned when a reviewed verification plan blocks broad repair.
const REVIEWED_REPAIR_BLOCK: &str = "Repair handoffs cannot run broad verification for a candidate created by a reviewed verification plan. Use the scoped recheck endpoint or create a new reviewed plan instead.";

/// Verification scope that a repair handoff would currently execute.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RepairScope {
    /// Wire name shown in handoff previews.
    label: &'static str,
    /// Legacy broad repairs need explicit one-shot consent at confirm time.
    full_suite_confirmation_required: bool,
    /// Present when a reviewed verification plan fails closed.
    blocked: Option<&'static str>,
}

/// Resolve the reviewed plan for a candidate owner, walking the isolated
/// handoff chain so a later failed repair cannot bypass the original plan.
fn plan_for_candidate_owner(
    state: &DesktopState,
    owner_id: &str,
) -> Option<super::plan_store::PlanRecord> {
    let mut ids = vec![owner_id.to_owned()];
    if let Some(owner) = state.sessions.get(owner_id) {
        for row in candidate_handoff_chain(state, &owner) {
            if !ids.iter().any(|id| id == &row.id) {
                ids.push(row.id);
            }
        }
    }
    ids.into_iter()
        .find_map(|id| state.sessions.plan_for_session(&id))
}

/// Classify the verification scope a repair handoff would execute. An owner
/// without a reviewed 0.6.0 verification plan is a legacy broad repair: it
/// runs the full suite command and requires one-shot consent at confirm time.
/// Any reviewed verification plan fails closed because a repair handoff cannot
/// reliably carry its immutable scoped targets into the repair execution.
fn repair_scope_for(state: &DesktopState, owner_id: &str) -> RepairScope {
    let legacy = RepairScope {
        label: "suite",
        full_suite_confirmation_required: true,
        blocked: None,
    };
    let Some(record) = plan_for_candidate_owner(state, owner_id) else {
        return legacy;
    };
    if record.verification_mode.is_none() && record.verification.is_none() {
        return legacy;
    }
    let label = match record.verification_mode.as_deref() {
        Some("regression") => "regression",
        _ => match record.verification.as_ref().map(|spec| spec.scope.as_str()) {
            Some("suite") => "suite",
            _ => "targeted",
        },
    };
    RepairScope {
        label,
        full_suite_confirmation_required: false,
        blocked: Some(REVIEWED_REPAIR_BLOCK),
    }
}

/// Error returned when a repair handoff must not execute with its current
/// verification scope or consent state.
fn repair_scope_error(scope: RepairScope, full_suite_confirmed: bool) -> Option<String> {
    if let Some(reason) = scope.blocked {
        return Some(reason.to_owned());
    }
    if scope.full_suite_confirmation_required && !full_suite_confirmed {
        return Some(
            "Full-suite test runs require explicit confirmation: set full_suite_confirmed to true"
                .to_owned(),
        );
    }
    None
}

fn implementer_for(owner: &SessionRecord) -> String {
    if !owner.implementer_id.trim().is_empty() {
        return owner.implementer_id.trim().to_owned();
    }
    if let Some(assignment) = &owner.assignment {
        return assignment.lead.id.clone();
    }
    owner.lead_agent.clone()
}

/// Pick an enabled Claude profile for real-mode diagnosis. Only the Claude Code
/// CLI can be enforced tool-free, so this may legitimately be the same profile
/// that implemented the candidate.
fn enabled_claude_profile_id(registry: &Registry) -> Option<String> {
    registry
        .profiles
        .iter()
        .find(|profile| profile.enabled && profile.engine == "claude" && profile.id == "claude")
        .or_else(|| {
            registry
                .profiles
                .iter()
                .find(|profile| profile.enabled && profile.engine == "claude")
        })
        .map(|profile| profile.id.clone())
}

fn default_diagnostician(
    registry: &Registry,
    implementer_id: &str,
    owner: &SessionRecord,
    mock: bool,
) -> String {
    if !mock {
        // Real diagnosis is only provable through tool-free Claude Code. Use an
        // enabled Claude profile even when it is also the implementer. If no
        // Claude profile is enabled, return the built-in id so the preview
        // reports it as unavailable instead of switching to another provider.
        return enabled_claude_profile_id(registry).unwrap_or_else(|| "claude".to_owned());
    }
    // Mock mode keeps the historical other-engine suggestion so script-backed
    // tests can exercise arbitrary provider combinations.
    let engine = registry
        .profiles
        .iter()
        .find(|profile| profile.id == implementer_id)
        .map(|profile| profile.engine.as_str())
        .or_else(|| {
            owner
                .assignment
                .as_ref()
                .map(|assignment| assignment.lead.engine.as_str())
        })
        .unwrap_or(owner.lead_agent.as_str());
    if engine == "claude" {
        "codex".to_owned()
    } else {
        "claude".to_owned()
    }
}

/// A diagnosis handback can continue from a completed diagnosis, or from a
/// cancelled diagnosis if the candidate is still resumable and its shared
/// budget is safe. Cancelling a diagnosis must not lock the candidate forever.
fn repair_source_allowed(parent: &SessionRecord) -> bool {
    let from_diagnosis = parent.purpose.as_deref() == Some("diagnose")
        && matches!(
            parent.status,
            SessionStatus::Completed | SessionStatus::Cancelled
        );
    let from_failed = parent.status == SessionStatus::Failed
        && parent.isolate
        && parent.delivery.is_some_and(|plan| !plan.check_only);
    from_diagnosis || from_failed
}

/// Error recorded when the desktop process stops while a run is in flight.
const INTERRUPTED_ERROR: &str = "Service interrupted before completion";

/// A session restored as failed after service interruption may have started a
/// paid call whose usage was never recorded. Its charges are therefore unknown.
fn was_interrupted(record: &SessionRecord) -> bool {
    record.status == SessionStatus::Failed && record.error.as_deref() == Some(INTERRUPTED_ERROR)
}

/// Block any handoff on a candidate whose chain contains an interrupted run.
/// This prevents resetting the shared budget or resending a call with uncertain
/// charges. Seeds cover the immediate parent, owner and candidate handoff chain.
fn interrupted_charge_block(
    state: &DesktopState,
    workspace: &str,
    candidate_id: &str,
    seeds: &[String],
) -> Option<String> {
    let history = state.sessions.lock();
    for record in history.values() {
        if record.workspace != workspace || !was_interrupted(record) {
            continue;
        }
        let is_seed = seeds.iter().any(|id| id == &record.id);
        let matches_candidate =
            !candidate_id.is_empty() && record.candidate_id.as_str() == candidate_id;
        // Legacy handoff children may lack a candidate id; match them through
        // their direct parent only when no candidate identity conflicts.
        let matches_child = record.candidate_id.is_empty()
            && record
                .parent_id
                .as_deref()
                .is_some_and(|parent| seeds.iter().any(|id| id == parent));
        if is_seed || matches_candidate || matches_child {
            return Some(format!(
                "A previous run ({}) on this candidate was interrupted before completion, so its token usage and charges are uncertain. This handoff is blocked to prevent resetting the budget or resending a paid call. Review the interrupted session, then discard the candidate or start a new task.",
                record.id
            ));
        }
    }
    None
}

/// A handoff child starts with the parent's budget snapshot so cancellation or
/// pre-execution failure cannot erase already counted usage.
fn child_initial_budget(parent: &SessionRecord) -> Option<BudgetReport> {
    parent.budget.clone()
}

/// Keep the prior budget snapshot when the child stopped before its own budget
/// scope started, and otherwise persist the new report.
fn merge_child_budget(
    report: Option<BudgetReport>,
    existing: Option<BudgetReport>,
) -> Option<BudgetReport> {
    report.or(existing)
}

/// Collect the session ids that belong to one candidate chain for interrupted
/// charge checks.
fn candidate_chain_seeds(state: &DesktopState, parent_id: &str, owner_id: &str) -> Vec<String> {
    let mut seeds = Vec::new();
    for id in [parent_id, owner_id] {
        if !seeds.iter().any(|seed| seed == id) {
            seeds.push(id.to_owned());
        }
    }
    for start in [state.sessions.get(parent_id), state.sessions.get(owner_id)]
        .into_iter()
        .flatten()
    {
        for row in candidate_handoff_chain(state, &start) {
            if !seeds.iter().any(|seed| seed == &row.id) {
                seeds.push(row.id);
            }
        }
    }
    seeds
}

fn collect_attempts(state: &DesktopState, start: &SessionRecord) -> Vec<String> {
    let chain = candidate_handoff_chain(state, start);
    let mut attempts = Vec::new();
    // Only attempt summaries from the same isolated candidate chain are
    // collected. Ordinary chat history linked to the owner is never followed.
    for row in chain.iter().rev() {
        if row.purpose.as_deref() == Some("diagnose") {
            continue;
        }
        for event in &row.events {
            // Only explicit final answers describe what an attempt tried. Raw
            // tool output and runner chatter are deliberately excluded; never
            // fall back to `raw_output`.
            if let CollaborationEvent::TurnFinished {
                final_text: Some(text),
                ..
            } = event
            {
                let text = text.trim();
                if !text.is_empty() {
                    attempts.push(text.to_owned());
                }
            }
        }
        if row.status == SessionStatus::Completed {
            if let Some(output) = row
                .output
                .as_deref()
                .map(str::trim)
                .filter(|output| !output.is_empty())
            {
                if !attempts.iter().any(|attempt| attempt.trim() == output) {
                    attempts.push(output.to_owned());
                }
            }
        }
    }
    attempts
}

fn latest_diagnosis(state: &DesktopState, start: &SessionRecord) -> Option<String> {
    candidate_handoff_chain(state, start)
        .into_iter()
        .find_map(|row| {
            if row.purpose.as_deref() != Some("diagnose") || row.status != SessionStatus::Completed
            {
                return None;
            }
            // Only the stored final diagnosis text is used; never fall back to
            // raw runner output.
            row.output
                .as_deref()
                .map(str::trim)
                .filter(|output| !output.is_empty())
                .map(str::to_owned)
        })
}

fn budget_value(budget: Option<&BudgetReport>) -> serde_json::Value {
    let report = budget.cloned().unwrap_or_default();
    let mut value = serde_json::to_value(&report).unwrap_or_else(|_| serde_json::json!({}));
    let remaining = serde_json::json!({
        "hasLimits": report.limits.max_seconds.is_some()
            || report.limits.max_agent_calls.is_some()
            || report.limits.max_reported_tokens.is_some(),
        "seconds_ms": report
            .limits
            .max_seconds
            .map(|max| max.saturating_mul(1000).saturating_sub(report.elapsed_ms)),
        "calls": report
            .limits
            .max_agent_calls
            .map(|max| max.saturating_sub(report.calls)),
        "tokens": report
            .limits
            .max_reported_tokens
            .map(|max| max.saturating_sub(report.reported_tokens)),
        "tokensKnown": report.limits.max_reported_tokens.is_none()
            || report.missing_usage == 0,
        "missing_usage": report.missing_usage,
    });
    if let Some(object) = value.as_object_mut() {
        object.insert("remaining".to_owned(), remaining);
    }
    value
}

fn budget_blocked(budget: Option<&BudgetReport>) -> Option<String> {
    let report = budget?;
    let limits = report.limits;
    if let Some(max) = limits.max_agent_calls {
        if report.calls >= max {
            return Some(format!(
                "Agent call limit reached: {} of {max} call(s).",
                report.calls
            ));
        }
    }
    if let Some(max) = limits.max_reported_tokens {
        if report.reported_tokens >= max {
            return Some(format!(
                "Reported token limit reached: {} of {max} tokens.",
                report.reported_tokens
            ));
        }
        if report.missing_usage > 0 {
            return Some(
                "Cannot verify the remaining token budget because prior usage was not reported."
                    .to_owned(),
            );
        }
    }
    if let Some(max) = limits.max_seconds {
        if report.elapsed_ms >= max.saturating_mul(1000) {
            return Some(format!(
                "Execution time limit reached: maximum of {max} second(s)."
            ));
        }
    }
    if matches!(
        report.stop_reason.as_deref(),
        Some("max_agent_calls" | "max_reported_tokens" | "max_seconds")
    ) && (limits.max_agent_calls.is_some()
        || limits.max_reported_tokens.is_some()
        || limits.max_seconds.is_some())
    {
        return Some(format!(
            "Execution budget is exhausted: {}",
            report.stop_reason.as_deref().unwrap_or_default()
        ));
    }
    if report.stop_reason.as_deref() == Some("missing_usage")
        && limits.max_reported_tokens.is_some()
    {
        return Some(
            "Cannot verify the remaining token budget because prior usage was not reported."
                .to_owned(),
        );
    }
    None
}

fn preview_warning(budget: Option<&BudgetReport>, recipient: &str) -> Option<String> {
    let report = budget?;
    let mut notes = Vec::new();
    if report.limits.max_reported_tokens.is_some() {
        notes.push(format!(
            "This handoff will call {recipient}; one turn may still exceed the remaining token budget."
        ));
    }
    if report.missing_usage > 0 && report.limits.max_reported_tokens.is_none() {
        notes.push("Some prior usage was not reported; token totals are incomplete.".to_owned());
    }
    if let Some(max) = report.limits.max_reported_tokens {
        let remaining = max.saturating_sub(report.reported_tokens);
        if let Some(phase) = report
            .phases
            .iter()
            .filter(|phase| phase.reported_tokens > remaining)
            .max_by_key(|phase| phase.reported_tokens)
        {
            notes.push(format!(
                "A previous {} phase reported {} tokens, above the remaining {remaining} tokens.",
                phase.phase, phase.reported_tokens
            ));
        }
    }
    if report.stop_reason.as_deref() == Some("no_progress") {
        notes.push(
            "The previous run stopped because the same failure repeated without changes."
                .to_owned(),
        );
    }
    if notes.is_empty() {
        None
    } else {
        Some(notes.join(" "))
    }
}

/// POST /api/sessions/{id}/handoff-preview
pub(super) async fn preview(
    State(state): State<DesktopState>,
    AxumPath(id): AxumPath<String>,
    Json(request): Json<PreviewRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let purpose = Purpose::parse(&request.purpose)
        .ok_or_else(|| ApiError::bad_request("purpose must be 'diagnose' or 'repair'"))?;
    let parent = state
        .sessions
        .get(&id)
        .ok_or_else(|| ApiError::not_found("session not found"))?;
    let project = resolve_project(&state, Some(Path::new(&parent.workspace)))?;
    let workspace = project.display().to_string();
    let (owner, changes) = match purpose {
        Purpose::Diagnose => {
            if parent.status != SessionStatus::Failed {
                return Err(ApiError::bad_request(
                    "A diagnosis handoff requires a failed verified task",
                ));
            }
            if !parent.isolate || parent.delivery.is_none_or(|plan| plan.check_only) {
                return Err(ApiError::bad_request(
                    "Previous session has no isolated candidate changes",
                ));
            }
            if parent.purpose.as_deref() == Some("diagnose") {
                return Err(ApiError::bad_request(
                    "A diagnosis session cannot start another diagnosis",
                ));
            }
            let changes = candidate_changes(&project, &parent)?;
            (parent.clone(), changes)
        }
        Purpose::Repair => {
            if !repair_source_allowed(&parent) {
                return Err(ApiError::bad_request(
                    "A repair handoff requires a failed verified task or a completed or cancelled diagnosis",
                ));
            }
            find_candidate_owner(&state, &project, &parent)?
        }
    };
    let candidate_id = changes.candidate_id.to_string();
    let interrupted = {
        let seeds = candidate_chain_seeds(&state, &parent.id, &owner.id);
        interrupted_charge_block(&state, &workspace, &candidate_id, &seeds)
    };
    if changes.status != "needs_repair" {
        if let Some(reason) = interrupted.as_deref() {
            return Err(ApiError::conflict(reason));
        }
        return Err(ApiError::conflict(format!(
            "Handoff requires a candidate that needs repair (current state: {})",
            changes.status
        )));
    }
    if !WorkspaceManager::candidate_unchanged(&project, &owner.id, None)
        .map_err(workspaces::map_workspace_error)?
    {
        return Err(ApiError::conflict(
            "Candidate content changed since the failed run. Review the candidate before handing off.",
        ));
    }
    if purpose == Purpose::Repair {
        workspaces::ensure_resumable(&state, &owner)?;
    }
    let owner_plan = owner
        .delivery
        .filter(|plan| !plan.check_only)
        .ok_or_else(|| {
            ApiError::bad_request("Previous session has no isolated candidate changes")
        })?;
    // Diagnosis remains read-only and available. Repairs must fail closed for
    // reviewed verification plans and require one-shot consent for legacy
    // broad full-suite repairs.
    let repair_scope = (purpose == Purpose::Repair).then(|| repair_scope_for(&state, &owner.id));
    let test_digest_value = test_digest(&owner.events);
    let implementer_id = implementer_for(&owner);
    let registry = {
        let guard = state.sessions.registry.lock().unwrap();
        guard.clone().map_err(ApiError::internal)?
    };
    let registry_revision = registry.revision;
    let policy = project_policy::load(&state, &project)?;
    let requested = request
        .profile_id
        .as_deref()
        .map(str::trim)
        .filter(|profile| !profile.is_empty());
    let profile_id = if let Some(explicit) = requested {
        explicit.to_owned()
    } else {
        match purpose {
            Purpose::Diagnose => {
                let configured = policy
                    .as_ref()
                    .map(|policy| policy.diagnostician_id.trim())
                    .filter(|id| !id.is_empty());
                configured.map(str::to_owned).unwrap_or_else(|| {
                    default_diagnostician(&registry, &implementer_id, &owner, state.mock)
                })
            }
            Purpose::Repair => {
                let configured = policy
                    .as_ref()
                    .map(|policy| policy.repair_target.trim())
                    .filter(|target| !target.is_empty() && *target != "original");
                configured
                    .map(str::to_owned)
                    .unwrap_or_else(|| implementer_id.clone())
            }
        }
    };
    let profile = registry
        .profiles
        .iter()
        .find(|profile| profile.id == profile_id)
        .cloned()
        .ok_or_else(|| {
            ApiError::bad_request(format!(
                "Unknown or unavailable project agent: {profile_id}"
            ))
        })?;
    if !profile.enabled {
        return Err(ApiError::bad_request(format!(
            "Agent is disabled: {}",
            profile.name
        )));
    }
    let is_api = profile.engine == "api";
    let api_repair = is_api && purpose == Purpose::Repair;
    let mut approved_files: Vec<ApprovedFile> = Vec::new();
    if api_repair {
        if !profile.allow_edits {
            return Err(ApiError::bad_request(
                "This API agent is read-only. Enable candidate edits before a repair handoff.",
            ));
        }
        if request.api_paths.is_empty() {
            return Err(ApiError::bad_request(
                "API repair handoffs require at least one approved file in api_paths",
            ));
        }
        let candidate_root = workspaces::candidate_root(&state, &owner)?;
        approved_files =
            api_patch::approve(&candidate_root, &request.api_paths).map_err(|err| {
                ApiError::bad_request(format!("Cannot approve repair files: {err:#}"))
            })?;
        if approved_files.is_empty() {
            return Err(ApiError::bad_request(
                "No repair files could be approved for this handoff",
            ));
        }
    } else if !request.api_paths.is_empty() {
        return Err(ApiError::bad_request(
            "api_paths is only valid for API repair handoffs",
        ));
    }
    let mut api_binding: Option<ApiBinding> = None;
    let mut api_blocked: Vec<String> = Vec::new();
    if is_api {
        if profile.connection_id.trim().is_empty() {
            return Err(ApiError::bad_request(
                "API agent has no connection configured",
            ));
        }
        if profile.model.trim().is_empty() {
            return Err(ApiError::bad_request("API agent requires a model"));
        }
        let connection =
            crate::connections::get(&state.data_dir, &profile.connection_id).map_err(|_| {
                ApiError::bad_request(
                    "Agent connection is unavailable. Check the connection settings.",
                )
            })?;
        if !supported_protocol(&connection.protocol) {
            api_blocked.push(format!(
                "The agent connection protocol is not supported: {}",
                connection.protocol
            ));
        }
        if !connection.enabled {
            api_blocked.push(
                "The agent connection is disabled. Enable it before sending a handoff.".to_owned(),
            );
        }
        if connection.endpoint.trim().is_empty() {
            api_blocked.push("The agent connection has no request endpoint.".to_owned());
        }
        let secret = crate::connections::secret(&state.data_dir, &connection);
        let has_secret = matches!(&secret, Ok(Some(value)) if !value.trim().is_empty());
        if connection.auth_mode != "none" {
            if secret.is_err() {
                api_blocked.push(
                    "The agent connection credentials could not be validated. Save the connection again."
                        .to_owned(),
                );
            } else if !has_secret {
                api_blocked.push(
                    "The agent connection credentials are unavailable. Save the connection key before sending a handoff."
                        .to_owned(),
                );
            }
        }
        api_binding = Some(ApiBinding {
            connection_id: connection.id.clone(),
            connection_revision: connection.revision,
            endpoint: connection.endpoint.clone(),
            protocol: connection.protocol.clone(),
            model: profile.model.clone(),
            files: approved_files.clone(),
        });
    }
    let assignment = Assignment {
        lead: profile.clone(),
        reviewer: None,
        workflow: None,
    };
    let mut role_hub = state.hub.clone();
    role_hub.workspace = project.clone();
    apply_api_hub(&mut role_hub, &state.data_dir, api_binding.as_ref());
    assignment.configure(&mut role_hub, state.mock);
    let role = role_hub
        .roles
        .get(profile.runtime_id())
        .or_else(|| role_hub.roles.get(&profile.engine))
        .cloned()
        .unwrap_or_default();
    let role_suffix = if is_api {
        String::new()
    } else {
        crate::delivery::delivery_role_suffix(&role)
    };
    let references = {
        let history = state.sessions.lock();
        recall::resolve(&history, &workspace, &request.references)?
    };
    let references_json = if references.is_empty() {
        None
    } else {
        Some(
            serde_json::to_string(&references)
                .map_err(|err| ApiError::internal(err.to_string()))?,
        )
    };
    let attempts = collect_attempts(&state, &parent);
    let diagnosis = latest_diagnosis(&state, &parent);
    let evidence = HandoffEvidence {
        purpose,
        recipient_id: &profile.id,
        recipient_name: &profile.name,
        parent_id: &parent.id,
        workspace: &workspace,
        candidate_id: &candidate_id,
        candidate_fingerprint: &changes.fingerprint,
        base_commit: &changes.base_commit,
        candidate_status: &changes.status,
        suite: owner_plan.suite,
        repairs: owner_plan.repairs,
        // Preserve the candidate owner's original user goal; ordinary chat
        // ancestors or later handoff request text never replace it.
        task: &owner.task,
        events: &owner.events,
        error: owner.error.as_deref().or(parent.error.as_deref()),
        files: &changes.files,
        diff_truncated: changes.diff_truncated,
        attempts: &attempts,
        diagnosis: diagnosis.as_deref(),
        references_json: references_json.as_deref(),
        budget: parent.budget.as_ref(),
        role: &role,
        role_suffix: &role_suffix,
        api_repair,
    };
    let built = context::build(&evidence);
    let context_blocked = built.blocked.clone();
    let (prompt, mut omissions) = if api_repair {
        api_repair_prompt(&built, &approved_files).map_err(ApiError::bad_request)?
    } else {
        if is_api && context_blocked.is_some() {
            return Err(ApiError::bad_request(
                "Required handoff evidence exceeds the preview size limit. Reduce the task or remove references and generate a new preview.",
            ));
        }
        (built.prompt, built.omissions)
    };
    if let Some(scope) = repair_scope {
        let note = if scope.blocked.is_some() {
            format!(
                "Verification scope: {} (repair handoff blocked).",
                scope.label
            )
        } else if scope.full_suite_confirmation_required {
            "Verification scope: full test suite. Confirming requires full_suite_confirmed: true for this execution.".to_owned()
        } else {
            format!("Verification scope: {}.", scope.label)
        };
        if !omissions.iter().any(|existing| existing == &note) {
            omissions.push(note);
        }
    }
    let prompt_bytes = prompt.len();
    let mut blocked_parts = Vec::new();
    if let Some(blocked) = context_blocked {
        blocked_parts.push(blocked);
    }
    blocked_parts.extend(api_blocked);
    if let Some(blocked) = budget_blocked(parent.budget.as_ref()) {
        blocked_parts.push(blocked);
    }
    if let Some(reason) = interrupted {
        blocked_parts.push(reason);
    }
    if let Some(reason) = repair_scope.and_then(|scope| scope.blocked) {
        blocked_parts.push(reason.to_owned());
    }
    if purpose == Purpose::Diagnose {
        if let Err(err) = crate::delivery::diagnose::available_for_desktop(&role_hub, state.mock) {
            blocked_parts.push(format!(
                "Read-only diagnosis is unavailable for this configuration: {err:#}"
            ));
        }
    }
    let blocked = if blocked_parts.is_empty() {
        None
    } else {
        Some(blocked_parts.join(" "))
    };
    let now = now_ms();
    let expires_at_ms = now.saturating_add(PREVIEW_TTL_MS);
    let preview_id = uuid::Uuid::new_v4().to_string();
    let mut warning = preview_warning(parent.budget.as_ref(), &profile.name);
    if let Some(scope) = repair_scope {
        let scope_note = if scope.blocked.is_some() {
            Some(REVIEWED_REPAIR_BLOCK)
        } else if scope.full_suite_confirmation_required {
            Some("This repair handoff will run the full test suite. Confirming it requires full_suite_confirmed: true for this execution.")
        } else {
            None
        };
        if let Some(scope_note) = scope_note {
            warning = Some(match warning {
                Some(existing) => format!("{scope_note} {existing}"),
                None => scope_note.to_owned(),
            });
        }
    }
    let response = PreviewResponse {
        preview_id: preview_id.clone(),
        expires_at_ms,
        profile_id: profile.id.clone(),
        recipient: profile.name.clone(),
        purpose: purpose.as_str().to_owned(),
        prompt: prompt.clone(),
        prompt_bytes,
        omissions,
        budget: budget_value(parent.budget.as_ref()),
        warning,
        blocked: blocked.clone(),
        endpoint: api_binding.as_ref().map(|api| api.endpoint.clone()),
        model: api_binding.as_ref().map(|api| api.model.clone()),
        protocol: api_binding.as_ref().map(|api| api.protocol.clone()),
        connection_revision: api_binding.as_ref().map(|api| api.connection_revision),
    };
    let mut response_body =
        serde_json::to_value(&response).map_err(|err| ApiError::internal(err.to_string()))?;
    if let (Some(scope), Some(object)) = (repair_scope, response_body.as_object_mut()) {
        object.insert(
            "verification_scope".to_owned(),
            serde_json::json!(scope.label),
        );
        object.insert(
            "full_suite_confirmation_required".to_owned(),
            serde_json::json!(scope.full_suite_confirmation_required),
        );
    }
    let stored = StoredPreview {
        response: response.clone(),
        parent_id: parent.id.clone(),
        parent_status: parent.status.clone(),
        project: workspace.clone(),
        workspace: workspace.clone(),
        owner_id: owner.id.clone(),
        candidate_id,
        candidate_fingerprint: changes.fingerprint.clone(),
        test_digest: test_digest_value,
        profile,
        registry_revision,
        purpose: purpose.as_str().to_owned(),
        implementer_id,
        task: owner.task.clone(),
        plan: Plan {
            suite: owner_plan.suite,
            repairs: owner_plan.repairs,
            check_only: false,
        },
        references,
        expires_at_ms,
        api: api_binding,
    };
    let mut store = state
        .sessions
        .handoffs
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    store.purge(now);
    store.insert(preview_id, stored);
    Ok(Json(response_body))
}

fn references_valid(state: &DesktopState, references: &[Excerpt], workspace: &str) -> bool {
    if references.is_empty() {
        return true;
    }
    let history = state.sessions.lock();
    for reference in references {
        let Ok(value) = serde_json::to_value(reference) else {
            return false;
        };
        let Some(id) = value.get("id").and_then(|id| id.as_str()) else {
            return false;
        };
        let Some(record) = history.get(id) else {
            return false;
        };
        if record.workspace != workspace || record.status != SessionStatus::Completed {
            return false;
        }
        if record.delivery.is_some_and(|plan| plan.check_only) {
            return false;
        }
        if !record
            .output
            .as_deref()
            .is_some_and(|output| !output.trim().is_empty())
        {
            return false;
        }
    }
    true
}

/// Preview bindings rechecked after the workspace lane is acquired and before
/// any model call starts, so a handoff that waited in the queue cannot run
/// against a changed candidate, configuration, baseline, reference or an
/// expired preview.
pub(super) struct ExecuteValidation<'a> {
    pub parent_id: &'a str,
    pub owner_id: &'a str,
    pub workspace: &'a str,
    pub candidate_id: &'a str,
    pub candidate_fingerprint: &'a str,
    pub test_digest: &'a str,
    pub expires_at_ms: u64,
    pub profile: &'a Profile,
    pub registry_revision: u64,
    pub references: &'a [Excerpt],
    pub purpose: &'a str,
    /// Pinned API connection, endpoint revision and approved files, if any.
    pub api: Option<&'a ApiBinding>,
    /// One-shot full-suite consent captured at confirm time for legacy repairs.
    pub full_suite_confirmed: bool,
}

/// Inputs for execution-time binding validation, grouped to keep the check
/// signature small and readable.
#[derive(Clone, Copy)]
pub(super) struct ExecutionBindings<'a> {
    pub now: u64,
    pub expires_at_ms: u64,
    pub stored_test_digest: &'a str,
    pub owner_events: &'a [CollaborationEvent],
    pub stored_registry_revision: u64,
    pub current_registry_revision: u64,
    pub stored_profile: &'a Profile,
    pub current_profile: Option<&'a Profile>,
    pub references_ok: bool,
}

/// Pure binding checks shared by execution-time revalidation and its tests.
fn validate_execution_bindings(bindings: &ExecutionBindings<'_>) -> Result<(), String> {
    let ExecutionBindings {
        now,
        expires_at_ms,
        stored_test_digest,
        owner_events,
        stored_registry_revision,
        current_registry_revision,
        stored_profile,
        current_profile,
        references_ok,
    } = *bindings;
    if now >= expires_at_ms {
        return Err("Handoff preview expired before execution. Generate a new preview.".to_owned());
    }
    if test_digest(owner_events) != stored_test_digest {
        return Err(
            "Original test baseline changed since the preview. Generate a new preview.".to_owned(),
        );
    }
    if stored_registry_revision != current_registry_revision {
        return Err(
            "Agent configuration changed since the preview. Generate a new preview.".to_owned(),
        );
    }
    let Some(current_profile) = current_profile else {
        return Err(
            "Agent configuration changed since the preview. Generate a new preview.".to_owned(),
        );
    };
    if !current_profile.enabled
        || serde_json::to_value(current_profile).ok() != serde_json::to_value(stored_profile).ok()
    {
        return Err(
            "Agent configuration changed since the preview. Generate a new preview.".to_owned(),
        );
    }
    if !references_ok {
        return Err(
            "A selected project reference changed since the preview. Generate a new preview."
                .to_owned(),
        );
    }
    Ok(())
}

/// Revalidate the preview binding inside the lane permit before execution.
/// Every lock is scoped and released synchronously; no lock is held across an
/// await point.
pub(super) fn revalidate_execution(
    state: &DesktopState,
    check: &ExecuteValidation<'_>,
) -> Result<(), String> {
    let project = resolve_project(state, Some(Path::new(check.workspace))).map_err(|err| err.1)?;
    if project.display().to_string() != check.workspace {
        return Err("Project path changed since the preview. Generate a new preview.".to_owned());
    }
    let owner = state
        .sessions
        .get(check.owner_id)
        .ok_or_else(|| "Candidate session is no longer available.".to_owned())?;
    if check.purpose == "repair" {
        let scope = repair_scope_for(state, check.owner_id);
        if let Some(message) = repair_scope_error(scope, check.full_suite_confirmed) {
            return Err(message);
        }
    }
    let seeds = candidate_chain_seeds(state, check.parent_id, check.owner_id);
    if let Some(reason) =
        interrupted_charge_block(state, check.workspace, check.candidate_id, &seeds)
    {
        return Err(reason);
    }
    let changes = WorkspaceManager::changes(&project, check.owner_id)
        .map_err(|err| workspaces::map_workspace_error(err).1)?
        .ok_or_else(|| {
            "Candidate changes are no longer available. Generate a new preview.".to_owned()
        })?;
    if changes.status != "needs_repair"
        || changes.candidate_id.to_string() != check.candidate_id
        || changes.fingerprint != check.candidate_fingerprint
    {
        return Err("Candidate changed since the preview. Generate a new preview.".to_owned());
    }
    if !WorkspaceManager::candidate_unchanged(&project, check.owner_id, None)
        .map_err(|err| workspaces::map_workspace_error(err).1)?
    {
        return Err(
            "Candidate content changed since the preview. Generate a new preview.".to_owned(),
        );
    }
    if check.purpose == "repair" {
        workspaces::ensure_resumable(state, &owner).map_err(|err| err.1)?;
    }
    let (current_profile, current_revision) = {
        let guard = state
            .sessions
            .registry
            .lock()
            .map_err(|_| "Agent configuration is unavailable.".to_owned())?;
        let registry = guard
            .clone()
            .map_err(|_| "Agent configuration is unavailable.".to_owned())?;
        let revision = registry.revision;
        let profile = registry
            .profiles
            .into_iter()
            .find(|profile| profile.id == check.profile.id);
        (profile, revision)
    };
    validate_execution_bindings(&ExecutionBindings {
        now: now_ms(),
        expires_at_ms: check.expires_at_ms,
        stored_test_digest: check.test_digest,
        owner_events: &owner.events,
        stored_registry_revision: check.registry_revision,
        current_registry_revision: current_revision,
        stored_profile: check.profile,
        current_profile: current_profile.as_ref(),
        references_ok: references_valid(state, check.references, check.workspace),
    })?;
    match check.api {
        Some(api) => validate_api_binding(state, &owner, check.profile, check.purpose, api),
        None if check.profile.engine == "api" => {
            Err("Agent connection binding is missing. Generate a new preview.".to_owned())
        }
        None => Ok(()),
    }
}

/// POST /api/sessions/{id}/handoffs
pub(super) async fn confirm(
    State(state): State<DesktopState>,
    AxumPath(id): AxumPath<String>,
    Json(request): Json<ConfirmRequest>,
) -> Result<(StatusCode, Json<SessionRecord>), ApiError> {
    let idempotency_key = request.idempotency_key.trim();
    let preview_id = request.preview_id.trim();
    if preview_id.is_empty() {
        return Err(ApiError::bad_request("preview_id is required"));
    }
    if idempotency_key.is_empty() || idempotency_key.chars().count() > MAX_IDEMPOTENCY_KEY_CHARS {
        return Err(ApiError::bad_request(
            "idempotency_key must be between 1 and 200 characters",
        ));
    }
    // Hold the handoff store lock across idempotency lookup, preview
    // validation, preview consumption and record creation so concurrent
    // double-submits cannot create or bill two children.
    let mut store = state
        .sessions
        .handoffs
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let existing = {
        let history = state.sessions.lock();
        // Bind the cloned result before returning so the iterator temporary
        // that borrows the history guard is dropped inside this block.
        let found = history
            .values()
            .find(|record| record.idempotency_key.as_deref() == Some(idempotency_key))
            .cloned();
        found
    };
    if let Some(existing) = existing {
        if existing.parent_id.as_deref() == Some(id.as_str()) {
            return Ok((StatusCode::CREATED, Json(existing)));
        }
        return Err(ApiError::conflict(
            "Idempotency key was already used for a different handoff",
        ));
    }
    let now = now_ms();
    let Some(stored) = store.previews.get(preview_id).cloned() else {
        return Err(ApiError::conflict(
            "Handoff preview is expired or no longer valid. Generate a new preview.",
        ));
    };
    if now >= stored.expires_at_ms {
        store.previews.remove(preview_id);
        return Err(ApiError::conflict(
            "Handoff preview expired. Generate a new preview.",
        ));
    }
    if stored.parent_id != id {
        return Err(ApiError::conflict(
            "Handoff preview belongs to a different session.",
        ));
    }
    if let Some(blocked) = stored.response.blocked.clone() {
        return Err(ApiError::conflict(format!("Handoff is blocked: {blocked}")));
    }
    let parent = state
        .sessions
        .get(&stored.parent_id)
        .ok_or_else(|| ApiError::conflict("Parent session is no longer available."))?;
    if parent.status != stored.parent_status {
        return Err(ApiError::conflict(
            "Parent session changed. Generate a new preview.",
        ));
    }
    let project =
        resolve_project(&state, Some(Path::new(&stored.workspace))).map_err(as_conflict)?;
    let workspace = project.display().to_string();
    if workspace != stored.project || workspace != stored.workspace {
        return Err(ApiError::conflict(
            "Project path changed. Generate a new preview.",
        ));
    }
    let owner = state
        .sessions
        .get(&stored.owner_id)
        .ok_or_else(|| ApiError::conflict("Candidate session is no longer available."))?;
    if stored.purpose == "repair" {
        let scope = repair_scope_for(&state, &stored.owner_id);
        if scope.blocked.is_some() {
            return Err(ApiError::conflict(format!(
                "Repair handoff is blocked: {}",
                scope.blocked.unwrap_or_default()
            )));
        }
        if let Some(message) = repair_scope_error(scope, request.full_suite_confirmed) {
            return Err(ApiError::bad_request(message));
        }
    }
    let seeds = candidate_chain_seeds(&state, &stored.parent_id, &stored.owner_id);
    if let Some(reason) =
        interrupted_charge_block(&state, &stored.workspace, &stored.candidate_id, &seeds)
    {
        return Err(ApiError::conflict(format!("Handoff is blocked: {reason}")));
    }
    let changes = WorkspaceManager::changes(&project, &stored.owner_id)
        .map_err(workspaces::map_workspace_error)?
        .ok_or_else(|| {
            ApiError::conflict("Candidate changes are no longer available. Generate a new preview.")
        })?;
    if changes.status != "needs_repair"
        || changes.candidate_id.to_string() != stored.candidate_id
        || changes.fingerprint != stored.candidate_fingerprint
    {
        return Err(ApiError::conflict(
            "Candidate changed since the preview. Generate a new preview.",
        ));
    }
    if !WorkspaceManager::candidate_unchanged(&project, &stored.owner_id, None)
        .map_err(workspaces::map_workspace_error)?
    {
        return Err(ApiError::conflict(
            "Candidate content changed since the preview. Generate a new preview.",
        ));
    }
    if test_digest(&owner.events) != stored.test_digest {
        return Err(ApiError::conflict(
            "Original test baseline changed since the preview. Generate a new preview.",
        ));
    }
    let (current_profile, current_revision) = {
        let guard = state.sessions.registry.lock().unwrap();
        let registry = guard.clone().map_err(ApiError::internal)?;
        let revision = registry.revision;
        let profile = registry
            .profiles
            .into_iter()
            .find(|profile| profile.id == stored.profile.id);
        (profile, revision)
    };
    if current_revision != stored.registry_revision {
        return Err(ApiError::conflict(
            "Agent configuration changed. Generate a new preview.",
        ));
    }
    let Some(current_profile) = current_profile else {
        return Err(ApiError::conflict(
            "Agent configuration changed. Generate a new preview.",
        ));
    };
    if !current_profile.enabled
        || serde_json::to_value(&current_profile).ok() != serde_json::to_value(&stored.profile).ok()
    {
        return Err(ApiError::conflict(
            "Agent configuration changed. Generate a new preview.",
        ));
    }
    match &stored.api {
        Some(api) => validate_api_binding(&state, &owner, &current_profile, &stored.purpose, api)
            .map_err(ApiError::conflict)?,
        None if stored.profile.engine == "api" => {
            return Err(ApiError::conflict(
                "Agent connection binding is missing. Generate a new preview.",
            ));
        }
        None => {}
    }
    if !references_valid(&state, &stored.references, &stored.workspace) {
        return Err(ApiError::conflict(
            "A selected project reference changed. Generate a new preview.",
        ));
    }
    if stored.purpose == "repair" {
        workspaces::ensure_resumable(&state, &owner).map_err(as_conflict)?;
    }
    let mut role_hub = state.hub.clone();
    role_hub.workspace = project.clone();
    apply_api_hub(&mut role_hub, &state.data_dir, stored.api.as_ref());
    Assignment {
        lead: stored.profile.clone(),
        reviewer: None,
        workflow: None,
    }
    .configure(&mut role_hub, state.mock);
    if stored.purpose == "diagnose" {
        if let Err(err) = crate::delivery::diagnose::available_for_desktop(&role_hub, state.mock) {
            return Err(ApiError::conflict(format!(
                "Read-only diagnosis is unavailable: {err:#}"
            )));
        }
    }
    if let Some(blocked) = budget_blocked(parent.budget.as_ref()) {
        return Err(ApiError::conflict(format!("Handoff is blocked: {blocked}")));
    }
    let assignment = Assignment {
        lead: stored.profile.clone(),
        reviewer: None,
        workflow: None,
    };
    let child_id = uuid::Uuid::new_v4().to_string();
    let created = now_ms();
    let mut record = SessionRecord {
        id: child_id.clone(),
        task: stored.task.clone(),
        status: SessionStatus::Queued,
        created_at_ms: created,
        updated_at_ms: created,
        workspace: stored.workspace.clone(),
        run_dir: None,
        transcript_path: None,
        output: None,
        error: None,
        lead_agent: stored.profile.runtime_id().to_owned(),
        peer_review: false,
        events: Vec::new(),
        references: stored.references.clone(),
        parent_id: Some(id.clone()),
        live: String::new(),
        assignment: Some(assignment.clone()),
        delivery: Some(stored.plan),
        usage: None,
        isolate: true,
        // Keep the parent snapshot until the child's own budget scope starts.
        budget: child_initial_budget(&parent),
        purpose: Some(stored.purpose.clone()),
        candidate_id: stored.candidate_id.clone(),
        implementer_id: stored.implementer_id.clone(),
        idempotency_key: Some(idempotency_key.to_owned()),
        steerable: false,
    };
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let wait_for = state.sessions.append(&mut record, stop)?;
    // The preview is consumed only after the child record was accepted.
    store.previews.remove(preview_id);
    drop(store);
    execute::spawn(
        state.clone(),
        execute::ExecuteSpec {
            child_id: child_id.clone(),
            parent_id: stored.parent_id.clone(),
            owner_id: stored.owner_id.clone(),
            prompt: stored.response.prompt.clone(),
            task: stored.task.clone(),
            purpose: stored.purpose.clone(),
            workspace: stored.workspace.clone(),
            suite: stored.plan.suite,
            repairs: stored.plan.repairs,
            assignment,
            profile_id: stored.profile.id.clone(),
            candidate_id: stored.candidate_id.clone(),
            candidate_fingerprint: stored.candidate_fingerprint.clone(),
            test_digest: stored.test_digest.clone(),
            registry_revision: stored.registry_revision,
            expires_at_ms: stored.expires_at_ms,
            references: stored.references.clone(),
            api: stored.api.clone(),
            full_suite_confirmed: request.full_suite_confirmed,
            wait_for,
            stopped,
        },
    );
    Ok((StatusCode::CREATED, Json(record)))
}

#[cfg(test)]
mod tests;
