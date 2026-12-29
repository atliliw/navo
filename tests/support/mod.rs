//! Shared fixtures for integration tests that run the real CLI in mock mode.

use std::path::{Path, PathBuf};
use std::time::Duration;

use navo::{AgentCliConfig, HubConfig};

const MOCK_BIN: &str = env!("CARGO_BIN_EXE_navo");

pub fn mock_agent(role: &str, scenario: &str) -> AgentCliConfig {
    AgentCliConfig {
        program: MOCK_BIN.into(),
        args: ["mock-agent", "--role", role, "--scenario", scenario]
            .map(String::from)
            .into(),
    }
}

pub fn mock_hub(workspace: &Path, max_rounds: usize) -> HubConfig {
    let mut config = HubConfig::new(workspace);
    config.helper_command = MOCK_BIN.into();
    config.claude = mock_agent("claude", "collab");
    config.codex = mock_agent("codex", "collab");
    config.max_rounds = max_rounds;
    config.turn_timeout = Duration::from_secs(20);
    config
}

/// Tests own their directories until the last file or transcript assertion.
/// Use a new directory even if another test runs the same scenario in parallel.
pub struct TestDir(PathBuf);

impl TestDir {
    pub fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("navo-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).expect("create isolated test directory");
        // Use the stable long ordinary form so tests exercise the same project
        // key as restored history even when TEMP uses an 8.3 short name.
        Self(navo::workspace::stable_project_identity(&dir))
    }
}

impl std::ops::Deref for TestDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        // Do not mask a failed test if a subprocess still holds a file open.
        if let Err(err) = std::fs::remove_dir_all(&self.0) {
            eprintln!("Failed to clean up {}: {err}", self.display());
        }
    }
}
