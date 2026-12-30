//! Per-session usage detail endpoint for P0-04.
//!
//! New records expose the per-call ledger of this session without inherited
//! handoff calls. Legacy records without a ledger return their last cumulative
//! snapshot instead of adding parent and child totals together.

use axum::extract::{Path as AxumPath, State};
use axum::Json;
use serde::Serialize;

use super::{ApiError, DesktopState, SessionRecord};
use crate::runtime::budget::CallRecord;

/// Response of `GET /api/sessions/{id}/usage`.
#[derive(Debug, Clone, Serialize)]
pub struct UsageResponse {
    pub calls: Vec<CallRecord>,
    pub total_tokens: u64,
    pub missing_usage: u64,
    pub prompt_bytes: u64,
    pub legacy: bool,
}

/// Build the usage payload for one session record.
///
/// A child session reports only the calls it added itself, matching the
/// incremental budget semantics. Legacy records that only have cumulative
/// counters report that snapshot with `legacy: true` and no call entries.
fn usage_for(record: &SessionRecord) -> UsageResponse {
    let budget = record.budget.as_ref();
    let ledger = budget.map(|report| report.ledger.as_slice()).unwrap_or(&[]);
    let legacy = match budget {
        Some(report) => report.ledger.is_empty() && report.calls > 0,
        None => record.usage.is_some(),
    };
    if legacy {
        let (total_tokens, missing_usage, prompt_bytes) = match budget {
            Some(report) => (
                report.reported_tokens,
                report.missing_usage as u64,
                report.prompt_bytes,
            ),
            None => (
                record
                    .usage
                    .map(|[input, output]| input.saturating_add(output))
                    .unwrap_or(0),
                0,
                0,
            ),
        };
        return UsageResponse {
            calls: Vec::new(),
            total_tokens,
            missing_usage,
            prompt_bytes,
            legacy: true,
        };
    }
    let inherited = budget
        .map(|report| report.inherited_calls as usize)
        .unwrap_or(0)
        .min(ledger.len());
    let calls = ledger[inherited..].to_vec();
    let total_tokens = calls.iter().fold(0_u64, |total, call| {
        total.saturating_add(call.input_tokens.saturating_add(call.output_tokens))
    });
    let missing_usage = calls.iter().filter(|call| call.missing_usage).count() as u64;
    let prompt_bytes = calls
        .iter()
        .fold(0_u64, |total, call| total.saturating_add(call.prompt_bytes));
    UsageResponse {
        calls,
        total_tokens,
        missing_usage,
        prompt_bytes,
        legacy: false,
    }
}

/// `GET /api/sessions/{id}/usage`: read-only call ledger and coverage.
pub(crate) async fn get(
    State(state): State<DesktopState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<UsageResponse>, ApiError> {
    let record = state
        .sessions
        .get(&id)
        .ok_or_else(|| ApiError::not_found("session not found"))?;
    Ok(Json(usage_for(&record)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::budget::{BudgetReport, CallRecord};

    fn record(budget: Option<BudgetReport>, usage: Option<[u64; 2]>) -> SessionRecord {
        SessionRecord {
            id: "s".into(),
            task: "task".into(),
            status: super::super::SessionStatus::Completed,
            created_at_ms: 1,
            updated_at_ms: 2,
            workspace: "workspace".into(),
            run_dir: None,
            transcript_path: None,
            output: None,
            error: None,
            lead_agent: "claude".into(),
            peer_review: false,
            events: Vec::new(),
            references: Vec::new(),
            parent_id: None,
            live: String::new(),
            assignment: None,
            delivery: None,
            usage,
            isolate: false,
            budget,
            purpose: None,
            candidate_id: "candidate".into(),
            implementer_id: "lead".into(),
            idempotency_key: None,
            steerable: false,
        }
    }

    fn call(
        id: &str,
        input: u64,
        output: u64,
        prompt: u64,
        missing: bool,
        stop: Option<&str>,
    ) -> CallRecord {
        CallRecord {
            call_id: id.into(),
            phase: "implement".into(),
            profile_id: "lead".into(),
            prompt_bytes: prompt,
            elapsed_ms: 10,
            input_tokens: input,
            output_tokens: output,
            missing_usage: missing,
            cache_read_tokens: 1,
            cache_write_tokens: 2,
            stop_reason: stop.map(str::to_string),
        }
    }

    #[test]
    fn new_session_reports_only_its_own_calls_and_full_fields() {
        let budget = BudgetReport {
            calls: 3,
            reported_tokens: 20,
            missing_usage: 1,
            prompt_bytes: 18,
            ledger: vec![
                call("parent", 5, 5, 8, false, Some("end_turn")),
                call("child-a", 3, 4, 6, false, Some("end_turn")),
                call("child-b", 0, 0, 4, true, Some("max_seconds")),
            ],
            inherited_calls: 1,
            ..BudgetReport::default()
        };
        let response = usage_for(&record(Some(budget), None));
        assert!(!response.legacy);
        assert_eq!(response.calls.len(), 2);
        assert_eq!(response.calls[0].call_id, "child-a");
        assert_eq!(response.total_tokens, 7);
        assert_eq!(response.missing_usage, 1);
        assert_eq!(response.prompt_bytes, 10);

        let value = serde_json::to_value(&response).unwrap();
        assert_eq!(value["total_tokens"], 7);
        assert_eq!(value["missing_usage"], 1);
        assert_eq!(value["prompt_bytes"], 10);
        assert_eq!(value["legacy"], false);
        for key in [
            "call_id",
            "phase",
            "profile_id",
            "prompt_bytes",
            "elapsed_ms",
            "input_tokens",
            "output_tokens",
            "missing_usage",
            "cache_read_tokens",
            "cache_write_tokens",
            "stop_reason",
        ] {
            assert!(value["calls"][0].get(key).is_some(), "missing {key}");
        }
        assert_eq!(value["calls"][0]["stop_reason"], "end_turn");
        assert!(value["calls"][1]["stop_reason"].is_string());
    }

    #[test]
    fn legacy_budget_report_uses_last_cumulative_snapshot() {
        let budget = BudgetReport {
            calls: 2,
            reported_tokens: 90,
            missing_usage: 1,
            prompt_bytes: 12,
            ..BudgetReport::default()
        };
        let response = usage_for(&record(Some(budget), Some([4, 6])));
        assert!(response.legacy);
        assert!(response.calls.is_empty());
        assert_eq!(response.total_tokens, 90);
        assert_eq!(response.missing_usage, 1);
        assert_eq!(response.prompt_bytes, 12);
    }

    #[test]
    fn legacy_usage_counters_are_a_snapshot_without_call_details() {
        let response = usage_for(&record(None, Some([11, 22])));
        assert!(response.legacy);
        assert!(response.calls.is_empty());
        assert_eq!(response.total_tokens, 33);
        assert_eq!(response.missing_usage, 0);
        assert_eq!(response.prompt_bytes, 0);
    }

    #[test]
    fn empty_new_report_is_not_legacy() {
        let response = usage_for(&record(Some(BudgetReport::default()), None));
        assert!(!response.legacy);
        assert!(response.calls.is_empty());
        assert_eq!(response.total_tokens, 0);
        assert_eq!(response.missing_usage, 0);
        assert_eq!(response.prompt_bytes, 0);
    }
}
