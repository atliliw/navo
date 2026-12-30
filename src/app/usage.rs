//! Per-session usage detail endpoint for P0-04.
//!
//! New records expose the per-call ledger of this session without inherited
//! handoff calls. Legacy records without a ledger return their last cumulative
//! snapshot instead of adding parent and child totals together.

use axum::extract::{Path as AxumPath, State};
use axum::Json;
use serde::Serialize;

use super::{ApiError, DesktopState, SessionRecord};
use crate::runtime::budget::{
    CallRecord, USAGE_REASON_INTERRUPTED, USAGE_REASON_REQUEST_FAILED, USAGE_REASON_TRANSPORT_ERROR,
};

/// Response of `GET /api/sessions/{id}/usage`.
#[derive(Debug, Clone, Serialize)]
pub struct UsageResponse {
    pub calls: Vec<CallRecord>,
    pub total_tokens: u64,
    pub missing_usage: u64,
    /// Missing API attempts that failed without usage (transport or request errors).
    pub failed_without_usage: u64,
    /// Missing API attempts that were interrupted before reporting usage.
    pub interrupted_without_usage: u64,
    /// Attempts whose successful reply omitted usage, plus unknown legacy
    /// missing-usage counts that have no per-call reason.
    pub unreported_usage: u64,
    pub prompt_bytes: u64,
    pub legacy: bool,
}

/// Whether a missing-usage reason identifies a failed attempt.
fn is_failed_usage_reason(reason: Option<&str>) -> bool {
    matches!(
        reason,
        Some(value)
            if value == USAGE_REASON_TRANSPORT_ERROR
                || value == USAGE_REASON_REQUEST_FAILED
    )
}

