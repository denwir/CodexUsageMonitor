use std::{
    ffi::OsString,
    fs, io,
    io::Write,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};

use windows::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS},
        Globalization::{CSTR_EQUAL, CompareStringOrdinal},
        Storage::FileSystem::GetLongPathNameW,
        System::{
            Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree, IPersistFile, STGM_READ},
            Registry::{
                HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_ROUTINE_FLAGS, RRF_RT_REG_BINARY,
                RRF_RT_REG_SZ, RegGetValueW,
            },
        },
        UI::{
            Shell::{
                FOLDERID_Startup, IShellLinkW, KNOWN_FOLDER_FLAG, SHGetKnownFolderPath,
                SLGP_RAWPATH, ShellLink,
            },
            WindowsAndMessaging::SW_SHOWMINNOACTIVE,
        },
    },
    core::{Interface, PCWSTR},
};

const MARKER: &str = "CodexUsageMonitor startup shortcut";
const SHORTCUT: &str = "Codex Usage Monitor.lnk";
const APPROVAL: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\StartupFolder";
const LAYERS: &str = r"Software\Microsoft\Windows NT\CurrentVersion\AppCompatFlags\Layers";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Registration {
    Missing,
    Current,
    Outdated,
    Conflict,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Approval {
    NotRecorded,
    Allowed,
    Disabled,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Elevation {
    NotMarked,
    Marked,
    Unknown,
}

#[derive(Clone, Copy)]
pub(super) struct Status {
    registration: Registration,
    approval: Approval,
    elevation: Elevation,
}

impl Status {
    pub(super) fn unknown() -> Self {
        Self {
            registration: Registration::Unknown,
            approval: Approval::Unknown,
            elevation: Elevation::Unknown,
        }
    }

    pub(super) fn message(self, locale: &crate::config::Locale) -> &'static str {
        use super::popup::local;
        let t = |ru, en| local(locale, ru, en);
        match (self.registration, self.approval, self.elevation) {
            (Registration::Missing | Registration::Outdated, Approval::Disabled, _) => t(
                "Автозагрузка отключена Windows. Проверьте системные настройки.",
                "Startup disabled by Windows. Check system Startup Apps.",
            ),
            (Registration::Missing, _, _) => {
                t("Сейчас: ярлык отсутствует.", "Now: shortcut missing.")
            }
            (Registration::Conflict, _, _) => t(
                "Чужой или повреждённый ярлык. Не заменяем.",
                "Other or damaged shortcut. Not replaced.",
            ),
            (Registration::Unknown, _, _) => t(
                "Не удалось проверить ярлык.",
                "Could not check the shortcut.",
            ),
            (Registration::Outdated, _, _) => t(
                "Сейчас: ярлык устарел. Синхронизируйте.",
                "Now: shortcut outdated. Sync to repair.",
            ),
            (Registration::Current, Approval::Disabled, _) => t(
                "Отключено Windows. Включите в разделе «Автозагрузка» Windows.",
                "Disabled by Windows. Enable it in Windows Startup Apps.",
            ),
            (Registration::Current, _, Elevation::Marked) => t(
                "Запуск от администратора мешает автозагрузке. Проверьте совместимость EXE.",
                "Run as administrator blocks startup. Check EXE compatibility.",
            ),
            (Registration::Current, Approval::Unknown, _)
            | (Registration::Current, _, Elevation::Unknown) => t(
                "Ярлык настроен; состояние Windows неизвестно.",
                "Shortcut configured; Windows state unknown.",
            ),
            (
                Registration::Current,
                Approval::Allowed | Approval::NotRecorded,
                Elevation::NotMarked,
            ) => t(
                "Ярлык настроен. Запуск при входе не проверялся.",
                "Shortcut configured. Sign-in launch not verified.",
            ),
        }
    }
}

fn startup_dir() -> Result<PathBuf, String> {
    // SAFETY: Windows returns a task-allocated, terminated path for this process's user.
    unsafe {
        let path = SHGetKnownFolderPath(&FOLDERID_Startup, KNOWN_FOLDER_FLAG(0), None)
            .map_err(|error| error.to_string())?;
        let directory = PathBuf::from(OsString::from_wide(path.as_wide()));
        CoTaskMemFree(Some(path.0.cast()));
        Ok(directory)
    }
}

pub(super) fn status(config: Option<&Path>, portable: bool) -> Status {
    let mut status = Status::unknown();
    let Some(config) = config.and_then(|path| std::path::absolute(path).ok()) else {
        return status;
    };
    let Ok(exe) = std::env::current_exe() else {
        return status;
    };
    let Ok(startup) = startup_dir() else {
        return status;
    };
    status.registration = registration(&startup, &exe, &config, portable);
    status.approval = startup_approval();
    status.elevation = elevation(&exe);
    status
}

fn startup_approval() -> Approval {
    approval(
        registry_value(HKEY_CURRENT_USER, APPROVAL, SHORTCUT, RRF_RT_REG_BINARY)
            .as_ref()
            .map(|value| value.as_deref()),
    )
}

fn approval(value: Result<Option<&[u8]>, &()>) -> Approval {
    match value {
        Ok(None) => Approval::NotRecorded,
        Ok(Some(bytes)) if bytes.len() == 12 => {
            match u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) {
                2 | 6 => Approval::Allowed,
                3 | 7 => Approval::Disabled,
                _ => Approval::Unknown,
            }
        }
        _ => Approval::Unknown,
    }
}

