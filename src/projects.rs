//! Locally approved project folders. HTTP requests cannot register arbitrary paths.
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub(crate) struct Projects {
    file: PathBuf,
    lock: Mutex<()>,
    pub picker: tokio::sync::Semaphore,
}

impl Projects {
    pub fn new(dir: &Path) -> Self {
        Self {
            file: dir.join("projects.json"),
            lock: Mutex::new(()),
            picker: tokio::sync::Semaphore::new(1),
        }
    }
    fn saved(&self) -> Result<Vec<PathBuf>> {
        match std::fs::read(&self.file) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes).context("Cannot read projects.json")?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
            Err(e) => Err(e.into()),
        }
    }
    pub fn list(&self, base: &Path) -> Result<Vec<PathBuf>> {
        let mut paths = vec![base.to_path_buf()];
        for path in self.saved()? {
            if path.is_absolute() && !paths.contains(&path) {
                paths.push(path);
            }
        }
        Ok(paths)
    }
    pub fn resolve(&self, base: &Path, requested: Option<&Path>) -> Result<PathBuf> {
        let path = requested.unwrap_or(base);
        if path == base {
            return Ok(base.to_path_buf());
        }
        anyhow::ensure!(
            path.is_absolute() && self.saved()?.iter().any(|p| p == path),
            "Project is not registered"
        );
        anyhow::ensure!(path.is_dir(), "Project directory is unavailable");
        Ok(path.to_path_buf())
    }
    pub fn update(&self, base: &Path, path: &Path, remove: bool) -> Result<PathBuf> {
        let _guard = self.lock.lock().unwrap();
        let mut saved = self.saved()?;
        if remove {
            anyhow::ensure!(path != base, "Cannot remove startup workspace");
            saved.retain(|p| p != path);
        } else {
            anyhow::ensure!(
                path.is_absolute() && path.is_dir(),
                "Select an existing directory"
            );
            let target = path.canonicalize()?;
            for p in std::iter::once(base).chain(saved.iter().map(PathBuf::as_path)) {
                if p == path || p.canonicalize().ok().as_ref() == Some(&target) {
                    return Ok(p.to_owned());
                }
            }
            saved.push(path.to_path_buf());
        }
        std::fs::create_dir_all(self.file.parent().unwrap())?;
        let tmp = self
            .file
            .with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
        std::fs::write(&tmp, serde_json::to_vec_pretty(&saved)?)?;
        std::fs::rename(tmp, &self.file)?;
        Ok(path.to_path_buf())
    }
}

pub(crate) fn browse_from(current: &Path) -> PathBuf {
    let parent = current.parent().unwrap_or(current);
    // The bundled workspace sits inside the application, beside its source files.
    if current.file_name().is_some_and(|n| n == "workspace")
        && parent
            .file_name()
            .is_some_and(|n| n == "agent-hub-desktop" || n == "navo" || n == "pairkeel")
    {
        return parent.parent().unwrap_or(parent).to_owned();
    }
    parent.to_owned()
}

#[cfg(windows)]
pub(crate) async fn pick(start: PathBuf, chinese: bool) -> Result<Option<PathBuf>> {
    // The shell dialog pumps its own STA message loop. Do not reuse a Tokio worker.
    let (send, receive) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("project-picker".into())
        .spawn(move || {
            let _ = send.send(shell_folder(&start, chinese));
        })?;
    receive
        .await
        .context("Project picker closed unexpectedly")?
}

#[cfg(windows)]
fn navo_window() -> Option<windows::Win32::Foundation::HWND> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowTextW};
    // Only own the dialog from the active Navo window. Never disable an
    // unrelated application if the user switched away after clicking.
    let mut title = [0u16; 512];
    // SAFETY: the buffer is writable for the supplied number of UTF-16 units.
    let (window, len) = unsafe {
        let window = GetForegroundWindow();
        if window.is_null() {
            return None;
        }
        (
            window,
            GetWindowTextW(window, title.as_mut_ptr(), title.len() as i32),
        )
    };
    let caption = String::from_utf16_lossy(&title[..len as usize]);
    (caption == "Navo" || caption.starts_with("Navo - ") || caption.starts_with("Navo — "))
        .then_some(windows::Win32::Foundation::HWND(window))
}

#[cfg(windows)]
fn shell_folder(start: &Path, chinese: bool) -> Result<Option<PathBuf>> {
    use std::os::windows::ffi::OsStringExt;
    use windows::core::{HRESULT, HSTRING};
    use windows::Win32::{
        Foundation::ERROR_CANCELLED,
        System::Com::{
            CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
            COINIT_APARTMENTTHREADED,
        },
        UI::Shell::{
            FileOpenDialog, IFileOpenDialog, IShellItem, SHCreateItemFromParsingName,
            FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
        },
    };
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            // SAFETY: this guard is created only after successful initialization on this thread.
            unsafe { CoUninitialize() }
        }
    }
    // SAFETY: all COM objects live on this STA and drop before its guard.
    // GetDisplayName returns a shell-allocated NUL-terminated string.
    unsafe {
        let owner = navo_window();
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let _apartment = Apartment;
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetOptions(
            dialog.GetOptions()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST,
        )?;
        let path = windows::core::HSTRING::from(start.as_os_str());
        let folder: windows::core::Result<IShellItem> = SHCreateItemFromParsingName(&path, None);
        if let Ok(folder) = folder {
            let _ = dialog.SetFolder(&folder);
        }
        let labels: serde_json::Value =
            serde_json::from_str(include_str!("../web/locales/zh-CN.json"))?;
        let local = |key: &str| {
            if chinese {
                labels[key].as_str().unwrap_or(key).to_owned()
            } else {
                key.to_owned()
            }
        };
        let title = format!(
            "Navo · {}",
            local("Search this folder or paste a path in the address bar")
        );
        dialog.SetTitle(&HSTRING::from(title.as_str()))?;
        dialog.SetOkButtonLabel(&HSTRING::from(local("Select folder").as_str()))?;
        dialog.SetFileNameLabel(&HSTRING::from(local("Folder").as_str()))?;
        if let Err(e) = dialog.Show(owner) {
            if e.code() == HRESULT::from_win32(ERROR_CANCELLED.0) {
                return Ok(None);
            }
            return Err(e.into());
        }
        let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path = std::ffi::OsString::from_wide(name.as_wide());
        CoTaskMemFree(Some(name.0.cast()));
        Ok(Some(PathBuf::from(path)))
    }
}
#[cfg(not(windows))]
pub(crate) async fn pick(_start: PathBuf, _chinese: bool) -> Result<Option<PathBuf>> {
    anyhow::bail!("Folder picker requires Windows")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn opens_among_sibling_projects() {
        assert_eq!(
            browse_from(Path::new("code/agent-hub-desktop/workspace")),
            Path::new("code")
        );
        assert_eq!(browse_from(Path::new("code/other")), Path::new("code"));
    }
    #[test]
    fn only_selected_folders_survive_reload() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let project = dir.join("project one");
        std::fs::create_dir_all(&project).unwrap();
        let projects = Projects::new(&dir);
        assert!(projects.resolve(&dir, Some(&project)).is_err());
        projects.update(&dir, &project, false).unwrap();
        projects.update(&dir, &project, false).unwrap();
        let loaded = Projects::new(&dir);
        assert_eq!(loaded.list(&dir).unwrap().len(), 2);
        assert_eq!(loaded.resolve(&dir, Some(&project)).unwrap(), project);
        loaded.update(&dir, &project, true).unwrap();
        assert!(project.is_dir());
        assert!(loaded.resolve(&dir, Some(&project)).is_err());
    }
}
