//! Execute confirmed handoff children: read-only diagnosis or candidate repair.
//!
//! Both paths inherit the parent budget limits and cumulative usage, install
//! the profile ids in the budget ledger and share the single workspace lane.
//! Diagnosis sends the approved preview prompt as the exact model input and
//! never touches the candidate worktree. Repair resumes the original candidate
//! and sends the approved preview prompt as its first implementation input.
//! API children also carry the pinned connection revision and approved files
//! in the hub so provider invocation and patch application stay bound to the
//! confirmed preview.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::anyhow;

use super::super::{
    now_ms, resolve_handoff_limits, stable_workspace_path, workspaces, DesktopState, Excerpt,
    SessionStatus,
};
use super::{merge_child_budget, revalidate_execution, ApiBinding, ExecuteValidation};
use crate::delivery::Plan;
use crate::orchestrator::{CollaborationEvent, EventSink};
use crate::registry::Assignment;
use crate::runtime::budget::Budget;

/// Everything one confirmed handoff child needs to start.
pub(super) struct ExecuteSpec {
    pub child_id: String,
    /// Immediate parent session used for history and cumulative budget lookup.
    pub parent_id: String,
    /// Session that owns the candidate journal (for resume).
    pub owner_id: String,
    /// Exact prompt approved in the preview.
    pub prompt: String,
    /// Original user task used for later repair attempts and transcripts.
    pub task: String,
    pub purpose: String,
    /// Stable project workspace path.
    pub workspace: String,
    pub suite: crate::delivery::Suite,
    pub repairs: u8,
    pub assignment: Assignment,
    pub profile_id: String,
    /// Candidate identity recorded by the confirmed preview.
    pub candidate_id: String,
    /// Candidate patch fingerprint recorded by the confirmed preview.
    pub candidate_fingerprint: String,
    /// Original test digest recorded by the confirmed preview.
    pub test_digest: String,
    /// Registry revision recorded when the profile was previewed.
    pub registry_revision: u64,
    /// Preview expiry timestamp rechecked inside the workspace lane.
    pub expires_at_ms: u64,
    /// Selected project references revalidated before execution.
    pub references: Vec<Excerpt>,
    /// Pinned API endpoint, revision and approved files, if any.
    pub api: Option<ApiBinding>,
    /// One-shot full-suite consent captured at confirm time for legacy repairs.
    pub full_suite_confirmed: bool,
    pub wait_for: Option<String>,
    pub stopped: tokio::sync::oneshot::Receiver<()>,
}

