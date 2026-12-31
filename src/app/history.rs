//! Conversation ordering and bounded context for desktop sessions.
//!
//! A record represents one run. Several runs can form one conversation.
//! All operations on this index run under the same lock as the records.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};

use super::{ApiError, SessionRecord, SessionStatus};
use crate::orchestrator::CollaborationEvent;

/// Maximum prior turns included in follow-up conversation context.
pub(super) const MAX_PRIOR_TURNS: usize = 6;
const MAX_CONTEXT_CHARS: usize = 12_000;

/// Older single-agent runs saved only a trailing status line. Recover the
/// preceding reply for display and follow-ups without rewriting the audit log.
fn restore_chat_reply(record: &mut SessionRecord) {
    if record.peer_review || record.delivery.is_some() || record.status != SessionStatus::Completed
    {
        return;
    }
    for event in record.events.iter().rev() {
        let CollaborationEvent::TurnFinished {
            agent,
            raw_output,
            final_text: Some(summary),
            ..
        } = event
        else {
            continue;
        };
        if agent != &record.lead_agent || record.output.as_ref() != Some(summary) {
            return;
        }
        // Only match the old standalone footer, never inline examples or a
        // response consisting entirely of the marked answer.
        if let Some((body, footer)) = raw_output.trim().rsplit_once('\n') {
            let body = body.trim();
            if !body.is_empty()
                && footer.trim().strip_prefix("FINAL:").map(str::trim) == Some(summary.as_str())
            {
                record.output = Some(body.to_owned());
            }
        }
        return;
    }
}

#[derive(Default)]
pub(super) struct History {
    records: HashMap<String, SessionRecord>,
    // Thread slots are process-local. Only parent links are persisted.
    thread_of: HashMap<String, usize>,
    tails: Vec<String>,
}

impl History {
    /// Older clients could send multiple replies to the same turn. Merge
    /// siblings in send order, using IDs to break timestamp ties. Only enqueue
    /// children after their parent so a clock change cannot invert a chain.
    pub(super) fn restore(mut records: HashMap<String, SessionRecord>) -> Self {
        for record in records.values_mut() {
            restore_chat_reply(record);
        }
        let mut children = HashMap::<String, Vec<_>>::new();
        let mut roots = Vec::new();
        for record in records.values() {
            let parent = record.parent_id.as_ref().and_then(|id| records.get(id));
            match parent {
                Some(parent) if parent.workspace == record.workspace => {
                    children
                        .entry(parent.id.clone())
                        .or_default()
                        .push(Reverse((record.created_at_ms, record.id.clone())));
                }
                // A missing or cross-project parent must never contribute context.
                _ => roots.push(record.id.clone()),
            }
        }

        let mut history = Self::default();
        for root in roots {
            let thread = history.tails.len();
            let mut next = BinaryHeap::new();
            let mut current = Some(root);
            while let Some(id) = current {
                if let Some(replies) = children.remove(&id) {
                    next.extend(replies);
                }
                // Every queued ID came from this map and has exactly one parent.
                let mut record = records.remove(&id).expect("queued session must exist");
                history.link(&mut record, thread);
                history.records.insert(id, record);
                current = next.pop().map(|Reverse((_, id))| id);
            }
        }
        // Only cycles and their descendants have no reachable root. Preserve
        // every message as an independent chat rather than guessing its order.
        for (id, mut record) in records {
            history.link(&mut record, history.tails.len());
            history.records.insert(id, record);
        }
        history
    }

    fn link(&mut self, record: &mut SessionRecord, thread: usize) {
        self.thread_of.insert(record.id.clone(), thread);
        record.parent_id = if let Some(tail) = self.tails.get_mut(thread) {
            Some(std::mem::replace(tail, record.id.clone()))
        } else {
            self.tails.push(record.id.clone());
            None
        };
    }

    pub(super) fn get(&self, id: &str) -> Option<&SessionRecord> {
        self.records.get(id)
    }

    pub(super) fn get_mut(&mut self, id: &str) -> Option<&mut SessionRecord> {
        self.records.get_mut(id)
    }

    pub(super) fn values(&self) -> impl Iterator<Item = &SessionRecord> {
        self.records.values()
    }

