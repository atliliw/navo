//! Enforced tool-free, read-only diagnosis turns (P0-03).
//!
//! CLI diagnosticians only receive inline evidence through stdin and run in
//! an empty isolated directory. No filesystem grants or commands are added;
//! capability checks in `runtime::capabilities` fail closed when the CLI
//! cannot be proven to run without tools. API diagnosticians send the same
//! exact prompt to the configured HTTP provider without registering any tools.

use anyhow::{anyhow, bail, Context, Result};

use crate::config::HubConfig;
use crate::registry::Profile;
use crate::runtime::capabilities;

/// Resolve the runtime profile when the selected diagnostician is an API agent.
fn api_profile(hub: &HubConfig) -> Result<Option<&Profile>> {
    let Some(profile) = hub.api_profiles.get(&hub.lead_agent) else {
        return Ok(None);
    };
    if profile.engine != "api" {
        return Ok(None);
    }
    if profile.connection_id.trim().is_empty() {
        bail!("API diagnosis agent has no connection configured");
    }
    if profile.model.trim().is_empty() {
        bail!("API diagnosis agent requires a model");
    }
    Ok(Some(profile))
}

/// Verify the pinned connection settings for an API diagnostician. This never
/// starts a network request; provider invocation still validates its own
/// pinned revision and credentials before sending anything.
fn api_available(hub: &HubConfig, profile: &Profile) -> Result<()> {
    let connection = crate::connections::get(&hub.data_dir, &profile.connection_id)
        .map_err(|_| anyhow!("Agent connection is unavailable"))?;
    if !connection.enabled {
        bail!("Agent connection is disabled");
    }
    if !matches!(
        connection.protocol.as_str(),
        "openai_chat" | "openai_responses" | "anthropic_messages"
    ) {
        bail!("Agent connection protocol is not supported");
    }
    if let Some(expected) = hub.connection_revisions.get(&connection.id) {
        if *expected != connection.revision {
            bail!("Agent connection changed before execution");
        }
    }
    let secret = crate::connections::secret(&hub.data_dir, &connection)
        .map_err(|_| anyhow!("Agent connection credentials cannot be validated"))?;
    if connection.auth_mode != "none"
        && secret
            .as_deref()
            .is_none_or(|value| value.trim().is_empty())
    {
        bail!("Agent connection credentials are unavailable");
    }
    Ok(())
}

/// Verify that the configured diagnostician may run in read-only mode.
///
/// Call this before enabling a diagnosis action in the UI. It performs only a
/// synchronous executable/version probe (or connection validation for an API
/// agent) and never starts a model call. This production entry point never
/// accepts mock executables or script doubles.
pub fn available(hub: &HubConfig) -> Result<()> {
    if let Some(profile) = api_profile(hub)? {
        return api_available(hub, profile);
    }
    capabilities::available(hub)
}

/// Verify read-only availability using the desktop host's trusted mock flag.
pub(crate) fn available_for_desktop(hub: &HubConfig, mock: bool) -> Result<()> {
    if let Some(profile) = api_profile(hub)? {
        return api_available(hub, profile);
    }
    capabilities::available_with_mock(hub, mock)
}

/// Run one diagnosis turn and return its final text.
///
/// The process starts in a freshly created empty directory and receives the
/// prompt, including any evidence, exclusively through stdin. It cannot read
/// the project, the candidate worktree or the Navo data directory. This
/// production entry point always applies real CLI validation.
pub async fn run(hub: &HubConfig, prompt: &str) -> Result<String> {
    run_with_mock(hub, prompt, false).await
}

/// Run one diagnosis turn with the desktop host's trusted mock flag.
///
/// Only trusted host state may set `mock` to true; request data must never
/// reach this flag. Mock mode still rejects arbitrary executables and never
/// permits script doubles outside the Claude slot.
pub(crate) async fn run_for_desktop(hub: &HubConfig, prompt: &str, mock: bool) -> Result<String> {
    run_with_mock(hub, prompt, mock).await
}

