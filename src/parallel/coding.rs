//! Parallel coding orchestration (P1-06).
//!
//! The lead plans independent subtasks from the exact approved file contents.
//! Workers run concurrently and each applies its structured JSON patch to a
//! private `Tree`; the resulting file contents are merged three-way in memory
//! in deterministic worker/file order. Real conflicts are resolved by the lead
//! through another structured JSON patch that must integrate both sides, and
//! the final merged files are applied once to the candidate workspace via
//! `delivery::api_patch` using the original approved digests. No `Finished`
//! event is emitted here; verified delivery owns completion.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde_json::json;
use tokio::task::JoinSet;

use crate::config::HubConfig;
use crate::delivery::api_patch::{self, ApprovedFile};
use crate::orchestrator::EventSink;
use crate::registry::Profile;

use super::planner::{self, Assignment};
use super::runner;
use super::trees::{self, Tree};
use super::{
    emit_parallel, emit_turn_finished, emit_turn_started, PHASE_PLAN, PHASE_SYNTHESIS,
    PHASE_WORKER, STATE_COMPLETED, STATE_FAILED, STATE_QUEUED, STATE_RUNNING,
};

mod patch;
mod prompts;

/// Event phase for deterministic per-file merges.
const PHASE_MERGE: &str = "merge";
/// Event phase for lead conflict resolution calls.
const PHASE_CONFLICT: &str = "conflict";

/// Result returned by one spawned worker task.
struct WorkerDone {
    /// Stable profile id used to associate the result regardless of join order.
    id: String,
    /// Logical private worktree label included in prompts and events.
    label: String,
    /// Final content of every approved file in this worker's private tree.
    contents: HashMap<String, String>,
    /// Approved file paths this worker actually changed.
    changed: Vec<String>,
}

