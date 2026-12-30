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
use crate::runtime::api;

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
    /// A parallel-chat phase or worker transition.
    ///
    /// Serializes as `type: "parallel"` with phases `plan`, `worker` and
    /// `synthesis`, states `queued`, `running`, `completed` and `failed`,
    /// the stable profile id in `agent` and the display name in `name`.
    Parallel {
        phase: String,
        state: String,
        agent: String,
        name: String,
        task: String,
        at_ms: u64,
        turn: usize,
    },
    /// Status of one same-turn steering instruction accepted for an active
    /// Codex app-server turn. `status` is `accepted`, `delivered`, `rejected`
    /// or `unknown`; `delivered` requires runner confirmation for the same
    /// `thread_id` and `turn_id`.
    Steer {
        text: String,
        status: String,
        thread_id: String,
        turn_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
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
        // Resolve the lead runtime without ever falling back to a CLI when an
        // API profile was configured but is missing or misnamed.
        let raw_lead = self.config.lead_agent.as_str();
        let lead = if api::is_api(&self.config, raw_lead) {
            raw_lead.to_string()
        } else if raw_lead.eq_ignore_ascii_case("codex") {
            "codex".to_string()
        } else if raw_lead.eq_ignore_ascii_case("claude") {
            "claude".to_string()
        } else {
            return Err(anyhow!("Unknown agent runtime: {raw_lead}"));
        };
        let peer_agent = self
            .config
            .reviewer_agent
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| match lead.as_str() {
                "claude" => "codex".to_string(),
                "codex" => "claude".to_string(),
                _ => String::new(),
            });
        let peer_review = self.config.peer_review;
        if peer_review {
            if peer_agent.is_empty() {
                return Err(anyhow!("No reviewer is configured for this run"));
            }
            if peer_agent.as_str() == lead.as_str() {
                return Err(anyhow!("Reviewer must be a different profile"));
            }
            if !api::is_known_runtime(&self.config, &peer_agent) {
                return Err(anyhow!("Unknown reviewer runtime: {peer_agent}"));
            }
        }
        let workspace = self.config.workspace.clone();
        std::fs::create_dir_all(&workspace)
            .with_context(|| format!("create workspace {}", workspace.display()))?;
        let run_id = uuid::Uuid::new_v4().to_string();
        let run_dir = workspace.join(".agent-hub").join("runs").join(&run_id);
        std::fs::create_dir_all(run_dir.join("messages"))
            .with_context(|| format!("create run dir {}", run_dir.display()))?;
        let transcript_path = run_dir.join("transcript.md");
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

            let other = if current.as_str() == lead.as_str() {
                peer_agent.as_str()
            } else {
                lead.as_str()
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
            // Include the role instructions for the runtime key in every turn.
            // `run_turn` snapshots the input into an owned future, while API
            // calls use the same prompt text through `providers::invoke`.
            let turn_task = if let Some(role) = self.config.roles.get(&current) {
                format!("{role}\n\nUser task:\n{task}")
            } else {
                task.clone()
            };
            let turn_result: Result<TurnResult> = if api::is_api(&self.config, &current) {
                let prompt = if peer_review {
                    // HTTP providers receive the peer context without local
                    // workspace paths or CLI helper plumbing.
                    let recent = api::scrub_workspace(&recent, &workspace);
                    api::peer_prompt(&current, other, &turn_task, &inbox, &recent)
                } else {
                    api::direct_prompt(&turn_task)
                };
                Box::pin(api::invoke_turn(
                    &self.config,
                    &current,
                    &prompt,
                    peer_review,
                ))
                .await
            } else {
                let cli = match current.as_str() {
                    "claude" => Ok(&self.config.claude),
                    "codex" => Ok(&self.config.codex),
                    unknown => Err(anyhow!("Unknown agent runtime: {unknown}")),
                };
                match cli {
                    Ok(cli) => {
                        let turn_input = AgentTurnInput {
                            agent: &current,
                            peer: other,
                            task: &turn_task,
                            run_dir: &run_dir,
                            workspace: &workspace,
                            helper_command: &self.config.helper_command,
                            inbox: &inbox,
                            recent_transcript: &recent,
                            peer_enabled: peer_review,
                        };
                        Box::pin(run_turn(
                            cli,
                            self.config.turn_timeout,
                            &self.config.helper_command,
                            &turn_input,
                        ))
                        .await
                    }
                    Err(err) => Err(err),
                }
            };
            let result = match turn_result {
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
            let is_lead = current.as_str() == lead.as_str();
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
                            &lead,
                            &peer_agent,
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
                        .any(|m| m.to == lead.as_str() && !delivered.contains(&m.id));
                    if unread_to_lead {
                        // Peer already sent a reply through the mailbox.
                    } else if let Some(peer_output) = peer_review_text(&result) {
                        // Peer finished without calling `say`; relay its review
                        // so the lead gets a chance to synthesize both views.
                        let relay = synthesize_relay(
                            &run_dir,
                            &current,
                            &lead,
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
    fn parallel_event_serializes_with_stable_shape_and_round_trips() {
        let event = CollaborationEvent::Parallel {
            phase: "worker".into(),
            state: "running".into(),
            agent: "worker_a".into(),
            name: "Worker A".into(),
            task: "Inspect the input".into(),
            at_ms: 1_700_000_000_000,
            turn: 2,
        };
        let value = serde_json::to_value(&event).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "type": "parallel",
                "phase": "worker",
                "state": "running",
                "agent": "worker_a",
                "name": "Worker A",
                "task": "Inspect the input",
                "at_ms": 1_700_000_000_000_u64,
                "turn": 2
            })
        );
        let restored: CollaborationEvent = serde_json::from_value(value).unwrap();
        assert_eq!(restored, event);
    }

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

    #[tokio::test]
    async fn unknown_runtime_is_rejected_and_api_dispatch_never_falls_back() {
        let workspace = tempfile::tempdir().unwrap();
        let mut config = HubConfig::new(workspace.path());
        config.peer_review = false;
        config.lead_agent = "ghost".into();
        let error = run_task(&config, "hello").await.unwrap_err();
        assert!(format!("{error:#}").contains("Unknown agent runtime"));

        let mut config = HubConfig::new(workspace.path());
        config.peer_review = false;
        config.lead_agent = "custom".into();
        // Point CLI slots at missing binaries so any accidental fallback would
        // surface as a spawn error instead of the provider dispatch error.
        config.claude.program = "navo-missing-claude".into();
        config.codex.program = "navo-missing-codex".into();
        config.api_profiles.insert(
            "custom".into(),
            crate::registry::Profile {
                id: "custom".into(),
                name: "Custom".into(),
                engine: "api".into(),
                model: "model-a".into(),
                instructions: String::new(),
                enabled: true,
                connection_id: "conn-1".into(),
                allow_edits: false,
            },
        );
        let error = run_task(&config, "hello").await.unwrap_err();
        let text = format!("{error:#}");
        assert!(
            text.contains("Connection revision is not pinned"),
            "expected provider dispatch error, got: {text}"
        );
    }

    #[tokio::test]
    async fn peer_review_validates_reviewer_runtime_before_starting() {
        let workspace = tempfile::tempdir().unwrap();
        let mut config = HubConfig::new(workspace.path());
        config.lead_agent = "claude".into();
        config.peer_review = true;
        config.reviewer_agent = Some("ghost".into());
        let error = run_task(&config, "hello").await.unwrap_err();
        assert!(format!("{error:#}").contains("Unknown reviewer runtime"));
        config.reviewer_agent = Some("claude".into());
        let error = run_task(&config, "hello").await.unwrap_err();
        assert!(format!("{error:#}").contains("different profile"));
    }
}
