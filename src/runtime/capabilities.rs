//! Runtime capability checks for enforced read-only diagnosis (P0-03).
//!
//! Diagnosis must be provably tool-free before it may start. A prompt-only
//! instruction, a Git worktree or a post-run diff is not a read-only boundary.
//! Only the standard Claude Code CLI, validated by its version output, is
//! accepted in production; every other configuration fails closed. Trusted
//! desktop mock mode may additionally accept the bundled `mock-agent`
//! subcommand of the currently running Navo executable, or a Node.js script
//! test double in the Claude slot. Mock acceptance is gated by a caller-supplied
//! flag from host state and is never derived from profile or request data.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};

use crate::config::{AgentCliConfig, HubConfig};

/// First Claude Code CLI version validated for bare, tool-free diagnosis.
const MIN_CLAUDE_VERSION: (u64, u64, u64) = (2, 1, 358);

/// Upper bound for the synchronous `--version` probe.
const VERSION_CHECK_TIMEOUT: Duration = Duration::from_secs(5);

/// Extra time allowed for draining the short version output after exit.
const VERSION_PIPE_GRACE: Duration = Duration::from_millis(250);

/// Roles accepted in an exact bundled mock-agent invocation.
const MOCK_ROLES: [&str; 2] = ["claude", "codex"];

/// Scenarios bundled with the mock agent executable.
const MOCK_SCENARIOS: [&str; 7] = [
    "chat",
    "request-changes",
    "collab",
    "echo",
    "sleep",
    "fail",
    "diagnose",
];

/// Build the only agent configuration allowed to run a production diagnosis.
///
/// Production diagnosis never accepts mock executables or script doubles.
pub(crate) fn diagnostic_config(hub: &HubConfig) -> Result<AgentCliConfig> {
    diagnostic_config_with_mock(hub, false)
}

/// Build the diagnostic configuration with an explicit trust flag for mock
/// mode from the desktop host.
///
/// Arbitrary profile or command-line arguments are ignored for real CLIs so a
/// custom profile cannot re-enable tools, add directories or load MCP servers.
/// Only a validated explicit `--model` is retained from the configured profile.
/// When `mock` is true, a Node.js script test double is accepted for the Claude
/// slot only, and the bundled mock agent is accepted only with its exact
/// bundled arguments and the current executable as its program path.
pub(crate) fn diagnostic_config_with_mock(hub: &HubConfig, mock: bool) -> Result<AgentCliConfig> {
    let (engine, cli) = match hub.lead_agent.as_str() {
        "claude" => ("claude", &hub.claude),
        "codex" => ("codex", &hub.codex),
        other => bail!("Unknown diagnostic agent '{other}'"),
    };
    if mock {
        if engine == "claude" && is_node_script_double(cli) {
            return Ok(cli.clone());
        }
        if let Some(role) = bundled_mock_role(engine, cli) {
            return Ok(AgentCliConfig {
                program: cli.program.clone(),
                args: diagnostic_mock_args(role),
            });
        }
    }
    if engine != "claude" {
        bail!("Read-only diagnosis is unavailable for Codex: its CLI cannot be proven tool-free");
    }
    if !is_standard_claude_command(&cli.program) {
        bail!(
            "Read-only diagnosis is unavailable: the configured program is not the standard \
             Claude Code 'claude' command"
        );
    }
    let model = configured_model(&cli.args)?;
    let executable = locate_program(&cli.program)?;
    check_version(&executable)?;
    Ok(AgentCliConfig {
        program: executable.display().to_string(),
        args: diagnostic_args(model.as_deref()),
    })
}

/// Verify that the selected diagnostician can be launched tool-free.
pub(crate) fn available(hub: &HubConfig) -> Result<()> {
    diagnostic_config(hub).map(|_| ())
}

/// Verify availability with the desktop host's trusted mock-mode flag.
pub(crate) fn available_with_mock(hub: &HubConfig, mock: bool) -> Result<()> {
    diagnostic_config_with_mock(hub, mock).map(|_| ())
}

