//! Double-click entry point for the packaged Windows workbench.
use super::{open_url, serve_desktop, HubConfig};
use anyhow::{Context, Result};
use std::fs::{self, OpenOptions};
use std::path::PathBuf;
use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};

const PORT: u16 = if cfg!(feature = "pilot") {
    18092
} else {
    18090
};

/// Keep CLI subcommands available for agent helpers and headless smoke tests.
pub async fn launch(open: bool) -> Result<()> {
    let result = start(open).await;
    if let Err(error) = &result {
        if open {
            let message: Vec<_> = format!("Navo could not start.\n\n{error:#}\0")
                .encode_utf16()
                .collect();
            let title: Vec<_> = "Navo\0".encode_utf16().collect();
            // SAFETY: both strings are terminated and remain valid until the dialog returns.
            unsafe {
                MessageBoxW(
                    std::ptr::null_mut(),
                    message.as_ptr(),
                    title.as_ptr(),
                    MB_OK | MB_ICONERROR,
                );
            }
        }
    }
    result
}

async fn start(open: bool) -> Result<()> {
    let data = PathBuf::from(std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA unavailable")?)
        .join(if cfg!(feature = "pilot") {
            "Navo Pilot"
        } else {
            "Navo"
        });
    let workspace = data.join("workspace");
    fs::create_dir_all(&workspace).context("Cannot create the Navo workspace")?;
    // Only reopen a running instance holding our profile lock. An unrelated
    // listener on this port must cause a bind error, never a browser launch.
    let instance = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(data.join("desktop.lock"))?;
    match instance.try_lock() {
        Ok(()) => {
            let mut hub = HubConfig::new(workspace);
            hub.peer_review = false;
            hub.max_rounds = 3;
            serve_desktop(hub, data, PORT, false, open).await
        }
        Err(std::fs::TryLockError::WouldBlock) => {
            if open {
                open_url(&format!("http://127.0.0.1:{PORT}"), &data);
            }
            Ok(())
        }
        Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
    }
}
