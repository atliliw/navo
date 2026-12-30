//! Read-only agent invocation for parallel ordinary chat.
//!
//! API profiles go through `runtime::api::invoke_raw` with pinned connection
//! checks. Local CLIs use `agent::run_diagnostic_turn` with arguments rebuilt
//! from scratch so tools, MCP servers and workspace access are disabled, and
//! run in an isolated empty temporary directory that is removed on drop.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};

use crate::app::{current_recovery_scope, RecoveryBroker, RecoveryOption, RecoveryScope};
use crate::config::{AgentCliConfig, HubConfig};
use crate::providers::is_transient_network_error;
use crate::registry::Profile;
use crate::runtime::budget;

/// Maximum accepted model name length.
const MAX_MODEL_LEN: usize = 100;
/// Maximum additional transient network retries for one API request.
const MAX_NETWORK_RETRIES: usize = 2;
/// Base delay for the cancellation-safe transient retry backoff.
const RETRY_BACKOFF_MS: u64 = 250;
/// How long an exhausted project-scope request waits for an explicit recovery.
const RECOVERY_PAUSE: Duration = Duration::from_secs(90);
/// Empty MCP server map used with `--strict-mcp-config`.
const MCP_DISABLED_CONFIG: &str = r#"{"mcpServers":{}}"#;

