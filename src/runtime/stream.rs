//! Translate the two CLI event formats into progress, final text and usage.
//! Stream deltas are for the UI only. Counting or concatenating them with the
//! terminal event would duplicate both tokens and answer text.

use super::{METER, PROGRESS};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};

const MAX_TOOL_BYTES: usize = 64 * 1024;

fn first_u64(value: &Value, keys: &[&str]) -> u64 {
    keys.iter()
        .find_map(|key| value[*key].as_u64())
        .unwrap_or(0)
}

/// Return a non-empty scalar terminal-event identifier. Claude result events
/// use `uuid` or `event_id`; Codex completed turns may use `turn_id`.
fn terminal_event_id(event: &Value) -> Option<String> {
    ["uuid", "event_id", "turn_id"]
        .iter()
        .find_map(|key| match &event[*key] {
            Value::String(id) if !id.is_empty() => Some(id.clone()),
            Value::Number(id) => Some(id.to_string()),
            _ => None,
        })
}

fn report(text: &str) {
    let _ = PROGRESS.try_with(|f| f(text));
}

/// Shell assignments, quoted paths and command arguments can contain secrets.
/// Only display a simple executable name when no human label is available.
fn executable(command: &str) -> Option<&str> {
    let name = command.split_whitespace().next()?;
    name.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        .then_some(name)
}

fn report_tool(name: &str, args: &Value) {
    let detail = args["description"]
        .as_str()
        .or_else(|| args["file_path"].as_str())
        .or_else(|| match name {
            "Bash" | "command_execution" => executable(args["command"].as_str()?),
            _ => None,
        });
    let label = detail
        .map(|s| {
            let text: String = s.chars().take(120).collect();
            format!("  ·  {}", text.replace(['\n', '\r'], " "))
        })
        .unwrap_or_default();
    report(&format!("\n› {name}{label}\n"));
}

struct PendingTool {
    name: String,
    // None means a fragment exceeded the limit. Never parse discontinuous JSON.
    input: Option<String>,
}

impl PendingTool {
    fn push(&mut self, fragment: &str) {
        if let Some(buf) = &mut self.input {
            if buf.len() + fragment.len() > MAX_TOOL_BYTES {
                self.input = None;
            } else {
                buf.push_str(fragment);
            }
        }
    }

    fn finish(self) {
        let args = self
            .input
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(Value::Null);
        report_tool(&self.name, &args);
    }
}

#[derive(Default)]
struct Output {
    answer: String,
    tools: HashMap<u64, PendingTool>,
    /// Terminal events already metered, keyed by event kind and CLI ID.
    seen_terminal_ids: HashSet<String>,
    /// Last unidentified terminal event, used to ignore back-to-back replays
    /// until a new Codex turn begins.
    last_unidentified_terminal: Option<Value>,
}

impl Output {
    /// Return true when a terminal usage event is a replay that was already
    /// accounted for. Distinct identifiers always count as distinct events.
    fn is_replay(&mut self, kind: &str, event: &Value) -> bool {
        if let Some(id) = terminal_event_id(event) {
            self.last_unidentified_terminal = None;
            return !self.seen_terminal_ids.insert(format!("{kind}:{id}"));
        }
        if self.last_unidentified_terminal.as_ref() == Some(event) {
            return true;
        }
        self.last_unidentified_terminal = Some(event.clone());
        false
    }

    fn accept(&mut self, event: &Value) {
        let kind = event["type"].as_str().unwrap_or_default();
        if kind == "turn.started" {
            // Identical usage in a new Codex turn is legitimate even when the
            // events carry no identifiers.
            self.last_unidentified_terminal = None;
        }
        if matches!(kind, "result" | "turn.completed") && !self.is_replay(kind, event) {
            // Only terminal usage events are counted; stream deltas are not.
            // Both CLIs report incremental input/output counts per terminal
            // event. Cache counters are recorded separately without changing
            // input/output totals: Codex includes cached input inside
            // input_tokens, and Claude reports cache tokens separately. A
            // reported zero still calls the meter, while a missing or
            // malformed usage object does not, so the budget can distinguish
            // reported zero from missing data.
            let usage = &event["usage"];
            let cache_read = first_u64(
                usage,
                &[
                    "cache_read_input_tokens",
                    "cache_read_tokens",
                    "cached_input_tokens",
                ],
            );
            let cache_write = first_u64(
                usage,
                &[
                    "cache_creation_input_tokens",
                    "cache_write_tokens",
                    "cache_creation_tokens",
                ],
            );
            let stop_reason = event["stop_reason"]
                .as_str()
                .or_else(|| usage["stop_reason"].as_str())
                .filter(|reason| !reason.is_empty());
            if let (Some(input), Some(output)) = (
                usage["input_tokens"].as_u64(),
                usage["output_tokens"].as_u64(),
            ) {
                let _ = METER.try_with(|meter| meter(input, output));
                // Record the same terminal event against the active run
                // budget. The budget counts events, so this call also marks
                // the reserved CallGuard as having reported usage.
                if let Some(budget) = super::budget::current() {
                    budget.record_usage(input, output, cache_read, cache_write, stop_reason);
                }
            } else if let Some(budget) = super::budget::current() {
                budget.record_usage_details(cache_read, cache_write, stop_reason);
            }
        }
        match kind {
            "stream_event" => self.claude_block(&event["event"]),
            "result" => {
                if let Some(text) = event["result"].as_str() {
                    self.answer = text.to_owned();
                }
            }
            "item.started" => {
                if let Some(name) = event["item"]["type"].as_str().filter(|s| *s != "reasoning") {
                    report_tool(name, &event["item"]);
                }
            }
            "item.completed" if event["item"]["type"] == "agent_message" => {
                if let Some(text) = event["item"]["text"].as_str() {
                    report(text);
                    self.answer = text.to_owned();
                }
            }
            "error" => {
                if let Some(message) = event["message"].as_str() {
                    report(message);
                }
            }
            _ => {}
        }
    }

