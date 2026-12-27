//! Subprocess wrapper for local Claude Code / Codex CLI agents.

use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::config::AgentCliConfig;
use crate::mailbox::AgentMessage;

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

/// Execute one agent turn with a bounded timeout.
pub async fn run_turn(
    config: &AgentCliConfig,
    timeout: Duration,
    helper_command: &str,
    input: &AgentTurnInput<'_>,
) -> Result<TurnResult> {
    run_prompt(config, timeout, helper_command, input, &build_prompt(input)).await
}

/// Verification supplies its own phase-specific instructions and verdict format.
pub(crate) async fn run_delivery_turn(
    config: &AgentCliConfig,
    timeout: Duration,
    input: &AgentTurnInput<'_>,
) -> Result<TurnResult> {
    run_prompt(config, timeout, input.helper_command, input, input.task).await
}

async fn run_prompt(
    config: &AgentCliConfig,
    timeout: Duration,
    helper_command: &str,
    input: &AgentTurnInput<'_>,
    prompt: &str,
) -> Result<TurnResult> {
    let started = Instant::now();
    let last_message_path = input
        .run_dir
        .join(format!("{}-last-message.txt", input.agent));
    let last_message_enabled = config.args.iter().any(|arg| arg.contains("{last_message}"));
    if last_message_enabled {
        let _ = std::fs::remove_file(&last_message_path);
    }
    let args: Vec<String> = config
        .args
        .iter()
        .map(|arg| {
            arg.replace("{workspace}", &input.workspace.display().to_string())
                .replace("{last_message}", &last_message_path.display().to_string())
        })
        .collect();

    let mut command = Command::new(&config.program);
    command
        .args(&args)
        .current_dir(input.workspace)
        .env("AGENT_HUB_RUN_DIR", input.run_dir)
        .env("AGENT_HUB_WORKSPACE", input.workspace)
        .env("AGENT_HUB_AGENT", input.agent)
        .env("AGENT_HUB_PEER", input.peer)
        .env(
            "AGENT_HUB_PEER_ENABLED",
            if input.peer_enabled { "1" } else { "0" },
        )
        .env("AGENT_HUB_TASK", input.task)
        .env("AGENT_HUB_HELPER", helper_command)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = command.spawn().with_context(|| {
        format!(
            "failed to spawn agent '{}' (program '{}')",
            input.agent, config.program
        )
    })?;
    #[cfg(windows)]
    let _job = crate::runtime::process_tree::attach(&child)
        .context("Cannot supervise agent process tree")?;
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let structured = args.iter().any(|s| s == "stream-json" || s == "--json");
    let capture = async {
        // Drain both pipes while writing the prompt. A chatty CLI may fill
        // either OS buffer before it finishes consuming stdin.
        let write = async move {
            stdin.write_all(prompt.as_bytes()).await?;
            drop(stdin);
            Ok::<_, std::io::Error>(())
        };
        let (status, text, errors, _) = tokio::try_join!(
            child.wait(),
            crate::runtime::read_output(stdout, structured),
            crate::runtime::capture_tail(stderr),
            write
        )?;
        Ok::<_, std::io::Error>((status, text, errors))
    };
    let (status, stdout, errors) =
        tokio::time::timeout(timeout, capture).await.map_err(|_| {
            anyhow!(
                "agent '{}' timed out after {}ms and was terminated",
                input.agent,
                timeout.as_millis()
            )
        })??;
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
            "agent '{}' exited with status {}: {}",
            input.agent,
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
        bail!("No response from {}", input.agent);
    }
    // Protocol words quoted in chat or code samples are ordinary text.
    // Delivery validates its own explicit verdict against the raw message.
    let final_text = input
        .peer_enabled
        .then(|| parse_final(&raw_output))
        .flatten();
    let wait = input.peer_enabled && parse_wait(&raw_output);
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
