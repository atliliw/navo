//! Per-agent usage metrics aggregation and the `GET /api/agent-metrics` API.
//!
//! Events record runtime identifiers while the call ledger records stable
//! profile ids, so this module resolves event agents through the session
//! assignment before aggregating.

use std::collections::{BTreeMap, HashMap, HashSet};

use axum::extract::{Query, State};
use axum::Json;
use serde::Serialize;

use crate::orchestrator::CollaborationEvent;
use crate::registry::Profile;

use super::{lead_agent_label, now_ms, DesktopState, SessionRecord, SessionStatus};

/// Per-agent usage summary returned by `GET /api/agent-metrics`.
///
/// Task outcome fields are task-level only: a task is counted for every agent
/// that participated, so `task_success_rate` answers "how often were tasks
/// this agent worked on completed?", not whether the agent itself succeeded.
#[derive(Debug, Clone, Serialize)]
pub struct AgentMetricsResponse {
    pub since_ms: u64,
    pub generated_at_ms: u64,
    pub agents: Vec<AgentMetrics>,
    pub tasks: AgentTaskSummary,
    pub coverage: AgentMetricsCoverage,
}

/// Unique task outcomes across all agents in the requested time range.
#[derive(Debug, Clone, Default, Serialize)]
pub struct AgentTaskSummary {
    pub total: usize,
    pub completed: u64,
    pub failed: u64,
    pub cancelled: u64,
    pub running: u64,
    pub queued: u64,
    pub finished: u64,
    pub task_success_rate: Option<f64>,
}

/// Coverage counters make missing and legacy usage explicit in the UI.
#[derive(Debug, Clone, Default, Serialize)]
pub struct AgentMetricsCoverage {
    pub sessions_total: usize,
    pub sessions_included: usize,
    pub legacy_sessions: usize,
    pub calls: u64,
    pub missing_calls: u64,
}

/// Aggregated usage and task outcomes for one agent profile.
#[derive(Debug, Clone, Default, Serialize)]
pub struct AgentMetrics {
    pub id: String,
    pub name: String,
    pub engine: String,
    pub sessions: usize,
    /// Finished turns for this agent, including their measured duration.
    pub turns: u64,
    pub unfinished_turns: u64,
    pub turn_ms: u64,
    pub avg_turn_ms: Option<u64>,
    /// Own calls only; inherited handoff calls are excluded.
    pub calls: u64,
    pub call_ms: u64,
    pub avg_call_ms: Option<u64>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub missing_calls: u64,
    pub completed_tasks: u64,
    pub failed_tasks: u64,
    pub cancelled_tasks: u64,
    pub finished_tasks: u64,
    pub task_success_rate: Option<f64>,
    pub legacy_sessions: usize,
    pub session_metrics: Vec<AgentSessionMetrics>,
}

/// Compact per-agent metrics for one session. Full events and call ledgers
/// never leave the server through this endpoint.
#[derive(Debug, Clone, Serialize)]
pub struct AgentSessionMetrics {
    pub id: String,
    pub task: String,
    pub status: SessionStatus,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    pub turns: u64,
    pub unfinished_turns: u64,
    pub avg_turn_ms: Option<u64>,
    pub calls: u64,
    pub avg_call_ms: Option<u64>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub missing_calls: u64,
    pub legacy: bool,
}

#[derive(Default)]
struct AgentSessionAccum {
    turns: u64,
    unfinished_turns: u64,
    turn_ms: u64,
    calls: u64,
    call_ms: u64,
    input_tokens: u64,
    output_tokens: u64,
    missing_calls: u64,
}

#[derive(Default)]
struct AgentAccum {
    sessions: usize,
    turns: u64,
    unfinished_turns: u64,
    turn_ms: u64,
    calls: u64,
    call_ms: u64,
    input_tokens: u64,
    output_tokens: u64,
    missing_calls: u64,
    completed_tasks: u64,
    failed_tasks: u64,
    cancelled_tasks: u64,
    finished_tasks: u64,
    legacy_sessions: usize,
    session_metrics: Vec<AgentSessionMetrics>,
}

#[derive(Default)]
struct AgentMetricsSummary {
    agents: Vec<AgentMetrics>,
    tasks: AgentTaskSummary,
    coverage: AgentMetricsCoverage,
}

