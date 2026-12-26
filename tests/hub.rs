//! End-to-end tests for the local Navo using deterministic mock agents.

use std::path::{Path, PathBuf};
use std::time::Duration;

use navo::{
    build_server, list_messages, run_task, AgentCliConfig, CollaborativeChain, HubConfig,
};
use lc_a2a::{A2AClient, A2AMessage};
use lc_chains::base::BaseChain;

fn mock_bin() -> String {
    env!("CARGO_BIN_EXE_navo").to_string()
}

fn mock_config(workspace: &Path) -> HubConfig {
    let bin = mock_bin();
    let mut config = HubConfig::new(workspace);
    config.helper_command = bin.clone();
    config.claude = AgentCliConfig {
        program: bin.clone(),
        args: vec![
            "mock-agent".into(),
            "--role".into(),
            "claude".into(),
            "--scenario".into(),
            "collab".into(),
        ],
    };
    config.codex = AgentCliConfig {
        program: bin,
        args: vec![
            "mock-agent".into(),
            "--role".into(),
            "codex".into(),
            "--scenario".into(),
            "collab".into(),
        ],
    };
    config.max_rounds = 4;
    config.turn_timeout = Duration::from_secs(20);
    config
}

fn temp_workspace(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("navo-{name}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("create temp workspace");
    dir
}

#[tokio::test]
async fn collaboration_relays_messages_and_shares_workspace() {
    let workspace = temp_workspace("collab");
    let config = mock_config(&workspace);
    let outcome = run_task(&config, "inspect the project and fix the failing test")
        .await
        .expect("collaboration succeeds");

    assert!(
        outcome.output.contains("Claude Code completed the task"),
        "unexpected output: {}",
        outcome.output
    );
    assert!(
        workspace.join("plan.txt").exists(),
        "claude plan file missing"
    );
    assert!(
        workspace.join("review.txt").exists(),
        "codex review file missing"
    );
    assert!(
        workspace.join("claude_final.txt").exists(),
        "claude final file missing"
    );
    assert!(outcome.transcript_path.exists(), "transcript missing");
    assert!(std::fs::read_to_string(&outcome.transcript_path)
        .expect("read transcript")
        .contains("approved: plan reviewed"));

    let messages = list_messages(&outcome.run_dir).expect("list messages");
    assert!(
        messages
            .iter()
            .any(|m| m.from == "claude" && m.to == "codex" && m.text.contains("review")),
        "missing claude -> codex message: {messages:?}"
    );
    assert!(
        messages
            .iter()
            .any(|m| m.from == "codex" && m.to == "claude" && m.text.contains("approved")),
        "missing codex -> claude message: {messages:?}"
    );
    let _ = std::fs::remove_dir_all(workspace);
}

#[tokio::test]
async fn a2a_http_end_to_end() {
    let workspace = temp_workspace("http");
    let config = mock_config(&workspace);
    let server = build_server(config);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral port");
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = server.serve_on(listener).await;
    });
    let base = format!("http://127.0.0.1:{port}");
    let client = A2AClient::new(base).expect("client");
    let card = client.get_agent_card().await.expect("agent card");
    assert!(card.skills.iter().any(|skill| skill.id == "orchestrate"));

    let result = client
        .send_task_and_wait(
            A2AMessage::user("coordinate a small change"),
            Duration::from_secs(30),
        )
        .await
        .expect("A2A task completes");
    assert!(
        result.output.contains("Claude Code completed the task"),
        "unexpected A2A output: {}",
        result.output
    );
    let _ = std::fs::remove_dir_all(workspace);
}

#[tokio::test]
async fn turn_timeout_fails_task_cleanly() {
    let workspace = temp_workspace("timeout");
    let mut config = mock_config(&workspace);
    let bin = mock_bin();
    config.codex = AgentCliConfig {
        program: bin,
        args: vec![
            "mock-agent".into(),
            "--role".into(),
            "codex".into(),
            "--scenario".into(),
            "sleep".into(),
        ],
    };
    config.turn_timeout = Duration::from_millis(300);
    config.max_rounds = 1;
    let chain = CollaborativeChain::new(config);
    let started = std::time::Instant::now();
    let err = chain
        .invoke(std::collections::HashMap::from([(
            "input".to_string(),
            serde_json::Value::String("timeout task".into()),
        )]))
        .await
        .expect_err("sleeping agent should time out");
    let message = err.to_string();
    assert!(message.contains("timed out"), "unexpected error: {message}");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "timeout took too long: {:?}",
        started.elapsed()
    );
    let _ = std::fs::remove_dir_all(workspace);
}

#[tokio::test]
async fn agent_cli_failure_is_reported() {
    let workspace = temp_workspace("fail");
    let mut config = mock_config(&workspace);
    let bin = mock_bin();
    config.codex = AgentCliConfig {
        program: bin,
        args: vec![
            "mock-agent".into(),
            "--role".into(),
            "codex".into(),
            "--scenario".into(),
            "fail".into(),
        ],
    };
    let err = run_task(&config, "failing task")
        .await
        .expect_err("failing agent should fail the task");
    let message = format!("{err:#}");
    assert!(
        message.contains("mock agent failure"),
        "unexpected error: {message}"
    );
    let _ = std::fs::remove_dir_all(workspace);
}

#[tokio::test]
async fn codex_can_be_lead_with_claude_as_peer() {
    let workspace = temp_workspace("codex-lead");
    let mut config = mock_config(&workspace);
    config.lead_agent = "codex".into();
    config.peer_review = true;
    let outcome = run_task(&config, "coordinate with codex as lead")
        .await
        .expect("codex-led collaboration succeeds");
    assert!(
        outcome.output.contains("Codex summarized"),
        "unexpected output: {}",
        outcome.output
    );
    let transcript = std::fs::read_to_string(&outcome.transcript_path).unwrap();
    assert!(transcript.contains("- lead_agent: `codex`"));
    let first_turn = transcript
        .find("## Turn 1 - codex")
        .expect("codex must run first");
    let peer_turn = transcript
        .find("## Turn 2 - claude")
        .expect("claude must review as peer");
    assert!(first_turn < peer_turn);
    let _ = std::fs::remove_dir_all(workspace);
}

#[tokio::test]
async fn single_agent_mode_runs_only_the_lead() {
    let workspace = temp_workspace("solo");
    let mut config = mock_config(&workspace);
    config.lead_agent = "codex".into();
    config.peer_review = false;
    let outcome = run_task(&config, "run this alone")
        .await
        .expect("single-agent run succeeds");
    assert!(
        outcome.output.contains("Codex completed the task alone"),
        "unexpected output: {}",
        outcome.output
    );
    let transcript = std::fs::read_to_string(&outcome.transcript_path).unwrap();
    assert!(transcript.contains("- peer_review: `false`"));
    assert!(transcript.contains("## Turn 1 - codex"));
    assert!(!transcript.contains("## Turn 1 - claude"));
    assert!(!transcript.contains("## Turn 2"));
    assert!(!workspace.join("plan.txt").exists());
    assert!(!workspace.join("claude_final.txt").exists());
    let _ = std::fs::remove_dir_all(workspace);
}
