//! Background execution of one confirmed local check.
//!
//! The project working tree is only read during snapshot inspection. All
//! materialization and test execution happen inside a freshly created owned
//! scratch directory, and cleanup always runs even after cancellation or
//! failure. The materialization blocking task is never detached while it may
//! still write into the scratch tree.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;

use super::replay::{self, ReplayBinding};
use super::{sanitize_message, LocalChecks, LOCAL_CHECK_TIMEOUT};
use crate::app::local_reports::{self, Lease, ReplayCondition};
use crate::delivery::local_check::{self, LocalResult, Selection};
use crate::delivery::scratch::{self, Scratch};
use crate::delivery::targets;
use crate::delivery::Suite;
use crate::workspace::local_snapshot::{self, SnapshotInfo, SnapshotSource};

const MAX_PEAK_ENTRIES: usize = 50_000;
const MAX_PEAK_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const PEAK_SAMPLE_INTERVAL: Duration = Duration::from_millis(150);
const MAX_ERROR_CHARS: usize = 500;
const MAX_DETAIL_CHARS: usize = 1000;

enum Outcome {
    Completed(LocalResult),
    Failed(String),
    Cancelled,
    TimedOut,
}

enum RunFinished {
    Cancelled,
    TimedOut,
    Done(anyhow::Result<LocalResult>),
}

struct PreparedRun {
    outcome: Outcome,
    replay: Option<ReplayCondition>,
    replay_error: Option<String>,
}

async fn wait_cancelled(receiver: &mut watch::Receiver<bool>) {
    if *receiver.borrow() {
        return;
    }
    let _ = receiver.wait_for(|cancelled| *cancelled).await;
}

