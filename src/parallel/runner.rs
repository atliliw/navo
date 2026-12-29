//! Read-only agent invocation for parallel ordinary chat.
//!
//! API profiles go through `runtime::api::invoke_raw` with pinned connection
//! checks. Local CLIs use `agent::run_diagnostic_turn` with arguments rebuilt
//! from scratch so tools, MCP servers and workspace access are disabled, and
//! run in an isolated empty temporary directory that is removed on drop.

use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};

use crate::config::{AgentCliConfig, HubConfig};
use crate::registry::Profile;

/// Maximum accepted model name length.
const MAX_MODEL_LEN: usize = 100;
/// Empty MCP server map used with `--strict-mcp-config`.
const MCP_DISABLED_CONFIG: &str = r#"{"mcpServers":{}}"#;

/// Invoke one API profile or local CLI and return trimmed output with duration.
pub(super) async fn call_agent(
    hub: &HubConfig,
    profile: &Profile,
    prompt: String,
) -> Result<(String, Duration)> {
    if profile.is_api() {
        let (raw, duration) = crate::runtime::api::invoke_raw(hub, &profile.id, &prompt).await?;
        let output = require_output(profile, raw)?;
        Ok((output, duration))
    } else {
        let config = cli_config(hub, profile)?;
        // The empty temporary directory is removed on drop, including timeout
        // and cancellation paths. Its path is never added to prompts or errors.
        let cwd = tempfile::Builder::new()
            .prefix("navo-parallel-")
            .tempdir()
            .map_err(|_| anyhow!("Cannot create an isolated parallel working directory"))?;
        let started = Instant::now();
        let result = tokio::time::timeout(
            hub.turn_timeout,
            crate::agent::run_diagnostic_turn(&config, &prompt, cwd.path()),
        )
        .await;
        let raw = match result {
            Ok(Ok(raw)) => raw,
            Ok(Err(err)) => return Err(err),
            Err(_) => bail!(
                "Agent '{}' timed out after {}ms",
                profile.id,
                hub.turn_timeout.as_millis()
            ),
        };
        let output = require_output(profile, raw)?;
        Ok((output, started.elapsed()))
    }
}

/// Reject an empty model reply instead of treating it as success.
fn require_output(profile: &Profile, raw: String) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("Agent '{}' returned an empty response", profile.id);
    }
    Ok(trimmed.to_string())
}

/// Build strictly read-only, tool-free CLI arguments for one profile.
pub(super) fn cli_config(hub: &HubConfig, profile: &Profile) -> Result<AgentCliConfig> {
    match profile.engine.as_str() {
        "claude" => {
            let model = resolve_model(profile, &hub.claude.args)?;
            Ok(AgentCliConfig {
                program: hub.claude.program.clone(),
                args: claude_args(model.as_deref()),
            })
        }
        "codex" => {
            let model = resolve_model(profile, &hub.codex.args)?;
            Ok(AgentCliConfig {
                program: hub.codex.program.clone(),
                args: codex_args(model.as_deref()),
            })
        }
        other => bail!("Unsupported CLI profile engine '{other}'"),
    }
}

/// Fixed Claude Code arguments: no built-in tools, no MCP servers, no project
/// settings, no slash commands and no persisted session.
fn claude_args(model: Option<&str>) -> Vec<String> {
    let mut args: Vec<String> = [
        "-p",
        "--safe-mode",
        "--bare",
        "--tools",
        "",
        "--strict-mcp-config",
        "--mcp-config",
        MCP_DISABLED_CONFIG,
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
        args.push(model.to_string());
    }
    args
}

/// Fixed Codex arguments: read-only sandbox in the isolated working directory.
fn codex_args(model: Option<&str>) -> Vec<String> {
    let mut args: Vec<String> = ["exec"].into_iter().map(String::from).collect();
    if let Some(model) = model {
        args.push("--model".into());
        args.push(model.to_string());
    }
    args.extend(
        [
            "--json",
            "--skip-git-repo-check",
            "--sandbox",
            "read-only",
            "--color",
            "never",
            "-C",
            "{workspace}",
            "--output-last-message",
            "{last_message}",
        ]
        .into_iter()
        .map(String::from),
    );
    args
}

/// Prefer the profile's explicit model, otherwise reuse a validated `--model`
/// from the already configured CLI arguments.
fn resolve_model(profile: &Profile, cli_args: &[String]) -> Result<Option<String>> {
    let explicit = profile.model.trim();
    if !explicit.is_empty() {
        validate_model(explicit)?;
        return Ok(Some(explicit.to_string()));
    }
    configured_model(cli_args)
}

fn configured_model(args: &[String]) -> Result<Option<String>> {
    let mut model: Option<String> = None;
    let mut index = 0;
    while index < args.len() {
        let (value, next) = if args[index] == "--model" {
            (args.get(index + 1).map(String::as_str), index + 2)
        } else if let Some(value) = args[index].strip_prefix("--model=") {
            (Some(value), index + 1)
        } else {
            index += 1;
            continue;
        };
        let Some(value) = value else {
            bail!("Configured CLI model is missing a value");
        };
        validate_model(value)?;
        match &model {
            Some(existing) if existing != value => {
                bail!("Multiple different CLI models are configured");
            }
            Some(_) => {}
            None => model = Some(value.to_string()),
        }
        index = next;
    }
    Ok(model)
}

/// Keep the model a single safe CLI argument.
fn validate_model(model: &str) -> Result<()> {
    if model.is_empty()
        || model.len() > MAX_MODEL_LEN
        || model.starts_with('-')
        || !model
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.:/-".contains(&c))
    {
        bail!("Profile model name is invalid for read-only parallel chat");
    }
    Ok(())
}