    /// Resolve even a stale selection to the latest turn in constant time.
    /// An active predecessor rejects the new turn instead of queueing it; an
    /// explicit retry after a failure is allowed to proceed immediately.
    ///
    /// Handoff children (records with an explicit purpose) are stricter: their
    /// preview is bound to one exact parent, so a stale parent must be rejected
    /// atomically before any thread state changes. Otherwise a second diagnosis
    /// or repair could attach to an old parent and lose the newer handoff's
    /// budget accounting.
    pub(super) fn append(
        &mut self,
        record: &mut SessionRecord,
    ) -> Result<Option<String>, ApiError> {
        // Active runs no longer queue follow-up sessions. A steerable Codex
        // turn receives same-turn instructions through /steer instead; every
        // other active run rejects the follow-up until it finishes.
        let thread = if let Some(id) = &record.parent_id {
            let thread = *self
                .thread_of
                .get(id)
                .ok_or_else(|| ApiError::not_found("Previous session missing"))?;
            let latest = &self.records[&self.tails[thread]];
            if latest.workspace != record.workspace {
                return Err(ApiError::bad_request(
                    "Continue a task in the same workspace",
                ));
            }
            if record.purpose.is_some() && latest.id.as_str() != id.as_str() {
                return Err(ApiError::conflict(
                    "Handoff parent is no longer the latest session. Generate a new preview.",
                ));
            }
            if matches!(
                latest.status,
                SessionStatus::Running | SessionStatus::Queued
            ) {
                return Err(ApiError::conflict(
                    "Previous task is still running. Wait for it to finish, stop it, or steer the running Codex turn when supported.",
                ));
            }
            thread
        } else {
            self.tails.len()
        };
        self.link(record, thread);
        self.records.insert(record.id.clone(), record.clone());
        Ok(None)
    }