/// Return the mock role when `cli` is an exact bundled mock-agent invocation
/// for the currently running executable. Any other program that merely
/// mentions `mock-agent` is rejected; it must pass the real CLI checks.
fn bundled_mock_role<'a>(engine: &str, cli: &'a AgentCliConfig) -> Option<&'a str> {
    if !is_current_executable(Path::new(&cli.program)) {
        return None;
    }
    let args: Vec<&str> = cli.args.iter().map(String::as_str).collect();
    if args.len() != 5 || args[0] != "mock-agent" || args[1] != "--role" || args[3] != "--scenario"
    {
        return None;
    }
    let role = args[2];
    let scenario = args[4];
    if role != engine || !MOCK_ROLES.contains(&role) || !MOCK_SCENARIOS.contains(&scenario) {
        return None;
    }
    Some(cli.args[2].as_str())
}

/// Build the diagnostic invocation for the bundled mock agent. The mock uses
/// a dedicated deterministic advisory scenario and never enters collaboration
/// code that writes workspace files or invokes the mailbox helper.
fn diagnostic_mock_args(role: &str) -> Vec<String> {
    ["mock-agent", "--role", role, "--scenario", "diagnose"]
        .into_iter()
        .map(String::from)
        .collect()
}

/// Compare a configured executable path with the running executable,
/// canonicalizing when possible so relative or short paths still match.
fn same_executable(configured: &Path, current: &Path) -> bool {
    if configured == current {
        return true;
    }
    match (
        std::fs::canonicalize(configured),
        std::fs::canonicalize(current),
    ) {
        (Ok(configured), Ok(current)) => configured == current,
        _ => false,
    }
}

/// The bundled executable must be exactly the currently running Navo process.
/// External programs that merely share a file name are never accepted.
fn is_current_executable(configured: &Path) -> bool {
    std::env::current_exe()
        .ok()
        .is_some_and(|current| same_executable(configured, &current))
}

fn executable_stem(path: &Path) -> Option<String> {
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .map(str::to_ascii_lowercase)
}

/// Integration tests simulate agents with local Node.js scripts configured
/// through `program`/`args`. This is only accepted in trusted desktop mock
/// mode for the Claude slot; production diagnosis and Codex fail closed.
fn is_node_script_double(cli: &AgentCliConfig) -> bool {
    let Some(stem) = executable_stem(Path::new(&cli.program)) else {
        return false;
    };
    if !matches!(stem.as_str(), "node" | "nodejs") {
        return false;
    }
    cli.args
        .first()
        .is_some_and(|script| Path::new(script).is_file())
}

/// Real diagnosis is restricted to the standard `claude` command name.
fn is_standard_claude_command(program: &str) -> bool {
    let Some(name) = Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
    else {
        return false;
    };
    if cfg!(windows) {
        matches!(
            name.to_ascii_lowercase().as_str(),
            "claude" | "claude.exe" | "claude.cmd"
        )
    } else {
        name == "claude"
    }
}

/// Allowlist for a configured model name. Restricting the value to ASCII
/// alphanumerics and a small punctuation set prevents shell/batch injection
/// through `.cmd` shims and keeps the model a single safe CLI argument.
fn is_valid_model(value: &str) -> bool {
    const MAX_MODEL_BYTES: usize = 200;
    !value.is_empty()
        && value.len() <= MAX_MODEL_BYTES
        && !value.starts_with('-')
        && value.chars().all(|ch| {
            ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-' | ':' | '/' | '[' | ']')
        })
}

/// Extract an explicitly configured model name and reject malformed values.
/// Only this single validated option is copied from the configured profile.
fn configured_model(args: &[String]) -> Result<Option<String>> {
    let mut model: Option<String> = None;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        let value = if arg == "--model" {
            index += 1;
            match args.get(index) {
                Some(value) => value.as_str(),
                None => bail!("Configured Claude Code model is missing a value"),
            }
        } else if let Some(value) = arg.strip_prefix("--model=") {
            value
        } else {
            index += 1;
            continue;
        };
        if !is_valid_model(value) {
            bail!("Configured Claude Code model name is invalid for read-only diagnosis");
        }
        match &model {
            Some(existing) if existing.as_str() != value => {
                bail!(
                    "Multiple different Claude Code models are configured for read-only diagnosis"
                )
            }
            Some(_) => {}
            None => model = Some(value.to_string()),
        }
        index += 1;
    }
    Ok(model)
}

