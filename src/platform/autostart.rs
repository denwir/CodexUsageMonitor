use std::{
    ffi::OsString,
    fs, io,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};

use windows::{
    Win32::{
        System::Com::{
            CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree, IPersistFile, STGM_READ,
        },
        UI::{
            Shell::{
                FOLDERID_Startup, IShellLinkW, KNOWN_FOLDER_FLAG, SHGetKnownFolderPath, ShellLink,
            },
            WindowsAndMessaging::SW_SHOWMINNOACTIVE,
        },
    },
    core::{Interface, PCWSTR},
};

const MARKER: &str = "CodexUsageMonitor startup shortcut";
const SHORTCUT: &str = "Codex Usage Monitor.lnk";

pub(super) fn set_enabled(config: &Path, enabled: bool) -> Result<bool, String> {
    let exe = std::env::current_exe().map_err(|error| error.to_string())?;
    let config = std::path::absolute(config).map_err(|error| error.to_string())?;
    // SAFETY: Windows returns a task-allocated, terminated path for this process's user.
    let startup = unsafe {
        let path = SHGetKnownFolderPath(&FOLDERID_Startup, KNOWN_FOLDER_FLAG(0), None)
            .map_err(|error| error.to_string())?;
        let directory = PathBuf::from(OsString::from_wide(path.as_wide()));
        CoTaskMemFree(Some(path.0.cast()));
        directory
    };
    set_link(&startup, &exe, &config, enabled)
}

fn set_link(startup: &Path, exe: &Path, config: &Path, enabled: bool) -> Result<bool, String> {
    let target = startup.join(SHORTCUT);
    let exists = match fs::symlink_metadata(&target) {
        Ok(meta) if meta.is_file() => true,
        Ok(_) => return Err("The Startup entry is not a regular shortcut.".into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(error.to_string()),
    };
    if !enabled && !exists {
        return Ok(false);
    }
    // SAFETY: The calling thread owns its COM apartment. Each pointer below refers to
    // an initialized, terminated UTF-16 buffer that is live for the synchronous call.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
            .map_err(|error| error.to_string())?;
        let disk: IPersistFile = link.cast().map_err(|error| error.to_string())?;
        let mut arguments: Vec<u16> = "--tray \"".encode_utf16().collect();
        arguments.extend(config.as_os_str().encode_wide());
        arguments.extend(['"' as u16, 0]);
        if exists {
            let path = wide_path(&target);
            disk.Load(PCWSTR(path.as_ptr()), STGM_READ)
                .map_err(|error| error.to_string())?;
            let mut description = [0; 128];
            link.GetDescription(&mut description)
                .map_err(|error| error.to_string())?;
            let end = description
                .iter()
                .position(|&ch| ch == 0)
                .unwrap_or(description.len());
            if !description[..end].iter().copied().eq(MARKER.encode_utf16()) {
                return Err("The existing Startup shortcut belongs to another app.".into());
            }
            let mut old_arguments = vec![0; 32_768];
            link.GetArguments(&mut old_arguments)
                .map_err(|error| error.to_string())?;
            let end = old_arguments
                .iter()
                .position(|&ch| ch == 0)
                .unwrap_or(old_arguments.len());
            if old_arguments[..end] != arguments[..arguments.len() - 1] {
                return Err("Startup is configured for a different configuration file.".into());
            }
        }
        if !enabled {
            drop(disk);
            drop(link);
            return fs::remove_file(target)
                .map(|()| true)
                .map_err(|error| error.to_string());
        }
        let executable = wide_path(exe);
        let marker = super::wide(MARKER);
        link.SetPath(PCWSTR(executable.as_ptr()))
            .map_err(|error| error.to_string())?;
        link.SetArguments(PCWSTR(arguments.as_ptr()))
            .map_err(|error| error.to_string())?;
        link.SetDescription(PCWSTR(marker.as_ptr()))
            .map_err(|error| error.to_string())?;
        link.SetShowCmd(SW_SHOWMINNOACTIVE)
            .map_err(|error| error.to_string())?;
        let stage = tempfile::tempdir_in(startup).map_err(|error| error.to_string())?;
        let staged = stage.path().join(SHORTCUT);
        let path = wide_path(&staged);
        disk.Save(PCWSTR(path.as_ptr()), false)
            .map_err(|error| error.to_string())?;
        drop(disk);
        drop(link);
        fs::rename(staged, target)
            .map(|()| exists)
            .map_err(|error| error.to_string())
    }
}

fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::WinRT::{RO_INIT_SINGLETHREADED, RoInitialize};

    #[test]
    fn opt_in_shortcut_round_trip_in_a_temporary_folder() {
        // SAFETY: Apartment lifetime is scoped to this test thread.
        unsafe { RoInitialize(RO_INIT_SINGLETHREADED).unwrap() };
        let _apartment = super::super::Apartment;
        let temp = tempfile::tempdir().unwrap();
        let exe = std::env::current_exe().unwrap();
        let target = temp.path().join(SHORTCUT);
        let config = temp.path().join("settings with spaces.toml");
        assert!(!set_link(temp.path(), &exe, &config, false).unwrap());
        assert!(!target.exists());
        assert!(!set_link(temp.path(), &exe, &config, true).unwrap());
        assert!(target.is_file());
        assert!(set_link(temp.path(), &exe, &config, true).unwrap());
        assert!(
            set_link(
                temp.path(),
                &exe,
                &temp.path().join("different.toml"),
                false
            )
            .is_err()
        );
        assert!(set_link(temp.path(), &exe, &config, false).unwrap());
        assert!(!target.exists());
        fs::write(&target, "unrelated").unwrap();
        assert!(set_link(temp.path(), &exe, &config, false).is_err());
        assert_eq!(fs::read_to_string(target).unwrap(), "unrelated");
    }
}
