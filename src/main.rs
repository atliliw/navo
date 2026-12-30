//! `navo` CLI: desktop workbench, optional A2A endpoint, and messaging helpers.
#![cfg_attr(all(windows, feature = "desktop"), windows_subsystem = "windows")]

use std::io::Read;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use clap::{Parser, Subcommand};
use lc_a2a::{A2AClient, A2AMessage};
use navo::{inbox_for, mock_agent, send_message, AgentCliConfig, HubConfig};

#[derive(Parser)]
#[command(
    name = "navo",
    about = "Codex-Desktop-like local workbench where Claude Code and Codex collaborate on one task"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Launch the local desktop workbench (web UI on 127.0.0.1).
    Serve(ServeArgs),
    /// Expose the hub as an A2A HTTP service (agent card + JSON-RPC).
    A2a(A2aArgs),
    /// Submit one task to a running A2A hub and wait for the final answer.
    Task(TaskArgs),
    /// Append a message for the peer agent (used from agent prompts).
    Say(SayArgs),
    /// Print messages addressed to one agent.
    Inbox(InboxArgs),
    /// Deterministic mock agent used by tests and `--mock` demos.
    #[command(hide = true)]
    MockAgent(MockAgentArgs),
}

#[derive(Parser, Clone)]
struct AgentOverrides {
    /// Shared workspace for both agents.
    #[arg(long, default_value = ".")]
    workspace: PathBuf,
    /// Optional bearer token for the A2A endpoint.
    #[arg(long)]
    auth_token: Option<String>,
    /// Override the Claude Code executable.
    #[arg(long)]
    claude_bin: Option<String>,
    /// Replace Claude Code args (repeatable).
    #[arg(long = "claude-arg", num_args = 1)]
    claude_arg: Vec<String>,
    /// Override the Codex executable.
    #[arg(long)]
    codex_bin: Option<String>,
    /// Replace Codex args (repeatable).
    #[arg(long = "codex-arg", num_args = 1)]
    codex_arg: Vec<String>,
    /// Primary (lead) agent: claude or codex.
    #[arg(long, default_value = "claude")]
    lead: String,
    /// Disable the peer review turn (single-agent mode).
    #[arg(long)]
    no_peer_review: bool,
    /// Maximum lead/peer rounds.
    #[arg(long, default_value_t = 3)]
    max_rounds: usize,
    /// Per-agent-turn timeout in seconds.
    #[arg(long, default_value_t = 900)]
    turn_timeout_secs: u64,
    /// Use deterministic mock agents (no model calls; for demos/tests).
    #[arg(long)]
    mock: bool,
    /// Opt in to the Codex app-server stdio runner for single-agent Codex chat.
    #[arg(long)]
    codex_app_server: bool,
    /// Optional executable override for the Codex app-server runner.
    #[arg(long)]
    codex_app_server_program: Option<String>,
    /// Replace the Codex app-server argument list (repeatable).
    #[arg(long = "codex-app-server-arg", num_args = 1)]
    codex_app_server_arg: Vec<String>,
}

#[derive(Parser)]
struct ServeArgs {
    #[command(flatten)]
    agents: AgentOverrides,
    /// Local UI port.
    #[arg(long, default_value_t = 8090)]
    port: u16,
    /// Directory to persist session JSON files.
    #[arg(long)]
    data_dir: Option<PathBuf>,
    /// Do not open the browser automatically.
    #[arg(long)]
    no_open: bool,
}

#[derive(Parser)]
struct A2aArgs {
    #[command(flatten)]
    agents: AgentOverrides,
    /// Bind host.
    #[arg(long, default_value = "127.0.0.1")]
    bind: String,
    /// Bind port.
    #[arg(long, default_value_t = 8080)]
    port: u16,
}

#[derive(Parser)]
struct TaskArgs {
    /// Hub endpoint, e.g. http://127.0.0.1:8080.
    #[arg(long, default_value = "http://127.0.0.1:8080")]
    endpoint: String,
    /// Bearer token when the hub requires auth.
    #[arg(long)]
    auth_token: Option<String>,
    /// Overall wait timeout in seconds.
    #[arg(long, default_value_t = 1800)]
    timeout_secs: u64,
    /// Task text (quote it or pass multiple words).
    #[arg(required = true)]
    prompt: Vec<String>,
}

#[derive(Parser)]
struct SayArgs {
    /// Run directory containing the message mailbox.
    #[arg(long)]
    run_dir: PathBuf,
    /// Sender agent name.
    #[arg(long)]
    from: String,
    /// Recipient agent name.
    #[arg(long)]
    to: String,
    /// Message body.
    #[arg(long)]
    text: String,
}

#[derive(Parser)]
struct InboxArgs {
    /// Run directory containing the message mailbox.
    #[arg(long)]
    run_dir: PathBuf,
    /// Agent whose messages should be printed.
    #[arg(long)]
    agent: String,
}

#[derive(Parser)]
struct MockAgentArgs {
    /// Mock role: claude or codex.
    #[arg(long, default_value = "claude")]
    role: String,
    /// Scenario: collab, echo, sleep, fail.
    #[arg(long, default_value = "collab")]
    scenario: String,
    /// Optional prompt argument; stdin is used by the hub runner.
    prompt: Option<String>,
}

