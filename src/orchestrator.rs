//! One user task -> Claude Code <-> Codex collaboration -> final answer.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use lc_chains::base::{BaseChain, ChainError, ChainResult};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agent::{run_turn, AgentTurnInput, TurnResult};
use crate::config::HubConfig;
use crate::mailbox::{list_messages, send_message, AgentMessage};

const TRANSCRIPT_TAIL_CHARS: usize = 6000;

/// Observer callback invoked as a collaboration run makes progress.
pub type EventSink = Arc<dyn Fn(CollaborationEvent) + Send + Sync>;

/// Progress events emitted by the collaboration loop (used by the desktop UI).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CollaborationEvent {
    /// Run directories were created.
    RunStarted {
        /// Directory holding messages/transcript for the run.
        run_dir: String,
        /// Path to `transcript.md`.
        transcript_path: String,
    },
    /// A new agent turn started.
    TurnStarted {
        /// 1-based turn number.
        turn: usize,
        /// Agent running this turn.
        agent: String,
        /// Peer agent name.
        peer: String,
        /// Messages delivered to this turn.
        inbox: Vec<AgentMessage>,
    },
    /// An agent turn finished successfully.
    TurnFinished {
        /// 1-based turn number.
        turn: usize,
        /// Agent that ran.
        agent: String,
        /// Raw output text.
        raw_output: String,
        /// Parsed `FINAL:` text when present.
        final_text: Option<String>,
        /// Whether the agent asked to wait for its peer.
        wait: bool,
        /// Turn duration in milliseconds.
        duration_ms: u64,
    },
    /// A message was added to the mailbox.
    Message {
        /// The message.
        message: AgentMessage,
        /// True when the hub auto-relayed it rather than the agent calling `say`.
        auto: bool,
    },
    /// The conversation's original tests, without storing their source.
    TestBaseline { digest: String, files: usize },
    /// A checked delivery milestone and optional local test evidence.
    Delivery {
        attempt: u8,
        phase: String,
        report: Option<crate::delivery::Check>,
    },
    /// Run completed with a final answer.
    Finished {
        /// Final answer text.
        output: String,
    },
    /// Run failed.
    Failed {
        /// Error message.
        error: String,
    },
}

/// Result of one collaborative run, including audit paths.
#[derive(Debug, Clone)]
pub struct CollaborationOutcome {
    /// Final text returned to the A2A caller.
    pub output: String,
    /// Directory under `<workspace>/.agent-hub/runs/` holding messages/transcript.
    pub run_dir: PathBuf,
    /// Path to the human-readable transcript.
    pub transcript_path: PathBuf,
}

/// `BaseChain` adapter that runs the Claude Code / Codex collaboration loop.
pub struct CollaborativeChain {
    config: HubConfig,
}

impl CollaborativeChain {
    /// Create a chain backed by the given hub configuration.
    pub fn new(config: HubConfig) -> Self {
        Self { config }
    }

