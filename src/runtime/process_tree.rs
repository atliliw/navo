//! Windows job object lifetime follows the task that launched the CLI.

use std::os::windows::io::{FromRawHandle, OwnedHandle};
use windows_sys::Win32::System::JobObjects::*;

/// Keep the returned handle alive until the agent and its descendants finish.
/// Dropping the last handle terminates wrappers and grandchildren on cancellation.
pub fn attach(child: &tokio::process::Child) -> std::io::Result<OwnedHandle> {
    let process = child
        .raw_handle()
        .ok_or_else(|| std::io::Error::other("Missing process handle"))?;
    // SAFETY: both handles stay owned during assignment. The limit struct has
    // a valid all-zero default and is passed with its exact Win32 layout.
    unsafe {
        let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if handle.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        // Take ownership immediately so both setup failures and cancellation
        // close the job handle exactly once.
        let job = OwnedHandle::from_raw_handle(handle);
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if SetInformationJobObject(
            handle,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const std::ffi::c_void,
            std::mem::size_of_val(&info) as u32,
        ) == 0
            || AssignProcessToJobObject(handle, process as _) == 0
        {
            return Err(std::io::Error::last_os_error());
        }
        Ok(job)
    }
}
