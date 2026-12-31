//! Parallel coding orchestration (P1-06 manual approvals, P1-07 project scope).
//!
//! In the original manual mode the lead plans independent subtasks from the
//! exact approved file contents. In explicit project scope the lead and each
//! worker independently choose safe tracked files from a filtered manifest,
//! then edit selected files and create new source/test files. In both modes
//! workers run concurrently and each applies its structured JSON patch to a
//! private `Tree`; the resulting file contents are merged three-way in memory
//! in deterministic worker/file order. Real conflicts are resolved by the lead
//! through another structured JSON patch that must integrate both sides, and
//! the final merged files are applied once to the candidate workspace. No
//! `Finished` event is emitted here; verified delivery owns completion.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::json;
use tokio::task::JoinSet;

use crate::config::HubConfig;
use crate::delivery::api_patch::{self, ApprovedFile};
use crate::delivery::targets::VerificationSpec;
use crate::orchestrator::EventSink;
use crate::registry::Profile;

use super::planner::{self, Assignment};
use super::runner;
use super::trees::{self, Tree};
use super::{
    emit_parallel, emit_turn_finished, emit_turn_started, PHASE_PLAN, PHASE_SYNTHESIS,
    PHASE_WORKER, STATE_COMPLETED, STATE_FAILED, STATE_QUEUED, STATE_RUNNING,
};

mod changes;
mod discover;
mod integration;
mod patch;
mod prompts;
pub(crate) mod repair;

/// Event phase for deterministic per-file merges.
const PHASE_MERGE: &str = "merge";
/// Event phase for lead conflict resolution calls.
const PHASE_CONFLICT: &str = "conflict";
/// Event phase for autonomous project exploration progress events.
const PHASE_EXPLORE: &str = "explore";

/// Counts parsed from safe exploration progress messages.
///
/// Only action counts are retained; raw queries, paths beyond the exact
/// progress message and all observed file content stay out of events.
#[derive(Debug, Default)]
struct ExploreProgress {
    searches: AtomicUsize,
    hits: AtomicUsize,
    opened: AtomicUsize,
}