/// Whether a missing-usage reason identifies an interrupted attempt.
fn is_interrupted_usage_reason(reason: Option<&str>) -> bool {
    reason == Some(USAGE_REASON_INTERRUPTED)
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
            failed_without_usage: 0,
            interrupted_without_usage: 0,
            // Legacy reports have no per-call reasons, so every missing count
            // remains unknown and is exposed as unreported usage.
            unreported_usage: missing_usage,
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
    let mut missing_usage = 0_u64;
    let mut failed_without_usage = 0_u64;
    let mut interrupted_without_usage = 0_u64;
    let mut unreported_usage = 0_u64;
    for call in &calls {
        if !call.missing_usage {
            continue;
        }
        missing_usage = missing_usage.saturating_add(1);
        if is_failed_usage_reason(call.usage_reason.as_deref()) {
            failed_without_usage = failed_without_usage.saturating_add(1);
        } else if is_interrupted_usage_reason(call.usage_reason.as_deref()) {
            // Interrupted attempts are tracked separately from request failures.
            interrupted_without_usage = interrupted_without_usage.saturating_add(1);
        } else {
            // Provider omissions and unknown legacy missing usage both mean
            // the reply did not report stats.
            unreported_usage = unreported_usage.saturating_add(1);
        }
    }
    let prompt_bytes = calls
        .iter()
        .fold(0_u64, |total, call| total.saturating_add(call.prompt_bytes));
    UsageResponse {
        calls,
        total_tokens,
        missing_usage,
        failed_without_usage,
        interrupted_without_usage,
        unreported_usage,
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
            original_profile_id: None,
            prompt_bytes: prompt,
            elapsed_ms: 10,
            input_tokens: input,
            output_tokens: output,
            missing_usage: missing,
            usage_reason: None,
            transient_retry: false,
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
        assert_eq!(response.failed_without_usage, 0);
        assert_eq!(response.interrupted_without_usage, 0);
        assert_eq!(response.unreported_usage, 1);
        assert_eq!(response.prompt_bytes, 10);

        let value = serde_json::to_value(&response).unwrap();
        assert_eq!(value["total_tokens"], 7);
        assert_eq!(value["missing_usage"], 1);
        assert_eq!(value["failed_without_usage"], 0);
        assert_eq!(value["interrupted_without_usage"], 0);
        assert_eq!(value["unreported_usage"], 1);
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
        assert_eq!(response.failed_without_usage, 0);
        assert_eq!(response.interrupted_without_usage, 0);
        assert_eq!(response.unreported_usage, 1);
        assert_eq!(response.prompt_bytes, 12);
    }

    #[test]
    fn legacy_usage_counters_are_a_snapshot_without_call_details() {
        let response = usage_for(&record(None, Some([11, 22])));
        assert!(response.legacy);
        assert!(response.calls.is_empty());
        assert_eq!(response.total_tokens, 33);
        assert_eq!(response.missing_usage, 0);
        assert_eq!(response.failed_without_usage, 0);
        assert_eq!(response.interrupted_without_usage, 0);
        assert_eq!(response.unreported_usage, 0);
        assert_eq!(response.prompt_bytes, 0);
    }

    #[test]
    fn empty_new_report_is_not_legacy() {
        let response = usage_for(&record(Some(BudgetReport::default()), None));
        assert!(!response.legacy);
        assert!(response.calls.is_empty());
        assert_eq!(response.total_tokens, 0);
        assert_eq!(response.missing_usage, 0);
        assert_eq!(response.failed_without_usage, 0);
        assert_eq!(response.interrupted_without_usage, 0);
        assert_eq!(response.unreported_usage, 0);
        assert_eq!(response.prompt_bytes, 0);
    }

    #[test]
    fn usage_reason_and_missing_category_counters_are_reported_per_call() {
        let mut transport = call("transport", 0, 0, 1, true, None);
        transport.usage_reason = Some("transport_error".into());
        let mut request_failed = call("request-failed", 0, 0, 1, true, None);
        request_failed.usage_reason = Some("request_failed".into());
        let mut interrupted = call("interrupted", 0, 0, 1, true, None);
        interrupted.usage_reason = Some("interrupted".into());
        let mut omitted = call("omitted", 0, 0, 1, true, Some("stop"));
        omitted.usage_reason = Some("provider_omitted".into());
        let unknown = call("legacy-unknown", 0, 0, 1, true, None);
        let inherited = {
            let mut call = call("inherited", 0, 0, 1, true, None);
            call.usage_reason = Some("transport_error".into());
            call
        };
        let budget = BudgetReport {
            calls: 7,
            reported_tokens: 3,
            missing_usage: 5,
            prompt_bytes: 16,
            ledger: vec![
                inherited,
                call("reported", 1, 2, 1, false, Some("stop")),
                transport,
                request_failed,
                interrupted,
                omitted,
                unknown,
            ],
            inherited_calls: 1,
            ..BudgetReport::default()
        };
        let response = usage_for(&record(Some(budget), None));
        assert!(!response.legacy);
        assert_eq!(response.calls.len(), 6);
        assert_eq!(response.total_tokens, 3);
        assert_eq!(response.missing_usage, 5);
        assert_eq!(response.failed_without_usage, 2);
        assert_eq!(response.interrupted_without_usage, 1);
        assert_eq!(response.unreported_usage, 2);
        let value = serde_json::to_value(&response).unwrap();
        assert_eq!(value["failed_without_usage"], 2);
        assert_eq!(value["interrupted_without_usage"], 1);
        assert_eq!(value["unreported_usage"], 2);
        assert!(value["calls"][0].get("usage_reason").is_none());
        assert_eq!(value["calls"][0]["missing_usage"], false);
        assert_eq!(value["calls"][1]["usage_reason"], "transport_error");
        assert_eq!(value["calls"][2]["usage_reason"], "request_failed");
        assert_eq!(value["calls"][3]["usage_reason"], "interrupted");
        assert_eq!(value["calls"][4]["usage_reason"], "provider_omitted");
        assert!(value["calls"][5].get("usage_reason").is_none());
        assert_eq!(value["calls"][5]["missing_usage"], true);
    }

    #[test]
    fn older_call_records_without_reason_remain_unknown_unreported_usage() {
        let older = serde_json::json!({
            "call_id": "old",
            "phase": "implement",
            "profile_id": "lead",
            "prompt_bytes": 4,
            "elapsed_ms": 9,
            "input_tokens": 0,
            "output_tokens": 0,
            "missing_usage": true,
            "stop_reason": "missing_usage"
        });
        let restored: CallRecord = serde_json::from_value(older).unwrap();
        assert!(restored.missing_usage);
        assert!(restored.usage_reason.is_none());
        let budget = BudgetReport {
            calls: 1,
            missing_usage: 1,
            ledger: vec![restored],
            ..BudgetReport::default()
        };
        let response = usage_for(&record(Some(budget), None));
        assert_eq!(response.missing_usage, 1);
        assert_eq!(response.failed_without_usage, 0);
        assert_eq!(response.interrupted_without_usage, 0);
        assert_eq!(response.unreported_usage, 1);
        let value = serde_json::to_value(&response).unwrap();
        assert!(value["calls"][0].get("usage_reason").is_none());
    }
}
