//! Subprocess wrapper for local Claude Code / Codex CLI agents.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::config::AgentCliConfig;
use crate::mailbox::AgentMessage;
use crate::runtime::budget;

/// Everything an agent needs for one turn.
pub struct AgentTurnInput<'a> {
    /// Current agent name (`claude` or `codex`).
    pub agent: &'a str,
    /// Peer agent name.
    pub peer: &'a str,
    /// Original user task.
    pub task: &'a str,
    /// Directory holding message files and transcript for this run.
    pub run_dir: &'a Path,
    /// Shared workspace cwd.
    pub workspace: &'a Path,
    /// Helper executable path for `say`.
    pub helper_command: &'a str,
    /// Messages addressed to this agent since its last turn.
    pub inbox: &'a [AgentMessage],
    /// Recent transcript excerpt for context.
    pub recent_transcript: &'a str,
    /// Whether a peer agent is participating in this run.
    pub peer_enabled: bool,
}

/// Parsed result of one agent turn.
#[derive(Debug, Clone)]
pub struct TurnResult {
    /// Raw captured agent output.
    pub raw_output: String,
    /// Text after `FINAL:` when present.
    pub final_text: Option<String>,
    /// Whether the agent explicitly asked to wait for its peer.
    pub wait: bool,
    /// Wall-clock turn duration.
    pub duration: Duration,
}

/// Render the prompt sent to an agent on stdin.
pub fn build_prompt(input: &AgentTurnInput<'_>) -> String {
    // A direct reply is already the CLI's final message. Repeating the run
    // transcript here would also duplicate the conversation and the request.
    if !input.peer_enabled {
        return format!(
            "Reply directly to the user's latest message in their language. \
             Use earlier conversation only when relevant. For greetings and casual chat, \
             respond naturally and briefly without inspecting files or reporting project status. \
             For work requests, do the requested work in the current directory. \
             Give the user your answer once, without a separate status summary. \
             Do not expose secrets or credentials.\n\n{}",
            input.task.trim()
        );
    }
    let mut prompt = String::new();
    prompt.push_str(&format!(
        "You are {agent} collaborating with peer {peer} on one shared task.\n\n",
        agent = input.agent,
        peer = input.peer
    ));
    prompt.push_str(&format!("Task:\n{}\n\n", input.task.trim()));
    prompt.push_str(&format!(
        "Shared workspace (both agents read/write here): {}\nRun directory: {}\n\n",
        input.workspace.display(),
        input.run_dir.display()
    ));
    prompt.push_str(&format!(
        "You can message {} by running this command in the workspace:\n  \"{}\" say --run-dir \"{}\" --from {} --to {} --text \"<message>\"\n\n",
        input.peer,
        input.helper_command,
        input.run_dir.display(),
        input.agent,
        input.peer
    ));
    prompt.push_str(
        "Rules:\n\
- Work on the task in the shared workspace. Files you write are visible to your peer.\n\
- Use the say command to ask your peer for review, information, or to hand off work.\n\
- Messages sent to you by your peer appear under \"Inbox messages\" on your next turn.\n\
- If you need your peer's reply before finishing, end your response with a line: WAIT\n\
- When finished, start the complete reply with FINAL: on its own line. Everything after it goes to the user. Do not append a separate summary.\n\
- Do not put secret keys, tokens, or credentials in messages or files.\n\n",
    );
    if input.inbox.is_empty() {
        prompt.push_str("Inbox messages: (none)\n");
    } else {
        prompt.push_str("Inbox messages since your last turn:\n");
        for message in input.inbox {
            prompt.push_str(&format!(
                "- from {}: {}\n",
                message.from,
                message.text.replace('\n', " ")
            ));
        }
    }
    if !input.recent_transcript.trim().is_empty() {
        prompt.push_str("\nRecent transcript excerpt:\n");
        prompt.push_str(input.recent_transcript.trim());
        prompt.push('\n');
    }
    prompt
}

/// Extract the final answer after a `FINAL:` marker (case-insensitive).
pub fn parse_final(raw: &str) -> Option<String> {
    let lower = raw.to_ascii_lowercase();
    let index = lower.find("final:")?;
    let rest = raw[index + "final:".len()..].trim();
    if rest.is_empty() {
        None
    } else {
        Some(rest.to_string())
    }
}