/// Run one parallel coding turn against the candidate workspace in `hub`.
///
/// `files` are the digest-pinned approved files for every participant (CLI and
/// API). Returns the lead's plain-text change summary without emitting
/// `Finished`; delivery handles verification and completion.
pub(crate) async fn implement(
    hub: &HubConfig,
    task: &str,
    lead: &Profile,
    workers: &[Profile],
    files: &[ApprovedFile],
    sink: EventSink,
) -> Result<String> {
    // Spawned workers emit through the same serialized sink as the lead.
    let sink = super::serialize_sink(sink);
    validate_coding_inputs(hub, task, lead, workers, files)?;
    let task = task.trim();
    let candidate = hub.workspace.clone();

    // Capture budget and usage callbacks before spawning tasks that lose
    // task-local state. Every worker rescopes both inside its own task.
    let parent_budget = crate::runtime::budget::current();
    let meter = crate::runtime::METER.try_with(|meter| meter.clone()).ok();

    let labels: Vec<String> = workers
        .iter()
        .enumerate()
        .map(|(index, worker)| prompts::worktree_label(index, worker))
        .collect();

    let plan_turn = 1;
    let mut next_turn = workers.len() + 2;

    // Phase 1: the lead splits the approved files into one task per worker.
    let plan = run_plan(
        hub,
        task,
        lead,
        workers,
        files,
        plan_turn,
        parent_budget.clone(),
        &sink,
    )
    .await?;

    // Queue every worker in deterministic request order before spawning.
    for (index, (worker, assignment)) in workers.iter().zip(plan.iter()).enumerate() {
        let turn = index + 2;
        let event_task = prompts::worker_event_task(&labels[index], &assignment.task);
        emit_parallel(&sink, PHASE_WORKER, STATE_QUEUED, worker, &event_task, turn);
    }

    // Phase 2: run all workers concurrently. Each worker applies its structured
    // patch to its own private Tree and returns the resulting file contents.
    // Track running worker events so aborted siblings receive a terminal event.
    let states: WorkerStates = Arc::new(Mutex::new(HashMap::new()));
    let worker_meta: Vec<WorkerEventMeta> = workers
        .iter()
        .zip(plan.iter())
        .enumerate()
        .map(|(index, (worker, assignment))| WorkerEventMeta {
            worker: worker.clone(),
            task: prompts::worker_event_task(&labels[index], &assignment.task),
            turn: index + 2,
        })
        .collect();
    let mut set: JoinSet<Result<WorkerDone>> = JoinSet::new();
    for (index, (worker, assignment)) in workers.iter().zip(plan.iter()).enumerate() {
        let turn = index + 2;
        let label = labels[index].clone();
        let subtask = assignment.task.clone();
        let event_task = worker_meta[index].task.clone();
        let worker_prompt = prompts::worker_prompt(worker, task, &subtask, &label, files);
        let hub = hub.clone();
        let candidate = candidate.clone();
        let worker = worker.clone();
        let sink = sink.clone();
        let states = states.clone();
        let budget = parent_budget.clone();
        let meter = meter.clone();
        let files = files.to_vec();

        set.spawn(async move {
            let scope_id = worker.id.clone();
            let call = async move {
                let id = worker.id.clone();
                emit_worker_running(&sink, &states, &worker, &event_task, turn);
                emit_turn_started(&sink, turn, &id);
                match run_worker(&hub, &candidate, &worker, worker_prompt, &files).await {
                    Ok((contents, changed, duration)) => {
                        let trace = prompts::worker_trace_summary(&id, &changed);
                        emit_turn_finished(&sink, turn, &id, &trace, duration);
                        emit_worker_terminal(
                            &sink,
                            &states,
                            STATE_COMPLETED,
                            &worker,
                            &event_task,
                            turn,
                        );
                        Ok(WorkerDone {
                            id,
                            label,
                            contents,
                            changed,
                        })
                    }
                    Err(err) => {
                        emit_worker_terminal(
                            &sink,
                            &states,
                            STATE_FAILED,
                            &worker,
                            &event_task,
                            turn,
                        );
                        Err(err.context(format!("Parallel worker '{id}' failed")))
                    }
                }
            };
            let rescoped = async move {
                match meter {
                    Some(meter) => crate::runtime::METER.scope(meter, call).await,
                    None => call.await,
                }
            };
            crate::runtime::budget::parallel_scope(
                budget,
                scope_id,
                PHASE_WORKER.to_string(),
                rescoped,
            )
            .await
        });
    }

    // Associate results by stable profile id; join order is irrelevant.
    let mut results: HashMap<String, WorkerDone> = HashMap::with_capacity(workers.len());
    while let Some(joined) = set.join_next().await {
        match joined {
            Ok(Ok(done)) => {
                if results.insert(done.id.clone(), done).is_some() {
                    abort_workers_with_failure(&mut set, &sink, &states, &worker_meta).await;
                    return Err(anyhow!("Parallel worker returned duplicate results"));
                }
            }
            Ok(Err(err)) => {
                abort_workers_with_failure(&mut set, &sink, &states, &worker_meta).await;
                return Err(err);
            }
            Err(err) if err.is_cancelled() => {
                abort_workers_with_failure(&mut set, &sink, &states, &worker_meta).await;
                return Err(anyhow!("Parallel coding worker task was cancelled"));
            }
            Err(err) => {
                abort_workers_with_failure(&mut set, &sink, &states, &worker_meta).await;
                return Err(anyhow!("Parallel coding worker task failed: {err}"));
            }
        }
    }

    let mut ordered = Vec::with_capacity(workers.len());
    for worker in workers {
        let done = results
            .remove(&worker.id)
            .ok_or_else(|| anyhow!("Missing result for parallel worker '{}'", worker.id))?;
        ordered.push(done);
    }

    // Phase 3: deterministic in-memory three-way merge per approved file. A
    // conflict is resolved immediately by the lead before later contributions
    // merge against the updated result.
    let mut final_contents: Vec<String> = files.iter().map(|file| file.content.clone()).collect();
    let mut conflicts_resolved: Vec<String> = Vec::new();
    for (file_index, file) in files.iter().enumerate() {
        for (worker_index, worker) in workers.iter().enumerate() {
            let done = &ordered[worker_index];
            let theirs = done.contents.get(&file.path).ok_or_else(|| {
                anyhow!(
                    "Missing worktree result for {} from worker '{}'",
                    file.path,
                    worker.id
                )
            })?;
            if theirs.as_str() == file.content.as_str() {
                continue;
            }
            let current = final_contents[file_index].clone();
            let event_task = prompts::merge_task(&file.path, worker, &done.label);
            let turn = take_turn(&mut next_turn);
            emit_parallel(&sink, PHASE_MERGE, STATE_QUEUED, lead, &event_task, turn);
            emit_parallel(&sink, PHASE_MERGE, STATE_RUNNING, lead, &event_task, turn);
            let outcome = if theirs.as_str() == current.as_str() {
                Ok(Some(current.clone()))
            } else if current.as_str() == file.content.as_str() {
                Ok(Some(theirs.clone()))
            } else {
                trees::merge(file.content.as_str(), current.as_str(), theirs.as_str()).with_context(
                    || format!("Cannot merge {} from worker '{}'", file.path, worker.id),
                )
            };
            match outcome {
                Ok(Some(content)) => {
                    final_contents[file_index] = content;
                    emit_parallel(&sink, PHASE_MERGE, STATE_COMPLETED, lead, &event_task, turn);
                }
                Ok(None) => {
                    // Keep the merge step running while the lead resolves the
                    // real conflict, then close it with the resolution outcome.
                    let conflict_turn = take_turn(&mut next_turn);
                    let resolved = match resolve_conflict(
                        hub,
                        task,
                        lead,
                        workers,
                        &plan,
                        &labels,
                        file,
                        &current,
                        theirs,
                        worker,
                        &done.label,
                        conflict_turn,
                        parent_budget.clone(),
                        &sink,
                    )
                    .await
                    {
                        Ok(resolved) => resolved,
                        Err(err) => {
                            emit_parallel(
                                &sink,
                                PHASE_MERGE,
                                STATE_FAILED,
                                lead,
                                &event_task,
                                turn,
                            );
                            return Err(err);
                        }
                    };
                    final_contents[file_index] = resolved;
                    conflicts_resolved.push(format!(
                        "Resolved conflict in {} from worker {} ({})",
                        file.path, worker.id, done.label
                    ));
                    emit_parallel(&sink, PHASE_MERGE, STATE_COMPLETED, lead, &event_task, turn);
                }
                Err(err) => {
                    emit_parallel(&sink, PHASE_MERGE, STATE_FAILED, lead, &event_task, turn);
                    return Err(err);
                }
            }
        }
    }

    let final_changed: Vec<String> = files
        .iter()
        .zip(final_contents.iter())
        .filter(|(file, content)| content.as_str() != file.content.as_str())
        .map(|(file, _)| file.path.clone())
        .collect();
    if final_changed.is_empty() {
        bail!("Parallel coding produced no approved file changes");
    }

    // Phase 4: the lead writes a plain-text summary of the integrated work.
    let worker_changes: Vec<Vec<String>> =
        ordered.iter().map(|done| done.changed.clone()).collect();
    let synthesis_turn = take_turn(&mut next_turn);
    emit_parallel(
        &sink,
        PHASE_SYNTHESIS,
        STATE_QUEUED,
        lead,
        task,
        synthesis_turn,
    );
    emit_parallel(
        &sink,
        PHASE_SYNTHESIS,
        STATE_RUNNING,
        lead,
        task,
        synthesis_turn,
    );
    emit_turn_started(&sink, synthesis_turn, &lead.id);
    let synthesis_prompt = prompts::synthesis_prompt(
        lead,
        task,
        workers,
        &plan,
        &labels,
        &worker_changes,
        &final_changed,
        &conflicts_resolved,
    );
    let synthesis = crate::runtime::budget::parallel_scope(
        parent_budget,
        lead.id.clone(),
        PHASE_SYNTHESIS.to_string(),
        runner::call_agent(hub, lead, synthesis_prompt),
    )
    .await;
    let summary = match synthesis {
        Ok((output, duration)) => match prompts::validate_summary(&output) {
            Ok(summary) => {
                emit_turn_finished(&sink, synthesis_turn, &lead.id, &summary, duration);
                emit_parallel(
                    &sink,
                    PHASE_SYNTHESIS,
                    STATE_COMPLETED,
                    lead,
                    task,
                    synthesis_turn,
                );
                summary
            }
            Err(err) => {
                emit_parallel(
                    &sink,
                    PHASE_SYNTHESIS,
                    STATE_FAILED,
                    lead,
                    task,
                    synthesis_turn,
                );
                return Err(
                    err.context(format!("Invalid synthesis summary from lead '{}'", lead.id))
                );
            }
        },
        Err(err) => {
            emit_parallel(
                &sink,
                PHASE_SYNTHESIS,
                STATE_FAILED,
                lead,
                task,
                synthesis_turn,
            );
            return Err(err.context(format!(
                "Parallel coding synthesis failed for '{}'",
                lead.id
            )));
        }
    };

    // Phase 5: apply every merged file once to the candidate workspace using
    // the original approved digests.
    let answer = final_patch_answer(files, &final_contents)?;
    api_patch::apply(candidate.as_path(), files, &answer)
        .context("Cannot apply merged parallel changes to the candidate workspace")?;
    Ok(summary)
}