fn check_disk(snapshot: &SnapshotInfo) -> Result<(), String> {
    let required = scratch::DEFAULT_MIN_FREE_BYTES.max(snapshot.estimated_bytes.saturating_mul(2));
    if let Some(free) = targets::free_bytes(&std::env::temp_dir()) {
        if free < required {
            return Err(format!(
                "Not enough disk space for a temporary verification copy: {free} bytes available, {required} required."
            ));
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn run(
    local: Arc<LocalChecks>,
    run_id: String,
    project: PathBuf,
    snapshot: SnapshotInfo,
    source: SnapshotSource,
    selection: Selection,
    save_replay: bool,
    replay_binding: Option<ReplayBinding>,
    mut cancel_rx: watch::Receiver<bool>,
    _done_tx: watch::Sender<bool>,
) {
    let project_id = super::project_identity(&project);
    let lane = local.lane(&project_id);
    let _permit = tokio::select! {
        biased;
        _ = wait_cancelled(&mut cancel_rx) => {
            local.finish_run(&run_id, "cancelled", None, None, None, 0);
            return;
        }
        permit = lane.acquire_owned() => match permit {
            Ok(permit) => permit,
            Err(_) => {
                local.finish_run(
                    &run_id,
                    "failed",
                    None,
                    Some("The project check lane is unavailable.".into()),
                    None,
                    0,
                );
                return;
            }
        },
    };

    if *cancel_rx.borrow() {
        local.finish_run(&run_id, "cancelled", None, None, None, 0);
        return;
    }
    local.set_status(&run_id, "preparing");
    let timeout = LOCAL_CHECK_TIMEOUT;
    let deadline = tokio::time::Instant::now() + timeout;
    let temp = std::env::temp_dir();

    // Re-validate the pinned selection before touching the filesystem.
    if let Err(error) = local_check::validate(&selection, &snapshot) {
        let message = format!(
            "Invalid selection: {}",
            sanitize_message(
                &format!("{error:#}"),
                &[project.as_path(), temp.as_path()],
                MAX_ERROR_CHARS,
            )
        );
        local.finish_run(&run_id, "failed", None, Some(message), None, 0);
        return;
    }

    if let Err(message) = check_disk(&snapshot) {
        local.finish_run(&run_id, "failed", None, Some(message), None, 0);
        return;
    }

    let project_for_scratch = project.clone();
    let scratch_result = tokio::task::spawn_blocking(move || {
        Scratch::create(&project_for_scratch, scratch::DEFAULT_MIN_FREE_BYTES)
    })
    .await;
    let scratch = match scratch_result {
        Ok(Ok(scratch)) => scratch,
        Ok(Err(error)) => {
            let message = sanitize_message(
                &format!("{error:#}"),
                &[project.as_path(), temp.as_path()],
                MAX_ERROR_CHARS,
            );
            local.finish_run(
                &run_id,
                "failed",
                None,
                Some(format!(
                    "Cannot prepare temporary verification directory: {message}"
                )),
                None,
                0,
            );
            return;
        }
        Err(_) => {
            local.finish_run(
                &run_id,
                "failed",
                None,
                Some("Cannot prepare temporary verification directory.".into()),
                None,
                0,
            );
            return;
        }
    };
    let scratch_root = scratch.path().to_path_buf();
    let scratch_name = scratch_root
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_owned();

    // Record ownership before materialization so a crash can still be cleaned
    // safely on the next startup. The normal path removes the lease after cleanup.
    let marker_written = std::fs::write(
        scratch_root.join(local_reports::RUN_MARKER_FILE),
        format!("{run_id}\n"),
    )
    .is_ok();
    let lease = Lease {
        run_id: run_id.clone(),
        scratch_name,
    };
    let lease_written =
        marker_written && local_reports::write_lease(&local.data_dir, &lease).is_ok();
    if !lease_written {
        eprintln!("navo: could not record local check scratch ownership");
    }

    let (peak, stop_sampler, sampler) = start_peak_sampler(scratch_root.clone());
    let replay_requested = save_replay || replay_binding.is_some();
    let prepared = prepare_and_run(
        &local,
        &run_id,
        &project,
        &snapshot,
        source,
        &selection,
        save_replay,
        replay_binding.as_ref(),
        &scratch_root,
        deadline,
        &mut cancel_rx,
    )
    .await;
    let outcome = prepared.outcome;
    let replay = prepared.replay;
    let replay_error = prepared.replay_error;

    // Sample one final time while the scratch tree is intact, then stop the
    // sampler and wait for it before deleting anything.
    let final_sample = tokio::task::spawn_blocking({
        let root = scratch_root.clone();
        move || tree_bytes_bounded(&root, MAX_PEAK_ENTRIES, MAX_PEAK_BYTES)
    })
    .await
    .unwrap_or(0);
    peak.fetch_max(final_sample, Ordering::Relaxed);
    stop_sampler.send_replace(true);
    let _ = sampler.await;
    let peak_bytes = peak.load(Ordering::Relaxed);

    local.set_status(&run_id, "cleaning");
    let cleanup_result = tokio::task::spawn_blocking(move || scratch.cleanup()).await;
    let cleanup_error = match cleanup_result {
        Ok(Ok(())) => {
            if let Err(error) = local_reports::remove_lease(&local.data_dir, &run_id) {
                eprintln!("navo: cannot remove local check scratch lease: {error:#}");
            }
            None
        }
        Ok(Err(error)) => {
            let message = sanitize_message(
                &format!("{error:#}"),
                &[project.as_path(), scratch_root.as_path(), temp.as_path()],
                MAX_ERROR_CHARS,
            );
            Some(format!(
                "Could not clean temporary verification directory: {message}"
            ))
        }
        Err(_) => Some("Could not clean temporary verification directory.".into()),
    };

    // A cancellation requested before the final state is recorded always wins;
    // cancellation can never become a successful green result.
    let outcome = if *cancel_rx.borrow() {
        Outcome::Cancelled
    } else {
        outcome
    };
    let view_root = scratch_root.join("view");
    let roots = [
        project.as_path(),
        scratch_root.as_path(),
        view_root.as_path(),
        temp.as_path(),
    ];
    match outcome {
        Outcome::Completed(result) => {
            let result = sanitize_result(result, &roots);
            let mut stored_replay = replay;
            let mut stored_replay_error = replay_error;
            if !replay::is_replayable_result(&result) {
                stored_replay = None;
                if stored_replay_error.is_none() && replay_requested {
                    stored_replay_error = Some(
                        "This result cannot be replayed because no interpretable test verdict was produced."
                            .into(),
                    );
                }
            }
            local.finish_run_replay(
                &run_id,
                "completed",
                Some(result),
                None,
                cleanup_error,
                peak_bytes,
                stored_replay,
                stored_replay_error,
            );
        }
        Outcome::Cancelled => {
            local.finish_run(&run_id, "cancelled", None, None, cleanup_error, peak_bytes);
        }
        Outcome::TimedOut => {
            local.finish_run(
                &run_id,
                "failed",
                None,
                Some("Local check timed out.".into()),
                cleanup_error,
                peak_bytes,
            );
        }
        Outcome::Failed(message) => {
            local.finish_run(
                &run_id,
                "failed",
                None,
                Some(message),
                cleanup_error,
                peak_bytes,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn prepare_and_run(
    local: &LocalChecks,
    run_id: &str,
    project: &Path,
    snapshot: &SnapshotInfo,
    source: SnapshotSource,
    selection: &Selection,
    save_replay: bool,
    replay_binding: Option<&ReplayBinding>,
    scratch_root: &Path,
    deadline: tokio::time::Instant,
    cancel_rx: &mut watch::Receiver<bool>,
) -> PreparedRun {
    let plain = |outcome: Outcome| PreparedRun {
        outcome,
        replay: None,
        replay_error: None,
    };
    if *cancel_rx.borrow() {
        return plain(Outcome::Cancelled);
    }
    let dest = scratch_root.join("view");
    let project_for_materialize = project.to_path_buf();
    let snapshot_for_materialize = snapshot.clone();
    let dest_for_materialize = dest.clone();
    let mut handle = tokio::task::spawn_blocking(move || {
        local_snapshot::materialize_for(
            &project_for_materialize,
            &snapshot_for_materialize,
            &dest_for_materialize,
            source,
        )
    });
    let mut cancelled_during = false;
    let mut timed_out_during = false;
    let selected: Option<Result<anyhow::Result<()>, tokio::task::JoinError>> = tokio::select! {
        biased;
        _ = wait_cancelled(cancel_rx) => {
            cancelled_during = true;
            None
        }
        _ = tokio::time::sleep_until(deadline) => {
            timed_out_during = true;
            None
        }
        result = &mut handle => Some(result),
    };
    let materialize_result = match selected {
        Some(result) => result,
        None => {
            // Never drop cleanup while the blocking materialization may still
            // be writing into the scratch directory. Wait for it to finish.
            handle.await
        }
    };
    if cancelled_during || *cancel_rx.borrow() {
        return plain(Outcome::Cancelled);
    }
    if timed_out_during {
        return plain(Outcome::TimedOut);
    }
    let temp = std::env::temp_dir();
    match materialize_result {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            let message = sanitize_message(
                &format!("{error:#}"),
                &[project, scratch_root, dest.as_path(), temp.as_path()],
                MAX_ERROR_CHARS,
            );
            return plain(Outcome::Failed(format!(
                "Cannot prepare independent verification copy: {message}"
            )));
        }
        Err(_) => {
            return plain(Outcome::Failed(
                "Cannot prepare independent verification copy.".into(),
            ));
        }
    }
    if *cancel_rx.borrow() {
        return plain(Outcome::Cancelled);
    }
    let mut replay_condition: Option<ReplayCondition> = None;
    let mut replay_error: Option<String> = None;
    if let Some(binding) = replay_binding {
        let view_root = dest.clone();
        let selection_for_capture = selection.clone();
        let head_for_capture = snapshot.head.clone();
        let binding_for_capture = binding.clone();
        let captured = tokio::task::spawn_blocking(move || {
            let condition = replay::capture_condition(
                &view_root,
                &selection_for_capture,
                &head_for_capture,
                &binding_for_capture.condition.root_report_id,
                Some(binding_for_capture.parent_report_id.clone()),
            )
            .map_err(|error| format!("{error:#}"))?;
            if !replay::condition_matches(&condition, &binding_for_capture.condition) {
                return Err("Replay conditions no longer match the saved condition.".into());
            }
            Ok::<_, String>(condition)
        })
        .await;
        let reason = match captured {
            Ok(Ok(condition)) => {
                replay_condition = Some(condition);
                None
            }
            Ok(Err(reason)) => Some(reason),
            Err(_) => Some("Cannot confirm replay conditions before starting tests.".into()),
        };
        if let Some(reason) = reason {
            let message = sanitize_message(
                &reason,
                &[project, scratch_root, dest.as_path(), temp.as_path()],
                MAX_ERROR_CHARS,
            );
            let error = format!("Replay stopped before tests started: {message}");
            return PreparedRun {
                outcome: Outcome::Failed(error),
                replay: None,
                replay_error: Some(message),
            };
        }
    } else if save_replay {
        if matches!(selection.suite, Suite::Node)
            && selection.regression.is_some()
            && selection.sample.is_none()
        {
            let view_root = dest.clone();
            let selection_for_capture = selection.clone();
            let head_for_capture = snapshot.head.clone();
            let run_id_for_capture = run_id.to_owned();
            let captured = tokio::task::spawn_blocking(move || {
                replay::capture_condition(
                    &view_root,
                    &selection_for_capture,
                    &head_for_capture,
                    &run_id_for_capture,
                    None,
                )
                .map_err(|error| format!("{error:#}"))
            })
            .await;
            match captured {
                Ok(Ok(condition)) => replay_condition = Some(condition),
                Ok(Err(reason)) => {
                    let message = sanitize_message(
                        &reason,
                        &[project, scratch_root, dest.as_path(), temp.as_path()],
                        MAX_ERROR_CHARS,
                    );
                    replay_error = Some(format!("Cannot save replay conditions: {message}"));
                }
                Err(_) => {
                    replay_error = Some("Cannot save replay conditions.".into());
                }
            }
        } else {
            replay_error = Some("Only Node named test cases can save replay conditions.".into());
        }
    }
    if *cancel_rx.borrow() {
        return PreparedRun {
            outcome: Outcome::Cancelled,
            replay: None,
            replay_error: None,
        };
    }
    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
    if remaining.is_zero() {
        return PreparedRun {
            outcome: Outcome::TimedOut,
            replay: replay_condition,
            replay_error,
        };
    }
    local.set_status(run_id, "running");
    let run_future = local_check::run(&dest, snapshot, selection, remaining);
    tokio::pin!(run_future);
    let finished = tokio::select! {
        biased;
        _ = wait_cancelled(cancel_rx) => RunFinished::Cancelled,
        _ = tokio::time::sleep_until(deadline) => RunFinished::TimedOut,
        result = &mut run_future => RunFinished::Done(result),
    };
    match finished {
        RunFinished::Cancelled => PreparedRun {
            outcome: Outcome::Cancelled,
            replay: None,
            replay_error: None,
        },
        RunFinished::TimedOut => PreparedRun {
            outcome: Outcome::TimedOut,
            replay: replay_condition,
            replay_error,
        },
        RunFinished::Done(result) => {
            if *cancel_rx.borrow() {
                return PreparedRun {
                    outcome: Outcome::Cancelled,
                    replay: None,
                    replay_error: None,
                };
            }
            match result {
                Ok(result) => PreparedRun {
                    outcome: Outcome::Completed(result),
                    replay: replay_condition,
                    replay_error,
                },
                Err(error) => {
                    let message = sanitize_message(
                        &format!("{error:#}"),
                        &[project, scratch_root, dest.as_path(), temp.as_path()],
                        MAX_ERROR_CHARS,
                    );
                    PreparedRun {
                        outcome: Outcome::Failed(format!("Local check failed: {message}")),
                        replay: None,
                        replay_error: None,
                    }
                }
            }
        }
    }
}

fn sanitize_result(mut result: LocalResult, roots: &[&Path]) -> LocalResult {
    result.detail = sanitize_message(&result.detail, roots, MAX_DETAIL_CHARS);
    if result.detail.is_empty() {
        result.detail = "No details available.".into();
    }
    result
}

fn tree_bytes_bounded(root: &Path, max_entries: usize, max_bytes: u64) -> u64 {
    let mut stack = vec![root.to_path_buf()];
    let mut entries = 0usize;
    let mut bytes = 0u64;
    while let Some(dir) = stack.pop() {
        let Ok(read_dir) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in read_dir.flatten() {
            entries += 1;
            if entries > max_entries || bytes >= max_bytes {
                return bytes.min(max_bytes);
            }
            let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if crate::workspace::is_link_metadata(&meta) {
                continue;
            }
            if meta.is_dir() {
                stack.push(entry.path());
            } else if meta.is_file() {
                bytes = bytes.saturating_add(meta.len());
                if bytes >= max_bytes {
                    return max_bytes;
                }
            }
        }
    }
    bytes
}

fn start_peak_sampler(
    root: PathBuf,
) -> (
    Arc<AtomicU64>,
    watch::Sender<bool>,
    tokio::task::JoinHandle<()>,
) {
    let peak = Arc::new(AtomicU64::new(0));
    let peak_for_sampler = peak.clone();
    let (stop_tx, mut stop_rx) = watch::channel(false);
    let handle = tokio::spawn(async move {
        let mut interval = tokio::time::interval(PEAK_SAMPLE_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                // Keep the non-Send watch read guard scoped inside this future
                // so the select never holds it across the spawn_blocking await.
                _ = async {
                    let _ = stop_rx.wait_for(|stopped| *stopped).await;
                } => break,
                _ = interval.tick() => {
                    let root = root.clone();
                    let sampled = tokio::task::spawn_blocking(move || {
                        tree_bytes_bounded(&root, MAX_PEAK_ENTRIES, MAX_PEAK_BYTES)
                    })
                    .await
                    .unwrap_or(0);
                    peak_for_sampler.fetch_max(sampled, Ordering::Relaxed);
                }
            }
        }
    });
    (peak, stop_tx, handle)
}