/// Fixed arguments for a Claude Code diagnosis turn.
///
/// - `-p` prints one non-interactive response read from stdin.
/// - `--safe-mode` and `--bare` skip interactive customizations such as hooks,
///   plugins, skills and project instructions.
/// - `--tools ""` removes every built-in tool, including file reads and Bash.
/// - `--strict-mcp-config` with no `--mcp-config` disables MCP servers.
/// - `--setting-sources user` keeps the user settings required for login and
///   excludes project and local settings files.
/// - `--disable-slash-commands` disables slash commands and skills.
/// - `--no-session-persistence` prevents writing a resumable session record.
/// - `stream-json` reports terminal token usage to the run budget accounting.
/// - An explicit validated `--model` is appended when configured.
fn diagnostic_args(model: Option<&str>) -> Vec<String> {
    let mut args: Vec<String> = [
        "-p",
        "--safe-mode",
        "--bare",
        "--tools",
        "",
        "--strict-mcp-config",
        "--setting-sources",
        "user",
        "--disable-slash-commands",
        "--no-session-persistence",
        "--output-format",
        "stream-json",
        "--verbose",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    if let Some(model) = model {
        args.push("--model".into());
        args.push(model.into());
    }
    args
}

fn locate_program(program: &str) -> Result<PathBuf> {
    if let Some(path) = crate::config::locate(program) {
        return Ok(path);
    }
    #[cfg(windows)]
    if Path::new(program).extension().is_none() {
        for suffix in [".exe", ".cmd"] {
            if let Some(path) = crate::config::locate(&format!("{program}{suffix}")) {
                return Ok(path);
            }
        }
    }
    bail!("Claude Code CLI is unavailable for read-only diagnosis")
}

fn check_version(executable: &Path) -> Result<()> {
    check_version_with_timeout(executable, VERSION_CHECK_TIMEOUT)
}

fn check_version_with_timeout(executable: &Path, timeout: Duration) -> Result<()> {
    let mut command = Command::new(executable);
    command
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Avoid flashing a console window for the short version probe.
        command.creation_flags(0x08000000);
    }
    let mut child = command
        .spawn()
        .context("Cannot check the Claude Code CLI version for read-only diagnosis")?;
    let stdout = pipe_reader(child.stdout.take());
    let stderr = pipe_reader(child.stderr.take());
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child
            .try_wait()
            .context("Cannot check the Claude Code CLI version for read-only diagnosis")?
        {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                bail!("Claude Code CLI version check timed out; read-only diagnosis is disabled");
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    let remaining = deadline
        .saturating_duration_since(Instant::now())
        .max(VERSION_PIPE_GRACE);
    let stdout = stdout.recv_timeout(remaining).unwrap_or_default();
    let stderr = stderr.recv_timeout(remaining).unwrap_or_default();
    if !status.success() {
        bail!("Claude Code CLI version check failed; read-only diagnosis is disabled");
    }
    let stdout = String::from_utf8_lossy(&stdout);
    let stderr = String::from_utf8_lossy(&stderr);
    let text: &str = if stdout.trim().is_empty() {
        stderr.as_ref()
    } else {
        stdout.as_ref()
    };
    let Some(version) = parse_claude_version(text) else {
        bail!("Cannot verify the Claude Code CLI version; read-only diagnosis is disabled");
    };
    if version < MIN_CLAUDE_VERSION {
        bail!(
            "Claude Code CLI {}.{}.{} is older than the supported {}.{}.{} for read-only diagnosis",
            version.0,
            version.1,
            version.2,
            MIN_CLAUDE_VERSION.0,
            MIN_CLAUDE_VERSION.1,
            MIN_CLAUDE_VERSION.2
        );
    }
    Ok(())
}

/// Drain a child pipe on a helper thread so a chatty CLI cannot block on a
/// full pipe while the parent enforces the version-probe timeout.
fn pipe_reader<R: Read + Send + 'static>(pipe: Option<R>) -> Receiver<Vec<u8>> {
    let (sender, receiver) = mpsc::channel();
    if let Some(mut pipe) = pipe {
        std::thread::spawn(move || {
            let mut buffer = Vec::new();
            let _ = pipe.read_to_end(&mut buffer);
            let _ = sender.send(buffer);
        });
    } else {
        let _ = sender.send(Vec::new());
    }
    receiver
}