/// Run the lead planning call and validate the structured assignment JSON.
#[allow(clippy::too_many_arguments)]
async fn run_plan(
    hub: &HubConfig,
    task: &str,
    lead: &Profile,
    workers: &[Profile],
    files: &[ApprovedFile],
    turn: usize,
    budget: Option<crate::runtime::budget::Budget>,
    sink: &EventSink,
) -> Result<Vec<Assignment>> {
    emit_parallel(sink, PHASE_PLAN, STATE_QUEUED, lead, task, turn);
    emit_parallel(sink, PHASE_PLAN, STATE_RUNNING, lead, task, turn);
    emit_turn_started(sink, turn, &lead.id);
    let planner_prompt = prompts::planner_prompt(lead, workers, task, files);
    let result = crate::runtime::budget::parallel_scope(
        budget,
        lead.id.clone(),
        PHASE_PLAN.to_string(),
        runner::call_agent(hub, lead, planner_prompt),
    )
    .await;
    let (output, duration) = match result {
        Ok(value) => value,
        Err(err) => {
            emit_parallel(sink, PHASE_PLAN, STATE_FAILED, lead, task, turn);
            return Err(err.context(format!("Parallel coding planning failed for '{}'", lead.id)));
        }
    };
    match planner::parse_plan(&output, workers) {
        Ok(plan) => {
            emit_turn_finished(
                sink,
                turn,
                &lead.id,
                &prompts::plan_trace_summary(plan.len()),
                duration,
            );
            emit_parallel(sink, PHASE_PLAN, STATE_COMPLETED, lead, task, turn);
            Ok(plan)
        }
        Err(err) => {
            emit_turn_finished(sink, turn, &lead.id, "Planning response rejected", duration);
            emit_parallel(sink, PHASE_PLAN, STATE_FAILED, lead, task, turn);
            Err(err.context(format!("Invalid plan from lead '{}'", lead.id)))
        }
    }
}

