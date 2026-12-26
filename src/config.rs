//! Configuration for the local Navo.

use std::path::PathBuf;
use std::time::Duration;

/// How one local CLI agent is invoked.
#[derive(Debug, Clone)]
pub struct AgentCliConfig {
    /// Executable name or path (`claude`, `claude.cmd`, `codex`, ...).
    pub program: String,
    /// Arguments passed before the prompt (the prompt itself is written to stdin).
    ///
    /// `{workspace}` and `{last_message}` placeholders are expanded per turn.
    pub args: Vec<String>,
}

impl AgentCliConfig {
    /// Default Claude Code non-interactive invocation.
    ///
    /// The prompt is written to stdin (`-p` reads stdin when no positional
    /// prompt is given), so options with variadic values stay unambiguous.
    pub fn claude_default() -> Self {
        let program = if cfg!(windows) {
            "claude.cmd"
        } else {
            "claude"
        };
        Self {
            program: program.to_string(),
            args: vec![
                "-p".into(),
                "--output-format".into(),
                "stream-json".into(),
                "--verbose".into(),
                "--include-partial-messages".into(),
                "--permission-mode".into(),
                "acceptEdits".into(),
                "--allowedTools".into(),
                "Bash(*)".into(),
                "Read".into(),
                "Write".into(),
                "Edit".into(),
                "Glob".into(),
                "Grep".into(),
                "--add-dir".into(),
                "{workspace}".into(),
            ],
        }
    }

    /// Default Codex non-interactive invocation (`codex exec`).
    ///
    /// `--output-last-message` gives a clean final agent message even when
    /// Codex also prints progress to stdout.
    pub fn codex_default() -> Self {
        let program = if cfg!(windows) { "codex.cmd" } else { "codex" };
        Self {
            program: program.to_string(),
            args: vec![
                "exec".into(),
                "--json".into(),
                "--skip-git-repo-check".into(),
                "--sandbox".into(),
                "workspace-write".into(),
                "--color".into(),
                "never".into(),
                "-C".into(),
                "{workspace}".into(),
                "--output-last-message".into(),
                "{last_message}".into(),
            ],
        }
    }
}

/// Top-level hub configuration.
#[derive(Debug, Clone)]
pub struct HubConfig {
    pub roles: std::collections::HashMap<String, String>,
    /// Shared workspace given to both agents as their working directory.
    pub workspace: PathBuf,
    /// Claude Code CLI configuration.
    pub claude: AgentCliConfig,
    /// Codex CLI configuration.
    pub codex: AgentCliConfig,
    /// Primary (lead) agent: `claude` or `codex`.
    pub lead_agent: String,
    /// Whether the other agent gets a review turn (false = single-agent mode).
    pub peer_review: bool,
    /// Maximum lead/peer rounds before returning the best available answer.
    pub max_rounds: usize,
    /// Per-agent-turn timeout.
    pub turn_timeout: Duration,
    /// Optional bearer token required by the A2A server and sent by the client.
    pub auth_token: Option<String>,
    /// A2A server bind host.
    pub bind: String,
    /// A2A server port.
    pub port: u16,
    /// Absolute path to the `navo` executable injected into agent prompts
    /// so they can call the `say` helper.
    pub helper_command: String,
}

impl HubConfig {
    /// Build defaults for the given workspace.
    pub fn new(workspace: impl Into<PathBuf>) -> Self {
        let helper_command = std::env::current_exe()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| "navo".to_string());
        Self {
            roles: Default::default(),
            workspace: {
                let path = workspace.into();
                std::path::absolute(&path).unwrap_or(path)
            },
            claude: AgentCliConfig::claude_default(),
            codex: AgentCliConfig::codex_default(),
            lead_agent: "claude".to_string(),
            peer_review: true,
            max_rounds: 4,
            turn_timeout: Duration::from_secs(900),
            auth_token: None,
            bind: "127.0.0.1".to_string(),
            port: 8080,
            helper_command,
        }
    }
}