#[derive(Default)]
struct AgentIdentityBook {
    names: HashMap<String, String>,
    engines: HashMap<String, String>,
}

impl AgentIdentityBook {
    fn from_profiles(profiles: &[Profile]) -> Self {
        let mut book = Self::default();
        for profile in profiles {
            book.learn_profile(profile);
        }
        book
    }

    fn learn_profile(&mut self, profile: &Profile) {
        if !profile.id.is_empty() {
            self.names
                .entry(profile.id.clone())
                .or_insert_with(|| profile.name.clone());
            self.engines
                .entry(profile.id.clone())
                .or_insert_with(|| profile.engine.clone());
        }
    }

    fn learn_record(&mut self, record: &SessionRecord) {
        if let Some(assignment) = record.assignment.as_ref() {
            self.learn_profile(&assignment.lead);
            if let Some(reviewer) = assignment.reviewer.as_ref() {
                self.learn_profile(reviewer);
            }
        }
        // Parallel worker profiles are not part of the lead/reviewer
        // assignment. Their display names are preserved in parallel events so
        // historical metrics remain readable after a profile is edited.
        for event in &record.events {
            if let CollaborationEvent::Parallel { agent, name, .. } = event {
                if !agent.is_empty() && !name.trim().is_empty() {
                    self.names
                        .entry(agent.clone())
                        .or_insert_with(|| name.clone());
                }
            }
        }
    }

    fn name(&self, id: &str) -> String {
        self.names
            .get(id)
            .cloned()
            .unwrap_or_else(|| lead_agent_label(id))
    }

    fn engine(&self, id: &str) -> String {
        self.engines.get(id).cloned().unwrap_or_else(|| {
            if matches!(id, "claude" | "codex") {
                id.to_owned()
            } else {
                "api".to_owned()
            }
        })
    }
}

fn agent_task_rate(completed: u64, finished: u64) -> Option<f64> {
    (finished > 0).then(|| completed as f64 / finished as f64)
}

fn agent_session_default_profile(record: &SessionRecord) -> String {
    if let Some(assignment) = record.assignment.as_ref() {
        return assignment.lead.id.clone();
    }
    if !record.lead_agent.is_empty() {
        return record.lead_agent.clone();
    }
    record.implementer_id.clone()
}

/// Resolve an event runtime id to the stable profile id recorded in the
/// session assignment. Custom CLI profiles emit their engine name in events
/// while the call ledger records the profile id, so both must map to the same
/// agent row. Profiles outside the assignment fall back to the runtime id.
fn event_agent_profile_id(record: &SessionRecord, agent: &str) -> String {
    if let Some(assignment) = record.assignment.as_ref() {
        if assignment.lead.runtime_id() == agent && !assignment.lead.id.is_empty() {
            return assignment.lead.id.clone();
        }
        if let Some(reviewer) = assignment.reviewer.as_ref() {
            if reviewer.runtime_id() == agent && !reviewer.id.is_empty() {
                return reviewer.id.clone();
            }
        }
    }
    agent.to_owned()
}

/// Collect per-agent turns from ordered events. Duplicate `(agent, turn)`
/// entries count once so restored or replayed events cannot inflate totals.
fn collect_agent_turns(record: &SessionRecord, agents: &mut BTreeMap<String, AgentSessionAccum>) {
    let mut started: HashMap<String, HashSet<usize>> = HashMap::new();
    let mut finished: HashMap<String, HashSet<usize>> = HashMap::new();
    let mut seen_finished: HashSet<(String, usize)> = HashSet::new();
    for event in &record.events {
        match event {
            CollaborationEvent::TurnStarted { turn, agent, .. } if !agent.is_empty() => {
                let profile_id = event_agent_profile_id(record, agent);
                started.entry(profile_id.clone()).or_default().insert(*turn);
                agents.entry(profile_id).or_default();
            }
            CollaborationEvent::TurnFinished {
                turn,
                agent,
                duration_ms,
                ..
            } if !agent.is_empty() => {
                let profile_id = event_agent_profile_id(record, agent);
                if seen_finished.insert((profile_id.clone(), *turn)) {
                    finished
                        .entry(profile_id.clone())
                        .or_default()
                        .insert(*turn);
                    let entry = agents.entry(profile_id).or_default();
                    entry.turns = entry.turns.saturating_add(1);
                    entry.turn_ms = entry.turn_ms.saturating_add(*duration_ms);
                }
            }
            _ => {}
        }
    }
    for (agent, turns) in started {
        let done = finished.get(&agent);
        let unfinished = turns
            .iter()
            .filter(|turn| !done.is_some_and(|set| set.contains(turn)))
            .count() as u64;
        if unfinished > 0 {
            let entry = agents.entry(agent).or_default();
            entry.unfinished_turns = entry.unfinished_turns.saturating_add(unfinished);
        }
    }
}

