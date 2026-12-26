//! A2A server exposing the collaborative Claude Code / Codex chain.

use std::sync::Arc;

use anyhow::{anyhow, Result};
use lc_a2a::protocol::{A2ATransport, AgentInterface, AgentSkill};
use lc_a2a::{A2AServer, AgentCard, ServeConfig};

use crate::config::HubConfig;
use crate::orchestrator::CollaborativeChain;

/// Build the A2A server (card + chain + optional bearer auth) without binding.
pub fn build_server(config: HubConfig) -> A2AServer {
    let url = format!("http://{}:{}", config.bind, config.port);
    let card = AgentCard::new(
        "navo",
        "Local orchestrator that lets Claude Code and Codex collaborate on one task",
        url,
    )
    .with_protocol_version("1.0.1")
    .with_supported_interface(AgentInterface::new("1.0.1", A2ATransport::JsonRpc, "/"))
    .with_skill(AgentSkill::new(
        "orchestrate",
        "Orchestrate",
        "Run one task across local Claude Code and Codex agents sharing a workspace and message bus",
    ));

    let chain = Arc::new(CollaborativeChain::new(config.clone()));
    let mut server = A2AServer::new(chain)
        .with_card(card)
        .with_supported_protocol_version("1.0.1");
    if let Some(token) = &config.auth_token {
        server = server.with_auth_token(token.clone());
    }
    server
}

/// Serve over HTTP using the configured bind/port/auth settings.
pub async fn serve(config: HubConfig) -> Result<()> {
    let bind = config.bind.clone();
    let port = config.port;
    let auth_token = config.auth_token.clone();
    let server = build_server(config);
    println!("navo listening on http://{bind}:{port}");
    println!("agent card: http://{bind}:{port}/.well-known/agent-card.json");
    let serve_config = ServeConfig {
        bind,
        port,
        auth_token,
        ..ServeConfig::default()
    };
    server
        .serve_with(serve_config)
        .await
        .map_err(|err| anyhow!("A2A server failed: {err}"))
}