async fn run_with_mock(hub: &HubConfig, prompt: &str, mock: bool) -> Result<String> {
    if prompt.trim().is_empty() {
        bail!("Diagnosis prompt must not be empty");
    }
    // API diagnosis sends the exact prompt directly through the provider
    // adapter. No local process, workspace directory or tool is involved.
    if api_profile(hub)?.is_some() {
        let answer = crate::providers::invoke(hub, &hub.lead_agent, prompt).await?;
        if answer.trim().is_empty() {
            bail!("Diagnosis returned an empty response");
        }
        return Ok(answer);
    }
    let config = capabilities::diagnostic_config_with_mock(hub, mock)?;
    // TempDir removes the empty directory on drop, including timeout and
    // cancellation paths.
    let cwd = tempfile::Builder::new()
        .prefix("navo-diagnose-")
        .tempdir()
        .context("Cannot create an isolated diagnosis directory")?;
    let result = tokio::time::timeout(
        hub.turn_timeout,
        crate::agent::run_diagnostic_turn(&config, prompt, cwd.path()),
    )
    .await;
    let answer = match result {
        Ok(result) => result?,
        Err(_) => bail!(
            "Diagnosis timed out after {}ms",
            hub.turn_timeout.as_millis()
        ),
    };
    if answer.trim().is_empty() {
        bail!("Diagnosis returned an empty response");
    }
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AgentCliConfig;

    fn hub_with(lead: &str, claude: AgentCliConfig, codex: AgentCliConfig) -> HubConfig {
        let mut hub = HubConfig::new(".");
        hub.lead_agent = lead.into();
        hub.claude = claude;
        hub.codex = codex;
        hub
    }

    fn mock(args: &[&str]) -> AgentCliConfig {
        AgentCliConfig {
            program: std::env::current_exe()
                .expect("current test executable")
                .display()
                .to_string(),
            args: args.iter().map(|arg| (*arg).to_string()).collect(),
        }
    }

    #[test]
    fn availability_accepts_bundled_mocks_only_with_desktop_mock_flag() {
        let mock_hub = hub_with(
            "claude",
            mock(&["mock-agent", "--role", "claude", "--scenario", "echo"]),
            mock(&[]),
        );
        assert!(available_for_desktop(&mock_hub, true).is_ok());
        assert!(available(&mock_hub).is_err());
        assert!(available_for_desktop(&mock_hub, false).is_err());

        let codex = hub_with(
            "codex",
            mock(&[]),
            AgentCliConfig {
                program: "codex".into(),
                args: vec!["exec".into(), "--sandbox".into(), "workspace-write".into()],
            },
        );
        for mock_mode in [false, true] {
            let error = available_for_desktop(&codex, mock_mode)
                .unwrap_err()
                .to_string();
            assert!(error.contains("Codex"), "{error}");
        }
    }

    #[tokio::test]
    async fn empty_prompts_and_empty_answers_fail_without_starting_a_model() {
        let config = hub_with(
            "claude",
            mock(&["mock-agent", "--role", "claude", "--scenario", "echo"]),
            mock(&[]),
        );
        let error = run_for_desktop(&config, "  \n", true)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("empty"), "{error}");
        let error = run(&config, "  \n").await.unwrap_err().to_string();
        assert!(error.contains("empty"), "{error}");
    }

    #[tokio::test]
    async fn non_bundled_mock_programs_are_rejected_before_spawning() {
        let config = hub_with(
            "claude",
            AgentCliConfig {
                program: "navo-missing-diagnose-mock".into(),
                args: ["mock-agent", "--role", "claude", "--scenario", "echo"]
                    .map(String::from)
                    .to_vec(),
            },
            mock(&[]),
        );
        let error = available_for_desktop(&config, true)
            .unwrap_err()
            .to_string();
        assert!(error.contains("standard Claude Code"), "{error}");
        assert!(run_for_desktop(&config, "inline evidence", true)
            .await
            .is_err());
        assert!(run(&config, "inline evidence").await.is_err());
    }

    #[tokio::test]
    async fn node_script_doubles_are_blocked_in_production_mode() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("spawned.txt");
        let script = dir.path().join("double.cjs");
        std::fs::write(
            &script,
            format!(
                "require('node:fs').writeFileSync({:?}, 'spawned');",
                marker.display().to_string()
            ),
        )
        .unwrap();
        let double = AgentCliConfig {
            program: "node".into(),
            args: vec![script.display().to_string(), "captures.jsonl".into()],
        };
        let config = hub_with("claude", double.clone(), mock(&[]));

        let error = available_for_desktop(&config, false)
            .unwrap_err()
            .to_string();
        assert!(error.contains("standard Claude Code"), "{error}");
        assert!(available(&config).is_err());
        assert!(run(&config, "inline evidence").await.is_err());
        assert!(
            !marker.exists(),
            "production diagnosis must not spawn a Node test double"
        );

        // Trusted mock mode keeps the explicit test double for the Claude slot.
        assert!(available_for_desktop(&config, true).is_ok());
        let selected = capabilities::diagnostic_config_with_mock(&config, true).unwrap();
        assert_eq!(selected.program, "node");
        assert_eq!(selected.args, double.args);

        let codex = hub_with("codex", mock(&[]), double);
        for mock_mode in [false, true] {
            assert!(available_for_desktop(&codex, mock_mode).is_err());
        }
    }

    #[test]
    fn bundled_mock_diagnostic_config_uses_the_advisory_scenario() {
        let config = hub_with(
            "claude",
            mock(&["mock-agent", "--role", "claude", "--scenario", "collab"]),
            mock(&[]),
        );
        let selected = capabilities::diagnostic_config_with_mock(&config, true).unwrap();
        assert_eq!(
            selected.args,
            ["mock-agent", "--role", "claude", "--scenario", "diagnose"]
                .map(String::from)
                .to_vec()
        );
        assert!(capabilities::diagnostic_config_with_mock(&config, false).is_err());
    }

    #[tokio::test]
    async fn api_diagnosis_validates_model_and_connection_before_invoking() {
        let mut config = hub_with("claude", mock(&[]), mock(&[]));
        let api_profile = Profile {
            id: "api-agent".into(),
            name: "API agent".into(),
            engine: "api".into(),
            model: String::new(),
            instructions: String::new(),
            enabled: true,
            connection_id: "conn-1".into(),
            allow_edits: false,
        };
        config.api_profiles.insert("api-agent".into(), api_profile);
        config.lead_agent = "api-agent".into();
        assert!(available_for_desktop(&config, false).is_err());
        assert!(run(&config, "Check the failure").await.is_err());

        let mut config = hub_with("claude", mock(&[]), mock(&[]));
        config.api_profiles.insert(
            "api-agent".into(),
            Profile {
                id: "api-agent".into(),
                name: "API agent".into(),
                engine: "api".into(),
                model: "model-a".into(),
                instructions: String::new(),
                enabled: true,
                connection_id: String::new(),
                allow_edits: false,
            },
        );
        config.lead_agent = "api-agent".into();
        let error = available_for_desktop(&config, false)
            .unwrap_err()
            .to_string();
        assert!(error.contains("connection"), "{error}");
        // Even in trusted mock mode an API profile never falls back to a CLI.
        assert!(available_for_desktop(&config, true).is_err());
    }
}
