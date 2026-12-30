//! Opt-in single-agent Codex chat turn over the app-server stdio protocol.
//!
//! This runner preserves the normal Navo chat event and transcript shape while
//! keeping one JSON-RPC connection open for the whole turn. The active
//! `(threadId, turnId)` is published to the steering handle and `turn/steer`
//! checks `expectedTurnId` before the runner confirms delivery.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{mpsc, oneshot};

use super::protocol::{self, Incoming};
use super::steer::{SteerHandle, SteerOutcome, SteerRequest};
use crate::config::AgentCliConfig;
use crate::orchestrator::{CollaborationEvent, EventSink};
use crate::runtime::budget::{self, CallGuard};

const MAX_STDERR_BYTES: usize = 64 * 1024;
const MAX_TRANSCRIPT_TASK_CHARS: usize = 2000;

/// Inputs for one app-server-backed Codex chat turn.
pub struct ChatTurnRequest {
    pub config: AgentCliConfig,
    pub app_args: Vec<String>,
    pub workspace: PathBuf,
    pub timeout: Duration,
    pub role: Option<String>,
    pub prompt: String,
    pub observer: EventSink,
    pub steer: SteerHandle,
    pub steer_rx: mpsc::Receiver<SteerRequest>,
}

/// Extract a model override appended to the CLI arguments by a profile.
pub fn model_from_args(args: &[String]) -> Option<String> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--model" || arg == "-m" {
            return iter
                .next()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty());
        }
        if let Some(value) = arg
            .strip_prefix("--model=")
            .or_else(|| arg.strip_prefix("-m="))
        {
            let value = value.trim();
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

/// Run one Codex chat turn and emit the same lifecycle events as `run_turn`.
pub async fn run_chat_turn(request: ChatTurnRequest) -> Result<()> {
    let ChatTurnRequest {
        config,
        app_args,
        workspace,
        timeout,
        role,
        prompt,
        observer,
        steer,
        steer_rx,
    } = request;
    let run_id = uuid::Uuid::new_v4().to_string();
    let run_dir = workspace.join(".agent-hub").join("runs").join(&run_id);
    std::fs::create_dir_all(run_dir.join("messages"))
        .with_context(|| format!("create run dir {}", run_dir.display()))?;
    let transcript_path = run_dir.join("transcript.md");
    let header_task: String = prompt
        .replace('\n', " ")
        .chars()
        .take(MAX_TRANSCRIPT_TASK_CHARS)
        .collect();
    let mut transcript = format!(
        "# Navo run\n\n- run_id: `{run_id}`\n- workspace: `{}`\n- lead_agent: `codex`\n- peer_review: `false`\n- runner: `codex-app-server`\n- task: {header_task}\n\n",
        workspace.display()
    );
    let _ = std::fs::write(&transcript_path, &transcript);
    emit(
        &observer,
        CollaborationEvent::RunStarted {
            run_dir: run_dir.display().to_string(),
            transcript_path: transcript_path.display().to_string(),
        },
    );

    if let Err(err) = budget::can_start_call() {
        let message = format!("{err:#}");
        transcript.push_str(&format!("## Turn 1 - codex (stopped)\n\n{message}\n\n"));
        let _ = std::fs::write(&transcript_path, &transcript);
        emit(&observer, CollaborationEvent::Failed { error: message });
        return Err(err);
    }
    budget::set_phase("turn-1");

    let turn_task = match role.as_deref().map(str::trim).filter(|r| !r.is_empty()) {
        Some(role) => format!("{role}\n\nUser task:\n{prompt}"),
        None => prompt.clone(),
    };
    let prompt_text = crate::agent::build_prompt(&crate::agent::AgentTurnInput {
        agent: "codex",
        peer: "",
        task: &turn_task,
        run_dir: &run_dir,
        workspace: &workspace,
        helper_command: "",
        inbox: &[],
        recent_transcript: "",
        peer_enabled: false,
    });
    emit(
        &observer,
        CollaborationEvent::TurnStarted {
            turn: 1,
            agent: "codex".to_string(),
            peer: String::new(),
            inbox: Vec::new(),
        },
    );

    let started = Instant::now();
    let result = execute_turn(
        &config,
        &app_args,
        &workspace,
        &prompt_text,
        timeout,
        steer,
        steer_rx,
    )
    .await;
    match result {
        Ok(answer) => {
            let duration_ms = started.elapsed().as_millis() as u64;
            transcript.push_str(&format!(
                "## Turn 1 - codex ({duration_ms}ms)\n\nOutput:\n```text\n{}\n```\n\n",
                answer.trim()
            ));
            let _ = std::fs::write(&transcript_path, &transcript);
            let _ = std::fs::write(run_dir.join("result.txt"), &answer);
            emit(
                &observer,
                CollaborationEvent::TurnFinished {
                    turn: 1,
                    agent: "codex".to_string(),
                    raw_output: answer.clone(),
                    final_text: None,
                    wait: false,
                    duration_ms,
                },
            );
            emit(
                &observer,
                CollaborationEvent::Finished {
                    output: answer.clone(),
                },
            );
            Ok(())
        }
        Err(err) => {
            let message = format!("{err:#}");
            transcript.push_str(&format!("## Turn 1 - codex (failed)\n\n{message}\n\n"));
            let _ = std::fs::write(&transcript_path, &transcript);
            emit(
                &observer,
                CollaborationEvent::Failed {
                    error: message.clone(),
                },
            );
            Err(anyhow!("{message}"))
        }
    }
}

async fn execute_turn(
    config: &AgentCliConfig,
    app_args: &[String],
    workspace: &Path,
    prompt: &str,
    timeout: Duration,
    steer: SteerHandle,
    steer_rx: mpsc::Receiver<SteerRequest>,
) -> Result<String> {
    // Preflight and reserve the one paid agent call before starting the process.
    let mut reservation = budget::reserve_call()?;
    let stderr = Arc::new(Mutex::new(String::new()));
    let command_text = config.program.clone();
    let mut command = Command::new(&config.program);
    command
        .args(app_args)
        .current_dir(workspace)
        .env("AGENT_HUB_WORKSPACE", workspace)
        .env(
            "AGENT_HUB_RUN_DIR",
            workspace.join(".agent-hub").join("runs"),
        )
        .env("AGENT_HUB_AGENT", "codex")
        .env("AGENT_HUB_PEER", "")
        .env("AGENT_HUB_PEER_ENABLED", "0")
        .env("AGENT_HUB_TASK", prompt)
        .env("AGENT_HUB_HELPER", "")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    hide_console_window(&mut command);
    let mut child = command
        .spawn()
        .with_context(|| format!("failed to spawn Codex app-server '{command_text}'"))?;
    let stdin = child
        .stdin
        .take()
        .context("Codex app-server stdin missing")?;
    let stdout = child
        .stdout
        .take()
        .context("Codex app-server stdout missing")?;
    let stderr_pipe = child
        .stderr
        .take()
        .context("Codex app-server stderr missing")?;
    #[cfg(windows)]
    let _job = crate::runtime::process_tree::attach(&child)
        .context("Cannot supervise Codex app-server process tree")?;
    if let Some(call) = reservation.as_mut() {
        call.mark_started();
        call.mark_prompt_bytes(prompt.len() as u64);
    }
    let stderr_buf = stderr.clone();
    let stderr_task = tokio::spawn(async move {
        capture_stderr(stderr_pipe, stderr_buf).await;
    });

    let budget_remaining = budget::remaining();
    let (effective_timeout, budget_limited) = match budget_remaining {
        Some(remaining) if remaining <= timeout => (remaining, true),
        _ => (timeout, false),
    };
    let model = model_from_args(&config.args);
    let workspace_text = workspace.display().to_string();
    let mut drive = Drive::new(
        stdin,
        stdout,
        child,
        stderr,
        steer,
        steer_rx,
        reservation,
        workspace_text,
        prompt.len() as u64,
        model,
    );
    let outcome = match tokio::time::timeout(effective_timeout, drive.run(prompt)).await {
        Ok(result) => result,
        Err(_) if budget_limited => {
            budget::stop(budget::STOP_MAX_SECONDS);
            Err(anyhow!(
                "agent 'codex' timed out after {}ms: execution time limit reached",
                effective_timeout.as_millis()
            ))
        }
        Err(_) => Err(anyhow!(
            "agent 'codex' timed out after {}ms and was terminated",
            timeout.as_millis()
        )),
    };
    // Reclaim the reservation before stderr cleanup and final usage checks.
    let mut usage: Option<(u64, u64, u64)> = None;
    let mut reservation: Option<CallGuard> = None;
    drive.take_runtime_resources(&mut usage, &mut reservation);
    drop(drive);
    stderr_task.abort();
    match &outcome {
        Ok(_) => {
            if let Some((input, output, cached)) = usage {
                record_usage(input, output, cached, Some("completed"));
            }
        }
        Err(_) => {
            if let Some((input, output, cached)) = usage {
                record_usage(input, output, cached, Some("failed"));
            }
        }
    }
    let usage_check = match budget::current() {
        Some(active) => active.finish_usage_check(),
        None => Ok(()),
    };
    drop(reservation);
    match (outcome, usage_check) {
        (Ok(answer), Ok(())) => Ok(answer),
        (Ok(_), Err(err)) => Err(err),
        (Err(err), _) => Err(err),
    }
}

fn record_usage(input: u64, output: u64, cached: u64, stop_reason: Option<&str>) {
    let _ = crate::runtime::METER.try_with(|meter| meter(input, output));
    if let Some(active) = budget::current() {
        active.record_usage(input, output, cached, 0, stop_reason);
    }
}

async fn capture_stderr(mut stderr: tokio::process::ChildStderr, buffer: Arc<Mutex<String>>) {
    use tokio::io::AsyncReadExt;
    let mut chunk = vec![0u8; 4096];
    loop {
        let count = match stderr.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(count) => count,
        };
        let text = String::from_utf8_lossy(&chunk[..count]);
        let mut guard = buffer.lock().unwrap_or_else(|e| e.into_inner());
        guard.push_str(&text);
        if guard.len() > MAX_STDERR_BYTES {
            let cut = guard.len() - MAX_STDERR_BYTES / 2;
            let cut = guard.ceil_char_boundary(cut);
            guard.drain(..cut);
        }
    }
}