/// Invoke one worker and apply its structured patch to a private worktree.
async fn run_worker(
    hub: &HubConfig,
    candidate: &Path,
    worker: &Profile,
    prompt: String,
    files: &[ApprovedFile],
) -> Result<(HashMap<String, String>, Vec<String>, Duration)> {
    let tree = Tree::create(candidate, files)
        .with_context(|| format!("Cannot create worktree for worker '{}'", worker.id))?;
    let (output, duration) = runner::call_agent(hub, worker, prompt).await?;
    api_patch::apply(tree.root(), files, &output)
        .with_context(|| format!("Worker '{}' returned an invalid patch", worker.id))?;

    let mut contents = HashMap::with_capacity(files.len());
    let mut changed = Vec::new();
    for file in files {
        let target = tree.root().join(&file.path);
        let content = std::fs::read_to_string(&target)
            .with_context(|| format!("Cannot read worker worktree file {}", file.path))?;
        if content != file.content {
            changed.push(file.path.clone());
        }
        contents.insert(file.path.clone(), content);
    }
    if changed.is_empty() {
        bail!(
            "Worker '{}' patch did not change any approved file",
            worker.id
        );
    }
    Ok((contents, changed, duration))
}

/// Ask the lead to resolve one real conflict with a structured JSON patch.
#[allow(clippy::too_many_arguments)]
async fn resolve_conflict(
    hub: &HubConfig,
    task: &str,
    lead: &Profile,
    workers: &[Profile],
    plan: &[Assignment],
    labels: &[String],
    file: &ApprovedFile,
    ours: &str,
    theirs: &str,
    worker: &Profile,
    worker_label: &str,
    turn: usize,
    budget: Option<crate::runtime::budget::Budget>,
    sink: &EventSink,
) -> Result<String> {
    let event_task = prompts::conflict_task(&file.path, worker, worker_label);
    emit_parallel(sink, PHASE_CONFLICT, STATE_QUEUED, lead, &event_task, turn);
    emit_parallel(sink, PHASE_CONFLICT, STATE_RUNNING, lead, &event_task, turn);
    emit_turn_started(sink, turn, &lead.id);
    let conflict_prompt = prompts::conflict_prompt(
        lead,
        task,
        workers,
        plan,
        labels,
        file,
        ours,
        theirs,
        worker,
        worker_label,
    );
    let result = crate::runtime::budget::parallel_scope(
        budget,
        lead.id.clone(),
        PHASE_CONFLICT.to_string(),
        runner::call_agent(hub, lead, conflict_prompt),
    )
    .await;
    let (output, duration) = match result {
        Ok(value) => value,
        Err(err) => {
            emit_parallel(sink, PHASE_CONFLICT, STATE_FAILED, lead, &event_task, turn);
            return Err(err.context(format!(
                "Parallel conflict resolution failed for '{}' in {}",
                lead.id, file.path
            )));
        }
    };
    let resolved = match patch::resolve(&file.content, ours, theirs, &file.path, &output) {
        Ok(resolved) => resolved,
        Err(err) => {
            emit_parallel(sink, PHASE_CONFLICT, STATE_FAILED, lead, &event_task, turn);
            return Err(err.context(format!(
                "Invalid conflict resolution from lead '{}' for {}",
                lead.id, file.path
            )));
        }
    };
    emit_turn_finished(
        sink,
        turn,
        &lead.id,
        &prompts::conflict_trace_summary(&file.path),
        duration,
    );
    emit_parallel(
        sink,
        PHASE_CONFLICT,
        STATE_COMPLETED,
        lead,
        &event_task,
        turn,
    );
    Ok(resolved)
}