    /// Run one task and return the final answer.
    pub fn run_task(
        &self,
        task: &str,
    ) -> impl std::future::Future<Output = Result<String>> + Send + '_ {
        let task = task.to_owned();
        async move { Ok(self.run_task_owned(task, None).await?.output) }
    }

    /// Run one task and return the final answer plus audit paths.
    pub fn run_task_with_outcome(
        &self,
        task: &str,
    ) -> impl std::future::Future<Output = Result<CollaborationOutcome>> + Send + '_ {
        let task = task.to_owned();
        async move { self.run_task_owned(task, None).await }
    }

    /// Run one task while emitting progress events to `observer`.
    pub fn run_task_with_outcome_observed(
        &self,
        task: &str,
        observer: Option<EventSink>,
    ) -> impl std::future::Future<Output = Result<CollaborationOutcome>> + Send + '_ {
        // Own the task before the async block so no borrowed `&str` from the
        // caller is captured across await points.
        let task = task.to_owned();
        async move { self.run_task_owned(task, observer).await }
    }

    async fn run_task_owned(
        &self,
        task: String,
        observer: Option<EventSink>,
    ) -> Result<CollaborationOutcome> {
        let task = task.trim().to_owned();
        if task.is_empty() {
            return Err(anyhow!("task must not be empty"));
        }
        let workspace = self.config.workspace.clone();
        std::fs::create_dir_all(&workspace)
            .with_context(|| format!("create workspace {}", workspace.display()))?;
        let run_id = uuid::Uuid::new_v4().to_string();
        let run_dir = workspace.join(".agent-hub").join("runs").join(&run_id);
        std::fs::create_dir_all(run_dir.join("messages"))
            .with_context(|| format!("create run dir {}", run_dir.display()))?;
        let transcript_path = run_dir.join("transcript.md");
        let lead = if self.config.lead_agent.eq_ignore_ascii_case("codex") {
            "codex"
        } else {
            "claude"
        };
        let peer_agent = if lead == "claude" { "codex" } else { "claude" };
        let peer_review = self.config.peer_review;
        let mut transcript = String::new();
        transcript.push_str("# Navo run\n\n");
        transcript.push_str(&format!("- run_id: `{run_id}`\n"));
        transcript.push_str(&format!("- workspace: `{}`\n", workspace.display()));
        transcript.push_str(&format!("- lead_agent: `{lead}`\n"));
        transcript.push_str(&format!("- peer_review: `{peer_review}`\n"));
        transcript.push_str(&format!("- task: {}\n\n", task.replace('\n', " ")));
        emit(
            observer.as_ref(),
            CollaborationEvent::RunStarted {
                run_dir: run_dir.display().to_string(),
                transcript_path: transcript_path.display().to_string(),
            },
        );

        let max_turns = self.config.max_rounds.max(1).saturating_mul(2);
        let mut delivered: HashSet<String> = HashSet::new();
        let mut current = lead.to_string();
        let mut lead_final: Option<String> = None;
        let mut last_output = String::new();
        let mut peer_has_run = false;

        for turn_index in 0..max_turns {
            let turn_no = turn_index + 1;
            // Stop before emitting a turn event when the shared budget cannot
            // fund another paid agent call.
            if let Err(err) = crate::runtime::budget::can_start_call() {
                let message = format!("{err:#}");
                transcript.push_str(&format!(
                    "## Turn {turn_no} - {current} (stopped)\n\n{message}\n\n"
                ));
                let _ = std::fs::write(&transcript_path, &transcript);
                emit(
                    observer.as_ref(),
                    CollaborationEvent::Failed { error: message },
                );
                return Err(err.context(format!(
                    "collaboration stopped (transcript: {})",
                    transcript_path.display()
                )));
            }
            crate::runtime::budget::set_phase(&format!("turn-{turn_no}"));
            let messages_before = list_messages(&run_dir)?;
            let before_ids: HashSet<String> =
                messages_before.iter().map(|m| m.id.clone()).collect();
            let inbox: Vec<AgentMessage> = messages_before
                .iter()
                .filter(|m| m.to == current && !delivered.contains(&m.id))
                .cloned()
                .collect();
            for message in &inbox {
                delivered.insert(message.id.clone());
            }

            let other = if current == lead { peer_agent } else { lead };
            let cli = if current == "claude" {
                &self.config.claude
            } else {
                &self.config.codex
            };
            let recent = if peer_review {
                tail_chars(&transcript, TRANSCRIPT_TAIL_CHARS)
            } else {
                String::new()
            };
            emit(
                observer.as_ref(),
                CollaborationEvent::TurnStarted {
                    turn: turn_no,
                    agent: current.clone(),
                    peer: other.to_string(),
                    inbox: inbox.clone(),
                },
            );
            // `run_turn` snapshots the input into an owned future, so the
            // borrowed turn input is released before the await point.
            let turn_future = {
                let assigned;
                let turn_task = if let Some(role) = self.config.roles.get(&current) {
                    assigned = format!("{role}\n\nUser task:\n{task}");
                    assigned.as_str()
                } else {
                    task.as_str()
                };
                let turn_input = AgentTurnInput {
                    agent: &current,
                    peer: other,
                    task: turn_task,
                    run_dir: &run_dir,
                    workspace: &workspace,
                    helper_command: &self.config.helper_command,
                    inbox: &inbox,
                    recent_transcript: &recent,
                    peer_enabled: peer_review,
                };
                run_turn(
                    cli,
                    self.config.turn_timeout,
                    &self.config.helper_command,
                    &turn_input,
                )
            };
            let result = match turn_future.await {
                Ok(result) => result,
                Err(err) => {
                    let message = format!("{err:#}");
                    transcript.push_str(&format!(
                        "## Turn {turn_no} - {current} (failed)\n\n{message}\n\n"
                    ));
                    let _ = std::fs::write(&transcript_path, &transcript);
                    emit(
                        observer.as_ref(),
                        CollaborationEvent::Failed { error: message },
                    );
                    return Err(err.context(format!(
                        "collaboration turn failed (transcript: {})",
                        transcript_path.display()
                    )));
                }
            };
            emit(
                observer.as_ref(),
                CollaborationEvent::TurnFinished {
                    turn: turn_no,
                    agent: current.clone(),
                    raw_output: result.raw_output.clone(),
                    final_text: result.final_text.clone(),
                    wait: result.wait,
                    duration_ms: result.duration.as_millis() as u64,
                },
            );

            let messages_after = list_messages(&run_dir)?;
            let new_messages: Vec<AgentMessage> = messages_after
                .iter()
                .filter(|m| !before_ids.contains(&m.id))
                .cloned()
                .collect();
            for message in &new_messages {
                emit(
                    observer.as_ref(),
                    CollaborationEvent::Message {
                        message: message.clone(),
                        auto: false,
                    },
                );
            }
            let outbound_from_current: Vec<&AgentMessage> =
                new_messages.iter().filter(|m| m.from == current).collect();

            transcript.push_str(&format!(
                "## Turn {turn_no} - {current} ({}ms)\n\n",
                result.duration.as_millis()
            ));
            if inbox.is_empty() {
                transcript.push_str("Inbox: (none)\n\n");
            } else {
                transcript.push_str("Inbox:\n");
                for message in &inbox {
                    transcript.push_str(&format!("- from {}: {}\n", message.from, message.text));
                }
                transcript.push('\n');
            }
            transcript.push_str("Output:\n```text\n");
            transcript.push_str(result.raw_output.trim());
            transcript.push_str("\n```\n\n");
            if !new_messages.is_empty() {
                transcript.push_str("New messages:\n");
                for message in &new_messages {
                    transcript.push_str(&format!(
                        "- {} -> {}: {}\n",
                        message.from, message.to, message.text
                    ));
                }
                transcript.push('\n');
            }
            let _ = std::fs::write(&transcript_path, &transcript);

            last_output = result.raw_output.clone();
            if !peer_review {
                // Direct chat has no handoff protocol. The CLI message is the reply.
                break;
            }
            let candidate_final = candidate_final(&result);
            let is_lead = current == lead;
            if is_lead {
                if candidate_final.is_some() {
                    lead_final = candidate_final.clone();
                }
                if outbound_from_current.is_empty() {
                    if peer_has_run && lead_final.is_some() {
                        // Lead responded after its peer reviewed: done.
                        break;
                    }
                    if let Some(candidate) = &lead_final {
                        // The peer must always get a review turn. If the lead
                        // did not message it explicitly, relay the candidate
                        // so the peer has something concrete to review.
                        let relay = synthesize_relay(
                            &run_dir,
                            lead,
                            peer_agent,
                            &format!(
                                "Lead candidate answer for your review:\n{candidate}\n\nReview it, check the shared workspace, and reply with your findings or approval."
                            ),
                        )?;
                        emit(
                            observer.as_ref(),
                            CollaborationEvent::Message {
                                message: relay.clone(),
                                auto: true,
                            },
                        );
                        transcript.push_str(&format!(
                            "Auto-relay: {} -> {} ({})\n\n",
                            relay.from, relay.to, relay.id
                        ));
                    }
                }
            } else {
                peer_has_run = true;
                if lead_final.is_some() {
                    let unread_to_lead = messages_after
                        .iter()
                        .any(|m| m.to == lead && !delivered.contains(&m.id));
                    if unread_to_lead {
                        // Peer already sent a reply through the mailbox.
                    } else if let Some(peer_output) = peer_review_text(&result) {
                        // Peer finished without calling `say`; relay its review
                        // so the lead gets a chance to synthesize both views.
                        let relay = synthesize_relay(
                            &run_dir,
                            &current,
                            lead,
                            &format!("Peer review from {current} (auto-relayed):\n{peer_output}"),
                        )?;
                        emit(
                            observer.as_ref(),
                            CollaborationEvent::Message {
                                message: relay.clone(),
                                auto: true,
                            },
                        );
                        transcript.push_str(&format!(
                            "Auto-relay: {} -> {} ({})\n\n",
                            relay.from, relay.to, relay.id
                        ));
                    } else {
                        break;
                    }
                }
            }

            current = other.to_string();
        }

        let output = lead_final
            .filter(|text| !text.trim().is_empty())
            .or_else(|| (!last_output.trim().is_empty()).then(|| last_output.trim().to_string()))
            .unwrap_or_else(|| "no final answer was produced".to_string());
        transcript.push_str(&format!("\n## Final answer\n\n{output}\n"));
        let _ = std::fs::write(&transcript_path, &transcript);
        let _ = std::fs::write(run_dir.join("result.txt"), &output);
        emit(
            observer.as_ref(),
            CollaborationEvent::Finished {
                output: output.clone(),
            },
        );
        Ok(CollaborationOutcome {
            output,
            run_dir,
            transcript_path,
        })
    }
}