/// Add own ledger calls for a non-legacy session, excluding inherited calls
/// and duplicate call IDs so handoffs are never counted twice.
fn collect_agent_calls(
    record: &SessionRecord,
    agents: &mut BTreeMap<String, AgentSessionAccum>,
    coverage: &mut AgentMetricsCoverage,
) {
    let Some(budget) = record.budget.as_ref() else {
        return;
    };
    let inherited = budget.inherited_calls as usize;
    let own = budget
        .ledger
        .get(inherited.min(budget.ledger.len())..)
        .unwrap_or(&[]);
    let fallback = agent_session_default_profile(record);
    let mut seen_calls: HashSet<&str> = HashSet::new();
    for call in own {
        if !call.call_id.is_empty() && !seen_calls.insert(call.call_id.as_str()) {
            continue;
        }
        let profile_id = if call.profile_id.trim().is_empty() {
            fallback.clone()
        } else {
            call.profile_id.clone()
        };
        let entry = agents.entry(profile_id).or_default();
        entry.calls = entry.calls.saturating_add(1);
        entry.call_ms = entry.call_ms.saturating_add(call.elapsed_ms);
        entry.input_tokens = entry.input_tokens.saturating_add(call.input_tokens);
        entry.output_tokens = entry.output_tokens.saturating_add(call.output_tokens);
        if call.missing_usage {
            entry.missing_calls = entry.missing_calls.saturating_add(1);
        }
        coverage.calls = coverage.calls.saturating_add(1);
        if call.missing_usage {
            coverage.missing_calls = coverage.missing_calls.saturating_add(1);
        }
    }
}

/// Legacy records only have combined totals, so their tokens are not assigned
/// to an individual agent; coverage reports them instead of guessing.
fn session_has_legacy_usage(record: &SessionRecord) -> bool {
    match record.budget.as_ref() {
        Some(report) => report.ledger.is_empty() && report.calls > 0,
        None => record.usage.is_some(),
    }
}