/// Spawn the background task for one confirmed handoff.
pub(super) fn spawn(state: DesktopState, spec: ExecuteSpec) {
    let sessions = state.sessions.clone();
    let data_dir = state.data_dir.clone();
    let project_path = PathBuf::from(&spec.workspace);
    let plan = Plan {
        suite: spec.suite,
        repairs: spec.repairs,
        check_only: false,
    };
    let lead_name = spec.assignment.lead.runtime_id().to_owned();
    let profile_snapshot = spec.assignment.lead.clone();
    let api_binding = spec.api.clone();
    let mut hub = state.hub.clone();
    hub.workspace = project_path.clone();
    hub.data_dir = data_dir.clone();
    hub.api_files = spec
        .api
        .as_ref()
        .map(|api| api.files.clone())
        .unwrap_or_default();
    hub.connection_revisions = match spec.api.as_ref() {
        Some(api) => {
            std::collections::HashMap::from([(api.connection_id.clone(), api.connection_revision)])
        }
        None => std::collections::HashMap::new(),
    };
    spec.assignment.configure(&mut hub, state.mock);
    let project_identity = stable_workspace_path(&project_path);
    let validation_state = state.clone();
    let ExecuteSpec {
        child_id,
        parent_id,
        owner_id,
        prompt,
        task,
        purpose,
        workspace,
        assignment: _,
        profile_id,
        candidate_id,
        candidate_fingerprint,
        test_digest,
        registry_revision,
        expires_at_ms,
        references,
        full_suite_confirmed,
        wait_for,
        mut stopped,
        ..
    } = spec;

    tokio::spawn(async move {
        let stats = sessions.clone();
        let meter_id = child_id.clone();
        let meter: crate::runtime::Meter = Arc::new(move |input, output| {
            if let Some(r) = stats.lock().get_mut(&meter_id) {
                let usage = r.usage.get_or_insert([0, 0]);
                usage[0] = usage[0].saturating_add(input);
                usage[1] = usage[1].saturating_add(output);
            }
        });
        let progress = sessions.clone();
        let progress_id = child_id.clone();
        let stream: crate::runtime::Progress = Arc::new(move |text| {
            if let Some(r) = progress.lock().get_mut(&progress_id) {
                r.live.push_str(text);
                if r.live.len() > 16384 {
                    let cut = r.live.ceil_char_boundary(r.live.len() - 12000);
                    r.live.drain(..cut);
                }
            }
        });
        let mut active_budget: Option<Arc<Budget>> = None;
        let mut candidate_handled = false;
        // Box the outer state machine so debug builds stay off the worker
        // stack while polling nested delivery/verification futures.
        let execute = Box::pin(async {
            if let Some(parent) = wait_for {
                loop {
                    let status = sessions.lock().get(&parent).map(|r| r.status.clone());
                    match status {
                        Some(SessionStatus::Completed) => break,
                        Some(SessionStatus::Running | SessionStatus::Queued) => {
                            tokio::time::sleep(std::time::Duration::from_millis(120)).await;
                        }
                        _ => {
                            sessions.mark_failed_if_running(
                                &child_id,
                                "Previous turn stopped or failed. Retry to continue.".into(),
                            );
                            return;
                        }
                    }
                }
            }
            let _permit = sessions.lane.clone().acquire_owned().await.unwrap();
            // Revalidate the preview binding inside the lane permit before any
            // model call starts. A queued handoff may outlive its preview or
            // its candidate, profile, baseline or references may have changed
            // while it waited. All checks are synchronous and release their
            // locks before the first await.
            let validation = ExecuteValidation {
                parent_id: &parent_id,
                owner_id: &owner_id,
                workspace: &workspace,
                candidate_id: &candidate_id,
                candidate_fingerprint: &candidate_fingerprint,
                test_digest: &test_digest,
                expires_at_ms,
                profile: &profile_snapshot,
                registry_revision,
                references: &references,
                purpose: &purpose,
                api: api_binding.as_ref(),
                full_suite_confirmed,
            };
            if let Err(message) = revalidate_execution(&validation_state, &validation) {
                sessions.mark_failed_if_running(&child_id, message);
                return;
            }
            if let Some(r) = sessions.lock().get_mut(&child_id) {
                r.status = SessionStatus::Running;
            }
            // Handoff children inherit the parent's remaining limits and used
            // calls, wall time and tokens so the shared budget never resets.
            let prior = {
                let history = sessions.lock();
                history
                    .get(&parent_id)
                    .and_then(|parent| parent.budget.clone())
            };
            let limits = match resolve_handoff_limits(None, prior.as_ref()) {
                Ok(limits) => limits,
                Err(message) => {
                    sessions.mark_failed_if_running(&child_id, message);
                    return;
                }
            };
            let budget = match Budget::new(limits, prior) {
                Ok(budget) => Arc::new(budget),
                Err(err) => {
                    sessions.mark_failed_if_running(&child_id, format!("{err:#}"));
                    return;
                }
            };
            budget.set_profiles(&profile_id, None);
            active_budget = Some(budget.clone());
            sessions
                .budgets
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(child_id.clone(), budget.clone());
            let work = Box::pin(async {
                if purpose == "diagnose" {
                    let other = if lead_name == "claude" {
                        "codex"
                    } else {
                        "claude"
                    };
                    if let Err(err) = crate::delivery::diagnose::available_for_desktop(
                        &hub,
                        validation_state.mock,
                    ) {
                        return Err(anyhow!("Read-only diagnosis is unavailable: {err:#}"));
                    }
                    sessions.apply_event(
                        &child_id,
                        CollaborationEvent::TurnStarted {
                            turn: 1,
                            agent: lead_name.clone(),
                            peer: other.to_owned(),
                            inbox: Vec::new(),
                        },
                    );
                    let started = Instant::now();
                    let result = async {
                        crate::runtime::budget::set_phase("diagnose");
                        crate::delivery::diagnose::run_for_desktop(
                            &hub,
                            &prompt,
                            validation_state.mock,
                        )
                        .await
                    }
                    .await;
                    match result {
                        Ok(output) => {
                            let duration = started.elapsed().as_millis() as u64;
                            sessions.apply_event(
                                &child_id,
                                CollaborationEvent::TurnFinished {
                                    turn: 1,
                                    agent: lead_name.clone(),
                                    raw_output: output.clone(),
                                    final_text: Some(output.clone()),
                                    wait: false,
                                    duration_ms: duration,
                                },
                            );
                            sessions
                                .apply_event(&child_id, CollaborationEvent::Finished { output });
                            Ok(())
                        }
                        Err(err) => Err(err),
                    }
                } else {
                    let prepared = workspaces::prepare(
                        &data_dir,
                        &child_id,
                        &project_path,
                        plan.suite,
                        Some(&owner_id),
                        true,
                    )
                    .map_err(|err| anyhow!("Cannot resume isolated candidate: {err:#}"))?;
                    let updated = {
                        let mut map = sessions.lock();
                        if let Some(r) = map.get_mut(&child_id) {
                            if r.candidate_id != prepared.candidate_id {
                                r.candidate_id = prepared.candidate_id.clone();
                                r.updated_at_ms = now_ms();
                                Some(r.clone())
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    };
                    if let Some(r) = updated {
                        sessions.persist(&r);
                    }
                    let mut execution_hub = hub.clone();
                    execution_hub.workspace = prepared.execution;
                    let expected =
                        sessions
                            .lock()
                            .test_baseline(Some(&parent_id), &workspace, plan.suite);
                    let deferred_finished: Arc<Mutex<Option<CollaborationEvent>>> =
                        Arc::new(Mutex::new(None));
                    let deferred_sink = deferred_finished.clone();
                    let observer_sessions = sessions.clone();
                    let observer_id = child_id.clone();
                    let sink: EventSink = Arc::new(move |event| {
                        if matches!(event, CollaborationEvent::Finished { .. }) {
                            *deferred_sink.lock().unwrap_or_else(|e| e.into_inner()) = Some(event);
                            return;
                        }
                        observer_sessions.apply_event(&observer_id, event);
                    });
                    let result = Box::pin(crate::delivery::deliver_with_first_prompt(
                        &execution_hub,
                        &task,
                        &prompt,
                        plan,
                        sink,
                        &sessions.baselines,
                        expected.as_deref(),
                    ))
                    .await;
                    let accepted = result.is_ok();
                    let events = sessions
                        .get(&child_id)
                        .map(|record| record.events)
                        .unwrap_or_default();
                    let input = workspaces::acceptance_input(&events);
                    let finish_result = workspaces::finish(&data_dir, &child_id, accepted, input);
                    candidate_handled = finish_result.is_ok();
                    finish_result
                        .map_err(|err| anyhow!("Cannot record candidate changes: {err:#}"))?;
                    if let Some(event) = deferred_finished
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .take()
                    {
                        sessions.apply_event(&child_id, event);
                    }
                    result
                }
            });
            let future =
                crate::delivery::Baselines::scope(project_identity.clone(), budget.scope(work));
            if let Err(err) = crate::runtime::PROGRESS
                .scope(stream, crate::runtime::METER.scope(meter, future))
                .await
            {
                let message = format!("{err:#}");
                if purpose == "repair"
                    && sessions
                        .get(&child_id)
                        .is_some_and(|r| r.status == SessionStatus::Completed)
                {
                    sessions.fail_session(&child_id, message);
                } else {
                    sessions.mark_failed_if_running(&child_id, message);
                }
            }
            // Persist the final budget before the lane permit is released so a
            // following handoff reads the completed child report.
            {
                let updated = {
                    let mut map = sessions.lock();
                    if let Some(r) = map.get_mut(&child_id) {
                        r.budget = merge_child_budget(Some(budget.report()), r.budget.clone());
                        r.updated_at_ms = now_ms();
                        Some(r.clone())
                    } else {
                        None
                    }
                };
                if let Some(r) = updated {
                    sessions.persist(&r);
                }
            }
        });
        let cancelled = tokio::select! {
            biased;
            _ = &mut stopped => true,
            _ = execute => false,
        };
        sessions
            .budgets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&child_id);
        let report = active_budget.as_ref().map(|budget| budget.report());
        // Only an isolated repair owns the shared candidate worktree. A
        // cancelled repair settles the candidate; a diagnosis never settles or
        // modifies the candidate at all.
        if purpose == "repair" && !candidate_handled {
            workspaces::settle(&data_dir, &child_id);
        }
        {
            let mut map = sessions.lock();
            if let Some(r) = map.get_mut(&child_id) {
                let mut changed = false;
                if cancelled && matches!(r.status, SessionStatus::Running | SessionStatus::Queued) {
                    r.status = SessionStatus::Cancelled;
                    r.live.clear();
                    changed = true;
                }
                // A child cancelled or rejected before its budget scope started
                // keeps the inherited parent snapshot instead of clearing it.
                let next_budget = merge_child_budget(report, r.budget.clone());
                if next_budget != r.budget {
                    r.budget = next_budget;
                    changed = true;
                }
                if changed {
                    r.updated_at_ms = now_ms();
                    sessions.persist(r);
                }
            }
        }
        sessions.stops.lock().unwrap().remove(&child_id);
    });
}