    /// A normal chat turn or a change of agent does not reset the criteria.
    /// Follow the parent chain even beyond the model's context window.
    pub(super) fn test_baseline<'a>(
        &'a self,
        mut parent: Option<&'a str>,
        workspace: &str,
        suite: crate::delivery::Suite,
    ) -> Option<String> {
        while let Some(id) = parent {
            let row = self.get(id)?;
            if row.workspace != workspace {
                return None;
            }
            if row.delivery.is_some_and(|p| p.suite == suite) {
                for event in &row.events {
                    if let CollaborationEvent::TestBaseline { digest, files } = event {
                        if *files > 0 {
                            return Some(digest.clone());
                        }
                    }
                }
            }
            parent = row.parent_id.as_deref();
        }
        None
    }

    /// Include completed exchanges and compact test evidence. Using the
    /// captured parent instead of the current tail excludes later queued requests.
    /// Turns matched by `skip` are omitted after the cursor advances to their
    /// parent, so skipped turns never become part of the conversation context.
    pub(super) fn prompt_filtered<'a>(
        &'a self,
        mut parent: Option<&'a str>,
        workspace: &str,
        task: &str,
        skip: impl Fn(&str) -> bool,
    ) -> Result<String, ApiError> {
        let mut exchanges = Vec::new();
        for _ in 0..MAX_PRIOR_TURNS {
            let Some(id) = parent else { break };
            let previous = self
                .get(id)
                .ok_or_else(|| ApiError::not_found("Previous session missing"))?;
            if previous.workspace != workspace {
                return Err(ApiError::bad_request(
                    "Continue a completed task in the same workspace",
                ));
            }
            parent = previous.parent_id.as_deref();
            if skip(&previous.id) {
                // The skipped turn is not a completed chat exchange, but its
                // parent still contributes earlier context.
                continue;
            }
            if previous.status == SessionStatus::Failed && previous.delivery.is_some() {
                // A handoff needs both sides of a failed replay. Do not merge
                // unrelated attempts, raw logs or unaccepted agent drafts.
                let mut reports = previous
                    .events
                    .iter()
                    .rev()
                    .filter_map(|event| match event {
                        CollaborationEvent::Delivery {
                            attempt,
                            report: Some(r),
                            ..
                        } => Some((attempt, r)),
                        _ => None,
                    });
                if let Some((attempt, failed)) = reports.next().filter(|(_, r)| !r.passed) {
                    let mut evidence = failed.context();
                    if failed.original.as_ref().is_some_and(|o| o.replay) {
                        if let Some((_, current)) = reports.next().filter(|(n, r)| {
                            *n == attempt && r.original.as_ref().is_some_and(|o| !o.replay)
                        }) {
                            evidence = format!("Current suite before replay\n{}\nOriginal suite replay\n{evidence}", current.context());
                        }
                    }
                    exchanges.push((previous.task.as_str(), std::borrow::Cow::Owned(evidence)));
                }
            } else if previous.status == SessionStatus::Completed {
                exchanges.push((
                    previous.task.as_str(),
                    std::borrow::Cow::Borrowed(previous.output.as_deref().unwrap_or_default()),
                ));
            }
        }
        if exchanges.is_empty() {
            return Ok(task.to_owned());
        }
        // Read from the end so even a large response costs at most the
        // context budget. Never clone complete records or their tool logs.
        let mut reversed = Vec::new();
        for (question, answer) in exchanges {
            if !reversed.is_empty() {
                reversed.push('\n');
            }
            let exchange = [answer.as_ref(), "\nAssistant: ", question, "User: "];
            let suffix = exchange.into_iter().flat_map(|part| part.chars().rev());
            reversed.extend(suffix.take(MAX_CONTEXT_CHARS - reversed.len()));
            if reversed.len() == MAX_CONTEXT_CHARS {
                break;
            }
        }
        let context: String = reversed.into_iter().rev().collect();
        Ok(format!(
            "Conversation history (context only):\n{context}\n\nCurrent user request:\n{task}"
        ))
    }

    /// Test wrapper that keeps every prior turn in the conversation context.
    #[cfg(test)]
    pub(super) fn prompt<'a>(
        &'a self,
        parent: Option<&'a str>,
        workspace: &str,
        task: &str,
    ) -> Result<String, ApiError> {
        self.prompt_filtered(parent, workspace, task, |_| false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn turn(id: &str, parent: Option<&str>, workspace: &str) -> SessionRecord {
        serde_json::from_value(json!({
            "id": id, "parent_id": parent, "workspace": workspace,
            "task": id, "status": "completed", "output": format!("reply-{id}"),
            "events": [], "created_at_ms": 1, "updated_at_ms": 1
        }))
        .unwrap()
    }

    #[test]
    fn old_chat_recovers_the_reply_for_display_and_follow_ups() {
        let mut chat = turn("hello", None, "ws");
        chat.peer_review = false;
        chat.output = Some("Greeted user".into());
        chat.events.push(CollaborationEvent::TurnFinished {
            turn: 1,
            agent: chat.lead_agent.clone(),
            raw_output: "Hello!\r\nHow are you?\r\n\r\nFINAL: Greeted user".into(),
            final_text: chat.output.clone(),
            wait: false,
            duration_ms: 5,
        });
        let mut reviewed = chat.clone();
        reviewed.peer_review = true;
        restore_chat_reply(&mut reviewed);
        assert_eq!(reviewed.output, chat.output);

        let history = History::restore(HashMap::from([(chat.id.clone(), chat)]));
        let answer = "Hello!\r\nHow are you?";
        assert_eq!(
            history.get("hello").unwrap().output.as_deref(),
            Some(answer)
        );
        let prompt = history.prompt(Some("hello"), "ws", "Great").unwrap();
        assert!(prompt.contains(answer));
        assert!(!prompt.contains("Greeted user"));
    }

    #[test]
    fn damaged_links_do_not_join_unrelated_conversations() {
        let records = [
            turn("a", Some("b"), "one"),
            turn("b", Some("a"), "one"),
            turn("cycle-child", Some("a"), "one"),
            turn("orphan", Some("missing"), "one"),
            turn("foreign", Some("orphan"), "two"),
        ];
        let mut history = History::restore(
            records
                .into_iter()
                .map(|record| (record.id.clone(), record))
                .collect(),
        );
        assert_eq!(history.values().count(), 5);
        assert!(history.values().all(|record| record.parent_id.is_none()));
        assert!(history
            .append(&mut turn("wrong", Some("foreign"), "one"))
            .is_err());
        assert!(history.get("wrong").is_none());
        let mut reply = turn("reply", Some("a"), "one");
        history.append(&mut reply).unwrap();
        assert_eq!(reply.parent_id.as_deref(), Some("a"));
    }

    #[test]
    fn prompt_uses_the_captured_parent_and_skips_unsuccessful_turns() {
        let mut history = History::default();
        history.append(&mut turn("first", None, "ws")).unwrap();
        let mut failed = turn("failed", Some("first"), "ws");
        failed.status = SessionStatus::Failed;
        history.append(&mut failed).unwrap();
        for id in ["second", "later"] {
            history.append(&mut turn(id, Some("first"), "ws")).unwrap();
        }
        assert_eq!(history.prompt(Some("second"), "ws", "now").unwrap(),
            "Conversation history (context only):\nUser: first\nAssistant: reply-first\nUser: second\nAssistant: reply-second\n\nCurrent user request:\nnow");
        assert!(history.prompt(Some("second"), "other", "now").is_err());
    }

    fn handoff(id: &str, parent: &str, purpose: &str) -> SessionRecord {
        let mut record = turn(id, Some(parent), "ws");
        record.purpose = Some(purpose.into());
        record
    }

    #[test]
    fn stale_explicit_handoffs_are_rejected_without_mutating_thread_state() {
        let mut history = History::default();
        history.append(&mut turn("failed", None, "ws")).unwrap();
        let mut diagnosis = handoff("diagnosis", "failed", "diagnose");
        history.append(&mut diagnosis).unwrap();
        assert_eq!(diagnosis.parent_id.as_deref(), Some("failed"));

        // A second diagnosis or a repair bound to the old failed session is
        // stale now that the diagnosis is the current tail.
        let mut stale = handoff("repeat", "failed", "diagnose");
        let original_parent = stale.parent_id.clone();
        let error = history.append(&mut stale).unwrap_err();
        assert_eq!(error.0, axum::http::StatusCode::CONFLICT);
        assert!(history.get("repeat").is_none());
        assert_eq!(stale.parent_id, original_parent);
        let mut stale_repair = handoff("stale-repair", "failed", "repair");
        let error = history.append(&mut stale_repair).unwrap_err();
        assert_eq!(error.0, axum::http::StatusCode::CONFLICT);
        assert!(history.get("stale-repair").is_none());

        // The tail is still the diagnosis child, so only an append pointing at
        // it succeeds and no rejected record remains in the thread.
        let mut repair = handoff("repair", "diagnosis", "repair");
        history.append(&mut repair).unwrap();
        assert_eq!(repair.parent_id.as_deref(), Some("diagnosis"));
        let mut follow_up = turn("follow-up", Some("repair"), "ws");
        history.append(&mut follow_up).unwrap();
        assert_eq!(follow_up.parent_id.as_deref(), Some("repair"));
    }

    #[test]
    fn active_parent_rejects_follow_up_without_changing_thread() {
        let mut history = History::default();
        history.append(&mut turn("first", None, "ws")).unwrap();
        let mut running = turn("running", Some("first"), "ws");
        running.status = SessionStatus::Running;
        history.append(&mut running).unwrap();
        let mut rejected = turn("rejected", Some("running"), "ws");
        let error = history.append(&mut rejected).unwrap_err();
        assert_eq!(error.0, axum::http::StatusCode::CONFLICT);
        assert!(history.get("rejected").is_none());
        assert_eq!(
            history.get("running").unwrap().status,
            SessionStatus::Running
        );
    }

    #[test]
    fn ordinary_chat_still_resolves_a_stale_parent_to_the_current_tail() {
        let mut history = History::default();
        history.append(&mut turn("first", None, "ws")).unwrap();
        history
            .append(&mut turn("second", Some("first"), "ws"))
            .unwrap();
        let mut stale_chat = turn("chat", Some("first"), "ws");
        history.append(&mut stale_chat).unwrap();
        assert_eq!(stale_chat.parent_id.as_deref(), Some("second"));
    }

    #[test]
    fn prompt_filtered_skips_owners_and_keeps_the_parent_context() {
        let mut history = History::default();
        history.append(&mut turn("original", None, "ws")).unwrap();
        history
            .append(&mut turn("plan", Some("original"), "ws"))
            .unwrap();
        history
            .append(&mut turn("execution", Some("plan"), "ws"))
            .unwrap();
        let prompt = history
            .prompt_filtered(Some("execution"), "ws", "now", |id| id == "plan")
            .unwrap();
        assert_eq!(
            prompt,
            "Conversation history (context only):\nUser: original\nAssistant: reply-original\nUser: execution\nAssistant: reply-execution\n\nCurrent user request:\nnow"
        );
        assert!(!prompt.contains("User: plan"));
        assert!(!prompt.contains("reply-plan"));
    }

    #[test]
    fn prompt_truncation_preserves_unicode_and_the_current_request() {
        let mut history = History::default();
        let mut long = turn("long", None, "ws");
        let suffix = "🧭".repeat(MAX_CONTEXT_CHARS);
        long.output = Some(format!("discard {suffix}"));
        history.append(&mut long).unwrap();
        assert_eq!(
            history.prompt(Some("long"), "ws", "keep").unwrap(),
            format!(
                "Conversation history (context only):\n{suffix}\n\nCurrent user request:\nkeep"
            )
        );
    }
}
