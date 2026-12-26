//! File-backed agent-to-agent message mailbox stored in the shared run dir.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

/// One message sent from one agent to another within a run.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentMessage {
    /// Unique message id.
    pub id: String,
    /// Sender agent name (e.g. `claude`).
    pub from: String,
    /// Recipient agent name (e.g. `codex`).
    pub to: String,
    /// Message body.
    pub text: String,
    /// Creation time in Unix milliseconds.
    pub created_at_ms: u64,
    /// Monotonic ordering key in Unix nanoseconds (older files default to 0).
    #[serde(default)]
    pub order_ns: u64,
}

impl AgentMessage {
    fn sort_key(&self) -> u64 {
        if self.order_ns > 0 {
            self.order_ns
        } else {
            self.created_at_ms.saturating_mul(1_000_000)
        }
    }
}

static LAST_ORDER_NS: AtomicU64 = AtomicU64::new(0);

fn next_order_ns() -> u64 {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    loop {
        let previous = LAST_ORDER_NS.load(Ordering::Relaxed);
        let next = now.max(previous.saturating_add(1));
        if LAST_ORDER_NS
            .compare_exchange(previous, next, Ordering::SeqCst, Ordering::Relaxed)
            .is_ok()
        {
            return next;
        }
    }
}

/// Directory holding message files for a run.
pub fn messages_dir(run_dir: &Path) -> PathBuf {
    run_dir.join("messages")
}

fn validate_name(label: &str, value: &str) -> Result<()> {
    if value.is_empty()
        || !value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        bail!("invalid {label} '{value}': expected [A-Za-z0-9_-]+");
    }
    Ok(())
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Atomically append a message to the run mailbox.
pub fn send_message(run_dir: &Path, from: &str, to: &str, text: &str) -> Result<AgentMessage> {
    validate_name("sender", from)?;
    validate_name("recipient", to)?;
    let text = text.trim();
    if text.is_empty() {
        bail!("message text must not be empty");
    }
    if text.len() > 64 * 1024 {
        bail!("message text exceeds 64 KiB limit");
    }
    let dir = messages_dir(run_dir);
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    let order_ns = next_order_ns();
    let message = AgentMessage {
        id: uuid::Uuid::new_v4().to_string(),
        from: from.to_string(),
        to: to.to_string(),
        text: text.to_string(),
        created_at_ms: now_ms(),
        order_ns,
    };
    let file_name = format!("{:020}-{}.json", order_ns, message.id);
    let target = dir.join(&file_name);
    let temp = dir.join(format!(".{}.tmp", message.id));
    let bytes = serde_json::to_vec_pretty(&message)?;
    std::fs::write(&temp, bytes).with_context(|| format!("write {}", temp.display()))?;
    std::fs::rename(&temp, &target).with_context(|| format!("publish {}", target.display()))?;
    Ok(message)
}

/// Read every message in a run mailbox, oldest first.
///
/// Missing mailboxes read as empty so the first turn needs no setup.
pub fn list_messages(run_dir: &Path) -> Result<Vec<AgentMessage>> {
    let dir = messages_dir(run_dir);
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err).with_context(|| format!("read {}", dir.display())),
    };
    let mut messages = Vec::new();
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.ends_with(".json") || name.starts_with('.') {
            continue;
        }
        let data = std::fs::read_to_string(&path)
            .with_context(|| format!("read message {}", path.display()))?;
        let message: AgentMessage = serde_json::from_str(&data)
            .with_context(|| format!("parse message {}", path.display()))?;
        messages.push(message);
    }
    messages.sort_by(|a, b| {
        a.sort_key()
            .cmp(&b.sort_key())
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(messages)
}

/// Messages addressed to `agent`, oldest first.
pub fn inbox_for(run_dir: &Path, agent: &str) -> Result<Vec<AgentMessage>> {
    Ok(list_messages(run_dir)?
        .into_iter()
        .filter(|m| m.to == agent)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn send_list_and_filter_roundtrip() {
        let dir = std::env::temp_dir().join(format!("navo-mail-{}", uuid::Uuid::new_v4()));
        let first = send_message(&dir, "claude", "codex", "please review").unwrap();
        let second = send_message(&dir, "codex", "claude", "approved").unwrap();
        let all = list_messages(&dir).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0], first);
        assert_eq!(all[1], second);
        let inbox = inbox_for(&dir, "claude").unwrap();
        assert_eq!(inbox.len(), 1);
        assert_eq!(inbox[0].text, "approved");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn rejects_invalid_names_and_empty_text() {
        let dir = std::env::temp_dir().join(format!("navo-mail-{}", uuid::Uuid::new_v4()));
        assert!(send_message(&dir, "../bad", "codex", "hi").is_err());
        assert!(send_message(&dir, "claude", "codex", "   ").is_err());
    }
}