/// Detect an explicit `WAIT` line.
pub fn parse_wait(raw: &str) -> bool {
    raw.lines().any(|line| {
        let trimmed = line.trim();
        trimmed.eq_ignore_ascii_case("wait") || trimmed.to_ascii_uppercase().starts_with("WAIT:")
    })
}

/// Snapshot of everything a turn needs after the caller's borrowed input can
/// be released. Owning these values keeps borrowed `&str` data out of the
/// subprocess future, which must be `Send + 'static` for spawned tasks.
struct TurnRequest {
    config: AgentCliConfig,
    timeout: Duration,
    helper_command: String,
    agent: String,
    peer: String,
    task: String,
    run_dir: PathBuf,
    workspace: PathBuf,
    peer_enabled: bool,
    prompt: String,
}

impl TurnRequest {
    fn new(
        config: &AgentCliConfig,
        timeout: Duration,
        helper_command: &str,
        input: &AgentTurnInput<'_>,
        prompt: String,
    ) -> Self {
        Self {
            config: config.clone(),
            timeout,
            helper_command: helper_command.to_string(),
            agent: input.agent.to_string(),
            peer: input.peer.to_string(),
            task: input.task.to_string(),
            run_dir: input.run_dir.to_path_buf(),
            workspace: input.workspace.to_path_buf(),
            peer_enabled: input.peer_enabled,
            prompt,
        }
    }
}

/// Execute one agent turn with a bounded timeout.
pub fn run_turn(
    config: &AgentCliConfig,
    timeout: Duration,
    helper_command: &str,
    input: &AgentTurnInput<'_>,
) -> impl std::future::Future<Output = Result<TurnResult>> + Send + 'static {
    let request = TurnRequest::new(config, timeout, helper_command, input, build_prompt(input));
    run_turn_owned(request)
}

/// Verification supplies its own phase-specific instructions and verdict format.
pub(crate) fn run_delivery_turn(
    config: &AgentCliConfig,
    timeout: Duration,
    input: &AgentTurnInput<'_>,
) -> impl std::future::Future<Output = Result<TurnResult>> + Send + 'static {
    let request = TurnRequest::new(
        config,
        timeout,
        input.helper_command,
        input,
        input.task.to_string(),
    );
    run_turn_owned(request)
}

/// Capture one subprocess using only owned values so the returned future is
/// independent of any caller borrow.
async fn capture_process(
    mut child: tokio::process::Child,
    mut stdin: tokio::process::ChildStdin,
    stdout: tokio::process::ChildStdout,
    stderr: tokio::process::ChildStderr,
    prompt: Vec<u8>,
    structured: bool,
) -> std::io::Result<(std::process::ExitStatus, String, String)> {
    // Drain both pipes while writing the prompt. A chatty CLI may fill either
    // OS buffer before it finishes consuming stdin.
    let write = async move {
        stdin.write_all(&prompt).await?;
        drop(stdin);
        Ok::<_, std::io::Error>(())
    };
    let (status, text, errors, _) = tokio::try_join!(
        child.wait(),
        crate::runtime::read_output(stdout, structured),
        crate::runtime::capture_tail(stderr),
        write
    )?;
    Ok((status, text, errors))
}

