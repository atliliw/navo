//! Parallel ordinary chat orchestration (P1-05).
//!
//! A lead profile plans one subtask per worker from the supplied task text,
//! workers run concurrently in isolated read-only environments, and the lead
//! synthesizes every worker result into one answer. No inter-worker chat is
//! allowed. History is reconstructed solely from emitted events; the session
//! record stores no parallel roster.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Result};
use tokio::task::JoinSet;

use crate::config::HubConfig;
use crate::orchestrator::{CollaborationEvent, EventSink};
use crate::registry::Profile;

pub(crate) mod coding;
mod planner;
pub(crate) use planner::{validate_assignments, Assignment};
mod prompts;
mod runner;
#[cfg(test)]
mod tests;
mod trees;

const MIN_WORKERS: usize = 2;
const MAX_WORKERS: usize = 8;

const PHASE_PLAN: &str = "plan";
const PHASE_WORKER: &str = "worker";
const PHASE_SYNTHESIS: &str = "synthesis";

const STATE_QUEUED: &str = "queued";
const STATE_RUNNING: &str = "running";
const STATE_COMPLETED: &str = "completed";
const STATE_FAILED: &str = "failed";

/// Result returned by one spawned worker task.
struct WorkerDone {
    /// Stable profile id used to associate the result regardless of join order.
    id: String,
    /// Final worker output text.
    output: String,
}

