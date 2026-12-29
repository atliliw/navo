//! Shared process I/O for agent turns and verification commands.
//! The task-local callbacks are optional so CLI and A2A runs need no UI.

use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncReadExt};

pub(crate) mod api;
pub mod budget;
pub(crate) mod capabilities;
#[cfg(windows)]
pub(crate) mod process_tree;
mod stream;
pub(crate) use stream::read_output;

pub(crate) type Progress = Arc<dyn Fn(&str) + Send + Sync>;
pub(crate) type Meter = Arc<dyn Fn(u64, u64) + Send + Sync>;

tokio::task_local! {
    pub(crate) static PROGRESS: Progress;
    pub(crate) static METER: Meter;
}

const LOG_BYTES: usize = 64 * 1024;

/// Keep draining after the limit so the process never blocks on a full pipe.
/// Discarding half the buffer at a time bounds the copying cost on noisy runs.
pub(crate) async fn capture_tail(mut reader: impl AsyncRead + Unpin) -> std::io::Result<String> {
    let mut bytes = Vec::with_capacity(LOG_BYTES);
    // Keep the read buffer on the heap so the async future stays small on
    // tokio worker stacks.
    let mut chunk = vec![0u8; 8192];
    loop {
        let n = reader.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        if bytes.len() + n > LOG_BYTES {
            bytes.drain(..LOG_BYTES / 2);
        }
        bytes.extend_from_slice(&chunk[..n]);
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests;