    fn claude_block(&mut self, block: &Value) {
        if let Some(text) = block["delta"]["text"].as_str() {
            report(text);
        }
        // Tool blocks can interleave. Emit the name and detail together on
        // completion so one tool's arguments never label another tool.
        let Some(index) = block["index"].as_u64() else {
            return;
        };
        if let Some(name) = block["content_block"]["name"].as_str() {
            self.tools.insert(
                index,
                PendingTool {
                    name: name.into(),
                    input: Some(String::new()),
                },
            );
        }
        if let (Some(tool), Some(part)) = (
            self.tools.get_mut(&index),
            block["delta"]["partial_json"].as_str(),
        ) {
            tool.push(part);
        }
        if block["type"] == "content_block_stop" {
            if let Some(tool) = self.tools.remove(&index) {
                tool.finish();
            }
        }
    }
}

pub(crate) async fn read_output(
    reader: impl AsyncRead + Unpin,
    structured: bool,
) -> std::io::Result<String> {
    let mut lines = BufReader::new(reader).lines();
    let mut output = Output::default();
    while let Some(mut line) = lines.next_line().await? {
        if !structured {
            line.push('\n');
            output.answer.push_str(&line);
            report(&line);
        } else if let Ok(event) = serde_json::from_str(&line) {
            output.accept(&event);
        }
    }
    Ok(output.answer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::budget::{Budget, RunLimits};
    use std::sync::{Arc, Mutex};

    async fn run_metered(
        data: &[u8],
        limits: RunLimits,
    ) -> (Vec<(u64, u64)>, crate::runtime::budget::BudgetReport) {
        let budget = Budget::new(limits, None).unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let sink = calls.clone();
        let meter: crate::runtime::Meter =
            Arc::new(move |input, output| sink.lock().unwrap().push((input, output)));
        budget
            .scope(async move {
                let mut call =
                    super::super::budget::reserve_call()?.expect("active budget context");
                call.mark_started();
                crate::runtime::METER
                    .scope(meter, read_output(data, true))
                    .await
                    .unwrap();
                Ok::<_, anyhow::Error>(())
            })
            .await
            .unwrap();
        let report = budget.report();
        let calls = calls.lock().unwrap().clone();
        (calls, report)
    }

    #[tokio::test]
    async fn terminal_usage_is_recorded_in_the_active_budget() {
        let data = br#"{"type":"result","usage":{"input_tokens":5,"output_tokens":8}}"#;
        let budget = Budget::new(RunLimits::default(), None).unwrap();
        let meter: crate::runtime::Meter = Arc::new(|_, _| {});
        budget
            .scope(async move {
                let mut call =
                    super::super::budget::reserve_call()?.expect("active budget context");
                call.mark_started();
                crate::runtime::METER
                    .scope(meter, read_output(&data[..], true))
                    .await
                    .unwrap();
                Ok::<_, anyhow::Error>(())
            })
            .await
            .unwrap();
        let report = budget.report();
        assert_eq!(report.calls, 1);
        assert_eq!(report.reported_tokens, 13);
        assert_eq!(report.missing_usage, 0);
    }

    #[tokio::test]
    async fn terminal_usage_records_cache_counters_and_stop_reason_in_ledger() {
        let data = br#"{"type":"result","result":"done","stop_reason":"end_turn","usage":{"input_tokens":5,"output_tokens":8,"cache_read_input_tokens":2,"cache_creation_input_tokens":1}}"#;
        let budget = Budget::new(RunLimits::default(), None).unwrap();
        budget.set_profiles("lead", Some("reviewer"));
        let meter: crate::runtime::Meter = Arc::new(|_, _| {});
        budget
            .scope(async move {
                super::super::budget::set_phase("diagnose");
                let mut call =
                    super::super::budget::reserve_call()?.expect("active budget context");
                call.mark_started();
                call.mark_prompt_bytes(10);
                crate::runtime::METER
                    .scope(meter, read_output(&data[..], true))
                    .await
                    .unwrap();
                Ok::<_, anyhow::Error>(())
            })
            .await
            .unwrap();
        let report = budget.report();
        assert_eq!(report.cache_read_tokens, 2);
        assert_eq!(report.cache_write_tokens, 1);
        let call = &report.ledger[0];
        assert_eq!(call.phase, "diagnose");
        assert_eq!(call.profile_id, "reviewer");
        assert_eq!(call.prompt_bytes, 10);
        assert_eq!((call.input_tokens, call.output_tokens), (5, 8));
        assert_eq!((call.cache_read_tokens, call.cache_write_tokens), (2, 1));
        assert!(!call.missing_usage);
        assert_eq!(call.stop_reason.as_deref(), Some("end_turn"));
    }

    #[tokio::test]
    async fn cache_only_terminal_event_stays_missing_usage_but_keeps_details() {
        let data = br#"{"type":"result","result":"done","stop_reason":"max_turns","usage":{"cached_input_tokens":9}}"#;
        let budget = Budget::new(RunLimits::default(), None).unwrap();
        let meter: crate::runtime::Meter = Arc::new(|_, _| panic!("meter must not be called"));
        budget
            .scope(async move {
                let mut call =
                    super::super::budget::reserve_call()?.expect("active budget context");
                call.mark_started();
                crate::runtime::METER
                    .scope(meter, read_output(&data[..], true))
                    .await
                    .unwrap();
                Ok::<_, anyhow::Error>(())
            })
            .await
            .unwrap();
        let report = budget.report();
        assert_eq!(report.reported_tokens, 0);
        assert_eq!(report.missing_usage, 1);
        let call = &report.ledger[0];
        assert!(call.missing_usage);
        assert_eq!(call.cache_read_tokens, 9);
        assert_eq!(call.stop_reason.as_deref(), Some("max_turns"));
    }

    #[tokio::test]
    async fn replayed_result_identifiers_do_not_double_count_meter_cache_or_ledger() {
        let data = br#"{"type":"result","uuid":"r-1","result":"done","stop_reason":"end_turn","usage":{"input_tokens":5,"output_tokens":8,"cache_read_input_tokens":2,"cache_creation_input_tokens":1}}
{"type":"result","uuid":"r-1","result":"done","stop_reason":"end_turn","usage":{"input_tokens":5,"output_tokens":8,"cache_read_input_tokens":2,"cache_creation_input_tokens":1}}
{"type":"result","event_id":"e-2","result":"done","usage":{"input_tokens":1,"output_tokens":2}}
{"type":"result","event_id":"e-2","result":"done","usage":{"input_tokens":1,"output_tokens":2}}"#;
        let (calls, report) = run_metered(data, RunLimits::default()).await;
        assert_eq!(calls, vec![(5, 8), (1, 2)]);
        assert_eq!(report.reported_tokens, 16);
        assert_eq!(report.cache_read_tokens, 2);
        assert_eq!(report.cache_write_tokens, 1);
        assert_eq!(report.missing_usage, 0);
        assert_eq!(report.ledger.len(), 1);
        let call = &report.ledger[0];
        assert_eq!((call.input_tokens, call.output_tokens), (6, 10));
        assert_eq!((call.cache_read_tokens, call.cache_write_tokens), (2, 1));
        assert_eq!(call.stop_reason.as_deref(), Some("end_turn"));
    }

    #[tokio::test]
    async fn duplicate_turn_id_is_counted_once_while_distinct_turn_ids_count() {
        let data = br#"{"type":"turn.completed","turn_id":"t-1","usage":{"input_tokens":10,"output_tokens":3,"cached_input_tokens":4}}
{"type":"turn.completed","turn_id":"t-1","usage":{"input_tokens":10,"output_tokens":3,"cached_input_tokens":4}}
{"type":"turn.completed","turn_id":"t-2","usage":{"input_tokens":10,"output_tokens":3,"cached_input_tokens":4}}"#;
        let (calls, report) = run_metered(data, RunLimits::default()).await;
        assert_eq!(calls, vec![(10, 3), (10, 3)]);
        assert_eq!(report.reported_tokens, 26);
        assert_eq!(report.cache_read_tokens, 8);
    }

    #[tokio::test]
    async fn identical_events_without_ids_require_a_new_turn() {
        let data = br#"{"type":"result","result":"first","usage":{"input_tokens":0,"output_tokens":0,"cache_read_input_tokens":100}}
{"type":"result","result":"first","usage":{"input_tokens":0,"output_tokens":0,"cache_read_input_tokens":100}}
{"type":"turn.started"}
{"type":"turn.completed","usage":{"input_tokens":10,"output_tokens":3}}
{"type":"turn.started"}
{"type":"turn.completed","usage":{"input_tokens":10,"output_tokens":3}}"#;
        let (calls, report) = run_metered(data, RunLimits::default()).await;
        assert_eq!(calls, vec![(0, 0), (10, 3), (10, 3)]);
        assert_eq!(report.reported_tokens, 26);
        assert_eq!(report.cache_read_tokens, 100);
    }
}
