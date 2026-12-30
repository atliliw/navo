//! Configuration for the local Navo.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

/// Probe paths without running a CLI, opening a sign-in prompt or reading credentials.
pub(crate) fn locate(program: &str) -> Option<PathBuf> {
    let file = std::path::Path::new(program);
    let usable = |path: &std::path::Path| {
        path.metadata().is_ok_and(|m| {
            // Skip Windows Store execution aliases that only open the installer.
            m.is_file() && !(cfg!(windows) && m.len() == 0)
        })
    };
    if file.is_absolute() {
        return usable(file).then(|| file.to_owned());
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|p| p.is_absolute())
        .map(|p| p.join(file))
        .find(|p| usable(p))
}

fn default_program(name: &str) -> String {
    if !cfg!(windows) {
        return name.into();
    }
    let shim = format!("{name}.cmd");
    let native = format!("{name}.exe");
    if locate(&shim).is_none() && locate(&native).is_some() {
        native
    } else {
        shim
    }
}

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
        Self {
            program: default_program("claude"),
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
        Self {
            program: default_program("codex"),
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

/// Treat a small set of conventional truthy environment values as enabled.
fn env_enabled(name: &str) -> bool {
    let Some(value) = std::env::var_os(name) else {
        return false;
    };
    matches!(
        value.to_string_lossy().trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Top-level hub configuration.
#[derive(Debug, Clone)]
pub struct HubConfig {
    pub roles: HashMap<String, String>,
    /// Shared workspace given to both agents as their working directory.
    pub workspace: PathBuf,
    /// Claude Code CLI configuration.
    pub claude: AgentCliConfig,
    /// Codex CLI configuration.
    pub codex: AgentCliConfig,
    /// Primary (lead) agent runtime id: `claude`, `codex` or an API profile id.
    pub lead_agent: String,
    /// Runtime id of the reviewer when peer review is enabled.
    pub reviewer_agent: Option<String>,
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
    /// HTTP API profiles active for this run, keyed by runtime id (profile id).
    pub api_profiles: HashMap<String, crate::registry::Profile>,
    /// Application data directory used to load HTTP connections and secrets.
    pub data_dir: PathBuf,
    /// Approved files an API implementer may patch during this run.
    pub api_files: Vec<crate::delivery::api_patch::ApprovedFile>,
    /// Explicit authorization for parallel coding to read the filtered tracked
    /// project snapshot and edit or create safe source and test files.
    pub project_scope: bool,
    /// Pinned connection revisions validated for this run, keyed by connection id.
    pub connection_revisions: HashMap<String, u64>,
    /// Opt in to the Codex app-server stdio runner for single-agent Codex chat.
    ///
    /// The legacy `codex exec` path stays the default for peer review,
    /// verification, diagnosis and parallel runs.
    pub codex_app_server: bool,
    /// Executable used for `codex app-server`. When absent, `codex.program` is used.
    pub codex_app_server_program: Option<String>,
    /// Arguments passed to the app-server executable. Defaults to `app-server`.
    pub codex_app_server_args: Vec<String>,
}

impl HubConfig {
    /// Build defaults for the given workspace.
    pub fn new(workspace: impl Into<PathBuf>) -> Self {
        let helper_command = std::env::current_exe()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| "navo".to_string());
        let workspace = {
            let path = workspace.into();
            std::path::absolute(&path).unwrap_or(path)
        };
        let data_dir = workspace.join(".agent-hub");
        Self {
            roles: Default::default(),
            workspace,
            claude: AgentCliConfig::claude_default(),
            codex: AgentCliConfig::codex_default(),
            lead_agent: "claude".to_string(),
            reviewer_agent: None,
            peer_review: true,
            max_rounds: 4,
            turn_timeout: Duration::from_secs(900),
            auth_token: None,
            bind: "127.0.0.1".to_string(),
            port: 8080,
            helper_command,
            api_profiles: HashMap::new(),
            data_dir,
            api_files: Vec::new(),
            project_scope: false,
            connection_revisions: HashMap::new(),
            codex_app_server: env_enabled("NAVO_CODEX_APP_SERVER"),
            codex_app_server_program: None,
            codex_app_server_args: vec!["app-server".into()],
        }
    }

    /// Resolve the app-server program and arguments for an opt-in chat turn.
    pub fn codex_app_server_command(&self) -> (String, Vec<String>) {
        let program = self
            .codex_app_server_program
            .clone()
            .unwrap_or_else(|| self.codex.program.clone());
        let args = if self.codex_app_server_args.is_empty() {
            vec!["app-server".into()]
        } else {
            self.codex_app_server_args.clone()
        };
        (program, args)
    }
}