/// Build the single candidate patch that replaces each changed approved file.
fn final_patch_answer(files: &[ApprovedFile], final_contents: &[String]) -> Result<String> {
    if files.len() != final_contents.len() {
        bail!("Approved file list and merged results do not match");
    }
    let edits: Vec<serde_json::Value> = files
        .iter()
        .zip(final_contents.iter())
        .filter(|(file, content)| content.as_str() != file.content.as_str())
        .map(|(file, content)| {
            json!({
                "path": file.path.as_str(),
                "before": file.content.as_str(),
                "after": content.as_str(),
            })
        })
        .collect();
    if edits.is_empty() {
        bail!("Parallel coding produced no approved file changes");
    }
    Ok(json!({
        "summary": format!(
            "Parallel team updated {} approved file(s)",
            edits.len()
        ),
        "edits": edits,
    })
    .to_string())
}

/// Validate edit permissions for every parallel coding participant.
///
/// `allow_edits` is only set for API profiles; CLI profiles never use it, so a
/// false value on a CLI profile must not be treated as read-only. Enabled
/// checks and other profile validation stay with the callers.
pub(crate) fn validate_edit_permissions(lead: &Profile, workers: &[Profile]) -> Result<(), String> {
    for profile in std::iter::once(lead).chain(workers.iter()) {
        if profile.is_api() && !profile.allow_edits {
            return Err(format!(
                "Agent \"{}\" is not allowed to generate candidate edits. Enable file edits for every parallel coding participant; API profiles must allow edits.",
                profile.name.trim()
            ));
        }
    }
    Ok(())
}

