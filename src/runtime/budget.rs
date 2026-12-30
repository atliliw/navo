//! Per-run limits for wall time, agent calls and reported tokens.
//!
//! The desktop layer creates one budget after the workspace semaphore is
//! acquired and wraps the actual execution in `Budget::scope`. The scope
//! installs the budget as task-local state so agent turns and verification
//! share the same clock, call counter and usage counters without changing
//! the public signatures of the execution modules.

use std::cell::Cell;
use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

const MAX_SECONDS_LIMIT: u64 = 7 * 24 * 60 * 60;
const MAX_AGENT_CALLS_LIMIT: u32 = 1_000;
const MAX_REPORTED_TOKENS_LIMIT: u64 = 1_000_000_000_000;

/// Canonical stop reasons recorded in `BudgetReport::stop_reason`.
pub const STOP_MAX_SECONDS: &str = "max_seconds";
pub const STOP_MAX_AGENT_CALLS: &str = "max_agent_calls";
pub const STOP_MAX_REPORTED_TOKENS: &str = "max_reported_tokens";
pub const STOP_MISSING_USAGE: &str = "missing_usage";
pub const STOP_NO_PROGRESS: &str = "no_progress";
pub const STOP_CANCELLED: &str = "cancelled";

/// Why a missing-usage API attempt did not report token counts.
///
/// These reasons are attached only to missing API provider attempts. CLI calls
/// and legacy records keep `usage_reason: None` as unknown missing usage.
pub const USAGE_REASON_TRANSPORT_ERROR: &str = "transport_error";
pub const USAGE_REASON_REQUEST_FAILED: &str = "request_failed";
pub const USAGE_REASON_PROVIDER_OMITTED: &str = "provider_omitted";
pub const USAGE_REASON_INTERRUPTED: &str = "interrupted";

fn is_false(value: &bool) -> bool {
    !*value
}

/// Optional positive limits for one queued execution.
#[derive(Default, Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RunLimits {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_agent_calls: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_reported_tokens: Option<u64>,
}

impl RunLimits {
    /// Reject zero values and unreasonable upper bounds before execution.
    pub fn validate(&self) -> Result<()> {
        if let Some(seconds) = self.max_seconds {
            if seconds == 0 {
                bail!("max_seconds must be a positive number");
            }
            if seconds > MAX_SECONDS_LIMIT {
                bail!("max_seconds must not exceed {MAX_SECONDS_LIMIT}");
            }
        }
        if let Some(calls) = self.max_agent_calls {
            if calls == 0 {
                bail!("max_agent_calls must be a positive number");
            }
            if calls > MAX_AGENT_CALLS_LIMIT {
                bail!("max_agent_calls must not exceed {MAX_AGENT_CALLS_LIMIT}");
            }
        }
        if let Some(tokens) = self.max_reported_tokens {
            if tokens == 0 {
                bail!("max_reported_tokens must be a positive number");
            }
            if tokens > MAX_REPORTED_TOKENS_LIMIT {
                bail!("max_reported_tokens must not exceed {MAX_REPORTED_TOKENS_LIMIT}");
            }
        }
        Ok(())
    }
}

/// One physical agent CLI call recorded in the per-session call ledger.
/// Prompt text is never stored; only its UTF-8 byte count is kept.
#[derive(Default, Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CallRecord {
    #[serde(default)]
    pub call_id: String,
    #[serde(default)]
    pub phase: String,
    #[serde(default)]
    pub profile_id: String,
    /// Original role whose request was executed by a recovered teammate.
    /// Absent when `profile_id` is also the original role.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_profile_id: Option<String>,
    #[serde(default)]
    pub prompt_bytes: u64,
    #[serde(default)]
    pub elapsed_ms: u64,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub missing_usage: bool,
    /// Reason for missing API usage. Absent for reported usage, CLI calls and
    /// legacy records whose missing usage remains unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_reason: Option<String>,
    /// Explicit retry marker set only for a missing API attempt that failed
    /// with `transport_error` inside the project-scope API runner task-local
    /// context. Other missing usage, including legacy records, stays false.
    #[serde(default, skip_serializing_if = "is_false")]
    pub transient_retry: bool,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
    #[serde(default)]
    pub stop_reason: Option<String>,
}

/// Usage attributed to one execution phase (for example `implement`, `test`
/// or `review`). `missing_usage` counts agent calls that ended without a
/// reported usage event.
#[derive(Default, Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PhaseReport {
    pub phase: String,
    #[serde(default)]
    pub elapsed_ms: u64,
    #[serde(default)]
    pub calls: u32,
    #[serde(default)]
    pub reported_tokens: u64,
    #[serde(default)]
    pub missing_usage: u32,
    #[serde(default)]
    pub prompt_bytes: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
}

/// Snapshot of budget consumption for persistence and the desktop API.
#[derive(Default, Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct BudgetReport {
    #[serde(default)]
    pub limits: RunLimits,
    #[serde(default)]
    pub elapsed_ms: u64,
    #[serde(default)]
    pub calls: u32,
    #[serde(default)]
    pub reported_tokens: u64,
    #[serde(default)]
    pub missing_usage: u32,
    #[serde(default)]
    pub prompt_bytes: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
    /// Per-call ledger, including calls inherited from a handoff parent.
    #[serde(default)]
    pub ledger: Vec<CallRecord>,
    /// Leading ledger entries inherited from the handoff parent report.
    #[serde(default)]
    pub inherited_calls: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<String>,
    #[serde(default)]
    pub phases: Vec<PhaseReport>,
}

#[derive(Debug)]
struct Inner {
    limits: RunLimits,
    /// Monotonic start of the current scope. Queue waiting time is excluded.
    started: Instant,
    /// Frozen end time once the scope finishes, is cancelled or times out.
    ended: Option<Instant>,
    /// Usage inherited from a handoff's previous budget report.
    prior_elapsed_ms: u64,
    calls: u32,
    reported_tokens: u64,
    missing_usage: u32,
    phase: String,
    phase_started: Instant,
    phases: Vec<PhaseReport>,
    prompt_bytes: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
    /// Per-call ledger entries, inherited entries first.
    ledger: Vec<CallRecord>,
    /// Number of leading ledger entries copied from a handoff parent.
    inherited_calls: u32,
    /// Indexes into `ledger` for calls whose guard is still alive.
    active_calls: Vec<usize>,
    /// Ledger indexes that received a terminal usage event. Tracking this per
    /// call keeps concurrent or overlapping reservations independent.
    reported_calls: HashSet<usize>,
    lead_id: String,
    reviewer_id: Option<String>,
    stop_reason: Option<String>,
}

impl Inner {
    fn elapsed_ms(&self, now: Instant) -> u64 {
        let end = self.ended.unwrap_or(now);
        self.prior_elapsed_ms
            .saturating_add(end.saturating_duration_since(self.started).as_millis() as u64)
    }

    fn flush_phase(&mut self, now: Instant) {
        if self.phase.is_empty() {
            self.phase_started = now;
            return;
        }
        let delta = now
            .saturating_duration_since(self.phase_started)
            .as_millis() as u64;
        self.phase_started = now;
        if delta == 0 {
            return;
        }
        let name = self.phase.clone();
        if let Some(entry) = self.phases.iter_mut().find(|p| p.phase == name) {
            entry.elapsed_ms = entry.elapsed_ms.saturating_add(delta);
        } else {
            self.phases.push(PhaseReport {
                phase: name,
                elapsed_ms: delta,
                ..PhaseReport::default()
            });
        }
    }

    fn set_phase(&mut self, name: &str) {
        let now = Instant::now();
        self.flush_phase(now);
        self.phase = name.to_string();
        self.phase_started = now;
        if !name.is_empty() && !self.phases.iter().any(|p| p.phase == name) {
            self.phases.push(PhaseReport {
                phase: name.to_string(),
                ..PhaseReport::default()
            });
        }
    }

    /// Resolve the phase that should receive a usage event. Normal scopes keep
    /// flushing the shared phase clock; parallel scopes never touch the shared
    /// phase and instead use the call's recorded phase.
    fn event_phase_name(&mut self, target: Option<usize>, parallel_phase: Option<&str>) -> String {
        if let Some(ctx_phase) = parallel_phase {
            if let Some(index) = target {
                if let Some(call) = self.ledger.get(index) {
                    return call.phase.clone();
                }
            }
            return ctx_phase.to_string();
        }
        if self.phase.is_empty() {
            self.phase = "run".to_string();
        }
        self.flush_phase(Instant::now());
        self.phase.clone()
    }

    /// Flush the shared phase clock and return the entry for the current
    /// coordinator phase, creating it if the phase is still empty.
    fn current_phase_mut(&mut self) -> &mut PhaseReport {
        let now = Instant::now();
        if self.phase.is_empty() {
            self.phase = "run".to_string();
        }
        self.flush_phase(now);
        let name = self.phase.clone();
        self.phase_entry_mut(&name)
    }

    fn phase_entry_mut(&mut self, name: &str) -> &mut PhaseReport {
        if let Some(index) = self.phases.iter().position(|p| p.phase == name) {
            &mut self.phases[index]
        } else {
            let index = self.phases.len();
            self.phases.push(PhaseReport {
                phase: name.to_string(),
                ..PhaseReport::default()
            });
            &mut self.phases[index]
        }
    }

    /// Missing usage that still requires strict blocking. Only attempts with
    /// the explicit parallel transport retry marker may continue under a token
    /// limit; inherited unknown or legacy missing usage is never exempted.
    fn unverified_missing_usage(&self) -> u32 {
        let retryable = self
            .ledger
            .iter()
            .filter(|call| {
                call.missing_usage
                    && call.transient_retry
                    && call.usage_reason.as_deref() == Some(USAGE_REASON_TRANSPORT_ERROR)
            })
            .count()
            .min(u32::MAX as usize) as u32;
        self.missing_usage.saturating_sub(retryable)
    }

    /// Resolve the profile ID that owns a phase. Reviewer phases use the
    /// configured reviewer when present; orchestrator turns alternate lead
    /// and reviewer starting with the lead.
    fn profile_for_phase(&self, phase: &str) -> String {
        let reviewer = self.reviewer_id.as_deref().filter(|id| !id.is_empty());
        let review_phase = matches!(phase, "diagnose" | "review")
            || phase
                .strip_prefix("turn-")
                .and_then(|turn| turn.parse::<u32>().ok())
                .is_some_and(|turn| turn % 2 == 0);
        if review_phase {
            if let Some(id) = reviewer {
                return id.to_string();
            }
        }
        self.lead_id.clone()
    }
}

/// Shared budget handle installed in task-local context by `Budget::scope`.
#[derive(Clone, Debug)]
pub struct Budget {
    inner: Arc<Mutex<Inner>>,
}