fn mock_cli(exe: &str, role: &str, scenario: &str) -> AgentCliConfig {
    AgentCliConfig {
        program: exe.to_string(),
        args: vec![
            "mock-agent".to_string(),
            "--role".to_string(),
            role.to_string(),
            "--scenario".to_string(),
            scenario.to_string(),
        ],
    }
}

fn build_hub(overrides: AgentOverrides) -> Result<HubConfig> {
    let mut config = HubConfig::new(&overrides.workspace);
    config.auth_token = overrides
        .auth_token
        .or_else(|| std::env::var("AGENT_HUB_TOKEN").ok());
    let lead = overrides.lead.to_ascii_lowercase();
    if lead != "claude" && lead != "codex" {
        return Err(anyhow!("--lead must be 'claude' or 'codex'"));
    }
    config.lead_agent = lead;
    config.peer_review = !overrides.no_peer_review;
    config.max_rounds = overrides.max_rounds.max(1);
    config.turn_timeout = Duration::from_secs(overrides.turn_timeout_secs.max(1));
    if overrides.codex_app_server {
        config.codex_app_server = true;
    }
    if let Some(program) = overrides.codex_app_server_program {
        config.codex_app_server_program = Some(program);
    }
    if !overrides.codex_app_server_arg.is_empty() {
        config.codex_app_server_args = overrides.codex_app_server_arg;
    }
    if overrides.mock {
        let exe = std::env::current_exe()
            .context("cannot resolve current executable for --mock")?
            .display()
            .to_string();
        config.claude = mock_cli(&exe, "claude", "collab");
        config.codex = mock_cli(&exe, "codex", "collab");
    } else {
        if let Some(bin) = overrides.claude_bin {
            config.claude.program = bin;
        }
        if !overrides.claude_arg.is_empty() {
            config.claude.args = overrides.claude_arg;
        }
        if let Some(bin) = overrides.codex_bin {
            config.codex.program = bin;
        }
        if !overrides.codex_arg.is_empty() {
            config.codex.args = overrides.codex_arg;
        }
    }
    Ok(config)
}

fn default_data_dir() -> PathBuf {
    if let Some(profile) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
        return PathBuf::from(profile).join(".agent-hub-desktop");
    }
    std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join(".agent-hub-desktop")
}

async fn run_task(args: TaskArgs) -> Result<()> {
    let prompt = args.prompt.join(" ");
    if prompt.trim().is_empty() {
        return Err(anyhow!("task prompt must not be empty"));
    }
    let token = args
        .auth_token
        .or_else(|| std::env::var("AGENT_HUB_TOKEN").ok());
    let mut builder = A2AClient::builder(&args.endpoint);
    if let Some(token) = token {
        builder = builder.bearer_token(token);
    }
    let client = builder
        .build()
        .map_err(|err| anyhow!("client build failed: {err}"))?;
    let result = client
        .send_task_and_wait(
            A2AMessage::user(prompt),
            Duration::from_secs(args.timeout_secs.max(1)),
        )
        .await
        .map_err(|err| anyhow!("task failed: {err}"))?;
    println!("{}", result.output);
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    #[cfg(all(windows, feature = "desktop"))]
    match std::env::args_os().skip(1).collect::<Vec<_>>().as_slice() {
        [] => return navo::app::desktop::launch(true).await,
        [flag] if flag == "--no-open" => return navo::app::desktop::launch(false).await,
        _ => {}
    }
    let cli = Cli::parse();
    match cli.command {
        Commands::Serve(args) => {
            let mock = args.agents.mock;
            let hub = build_hub(args.agents)?;
            let data_dir = args.data_dir.unwrap_or_else(default_data_dir);
            std::fs::create_dir_all(&data_dir)
                .with_context(|| format!("create data dir {}", data_dir.display()))?;
            navo::serve_desktop(hub, data_dir, args.port, mock, !args.no_open).await
        }
        Commands::A2a(args) => {
            let mut hub = build_hub(args.agents)?;
            hub.bind = args.bind;
            hub.port = args.port;
            navo::serve(hub).await
        }
        Commands::Task(args) => run_task(args).await,
        Commands::Say(args) => {
            let message = send_message(&args.run_dir, &args.from, &args.to, &args.text)?;
            println!("{}", message.id);
            Ok(())
        }
        Commands::Inbox(args) => {
            let messages = inbox_for(&args.run_dir, &args.agent)?;
            println!("{}", serde_json::to_string_pretty(&messages)?);
            Ok(())
        }
        Commands::MockAgent(args) => {
            let prompt = match args.prompt {
                Some(prompt) if !prompt.trim().is_empty() => prompt,
                _ => {
                    let mut stdin = String::new();
                    std::io::stdin()
                        .read_to_string(&mut stdin)
                        .context("failed to read prompt from stdin")?;
                    if stdin.trim().is_empty() {
                        return Err(anyhow!(
                            "mock-agent requires a prompt on stdin or as argument"
                        ));
                    }
                    stdin
                }
            };
            mock_agent::run_mock(&args.role, &args.scenario, &prompt)
        }
    }
}