fn registry_value(
    hive: HKEY,
    key: &str,
    name: &str,
    flags: REG_ROUTINE_FLAGS,
) -> Result<Option<Vec<u8>>, ()> {
    let key = super::wide(key);
    let name = super::wide(name);
    let mut buffer = vec![0u8; 8192];
    let mut size = buffer.len() as u32;
    // SAFETY: Both terminated strings, writable size and data buffer are valid for the call.
    let result = unsafe {
        RegGetValueW(
            hive,
            PCWSTR(key.as_ptr()),
            PCWSTR(name.as_ptr()),
            flags,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    match result {
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(None),
        ERROR_SUCCESS if size as usize <= buffer.len() => {
            buffer.truncate(size as usize);
            Ok(Some(buffer))
        }
        _ => Err(()),
    }
}

fn layers_run_as_admin(bytes: &[u8]) -> Option<bool> {
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    let units = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect::<Vec<_>>();
    let text = String::from_utf16(&units).ok()?;
    Some(
        text.trim_end_matches('\0')
            .split_whitespace()
            .any(|layer| layer.eq_ignore_ascii_case("RUNASADMIN")),
    )
}

fn elevation(exe: &Path) -> Elevation {
    let Some(name) = exe.to_str() else {
        return Elevation::Unknown;
    };
    let mut unknown = false;
    for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        match registry_value(hive, LAYERS, name, RRF_RT_REG_SZ) {
            Ok(None) => {}
            Ok(Some(value)) => match layers_run_as_admin(&value) {
                Some(true) => return Elevation::Marked,
                Some(false) => {}
                None => unknown = true,
            },
            Err(()) => unknown = true,
        }
    }
    if unknown {
        Elevation::Unknown
    } else {
        Elevation::NotMarked
    }
}

fn arguments(config: &Path, portable: bool) -> Vec<u16> {
    let prefix = if portable {
        "--tray --portable \""
    } else {
        "--tray \""
    };
    prefix
        .encode_utf16()
        .chain(config.as_os_str().encode_wide())
        .chain(['"' as u16, 0])
        .collect()
}

fn without_nul(value: &[u16]) -> &[u16] {
    &value[..value.iter().position(|&ch| ch == 0).unwrap_or(value.len())]
}

fn registration(startup: &Path, exe: &Path, config: &Path, portable: bool) -> Registration {
    let target = startup.join(SHORTCUT);
    match read_shortcut(&target) {
        Ok(None) => Registration::Missing,
        Ok(Some(_)) => match load_link(&target, config) {
            Ok((link, _)) => match target_matches(&link, exe, config, portable) {
                Ok(true) => Registration::Current,
                Ok(false) => Registration::Outdated,
                Err(_) => Registration::Unknown,
            },
            Err(_) => Registration::Conflict,
        },
        Err(_) => Registration::Unknown,
    }
}

fn read_shortcut(target: &Path) -> Result<Option<Vec<u8>>, String> {
    match fs::symlink_metadata(target) {
        Ok(meta) if meta.is_file() && meta.len() <= 1024 * 1024 => fs::read(target)
            .map(Some)
            .map_err(|error| error.to_string()),
        Ok(_) => Err("The Startup entry is not a regular shortcut.".into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

fn new_link() -> Result<(IShellLinkW, IPersistFile), String> {
    // SAFETY: The calling thread owns its COM apartment.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
            .map_err(|error| error.to_string())?;
        let disk: IPersistFile = link.cast().map_err(|error| error.to_string())?;
        Ok((link, disk))
    }
}

fn load_link(target: &Path, config: &Path) -> Result<(IShellLinkW, IPersistFile), String> {
    let (link, disk) = new_link()?;
    // SAFETY: COM apartment and terminated buffers are valid; no Resolve is called.
    unsafe {
        let path = wide_path(target);
        disk.Load(PCWSTR(path.as_ptr()), STGM_READ)
            .map_err(|error| error.to_string())?;
        let mut description = [0; 128];
        link.GetDescription(&mut description)
            .map_err(|error| error.to_string())?;
        if !without_nul(&description)
            .iter()
            .copied()
            .eq(MARKER.encode_utf16())
        {
            return Err("The existing Startup shortcut belongs to another app.".into());
        }
        let mut old_arguments = vec![0; 32_768];
        link.GetArguments(&mut old_arguments)
            .map_err(|error| error.to_string())?;
        if ![false, true].into_iter().any(|portable| {
            without_nul(&old_arguments) == without_nul(&arguments(config, portable))
        }) {
            return Err("Startup is configured for a different configuration file.".into());
        }
    }
    Ok((link, disk))
}

fn target_matches(
    link: &IShellLinkW,
    exe: &Path,
    config: &Path,
    portable: bool,
) -> Result<bool, String> {
    let mut target = vec![0; 32_768];
    let mut actual = vec![0; 32_768];
    // SAFETY: Mutable buffers are valid; GetPath with RAWPATH does not resolve the target.
    unsafe {
        link.GetPath(&mut target, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32)
            .map_err(|error| error.to_string())?;
        link.GetArguments(&mut actual)
            .map_err(|error| error.to_string())?;
    }
    Ok(same_executable(without_nul(&target), exe)
        && without_nul(&actual) == without_nul(&arguments(config, portable)))
}

// Shell links may store a normalized (long) DOS path while the process
// was invoked with a short name. Only expand the known current executable;
// do not open or resolve a shortcut's potentially stale/network target.
fn same_executable(actual: &[u16], expected: &Path) -> bool {
    fn normalize_prefix(path: &[u16]) -> Vec<u16> {
        let unc: Vec<_> = r"\\?\UNC\".encode_utf16().collect();
        let verbatim: Vec<_> = r"\\?\".encode_utf16().collect();
        if let Some(rest) = path.strip_prefix(&unc[..]) {
            return r"\\".encode_utf16().chain(rest.iter().copied()).collect();
        }
        if let Some(rest) = path.strip_prefix(&verbatim[..]) {
            // Only convert a verbatim DOS drive path, not a device namespace.
            if rest.len() >= 3 && rest[1] == b':' as u16 && rest[2] == b'\\' as u16 {
                return rest.to_vec();
            }
        }
        path.to_vec()
    }
    let actual = normalize_prefix(actual);
    let expected = wide_path(expected);
    let matches = |expected: &[u16]| {
        let expected = normalize_prefix(expected);
        // SAFETY: CompareStringOrdinal reads two live counted UTF-16 buffers.
        !actual.is_empty()
            && unsafe { CompareStringOrdinal(&actual, &expected, true) == CSTR_EQUAL }
    };
    if matches(without_nul(&expected)) {
        return true;
    }
    let mut long = vec![0; 32_768];
    // SAFETY: The expected path is terminated and long is a writable buffer.
    let len = unsafe { GetLongPathNameW(PCWSTR(expected.as_ptr()), Some(&mut long)) } as usize;
    len > 0 && len < long.len() && matches(&long[..len])
}

pub(super) struct Change {
    target: PathBuf,
    before: Option<Vec<u8>>,
    after: Option<Vec<u8>>,
    approval: Approval,
}

impl Change {
    pub(super) fn rollback(self) -> Result<(), String> {
        self.rollback_with_approval(startup_approval())
    }

    fn rollback_with_approval(self, current_approval: Approval) -> Result<(), String> {
        ensure_unchanged(&self.target, &self.after)?;
        if self.before == self.after {
            return Ok(());
        }
        match self.before {
            Some(bytes) => {
                if [self.approval, current_approval]
                    .into_iter()
                    .any(|approval| matches!(approval, Approval::Disabled | Approval::Unknown))
                {
                    return Err("Windows Startup approval is disabled or unknown. The previous shortcut was not recreated automatically.".into());
                }
                let directory = self
                    .target
                    .parent()
                    .ok_or("Startup directory is unavailable")?;
                let mut file = tempfile::NamedTempFile::new_in(directory)
                    .map_err(|error| error.to_string())?;
                file.write_all(&bytes)
                    .and_then(|()| file.as_file().sync_all())
                    .map_err(|error| error.to_string())?;
                if self.after.is_none() {
                    file.persist_noclobber(&self.target)
                        .map_err(|error| error.to_string())?;
                } else {
                    file.persist(&self.target)
                        .map_err(|error| error.to_string())?;
                }
            }
            None => fs::remove_file(&self.target).map_err(|error| error.to_string())?,
        }
        Ok(())
    }
}

fn ensure_unchanged(target: &Path, expected: &Option<Vec<u8>>) -> Result<(), String> {
    if read_shortcut(target)? != *expected {
        return Err(
            "Startup shortcut changed outside this application. Retry after checking the entry."
                .into(),
        );
    }
    Ok(())
}

pub(super) fn set_enabled(config: &Path, portable: bool, enabled: bool) -> Result<Change, String> {
    let exe = std::env::current_exe().map_err(|error| error.to_string())?;
    let config = std::path::absolute(config).map_err(|error| error.to_string())?;
    set_link(
        &startup_dir()?,
        &exe,
        &config,
        portable,
        enabled,
        startup_approval(),
    )
}

fn set_link(
    startup: &Path,
    exe: &Path,
    config: &Path,
    portable: bool,
    enabled: bool,
    approval: Approval,
) -> Result<Change, String> {
    let target = startup.join(SHORTCUT);
    let before = read_shortcut(&target)?;
    if before.is_some() {
        let (link, disk) = load_link(&target, config)?;
        if enabled && target_matches(&link, exe, config, portable)? {
            return Ok(Change {
                target,
                after: before.clone(),
                before,
                approval,
            });
        }
        drop(disk);
        drop(link);
    }
    if !enabled {
        ensure_unchanged(&target, &before)?;
        if before.is_some() {
            fs::remove_file(&target).map_err(|error| error.to_string())?;
        }
        return Ok(Change {
            target,
            before,
            after: None,
            approval,
        });
    }

    // Explorer may otherwise treat a recreated or replaced entry as newly
    // approved. Never repair/create if Windows reports OFF or its state is
    // unreadable. Disabling an owned registration remains possible.
    match approval {
        Approval::Disabled => return Err("Startup is disabled by Windows. Enable it in Windows Startup Apps before repairing the shortcut.".into()),
        Approval::Unknown => return Err("Windows Startup approval could not be checked. Check Startup Apps before repairing the shortcut.".into()),
        _ => {}
    }
    let (link, disk) = new_link()?;
    let stage = tempfile::tempdir_in(startup).map_err(|error| error.to_string())?;
    let staged = stage.path().join(SHORTCUT);
    // SAFETY: COM apartment and terminated buffers remain valid for synchronous calls.
    unsafe {
        let executable = wide_path(exe);
        let marker = super::wide(MARKER);
        let arguments = arguments(config, portable);
        link.SetPath(PCWSTR(executable.as_ptr()))
            .map_err(|error| error.to_string())?;
        link.SetArguments(PCWSTR(arguments.as_ptr()))
            .map_err(|error| error.to_string())?;
        link.SetDescription(PCWSTR(marker.as_ptr()))
            .map_err(|error| error.to_string())?;
        link.SetShowCmd(SW_SHOWMINNOACTIVE)
            .map_err(|error| error.to_string())?;
        let path = wide_path(&staged);
        disk.Save(PCWSTR(path.as_ptr()), false)
            .map_err(|error| error.to_string())?;
    }
    drop(disk);
    drop(link);
    let after = read_shortcut(&staged)?.ok_or("Could not stage Startup shortcut")?;
    // Preserve any external Windows StartupApproved setting. Sync only touches our
    // own shortcut, never enables an entry disabled by Task Manager.
    ensure_unchanged(&target, &before)?;
    if before.is_none() {
        // Persist without clobbering an externally created entry; unlike a hard
        // link this works on a Startup folder whose filesystem lacks hard links.
        let mut file =
            tempfile::NamedTempFile::new_in(startup).map_err(|error| error.to_string())?;
        file.write_all(&after)
            .and_then(|()| file.as_file().sync_all())
            .map_err(|error| error.to_string())?;
        file.persist_noclobber(&target)
            .map_err(|error| error.to_string())?;
    } else {
        fs::rename(&staged, &target).map_err(|error| error.to_string())?;
    }
    Ok(Change {
        target,
        before,
        after: Some(after),
        approval,
    })
}

fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::WinRT::{RO_INIT_SINGLETHREADED, RoInitialize};

    fn set_test_link(
        startup: &Path,
        exe: &Path,
        config: &Path,
        portable: bool,
        enabled: bool,
    ) -> Result<Change, String> {
        set_link(
            startup,
            exe,
            config,
            portable,
            enabled,
            Approval::NotRecorded,
        )
    }

    #[test]
    fn opt_in_shortcut_round_trip_in_a_temporary_folder() {
        // SAFETY: Apartment lifetime is scoped to this test thread.
        unsafe { RoInitialize(RO_INIT_SINGLETHREADED).unwrap() };
        let _apartment = super::super::Apartment;
        let temp = tempfile::tempdir().unwrap();
        let exe = std::env::current_exe().unwrap();
        let target = temp.path().join(SHORTCUT);
        let config = temp.path().join("настройки with spaces.toml");
        let other = temp.path().join("different.toml");
        // The actual main argument order is --tray, then --portable, then
        // the explicit configuration filename (which can contain spaces).
        assert_eq!(
            String::from_utf16_lossy(without_nul(&arguments(&config, true))),
            format!("--tray --portable \"{}\"", config.display())
        );
        assert_eq!(
            registration(temp.path(), &exe, &config, false),
            Registration::Missing
        );
        set_test_link(temp.path(), &exe, &config, false, false).unwrap();
        assert!(!target.exists());
        set_test_link(temp.path(), &exe, &config, false, true)
            .unwrap()
            .rollback_with_approval(Approval::NotRecorded)
            .unwrap();
        assert!(!target.exists());
        set_test_link(temp.path(), &exe, &config, false, true).unwrap();
        assert!(target.is_file());
        assert_eq!(
            registration(temp.path(), &exe, &config, false),
            Registration::Current
        );
        // A failed settings save after disabling a blocked registration must
        // not recreate it if doing so could re-enable Windows startup.
        let disabled =
            set_link(temp.path(), &exe, &config, false, false, Approval::Disabled).unwrap();
        assert!(disabled.rollback_with_approval(Approval::Disabled).is_err());
        assert!(!target.exists());
        set_test_link(temp.path(), &exe, &config, false, true).unwrap();
        let before = fs::read(&target).unwrap();

        // A disabled or unreadable Windows approval cannot be bypassed by
        // replacing a legacy shortcut, even on explicit synchronization.
        for approval in [Approval::Disabled, Approval::Unknown] {
            assert!(set_link(temp.path(), &exe, &config, true, true, approval).is_err());
            assert_eq!(fs::read(&target).unwrap(), before);
        }

        assert_eq!(
            registration(temp.path(), &exe, &config, true),
            Registration::Outdated
        );
        set_test_link(temp.path(), &exe, &config, true, true)
            .unwrap()
            .rollback_with_approval(Approval::NotRecorded)
            .unwrap();
        assert_eq!(fs::read(&target).unwrap(), before);
        set_test_link(temp.path(), &exe, &config, true, true).unwrap();
        assert_eq!(
            registration(temp.path(), &exe, &config, true),
            Registration::Current
        );
        let moved = tempfile::tempdir().unwrap();
        let relocated = moved.path().join("relocated.exe");
        // Reading a shortcut never resolves its previous target. A different running
        // EXE with the same configuration is a repairable registration.
        fs::copy(&exe, &relocated).unwrap();
        assert_eq!(
            registration(temp.path(), &relocated, &config, true),
            Registration::Outdated
        );
        set_test_link(temp.path(), &relocated, &config, true, true).unwrap();
        // Print only synthetic paths/arguments on an unexpected runner result.
        let (moved_link, moved_disk) = load_link(&target, &config).unwrap();
        let mut actual = vec![0; 32_768];
        let mut args = vec![0; 32_768];
        unsafe {
            moved_link
                .GetPath(&mut actual, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32)
                .unwrap();
            moved_link.GetArguments(&mut args).unwrap();
        }
        assert!(
            same_executable(without_nul(&actual), &relocated),
            "target {:?} expected {:?}",
            OsString::from_wide(without_nul(&actual)),
            relocated
        );
        assert_eq!(without_nul(&args), without_nul(&arguments(&config, true)));
        drop(moved_disk);
        drop(moved_link);

        assert_eq!(
            registration(temp.path(), &relocated, &config, true),
            Registration::Current
        );
        assert!(set_test_link(temp.path(), &exe, &other, false, false).is_err());
        assert!(set_test_link(temp.path(), &exe, &other, false, true).is_err());
        set_test_link(temp.path(), &exe, &config, true, false)
            .unwrap()
            .rollback_with_approval(Approval::NotRecorded)
            .unwrap();
        assert_eq!(
            registration(temp.path(), &relocated, &config, true),
            Registration::Current
        );
        set_test_link(temp.path(), &exe, &config, true, false).unwrap();
        assert!(!target.exists());
        let pending = set_test_link(temp.path(), &exe, &config, true, true).unwrap();
        fs::write(&target, "unrelated").unwrap();
        assert!(
            pending
                .rollback_with_approval(Approval::NotRecorded)
                .is_err()
        );
        assert!(set_test_link(temp.path(), &exe, &config, false, false).is_err());
        assert!(set_test_link(temp.path(), &exe, &config, false, true).is_err());
        assert_eq!(fs::read_to_string(target).unwrap(), "unrelated");
    }

    #[test]
    fn approval_and_elevation_are_best_effort() {
        assert_eq!(approval(Ok(None)), Approval::NotRecorded);
        assert_eq!(approval(Err(&())), Approval::Unknown);
        assert_eq!(approval(Ok(Some(&[3]))), Approval::Unknown);
        for (value, expected) in [
            (2, Approval::Allowed),
            (6, Approval::Allowed),
            (3, Approval::Disabled),
            (7, Approval::Disabled),
            (8, Approval::Unknown),
        ] {
            let mut bytes = [0; 12];
            bytes[0] = value;
            assert_eq!(approval(Ok(Some(&bytes))), expected);
        }
        let encode = |text: &str| {
            text.encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            layers_run_as_admin(&encode("~ HIGHDPIAWARE runasadmin\0")),
            Some(true)
        );
        assert_eq!(
            layers_run_as_admin(&encode("~ RUNASINVOKER\0")),
            Some(false)
        );
        assert_eq!(layers_run_as_admin(&[0]), None);
    }
}