impl Budget {
    /// Create a budget, optionally inheriting usage from a previous report.
    pub fn new(limits: RunLimits, prior: Option<BudgetReport>) -> Result<Self> {
        limits.validate()?;
        let now = Instant::now();
        let mut inner = Inner {
            limits,
            started: now,
            // No elapsed time accrues until scope starts, so queue waiting is
            // never charged against the execution limit.
            ended: Some(now),
            prior_elapsed_ms: 0,
            calls: 0,
            reported_tokens: 0,
            missing_usage: 0,
            phase: String::new(),
            phase_started: now,
            phases: Vec::new(),
            prompt_bytes: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            ledger: Vec::new(),
            inherited_calls: 0,
            active_calls: Vec::new(),
            reported_calls: HashSet::new(),
            lead_id: String::new(),
            reviewer_id: None,
            stop_reason: None,
        };
        if let Some(prior) = prior {
            inner.prior_elapsed_ms = prior.elapsed_ms;
            inner.calls = prior.calls;
            inner.reported_tokens = prior.reported_tokens;
            inner.missing_usage = prior.missing_usage;
            inner.phases = prior.phases;
            inner.prompt_bytes = prior.prompt_bytes;
            inner.cache_read_tokens = prior.cache_read_tokens;
            inner.cache_write_tokens = prior.cache_write_tokens;
            inner.ledger = prior.ledger;
            inner.inherited_calls = inner.ledger.len() as u32;
        }
        Ok(Self {
            inner: Arc::new(Mutex::new(inner)),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn begin(&self) -> Result<()> {
        let mut inner = self.lock();
        let now = Instant::now();
        if let Some(reason) = inner.stop_reason.clone() {
            bail!("Execution is stopped: {reason}");
        }
        inner.started = now;
        inner.ended = None;
        inner.phase.clear();
        inner.phase_started = now;
        if let Some(max) = inner.limits.max_seconds {
            let limit_ms = max.saturating_mul(1000);
            if inner.prior_elapsed_ms >= limit_ms {
                inner.ended = Some(now);
                inner.stop_reason = Some(STOP_MAX_SECONDS.to_string());
                bail!("Execution time limit reached: maximum of {max} second(s)");
            }
        }
        Ok(())
    }

    fn deadline(&self) -> Option<Instant> {
        let inner = self.lock();
        let max = inner.limits.max_seconds?;
        let limit_ms = max.saturating_mul(1000);
        let remaining = Duration::from_millis(limit_ms.saturating_sub(inner.prior_elapsed_ms));
        Some(inner.started + remaining)
    }

    fn limit_seconds(&self) -> Option<u64> {
        self.lock().limits.max_seconds
    }

    /// Run `future` as the active budget scope, enforcing the wall-time limit.
    ///
    /// Dropping the returned future (for example through task cancellation)
    /// kills supervised child processes through their drop guards and records
    /// the `cancelled` stop reason.
    pub async fn scope<F, T>(&self, future: F) -> Result<T>
    where
        F: std::future::Future<Output = Result<T>> + Send,
        T: Send,
    {
        self.begin()?;
        let current = self.clone();
        let scoped = async move {
            let mut guard = ScopeGuard::new(current.clone());
            let result = match current.deadline() {
                Some(deadline) => match tokio::time::timeout_at(deadline, future).await {
                    Ok(result) => result,
                    Err(_) => {
                        current.stop(STOP_MAX_SECONDS);
                        let max = current.limit_seconds().unwrap_or_default();
                        Err(anyhow!(
                            "Agent run timed out: execution time limit of {max} second(s) reached"
                        ))
                    }
                },
                None => future.await,
            };
            guard.complete();
            result
        };
        // Each task tracks its own active ledger index so overlapping calls
        // attribute usage to the reservation made by that task.
        BUDGET
            .scope(self.clone(), CALL_INDEX.scope(Cell::new(None), scoped))
            .await
    }

    /// Bind the lead and reviewer profile IDs used by subsequent ledger calls.
    pub fn set_profiles(&self, lead_id: &str, reviewer_id: Option<&str>) {
        let mut inner = self.lock();
        inner.lead_id = lead_id.to_string();
        inner.reviewer_id = reviewer_id.map(str::to_string);
    }

    /// Current consumption snapshot. Safe to call while the scope is running.
    pub fn report(&self) -> BudgetReport {
        let mut inner = self.lock();
        let now = inner.ended.unwrap_or_else(Instant::now);
        inner.flush_phase(now);
        let elapsed_ms = inner.elapsed_ms(now);
        BudgetReport {
            limits: inner.limits,
            elapsed_ms,
            calls: inner.calls,
            reported_tokens: inner.reported_tokens,
            missing_usage: inner.missing_usage,
            prompt_bytes: inner.prompt_bytes,
            cache_read_tokens: inner.cache_read_tokens,
            cache_write_tokens: inner.cache_write_tokens,
            ledger: inner.ledger.clone(),
            inherited_calls: inner.inherited_calls,
            stop_reason: inner.stop_reason.clone(),
            phases: inner.phases.clone(),
        }
    }

    /// Remaining wall time, or `None` when no time limit is configured.
    pub fn remaining(&self) -> Option<Duration> {
        let inner = self.lock();
        let max = inner.limits.max_seconds?;
        let now = inner.ended.unwrap_or_else(Instant::now);
        let prior = Duration::from_millis(inner.prior_elapsed_ms);
        let elapsed = now.saturating_duration_since(inner.started);
        Some(
            Duration::from_secs(max)
                .saturating_sub(prior)
                .saturating_sub(elapsed),
        )
    }

    fn finish(&self) {
        let mut inner = self.lock();
        let now = Instant::now();
        inner.flush_phase(now);
        if inner.ended.is_none() {
            inner.ended = Some(now);
        }
    }

    pub(crate) fn stop(&self, reason: &str) {
        let mut inner = self.lock();
        if inner.stop_reason.is_none() {
            inner.stop_reason = Some(reason.to_string());
        }
        let effective = inner
            .stop_reason
            .clone()
            .unwrap_or_else(|| reason.to_string());
        // A call dropped by an outer timeout or cancellation finalizes before
        // the scope records its stop reason; attach that reason to calls that
        // only had the missing-usage fallback.
        for call in &mut inner.ledger {
            if call.missing_usage && call.stop_reason.as_deref() == Some(STOP_MISSING_USAGE) {
                call.stop_reason = Some(effective.clone());
            }
        }
    }

    pub(crate) fn set_phase(&self, name: &str) {
        // Diagnostic phase switches inside a parallel worker must not mutate
        // the shared phase used by the coordinator or other workers.
        if parallel_context().is_some() {
            return;
        }
        self.lock().set_phase(name);
    }

    fn check_alive(&self) -> Result<()> {
        let mut inner = self.lock();
        alive_gate(&mut inner)
    }

    /// Verify that another paid agent call is permitted without reserving it.
    pub(crate) fn check_call_allowed(&self) -> Result<()> {
        let mut inner = self.lock();
        call_gate(&mut inner)
    }

    pub(crate) fn reserve_call(&self) -> Result<CallGuard> {
        let parallel = parallel_context();
        let mut inner = self.lock();
        call_gate(&mut inner)?;
        inner.calls = inner.calls.saturating_add(1);
        let (phase, profile_id, original_profile_id, parallel_call) = match &parallel {
            Some(context) => (
                context.phase.clone(),
                context.profile_id.clone(),
                context.original_profile_id.clone(),
                true,
            ),
            None => {
                if inner.phase.is_empty() {
                    inner.phase = "run".to_string();
                }
                let phase = inner.phase.clone();
                let profile_id = inner.profile_for_phase(&phase);
                (phase, profile_id, None, false)
            }
        };
        let index = inner.ledger.len();
        inner.ledger.push(CallRecord {
            call_id: uuid::Uuid::new_v4().to_string(),
            phase: phase.clone(),
            profile_id,
            original_profile_id,
            ..CallRecord::default()
        });
        inner.active_calls.push(index);
        if parallel_call {
            // Parallel workers record their fixed phase without flushing or
            // mutating the coordinator's shared phase timing.
            let entry = inner.phase_entry_mut(&phase);
            entry.calls = entry.calls.saturating_add(1);
        } else {
            let entry = inner.current_phase_mut();
            entry.calls = entry.calls.saturating_add(1);
        }
        let previous_call = CALL_INDEX.try_with(|cell| cell.replace(Some(index))).ok();
        Ok(CallGuard {
            budget: self.clone(),
            started: false,
            started_at: None,
            index,
            previous_call,
            api_attempt: false,
        })
    }

    #[cfg(test)]
    pub(crate) fn record_tokens(&self, input: u64, output: u64) {
        self.record_usage(input, output, 0, 0, None);
    }

    /// Record one terminal usage event for the active call, including cache
    /// counters and an optional CLI stop reason.
    pub(crate) fn record_usage(
        &self,
        input: u64,
        output: u64,
        cache_read: u64,
        cache_write: u64,
        stop_reason: Option<&str>,
    ) {
        self.record_usage_target(
            current_call_index(),
            input,
            output,
            cache_read,
            cache_write,
            stop_reason,
        );
    }

    /// Record usage for one specific reservation. Provider calls use their own
    /// guard index so overlapping requests cannot attribute usage to each other.
    fn record_usage_target(
        &self,
        target: Option<usize>,
        input: u64,
        output: u64,
        cache_read: u64,
        cache_write: u64,
        stop_reason: Option<&str>,
    ) {
        let total = input.saturating_add(output);
        let parallel = parallel_context();
        let mut inner = self.lock();
        let target = target.or_else(|| inner.active_calls.last().copied());
        inner.reported_tokens = inner.reported_tokens.saturating_add(total);
        inner.cache_read_tokens = inner.cache_read_tokens.saturating_add(cache_read);
        inner.cache_write_tokens = inner.cache_write_tokens.saturating_add(cache_write);
        let phase_name = inner.event_phase_name(
            target,
            parallel.as_ref().map(|context| context.phase.as_str()),
        );
        {
            let entry = inner.phase_entry_mut(&phase_name);
            entry.reported_tokens = entry.reported_tokens.saturating_add(total);
            entry.cache_read_tokens = entry.cache_read_tokens.saturating_add(cache_read);
            entry.cache_write_tokens = entry.cache_write_tokens.saturating_add(cache_write);
        }
        let mut reported_index = None;
        if let Some(index) = target {
            if let Some(call) = inner.ledger.get_mut(index) {
                call.input_tokens = call.input_tokens.saturating_add(input);
                call.output_tokens = call.output_tokens.saturating_add(output);
                call.cache_read_tokens = call.cache_read_tokens.saturating_add(cache_read);
                call.cache_write_tokens = call.cache_write_tokens.saturating_add(cache_write);
                if let Some(reason) = stop_reason {
                    call.stop_reason = Some(reason.to_string());
                }
                // Reported usage, including an explicit zero, is never a
                // missing-usage attempt.
                call.usage_reason = None;
                call.transient_retry = false;
                reported_index = Some(index);
            }
        }
        // Count the terminal event per call, even for reported zeros, so
        // concurrent calls cannot mask each other's missing usage.
        if let Some(index) = reported_index {
            inner.reported_calls.insert(index);
        }
    }

    /// Capture cache counters or a CLI stop reason from an event that does
    /// not contain usable input/output counts. This does not mark usage as
    /// reported; the call still becomes missing usage if no terminal counts
    /// arrive before the guard drops.
    pub(crate) fn record_usage_details(
        &self,
        cache_read: u64,
        cache_write: u64,
        stop_reason: Option<&str>,
    ) {
        self.record_usage_details_target(
            current_call_index(),
            cache_read,
            cache_write,
            stop_reason,
        );
    }

    /// Capture non-terminal usage details for one specific reservation.
    fn record_usage_details_target(
        &self,
        target: Option<usize>,
        cache_read: u64,
        cache_write: u64,
        stop_reason: Option<&str>,
    ) {
        if cache_read == 0 && cache_write == 0 && stop_reason.is_none() {
            return;
        }
        let parallel = parallel_context();
        let mut inner = self.lock();
        let target = target.or_else(|| inner.active_calls.last().copied());
        inner.cache_read_tokens = inner.cache_read_tokens.saturating_add(cache_read);
        inner.cache_write_tokens = inner.cache_write_tokens.saturating_add(cache_write);
        let phase_name = inner.event_phase_name(
            target,
            parallel.as_ref().map(|context| context.phase.as_str()),
        );
        {
            let entry = inner.phase_entry_mut(&phase_name);
            entry.cache_read_tokens = entry.cache_read_tokens.saturating_add(cache_read);
            entry.cache_write_tokens = entry.cache_write_tokens.saturating_add(cache_write);
        }
        if let Some(index) = target {
            if let Some(call) = inner.ledger.get_mut(index) {
                call.cache_read_tokens = call.cache_read_tokens.saturating_add(cache_read);
                call.cache_write_tokens = call.cache_write_tokens.saturating_add(cache_write);
                if let Some(reason) = stop_reason {
                    call.stop_reason = Some(reason.to_string());
                }
            }
        }
    }

    /// Attach a missing-usage reason to one API reservation unless actual usage
    /// was already reported for it. Only a transport failure observed inside
    /// the project-scope API runner task-local context receives the explicit
    /// retry marker used to keep transient retries moving under a token limit.
    fn set_call_usage_reason(&self, index: usize, reason: &str) {
        let project_scoped = project_scope_active();
        let mut inner = self.lock();
        if inner.reported_calls.contains(&index) {
            return;
        }
        if let Some(call) = inner.ledger.get_mut(index) {
            call.usage_reason = Some(reason.to_string());
            call.transient_retry = project_scoped && reason == USAGE_REASON_TRANSPORT_ERROR;
        }
    }

    /// Whether one reservation is still active.
    fn call_is_active(&self, index: usize) -> bool {
        self.lock().active_calls.contains(&index)
    }

    fn set_call_prompt_bytes(&self, index: usize, bytes: u64) {
        let mut inner = self.lock();
        let (phase, previous) = match inner.ledger.get_mut(index) {
            Some(call) => {
                let previous = call.prompt_bytes;
                call.prompt_bytes = bytes;
                (call.phase.clone(), previous)
            }
            None => return,
        };
        let delta = bytes.saturating_sub(previous);
        if delta > 0 {
            inner.prompt_bytes = inner.prompt_bytes.saturating_add(delta);
            let entry = inner.phase_entry_mut(&phase);
            entry.prompt_bytes = entry.prompt_bytes.saturating_add(delta);
        }
    }

    fn finish_call(&self, index: usize, started: bool, elapsed_ms: u64, api_attempt: bool) {
        let mut inner = self.lock();
        let reported = inner.reported_calls.remove(&index);
        inner.active_calls.retain(|active| *active != index);
        let missing = started && !reported;
        let phase = inner.ledger.get(index).map(|call| call.phase.clone());
        if missing {
            inner.missing_usage = inner.missing_usage.saturating_add(1);
            let name = phase.unwrap_or_else(|| {
                if inner.phase.is_empty() {
                    "run".to_string()
                } else {
                    inner.phase.clone()
                }
            });
            let entry = inner.phase_entry_mut(&name);
            entry.missing_usage = entry.missing_usage.saturating_add(1);
        }
        let budget_stop = inner.stop_reason.clone();
        if let Some(call) = inner.ledger.get_mut(index) {
            call.elapsed_ms = elapsed_ms;
            if missing {
                call.missing_usage = true;
                // A provider reservation that ends without an explicit outcome
                // was cancelled or interrupted before reporting usage.
                if api_attempt && call.usage_reason.is_none() {
                    call.usage_reason = Some(USAGE_REASON_INTERRUPTED.to_string());
                    call.transient_retry = false;
                }
                if call.usage_reason.as_deref() != Some(USAGE_REASON_TRANSPORT_ERROR) {
                    call.transient_retry = false;
                }
            } else if reported {
                call.usage_reason = None;
                call.transient_retry = false;
            }
            if call.stop_reason.is_none() {
                if budget_stop.is_some() {
                    call.stop_reason = budget_stop;
                } else if missing {
                    call.stop_reason = Some(STOP_MISSING_USAGE.to_string());
                }
            }
        }
    }

    /// Stop a run whose reported usage exceeded a configured token limit.
    pub(crate) fn finish_usage_check(&self) -> Result<()> {
        let mut inner = self.lock();
        if let Some(max) = inner.limits.max_reported_tokens {
            if inner.reported_tokens > max {
                if inner.stop_reason.is_none() {
                    inner.stop_reason = Some(STOP_MAX_REPORTED_TOKENS.to_string());
                }
                bail!(
                    "Reported token limit exceeded: {} of {max} tokens",
                    inner.reported_tokens
                );
            }
        }
        Ok(())
    }
}

/// Gate for any further work: an existing stop reason or the wall-time limit.
fn alive_gate(inner: &mut Inner) -> Result<()> {
    if let Some(reason) = inner.stop_reason.clone() {
        bail!("Execution stopped: {reason}");
    }
    if let Some(max) = inner.limits.max_seconds {
        let limit_ms = max.saturating_mul(1000);
        let elapsed = inner.elapsed_ms(Instant::now());
        if elapsed >= limit_ms {
            inner.stop_reason = Some(STOP_MAX_SECONDS.to_string());
            bail!("Execution time limit reached: maximum of {max} second(s)");
        }
    }
    Ok(())
}

/// Shared gate for call reservation and preflight checks. Sets a stop reason
/// when a limit blocks progress so the persisted report explains why.
fn call_gate(inner: &mut Inner) -> Result<()> {
    alive_gate(inner)?;
    if let Some(max) = inner.limits.max_agent_calls {
        if inner.calls >= max {
            inner.stop_reason = Some(STOP_MAX_AGENT_CALLS.to_string());
            bail!("Agent call limit reached: maximum of {max} call(s)");
        }
    }
    if let Some(max) = inner.limits.max_reported_tokens {
        if inner.reported_tokens >= max {
            inner.stop_reason = Some(STOP_MAX_REPORTED_TOKENS.to_string());
            bail!(
                "Reported token limit reached: {} of {max} tokens",
                inner.reported_tokens
            );
        }
        // Missing usage means the remaining token budget cannot be verified.
        // Transient API transport failures inside the project-scope API runner
        // context carry an explicit retry marker and may continue; all other
        // missing usage (successful omissions, request failures, interruptions,
        // legacy records and unflagged inherited calls) stays strictly blocked.
        let unverified_missing = inner.unverified_missing_usage();
        if unverified_missing > 0 {
            inner.stop_reason = Some(STOP_MISSING_USAGE.to_string());
            bail!("Cannot verify the remaining token budget because prior usage was not reported");
        }
    }
    Ok(())
}

/// Tracks one reserved agent call. A process that exits without reporting
/// usage marks the call as missing usage when the guard drops.
#[derive(Debug)]
pub(crate) struct CallGuard {
    budget: Budget,
    started: bool,
    started_at: Option<Instant>,
    /// Index of this call in the budget ledger.
    index: usize,
    /// Task-local call index that was active before this reservation, restored
    /// when the guard drops so nested or sequential calls stay isolated.
    previous_call: Option<Option<usize>>,
    /// Whether this reservation is an HTTP API provider attempt. Only API
    /// attempts receive a missing-usage reason on interruption.
    api_attempt: bool,
}

impl CallGuard {
    pub(crate) fn mark_started(&mut self) {
        self.started = true;
        if self.started_at.is_none() {
            self.started_at = Some(Instant::now());
        }
    }

    /// Record the UTF-8 byte count of the prompt written to stdin.
    pub(crate) fn mark_prompt_bytes(&mut self, bytes: u64) {
        self.budget.set_call_prompt_bytes(self.index, bytes);
    }

    /// Mark this reservation as an API provider attempt so cancellation before
    /// an explicit outcome is reported as `interrupted`.
    pub(crate) fn mark_api_attempt(&mut self) {
        self.api_attempt = true;
    }

    /// Record actual usage for this reservation exactly once, including zeros.
    pub(crate) fn record_usage(
        &mut self,
        input: u64,
        output: u64,
        cache_read: u64,
        cache_write: u64,
        stop_reason: Option<&str>,
    ) {
        self.budget.record_usage_target(
            Some(self.index),
            input,
            output,
            cache_read,
            cache_write,
            stop_reason,
        );
    }

    /// Capture cache counters or a stop reason when actual token counts were
    /// not supplied. This does not mark usage as reported.
    pub(crate) fn record_usage_details(
        &mut self,
        cache_read: u64,
        cache_write: u64,
        stop_reason: Option<&str>,
    ) {
        self.budget.record_usage_details_target(
            Some(self.index),
            cache_read,
            cache_write,
            stop_reason,
        );
    }

    /// Attach the reason an API attempt ended without usage. Ignored when
    /// actual usage was already recorded for this reservation.
    pub(crate) fn mark_usage_reason(&mut self, reason: &str) {
        self.budget.set_call_usage_reason(self.index, reason);
    }
}

impl Drop for CallGuard {
    fn drop(&mut self) {
        let elapsed_ms = self
            .started_at
            .map(|started| started.elapsed().as_millis() as u64)
            .unwrap_or(0);
        if let Some(previous) = self.previous_call {
            // Only restore this guard's saved index if it is still current.
            // Overlapping calls may have completed out of order; never clobber
            // another live reservation's task-local index.
            let previous = previous.filter(|index| self.budget.call_is_active(*index));
            let current_index = self.index;
            let _ = CALL_INDEX.try_with(|cell| {
                if cell.get() == Some(current_index) {
                    cell.set(previous);
                }
            });
        }
        self.budget
            .finish_call(self.index, self.started, elapsed_ms, self.api_attempt);
    }
}

struct ScopeGuard {
    budget: Budget,
    completed: bool,
}

impl ScopeGuard {
    fn new(budget: Budget) -> Self {
        Self {
            budget,
            completed: false,
        }
    }

    fn complete(&mut self) {
        self.completed = true;
        self.budget.finish();
    }
}

impl Drop for ScopeGuard {
    fn drop(&mut self) {
        if !self.completed {
            self.budget.stop(STOP_CANCELLED);
            self.budget.finish();
        }
    }
}

/// Fixed identity for one task running inside a parallel scope.
#[derive(Clone, Debug)]
struct ParallelContext {
    profile_id: String,
    phase: String,
    /// Original role when a recovered API teammate executes the request.
    original_profile_id: Option<String>,
}

tokio::task_local! {
    static BUDGET: Budget;
    static PARALLEL: ParallelContext;
    /// Marks tasks running the project-scope API runner path.
    static PROJECT_SCOPE: ();
    /// Ledger index of the call reserved by the current task.
    static CALL_INDEX: Cell<Option<usize>>;
}

fn parallel_context() -> Option<ParallelContext> {
    PARALLEL.try_with(Clone::clone).ok()
}

fn project_scope_active() -> bool {
    PROJECT_SCOPE.try_with(|_| ()).is_ok()
}

/// Mark `future` as running the project-scope API runner path.
///
/// Only calls made inside this context may carry the transient transport retry
/// marker; manual coding and ordinary parallel analysis stay strict.
pub(crate) async fn project_scope<F: std::future::Future>(future: F) -> F::Output {
    PROJECT_SCOPE.scope((), future).await
}

fn current_call_index() -> Option<usize> {
    CALL_INDEX.try_with(|cell| cell.get()).ok().flatten()
}

/// Run `future` inside the parent budget with a fixed profile and phase.
///
/// Spawned tasks do not inherit task-local state, so parallel workers wrap
/// their futures with this function to share the coordinator's budget, keep
/// their ledger attribution isolated and avoid mutating the shared phase.
pub(crate) async fn parallel_scope<F: std::future::Future>(
    parent: Option<Budget>,
    profile_id: String,
    phase: String,
    future: F,
) -> F::Output {
    let context = ParallelContext {
        profile_id,
        phase,
        original_profile_id: None,
    };
    let scoped = PARALLEL.scope(context, CALL_INDEX.scope(Cell::new(None), future));
    match parent {
        Some(budget) => BUDGET.scope(budget, scoped).await,
        None => scoped.await,
    }
}

/// Run one physical API call under a recovered executor while keeping the
/// original task's phase and shared budget.
///
/// The ledger records the actual executor in `profile_id` and the original
/// role in `original_profile_id` so usage can be audited after a recovery.
pub(crate) async fn executor_scope<F: std::future::Future>(
    parent: Option<Budget>,
    profile_id: String,
    original_profile_id: Option<String>,
    future: F,
) -> F::Output {
    let phase = parallel_context()
        .map(|context| context.phase)
        .unwrap_or_default();
    let context = ParallelContext {
        profile_id,
        phase,
        original_profile_id,
    };
    let scoped = PARALLEL.scope(context, CALL_INDEX.scope(Cell::new(None), future));
    match parent {
        Some(budget) => BUDGET.scope(budget, scoped).await,
        None => scoped.await,
    }
}

/// Budget active for the current task, if any.
pub(crate) fn current() -> Option<Budget> {
    BUDGET.try_with(|budget| budget.clone()).ok()
}

pub(crate) fn set_phase(name: &str) {
    if let Some(budget) = current() {
        budget.set_phase(name);
    }
}

pub(crate) fn check_alive() -> Result<()> {
    match current() {
        Some(budget) => budget.check_alive(),
        None => Ok(()),
    }
}

/// Fail early when the next paid agent call would exceed the budget.
pub(crate) fn can_start_call() -> Result<()> {
    match current() {
        Some(budget) => budget.check_call_allowed(),
        None => Ok(()),
    }
}

pub(crate) fn remaining() -> Option<Duration> {
    current().and_then(|budget| budget.remaining())
}

pub(crate) fn stop(reason: &str) {
    if let Some(budget) = current() {
        budget.stop(reason);
    }
}

pub(crate) fn reserve_call() -> Result<Option<CallGuard>> {
    match current() {
        Some(budget) => budget.reserve_call().map(Some),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    #[test]
    fn limits_require_positive_values() {
        assert!(RunLimits {
            max_seconds: Some(0),
            ..Default::default()
        }
        .validate()
        .is_err());
        assert!(RunLimits {
            max_agent_calls: Some(0),
            ..Default::default()
        }
        .validate()
        .is_err());
        assert!(RunLimits {
            max_reported_tokens: Some(0),
            ..Default::default()
        }
        .validate()
        .is_err());
        assert!(RunLimits {
            max_seconds: Some(MAX_SECONDS_LIMIT + 1),
            ..Default::default()
        }
        .validate()
        .is_err());
        assert!(RunLimits {
            max_agent_calls: Some(MAX_AGENT_CALLS_LIMIT + 1),
            ..Default::default()
        }
        .validate()
        .is_err());
        assert!(RunLimits {
            max_reported_tokens: Some(MAX_REPORTED_TOKENS_LIMIT + 1),
            ..Default::default()
        }
        .validate()
        .is_err());
        assert!(RunLimits {
            max_seconds: Some(1),
            max_agent_calls: Some(1),
            max_reported_tokens: Some(1),
        }
        .validate()
        .is_ok());
        assert!(RunLimits::default().validate().is_ok());
    }

    #[test]
    fn limits_and_reports_round_trip_through_json() {
        let limits: RunLimits = serde_json::from_str("{}").unwrap();
        assert_eq!(limits, RunLimits::default());
        let limits: RunLimits =
            serde_json::from_str(r#"{"max_seconds":30,"max_agent_calls":2}"#).unwrap();
        assert_eq!(limits.max_seconds, Some(30));
        assert_eq!(limits.max_agent_calls, Some(2));
        assert_eq!(limits.max_reported_tokens, None);
        assert!(serde_json::from_str::<RunLimits>(r#"{"max_agent_calls":-1}"#).is_err());

        let report = BudgetReport {
            limits,
            elapsed_ms: 12,
            calls: 1,
            reported_tokens: 34,
            missing_usage: 0,
            stop_reason: Some(STOP_MAX_SECONDS.into()),
            phases: vec![PhaseReport {
                phase: "implement".into(),
                elapsed_ms: 12,
                calls: 1,
                reported_tokens: 34,
                missing_usage: 0,
                ..PhaseReport::default()
            }],
            ..BudgetReport::default()
        };
        let json = serde_json::to_string(&report).unwrap();
        let restored: BudgetReport = serde_json::from_str(&json).unwrap();
        assert_eq!(report, restored);
    }

    #[tokio::test]
    async fn scope_records_phases_calls_and_tokens() {
        let budget = Budget::new(RunLimits::default(), None).unwrap();
        assert!(current().is_none());
        let result: Result<()> = budget
            .scope(async {
                assert!(current().is_some());
                set_phase("implement");
                {
                    let mut call = reserve_call()?.expect("budget context");
                    call.mark_started();
                    current().unwrap().record_tokens(3, 4);
                }
                set_phase("review");
                {
                    let mut call = reserve_call()?.expect("budget context");
                    call.mark_started();
                }
                Ok(())
            })
            .await;
        assert!(result.is_ok());
        assert!(current().is_none());
        let report = budget.report();
        assert_eq!(report.calls, 2);
        assert_eq!(report.reported_tokens, 7);
        assert_eq!(report.missing_usage, 1);
        assert!(report.stop_reason.is_none());
        let names: Vec<_> = report.phases.iter().map(|p| p.phase.as_str()).collect();
        assert_eq!(names, ["implement", "review"]);
        assert_eq!(report.phases[0].calls, 1);
        assert_eq!(report.phases[0].reported_tokens, 7);
        assert_eq!(report.phases[0].missing_usage, 0);
        assert_eq!(report.phases[1].calls, 1);
        assert_eq!(report.phases[1].missing_usage, 1);
    }

    #[tokio::test]
    async fn zero_usage_event_is_reported_and_unstarted_call_is_not_missing() {
        let budget = Budget::new(RunLimits::default(), None).unwrap();
        budget
            .scope(async {
                {
                    let mut call = reserve_call()?.expect("budget context");
                    call.mark_started();
                    current().unwrap().record_tokens(0, 0);
                }
                {
                    // A guard dropped before the process starts (for example
                    // when spawning fails) must not count as missing usage.
                    let _call = reserve_call()?.expect("budget context");
                }
                Ok::<_, anyhow::Error>(())
            })
            .await
            .unwrap();
        let report = budget.report();
        assert_eq!(report.calls, 2);
        assert_eq!(report.reported_tokens, 0);
        assert_eq!(report.missing_usage, 0);
    }

    #[tokio::test]
    async fn missing_usage_blocks_next_call_only_when_tokens_are_limited() {
        let budget = Budget::new(
            RunLimits {
                max_reported_tokens: Some(100),
                ..Default::default()
            },
            None,
        )
        .unwrap();
        let result: Result<()> = budget
            .scope(async {
                {
                    let mut call = reserve_call()?.expect("budget context");
                    call.mark_started();
                }
                let err = reserve_call()
                    .expect_err("second call must be blocked")
                    .to_string();
                assert!(err.contains("usage was not reported"), "{err}");
                Ok(())
            })
            .await;
        assert!(result.is_ok());
        let report = budget.report();
        assert_eq!(report.calls, 1);
        assert_eq!(report.missing_usage, 1);
        assert_eq!(report.stop_reason.as_deref(), Some(STOP_MISSING_USAGE));

        let budget = Budget::new(
            RunLimits {
                max_agent_calls: Some(2),
                ..Default::default()
            },
            None,
        )
        .unwrap();
        let result: Result<()> = budget
            .scope(async {
                {
                    let mut call = reserve_call()?.expect("budget context");
                    call.mark_started();
                }
                let _second = reserve_call()?.expect("budget context");
                Ok(())
            })
            .await;
        assert!(result.is_ok());
        let report = budget.report();
        assert_eq!(report.calls, 2);
        assert_eq!(report.missing_usage, 1);
        assert!(report.stop_reason.is_none());
    }

    #[tokio::test]
    async fn prior_usage_is_inherited_and_call_limit_blocks_extra_calls() {
        let prior = BudgetReport {
            limits: RunLimits::default(),
            elapsed_ms: 500,
            calls: 1,
            reported_tokens: 40,
            missing_usage: 0,
            stop_reason: Some(STOP_MAX_AGENT_CALLS.into()),
            phases: vec![PhaseReport {
                phase: "implement".into(),
                elapsed_ms: 500,
                calls: 1,
                reported_tokens: 40,
                missing_usage: 0,
                ..PhaseReport::default()
            }],
            ..BudgetReport::default()
        };
        let budget = Budget::new(
            RunLimits {
                max_agent_calls: Some(2),
                ..Default::default()
            },
            Some(prior),
        )
        .unwrap();
        let result: Result<()> = budget
            .scope(async {
                set_phase("implement");
                {
                    let mut call = reserve_call()?.expect("budget context");
                    call.mark_started();
                    current().unwrap().record_tokens(5, 5);
                }
                let err = reserve_call()
                    .expect_err("third call must be blocked")
                    .to_string();
                assert!(err.contains("call limit"), "{err}");
                Ok(())
            })
            .await;
        assert!(result.is_ok());
        let report = budget.report();
        assert_eq!(report.calls, 2);
        assert_eq!(report.reported_tokens, 50);
        assert_eq!(report.stop_reason.as_deref(), Some(STOP_MAX_AGENT_CALLS));
        assert!(report.elapsed_ms >= 500);
        let phase = report
            .phases
            .iter()
            .find(|p| p.phase == "implement")
            .unwrap();
        assert_eq!(phase.calls, 2);
        assert_eq!(phase.reported_tokens, 50);
        assert!(phase.elapsed_ms >= 500);
    }

    #[tokio::test]
    async fn reported_token_limit_allows_reaching_limit_then_blocks_and_flags_excess() {
        let budget = Budget::new(
            RunLimits {
                max_reported_tokens: Some(10),
                max_agent_calls: Some(5),
                ..Default::default()
            },
            None,
        )
        .unwrap();
        let result: Result<()> = budget
            .scope(async {
                {
                    let mut call = reserve_call()?.expect("budget context");
                    call.mark_started();
                    current().unwrap().record_tokens(6, 4);
                }
                current().unwrap().finish_usage_check()?;
                let err = reserve_call()
                    .expect_err("next call must be blocked")
                    .to_string();
                assert!(err.contains("token limit"), "{err}");
                Ok(())
            })
            .await;
        assert!(result.is_ok());
        let report = budget.report();
        assert_eq!(report.reported_tokens, 10);
        assert_eq!(
            report.stop_reason.as_deref(),
            Some(STOP_MAX_REPORTED_TOKENS)
        );

        let budget = Budget::new(
            RunLimits {
                max_reported_tokens: Some(10),
                ..Default::default()
            },
            None,
        )
        .unwrap();
        let result: Result<()> = budget
            .scope(async {
                {
                    let mut call = reserve_call()?.expect("budget context");
                    call.mark_started();
                    current().unwrap().record_tokens(8, 5);
                }
                let err = current()
                    .unwrap()
                    .finish_usage_check()
                    .expect_err("excess must fail")
                    .to_string();
                assert!(err.contains("exceeded"), "{err}");
                Ok(())
            })
            .await;
        assert!(result.is_ok());
        let report = budget.report();
        assert_eq!(report.reported_tokens, 13);
        assert_eq!(
            report.stop_reason.as_deref(),
            Some(STOP_MAX_REPORTED_TOKENS)
        );
    }

    #[tokio::test]
    async fn expired_time_budget_stops_before_running_work() {
        let prior = BudgetReport {
            elapsed_ms: 1000,
            ..Default::default()
        };
        let budget = Budget::new(
            RunLimits {
                max_seconds: Some(1),
                ..Default::default()
            },
            Some(prior),
        )
        .unwrap();
        let ran = Arc::new(AtomicBool::new(false));
        let flag = ran.clone();
        let result: Result<()> = budget
            .scope(async move {
                flag.store(true, Ordering::SeqCst);
                Ok(())
            })
            .await;
        assert!(result.is_err());
        assert!(!ran.load(Ordering::SeqCst));
        let report = budget.report();
        assert_eq!(report.stop_reason.as_deref(), Some(STOP_MAX_SECONDS));
        assert_eq!(report.elapsed_ms, 1000);
    }

    #[tokio::test]
    async fn scope_timeout_stops_long_work() {
        let budget = Budget::new(
            RunLimits {
                max_seconds: Some(1),
                ..Default::default()
            },
            None,
        )
        .unwrap();
        let started = std::time::Instant::now();
        let result: Result<()> = budget
            .scope(async {
                tokio::time::sleep(Duration::from_secs(30)).await;
                Ok(())
            })
            .await;
        assert!(result.is_err());
        assert!(started.elapsed() < Duration::from_secs(10));
        let report = budget.report();
        assert_eq!(report.stop_reason.as_deref(), Some(STOP_MAX_SECONDS));
        assert!(report.elapsed_ms >= 1000);
    }

    #[tokio::test]
    async fn cancellation_records_stop_reason() {
        let budget = Budget::new(RunLimits::default(), None).unwrap();
        let cancelled = tokio::time::timeout(
            Duration::from_millis(20),
            budget.scope(async {
                tokio::time::sleep(Duration::from_secs(30)).await;
                Ok::<_, anyhow::Error>(())
            }),
        )
        .await;
        assert!(cancelled.is_err());
        assert_eq!(budget.report().stop_reason.as_deref(), Some(STOP_CANCELLED));
    }

    #[tokio::test]
    async fn ledger_tracks_profiles_prompt_bytes_cache_and_missing_usage() {
        let budget = Budget::new(RunLimits::default(), None).unwrap();
        budget.set_profiles("lead-profile", Some("review-profile"));
        budget
            .scope(async {
                set_phase("implement");
                {
                    let mut call = reserve_call()?.expect("budget context");
                    call.mark_started();
                    call.mark_prompt_bytes(12);
                    current()
                        .unwrap()
                        .record_usage(5, 8, 3, 2, Some("end_turn"));
                }
                set_phase("diagnose");
                {
                    let mut call = reserve_call()?.expect("budget context");
                    call.mark_started();
                    call.mark_prompt_bytes(4);
                }
                set_phase("turn-2");
                {
                    let mut call = reserve_call()?.expect("budget context");
                    call.mark_started();
                    current()
                        .unwrap()
                        .record_usage_details(7, 0, Some("max_turns"));
                }
                Ok::<_, anyhow::Error>(())
            })
            .await
            .unwrap();
        let report = budget.report();
        assert_eq!(report.calls, 3);
        // The second call reported no usage at all, and the third only sent
        // cache details without terminal input/output counts. Both count as
        // missing usage even though the third kept its CLI stop reason.
        assert_eq!(report.missing_usage, 2);
        assert_eq!(report.prompt_bytes, 16);
        assert_eq!(report.cache_read_tokens, 10);
        assert_eq!(report.cache_write_tokens, 2);
        assert_eq!(report.reported_tokens, 13);
        assert_eq!(report.ledger.len(), 3);
        let first = &report.ledger[0];
        assert_eq!(first.phase, "implement");
        assert_eq!(first.profile_id, "lead-profile");
        assert_eq!(first.prompt_bytes, 12);
        assert_eq!((first.input_tokens, first.output_tokens), (5, 8));
        assert_eq!((first.cache_read_tokens, first.cache_write_tokens), (3, 2));
        assert!(!first.missing_usage);
        assert_eq!(first.stop_reason.as_deref(), Some("end_turn"));
        let second = &report.ledger[1];
        assert_eq!(second.phase, "diagnose");
        assert_eq!(second.profile_id, "review-profile");
        assert_eq!(second.prompt_bytes, 4);
        assert!(second.missing_usage);
        assert_eq!(second.stop_reason.as_deref(), Some(STOP_MISSING_USAGE));
        let third = &report.ledger[2];
        assert_eq!(third.profile_id, "review-profile");
        assert!(third.missing_usage);
        assert_eq!(third.cache_read_tokens, 7);
        assert_eq!(third.stop_reason.as_deref(), Some("max_turns"));
        let ids: std::collections::HashSet<_> = report
            .ledger
            .iter()
            .map(|call| call.call_id.clone())
            .collect();
        assert_eq!(ids.len(), 3);
    }

    #[tokio::test]
    async fn inherited_ledger_is_kept_and_marked_for_incremental_usage() {
        let parent = Budget::new(RunLimits::default(), None).unwrap();
        parent
            .scope(async {
                set_phase("implement");
                let mut call = reserve_call()?.expect("budget context");
                call.mark_started();
                current().unwrap().record_tokens(2, 3);
                Ok::<_, anyhow::Error>(())
            })
            .await
            .unwrap();
        let prior = parent.report();
        let parent_id = prior.ledger[0].call_id.clone();

        let child = Budget::new(
            RunLimits {
                max_agent_calls: Some(4),
                ..Default::default()
            },
            Some(prior),
        )
        .unwrap();
        child
            .scope(async {
                set_phase("repair");
                let mut call = reserve_call()?.expect("budget context");
                call.mark_started();
                call.mark_prompt_bytes(9);
                current().unwrap().record_usage(4, 6, 1, 0, None);
                Ok::<_, anyhow::Error>(())
            })
            .await
            .unwrap();
        let report = child.report();
        assert_eq!(report.calls, 2);
        assert_eq!(report.ledger.len(), 2);
        assert_eq!(report.inherited_calls, 1);
        assert_eq!(report.ledger[0].call_id, parent_id);
        assert_ne!(report.ledger[1].call_id, parent_id);
        assert_eq!(report.reported_tokens, 15);
        assert_eq!(report.prompt_bytes, 9);
    }

    #[tokio::test]
    async fn legacy_prior_report_starts_a_fresh_ledger_for_new_calls() {
        let prior = BudgetReport {
            calls: 3,
            reported_tokens: 100,
            ..BudgetReport::default()
        };
        let child = Budget::new(RunLimits::default(), Some(prior)).unwrap();
        child
            .scope(async {
                set_phase("repair");
                let mut call = reserve_call()?.expect("budget context");
                call.mark_started();
                current().unwrap().record_tokens(1, 2);
                Ok::<_, anyhow::Error>(())
            })
            .await
            .unwrap();
        let report = child.report();
        assert_eq!(report.calls, 4);
        assert_eq!(report.reported_tokens, 103);
        assert_eq!(report.ledger.len(), 1);
        assert_eq!(report.inherited_calls, 0);
        assert_eq!(report.ledger[0].phase, "repair");
    }

    #[tokio::test]
    async fn timed_out_call_records_the_budget_stop_reason() {
        let budget = Budget::new(
            RunLimits {
                max_seconds: Some(1),
                ..Default::default()
            },
            None,
        )
        .unwrap();
        let result: Result<()> = budget
            .scope(async {
                let mut call = reserve_call()?.expect("budget context");
                call.mark_started();
                tokio::time::sleep(Duration::from_secs(30)).await;
                Ok(())
            })
            .await;
        assert!(result.is_err());
        let report = budget.report();
        assert_eq!(report.stop_reason.as_deref(), Some(STOP_MAX_SECONDS));
        assert_eq!(report.ledger.len(), 1);
        assert!(report.ledger[0].missing_usage);
        assert_eq!(
            report.ledger[0].stop_reason.as_deref(),
            Some(STOP_MAX_SECONDS)
        );
    }

    #[tokio::test]
    async fn parallel_scope_attributes_out_of_order_calls_without_leaks() {
        use tokio::sync::Notify;

        let budget = Budget::new(RunLimits::default(), None).unwrap();
        let ready_a = Arc::new(Notify::new());
        let ready_b = Arc::new(Notify::new());
        let go_a = Arc::new(Notify::new());
        let go_b = Arc::new(Notify::new());
        let scope_budget = budget.clone();
        let (ra, ga, rb, gb) = (ready_a.clone(), go_a.clone(), ready_b.clone(), go_b.clone());
        budget
            .scope(async move {
                let ba = scope_budget.clone();
                let handle_a = tokio::spawn(parallel_scope(
                    Some(ba),
                    "profile-a".to_string(),
                    "alpha".to_string(),
                    async move {
                        let mut call = reserve_call()?.expect("budget");
                        call.mark_started();
                        call.mark_prompt_bytes(10);
                        ra.notify_one();
                        ga.notified().await;
                        current()
                            .unwrap()
                            .record_usage(1, 2, 3, 4, Some("end_turn"));
                        drop(call);
                        Ok::<_, anyhow::Error>(())
                    },
                ));
                ready_a.notified().await;
                let bb = scope_budget.clone();
                let handle_b = tokio::spawn(parallel_scope(
                    Some(bb),
                    "profile-b".to_string(),
                    "beta".to_string(),
                    async move {
                        let mut call = reserve_call()?.expect("budget");
                        call.mark_started();
                        call.mark_prompt_bytes(20);
                        rb.notify_one();
                        gb.notified().await;
                        current().unwrap().record_usage(30, 40, 5, 6, None);
                        drop(call);
                        Ok::<_, anyhow::Error>(())
                    },
                ));
                ready_b.notified().await;
                // A records usage while B is still the most recent reservation.
                go_a.notify_one();
                handle_a.await.unwrap()?;
                go_b.notify_one();
                handle_b.await.unwrap()?;
                Ok::<_, anyhow::Error>(())
            })
            .await
            .unwrap();

        let report = budget.report();
        assert_eq!(report.calls, 2);
        assert_eq!(report.reported_tokens, 73);
        assert_eq!(report.missing_usage, 0);
        assert_eq!(report.prompt_bytes, 30);
        assert_eq!(report.cache_read_tokens, 8);
        assert_eq!(report.cache_write_tokens, 10);
        assert!(report.stop_reason.is_none());
        assert_eq!(report.ledger.len(), 2);

        let first = &report.ledger[0];
        assert_eq!(first.phase, "alpha");
        assert_eq!(first.profile_id, "profile-a");
        assert_eq!(first.prompt_bytes, 10);
        assert_eq!((first.input_tokens, first.output_tokens), (1, 2));
        assert_eq!((first.cache_read_tokens, first.cache_write_tokens), (3, 4));
        assert!(!first.missing_usage);
        assert_eq!(first.stop_reason.as_deref(), Some("end_turn"));

        let second = &report.ledger[1];
        assert_eq!(second.phase, "beta");
        assert_eq!(second.profile_id, "profile-b");
        assert_eq!(second.prompt_bytes, 20);
        assert_eq!((second.input_tokens, second.output_tokens), (30, 40));
        assert_eq!(
            (second.cache_read_tokens, second.cache_write_tokens),
            (5, 6)
        );
        assert!(!second.missing_usage);
        assert!(second.stop_reason.is_none());
        assert_ne!(first.call_id, second.call_id);

        let alpha = report
            .phases
            .iter()
            .find(|phase| phase.phase == "alpha")
            .unwrap();
        assert_eq!(
            (
                alpha.calls,
                alpha.reported_tokens,
                alpha.missing_usage,
                alpha.prompt_bytes,
                alpha.cache_read_tokens,
                alpha.cache_write_tokens,
            ),
            (1, 3, 0, 10, 3, 4)
        );
        let beta = report
            .phases
            .iter()
            .find(|phase| phase.phase == "beta")
            .unwrap();
        assert_eq!(
            (
                beta.calls,
                beta.reported_tokens,
                beta.missing_usage,
                beta.prompt_bytes,
                beta.cache_read_tokens,
                beta.cache_write_tokens,
            ),
            (1, 70, 0, 20, 5, 6)
        );
        assert!(report.phases.iter().all(|phase| phase.phase != "run"));

        let inner = budget.lock();
        assert!(inner.active_calls.is_empty());
        assert!(inner.reported_calls.is_empty());
    }

    #[tokio::test]
    async fn parallel_scope_keeps_shared_phase_for_coordinator() {
        let budget = Budget::new(RunLimits::default(), None).unwrap();
        let scope_budget = budget.clone();
        budget
            .scope(async move {
                set_phase("plan");
                let worker_budget = scope_budget.clone();
                let handle = tokio::spawn(parallel_scope(
                    Some(worker_budget),
                    "worker".to_string(),
                    "worker-phase".to_string(),
                    async move {
                        // A diagnostic phase switch must not leak into the
                        // coordinator's shared phase or the worker ledger.
                        set_phase("diagnose");
                        let mut call = reserve_call()?.expect("budget");
                        call.mark_started();
                        current().unwrap().record_usage(2, 3, 0, 0, None);
                        Ok::<_, anyhow::Error>(())
                    },
                ));
                handle.await.unwrap()?;

                // The coordinator keeps its own phase after the worker ran.
                let mut call = reserve_call()?.expect("budget");
                call.mark_started();
                current().unwrap().record_usage(4, 5, 0, 0, None);
                Ok::<_, anyhow::Error>(())
            })
            .await
            .unwrap();

        let report = budget.report();
        assert_eq!(report.calls, 2);
        assert_eq!(report.reported_tokens, 14);
        assert_eq!(report.ledger[0].phase, "worker-phase");
        assert_eq!(report.ledger[0].profile_id, "worker");
        assert_eq!(
            (
                report.ledger[0].input_tokens,
                report.ledger[0].output_tokens
            ),
            (2, 3)
        );
        assert_eq!(report.ledger[1].phase, "plan");
        assert_eq!(
            (
                report.ledger[1].input_tokens,
                report.ledger[1].output_tokens
            ),
            (4, 5)
        );
        let phases: Vec<_> = report
            .phases
            .iter()
            .map(|phase| phase.phase.as_str())
            .collect();
        assert_eq!(phases, ["plan", "worker-phase"]);
        assert_eq!(report.phases[0].calls, 1);
        assert_eq!(report.phases[0].reported_tokens, 9);
        assert_eq!(report.phases[1].calls, 1);
        assert_eq!(report.phases[1].reported_tokens, 5);
    }

    #[tokio::test]
    async fn parallel_missing_usage_is_tracked_per_call() {
        use tokio::sync::Notify;

        let budget = Budget::new(RunLimits::default(), None).unwrap();
        let ready_a = Arc::new(Notify::new());
        let go_a = Arc::new(Notify::new());
        let scope_budget = budget.clone();
        let (ra, ga) = (ready_a.clone(), go_a.clone());
        budget
            .scope(async move {
                let ba = scope_budget.clone();
                let handle_a = tokio::spawn(parallel_scope(
                    Some(ba),
                    "profile-a".to_string(),
                    "alpha".to_string(),
                    async move {
                        let mut call = reserve_call()?.expect("budget");
                        call.mark_started();
                        ra.notify_one();
                        ga.notified().await;
                        drop(call);
                        Ok::<_, anyhow::Error>(())
                    },
                ));
                ready_a.notified().await;

                let bb = scope_budget.clone();
                let handle_b = tokio::spawn(parallel_scope(
                    Some(bb),
                    "profile-b".to_string(),
                    "beta".to_string(),
                    async move {
                        let mut call = reserve_call()?.expect("budget");
                        call.mark_started();
                        current().unwrap().record_usage(10, 20, 0, 0, None);
                        drop(call);
                        Ok::<_, anyhow::Error>(())
                    },
                ));
                handle_b.await.unwrap()?;
                // B reported usage, but A's own call still has none.
                go_a.notify_one();
                handle_a.await.unwrap()?;
                Ok::<_, anyhow::Error>(())
            })
            .await
            .unwrap();

        let report = budget.report();
        assert_eq!(report.calls, 2);
        assert_eq!(report.reported_tokens, 30);
        assert_eq!(report.missing_usage, 1);
        let first = &report.ledger[0];
        assert_eq!(first.profile_id, "profile-a");
        assert!(first.missing_usage);
        assert_eq!(first.stop_reason.as_deref(), Some(STOP_MISSING_USAGE));
        let second = &report.ledger[1];
        assert_eq!(second.profile_id, "profile-b");
        assert!(!second.missing_usage);
        let alpha = report.phases.iter().find(|p| p.phase == "alpha").unwrap();
        assert_eq!(alpha.missing_usage, 1);
        let beta = report.phases.iter().find(|p| p.phase == "beta").unwrap();
        assert_eq!(beta.missing_usage, 0);
        assert_eq!(beta.reported_tokens, 30);
    }

    #[tokio::test]
    async fn parallel_scope_shares_atomic_call_limit() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::sync::Barrier;

        let budget = Budget::new(
            RunLimits {
                max_agent_calls: Some(2),
                ..Default::default()
            },
            None,
        )
        .unwrap();
        let barrier = Arc::new(Barrier::new(4));
        let successes = Arc::new(AtomicUsize::new(0));
        let failures = Arc::new(AtomicUsize::new(0));
        let scope_budget = budget.clone();
        let (b, ok, fail) = (barrier.clone(), successes.clone(), failures.clone());
        budget
            .scope(async move {
                let mut handles = Vec::new();
                for index in 0..4 {
                    let worker_budget = scope_budget.clone();
                    let barrier = b.clone();
                    let successes = ok.clone();
                    let failures = fail.clone();
                    handles.push(tokio::spawn(parallel_scope(
                        Some(worker_budget),
                        format!("worker-{index}"),
                        "worker".to_string(),
                        async move {
                            barrier.wait().await;
                            match reserve_call() {
                                Ok(Some(mut call)) => {
                                    call.mark_started();
                                    current().unwrap().record_usage(1, 1, 0, 0, None);
                                    successes.fetch_add(1, Ordering::SeqCst);
                                    drop(call);
                                }
                                Ok(None) => {}
                                Err(_) => {
                                    failures.fetch_add(1, Ordering::SeqCst);
                                }
                            }
                            Ok::<_, anyhow::Error>(())
                        },
                    )));
                }
                for handle in handles {
                    handle.await.unwrap()?;
                }
                Ok::<_, anyhow::Error>(())
            })
            .await
            .unwrap();

        assert_eq!(successes.load(Ordering::SeqCst), 2);
        assert_eq!(failures.load(Ordering::SeqCst), 2);
        let report = budget.report();
        assert_eq!(report.calls, 2);
        assert_eq!(report.reported_tokens, 4);
        assert_eq!(report.missing_usage, 0);
        assert_eq!(report.stop_reason.as_deref(), Some(STOP_MAX_AGENT_CALLS));
        assert_eq!(report.ledger.len(), 2);
        let inner = budget.lock();
        assert!(inner.active_calls.is_empty());
        assert!(inner.reported_calls.is_empty());
    }

    #[tokio::test]
    async fn parallel_scope_without_parent_runs_without_budget() {
        let result = parallel_scope(None, "worker".to_string(), "worker".to_string(), async {
            assert!(current().is_none());
            set_phase("diagnose");
            reserve_call().unwrap().is_none()
        })
        .await;
        assert!(result);
    }

    #[tokio::test]
    async fn executor_scope_audits_actual_executor_and_preserves_phase() {
        let budget = Budget::new(RunLimits::default(), None).unwrap();
        let scope_budget = budget.clone();
        budget
            .scope(async move {
                let inner_budget = scope_budget.clone();
                parallel_scope(
                    Some(scope_budget),
                    "w1".to_string(),
                    "worker".to_string(),
                    async move {
                        executor_scope(
                            Some(inner_budget),
                            "w2".to_string(),
                            Some("w1".to_string()),
                            async move {
                                let mut call = reserve_call()?.expect("budget");
                                call.mark_started();
                                current().unwrap().record_tokens(2, 3);
                                Ok::<_, anyhow::Error>(())
                            },
                        )
                        .await
                    },
                )
                .await
            })
            .await
            .unwrap();
        let report = budget.report();
        assert_eq!(report.calls, 1);
        assert_eq!(report.reported_tokens, 5);
        let call = &report.ledger[0];
        assert_eq!(call.phase, "worker");
        assert_eq!(call.profile_id, "w2");
        assert_eq!(call.original_profile_id.as_deref(), Some("w1"));
        let phase = report
            .phases
            .iter()
            .find(|phase| phase.phase == "worker")
            .unwrap();
        assert_eq!(phase.calls, 1);
        assert_eq!(phase.reported_tokens, 5);
    }

    #[tokio::test]
    async fn api_usage_reasons_keep_missing_usage_and_preserve_explicit_zero() {
        let budget = Budget::new(RunLimits::default(), None).unwrap();
        budget
            .scope(async {
                {
                    let mut call = reserve_call()?.expect("budget context");
                    call.mark_started();
                    call.mark_api_attempt();
                    call.mark_usage_reason(USAGE_REASON_TRANSPORT_ERROR);
                }
                {
                    let mut call = reserve_call()?.expect("budget context");
                    call.mark_started();
                    call.mark_api_attempt();
                    call.mark_usage_reason(USAGE_REASON_REQUEST_FAILED);
                }
                {
                    let mut call = reserve_call()?.expect("budget context");
                    call.mark_started();
                    call.mark_api_attempt();
                    call.mark_usage_reason(USAGE_REASON_PROVIDER_OMITTED);
                }
                {
                    let mut call = reserve_call()?.expect("budget context");
                    call.mark_started();
                    call.mark_api_attempt();
                    // Explicit zeros are real reported usage, not missing data.
                    call.record_usage(0, 0, 0, 0, Some("stop"));
                }
                {
                    let mut call = reserve_call()?.expect("budget context");
                    call.mark_started();
                    call.mark_api_attempt();
                    // Dropping an interrupted API attempt must report it.
                }
                Ok::<_, anyhow::Error>(())
            })
            .await
            .unwrap();
        let report = budget.report();
        assert_eq!(report.calls, 5);
        assert_eq!(report.reported_tokens, 0);
        assert_eq!(report.missing_usage, 4);
        assert_eq!(
            report.ledger[0].usage_reason.as_deref(),
            Some(USAGE_REASON_TRANSPORT_ERROR)
        );
        assert_eq!(
            report.ledger[1].usage_reason.as_deref(),
            Some(USAGE_REASON_REQUEST_FAILED)
        );
        assert_eq!(
            report.ledger[2].usage_reason.as_deref(),
            Some(USAGE_REASON_PROVIDER_OMITTED)
        );
        assert!(report.ledger[..3].iter().all(|call| call.missing_usage));
        let zero = &report.ledger[3];
        assert!(!zero.missing_usage);
        assert!(zero.usage_reason.is_none());
        assert_eq!((zero.input_tokens, zero.output_tokens), (0, 0));
        let interrupted = &report.ledger[4];
        assert!(interrupted.missing_usage);
        assert_eq!(
            interrupted.usage_reason.as_deref(),
            Some(USAGE_REASON_INTERRUPTED)
        );
    }

    #[tokio::test]
    async fn overlapping_api_guards_attribute_usage_and_reasons_to_their_own_calls() {
        let budget = Budget::new(RunLimits::default(), None).unwrap();
        budget
            .scope(async {
                let mut first = reserve_call()?.expect("budget context");
                first.mark_started();
                first.mark_api_attempt();
                let mut second = reserve_call()?.expect("budget context");
                second.mark_started();
                second.mark_api_attempt();
                // Record usage on the first call while the second is the most
                // recent reservation in the same task.
                first.record_usage(2, 3, 4, 5, Some("stop"));
                second.mark_usage_reason(USAGE_REASON_PROVIDER_OMITTED);
                drop(second);
                drop(first);
                Ok::<_, anyhow::Error>(())
            })
            .await
            .unwrap();
        let report = budget.report();
        assert_eq!(report.calls, 2);
        assert_eq!(report.reported_tokens, 5);
        assert_eq!(report.missing_usage, 1);
        let first = &report.ledger[0];
        assert_eq!((first.input_tokens, first.output_tokens), (2, 3));
        assert_eq!((first.cache_read_tokens, first.cache_write_tokens), (4, 5));
        assert!(!first.missing_usage);
        assert!(first.usage_reason.is_none());
        let second = &report.ledger[1];
        assert_eq!((second.input_tokens, second.output_tokens), (0, 0));
        assert!(second.missing_usage);
        assert_eq!(
            second.usage_reason.as_deref(),
            Some(USAGE_REASON_PROVIDER_OMITTED)
        );
    }

    #[tokio::test]
    async fn parallel_transport_error_retry_keeps_attempts_and_exact_counts() {
        let budget = Budget::new(
            RunLimits {
                max_reported_tokens: Some(100),
                ..Default::default()
            },
            None,
        )
        .unwrap();
        let scope_budget = budget.clone();
        budget
            .scope(async move {
                parallel_scope(
                    Some(scope_budget),
                    "worker".to_string(),
                    "implement".to_string(),
                    project_scope(async {
                        {
                            let mut call = reserve_call()?.expect("budget context");
                            call.mark_started();
                            call.mark_api_attempt();
                            call.mark_usage_reason(USAGE_REASON_TRANSPORT_ERROR);
                        }
                        {
                            let mut call = reserve_call()?.expect("transient retry must continue");
                            call.mark_started();
                            call.mark_api_attempt();
                            call.record_usage(6, 4, 1, 2, Some("end_turn"));
                        }
                        Ok::<_, anyhow::Error>(())
                    }),
                )
                .await
            })
            .await
            .unwrap();

        let report = budget.report();
        assert_eq!(report.calls, 2);
        assert_eq!(report.reported_tokens, 10);
        assert_eq!(report.missing_usage, 1);
        assert_eq!(report.cache_read_tokens, 1);
        assert_eq!(report.cache_write_tokens, 2);
        assert!(report.stop_reason.is_none());
        assert_eq!(report.ledger.len(), 2);
        let failed = &report.ledger[0];
        assert!(failed.missing_usage);
        assert_eq!(
            failed.usage_reason.as_deref(),
            Some(USAGE_REASON_TRANSPORT_ERROR)
        );
        assert!(failed.transient_retry);
        assert_eq!((failed.input_tokens, failed.output_tokens), (0, 0));
        let retried = &report.ledger[1];
        assert!(!retried.missing_usage);
        assert!(!retried.transient_retry);
        assert!(retried.usage_reason.is_none());
        assert_eq!((retried.input_tokens, retried.output_tokens), (6, 4));
        let phase = report
            .phases
            .iter()
            .find(|phase| phase.phase == "implement")
            .unwrap();
        assert_eq!(phase.calls, 2);
        assert_eq!(phase.reported_tokens, 10);
        assert_eq!(phase.missing_usage, 1);
    }

    #[tokio::test]
    async fn non_parallel_transport_error_is_not_exempted() {
        let budget = Budget::new(
            RunLimits {
                max_reported_tokens: Some(100),
                ..Default::default()
            },
            None,
        )
        .unwrap();
        let result: Result<()> = budget
            .scope(async {
                {
                    let mut call = reserve_call()?.expect("budget context");
                    call.mark_started();
                    call.mark_api_attempt();
                    call.mark_usage_reason(USAGE_REASON_TRANSPORT_ERROR);
                }
                let err = reserve_call()
                    .expect_err("non-parallel transport failure must block")
                    .to_string();
                assert!(err.contains("usage was not reported"), "{err}");
                Ok(())
            })
            .await;
        assert!(result.is_ok());
        let report = budget.report();
        assert_eq!(report.calls, 1);
        assert_eq!(report.missing_usage, 1);
        assert!(report.ledger[0].missing_usage);
        assert!(!report.ledger[0].transient_retry);
        assert_eq!(report.stop_reason.as_deref(), Some(STOP_MISSING_USAGE));
    }

    #[tokio::test]
    async fn ordinary_parallel_transport_error_is_not_exempted() {
        let budget = Budget::new(
            RunLimits {
                max_reported_tokens: Some(100),
                ..Default::default()
            },
            None,
        )
        .unwrap();
        let scope_budget = budget.clone();
        budget
            .scope(async move {
                parallel_scope(
                    Some(scope_budget),
                    "worker".to_string(),
                    "implement".to_string(),
                    async {
                        {
                            let mut call = reserve_call()?.expect("budget context");
                            call.mark_started();
                            call.mark_api_attempt();
                            call.mark_usage_reason(USAGE_REASON_TRANSPORT_ERROR);
                        }
                        let err = reserve_call()
                            .expect_err("ordinary parallel transport failure must block")
                            .to_string();
                        assert!(err.contains("usage was not reported"), "{err}");
                        Ok::<_, anyhow::Error>(())
                    },
                )
                .await
            })
            .await
            .unwrap();
        let report = budget.report();
        assert_eq!(report.calls, 1);
        assert_eq!(report.missing_usage, 1);
        assert!(report.ledger[0].missing_usage);
        assert!(!report.ledger[0].transient_retry);
        assert_eq!(
            report.ledger[0].usage_reason.as_deref(),
            Some(USAGE_REASON_TRANSPORT_ERROR)
        );
        assert_eq!(report.stop_reason.as_deref(), Some(STOP_MISSING_USAGE));
    }

    #[tokio::test]
    async fn parallel_non_transport_and_interrupted_missing_usage_stay_strict() {
        for reason in [
            Some(USAGE_REASON_PROVIDER_OMITTED),
            Some(USAGE_REASON_REQUEST_FAILED),
            None,
        ] {
            let budget = Budget::new(
                RunLimits {
                    max_reported_tokens: Some(100),
                    ..Default::default()
                },
                None,
            )
            .unwrap();
            let scope_budget = budget.clone();
            budget
                .scope(async move {
                    parallel_scope(
                        Some(scope_budget),
                        "worker".to_string(),
                        "implement".to_string(),
                        async move {
                            {
                                let mut call = reserve_call()?.expect("budget context");
                                call.mark_started();
                                call.mark_api_attempt();
                                if let Some(reason) = reason {
                                    call.mark_usage_reason(reason);
                                }
                            }
                            let err = reserve_call()
                                .expect_err("non-transport missing usage must block")
                                .to_string();
                            assert!(err.contains("usage was not reported"), "{err}");
                            Ok::<_, anyhow::Error>(())
                        },
                    )
                    .await
                })
                .await
                .unwrap();
            let report = budget.report();
            assert_eq!(report.calls, 1);
            assert_eq!(report.missing_usage, 1);
            assert_eq!(report.reported_tokens, 0);
            assert!(report.ledger[0].missing_usage);
            assert!(!report.ledger[0].transient_retry);
            let expected = reason.unwrap_or(USAGE_REASON_INTERRUPTED);
            assert_eq!(report.ledger[0].usage_reason.as_deref(), Some(expected));
            assert_eq!(report.stop_reason.as_deref(), Some(STOP_MISSING_USAGE));
        }
    }

    #[tokio::test]
    async fn inherited_transport_retry_allows_retry_and_preserves_prior_ledger() {
        let parent = Budget::new(
            RunLimits {
                max_reported_tokens: Some(100),
                max_agent_calls: Some(5),
                ..Default::default()
            },
            None,
        )
        .unwrap();
        let parent_budget = parent.clone();
        parent
            .scope(async move {
                parallel_scope(
                    Some(parent_budget),
                    "worker".to_string(),
                    "implement".to_string(),
                    project_scope(async {
                        {
                            let mut call = reserve_call()?.expect("budget context");
                            call.mark_started();
                            call.mark_api_attempt();
                            call.mark_usage_reason(USAGE_REASON_TRANSPORT_ERROR);
                        }
                        {
                            let mut call = reserve_call()?.expect("parent transient retry allowed");
                            call.mark_started();
                            call.mark_api_attempt();
                            call.record_usage(3, 4, 0, 0, Some("end_turn"));
                        }
                        Ok::<_, anyhow::Error>(())
                    }),
                )
                .await
            })
            .await
            .unwrap();
        let prior = parent.report();
        assert_eq!(prior.calls, 2);
        assert_eq!(prior.reported_tokens, 7);
        assert_eq!(prior.missing_usage, 1);
        assert!(prior.ledger[0].transient_retry);
        let parent_call_id = prior.ledger[0].call_id.clone();

        let child = Budget::new(
            RunLimits {
                max_reported_tokens: Some(100),
                max_agent_calls: Some(5),
                ..Default::default()
            },
            Some(prior.clone()),
        )
        .unwrap();
        child
            .scope(async {
                let mut call = reserve_call()?.expect("inherited transient retry must continue");
                call.mark_started();
                call.mark_api_attempt();
                call.record_usage(10, 5, 1, 0, Some("end_turn"));
                Ok::<_, anyhow::Error>(())
            })
            .await
            .unwrap();
        let report = child.report();
        assert_eq!(report.calls, 3);
        assert_eq!(report.reported_tokens, 22);
        assert_eq!(report.missing_usage, 1);
        assert_eq!(report.inherited_calls, 2);
        assert_eq!(report.ledger.len(), 3);
        assert_eq!(report.ledger[0].call_id, parent_call_id);
        assert!(report.ledger[0].missing_usage);
        assert!(report.ledger[0].transient_retry);
        assert_eq!(
            report.ledger[0].usage_reason.as_deref(),
            Some(USAGE_REASON_TRANSPORT_ERROR)
        );
        assert!(!report.ledger[1].transient_retry);
        assert!(!report.ledger[2].missing_usage);
        assert!(!report.ledger[2].transient_retry);
        assert_eq!(
            (
                report.ledger[2].input_tokens,
                report.ledger[2].output_tokens
            ),
            (10, 5)
        );
        assert!(report.stop_reason.is_none());
    }

    #[tokio::test]
    async fn inherited_missing_without_transport_flag_still_blocks() {
        let legacy = BudgetReport {
            calls: 1,
            missing_usage: 1,
            ..BudgetReport::default()
        };
        let child = Budget::new(
            RunLimits {
                max_reported_tokens: Some(100),
                ..Default::default()
            },
            Some(legacy),
        )
        .unwrap();
        let result: Result<()> = child
            .scope(async {
                let err = reserve_call()
                    .expect_err("legacy missing usage must block")
                    .to_string();
                assert!(err.contains("usage was not reported"), "{err}");
                Ok(())
            })
            .await;
        assert!(result.is_ok());
        let report = child.report();
        assert_eq!(report.missing_usage, 1);
        assert!(report.ledger.is_empty());
        assert_eq!(report.stop_reason.as_deref(), Some(STOP_MISSING_USAGE));

        // Mixed inherited ledger: one marked transport retry and one unflagged
        // missing entry must remain blocked because one cannot be verified.
        let mixed = BudgetReport {
            calls: 2,
            missing_usage: 2,
            ledger: vec![
                CallRecord {
                    call_id: "transport".into(),
                    phase: "implement".into(),
                    profile_id: "worker".into(),
                    missing_usage: true,
                    usage_reason: Some(USAGE_REASON_TRANSPORT_ERROR.into()),
                    transient_retry: true,
                    ..CallRecord::default()
                },
                CallRecord {
                    call_id: "unknown".into(),
                    phase: "implement".into(),
                    profile_id: "worker".into(),
                    missing_usage: true,
                    ..CallRecord::default()
                },
            ],
            ..BudgetReport::default()
        };
        let child = Budget::new(
            RunLimits {
                max_reported_tokens: Some(100),
                ..Default::default()
            },
            Some(mixed),
        )
        .unwrap();
        let result: Result<()> = child
            .scope(async {
                let err = reserve_call()
                    .expect_err("mixed inherited missing usage must block")
                    .to_string();
                assert!(err.contains("usage was not reported"), "{err}");
                Ok(())
            })
            .await;
        assert!(result.is_ok());
        let report = child.report();
        assert_eq!(report.inherited_calls, 2);
        assert_eq!(report.missing_usage, 2);
        assert!(report.ledger[0].transient_retry);
        assert!(!report.ledger[1].transient_retry);
        assert_eq!(report.stop_reason.as_deref(), Some(STOP_MISSING_USAGE));
    }

    #[tokio::test]
    async fn parallel_transient_retry_respects_token_and_call_cap_boundaries() {
        let budget = Budget::new(
            RunLimits {
                max_reported_tokens: Some(10),
                max_agent_calls: Some(10),
                ..Default::default()
            },
            None,
        )
        .unwrap();
        let scope_budget = budget.clone();
        budget
            .scope(async move {
                parallel_scope(
                    Some(scope_budget),
                    "worker".to_string(),
                    "implement".to_string(),
                    project_scope(async {
                        {
                            let mut call = reserve_call()?.expect("budget context");
                            call.mark_started();
                            call.mark_api_attempt();
                            call.record_usage(6, 3, 0, 0, Some("end_turn"));
                        }
                        {
                            let mut call = reserve_call()?.expect("below token cap");
                            call.mark_started();
                            call.mark_api_attempt();
                            call.mark_usage_reason(USAGE_REASON_TRANSPORT_ERROR);
                        }
                        {
                            let mut call =
                                reserve_call()?.expect("transient retry below token cap");
                            call.mark_started();
                            call.mark_api_attempt();
                            call.record_usage(1, 0, 0, 0, Some("end_turn"));
                        }
                        let err = reserve_call()
                            .expect_err("exact reported token cap must block")
                            .to_string();
                        assert!(err.contains("token limit"), "{err}");
                        Ok::<_, anyhow::Error>(())
                    }),
                )
                .await
            })
            .await
            .unwrap();
        let report = budget.report();
        assert_eq!(report.calls, 3);
        assert_eq!(report.reported_tokens, 10);
        assert_eq!(report.missing_usage, 1);
        assert!(report.ledger[1].transient_retry);
        assert_eq!(
            report.stop_reason.as_deref(),
            Some(STOP_MAX_REPORTED_TOKENS)
        );

        let budget = Budget::new(
            RunLimits {
                max_reported_tokens: Some(100),
                max_agent_calls: Some(2),
                ..Default::default()
            },
            None,
        )
        .unwrap();
        let scope_budget = budget.clone();
        budget
            .scope(async move {
                parallel_scope(
                    Some(scope_budget),
                    "worker".to_string(),
                    "implement".to_string(),
                    project_scope(async {
                        {
                            let mut call = reserve_call()?.expect("budget context");
                            call.mark_started();
                            call.mark_api_attempt();
                            call.mark_usage_reason(USAGE_REASON_TRANSPORT_ERROR);
                        }
                        {
                            let mut call = reserve_call()?.expect("transient retry under call cap");
                            call.mark_started();
                            call.mark_api_attempt();
                            call.record_usage(2, 3, 0, 0, Some("end_turn"));
                        }
                        let err = reserve_call()
                            .expect_err("call cap must block transient retries")
                            .to_string();
                        assert!(err.contains("call limit"), "{err}");
                        Ok::<_, anyhow::Error>(())
                    }),
                )
                .await
            })
            .await
            .unwrap();
        let report = budget.report();
        assert_eq!(report.calls, 2);
        assert_eq!(report.reported_tokens, 5);
        assert_eq!(report.missing_usage, 1);
        assert!(report.ledger[0].transient_retry);
        assert_eq!(report.stop_reason.as_deref(), Some(STOP_MAX_AGENT_CALLS));

        let prior = BudgetReport {
            elapsed_ms: 1000,
            calls: 1,
            missing_usage: 1,
            ledger: vec![CallRecord {
                call_id: "transport".into(),
                phase: "implement".into(),
                profile_id: "worker".into(),
                missing_usage: true,
                usage_reason: Some(USAGE_REASON_TRANSPORT_ERROR.into()),
                transient_retry: true,
                ..CallRecord::default()
            }],
            ..BudgetReport::default()
        };
        let budget = Budget::new(
            RunLimits {
                max_seconds: Some(1),
                max_reported_tokens: Some(100),
                ..Default::default()
            },
            Some(prior),
        )
        .unwrap();
        let result: Result<()> = budget.scope(async { Ok::<_, anyhow::Error>(()) }).await;
        assert!(result.is_err());
        let report = budget.report();
        assert_eq!(report.stop_reason.as_deref(), Some(STOP_MAX_SECONDS));
        assert_eq!(report.reported_tokens, 0);
    }

    #[test]
    fn transient_retry_flag_round_trips_and_defaults_false() {
        let flagged = CallRecord {
            call_id: "transport".into(),
            phase: "implement".into(),
            profile_id: "worker".into(),
            missing_usage: true,
            usage_reason: Some(USAGE_REASON_TRANSPORT_ERROR.into()),
            transient_retry: true,
            ..CallRecord::default()
        };
        let json = serde_json::to_string(&flagged).unwrap();
        let restored: CallRecord = serde_json::from_str(&json).unwrap();
        assert_eq!(restored, flagged);

        let legacy = serde_json::json!({
            "call_id": "legacy",
            "missing_usage": true,
            "usage_reason": USAGE_REASON_TRANSPORT_ERROR
        });
        let legacy: CallRecord = serde_json::from_value(legacy).unwrap();
        assert!(legacy.missing_usage);
        assert!(!legacy.transient_retry);
    }

    #[test]
    fn legacy_call_records_without_usage_reason_deserialize_as_unknown() {
        let old = serde_json::json!({
            "call_id": "legacy",
            "phase": "implement",
            "profile_id": "lead",
            "prompt_bytes": 10,
            "elapsed_ms": 20,
            "input_tokens": 0,
            "output_tokens": 0,
            "missing_usage": true,
            "stop_reason": "missing_usage"
        });
        let call: CallRecord = serde_json::from_value(old).unwrap();
        assert!(call.missing_usage);
        assert!(call.usage_reason.is_none());
        assert!(!call.transient_retry);
        assert_eq!(call.call_id, "legacy");
    }
}