/// Validate coding inputs, participant edit permissions and approved files.
fn validate_coding_inputs(
    hub: &HubConfig,
    task: &str,
    lead: &Profile,
    workers: &[Profile],
    files: &[ApprovedFile],
) -> Result<()> {
    super::validate_inputs(hub, task, lead, workers)?;
    validate_edit_permissions(lead, workers).map_err(anyhow::Error::msg)?;
    if files.is_empty() {
        bail!("Parallel coding requires at least one approved file");
    }
    let mut seen: HashSet<String> = HashSet::with_capacity(files.len());
    for file in files {
        let normalized = api_patch::validate_path(&file.path)
            .map_err(|err| anyhow!("Invalid approved file path '{}': {err:#}", file.path))?;
        if normalized != file.path {
            bail!("Approved file path is not normalized: {}", file.path);
        }
        let key = if cfg!(windows) {
            file.path.to_lowercase()
        } else {
            file.path.clone()
        };
        if !seen.insert(key) {
            bail!("Duplicate approved file path: {}", file.path);
        }
        if file.sha256.len() != 64 || !file.sha256.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            bail!(
                "Approved file '{}' has an invalid SHA-256 digest",
                file.path
            );
        }
    }
    let paths: Vec<String> = files.iter().map(|file| file.path.clone()).collect();
    let current = api_patch::approve(&hub.workspace, &paths)
        .map_err(|err| anyhow!("Cannot validate approved files in candidate workspace: {err:#}"))?;
    for expected in files {
        let Some(actual) = current.iter().find(|file| file.path == expected.path) else {
            bail!(
                "Approved file '{}' is unavailable in the candidate workspace",
                expected.path
            );
        };
        if !actual.sha256.eq_ignore_ascii_case(&expected.sha256)
            || actual.content != expected.content
        {
            bail!(
                "Approved file '{}' does not match the candidate workspace content or digest",
                expected.path
            );
        }
    }
    Ok(())
}

/// Allocate the next unique turn number for a phase step.
fn take_turn(next: &mut usize) -> usize {
    let turn = *next;
    *next = next.saturating_add(1);
    turn
}

/// Cancel every remaining worker and wait for their futures to drop.
async fn abort_workers(set: &mut JoinSet<Result<WorkerDone>>) {
    set.abort_all();
    while set.join_next().await.is_some() {}
}

/// Whether a worker emitted running and still owes a persisted terminal event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorkerEventStatus {
    Running,
    Terminal,
}

/// Shared per-run worker event status keyed by stable profile id.
type WorkerStates = Arc<Mutex<HashMap<String, WorkerEventStatus>>>;

/// Worker identity needed to emit a terminal event for an aborted sibling.
struct WorkerEventMeta {
    worker: Profile,
    task: String,
    turn: usize,
}

/// Lock worker event state, recovering a poisoned mutex safely.
fn lock_worker_states(states: &WorkerStates) -> MutexGuard<'_, HashMap<String, WorkerEventStatus>> {
    states
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Emit a worker running event and record that a terminal event is still due.
fn emit_worker_running(
    sink: &EventSink,
    states: &WorkerStates,
    worker: &Profile,
    task: &str,
    turn: usize,
) {
    let mut guard = lock_worker_states(states);
    emit_parallel(sink, PHASE_WORKER, STATE_RUNNING, worker, task, turn);
    guard.insert(worker.id.clone(), WorkerEventStatus::Running);
}

/// Emit a worker terminal event and mark it closed before releasing the lock.
fn emit_worker_terminal(
    sink: &EventSink,
    states: &WorkerStates,
    state: &str,
    worker: &Profile,
    task: &str,
    turn: usize,
) {
    let mut guard = lock_worker_states(states);
    emit_parallel(sink, PHASE_WORKER, state, worker, task, turn);
    guard.insert(worker.id.clone(), WorkerEventStatus::Terminal);
}

/// Close any still-running worker events after sibling tasks were aborted.
///
/// Tasks that never emitted running stay queued-only, and tasks that already
/// emitted a terminal event keep their original outcome.
fn fail_running_workers(sink: &EventSink, states: &WorkerStates, metas: &[WorkerEventMeta]) {
    let mut guard = lock_worker_states(states);
    for meta in metas {
        if guard.get(&meta.worker.id) != Some(&WorkerEventStatus::Running) {
            continue;
        }
        emit_parallel(
            sink,
            PHASE_WORKER,
            STATE_FAILED,
            &meta.worker,
            &meta.task,
            meta.turn,
        );
        guard.insert(meta.worker.id.clone(), WorkerEventStatus::Terminal);
    }
}

/// Abort remaining workers and close their persisted running events as failed.
async fn abort_workers_with_failure(
    set: &mut JoinSet<Result<WorkerDone>>,
    sink: &EventSink,
    states: &WorkerStates,
    metas: &[WorkerEventMeta],
) {
    abort_workers(set).await;
    fail_running_workers(sink, states, metas);
}

#[cfg(test)]
mod tests;
