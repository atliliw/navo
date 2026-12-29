//! Locally approved project folders. HTTP requests cannot register arbitrary paths.
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::workspace::git::{same_stable_path, stable_path_identity};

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
        let base = stable_path_identity(base);
        let mut paths = vec![base];
        for path in self.saved()? {
            if !path.is_absolute() {
                continue;
            }
            let identity = stable_path_identity(&path);
            if !paths
                .iter()
                .any(|existing| same_stable_path(existing, &identity))
            {
                paths.push(identity);
            }
        }
        Ok(paths)
    }
    pub fn resolve(&self, base: &Path, requested: Option<&Path>) -> Result<PathBuf> {
        let base_identity = stable_path_identity(base);
        let path = requested.unwrap_or(base);
        if same_stable_path(&base_identity, path) {
            return Ok(base_identity);
        }
        let identity = stable_path_identity(path);
        let registered = self.saved()?.into_iter().find_map(|saved| {
            if !saved.is_absolute() {
                return None;
            }
            let candidate = stable_path_identity(&saved);
            same_stable_path(&candidate, &identity).then_some(candidate)
        });
        let Some(registered) = registered else {
            anyhow::bail!("Project is not registered");
        };
        anyhow::ensure!(registered.is_dir(), "Project directory is unavailable");
        Ok(registered)
    }
    pub fn update(&self, base: &Path, path: &Path, remove: bool) -> Result<PathBuf> {
        let _guard = self.lock.lock().unwrap();
        let base_identity = stable_path_identity(base);
        let path_identity = stable_path_identity(path);
        let mut saved = self.saved()?;
        let result = if remove {
            anyhow::ensure!(
                !same_stable_path(&path_identity, &base_identity),
                "Cannot remove startup workspace"
            );
            saved.retain(|p| !same_stable_path(p, &path_identity));
            path_identity
        } else {
            anyhow::ensure!(
                path.is_absolute() && path.is_dir(),
                "Select an existing directory"
            );
            let existing = std::iter::once(base_identity.as_path())
                .chain(saved.iter().map(PathBuf::as_path))
                .map(stable_path_identity)
                .find(|p| same_stable_path(p, &path_identity));
            if let Some(existing) = existing {
                return Ok(existing);
            }
            saved.push(path_identity.clone());
            path_identity
        };
        std::fs::create_dir_all(self.file.parent().unwrap())?;
        let tmp = self
            .file
            .with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
        std::fs::write(&tmp, serde_json::to_vec_pretty(&saved)?)?;
        std::fs::rename(tmp, &self.file)?;
        Ok(result)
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
        assert_eq!(
            loaded.resolve(&dir, Some(&project)).unwrap(),
            stable_path_identity(&project)
        );
        loaded.update(&dir, &project, true).unwrap();
        assert!(project.is_dir());
        assert!(loaded.resolve(&dir, Some(&project)).is_err());
    }

    #[cfg(windows)]
    fn short_path(path: &Path) -> Option<PathBuf> {
        use std::ffi::OsString;
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;

        let mut input: Vec<u16> = path.as_os_str().encode_wide().collect();
        input.push(0);
        let mut buffer = vec![0u16; 32_768];
        // SAFETY: `input` is NUL-terminated and `buffer` is writable.
        let written =
            unsafe { GetShortPathNameW(input.as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32) };
        if written == 0 || written as usize >= buffer.len() {
            return None;
        }
        buffer.truncate(written as usize);
        Some(PathBuf::from(OsString::from_wide(&buffer)))
    }

    #[test]
    fn resolves_legacy_project_aliases_without_trusting_unregistered_paths() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("Project One");
        let sibling = dir.path().join("Project One Other");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&sibling).unwrap();
        let projects = Projects::new(dir.path());
        projects.update(dir.path(), &project, false).unwrap();
        let identity = stable_path_identity(&project);
        assert_eq!(
            projects.resolve(dir.path(), Some(&project)).unwrap(),
            identity
        );
        assert_eq!(
            projects.resolve(dir.path(), None).unwrap(),
            stable_path_identity(dir.path())
        );
        assert!(projects.resolve(dir.path(), Some(&sibling)).is_err());
        assert_ne!(
            stable_path_identity(&project),
            stable_path_identity(&sibling)
        );
        #[cfg(windows)]
        {
            let slashes = PathBuf::from(project.display().to_string().replace('\\', "/"));
            assert_eq!(
                projects.resolve(dir.path(), Some(&slashes)).unwrap(),
                identity
            );
            let verbatim = PathBuf::from(format!(r"\\?\{}", project.display()));
            assert_eq!(
                projects.resolve(dir.path(), Some(&verbatim)).unwrap(),
                identity
            );
            if let Some(short) = short_path(&project) {
                if short != project {
                    assert_eq!(
                        projects.resolve(dir.path(), Some(&short)).unwrap(),
                        identity
                    );
                }
            }
        }
        // A stored alias of the startup workspace is not listed twice.
        #[cfg(windows)]
        {
            let base_alias = PathBuf::from(dir.path().display().to_string().replace('\\', "/"));
            std::fs::write(
                dir.path().join("projects.json"),
                serde_json::to_vec(&[&project, &base_alias]).unwrap(),
            )
            .unwrap();
            let loaded = Projects::new(dir.path());
            assert_eq!(loaded.list(dir.path()).unwrap().len(), 2);
        }
    }

    #[test]
    fn preserves_missing_project_history_without_registering_it() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("removed project");
        std::fs::write(
            dir.path().join("projects.json"),
            serde_json::to_vec(&[&missing]).unwrap(),
        )
        .unwrap();
        let projects = Projects::new(dir.path());
        let listed = projects.list(dir.path()).unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[1], stable_path_identity(&missing));
        assert!(projects.resolve(dir.path(), Some(&missing)).is_err());
        assert!(listed[1].is_absolute());
        // Listing never deletes recorded project history.
        assert_eq!(projects.list(dir.path()).unwrap().len(), 2);
    }

    #[cfg(windows)]
    #[test]
    fn does_not_expand_trust_through_directory_junctions() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("Real Project");
        std::fs::create_dir_all(&real).unwrap();
        let link = dir.path().join("Linked Project");
        let created = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&real)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        if !created.is_ok_and(|status| status.success()) || !link.is_dir() {
            return;
        }
        let projects = Projects::new(dir.path());
        projects.update(dir.path(), &real, false).unwrap();
        assert!(projects.resolve(dir.path(), Some(&link)).is_err());
        assert_ne!(stable_path_identity(&link), stable_path_identity(&real));
    }

    #[cfg(unix)]
    #[test]
    fn keeps_unix_project_authorization_lexical_without_following_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real project");
        let link = dir.path().join("linked project");
        std::fs::create_dir_all(&real).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let projects = Projects::new(dir.path());
        projects.update(dir.path(), &real, false).unwrap();
        assert!(projects.resolve(dir.path(), Some(&link)).is_err());
        assert_ne!(stable_path_identity(&link), stable_path_identity(&real));
    }
}