impl ExploreProgress {
    /// Record one exact progress message emitted by the exploration loop.
    fn record(&self, message: &str) {
        if let Some(rest) = message.strip_prefix("search ") {
            self.searches.fetch_add(1, Ordering::Relaxed);
            if let Ok(hits) = rest.trim().parse::<usize>() {
                self.hits.fetch_add(hits, Ordering::Relaxed);
            }
        } else if message.starts_with("open ") {
            self.opened.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Return `(searches, hits, opened)` counts collected so far.
    fn summary(&self) -> (usize, usize, usize) {
        (
            self.searches.load(Ordering::Relaxed),
            self.hits.load(Ordering::Relaxed),
            self.opened.load(Ordering::Relaxed),
        )
    }
}

/// Run one iterative project exploration selection and emit safe progress.
///
/// Each progress message is forwarded as an `explore`/`completed` parallel
/// event on the same selection turn. Optional `budget_scope` wraps the whole
/// selection in a parallel budget scope (used for the lead selection call);
/// workers reuse the worker task's existing scope.
async fn select_project_files(
    index: &discover::Index,
    hub: &HubConfig,
    profile: &Profile,
    goal: &str,
    turn: usize,
    budget_scope: Option<crate::runtime::budget::Budget>,
    sink: &EventSink,
) -> Result<(Vec<ApprovedFile>, String, (usize, usize, usize))> {
    let progress = ExploreProgress::default();
    let selection = if let Some(budget) = budget_scope {
        crate::runtime::budget::parallel_scope(
            Some(budget),
            profile.id.clone(),
            PHASE_PLAN.to_string(),
            index.select(hub, profile, goal, |message| {
                progress.record(message);
                emit_parallel(sink, PHASE_EXPLORE, STATE_COMPLETED, profile, message, turn);
            }),
        )
        .await?
    } else {
        index
            .select(hub, profile, goal, |message| {
                progress.record(message);
                emit_parallel(sink, PHASE_EXPLORE, STATE_COMPLETED, profile, message, turn);
            })
            .await?
    };
    let counts = progress.summary();
    Ok((selection.files, selection.context, counts))
}

/// Result returned by one spawned worker task.
struct WorkerDone {
    /// Stable profile id used to associate the result regardless of join order.
    id: String,
    /// Logical private worktree label included in prompts and events.
    label: String,
    /// Manual mode: content of every approved file. Project mode: only changed
    /// existing paths and newly created paths mapped to their final content.
    contents: HashMap<String, String>,
    /// Deterministic sorted list of changed or created file paths.
    changed: Vec<String>,
    /// Project mode selected files with their original digests, preserved for
    /// union validation before merging worker outputs.
    selected: Vec<ApprovedFile>,
}

/// Merged project-scope result ready to apply to the candidate workspace.
struct ProjectMerge {
    /// Original approved bases for changed existing files and empty bases for
    /// newly created files (empty digest and empty content).
    bases: Vec<ApprovedFile>,
    /// Final merged content aligned with `bases`.
    contents: Vec<String>,
    /// Deterministic paths changed or created by the team.
    final_changed: Vec<String>,
    /// Human-readable conflict resolution notes for synthesis.
    conflicts_resolved: Vec<String>,
    /// Participant ids that actually produced patches for each changed path.
    contributors: BTreeMap<String, Vec<String>>,
}

/// Files changed by a parallel coding run and the participant ids that
/// actually produced patches for each path.
#[derive(Debug, Default, Clone)]
pub(crate) struct ProjectAttribution {
    /// Every path changed or created by the merged team.
    pub paths: Vec<String>,
    /// Path to ordered, deduplicated contributor profile ids.
    pub contributors: BTreeMap<String, Vec<String>>,
    /// Next unused turn number after the initial implementation work.
    pub next_turn: usize,
}

/// Result of one parallel coding implementation run.
pub(crate) struct ImplementOutcome {
    /// Lead summary validated by the coding flow.
    pub summary: String,
    /// Merged paths and patch authorship for later automatic repair.
    pub attribution: ProjectAttribution,
}

/// Result of the review-planning phase.
pub(crate) struct PreparedPlan {
    /// Validated assignments in configured worker order.
    pub assignments: Vec<Assignment>,
    /// Optional verification suggestion returned with the same planner call.
    pub verification: Option<VerificationSpec>,
}

/// Record one participant as a patch contributor for `path`.
fn record_contributor(contributors: &mut BTreeMap<String, Vec<String>>, path: &str, id: &str) {
    let entry = contributors.entry(path.to_owned()).or_default();
    if !entry.iter().any(|existing| existing == id) {
        entry.push(id.to_owned());
    }
}

/// Run one lead file-selection call for project-scope planning.
async fn run_lead_selection(
    index: &discover::Index,
    hub: &HubConfig,
    task: &str,
    lead: &Profile,
    lead_select_turn: usize,
    parent_budget: Option<crate::runtime::budget::Budget>,
    sink: &EventSink,
) -> Result<(Vec<ApprovedFile>, String)> {
    emit_turn_started(sink, lead_select_turn, &lead.id);
    let started = Instant::now();
    let goal = prompts::selection_goal(task, None);
    let (selected, context, (searches, hits, opened)) = select_project_files(
        index,
        hub,
        lead,
        &goal,
        lead_select_turn,
        parent_budget,
        sink,
    )
    .await
    .map_err(|err| err.context(format!("Lead '{}' file selection failed", lead.id)))?;
    let duration = started.elapsed();
    let paths: Vec<String> = selected.iter().map(|file| file.path.clone()).collect();
    let trace = prompts::selection_trace_summary_with_counts(
        &format!("Lead {}", lead.id),
        &paths,
        searches,
        hits,
        opened,
    );
    emit_turn_finished(sink, lead_select_turn, &lead.id, &trace, duration);
    Ok((selected, context))
}

/// Run only the lead exploration and planning phase for plan review.
///
/// The caller provides a disposable snapshot of the project HEAD in
/// `hub.workspace`. No worker is invoked, no worker worktree is created and no
/// test baseline is acquired. Returns the validated assignments.
#[allow(dead_code)]
pub(crate) async fn prepare_plan(
    hub: &HubConfig,
    task: &str,
    lead: &Profile,
    workers: &[Profile],
    sink: EventSink,
) -> Result<Vec<Assignment>> {
    Ok(
        prepare_plan_with_verification(hub, task, lead, workers, sink, None)
            .await?
            .assignments,
    )
}

/// Run the review-planning phase, optionally requesting a verification plan.
///
/// When `verification_mode` is `Some("targeted")` or `Some("regression")` the
/// planner prompt asks for a top-level verification object alongside the
/// assignments and parses both from the same lead response.
pub(crate) async fn prepare_plan_with_verification(
    hub: &HubConfig,
    task: &str,
    lead: &Profile,
    workers: &[Profile],
    sink: EventSink,
    verification_mode: Option<&str>,
) -> Result<PreparedPlan> {
    let sink = super::serialize_sink(sink);
    if !hub.project_scope {
        bail!("review_plan requires project_scope parallel coding");
    }
    validate_coding_inputs(hub, task, lead, workers, &[])?;
    let task = task.trim();
    let index = discover::Index::build(&hub.workspace, task)
        .context("Cannot build the project file index")?;
    let parent_budget = crate::runtime::budget::current();
    let lead_select_turn = 1;
    let plan_turn = 2;
    let (selected_files, lead_context) = run_lead_selection(
        &index,
        hub,
        task,
        lead,
        lead_select_turn,
        parent_budget.clone(),
        &sink,
    )
    .await?;
    let planner_prompt = match verification_mode {
        Some(mode) => prompts::project_verification_planner_prompt(
            lead,
            workers,
            task,
            &selected_files,
            &lead_context,
            index.manifest(),
            mode,
        ),
        None => prompts::project_review_planner_prompt(
            lead,
            workers,
            task,
            &selected_files,
            &lead_context,
            index.manifest(),
        ),
    };
    let planned = run_plan_prompt(
        hub,
        lead,
        workers,
        task,
        planner_prompt,
        plan_turn,
        parent_budget,
        &sink,
        true,
        verification_mode,
    )
    .await?;
    Ok(PreparedPlan {
        assignments: planned.assignments,
        verification: planned.verification,
    })
}

/// Run one parallel coding turn against the candidate workspace in `hub`.
///
/// `files` are the digest-pinned approved files for every participant (CLI and
/// API). When `approved` is supplied the lead selections and planning call are
/// skipped and those validated assignments drive the workers instead. Returns
/// the lead's plain-text change summary together with merged path attribution
/// without emitting `Finished`; delivery handles verification and completion.
pub(crate) async fn implement(
    hub: &HubConfig,
    task: &str,
    lead: &Profile,
    workers: &[Profile],
    files: &[ApprovedFile],
    sink: EventSink,
    approved: Option<&[Assignment]>,
) -> Result<ImplementOutcome> {
    // Spawned workers emit through the same serialized sink as the lead.
    let sink = super::serialize_sink(sink);
    validate_coding_inputs(hub, task, lead, workers, files)?;
    let task = task.trim();
    let project_scope = hub.project_scope;
    let candidate = hub.workspace.clone();
    // Approved plans are only produced for project-scope parallel coding and
    // are validated against the current stored worker order before dispatch.
    let approved_plan = match approved {
        Some(plan) => {
            if !project_scope {
                bail!("Approved plan execution requires project_scope parallel coding");
            }
            Some(planner::validate_assignments(plan, workers).map_err(anyhow::Error::msg)?)
        }
        None => None,
    };
    // Build the filtered safe manifest once for the whole run.
    let project_index_base = if project_scope {
        Some(
            discover::Index::build(&hub.workspace, task)
                .context("Cannot build the project file index")?,
        )
    } else {
        None
    };

    // Capture budget and usage callbacks before spawning tasks that lose
    // task-local state. Every worker rescopes both inside its own task.
    let parent_budget = crate::runtime::budget::current();
    let meter = crate::runtime::METER.try_with(|meter| meter.clone()).ok();

    let labels: Vec<String> = workers
        .iter()
        .enumerate()
        .map(|(index, worker)| prompts::worktree_label(index, worker))
        .collect();

    // Project mode adds one selection call for the lead and one before each
    // worker edit, so every actual call gets its own unique turn. Approved
    // plans skip the lead calls, so worker turns start at one.
    let skip_lead = approved_plan.is_some();
    let lead_select_turn = 1;
    let plan_turn = if project_scope { 2 } else { 1 };
    let worker_select_turn = |index: usize| {
        if skip_lead {
            1 + index * 2
        } else {
            (plan_turn + 1) + index * 2
        }
    };
    let worker_edit_turn = |index: usize| {
        if project_scope {
            worker_select_turn(index) + 1
        } else if skip_lead {
            index + 1
        } else {
            index + 2
        }
    };
    let mut next_turn = if skip_lead {
        if project_scope {
            1 + workers.len() * 2
        } else {
            workers.len() + 1
        }
    } else if project_scope {
        (plan_turn + 1) + workers.len() * 2
    } else {
        workers.len() + 2
    };

    // Phase 1: approved plans reuse the stored assignments without any extra
    // lead call. Direct mode keeps the original lead selection and planning.
    let plan: Vec<Assignment> = if let Some(approved_plan) = approved_plan {
        approved_plan
    } else {
        let (selected_files, lead_context): (Vec<ApprovedFile>, String) =
            if let Some(index) = project_index_base.as_ref() {
                run_lead_selection(
                    index,
                    hub,
                    task,
                    lead,
                    lead_select_turn,
                    parent_budget.clone(),
                    &sink,
                )
                .await?
            } else {
                (files.to_vec(), String::new())
            };
        let planner_prompt = if project_scope {
            prompts::project_planner_prompt(
                lead,
                workers,
                task,
                &selected_files,
                &lead_context,
                project_index_base
                    .as_ref()
                    .map(discover::Index::manifest)
                    .unwrap_or(""),
            )
        } else {
            prompts::planner_prompt(lead, workers, task, files)
        };
        run_plan_prompt(
            hub,
            lead,
            workers,
            task,
            planner_prompt,
            plan_turn,
            parent_budget.clone(),
            &sink,
            false,
            None,
        )
        .await?
        .assignments
    };

    // Queue every worker in deterministic request order before spawning.
    for (index, (worker, assignment)) in workers.iter().zip(plan.iter()).enumerate() {
        let turn = worker_edit_turn(index);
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
            turn: worker_edit_turn(index),
        })
        .collect();
    let mut set: JoinSet<Result<WorkerDone>> = JoinSet::new();
    for (index, (worker, assignment)) in workers.iter().zip(plan.iter()).enumerate() {
        let edit_turn = worker_edit_turn(index);
        let select_turn = worker_select_turn(index);
        let label = labels[index].clone();
        let subtask = assignment.task.clone();
        let acceptance = assignment.acceptance.clone();
        let event_task = worker_meta[index].task.clone();
        let task_text = task.to_string();
        let project_index = project_index_base.clone();
        let hub = hub.clone();
        let candidate = candidate.clone();
        let worker = worker.clone();
        let sink = sink.clone();
        let states = states.clone();
        let budget = parent_budget.clone();
        let meter = meter.clone();
        let files = files.to_vec();
        // Spawned tasks lose task-local state; carry the recovery context so
        // worker exploration and edit calls can pause and resume in-session.
        let recovery = crate::app::current_recovery_scope();

        set.spawn(async move {
            let scope_id = worker.id.clone();
            let call = async move {
                let id = worker.id.clone();
                emit_worker_running(&sink, &states, &worker, &event_task, edit_turn);
                let outcome = if project_scope {
                    let project_index = project_index.expect("project index is built");
                    run_project_worker(
                        &hub,
                        &candidate,
                        &worker,
                        &project_index,
                        &task_text,
                        &subtask,
                        acceptance.as_deref(),
                        &label,
                        select_turn,
                        edit_turn,
                        &sink,
                    )
                    .await
                } else {
                    let worker_prompt = prompts::worker_prompt_with_acceptance(
                        &worker,
                        &task_text,
                        &subtask,
                        acceptance.as_deref(),
                        &label,
                        &files,
                    );
                    emit_turn_started(&sink, edit_turn, &id);
                    match run_worker(&hub, &candidate, &worker, worker_prompt, &files).await {
                        Ok((contents, changed, duration)) => {
                            let trace = prompts::worker_trace_summary(&id, &changed);
                            emit_turn_finished(&sink, edit_turn, &id, &trace, duration);
                            Ok(WorkerDone {
                                id: id.clone(),
                                label: label.clone(),
                                contents,
                                changed,
                                selected: Vec::new(),
                            })
                        }
                        Err(err) => Err(err),
                    }
                };
                match outcome {
                    Ok(done) => {
                        emit_worker_terminal(
                            &sink,
                            &states,
                            STATE_COMPLETED,
                            &worker,
                            &event_task,
                            edit_turn,
                        );
                        Ok(done)
                    }
                    Err(err) => {
                        emit_worker_terminal(
                            &sink,
                            &states,
                            STATE_FAILED,
                            &worker,
                            &event_task,
                            edit_turn,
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
                crate::app::with_recovery_scope(recovery, rescoped),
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

    // Phase 3: deterministic in-memory three-way merge. A conflict is resolved
    // immediately by the lead before later contributions merge against the
    // updated result. Manual mode merges one full-content map per approved
    // file; project scope merges sparse changed-only maps plus new files.
    let mut final_contents: Vec<String> = Vec::new();
    let mut project_merge: Option<ProjectMerge> = None;
    let mut conflicts_resolved: Vec<String> = Vec::new();
    let final_changed: Vec<String> = if project_scope {
        let merged = merge_project(
            hub,
            task,
            lead,
            workers,
            &plan,
            &labels,
            &ordered,
            &candidate,
            &mut next_turn,
            parent_budget.clone(),
            &sink,
        )
        .await?;
        let changed = merged.final_changed.clone();
        conflicts_resolved = merged.conflicts_resolved.clone();
        project_merge = Some(merged);
        changed
    } else {
        final_contents = files.iter().map(|file| file.content.clone()).collect();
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
                    trees::merge(file.content.as_str(), current.as_str(), theirs.as_str())
                        .with_context(|| {
                            format!("Cannot merge {} from worker '{}'", file.path, worker.id)
                        })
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
        final_changed
    };
    if final_changed.is_empty() {
        bail!("Parallel coding produced no file changes");
    }

    // Phase 4: the lead writes a plain-text summary of the integrated work.
    // Project scope instead uses this same call for the integration review of
    // the merged changed files and returns strict JSON with a summary and edits.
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
    // Project scope uses the synthesis call for the lead's final integration
    // review of the merged files before anything is written to the candidate.
    let synthesis_prompt = if let Some(merged) = project_merge.as_ref() {
        integration::review_prompt(
            lead,
            task,
            workers,
            &plan,
            &labels,
            &worker_changes,
            &conflicts_resolved,
            merged,
        )
    } else {
        prompts::synthesis_prompt(
            lead,
            task,
            workers,
            &plan,
            &labels,
            &worker_changes,
            &final_changed,
            &conflicts_resolved,
        )
    };
    let synthesis = crate::runtime::budget::parallel_scope(
        parent_budget,
        lead.id.clone(),
        PHASE_SYNTHESIS.to_string(),
        call_project_agent(hub, lead, synthesis_prompt, project_scope),
    )
    .await;
    let summary = match synthesis {
        Ok((output, duration)) => {
            let reviewed = if let Some(merged) = project_merge.as_mut() {
                integration::apply_review(merged, &output).map(|outcome| {
                    let trace = integration::trace_summary(&lead.id, &outcome);
                    let edited = outcome.edited_paths.clone();
                    (outcome.summary, trace, edited)
                })
            } else {
                prompts::validate_summary(&output)
                    .map(|summary| (summary.clone(), summary, Vec::new()))
            };
            match reviewed {
                Ok((summary, trace, edited_paths)) => {
                    if let Some(merged) = project_merge.as_mut() {
                        for path in &edited_paths {
                            // Integration review edits are real lead patches, so
                            // record lead authorship for later attribution.
                            record_contributor(&mut merged.contributors, path, &lead.id);
                        }
                    }
                    emit_turn_finished(&sink, synthesis_turn, &lead.id, &trace, duration);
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
                    let label = if project_merge.is_some() {
                        "Invalid integration review from lead"
                    } else {
                        "Invalid synthesis summary from lead"
                    };
                    return Err(err.context(format!("{label} '{}'", lead.id)));
                }
            }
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
            return Err(err.context(format!(
                "Parallel coding synthesis failed for '{}'",
                lead.id
            )));
        }
    };

    // Phase 5: apply every merged file once to the candidate workspace. Manual
    // mode uses the strict approved-file patch; project scope also creates new
    // files and validates every base digest before writing.
    if let Some(merged) = project_merge.as_ref() {
        changes::apply_final(candidate.as_path(), &merged.bases, &merged.contents)
            .context("Cannot apply merged parallel changes to the candidate workspace")?;
    } else {
        let answer = final_patch_answer(files, &final_contents)?;
        api_patch::apply(candidate.as_path(), files, &answer)
            .context("Cannot apply merged parallel changes to the candidate workspace")?;
    }
    let attribution = if let Some(merged) = project_merge.as_ref() {
        ProjectAttribution {
            paths: merged.final_changed.clone(),
            contributors: merged.contributors.clone(),
            next_turn,
        }
    } else {
        // Manual approved-file runs keep contributor records from the worker
        // patches that actually changed each final path.
        let mut contributors: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for path in &final_changed {
            for (index, worker) in workers.iter().enumerate() {
                if ordered[index].changed.iter().any(|changed| changed == path) {
                    record_contributor(&mut contributors, path, &worker.id);
                }
            }
        }
        ProjectAttribution {
            paths: final_changed.clone(),
            contributors,
            next_turn,
        }
    };
    Ok(ImplementOutcome {
        summary,
        attribution,
    })
}

/// Invoke one agent, enabling the extended Anthropic output ceiling only when
/// `extended` is set (project-scope coding generation). Manual mode and
/// exploration keep the default output allowance.
async fn call_project_agent(
    hub: &HubConfig,
    profile: &Profile,
    prompt: String,
    extended: bool,
) -> Result<(String, Duration)> {
    let call = runner::call_agent(hub, profile, prompt);
    if extended {
        crate::providers::with_extended_anthropic_output(call).await
    } else {
        call.await
    }
}

/// Planner parser messages for missing assignments or a malformed JSON object.
const PLAN_EMPTY_RESPONSE_ERROR: &str = "Lead planner returned an empty response";
const PLAN_INVALID_JSON_OBJECT_ERROR: &str = "Lead planner did not return a valid JSON object";
const PLAN_MISSING_ASSIGNMENTS_ERROR: &str =
    "Lead planner JSON must contain an 'assignments' array";
const PLAN_MISSING_VERIFICATION_ERROR: &str =
    "Lead planner JSON must contain a 'verification' object";
const PLAN_INVALID_VERIFICATION_ERROR: &str = "Lead planner 'verification' object is invalid";

/// Parsed planner response; verification is present only in verification mode.
struct PlannedPlan {
    assignments: Vec<Assignment>,
    verification: Option<VerificationSpec>,
}

/// Whether a planner parse failure may be retried once in project scope.
///
/// Only a missing `assignments` array, a missing or malformed verification
/// object or a malformed/absent JSON object is retryable. Worker-id and other
/// semantic validation failures are not.
fn is_retryable_plan_parse_failure(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        let message = cause.to_string();
        message.starts_with(PLAN_EMPTY_RESPONSE_ERROR)
            || message.starts_with(PLAN_INVALID_JSON_OBJECT_ERROR)
            || message.starts_with(PLAN_MISSING_ASSIGNMENTS_ERROR)
            || message.starts_with(PLAN_MISSING_VERIFICATION_ERROR)
            || message.starts_with(PLAN_INVALID_VERIFICATION_ERROR)
    })
}

/// Failure from one planning turn, separating provider/budget errors from
/// rejected plan responses so only the latter close the turn as rejected.
enum PlanPromptFailure {
    Call(anyhow::Error),
    InvalidPlan(anyhow::Error),
}

/// Run one lead planning call with an already-built prompt.
///
/// In project scope only, a retryable parse failure is retried once inside the
/// same budget scope with the original prompt plus fixed feedback. The single
/// trace turn duration covers every attempt.
#[allow(clippy::too_many_arguments)]
async fn run_plan_prompt(
    hub: &HubConfig,
    lead: &Profile,
    workers: &[Profile],
    task: &str,
    planner_prompt: String,
    turn: usize,
    budget: Option<crate::runtime::budget::Budget>,
    sink: &EventSink,
    review: bool,
    verification_mode: Option<&str>,
) -> Result<PlannedPlan> {
    emit_parallel(sink, PHASE_PLAN, STATE_QUEUED, lead, task, turn);
    emit_parallel(sink, PHASE_PLAN, STATE_RUNNING, lead, task, turn);
    emit_turn_started(sink, turn, &lead.id);
    let started = Instant::now();
    let result = crate::runtime::budget::parallel_scope(
        budget,
        lead.id.clone(),
        PHASE_PLAN.to_string(),
        async {
            let mut attempt_prompt = planner_prompt.clone();
            let mut retried = false;
            loop {
                let (output, _) =
                    call_project_agent(hub, lead, attempt_prompt.clone(), hub.project_scope)
                        .await
                        .map_err(PlanPromptFailure::Call)?;
                let parsed = match verification_mode {
                    Some(mode) => planner::parse_plan_with_verification(&output, workers, mode)
                        .map(|(assignments, verification)| PlannedPlan {
                            assignments,
                            verification: Some(verification),
                        }),
                    None => planner::parse_plan(&output, workers).map(|assignments| PlannedPlan {
                        assignments,
                        verification: None,
                    }),
                };
                match parsed {
                    Ok(plan) => return Ok(plan),
                    Err(err) => {
                        let retryable =
                            hub.project_scope && !retried && is_retryable_plan_parse_failure(&err);
                        if !retryable {
                            return Err(PlanPromptFailure::InvalidPlan(err));
                        }
                        // The retry is a second paid call in the same plan
                        // budget scope; refuse it when the budget cannot cover
                        // another call.
                        crate::runtime::budget::can_start_call()
                            .map_err(PlanPromptFailure::Call)?;
                        retried = true;
                        attempt_prompt = match verification_mode {
                            Some(mode) => prompts::project_verification_planner_retry_prompt(
                                &planner_prompt,
                                mode,
                            ),
                            None if review => {
                                prompts::project_review_planner_retry_prompt(&planner_prompt)
                            }
                            None => prompts::project_planner_retry_prompt(&planner_prompt),
                        };
                    }
                }
            }
        },
    )
    .await;
    let duration = started.elapsed();
    match result {
        Ok(plan) => {
            emit_turn_finished(
                sink,
                turn,
                &lead.id,
                &prompts::plan_trace_summary(plan.assignments.len()),
                duration,
            );
            emit_parallel(sink, PHASE_PLAN, STATE_COMPLETED, lead, task, turn);
            Ok(plan)
        }
        Err(PlanPromptFailure::Call(err)) => {
            emit_parallel(sink, PHASE_PLAN, STATE_FAILED, lead, task, turn);
            Err(err.context(format!("Parallel coding planning failed for '{}'", lead.id)))
        }
        Err(PlanPromptFailure::InvalidPlan(err)) => {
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

/// Invoke one project-scope worker: independently select files, create its
/// private worktree, apply edits/creations, and report only changed/new paths.
#[allow(clippy::too_many_arguments)]
async fn run_project_worker(
    hub: &HubConfig,
    candidate: &Path,
    worker: &Profile,
    index: &discover::Index,
    task: &str,
    subtask: &str,
    acceptance: Option<&str>,
    label: &str,
    select_turn: usize,
    edit_turn: usize,
    sink: &EventSink,
) -> Result<WorkerDone> {
    let id = worker.id.clone();
    emit_turn_started(sink, select_turn, &id);
    let select_started = Instant::now();
    let goal = prompts::selection_goal_with_acceptance(task, Some(subtask), acceptance);
    let (selected, context, (searches, hits, opened)) =
        select_project_files(index, hub, worker, &goal, select_turn, None, sink)
            .await
            .map_err(|err| err.context(format!("Worker '{}' file selection failed", worker.id)))?;
    let select_duration = select_started.elapsed();
    let selected_paths: Vec<String> = selected.iter().map(|file| file.path.clone()).collect();
    let select_trace = prompts::selection_trace_summary_with_counts(
        &format!("Worker {id}"),
        &selected_paths,
        searches,
        hits,
        opened,
    );
    emit_turn_finished(sink, select_turn, &id, &select_trace, select_duration);

    let tree = Tree::create(candidate, &selected)
        .with_context(|| format!("Cannot create worktree for worker '{}'", worker.id))?;
    let prompt = prompts::project_worker_prompt_with_acceptance(
        worker, task, subtask, acceptance, label, &selected, &context,
    );
    emit_turn_started(sink, edit_turn, &id);
    // Both the initial call and an eligible retry belong to the same edit turn,
    // so the turn is started once and its elapsed time covers every attempt.
    let edit_started = Instant::now();
    let mut attempt_prompt = prompt.clone();
    let mut retried = false;
    let contents = loop {
        // Project-scope coding generation, including worker edit patches, lead
        // planning, integration review and conflict resolution, may need the
        // extended Anthropic output ceiling. Exploration keeps the default.
        let (output, _) = crate::providers::with_extended_anthropic_output(runner::call_agent(
            hub,
            worker,
            attempt_prompt.clone(),
        ))
        .await?;
        match changes::apply_worker(tree.root(), candidate, &selected, &output) {
            Ok(contents) if !contents.is_empty() => break contents,
            Ok(_) => bail!(
                "Worker '{}' response did not change or create any files",
                worker.id
            ),
            Err(err) => {
                let kind = if retried {
                    None
                } else {
                    classify_retryable_edit_failure(&err)
                };
                let Some(kind) = kind else {
                    return Err(
                        err.context(format!("Worker '{}' returned invalid changes", worker.id))
                    );
                };
                // The retry is a second paid call inside the same worker budget
                // scope; refuse it when the budget cannot cover another call.
                crate::runtime::budget::can_start_call()?;
                retried = true;
                attempt_prompt = match kind {
                    RetryableEditFailure::EditContext => {
                        prompts::project_worker_retry_prompt(&prompt)
                    }
                    RetryableEditFailure::MalformedPatch => {
                        prompts::project_worker_malformed_patch_retry_prompt(&prompt)
                    }
                };
            }
        }
    };
    let edit_duration = edit_started.elapsed();
    let mut changed: Vec<String> = contents.keys().cloned().collect();
    changed.sort();
    let trace = prompts::project_worker_trace_summary(&id, &selected_paths, &changed);
    emit_turn_finished(sink, edit_turn, &id, &trace, edit_duration);
    Ok(WorkerDone {
        id,
        label: label.to_string(),
        contents,
        changed,
        selected,
    })
}

/// Exact prefix emitted by `changes::parse_worker_answer` when the response is
/// not one valid JSON patch object (for example a missing `summary` field).
const MALFORMED_PATCH_ERROR_PREFIX: &str =
    "Worker patch must be one JSON object with summary, edits and creates";

/// Kind of pre-write worker response failure that may be retried once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RetryableEditFailure {
    /// A `before` anchor was not found or not unique in the selected file.
    EditContext,
    /// The response was not one valid JSON patch object.
    MalformedPatch,
}

/// Classify a worker change error that may be retried once before any write.
///
/// Both retryable kinds are rejected during pre-write validation. Errors raised
/// while applying already-validated writes, or path safety errors, are never
/// retried.
fn classify_retryable_edit_failure(err: &anyhow::Error) -> Option<RetryableEditFailure> {
    let mut kind = None;
    for cause in err.chain() {
        let message = cause.to_string();
        // Edit errors raised while applying already-validated writes are not
        // pre-write failures and must not be retried.
        if message.starts_with("Worker edits could not be applied")
            || message.contains("cleanup failed")
        {
            return None;
        }
        if message.starts_with("Edit context was not found in ")
            || message.starts_with("Edit context is not unique in ")
        {
            kind = Some(RetryableEditFailure::EditContext);
        } else if message.starts_with(MALFORMED_PATCH_ERROR_PREFIX) {
            kind = Some(RetryableEditFailure::MalformedPatch);
        }
    }
    kind
}

/// Merge sparse project-scope worker maps. Missing paths are unchanged; new
/// files use empty baselines and conflicting additions are resolved by lead.
#[allow(clippy::too_many_arguments)]
async fn merge_project(
    hub: &HubConfig,
    task: &str,
    lead: &Profile,
    workers: &[Profile],
    plan: &[Assignment],
    labels: &[String],
    ordered: &[WorkerDone],
    candidate: &Path,
    next_turn: &mut usize,
    budget: Option<crate::runtime::budget::Budget>,
    sink: &EventSink,
) -> Result<ProjectMerge> {
    let union = project_union_bases(ordered, candidate)?;
    let mut bases: Vec<ApprovedFile> = Vec::new();
    let mut contents: Vec<String> = Vec::new();
    let mut final_changed: Vec<String> = Vec::new();
    let mut conflicts_resolved: Vec<String> = Vec::new();
    let mut contributors: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for (path, base) in union {
        let is_new = base.sha256.is_empty();
        let mut current: Option<String> = if is_new {
            None
        } else {
            Some(base.content.clone())
        };
        let mut contributed = false;
        for (worker_index, worker) in workers.iter().enumerate() {
            let done = &ordered[worker_index];
            let Some(theirs) = done.contents.get(&path) else {
                continue;
            };
            if !is_new && theirs == &base.content {
                continue;
            }
            let event_task = prompts::merge_task(&path, worker, &done.label);
            let turn = take_turn(next_turn);
            emit_parallel(sink, PHASE_MERGE, STATE_QUEUED, lead, &event_task, turn);
            emit_parallel(sink, PHASE_MERGE, STATE_RUNNING, lead, &event_task, turn);
            let outcome = if is_new {
                match current.as_deref() {
                    None => Ok(Some(theirs.clone())),
                    Some(existing) if existing == theirs => Ok(Some(existing.to_string())),
                    // Two workers created the same new path differently; the
                    // lead must integrate both additions.
                    Some(_) => Ok(None),
                }
            } else {
                let existing = current.as_deref().unwrap_or(base.content.as_str());
                if theirs.as_str() == existing {
                    Ok(Some(existing.to_string()))
                } else if existing == base.content.as_str() {
                    Ok(Some(theirs.clone()))
                } else {
                    trees::merge(base.content.as_str(), existing, theirs.as_str())
                        .with_context(|| format!("Cannot merge {path} from worker '{}'", worker.id))
                }
            };
            match outcome {
                Ok(Some(content)) => {
                    current = Some(content);
                    contributed = true;
                    record_contributor(&mut contributors, &path, &worker.id);
                    emit_parallel(sink, PHASE_MERGE, STATE_COMPLETED, lead, &event_task, turn);
                }
                Ok(None) => {
                    let existing = current.clone().unwrap_or_default();
                    let conflict_turn = take_turn(next_turn);
                    let resolved = match resolve_conflict(
                        hub,
                        task,
                        lead,
                        workers,
                        plan,
                        labels,
                        &base,
                        &existing,
                        theirs,
                        worker,
                        &done.label,
                        conflict_turn,
                        budget.clone(),
                        sink,
                    )
                    .await
                    {
                        Ok(resolved) => resolved,
                        Err(err) => {
                            emit_parallel(sink, PHASE_MERGE, STATE_FAILED, lead, &event_task, turn);
                            return Err(err);
                        }
                    };
                    current = Some(resolved);
                    contributed = true;
                    record_contributor(&mut contributors, &path, &worker.id);
                    record_contributor(&mut contributors, &path, &lead.id);
                    conflicts_resolved.push(format!(
                        "Resolved conflict in {} from worker {} ({})",
                        path, worker.id, done.label
                    ));
                    emit_parallel(sink, PHASE_MERGE, STATE_COMPLETED, lead, &event_task, turn);
                }
                Err(err) => {
                    emit_parallel(sink, PHASE_MERGE, STATE_FAILED, lead, &event_task, turn);
                    return Err(err);
                }
            }
        }
        if !contributed {
            continue;
        }
        let final_content = current.unwrap_or_default();
        if !is_new && final_content == base.content {
            continue;
        }
        final_changed.push(path);
        bases.push(base);
        contents.push(final_content);
    }
    Ok(ProjectMerge {
        bases,
        contents,
        final_changed,
        conflicts_resolved,
        contributors,
    })
}

/// Validate sparse worker outputs and build union bases for every changed or
/// created path, checking preserved original digests across workers.
fn project_union_bases(
    ordered: &[WorkerDone],
    candidate: &Path,
) -> Result<BTreeMap<String, ApprovedFile>> {
    // Every selected path must carry a valid original digest, and workers that
    // selected the same path must agree on the original digest and content.
    let mut selected: HashMap<String, ApprovedFile> = HashMap::new();
    for done in ordered {
        for file in &done.selected {
            let normalized = api_patch::validate_path(&file.path).map_err(|err| {
                anyhow!(
                    "Worker '{}' selected invalid path '{}': {err:#}",
                    done.id,
                    file.path
                )
            })?;
            if normalized != file.path {
                bail!(
                    "Worker '{}' selected unnormalized path: {}",
                    done.id,
                    file.path
                );
            }
            if !is_sha256(&file.sha256) {
                bail!(
                    "Worker '{}' selected '{}' without a valid original digest",
                    done.id,
                    file.path
                );
            }
            if let Some(existing) = selected.get(&file.path) {
                if !existing.sha256.eq_ignore_ascii_case(&file.sha256)
                    || existing.content != file.content
                {
                    bail!(
                        "Workers selected conflicting original digests for {}",
                        file.path
                    );
                }
            } else {
                selected.insert(file.path.clone(), file.clone());
            }
        }
    }

    let mut bases: BTreeMap<String, ApprovedFile> = BTreeMap::new();
    for done in ordered {
        // Index this worker's selected files once so large working sets avoid
        // repeated linear searches for each changed path.
        let own_selected: HashMap<&str, &ApprovedFile> = done
            .selected
            .iter()
            .map(|file| (file.path.as_str(), file))
            .collect();
        for path in done.contents.keys() {
            let normalized = api_patch::validate_path(path).map_err(|err| {
                anyhow!(
                    "Worker '{}' changed invalid path '{}': {err:#}",
                    done.id,
                    path
                )
            })?;
            if normalized != *path {
                bail!("Worker '{}' changed unnormalized path: {}", done.id, path);
            }
            if let Some(base) = selected.get(path) {
                let own = *own_selected.get(path.as_str()).ok_or_else(|| {
                    anyhow!(
                        "Worker '{}' attempted to create existing file {}",
                        done.id,
                        path
                    )
                })?;
                if !own.sha256.eq_ignore_ascii_case(&base.sha256) || own.content != base.content {
                    bail!(
                        "Worker '{}' changed {} from a different original digest",
                        done.id,
                        path
                    );
                }
                bases.entry(path.clone()).or_insert_with(|| base.clone());
            } else {
                if bases.contains_key(path) {
                    continue;
                }
                let target = candidate.join(path);
                match std::fs::symlink_metadata(&target) {
                    Ok(_) => bail!(
                        "New file {} already exists in the candidate workspace",
                        path
                    ),
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => {
                        return Err(anyhow!("Cannot inspect candidate path {}: {err}", path))
                    }
                }
                bases.insert(
                    path.clone(),
                    ApprovedFile {
                        path: path.clone(),
                        sha256: String::new(),
                        content: String::new(),
                    },
                );
            }
        }
    }
    Ok(bases)
}

/// Whether a value is a 64-character hexadecimal SHA-256 digest.
fn is_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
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
        call_project_agent(hub, lead, conflict_prompt, hub.project_scope),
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
    if hub.project_scope {
        // Project scope discovers the filtered safe manifest itself, so no
        // pre-approved api_files are required or validated here.
        return Ok(());
    }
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