#[cfg(windows)]
fn hide_console_window(command: &mut Command) {
    command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
}

fn emit(observer: &EventSink, event: CollaborationEvent) {
    observer(event);
}

struct PendingSteer {
    reply: oneshot::Sender<SteerOutcome>,
    expected_turn_id: String,
}

enum NextEvent {
    Line(std::io::Result<Option<String>>),
    Steer(Option<SteerRequest>),
}

struct Drive {
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    child: Child,
    stderr: Arc<Mutex<String>>,
    steer: SteerHandle,
    steer_rx: mpsc::Receiver<SteerRequest>,
    steer_open: bool,
    workspace: String,
    next_id: u64,
    thread_id: Option<String>,
    turn_id: Option<String>,
    turn_active: bool,
    turn_result: Option<Result<String>>,
    pending_steers: HashMap<u64, PendingSteer>,
    answer: String,
    streamed: HashMap<String, String>,
    stream_order: Vec<String>,
    last_error: Option<String>,
    usage: Option<(u64, u64, u64)>,
    prompt_bytes: u64,
    reservation: Option<CallGuard>,
    model: Option<String>,
}

impl Drive {
    #[allow(clippy::too_many_arguments)]
    fn new(
        stdin: ChildStdin,
        stdout: ChildStdout,
        child: Child,
        stderr: Arc<Mutex<String>>,
        steer: SteerHandle,
        steer_rx: mpsc::Receiver<SteerRequest>,
        reservation: Option<CallGuard>,
        workspace: String,
        prompt_bytes: u64,
        model: Option<String>,
    ) -> Self {
        Self {
            stdin,
            lines: BufReader::new(stdout).lines(),
            child,
            stderr,
            steer,
            steer_rx,
            steer_open: true,
            workspace,
            next_id: 1,
            thread_id: None,
            turn_id: None,
            turn_active: false,
            turn_result: None,
            pending_steers: HashMap::new(),
            answer: String::new(),
            streamed: HashMap::new(),
            stream_order: Vec::new(),
            last_error: None,
            usage: None,
            prompt_bytes,
            reservation,
            model,
        }
    }