/// Parse `claude --version` output. The `(Claude Code)` marker is required so
/// another tool that happens to report a similar version cannot impersonate the
/// Claude Code CLI.
fn parse_claude_version(text: &str) -> Option<(u64, u64, u64)> {
    let marker = "(Claude Code)";
    let index = text.find(marker)?;
    parse_version(&text[..index])
}

fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
    text.split_whitespace().find_map(|token| {
        let token = token.trim_start_matches('v');
        let mut parts = token.split('.');
        let major = parts.next()?.parse::<u64>().ok()?;
        let minor = parts.next()?.parse::<u64>().ok()?;
        let patch_text = parts.next()?;
        let digits: String = patch_text
            .chars()
            .take_while(|ch| ch.is_ascii_digit())
            .collect();
        if digits.is_empty() {
            return None;
        }
        let patch = digits.parse::<u64>().ok()?;
        Some((major, minor, patch))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hub(lead: &str, claude: AgentCliConfig, codex: AgentCliConfig) -> HubConfig {
        let mut hub = HubConfig::new(".");
        hub.lead_agent = lead.into();
        hub.claude = claude;
        hub.codex = codex;
        hub
    }

    fn cli(program: &str, args: &[&str]) -> AgentCliConfig {
        AgentCliConfig {
            program: program.into(),
            args: args.iter().map(|arg| (*arg).to_string()).collect(),
        }
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_string()).collect()
    }

    fn current_exe() -> String {
        std::env::current_exe()
            .expect("current test executable")
            .display()
            .to_string()
    }

    fn bundled_mock(role: &str, scenario: &str) -> AgentCliConfig {
        cli(
            &current_exe(),
            &["mock-agent", "--role", role, "--scenario", scenario],
        )
    }

    #[test]
    fn claude_diagnostic_args_remove_every_tool_and_customization() {
        let args = diagnostic_args(None);
        let pairs: Vec<(&str, &str)> = args
            .windows(2)
            .map(|pair| (pair[0].as_str(), pair[1].as_str()))
            .collect();
        assert!(args.contains(&"-p".to_string()));
        assert!(args.contains(&"--safe-mode".to_string()));
        assert!(args.contains(&"--bare".to_string()));
        assert!(pairs.contains(&("--tools", "")));
        assert!(args.contains(&"--strict-mcp-config".to_string()));
        assert!(pairs.contains(&("--setting-sources", "user")));
        assert!(!pairs.contains(&("--setting-sources", "")));
        assert!(args.contains(&"--disable-slash-commands".to_string()));
        assert!(args.contains(&"--no-session-persistence".to_string()));
        assert!(pairs.contains(&("--output-format", "stream-json")));
        assert!(args.contains(&"--verbose".to_string()));
        assert!(!args.contains(&"--model".to_string()));
        for forbidden in [
            "--allowedTools",
            "--disallowedTools",
            "--add-dir",
            "--permission-mode",
            "--mcp-config",
            "acceptEdits",
            "Bash(*)",
        ] {
            assert!(!args.contains(&forbidden.to_string()), "{forbidden}");
        }
    }

    #[test]
    fn claude_diagnostic_args_append_only_a_validated_model() {
        let args = diagnostic_args(Some("claude-opus-4-1"));
        assert_eq!(args.len(), 15);
        assert_eq!(
            &args[args.len() - 2..],
            strings(&["--model", "claude-opus-4-1"]).as_slice()
        );

        assert_eq!(configured_model(&[]).unwrap(), None);
        assert_eq!(
            configured_model(&strings(&[
                "-p",
                "--model",
                "sonnet",
                "--allowedTools",
                "Bash"
            ]))
            .unwrap(),
            Some("sonnet".to_string())
        );
        assert_eq!(
            configured_model(&strings(&["--model=opus"])).unwrap(),
            Some("opus".to_string())
        );
        assert_eq!(
            configured_model(&strings(&["--model", "opus", "--model=opus"])).unwrap(),
            Some("opus".to_string())
        );
        assert_eq!(
            configured_model(&strings(&["--model", "us.anthropic.claude[1]/v:1_a-b"])).unwrap(),
            Some("us.anthropic.claude[1]/v:1_a-b".to_string())
        );
        for invalid in [
            strings(&["--model"]),
            strings(&["--model", ""]),
            strings(&["--model", "-p"]),
            strings(&["--model", "bad model"]),
            strings(&["--model", "bad\nmodel"]),
            strings(&["--model", "one", "--model", "two"]),
            strings(&["--model", "model&calc"]),
            strings(&["--model", "model|calc"]),
            strings(&["--model", "%PATH%"]),
            strings(&["--model", "model;calc"]),
            strings(&["--model", "\"model\""]),
            strings(&["--model", "model,calc"]),
            strings(&["--model", "model=calc"]),
            strings(&["--model", "model@calc"]),
            strings(&["--model", "caf\u{e9}"]),
            strings(&["--model", "model\\calc"]),
        ] {
            assert!(configured_model(&invalid).is_err(), "{invalid:?}");
        }
    }

    #[test]
    fn standard_claude_configuration_keeps_only_the_validated_model() {
        let dir = tempfile::tempdir().unwrap();
        let program = fake_program(dir.path(), "claude", "echo 2.1.358 (Claude Code)");
        let config = hub(
            "claude",
            cli(
                &program.display().to_string(),
                &[
                    "-p",
                    "--allowedTools",
                    "Bash(*)",
                    "--add-dir",
                    "{workspace}",
                    "--permission-mode",
                    "acceptEdits",
                    "--model",
                    "sonnet",
                ],
            ),
            cli("codex", &[]),
        );
        let selected = diagnostic_config(&config).unwrap();
        assert_eq!(selected.args, diagnostic_args(Some("sonnet")));
        for forbidden in [
            "--allowedTools",
            "Bash(*)",
            "--add-dir",
            "--permission-mode",
            "acceptEdits",
        ] {
            assert!(
                !selected.args.contains(&forbidden.to_string()),
                "{forbidden}"
            );
        }
        assert_eq!(
            &selected.args[selected.args.len() - 2..],
            strings(&["--model", "sonnet"]).as_slice()
        );
    }

    #[test]
    fn bundled_mock_configurations_use_the_diagnostic_scenario_without_probing() {
        for scenario in ["echo", "collab", "sleep"] {
            let mock = bundled_mock("claude", scenario);
            let config = hub("claude", mock.clone(), cli("codex", &[]));
            let selected = diagnostic_config_with_mock(&config, true).unwrap();
            assert_eq!(selected.program, mock.program);
            assert_eq!(
                selected.args,
                strings(&["mock-agent", "--role", "claude", "--scenario", "diagnose"])
            );
            assert!(available_with_mock(&config, true).is_ok());
            assert!(diagnostic_config_with_mock(&config, false).is_err());
            assert!(available_with_mock(&config, false).is_err());
        }

        let codex_mock = bundled_mock("codex", "echo");
        let codex_hub = hub("codex", cli("claude", &[]), codex_mock.clone());
        let selected = diagnostic_config_with_mock(&codex_hub, true).unwrap();
        assert_eq!(selected.program, codex_mock.program);
        assert_eq!(
            selected.args,
            strings(&["mock-agent", "--role", "codex", "--scenario", "diagnose"])
        );
        assert!(available_with_mock(&codex_hub, true).is_ok());
        assert!(diagnostic_config_with_mock(&codex_hub, false).is_err());
    }

    #[test]
    fn mock_bypass_requires_current_executable_and_exact_bundled_args() {
        let executable = current_exe();
        let fake_programs = [
            cli(
                "navo",
                &["mock-agent", "--role", "claude", "--scenario", "echo"],
            ),
            cli(
                "/tmp/not-navo",
                &["mock-agent", "--role", "claude", "--scenario", "echo"],
            ),
            cli(
                "node",
                &["mock-agent", "--role", "claude", "--scenario", "echo"],
            ),
        ];
        for fake in fake_programs {
            let config = hub("claude", fake, cli("codex", &[]));
            for mock in [false, true] {
                let error = diagnostic_config_with_mock(&config, mock)
                    .unwrap_err()
                    .to_string();
                assert!(error.contains("standard Claude Code"), "{error}");
            }
        }

        for args in [
            strings(&[
                "mock-agent",
                "--role",
                "claude",
                "--scenario",
                "echo",
                "--extra",
            ]),
            strings(&["mock-agent", "--role", "claude"]),
            strings(&["--role", "claude", "--scenario", "echo", "mock-agent"]),
            strings(&["mock-agent", "--role", "claude", "--scenario", "unknown"]),
            strings(&["mock-agent", "--role", "codex", "--scenario", "echo"]),
        ] {
            let config = hub(
                "claude",
                AgentCliConfig {
                    program: executable.clone(),
                    args: args.clone(),
                },
                cli("codex", &[]),
            );
            for mock in [false, true] {
                assert!(
                    diagnostic_config_with_mock(&config, mock).is_err(),
                    "non-bundled mock args accepted (mock={mock}): {args:?}"
                );
            }
        }

        let fake_codex = hub(
            "codex",
            cli("claude", &[]),
            cli(
                "navo",
                &["mock-agent", "--role", "codex", "--scenario", "echo"],
            ),
        );
        for mock in [false, true] {
            assert!(diagnostic_config_with_mock(&fake_codex, mock).is_err());
        }
    }

    #[test]
    fn real_codex_is_rejected_unless_it_is_a_mock() {
        let config = hub(
            "codex",
            cli("claude", &[]),
            cli("codex", &["exec", "--sandbox", "read-only"]),
        );
        for mock in [false, true] {
            let error = diagnostic_config_with_mock(&config, mock)
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("Read-only diagnosis is unavailable for Codex"),
                "{error}"
            );
            assert!(available_with_mock(&config, mock).is_err());
        }
        assert!(available(&config).is_err());
    }

    #[test]
    fn non_standard_program_identity_fails_closed_even_with_numeric_version() {
        let config = hub("claude", cli("node", &["--version"]), cli("codex", &[]));
        for mock in [false, true] {
            let error = diagnostic_config_with_mock(&config, mock)
                .unwrap_err()
                .to_string();
            assert!(error.contains("standard Claude Code"), "{error}");
        }
    }

    #[test]
    fn node_script_test_doubles_require_trusted_mock_mode_and_claude_slot() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("agent.cjs");
        std::fs::write(&script, "").unwrap();
        let double = cli("node", &[script.to_str().unwrap(), "captures.jsonl"]);
        let claude = hub("claude", double.clone(), cli("codex", &[]));

        // Production mode must never accept a Node.js script double.
        let error = diagnostic_config_with_mock(&claude, false)
            .unwrap_err()
            .to_string();
        assert!(error.contains("standard Claude Code"), "{error}");
        assert!(available_with_mock(&claude, false).is_err());
        assert!(diagnostic_config(&claude).is_err());

        // Trusted mock mode keeps the exact test-double arguments for Claude.
        let selected = diagnostic_config_with_mock(&claude, true).unwrap();
        assert_eq!(selected.program, "node");
        assert_eq!(selected.args, double.args);
        assert!(available_with_mock(&claude, true).is_ok());

        // Codex scripts are never accepted, even in trusted mock mode.
        let codex = hub("codex", cli("claude", &[]), double.clone());
        for mock in [false, true] {
            assert!(diagnostic_config_with_mock(&codex, mock).is_err());
        }

        // The script argument must point to an existing file.
        let missing = cli(
            "node",
            &[
                dir.path().join("missing.cjs").to_str().unwrap(),
                "captures.jsonl",
            ],
        );
        let missing_hub = hub("claude", missing, cli("codex", &[]));
        assert!(diagnostic_config_with_mock(&missing_hub, true).is_err());
    }

    #[test]
    fn mock_shapes_require_exact_current_executable_even_in_mock_mode() {
        let executable = current_exe();
        let mock_args = ["mock-agent", "--role", "claude", "--scenario", "echo"];
        let current = hub("claude", cli(&executable, &mock_args), cli("codex", &[]));
        assert!(diagnostic_config_with_mock(&current, true).is_ok());
        let error = diagnostic_config_with_mock(&current, false)
            .unwrap_err()
            .to_string();
        assert!(error.contains("standard Claude Code"), "{error}");

        // A different executable that merely uses the Navo file name must not
        // bypass the exact-current-executable requirement.
        let dir = tempfile::tempdir().unwrap();
        let name = if cfg!(windows) { "navo.exe" } else { "navo" };
        let external = dir.path().join(name);
        std::fs::write(&external, "").unwrap();
        let external_mock = cli(&external.display().to_string(), &mock_args);
        let external_hub = hub("claude", external_mock, cli("codex", &[]));
        for mock in [false, true] {
            let error = diagnostic_config_with_mock(&external_hub, mock)
                .unwrap_err()
                .to_string();
            assert!(error.contains("standard Claude Code"), "{error}");
        }

        // Any arbitrary executable is likewise rejected with or without mock.
        let arbitrary = dir
            .path()
            .join(if cfg!(windows) { "other.exe" } else { "other" });
        std::fs::write(&arbitrary, "").unwrap();
        let arbitrary_hub = hub(
            "claude",
            cli(&arbitrary.display().to_string(), &mock_args),
            cli("codex", &[]),
        );
        for mock in [false, true] {
            let error = diagnostic_config_with_mock(&arbitrary_hub, mock)
                .unwrap_err()
                .to_string();
            assert!(error.contains("standard Claude Code"), "{error}");
        }
    }

    #[test]
    fn missing_standard_claude_program_fails_closed() {
        let root = tempfile::tempdir().unwrap();
        let missing = root.path().join("claude");
        let config = hub(
            "claude",
            cli(&missing.display().to_string(), &["--allowedTools", "Bash"]),
            cli("codex", &[]),
        );
        let error = diagnostic_config(&config).unwrap_err().to_string();
        assert!(error.contains("unavailable"), "{error}");
    }

    #[test]
    fn version_parsing_requires_claude_code_identity_and_supported_release() {
        assert_eq!(
            parse_claude_version("2.1.358 (Claude Code)"),
            Some((2, 1, 358))
        );
        assert_eq!(
            parse_claude_version("2.1.358 (Claude Code)\n"),
            Some((2, 1, 358))
        );
        assert_eq!(
            parse_claude_version("v2.2.0 (Claude Code)"),
            Some((2, 2, 0))
        );
        assert_eq!(
            parse_claude_version("2.1.358-beta.1 (Claude Code)"),
            Some((2, 1, 358))
        );
        assert_eq!(parse_claude_version("node v22.1.0"), None);
        assert_eq!(parse_claude_version("2.1.358"), None);
        assert_eq!(parse_claude_version("unknown build"), None);
        assert_eq!(parse_claude_version("2.1 (Claude Code)"), None);
        assert!((2, 1, 357) < MIN_CLAUDE_VERSION);
        assert!((2, 1, 358) >= MIN_CLAUDE_VERSION);
    }

    #[cfg(windows)]
    fn fake_program(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(format!("{name}.cmd"));
        std::fs::write(&path, format!("@echo off\r\n{body}\r\n")).unwrap();
        path
    }

    #[cfg(not(windows))]
    fn fake_program(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        let mut permissions = std::fs::metadata(&path).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&path, permissions).unwrap();
        path
    }

    #[test]
    fn version_probe_checks_identity_support_and_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let ok = fake_program(dir.path(), "claude-ok", "echo 2.1.358 (Claude Code)");
        check_version_with_timeout(&ok, Duration::from_secs(5)).unwrap();

        let wrong = fake_program(dir.path(), "node-like", "echo v22.1.0");
        let error = check_version_with_timeout(&wrong, Duration::from_secs(5))
            .unwrap_err()
            .to_string();
        assert!(error.contains("Cannot verify"), "{error}");

        let old = fake_program(dir.path(), "old", "echo 2.1.357 (Claude Code)");
        let error = check_version_with_timeout(&old, Duration::from_secs(5))
            .unwrap_err()
            .to_string();
        assert!(error.contains("older than"), "{error}");

        let hanging_body = if cfg!(windows) {
            "ping -n 4 127.0.0.1 >nul"
        } else {
            "exec sleep 5"
        };
        let hanging = fake_program(dir.path(), "hanging", hanging_body);
        let started = Instant::now();
        let error = check_version_with_timeout(&hanging, Duration::from_millis(250))
            .unwrap_err()
            .to_string();
        assert!(error.contains("timed out"), "{error}");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "timeout took {:?}",
            started.elapsed()
        );
    }
}
