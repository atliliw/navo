//! Local Navo: a Codex-Desktop-like workbench for Claude Code × Codex.
//!
//! The hub exposes an A2A v1.0.1 endpoint and a local web workbench. Each
//! submitted task runs the local `claude` and `codex` CLIs as subprocesses in
//! a shared workspace; they exchange messages through the file-backed mailbox
//! while the orchestrator drives alternating turns until a final answer is
//! produced.

pub mod agent;
pub mod app;
pub mod codex;
pub mod config;
pub mod connections;
pub mod delivery;
pub mod mailbox;
pub mod mock_agent;
pub mod orchestrator;
pub mod parallel;
mod projects;
pub mod providers;
pub mod registry;
pub mod routing;
mod runtime;
pub mod server;
pub mod workspace;

pub use agent::{build_prompt, parse_final, parse_wait, run_turn, AgentTurnInput, TurnResult};
pub use app::{
    build_router, serve_desktop, DesktopState, SessionRecord, SessionStatus, SessionStore,
};
pub use config::{AgentCliConfig, HubConfig};
pub use mailbox::{inbox_for, list_messages, send_message, AgentMessage};
pub use orchestrator::{
    run_task, run_task_observed, CollaborationEvent, CollaborationOutcome, CollaborativeChain,
};
pub use routing::{Recommendation, Role, Sample};
pub use server::{build_server, serve};
