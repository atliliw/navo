//! End-to-end tests for the local Navo using deterministic mock agents.

mod support;

use std::time::Duration;

use lc_a2a::{A2AClient, A2AMessage};
use lc_chains::base::BaseChain;
use navo::{build_server, list_messages, run_task, CollaborativeChain};
use support::{mock_agent, mock_hub, TestDir};

#[tokio::test]
async fn collaboration_relays_messages_and_shares_workspace() {
    let workspace = TestDir::new("collab");
    let config = mock_hub(&workspace, 4);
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
}

#[tokio::test]
async fn a2a_http_end_to_end() {
    let workspace = TestDir::new("http");
    let config = mock_hub(&workspace, 4);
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
}

#[tokio::test]
async fn turn_timeout_fails_task_cleanly() {
    let workspace = TestDir::new("timeout");
    let mut config = mock_hub(&workspace, 1);
    config.codex = mock_agent("codex", "sleep");
    config.turn_timeout = Duration::from_millis(300);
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
}

#[tokio::test]
async fn agent_cli_failure_is_reported() {
    let workspace = TestDir::new("fail");
    let mut config = mock_hub(&workspace, 4);
    config.codex = mock_agent("codex", "fail");
    let err = run_task(&config, "failing task")
        .await
        .expect_err("failing agent should fail the task");
    let message = format!("{err:#}");
    assert!(
        message.contains("mock agent failure"),
        "unexpected error: {message}"
    );
}

#[tokio::test]
async fn codex_can_be_lead_with_claude_as_peer() {
    let workspace = TestDir::new("codex-lead");
    let mut config = mock_hub(&workspace, 4);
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
}

#[tokio::test]
async fn chat_preserves_the_full_reply_including_literal_protocol_words() {
    let workspace = TestDir::new("chat");
    for lead in ["claude", "codex"] {
        let mut config = mock_hub(&workspace, 4);
        config.lead_agent = lead.into();
        config.peer_review = false;
        config.claude = mock_agent("claude", "chat");
        config.codex = mock_agent("codex", "chat");
        let outcome = run_task(&config, "hello").await.unwrap();
        assert_eq!(
            outcome.output,
            "Hello!\nThe literal protocol example is FINAL: text.\nWAIT"
        );
    }
}

#[tokio::test]
async fn single_agent_mode_runs_only_the_lead() {
    let workspace = TestDir::new("solo");
    let mut config = mock_hub(&workspace, 4);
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
}