/// Build the per-agent usage summary from a snapshot of session records.
fn summarize_agent_metrics<'a>(
    records: impl Iterator<Item = &'a SessionRecord>,
    since_ms: u64,
    profiles: &[Profile],
) -> AgentMetricsSummary {
    let mut identities = AgentIdentityBook::from_profiles(profiles);
    let mut summary = AgentMetricsSummary::default();
    let mut agents: BTreeMap<String, AgentAccum> = BTreeMap::new();
    for record in records {
        summary.coverage.sessions_total += 1;
        if record.created_at_ms < since_ms {
            continue;
        }
        summary.coverage.sessions_included += 1;
        identities.learn_record(record);
        let legacy = session_has_legacy_usage(record);
        if legacy {
            summary.coverage.legacy_sessions += 1;
        }
        let mut session_agents: BTreeMap<String, AgentSessionAccum> = BTreeMap::new();
        collect_agent_turns(record, &mut session_agents);
        if !legacy {
            collect_agent_calls(record, &mut session_agents, &mut summary.coverage);
        }
        if session_agents.is_empty() {
            continue;
        }
        summary.tasks.total += 1;
        match record.status {
            SessionStatus::Completed => summary.tasks.completed += 1,
            SessionStatus::Failed => summary.tasks.failed += 1,
            SessionStatus::Cancelled => summary.tasks.cancelled += 1,
            SessionStatus::Running => summary.tasks.running += 1,
            SessionStatus::Queued => summary.tasks.queued += 1,
        }
        for (agent_id, data) in session_agents {
            let row = AgentSessionMetrics {
                id: record.id.clone(),
                task: record.task.clone(),
                status: record.status.clone(),
                created_at_ms: record.created_at_ms,
                updated_at_ms: record.updated_at_ms,
                turns: data.turns,
                unfinished_turns: data.unfinished_turns,
                avg_turn_ms: (data.turns > 0).then(|| data.turn_ms / data.turns),
                calls: data.calls,
                avg_call_ms: (data.calls > 0).then(|| data.call_ms / data.calls),
                input_tokens: data.input_tokens,
                output_tokens: data.output_tokens,
                missing_calls: data.missing_calls,
                legacy,
            };
            let acc = agents.entry(agent_id).or_default();
            acc.sessions += 1;
            acc.turns = acc.turns.saturating_add(data.turns);
            acc.unfinished_turns = acc.unfinished_turns.saturating_add(data.unfinished_turns);
            acc.turn_ms = acc.turn_ms.saturating_add(data.turn_ms);
            acc.calls = acc.calls.saturating_add(data.calls);
            acc.call_ms = acc.call_ms.saturating_add(data.call_ms);
            acc.input_tokens = acc.input_tokens.saturating_add(data.input_tokens);
            acc.output_tokens = acc.output_tokens.saturating_add(data.output_tokens);
            acc.missing_calls = acc.missing_calls.saturating_add(data.missing_calls);
            acc.legacy_sessions += usize::from(legacy);
            match record.status {
                SessionStatus::Completed => acc.completed_tasks += 1,
                SessionStatus::Failed => acc.failed_tasks += 1,
                SessionStatus::Cancelled => acc.cancelled_tasks += 1,
                SessionStatus::Running | SessionStatus::Queued => {}
            }
            acc.session_metrics.push(row);
        }
    }
    summary.tasks.finished = summary
        .tasks
        .completed
        .saturating_add(summary.tasks.failed)
        .saturating_add(summary.tasks.cancelled);
    summary.tasks.task_success_rate =
        agent_task_rate(summary.tasks.completed, summary.tasks.finished);
    for (id, mut acc) in agents {
        acc.session_metrics.sort_by(|a, b| {
            b.created_at_ms
                .cmp(&a.created_at_ms)
                .then_with(|| b.updated_at_ms.cmp(&a.updated_at_ms))
                .then_with(|| a.id.cmp(&b.id))
        });
        acc.finished_tasks = acc
            .completed_tasks
            .saturating_add(acc.failed_tasks)
            .saturating_add(acc.cancelled_tasks);
        let task_success_rate = agent_task_rate(acc.completed_tasks, acc.finished_tasks);
        summary.agents.push(AgentMetrics {
            name: identities.name(&id),
            engine: identities.engine(&id),
            id,
            sessions: acc.sessions,
            turns: acc.turns,
            unfinished_turns: acc.unfinished_turns,
            turn_ms: acc.turn_ms,
            avg_turn_ms: (acc.turns > 0).then(|| acc.turn_ms / acc.turns),
            calls: acc.calls,
            call_ms: acc.call_ms,
            avg_call_ms: (acc.calls > 0).then(|| acc.call_ms / acc.calls),
            input_tokens: acc.input_tokens,
            output_tokens: acc.output_tokens,
            missing_calls: acc.missing_calls,
            completed_tasks: acc.completed_tasks,
            failed_tasks: acc.failed_tasks,
            cancelled_tasks: acc.cancelled_tasks,
            finished_tasks: acc.finished_tasks,
            task_success_rate,
            legacy_sessions: acc.legacy_sessions,
            session_metrics: acc.session_metrics,
        });
    }
    summary
}

