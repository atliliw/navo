//! Host-side handle for steering one active Codex app-server turn.
//!
//! The HTTP layer and the stdio runner communicate through this handle. The
//! runner publishes the bound `(threadId, turnId)` once `turn/start` returns;
//! steering requests carry the expected turn id to the runner, which confirms
//! or rejects them based on the app-server response.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, oneshot, watch};

/// How long a steer request waits for the active Codex turn to bind.
pub const STEER_BINDING_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the host waits for the runner to confirm or reject a steer.
pub const STEER_CONFIRM_TIMEOUT: Duration = Duration::from_secs(15);

/// Result reported by the runner for one steering request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SteerOutcome {
    /// App-server accepted the input for the expected running turn.
    Delivered { turn_id: String },
    /// The request was stale, unsupported or the runner declined it.
    Rejected { reason: String },
    /// The host could not determine whether the runner applied the request.
    Unknown { reason: String },
}

impl SteerOutcome {
    /// Stable status label persisted in session events and API responses.
    pub fn status(&self) -> &'static str {
        match self {
            Self::Delivered { .. } => "delivered",
            Self::Rejected { .. } => "rejected",
            Self::Unknown { .. } => "unknown",
        }
    }
}

/// One steering instruction sent from the host to the runner loop.
pub struct SteerRequest {
    pub text: String,
    pub reply: oneshot::Sender<SteerOutcome>,
}

#[derive(Debug, Clone, Default)]
struct Binding {
    thread_id: Option<String>,
    turn_id: Option<String>,
    /// True while an app-server turn is running and can accept `turn/steer`.
    active: bool,
    /// True once the runner has stopped for any reason.
    closed: bool,
}

struct Inner {
    binding: watch::Sender<Binding>,
    tx: mpsc::Sender<SteerRequest>,
}

/// Cloneable handle shared by `SessionStore`, the route handler and the runner.
#[derive(Clone)]
pub struct SteerHandle {
    inner: Arc<Inner>,
}

impl SteerHandle {
    /// Create a linked handle and runner-side command receiver.
    pub(crate) fn channel() -> (Self, mpsc::Receiver<SteerRequest>) {
        let (tx, rx) = mpsc::channel(16);
        let (binding, _) = watch::channel(Binding::default());
        let handle = Self {
            inner: Arc::new(Inner { binding, tx }),
        };
        (handle, rx)
    }

    fn current(&self) -> Binding {
        self.inner.binding.borrow().clone()
    }

    /// Publish the running app-server thread and turn identifiers.
    pub(crate) fn set_binding(&self, thread_id: &str, turn_id: &str) {
        let mut next = self.current();
        next.thread_id = Some(thread_id.to_string());
        next.turn_id = Some(turn_id.to_string());
        next.active = !next.closed;
        self.inner.binding.send_replace(next);
    }

    /// Stop accepting steering once the app-server turn finishes.
    pub(crate) fn mark_turn_finished(&self) {
        let mut next = self.current();
        next.active = false;
        self.inner.binding.send_replace(next);
    }

    /// Mark the runner as gone so pending and future requests stop waiting.
    pub fn close(&self) {
        let mut next = self.current();
        next.active = false;
        next.closed = true;
        self.inner.binding.send_replace(next);
    }

    /// Whether the runner is currently bound to an active turn.
    pub fn is_active(&self) -> bool {
        let current = self.current();
        current.active && !current.closed
    }

    /// Last known binding even after the turn has finished, for audit records.
    pub fn last_binding(&self) -> Option<(String, String)> {
        let current = self.current();
        match (current.thread_id, current.turn_id) {
            (Some(thread), Some(turn)) => Some((thread, turn)),
            _ => None,
        }
    }

    /// Wait until the active turn exposes both `threadId` and `turnId`.
    pub async fn wait_binding(&self, timeout: Duration) -> Result<(String, String), String> {
        let deadline = tokio::time::Instant::now() + timeout;
        let mut receiver = self.inner.binding.subscribe();
        loop {
            let current = receiver.borrow_and_update().clone();
            if current.closed {
                return Err("Codex run is no longer active".into());
            }
            if let (true, Some(thread_id), Some(turn_id)) =
                (current.active, current.thread_id, current.turn_id)
            {
                return Ok((thread_id, turn_id));
            }
            match tokio::time::timeout_at(deadline, receiver.changed()).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) => return Err("Codex run is no longer active".into()),
                Err(_) => return Err("Timed out waiting for the Codex turn to start".into()),
            }
        }
    }

    /// Forward one instruction to the runner and wait for runner confirmation.
    pub async fn steer(&self, text: String) -> SteerOutcome {
        if !self.is_active() {
            return SteerOutcome::Rejected {
                reason: "The Codex turn is no longer active".into(),
            };
        }
        let (reply, wait) = oneshot::channel();
        if self
            .inner
            .tx
            .send(SteerRequest { text, reply })
            .await
            .is_err()
        {
            return SteerOutcome::Unknown {
                reason: "Codex runner stopped before accepting the instruction".into(),
            };
        }
        match tokio::time::timeout(STEER_CONFIRM_TIMEOUT, wait).await {
            Ok(Ok(outcome)) => outcome,
            Ok(Err(_)) => SteerOutcome::Unknown {
                reason: "Codex runner stopped before confirming the instruction".into(),
            },
            Err(_) => SteerOutcome::Unknown {
                reason: "Timed out waiting for the Codex runner to confirm the instruction".into(),
            },
        }
    }
}