    fn take_runtime_resources(
        &mut self,
        usage: &mut Option<(u64, u64, u64)>,
        reservation: &mut Option<CallGuard>,
    ) {
        *usage = self.usage;
        *reservation = self.reservation.take();
    }

    async fn run(&mut self, prompt: &str) -> Result<String> {
        // 1. Initialize the JSON-RPC connection.
        let initialize = json!({
            "clientInfo": {
                "name": "navo",
                "title": "Navo",
                "version": env!("CARGO_PKG_VERSION"),
            }
        });
        let id = self.send_request("initialize", initialize).await?;
        self.wait_response(id).await?;
        self.send_notification("initialized").await?;

        // 2. Start a sandboxed thread bound to the project workspace.
        let thread_params = protocol::thread_start_params(&self.workspace, self.model.as_deref());
        let id = self.send_request("thread/start", thread_params).await?;
        let result = self.wait_response(id).await?;
        let thread_id = protocol::thread_id(&result)
            .ok_or_else(|| anyhow!("Codex app-server did not return a thread id"))?;
        self.thread_id = Some(thread_id.clone());

        // 3. Start the single running turn and publish its ids for steering.
        let params = protocol::turn_start_params(&thread_id, prompt);
        let id = self.send_request("turn/start", params).await?;
        let result = self.wait_response(id).await?;
        let turn_id = protocol::turn_id(&result)
            .ok_or_else(|| anyhow!("Codex app-server did not return a turn id"))?;
        self.turn_id = Some(turn_id.clone());
        self.turn_active = true;
        self.steer.set_binding(&thread_id, &turn_id);

        // 4. Process turn notifications and steering until turn completion.
        loop {
            if let Some(result) = self.turn_result.take() {
                return result;
            }
            let incoming = self.next_incoming().await?;
            if let Some((response_id, outcome)) = self.process_incoming(incoming).await? {
                self.handle_response(response_id, outcome);
            }
        }
    }