/// `GET /api/agent-metrics`: one lightweight summary for all agents, optionally
/// limited to sessions started at or after `since_ms` (Unix milliseconds).
pub(super) async fn agent_metrics(
    State(state): State<DesktopState>,
    Query(query): Query<HashMap<String, String>>,
) -> Json<AgentMetricsResponse> {
    let since_ms = query
        .get("since_ms")
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(0);
    let profiles = {
        let guard = state
            .sessions
            .registry
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        guard
            .as_ref()
            .map(|registry| registry.profiles.clone())
            .unwrap_or_default()
    };
    let summary = {
        let history = state.sessions.lock();
        summarize_agent_metrics(history.values(), since_ms, &profiles)
    };
    Json(AgentMetricsResponse {
        since_ms,
        generated_at_ms: now_ms(),
        agents: summary.agents,
        tasks: summary.tasks,
        coverage: summary.coverage,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::Assignment;
    use crate::runtime::budget::BudgetReport;

    fn metrics_started(turn: usize, agent: &str) -> CollaborationEvent {
        CollaborationEvent::TurnStarted {
            turn,
            agent: agent.into(),
            peer: String::new(),
            inbox: Vec::new(),
        }
    }

    fn metrics_finished(turn: usize, agent: &str, duration_ms: u64) -> CollaborationEvent {
        CollaborationEvent::TurnFinished {
            turn,
            agent: agent.into(),
            raw_output: String::new(),
            final_text: None,
            wait: false,
            duration_ms,
        }
    }

    fn metrics_call(
        call_id: &str,
        profile_id: &str,
        input: u64,
        output: u64,
        elapsed_ms: u64,
        missing: bool,
    ) -> crate::runtime::budget::CallRecord {
        crate::runtime::budget::CallRecord {
            call_id: call_id.into(),
            phase: "implement".into(),
            profile_id: profile_id.into(),
            elapsed_ms,
            input_tokens: input,
            output_tokens: output,
            missing_usage: missing,
            ..Default::default()
        }
    }

    fn metrics_session(
        id: &str,
        status: SessionStatus,
        created_at_ms: u64,
        events: Vec<CollaborationEvent>,
        budget: Option<BudgetReport>,
        usage: Option<[u64; 2]>,
    ) -> SessionRecord {
        SessionRecord {
            id: id.into(),
            task: format!("task {id}"),
            status,
            created_at_ms,
            updated_at_ms: created_at_ms + 1,
            workspace: "workspace".into(),
            run_dir: None,
            transcript_path: None,
            output: None,
            error: None,
            lead_agent: "claude".into(),
            peer_review: false,
            events,
            references: Vec::new(),
            parent_id: None,
            live: String::new(),
            assignment: None,
            delivery: None,
            usage,
            isolate: false,
            budget,
            purpose: None,
            candidate_id: String::new(),
            implementer_id: "claude".into(),
            idempotency_key: None,
            steerable: false,
        }
    }

    #[test]
    fn agent_metrics_summarizes_turns_calls_tokens_and_task_outcomes() {
        let duplicate_events = vec![
            metrics_started(1, "claude"),
            metrics_started(1, "claude"),
            metrics_finished(1, "claude", 200),
            metrics_finished(1, "claude", 200),
            metrics_started(2, "codex"),
            metrics_finished(2, "codex", 100),
        ];
        let first_budget = BudgetReport {
            calls: 4,
            ledger: vec![
                // Inherited call from a handoff parent must be ignored.
                metrics_call("parent", "claude", 999, 999, 1000, false),
                metrics_call("claude-a", "claude", 10, 5, 10, false),
                metrics_call("claude-a", "claude", 10, 5, 10, false),
                metrics_call("codex-a", "codex", 7, 3, 5, true),
            ],
            inherited_calls: 1,
            ..BudgetReport::default()
        };
        let second_budget = BudgetReport {
            calls: 1,
            ledger: vec![metrics_call("claude-b", "claude", 2, 1, 5, false)],
            ..BudgetReport::default()
        };
        let first = metrics_session(
            "s1",
            SessionStatus::Completed,
            1_000,
            duplicate_events,
            Some(first_budget),
            None,
        );
        let second = metrics_session(
            "s2",
            SessionStatus::Failed,
            2_000,
            vec![metrics_started(1, "claude")],
            Some(second_budget),
            None,
        );
        let third = metrics_session(
            "s3",
            SessionStatus::Running,
            3_000,
            vec![metrics_started(1, "codex")],
            None,
            None,
        );
        let summary = summarize_agent_metrics([&first, &second, &third].into_iter(), 0, &[]);

        assert_eq!(summary.coverage.sessions_total, 3);
        assert_eq!(summary.coverage.sessions_included, 3);
        assert_eq!(summary.coverage.legacy_sessions, 0);
        assert_eq!(summary.coverage.calls, 3);
        assert_eq!(summary.coverage.missing_calls, 1);

        assert_eq!(summary.tasks.total, 3);
        assert_eq!(summary.tasks.completed, 1);
        assert_eq!(summary.tasks.failed, 1);
        assert_eq!(summary.tasks.running, 1);
        assert_eq!(summary.tasks.finished, 2);
        assert_eq!(summary.tasks.task_success_rate, Some(0.5));

        assert_eq!(summary.agents.len(), 2);
        let claude = &summary.agents[0];
        assert_eq!(claude.id, "claude");
        assert_eq!(claude.name, "Claude Code");
        assert_eq!(claude.engine, "claude");
        assert_eq!(claude.sessions, 2);
        assert_eq!(claude.turns, 1);
        assert_eq!(claude.unfinished_turns, 1);
        assert_eq!(claude.avg_turn_ms, Some(200));
        assert_eq!(claude.calls, 2);
        assert_eq!(claude.avg_call_ms, Some(7));
        assert_eq!(claude.input_tokens, 12);
        assert_eq!(claude.output_tokens, 6);
        assert_eq!(claude.missing_calls, 0);
        assert_eq!(claude.completed_tasks, 1);
        assert_eq!(claude.failed_tasks, 1);
        assert_eq!(claude.finished_tasks, 2);
        assert_eq!(claude.task_success_rate, Some(0.5));
        assert_eq!(claude.session_metrics.len(), 2);
        assert_eq!(claude.session_metrics[0].id, "s2");
        assert_eq!(claude.session_metrics[0].unfinished_turns, 1);
        assert_eq!(claude.session_metrics[1].id, "s1");

        let codex = &summary.agents[1];
        assert_eq!(codex.id, "codex");
        assert_eq!(codex.sessions, 2);
        assert_eq!(codex.turns, 1);
        assert_eq!(codex.unfinished_turns, 1);
        assert_eq!(codex.avg_turn_ms, Some(100));
        assert_eq!(codex.calls, 1);
        assert_eq!(codex.avg_call_ms, Some(5));
        assert_eq!(codex.input_tokens, 7);
        assert_eq!(codex.output_tokens, 3);
        assert_eq!(codex.missing_calls, 1);
        assert_eq!(codex.completed_tasks, 1);
        assert_eq!(codex.finished_tasks, 1);
        assert_eq!(codex.task_success_rate, Some(1.0));
    }

    #[test]
    fn agent_metrics_keeps_legacy_usage_separate_and_filters_old_sessions() {
        let legacy_budget = BudgetReport {
            calls: 2,
            reported_tokens: 90,
            ledger: Vec::new(),
            ..BudgetReport::default()
        };
        let legacy = metrics_session(
            "legacy",
            SessionStatus::Completed,
            2_000,
            vec![
                metrics_started(1, "claude"),
                metrics_finished(1, "claude", 40),
            ],
            Some(legacy_budget),
            None,
        );
        let legacy_usage = metrics_session(
            "legacy-usage",
            SessionStatus::Completed,
            2_100,
            Vec::new(),
            None,
            Some([11, 22]),
        );
        let old = metrics_session(
            "old",
            SessionStatus::Completed,
            100,
            vec![
                metrics_started(1, "codex"),
                metrics_finished(1, "codex", 30),
            ],
            Some(BudgetReport {
                calls: 1,
                ledger: vec![metrics_call("old-call", "codex", 50, 50, 20, false)],
                ..BudgetReport::default()
            }),
            None,
        );
        let custom_profile = Profile {
            id: "api_one".into(),
            name: "API One".into(),
            engine: "api".into(),
            model: "model-a".into(),
            instructions: String::new(),
            enabled: true,
            connection_id: "connection".into(),
            allow_edits: false,
        };
        let custom = metrics_session(
            "custom",
            SessionStatus::Completed,
            3_000,
            vec![
                metrics_started(1, "api_one"),
                metrics_finished(1, "api_one", 80),
            ],
            Some(BudgetReport {
                calls: 1,
                ledger: vec![metrics_call("custom-call", "api_one", 6, 4, 30, false)],
                ..BudgetReport::default()
            }),
            None,
        );
        let summary = summarize_agent_metrics(
            [&legacy, &legacy_usage, &old, &custom].into_iter(),
            1_000,
            std::slice::from_ref(&custom_profile),
        );

        assert_eq!(summary.coverage.sessions_total, 4);
        assert_eq!(summary.coverage.sessions_included, 3);
        assert_eq!(summary.coverage.legacy_sessions, 2);
        assert_eq!(summary.coverage.calls, 1);
        assert_eq!(summary.coverage.missing_calls, 0);
        assert_eq!(summary.tasks.total, 2);
        assert_eq!(summary.tasks.completed, 2);
        assert_eq!(summary.tasks.finished, 2);

        let claude = summary
            .agents
            .iter()
            .find(|agent| agent.id == "claude")
            .expect("legacy session turn should still attribute turns");
        assert_eq!(claude.turns, 1);
        assert_eq!(claude.calls, 0);
        assert_eq!(claude.input_tokens, 0);
        assert_eq!(claude.output_tokens, 0);
        assert_eq!(claude.legacy_sessions, 1);
        assert!(claude.session_metrics[0].legacy);

        let custom = summary
            .agents
            .iter()
            .find(|agent| agent.id == "api_one")
            .expect("custom API profile metrics");
        assert_eq!(custom.name, "API One");
        assert_eq!(custom.engine, "api");
        assert_eq!(custom.calls, 1);
        assert_eq!(custom.input_tokens, 6);
        assert_eq!(custom.output_tokens, 4);
        assert_eq!(custom.completed_tasks, 1);
        assert_eq!(custom.finished_tasks, 1);
        assert_eq!(custom.task_success_rate, Some(1.0));
        assert!(summary.agents.iter().all(|agent| agent.id != "codex"));
    }

    #[test]
    fn agent_metrics_resolves_event_runtime_ids_to_assigned_profile_ids() {
        let custom_cli = Profile {
            id: "myclaude".into(),
            name: "My Claude".into(),
            engine: "claude".into(),
            model: String::new(),
            instructions: String::new(),
            enabled: true,
            connection_id: String::new(),
            allow_edits: false,
        };
        let lead = Profile {
            id: "codex".into(),
            name: "Codex".into(),
            engine: "codex".into(),
            model: String::new(),
            instructions: String::new(),
            enabled: true,
            connection_id: String::new(),
            allow_edits: false,
        };
        // The custom CLI profile emits its engine name ("claude") in events,
        // while the call ledger records its stable profile id ("myclaude").
        let mut record = metrics_session(
            "custom-cli",
            SessionStatus::Completed,
            1_000,
            vec![
                metrics_started(1, lead.runtime_id()),
                metrics_finished(1, lead.runtime_id(), 100),
                metrics_started(2, custom_cli.runtime_id()),
                metrics_finished(2, custom_cli.runtime_id(), 120),
            ],
            Some(BudgetReport {
                calls: 2,
                ledger: vec![
                    metrics_call("codex-call", &lead.id, 5, 2, 20, false),
                    metrics_call("myclaude-call", &custom_cli.id, 9, 4, 40, false),
                ],
                ..BudgetReport::default()
            }),
            None,
        );
        record.lead_agent = lead.runtime_id().to_owned();
        record.implementer_id = lead.id.clone();
        record.assignment = Some(Assignment {
            lead,
            reviewer: Some(custom_cli),
            workflow: None,
        });

        let summary = summarize_agent_metrics([&record].into_iter(), 0, &[]);

        assert_eq!(
            summary.agents.len(),
            2,
            "runtime id must not create a duplicate agent row"
        );
        assert!(summary.agents.iter().all(|agent| agent.id != "claude"));
        let codex = summary
            .agents
            .iter()
            .find(|agent| agent.id == "codex")
            .expect("lead profile row");
        assert_eq!(codex.turns, 1);
        assert_eq!(codex.turn_ms, 100);
        assert_eq!(codex.calls, 1);
        assert_eq!(codex.input_tokens, 5);

        let myclaude = summary
            .agents
            .iter()
            .find(|agent| agent.id == "myclaude")
            .expect("custom CLI profile row");
        assert_eq!(myclaude.name, "My Claude");
        assert_eq!(myclaude.engine, "claude");
        assert_eq!(myclaude.sessions, 1);
        assert_eq!(myclaude.turns, 1);
        assert_eq!(myclaude.turn_ms, 120);
        assert_eq!(myclaude.calls, 1);
        assert_eq!(myclaude.input_tokens, 9);
        assert_eq!(myclaude.output_tokens, 4);
    }
}