async fn run_turn_owned(request: TurnRequest) -> Result<TurnResult> {
    let TurnRequest {
        config,
        timeout,
        helper_command,
        agent,
        peer,
        task,
        run_dir,
        workspace,
        peer_enabled,
        prompt,
    } = request;
    let started = Instant::now();
    // Preflight checks and reserves one paid call before the process starts.
    let mut reservation = budget::reserve_call()?;
    let last_message_path = run_dir.join(format!("{agent}-last-message.txt"));
    let last_message_enabled = config.args.iter().any(|arg| arg.contains("{last_message}"));
    if last_message_enabled {
        let _ = std::fs::remove_file(&last_message_path);
    }
    let args: Vec<String> = config
        .args
        .iter()
        .map(|arg| {
            arg.replace("{workspace}", &workspace.display().to_string())
                .replace("{last_message}", &last_message_path.display().to_string())
        })
        .collect();

    let mut command = Command::new(&config.program);
    command
        .args(&args)
        .current_dir(&workspace)
        .env("AGENT_HUB_RUN_DIR", &run_dir)
        .env("AGENT_HUB_WORKSPACE", &workspace)
        .env("AGENT_HUB_AGENT", &agent)
        .env("AGENT_HUB_PEER", &peer)
        .env(
            "AGENT_HUB_PEER_ENABLED",
            if peer_enabled { "1" } else { "0" },
        )
        .env("AGENT_HUB_TASK", &task)
        .env("AGENT_HUB_HELPER", &helper_command)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = command.spawn().with_context(|| {
        format!(
            "failed to spawn agent '{agent}' (program '{}')",
            config.program
        )
    })?;
    if let Some(call) = reservation.as_mut() {
        call.mark_started();
    }
    #[cfg(windows)]
    let _job = crate::runtime::process_tree::attach(&child)
        .context("Cannot supervise agent process tree")?;
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let structured = args.iter().any(|s| s == "stream-json" || s == "--json");

    // Child processes and their job objects are dropped on timeout, which
    // terminates the supervised process tree before returning the error.
    let budget_remaining = budget::remaining();
    let (effective_timeout, budget_limited) = match budget_remaining {
        Some(remaining) if remaining <= timeout => (remaining, true),
        _ => (timeout, false),
    };
    let (status, stdout, errors) = match tokio::time::timeout(
        effective_timeout,
        capture_process(
            child,
            stdin,
            stdout,
            stderr,
            prompt.into_bytes(),
            structured,
        ),
    )
    .await
    {
        Ok(result) => result?,
        Err(_) if budget_limited => {
            budget::stop(budget::STOP_MAX_SECONDS);
            return Err(anyhow!(
                "agent '{agent}' timed out after {}ms: execution time limit reached",
                effective_timeout.as_millis()
            ));
        }
        Err(_) => {
            return Err(anyhow!(
                "agent '{agent}' timed out after {}ms and was terminated",
                timeout.as_millis()
            ));
        }
    };
    if let Some(active) = budget::current() {
        active.finish_usage_check()?;
    }
    if !status.success() {
        let tail: String = errors
            .chars()
            .rev()
            .take(2000)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        bail!(
            "agent '{agent}' exited with status {}: {}",
            status
                .code()
                .map(|code| code.to_string())
                .unwrap_or_else(|| "terminated".to_string()),
            tail.trim()
        );
    }

    let stdout = stdout.trim().to_string();
    let raw_output = if last_message_enabled {
        match std::fs::read_to_string(&last_message_path) {
            Ok(text) if !text.trim().is_empty() => text.trim().to_string(),
            _ => stdout,
        }
    } else {
        stdout
    };

    // A CLI can create an empty last-message file before failing to reply.
    if structured && raw_output.is_empty() {
        bail!("No response from {agent}");
    }
    // Protocol words quoted in chat or code samples are ordinary text.
    // Delivery validates its own explicit verdict against the raw message.
    let final_text = peer_enabled.then(|| parse_final(&raw_output)).flatten();
    let wait = peer_enabled && parse_wait(&raw_output);
    Ok(TurnResult {
        raw_output,
        final_text,
        wait,
        duration: started.elapsed(),
    })
}

/// Read stdin to EOF (used by `mock-agent`).
pub async fn read_stdin() -> Result<String> {
    use tokio::io::AsyncReadExt;
    let mut buffer = String::new();
    tokio::io::stdin()
        .read_to_string(&mut buffer)
        .await
        .context("failed to read stdin")?;
    if buffer.trim().is_empty() {
        return Err(anyhow!("no prompt provided on stdin"));
    }
    Ok(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_send_static<T: Send + 'static>(_: T) {}

    #[test]
    fn turn_futures_are_owned_send_and_static() {
        let config = AgentCliConfig {
            program: "agent".into(),
            args: Vec::new(),
        };
        let workspace = std::path::Path::new(".");
        let input = AgentTurnInput {
            agent: "claude",
            peer: "codex",
            task: "task",
            run_dir: workspace,
            workspace,
            helper_command: "navo",
            inbox: &[],
            recent_transcript: "",
            peer_enabled: true,
        };
        assert_send_static(run_turn(
            &config,
            std::time::Duration::from_secs(1),
            "navo",
            &input,
        ));
        assert_send_static(run_delivery_turn(
            &config,
            std::time::Duration::from_secs(1),
            &input,
        ));
    }
}