/// Invoke one API profile or local CLI and return trimmed output with duration.
pub(super) async fn call_agent(
    hub: &HubConfig,
    profile: &Profile,
    prompt: String,
) -> Result<(String, Duration)> {
    if profile.is_api() {
        // Keep the large API future out of this async state machine.
        Box::pin(call_api_agent(hub, profile, prompt)).await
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

/// Call one API profile with bounded transient retries and project-scope
/// recovery. Non-project runs keep the original single-attempt behavior.
async fn call_api_agent(
    hub: &HubConfig,
    profile: &Profile,
    prompt: String,
) -> Result<(String, Duration)> {
    if !hub.project_scope {
        let (raw, duration) = crate::runtime::api::invoke_raw(hub, &profile.id, &prompt).await?;
        let output = require_output(profile, raw)?;
        return Ok((output, duration));
    }
    // Box the large project-scope future so debug builds do not overflow the
    // worker stack while polling it.
    Box::pin(budget::project_scope(async move {
        let started = Instant::now();
        let original = profile.clone();
        let scope = current_recovery_scope();
        let coordinator = scope
            .as_ref()
            .and_then(|scope| scope.broker.coordinator(&scope.session_id));
        let mut executor = profile.clone();
        let mut recovered = false;
        let invocation =
            if let (Some(scope), Some(coordinator)) = (scope.as_ref(), coordinator.as_ref()) {
                let invocation = coordinator.next_invocation(&original.id);
                if let Some(cached) = coordinator.cached_output(&original.id, invocation) {
                    return Ok((cached.output, Duration::from_millis(cached.duration_ms)));
                }
                if let Some(selected_id) =
                    coordinator.take_executor_override(&original.id, invocation)
                {
                    executor = resolve_recovery_profile(hub, scope, &selected_id)?;
                    recovered = true;
                }
                Some(invocation)
            } else {
                None
            };
        loop {
            match Box::pin(invoke_api_with_retries(hub, &original, &executor, &prompt)).await {
                Ok(raw) => {
                    let output = require_output(&executor, raw)?;
                    let duration = started.elapsed();
                    if let (Some(coordinator), Some(invocation)) = (&coordinator, invocation) {
                        let report = budget::current().map(|budget| budget.report());
                        if let Err(error) = coordinator.record_success(
                            &original.id,
                            invocation,
                            &output,
                            duration.as_millis() as u64,
                            report,
                        ) {
                            // A successful paid call stays successful even if a
                            // sibling journal update cannot be written.
                            eprintln!("navo: cannot update recovery journal: {error}");
                        }
                    }
                    return Ok((output, duration));
                }
                Err(err) => {
                    if !is_transient_network_error(&err) || recovered {
                        return Err(err);
                    }
                    let Some(scope) = scope.as_ref() else {
                        return Err(err);
                    };
                    let options = recovery_options(hub, &original, scope);
                    if options.is_empty() {
                        return Err(err);
                    }
                    // Refuse to pause for a manual recovery choice when the
                    // active budget already blocks another paid call.
                    budget::can_start_call()?;
                    let (pending, receiver) =
                        scope
                            .broker
                            .register(&scope.session_id, &original.id, options);
                    if let (Some(coordinator), Some(invocation)) = (&coordinator, invocation) {
                        let report = budget::current().map(|budget| budget.report());
                        if let Err(error) = coordinator.pause(
                            pending.clone(),
                            &original.id,
                            invocation,
                            report,
                        ) {
                            scope.broker.remove(&scope.session_id, &pending.id);
                            return Err(error.context("Cannot persist pending recovery"));
                        }
                    }
                    let guard = PendingRecoveryGuard {
                        broker: scope.broker.clone(),
                        session_id: scope.session_id.clone(),
                        recovery_id: pending.id.clone(),
                    };
                    // Never wait past the remaining wall-clock budget so an
                    // expired budget stops the pause immediately.
                    let pause = budget::remaining()
                        .map(|remaining| remaining.min(RECOVERY_PAUSE))
                        .unwrap_or(RECOVERY_PAUSE);
                    let decision = wait_for_recovery(receiver, pause).await;
                    // A resolved request was already removed by the broker; a
                    // timeout, cancellation or session clear needs explicit cleanup.
                    drop(guard);
                    // Surface a budget stop that occurred while waiting instead of
                    // reporting a misleading recovery expiry.
                    budget::check_alive()?;
                    let Some(selected_id) = decision else {
                        return Err(err.context(format!(
                            "Network retries exhausted; recovery request '{}' expired after {} seconds",
                            pending.id,
                            pause.as_secs()
                        )));
                    };
                    executor = resolve_recovery_profile(hub, scope, &selected_id)?;
                    recovered = true;
                }
            }
        }
    }))
    .await
}

/// Retry only transient network failures at most twice in the active budget.
/// Credentials, validation, CLI, cancellation and budget errors return
/// immediately without another request.
async fn invoke_api_with_retries(
    hub: &HubConfig,
    original: &Profile,
    executor: &Profile,
    prompt: &str,
) -> Result<String> {
    let mut retries = 0usize;
    loop {
        let call = crate::runtime::api::invoke_raw(hub, &executor.id, prompt);
        let result = if executor.id == original.id {
            call.await
        } else {
            budget::executor_scope(
                budget::current(),
                executor.id.clone(),
                Some(original.id.clone()),
                call,
            )
            .await
        };
        match result {
            Ok((raw, _)) => return Ok(raw),
            Err(err) => {
                if !is_transient_network_error(&err) || retries >= MAX_NETWORK_RETRIES {
                    return Err(err);
                }
                // Refuse to sleep or replay when the shared budget is already
                // stopped, exhausted or cancelled.
                budget::can_start_call()?;
                retries += 1;
                cancel_safe_backoff(retries).await;
                budget::check_alive()?;
            }
        }
    }
}

/// Cancellation-safe exponential backoff: `tokio::time::sleep` has no side
/// effects when the surrounding budget or session future is dropped.
async fn cancel_safe_backoff(attempt: usize) {
    let shift = attempt.saturating_sub(1).min(4) as u32;
    let delay = Duration::from_millis(RETRY_BACKOFF_MS.saturating_mul(1u64 << shift));
    tokio::time::sleep(delay).await;
}

/// Wait for a recovery choice in a cancellation-safe way.
async fn wait_for_recovery(
    mut receiver: tokio::sync::oneshot::Receiver<String>,
    pause: Duration,
) -> Option<String> {
    tokio::select! {
        decision = &mut receiver => decision.ok(),
        _ = tokio::time::sleep(pause) => None,
    }
}

/// Removes a pending recovery entry when the wait ends for any reason.
struct PendingRecoveryGuard {
    broker: Arc<RecoveryBroker>,
    session_id: String,
    recovery_id: String,
}

impl Drop for PendingRecoveryGuard {
    fn drop(&mut self) {
        self.broker.remove(&self.session_id, &self.recovery_id);
        if let Some(coordinator) = self.broker.coordinator(&self.session_id) {
            if let Err(error) = coordinator.remove_pending(&self.recovery_id) {
                eprintln!("navo: cannot update recovery journal: {error}");
            }
        }
    }
}

/// Build the approved editable API options for one paused request.
fn recovery_options(
    hub: &HubConfig,
    original: &Profile,
    scope: &RecoveryScope,
) -> Vec<RecoveryOption> {
    let mut options: Vec<RecoveryOption> = Vec::new();
    let mut add = |profile: &Profile| {
        if profile.engine != "api" || !profile.enabled || !profile.allow_edits {
            return;
        }
        if profile.connection_id.trim().is_empty()
            || !hub.api_profiles.contains_key(&profile.id)
            || !hub
                .connection_revisions
                .contains_key(&profile.connection_id)
        {
            return;
        }
        if options.iter().any(|option| option.id == profile.id) {
            return;
        }
        let name = profile.name.trim();
        options.push(RecoveryOption {
            id: profile.id.clone(),
            name: if name.is_empty() {
                profile.id.clone()
            } else {
                name.to_string()
            },
        });
    };
    add(original);
    for profile in &scope.team {
        add(profile);
    }
    options
}

/// Resolve the selected recovery profile and verify it still has a pinned
/// editable API connection before replaying the exact original request.
fn resolve_recovery_profile(
    hub: &HubConfig,
    scope: &RecoveryScope,
    selected_id: &str,
) -> Result<Profile> {
    let profile = scope
        .team
        .iter()
        .find(|profile| profile.id == selected_id)
        .cloned()
        .or_else(|| hub.api_profiles.get(selected_id).cloned())
        .ok_or_else(|| anyhow!("Selected recovery agent '{}' is unavailable", selected_id))?;
    if profile.engine != "api" || !profile.enabled || !profile.allow_edits {
        bail!(
            "Selected recovery agent '{}' is not an enabled editable API agent",
            selected_id
        );
    }
    if profile.connection_id.trim().is_empty()
        || !hub
            .connection_revisions
            .contains_key(&profile.connection_id)
        || !hub.api_profiles.contains_key(&profile.id)
    {
        bail!(
            "Selected recovery agent '{}' has no pinned API connection",
            selected_id
        );
    }
    Ok(profile)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{RecoveryResolveError, RecoveryScope};

    fn api_profile(id: &str, name: &str, allow_edits: bool) -> Profile {
        Profile {
            id: id.into(),
            name: name.into(),
            engine: "api".into(),
            model: "model-a".into(),
            instructions: String::new(),
            enabled: true,
            connection_id: "conn-1".into(),
            allow_edits,
        }
    }

    #[test]
    fn recovery_options_include_original_and_editable_api_teammates_only() {
        let mut hub = HubConfig::new(".");
        let lead = api_profile("lead", "Lead", true);
        let worker = api_profile("w1", "Worker One", true);
        let read_only = api_profile("ro", "Read Only", false);
        let mut cli = api_profile("cli", "CLI Worker", true);
        cli.engine = "claude".into();
        cli.connection_id.clear();
        for profile in [&lead, &worker, &read_only] {
            hub.api_profiles.insert(profile.id.clone(), profile.clone());
        }
        hub.connection_revisions.insert("conn-1".into(), 1);
        let scope = RecoveryScope {
            broker: Arc::new(RecoveryBroker::default()),
            session_id: "session".into(),
            team: vec![lead.clone(), worker.clone(), read_only, cli],
        };
        let options = recovery_options(&hub, &lead, &scope);
        let ids: Vec<&str> = options.iter().map(|option| option.id.as_str()).collect();
        assert_eq!(ids, vec!["lead", "w1"]);
        assert_eq!(options[0].name, "Lead");
        assert_eq!(options[1].name, "Worker One");
    }

    #[tokio::test]
    async fn recovery_wait_expires_and_rejects_stale_id() {
        let broker = Arc::new(RecoveryBroker::default());
        let (pending, receiver) = broker.register(
            "session",
            "lead",
            vec![RecoveryOption {
                id: "lead".into(),
                name: "Lead".into(),
            }],
        );
        let guard = PendingRecoveryGuard {
            broker: broker.clone(),
            session_id: "session".into(),
            recovery_id: pending.id.clone(),
        };
        let decision = wait_for_recovery(receiver, Duration::from_millis(10)).await;
        assert!(decision.is_none());
        drop(guard);
        assert!(broker.pending_for("session").is_empty());
        assert_eq!(
            broker.resolve("session", &pending.id, "lead"),
            Err(RecoveryResolveError::Stale)
        );
    }

    #[tokio::test]
    async fn recovery_rejects_unapproved_profile_and_wakes_selected_agent() {
        let broker = Arc::new(RecoveryBroker::default());
        let (pending, receiver) = broker.register(
            "session",
            "lead",
            vec![
                RecoveryOption {
                    id: "lead".into(),
                    name: "Lead".into(),
                },
                RecoveryOption {
                    id: "w1".into(),
                    name: "Worker One".into(),
                },
            ],
        );
        assert_eq!(
            broker.resolve("session", &pending.id, "ghost"),
            Err(RecoveryResolveError::NotAllowed)
        );
        assert_eq!(broker.pending_for("session").len(), 1);
        let resolved = broker.resolve("session", &pending.id, "w1");
        assert_eq!(resolved, Ok("w1".to_string()));
        assert_eq!(
            wait_for_recovery(receiver, Duration::from_secs(1)).await,
            Some("w1".to_string())
        );
        assert!(broker.pending_for("session").is_empty());
    }
}