/// Run one parallel ordinary chat turn: lead plan, concurrent workers, lead
/// synthesis. Emits `Parallel`, `TurnStarted`, `TurnFinished` and a final
/// `Finished` event through `sink`. Returns `Err` on failure so the caller can
/// persist the failed state.
pub(crate) async fn run(
    hub: &HubConfig,
    prompt: &str,
    lead: &Profile,
    workers: &[Profile],
    sink: EventSink,
) -> Result<()> {
    // Spawned workers call the sink concurrently, and the sink may persist each
    // event through a shared per-session temp path. Serialize every sink call
    // for this run with a std::sync::Mutex, including the persistence that the
    // sink triggers, so events cannot interleave and corrupt the session file.
    // The guard is held only inside this synchronous closure (never across an
    // await), so worker concurrency and task scheduling are unaffected.
    let sink = serialize_sink(sink);
    validate_inputs(hub, prompt, lead, workers)?;
    let task = prompt.trim();

    // Capture the parent budget before spawning any worker task. Spawned
    // tasks lose tokio task-locals, so every call rescopes its own budget and
    // each worker rescopes the current meter callback.
    let parent_budget = crate::runtime::budget::current();
    let meter = crate::runtime::METER.try_with(|meter| meter.clone()).ok();

    let plan_turn = 1;
    let synthesis_turn = workers.len() + 2;

    // Phase 1: the lead plans one subtask for every configured worker.
    let plan = run_plan(
        hub,
        lead,
        workers,
        task,
        plan_turn,
        parent_budget.clone(),
        &sink,
    )
    .await?;

    // Queue every worker in deterministic request order before spawning so the
    // history shows the full pending roster even if calls finish out of order.
    for (index, (worker, assignment)) in workers.iter().zip(plan.iter()).enumerate() {
        let turn = index + 2;
        emit_parallel(
            &sink,
            PHASE_WORKER,
            STATE_QUEUED,
            worker,
            &assignment.task,
            turn,
        );
    }

    // Phase 2: run all workers concurrently. `JoinSet` aborts remaining tasks
    // on drop, so failures and cancellations do not leave workers running.
    let mut set: JoinSet<Result<WorkerDone>> = JoinSet::new();
    for (index, (worker, assignment)) in workers.iter().zip(plan.iter()).enumerate() {
        let turn = index + 2;
        let subtask = assignment.task.clone();
        let worker_prompt = prompts::worker_prompt(worker, task, &subtask);
        let hub = hub.clone();
        let worker = worker.clone();
        let sink = sink.clone();
        let budget = parent_budget.clone();
        let meter = meter.clone();

        set.spawn(async move {
            let scope_id = worker.id.clone();
            let call = async move {
                let id = worker.id.clone();
                emit_parallel(&sink, PHASE_WORKER, STATE_RUNNING, &worker, &subtask, turn);
                emit_turn_started(&sink, turn, &id);
                match runner::call_agent(&hub, &worker, worker_prompt).await {
                    Ok((output, duration)) => {
                        emit_turn_finished(&sink, turn, &id, &output, duration);
                        emit_parallel(
                            &sink,
                            PHASE_WORKER,
                            STATE_COMPLETED,
                            &worker,
                            &subtask,
                            turn,
                        );
                        Ok(WorkerDone { id, output })
                    }
                    Err(err) => {
                        emit_parallel(&sink, PHASE_WORKER, STATE_FAILED, &worker, &subtask, turn);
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
    let mut results: HashMap<String, String> = HashMap::with_capacity(workers.len());
    while let Some(joined) = set.join_next().await {
        match joined {
            Ok(Ok(done)) => {
                if results.insert(done.id.clone(), done.output).is_some() {
                    abort_workers(&mut set).await;
                    return Err(anyhow!(
                        "Parallel worker '{}' returned duplicate results",
                        done.id
                    ));
                }
            }
            Ok(Err(err)) => {
                abort_workers(&mut set).await;
                return Err(err);
            }
            Err(err) if err.is_cancelled() => {
                abort_workers(&mut set).await;
                return Err(anyhow!("Parallel worker task was cancelled"));
            }
            Err(err) => {
                abort_workers(&mut set).await;
                return Err(anyhow!("Parallel worker task failed: {err}"));
            }
        }
    }

    // Collect worker outputs in request order for a stable synthesis prompt.
    let mut ordered = Vec::with_capacity(workers.len());
    for (worker, assignment) in workers.iter().zip(plan.iter()) {
        let output = results.remove(&assignment.agent_id).ok_or_else(|| {
            anyhow!(
                "Missing result for parallel worker '{}'",
                assignment.agent_id
            )
        })?;
        ordered.push(prompts::WorkerResult {
            name: prompts::display_name(worker),
            id: worker.id.clone(),
            subtask: assignment.task.clone(),
            output,
        });
    }

    // Phase 3: the lead synthesizes the final answer from worker results.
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
    let synthesis_prompt = prompts::synthesis_prompt(lead, task, &ordered);
    let synthesis = crate::runtime::budget::parallel_scope(
        parent_budget,
        lead.id.clone(),
        PHASE_SYNTHESIS.to_string(),
        runner::call_agent(hub, lead, synthesis_prompt),
    )
    .await;
    match synthesis {
        Ok((output, duration)) => {
            emit_turn_finished(&sink, synthesis_turn, &lead.id, &output, duration);
            emit_parallel(
                &sink,
                PHASE_SYNTHESIS,
                STATE_COMPLETED,
                lead,
                task,
                synthesis_turn,
            );
            sink(CollaborationEvent::Finished { output });
            Ok(())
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
            Err(err.context(format!("Parallel synthesis failed for '{}'", lead.id)))
        }
    }
}

/// Wrap an event sink so only one event is delivered at a time per run.
///
/// The whole call into the supplied sink is protected, which covers any
/// persistence side effect the sink performs. Poisoning is recovered because
/// the sink closure holds no state that a panic could leave inconsistent.
fn serialize_sink(sink: EventSink) -> EventSink {
    let gate = Arc::new(Mutex::new(sink));
    Arc::new(move |event| {
        let sink = gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        (sink)(event);
    })
}

/// Cancel every remaining worker and wait for their futures to drop so no
/// event is emitted after the failed run returns.
async fn abort_workers(set: &mut JoinSet<Result<WorkerDone>>) {
    set.abort_all();
    while set.join_next().await.is_some() {}
}

/// Run the lead planning call and validate the structured JSON plan.
async fn run_plan(
    hub: &HubConfig,
    lead: &Profile,
    workers: &[Profile],
    task: &str,
    turn: usize,
    budget: Option<crate::runtime::budget::Budget>,
    sink: &EventSink,
) -> Result<Vec<planner::Assignment>> {
    emit_parallel(sink, PHASE_PLAN, STATE_QUEUED, lead, task, turn);
    emit_parallel(sink, PHASE_PLAN, STATE_RUNNING, lead, task, turn);
    emit_turn_started(sink, turn, &lead.id);
    let planner_prompt = prompts::planner_prompt(lead, workers, task);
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
            return Err(err.context(format!("Parallel planning failed for '{}'", lead.id)));
        }
    };
    emit_turn_finished(sink, turn, &lead.id, &output, duration);
    match planner::parse_plan(&output, workers) {
        Ok(plan) => {
            emit_parallel(sink, PHASE_PLAN, STATE_COMPLETED, lead, task, turn);
            Ok(plan)
        }
        Err(err) => {
            emit_parallel(sink, PHASE_PLAN, STATE_FAILED, lead, task, turn);
            Err(err.context(format!("Invalid plan from lead '{}'", lead.id)))
        }
    }
}

/// Reject invalid worker rosters before making any paid agent call.
fn validate_inputs(
    hub: &HubConfig,
    prompt: &str,
    lead: &Profile,
    workers: &[Profile],
) -> Result<()> {
    if prompt.trim().is_empty() {
        bail!("task must not be empty");
    }
    if !(MIN_WORKERS..=MAX_WORKERS).contains(&workers.len()) {
        bail!("Parallel chat requires between {MIN_WORKERS} and {MAX_WORKERS} worker profiles");
    }
    validate_profile(hub, lead, "Lead")?;
    let mut seen: HashSet<&str> = HashSet::new();
    seen.insert(lead.id.as_str());
    for worker in workers {
        validate_profile(hub, worker, "Worker")?;
        if worker.id == lead.id {
            bail!("Worker '{}' must be different from the lead", worker.id);
        }
        if !seen.insert(worker.id.as_str()) {
            bail!("Duplicate worker profile '{}'", worker.id);
        }
    }
    Ok(())
}

/// Validate one participant profile and its API registration.
fn validate_profile(hub: &HubConfig, profile: &Profile, role: &str) -> Result<()> {
    if profile.id.trim().is_empty() {
        bail!("{role} profile is missing an id");
    }
    if !profile.enabled {
        bail!("{role} profile '{}' is disabled", profile.id);
    }
    match profile.engine.as_str() {
        "claude" | "codex" => Ok(()),
        "api" => {
            let registered = hub
                .api_profiles
                .get(&profile.id)
                .ok_or_else(|| anyhow!("{role} API agent '{}' is unavailable", profile.id))?;
            if !registered.enabled {
                bail!("{role} API agent '{}' is disabled", profile.id);
            }
            if registered.connection_id.trim().is_empty() {
                bail!("{role} API agent '{}' has no connection", profile.id);
            }
            if registered.model.trim().is_empty() {
                bail!("{role} API agent '{}' requires a model", profile.id);
            }
            Ok(())
        }
        other => bail!(
            "{role} profile '{}' uses unsupported engine '{other}'",
            profile.id
        ),
    }
}

/// Emit one `Parallel` event with bounded task text and epoch milliseconds.
fn emit_parallel(
    sink: &EventSink,
    phase: &str,
    state: &str,
    profile: &Profile,
    task: &str,
    turn: usize,
) {
    sink(CollaborationEvent::Parallel {
        phase: phase.to_string(),
        state: state.to_string(),
        agent: profile.id.clone(),
        name: prompts::display_name(profile),
        task: prompts::bound(task, prompts::MAX_EVENT_TASK_CHARS),
        at_ms: now_ms(),
        turn,
    });
}

/// Emit the standard turn-start event for one actual model call.
fn emit_turn_started(sink: &EventSink, turn: usize, agent: &str) {
    sink(CollaborationEvent::TurnStarted {
        turn,
        agent: agent.to_string(),
        peer: String::new(),
        inbox: Vec::new(),
    });
}

/// Emit the standard turn-finished event carrying the actual call output.
fn emit_turn_finished(
    sink: &EventSink,
    turn: usize,
    agent: &str,
    output: &str,
    duration: Duration,
) {
    sink(CollaborationEvent::TurnFinished {
        turn,
        agent: agent.to_string(),
        raw_output: output.to_string(),
        final_text: Some(output.to_string()),
        wait: false,
        duration_ms: duration.as_millis() as u64,
    });
}

/// Current wall-clock time in milliseconds since the Unix epoch.
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}
