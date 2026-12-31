//! Workspace lifecycle states and transition rules.
//!
//! ```text
//! preparing -> running -> review_ready -> applied -> reverted
//!                      -> needs_repair -> running
//!                      -> blocked
//! review_ready / needs_repair / blocked -> discarded
//! ```
//!
//! Crash recovery may also mark an interrupted apply or undo as `blocked`
//! when the affected files are in a mixed state. A reverted candidate can be
//! discarded to clean up its worktree after undo is no longer available.

use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::WorkspaceError;

/// Persisted lifecycle state of one candidate workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleState {
    Preparing,
    Running,
    ReviewReady,
    NeedsRepair,
    Blocked,
    Applied,
    Reverted,
    Discarded,
}

impl LifecycleState {
    /// Stable machine-readable label.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Preparing => "preparing",
            Self::Running => "running",
            Self::ReviewReady => "review_ready",
            Self::NeedsRepair => "needs_repair",
            Self::Blocked => "blocked",
            Self::Applied => "applied",
            Self::Reverted => "reverted",
            Self::Discarded => "discarded",
        }
    }

    /// Whether `self -> next` is an allowed lifecycle transition.
    pub fn can_transition_to(self, next: Self) -> bool {
        if self == next {
            // A discarded candidate is terminal; repeated discard calls are
            // handled idempotently by the service without a transition.
            return self != Self::Discarded;
        }
        match self {
            Self::Preparing => matches!(next, Self::Running | Self::Blocked | Self::Discarded),
            Self::Running => matches!(next, Self::ReviewReady | Self::NeedsRepair | Self::Blocked),
            Self::ReviewReady => matches!(
                next,
                Self::Applied | Self::NeedsRepair | Self::Blocked | Self::Discarded
            ),
            // Explicit rechecks may return a failed or blocked candidate to
            // review through a normal recorded transition.
            Self::NeedsRepair => {
                matches!(
                    next,
                    Self::Running | Self::ReviewReady | Self::Blocked | Self::Discarded
                )
            }
            Self::Blocked => matches!(
                next,
                Self::ReviewReady | Self::NeedsRepair | Self::Discarded
            ),
            Self::Applied => matches!(next, Self::Reverted | Self::Blocked),
            Self::Reverted => matches!(next, Self::Discarded),
            Self::Discarded => false,
        }
    }

    /// Validate and return the next state.
    pub fn transition_to(self, next: Self) -> Result<Self, WorkspaceError> {
        if self.can_transition_to(next) {
            Ok(next)
        } else {
            Err(WorkspaceError::invalid_state(format!(
                "Cannot move workspace from {} to {}",
                self.as_str(),
                next.as_str()
            )))
        }
    }

    /// Whether a candidate in this state may be discarded.
    pub fn can_discard(self) -> bool {
        matches!(
            self,
            Self::Preparing
                | Self::ReviewReady
                | Self::NeedsRepair
                | Self::Blocked
                | Self::Reverted
        )
    }

    /// Whether a running agent or file-writing operation owns the workspace.
    pub fn is_busy(self) -> bool {
        matches!(self, Self::Preparing | Self::Running)
    }
}

impl fmt::Display for LifecycleState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Small state holder that rejects invalid transitions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateMachine {
    state: LifecycleState,
}

impl StateMachine {
    pub fn new(state: LifecycleState) -> Self {
        Self { state }
    }

    pub fn state(&self) -> LifecycleState {
        self.state
    }

    pub fn transition(&mut self, next: LifecycleState) -> Result<LifecycleState, WorkspaceError> {
        let state = self.state.transition_to(next)?;
        self.state = state;
        Ok(state)
    }
}

/// Result of reconciling one journal during crash recovery.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryOutcome {
    /// Every affected file matched the post-apply state; the apply settled.
    ApplyCompleted,
    /// Every affected file still matched the pre-apply state; nothing changed.
    ApplyNotStarted,
    /// Every affected file matched the pre-apply content after an undo.
    UndoCompleted,
    /// Every affected file still matched the post-apply content; undo did not run.
    UndoNotStarted,
    /// An interrupted worktree creation was cleaned up.
    InterruptedCreateCleaned,
    /// An interrupted creation could not be verified and needs manual inspection.
    InterruptedCreateUnverified,
    /// A run interrupted by shutdown was marked blocked.
    InterruptedRun,
    /// A partially written apply or undo needs manual inspection.
    ManualInspection,
    /// The journal was already stable and needed no changes.
    NoAction,
}

/// Summary returned by [`super::WorkspaceManager::recover`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecoveryReport {
    #[serde(with = "super::uuid_serde")]
    pub candidate_id: Uuid,
    pub project: PathBuf,
    pub state: LifecycleState,
    pub outcome: RecoveryOutcome,
    pub message: String,
    pub manual_inspection_required: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_the_review_apply_and_revert_path() {
        let mut machine = StateMachine::new(LifecycleState::Preparing);
        assert_eq!(
            machine.transition(LifecycleState::Running).unwrap(),
            LifecycleState::Running
        );
        assert_eq!(
            machine.transition(LifecycleState::ReviewReady).unwrap(),
            LifecycleState::ReviewReady
        );
        assert_eq!(
            machine.transition(LifecycleState::Applied).unwrap(),
            LifecycleState::Applied
        );
        assert_eq!(
            machine.transition(LifecycleState::Reverted).unwrap(),
            LifecycleState::Reverted
        );
        assert!(machine.transition(LifecycleState::Applied).is_err());
    }

    #[test]
    fn allows_repair_loop_and_discard_from_finished_review_states() {
        assert!(LifecycleState::Running
            .transition_to(LifecycleState::NeedsRepair)
            .is_ok());
        assert!(LifecycleState::NeedsRepair
            .transition_to(LifecycleState::Running)
            .is_ok());
        for state in [
            LifecycleState::ReviewReady,
            LifecycleState::NeedsRepair,
            LifecycleState::Blocked,
        ] {
            assert!(state.can_discard());
            assert!(state.transition_to(LifecycleState::Discarded).is_ok());
        }
    }

    #[test]
    fn refuses_discard_while_busy_or_applied() {
        assert!(!LifecycleState::Running.can_discard());
        assert!(LifecycleState::Running
            .transition_to(LifecycleState::Discarded)
            .is_err());
        assert!(!LifecycleState::Applied.can_discard());
        assert!(LifecycleState::Applied
            .transition_to(LifecycleState::Discarded)
            .is_err());
        assert!(LifecycleState::Discarded
            .transition_to(LifecycleState::Running)
            .is_err());
        assert!(LifecycleState::Discarded
            .transition_to(LifecycleState::Discarded)
            .is_err());
    }

    #[test]
    fn same_state_is_a_no_op_for_non_terminal_states() {
        for state in [
            LifecycleState::Preparing,
            LifecycleState::Running,
            LifecycleState::ReviewReady,
            LifecycleState::NeedsRepair,
            LifecycleState::Blocked,
            LifecycleState::Applied,
            LifecycleState::Reverted,
        ] {
            assert!(state.can_transition_to(state));
        }
        assert!(!LifecycleState::Discarded.can_transition_to(LifecycleState::Discarded));
    }
}