fn emit(observer: Option<&EventSink>, event: CollaborationEvent) {
    if let Some(observer) = observer {
        observer(event);
    }
}

fn candidate_final(result: &TurnResult) -> Option<String> {
    result.final_text.clone().or_else(|| {
        if !result.wait && !result.raw_output.trim().is_empty() {
            Some(result.raw_output.trim().to_string())
        } else {
            None
        }
    })
}

fn peer_review_text(result: &TurnResult) -> Option<String> {
    let text = result
        .final_text
        .as_deref()
        .unwrap_or(result.raw_output.trim());
    let text = text.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

fn synthesize_relay(
    run_dir: &std::path::Path,
    from: &str,
    to: &str,
    text: &str,
) -> Result<AgentMessage> {
    let truncated: String = text.chars().take(32 * 1024).collect();
    send_message(run_dir, from, to, &truncated)
}

fn tail_chars(text: &str, limit: usize) -> String {
    let char_count = text.chars().count();
    if char_count <= limit {
        text.to_string()
    } else {
        text.chars().skip(char_count - limit).collect()
    }
}

#[async_trait]
impl BaseChain for CollaborativeChain {
    fn input_keys(&self) -> Vec<&str> {
        vec!["input"]
    }

    fn output_keys(&self) -> Vec<&str> {
        vec!["output"]
    }

    async fn invoke(&self, inputs: HashMap<String, Value>) -> Result<ChainResult, ChainError> {
        // Copy the task out of the input map before awaiting so the boxed
        // async_trait future never holds a borrowed `&str` across awaits.
        let task = inputs
            .get("input")
            .ok_or_else(|| ChainError::MissingInput("input".to_string()))?
            .as_str()
            .ok_or_else(|| ChainError::InputError("input must be a string".to_string()))?
            .to_owned();
        drop(inputs);
        let output = self
            .run_task_owned(task, None)
            .await
            .map_err(|err| ChainError::ExecutionError(format!("{err:#}")))?
            .output;
        let mut result = HashMap::new();
        result.insert("output".to_string(), Value::String(output));
        Ok(result)
    }

    fn name(&self) -> &str {
        "navo"
    }
}

/// Convenience helper: run a task against a config.
pub fn run_task(
    config: &HubConfig,
    task: &str,
) -> impl std::future::Future<Output = Result<CollaborationOutcome>> + Send + 'static {
    let chain = CollaborativeChain::new(config.clone());
    let task = task.to_owned();
    async move { chain.run_task_owned(task, None).await }
}

/// Run a task while emitting progress events to `observer`.
pub fn run_task_observed(
    config: &HubConfig,
    task: &str,
    observer: EventSink,
) -> impl std::future::Future<Output = Result<CollaborationOutcome>> + Send + 'static {
    let chain = CollaborativeChain::new(config.clone());
    let task = task.to_owned();
    async move { chain.run_task_owned(task, Some(observer)).await }
}

/// Create a fresh temp workspace for tests/demos.
pub fn fresh_temp_workspace(prefix: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4()));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_send<T: Send>(_: T) {}

    #[test]
    fn public_entry_points_return_send_futures() {
        let config = HubConfig::new(std::env::temp_dir());
        assert_send(run_task(&config, "task"));
        let sink: EventSink = Arc::new(|_| {});
        assert_send(run_task_observed(&config, "task", sink));
        let chain = CollaborativeChain::new(config);
        assert_send(chain.run_task("task"));
        assert_send(chain.run_task_with_outcome("task"));
        assert_send(chain.run_task_with_outcome_observed("task", None));
    }
}
