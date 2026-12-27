//! Translate the two CLI event formats into progress, final text and usage.
//! Stream deltas are for the UI only. Counting or concatenating them with the
//! terminal event would duplicate both tokens and answer text.

use super::{METER, PROGRESS};
use serde_json::Value;
use std::collections::HashMap;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};

const MAX_TOOL_BYTES: usize = 64 * 1024;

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
}

impl Output {
    fn accept(&mut self, event: &Value) {
        let kind = event["type"].as_str().unwrap_or_default();
        if matches!(kind, "result" | "turn.completed") {
            // Only terminal usage events are counted; stream deltas are not.
            // Both CLIs report incremental input/output counts per terminal
            // event. Cache counters are ignored: Codex includes cached input
            // inside input_tokens, and Claude reports cache tokens separately.
            // A reported zero still calls the meter, while a missing or
            // malformed usage object does not, so the budget can distinguish
            // reported zero from missing data.
            let usage = &event["usage"];
            if let (Some(input), Some(output)) = (
                usage["input_tokens"].as_u64(),
                usage["output_tokens"].as_u64(),
            ) {
                let _ = METER.try_with(|meter| meter(input, output));
                // Record the same terminal event against the active run
                // budget. The budget counts events, so this call also marks
                // the reserved CallGuard as having reported usage.
                if let Some(budget) = super::budget::current() {
                    budget.record_tokens(input, output);
                }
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
    use std::sync::Arc;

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
}