    async fn send_request(&mut self, method: &str, params: Value) -> Result<u64> {
        let id = self.next_id;
        self.next_id += 1;
        self.write_json(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))
        .await?;
        Ok(id)
    }

    async fn send_notification(&mut self, method: &str) -> Result<()> {
        self.write_json(&json!({
            "jsonrpc": "2.0",
            "method": method,
        }))
        .await
    }

    async fn write_json(&mut self, value: &Value) -> Result<()> {
        let mut line = serde_json::to_vec(value).context("serialize app-server message")?;
        line.push(b'\n');
        self.stdin
            .write_all(&line)
            .await
            .context("write to Codex app-server")?;
        self.stdin.flush().await.context("flush Codex app-server")
    }

    async fn reply_result(&mut self, id: &Value, result: Value) -> Result<()> {
        self.write_json(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        }))
        .await
    }

    async fn reply_error(&mut self, id: &Value, code: i64, message: &str) -> Result<()> {
        self.write_json(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": message },
        }))
        .await
    }

    async fn wait_response(&mut self, expected: u64) -> Result<Value> {
        loop {
            let incoming = self.next_incoming().await?;
            if let Some((response_id, outcome)) = self.process_incoming(incoming).await? {
                if response_id == expected {
                    return outcome.map_err(|message| {
                        anyhow!("Codex app-server rejected request: {message}")
                    });
                }
                self.handle_response(response_id, outcome);
            }
        }
    }

    async fn next_incoming(&mut self) -> Result<Incoming> {
        loop {
            let next = {
                let lines = &mut self.lines;
                let steer_rx = &mut self.steer_rx;
                let steer_open = self.steer_open;
                tokio::select! {
                    line = lines.next_line() => NextEvent::Line(line),
                    command = steer_rx.recv(), if steer_open => NextEvent::Steer(command),
                }
            };
            match next {
                NextEvent::Line(Ok(Some(line))) => return Ok(protocol::parse_line(&line)),
                NextEvent::Line(Ok(None)) => return Err(self.exit_error()),
                NextEvent::Line(Err(err)) => {
                    return Err(anyhow!("Failed to read Codex app-server output: {err}"));
                }
                NextEvent::Steer(Some(command)) => self.handle_steer_command(command).await?,
                NextEvent::Steer(None) => self.steer_open = false,
            }
        }
    }

    async fn process_incoming(
        &mut self,
        incoming: Incoming,
    ) -> Result<Option<(u64, std::result::Result<Value, String>)>> {
        match incoming {
            Incoming::Response { id, result, error } => Ok(Some((
                id,
                match error {
                    Some(error) => Err(error),
                    None => Ok(result.unwrap_or(Value::Null)),
                },
            ))),
            Incoming::Request { id, method, params } => {
                self.handle_server_request(id, method, params).await?;
                Ok(None)
            }
            Incoming::Notification { method, params } => {
                self.handle_notification(method, params);
                Ok(None)
            }
            Incoming::Ignore => Ok(None),
        }
    }

    async fn handle_server_request(
        &mut self,
        id: Value,
        method: String,
        _params: Value,
    ) -> Result<()> {
        // Approvals are fail-closed: decline known approval requests and return
        // an error for any other interactive server request.
        if let Some(result) = protocol::approval_decline(&method) {
            self.reply_result(&id, result).await
        } else {
            self.reply_error(
                &id,
                -32601,
                "Navo does not allow interactive app-server requests",
            )
            .await
        }
    }

    fn handle_notification(&mut self, method: String, params: Value) {
        match method.as_str() {
            "turn/completed" => self.handle_turn_completed(&params),
            "thread/tokenUsage/updated" => {
                if let Some(usage) = protocol::token_usage(&params) {
                    self.usage = Some(usage);
                }
            }
            "item/completed" => {
                let text = params
                    .get("item")
                    .and_then(protocol::agent_message_text)
                    .map(str::to_string);
                if let Some(text) = text.filter(|text| !text.trim().is_empty()) {
                    let item_id = params
                        .pointer("/item/id")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let had_deltas = self
                        .streamed
                        .get(&item_id)
                        .is_some_and(|streamed| !streamed.is_empty());
                    if !had_deltas {
                        report_live(&text);
                    }
                    self.answer = text;
                }
            }
            "error" => {
                let message = params
                    .get("error")
                    .filter(|error| !error.is_null())
                    .map(protocol::error_text)
                    .or_else(|| {
                        params
                            .get("message")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    });
                if let Some(message) = message.filter(|m| !m.trim().is_empty()) {
                    report_live(&format!("\n› {message}\n"));
                    self.last_error = Some(message);
                }
            }
            other if protocol::is_agent_delta(other) => {
                let delta = params
                    .get("delta")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if !delta.is_empty() {
                    let item_id = params
                        .get("itemId")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    if !self.streamed.contains_key(&item_id) {
                        self.stream_order.push(item_id.clone());
                    }
                    self.streamed.entry(item_id).or_default().push_str(delta);
                    report_live(delta);
                }
            }
            _ => {}
        }
    }

    fn handle_turn_completed(&mut self, params: &Value) {
        let thread_mismatch = params
            .get("threadId")
            .and_then(Value::as_str)
            .is_some_and(|thread| self.thread_id.as_deref() != Some(thread));
        if thread_mismatch {
            return;
        }
        let turn = params.get("turn").cloned().unwrap_or(Value::Null);
        let turn_mismatch = turn
            .get("id")
            .and_then(Value::as_str)
            .or_else(|| params.get("turnId").and_then(Value::as_str))
            .is_some_and(|turn_id| self.turn_id.as_deref() != Some(turn_id));
        if turn_mismatch {
            return;
        }
        let status = turn
            .get("status")
            .or_else(|| params.get("status"))
            .and_then(Value::as_str)
            .unwrap_or("completed")
            .to_ascii_lowercase();
        if status == "inprogress" {
            return;
        }
        // Use the terminal turn snapshot as a fallback when individual item
        // notifications were not delivered.
        if let Some(items) = turn.get("items").and_then(Value::as_array) {
            for item in items {
                if let Some(text) =
                    protocol::agent_message_text(item).filter(|text| !text.trim().is_empty())
                {
                    self.answer = text.to_string();
                }
            }
        }
        let answer = self.final_answer();
        let result = match status.as_str() {
            "completed" | "complete" | "succeeded" => {
                if answer.trim().is_empty() {
                    Err(anyhow!("No response from codex"))
                } else {
                    Ok(answer.trim().to_string())
                }
            }
            "failed" => {
                let message = turn
                    .get("error")
                    .filter(|error| !error.is_null())
                    .map(protocol::error_text)
                    .or_else(|| self.last_error.clone())
                    .filter(|message| !message.trim().is_empty())
                    .unwrap_or_else(|| "Codex turn failed".to_string());
                Err(anyhow!("{message}"))
            }
            "interrupted" => Err(anyhow!("Codex turn was interrupted")),
            other => Err(anyhow!("Codex turn ended with status {other}")),
        };
        self.turn_active = false;
        self.steer.mark_turn_finished();
        self.resolve_pending_steers(SteerOutcome::Unknown {
            reason: "The Codex turn finished before confirming the instruction".into(),
        });
        self.turn_result = Some(result);
    }

    fn final_answer(&self) -> String {
        if !self.answer.trim().is_empty() {
            return self.answer.trim().to_string();
        }
        for item_id in self.stream_order.iter().rev() {
            if let Some(text) = self.streamed.get(item_id) {
                if !text.trim().is_empty() {
                    return text.trim().to_string();
                }
            }
        }
        String::new()
    }

    fn resolve_pending_steers(&mut self, outcome: SteerOutcome) {
        for (_, pending) in self.pending_steers.drain() {
            let _ = pending.reply.send(outcome.clone());
        }
    }

    async fn handle_steer_command(&mut self, command: SteerRequest) -> Result<()> {
        let (Some(thread_id), Some(turn_id)) = (self.thread_id.clone(), self.turn_id.clone())
        else {
            let _ = command.reply.send(SteerOutcome::Rejected {
                reason: "Codex turn is not ready for steering yet".into(),
            });
            return Ok(());
        };
        if !self.turn_active {
            let _ = command.reply.send(SteerOutcome::Rejected {
                reason: "The Codex turn has already finished".into(),
            });
            return Ok(());
        }
        self.prompt_bytes = self.prompt_bytes.saturating_add(command.text.len() as u64);
        if let Some(call) = self.reservation.as_mut() {
            call.mark_prompt_bytes(self.prompt_bytes);
        }
        let params = protocol::steer_params(&thread_id, &turn_id, &command.text);
        match self.send_request("turn/steer", params).await {
            Ok(id) => {
                self.pending_steers.insert(
                    id,
                    PendingSteer {
                        reply: command.reply,
                        expected_turn_id: turn_id,
                    },
                );
            }
            Err(err) => {
                let _ = command.reply.send(SteerOutcome::Rejected {
                    reason: protocol::truncate_error(&format!("{err:#}")),
                });
                return Err(err);
            }
        }
        Ok(())
    }

    fn handle_response(&mut self, id: u64, outcome: std::result::Result<Value, String>) {
        let Some(pending) = self.pending_steers.remove(&id) else {
            return;
        };
        let result = match outcome {
            Err(message) => SteerOutcome::Rejected {
                reason: protocol::truncate_error(&message),
            },
            Ok(result) => match protocol::steered_turn_id(&result) {
                Some(turn_id) if turn_id == pending.expected_turn_id => {
                    SteerOutcome::Delivered { turn_id }
                }
                Some(turn_id) => SteerOutcome::Rejected {
                    reason: format!(
                        "Codex confirmed a different turn id ({turn_id}) instead of {}",
                        pending.expected_turn_id
                    ),
                },
                None => SteerOutcome::Rejected {
                    reason: "Codex did not confirm which turn received the instruction".into(),
                },
            },
        };
        let _ = pending.reply.send(result);
    }

    fn exit_error(&mut self) -> anyhow::Error {
        let status = match self.child.try_wait() {
            Ok(Some(status)) => format!(" with {}", describe_status(status)),
            _ => String::new(),
        };
        let tail = self
            .stderr
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let tail: String = tail
            .chars()
            .rev()
            .take(2000)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        let tail = tail.trim();
        if tail.is_empty() {
            anyhow!("Codex app-server exited{status} before the turn completed")
        } else {
            anyhow!("Codex app-server exited{status} before the turn completed: {tail}")
        }
    }
}

impl Drop for Drive {
    fn drop(&mut self) {
        self.steer.close();
    }
}

fn report_live(text: &str) {
    let _ = crate::runtime::PROGRESS.try_with(|progress| progress(text));
}

fn describe_status(status: ExitStatus) -> String {
    status
        .code()
        .map(|code| format!("status {code}"))
        .unwrap_or_else(|| "terminated".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_override_is_extracted_from_cli_arguments() {
        let args: Vec<String> = ["exec", "--json", "--model", "gpt-5-codex"]
            .into_iter()
            .map(String::from)
            .collect();
        assert_eq!(model_from_args(&args).as_deref(), Some("gpt-5-codex"));
        let long: Vec<String> = vec!["--model=gpt-5".into()];
        assert_eq!(model_from_args(&long).as_deref(), Some("gpt-5"));
        assert_eq!(model_from_args(&["--json".into()]), None);
    }
}
