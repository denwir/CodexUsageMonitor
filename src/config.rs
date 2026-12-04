use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::domain::usage::Thresholds;

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub ui: UiConfig,
    pub provider: ProviderConfig,
    pub limits: LimitsConfig,
    pub general: GeneralConfig,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct UiConfig {
    pub theme: Theme,
    pub mode: Mode,
    pub locale: Locale,
    pub position: Option<WidgetPosition>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Auto,
    Tray,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum WidgetPosition {
    Left,
    Right,
    Before,
    Beside,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub enum Locale {
    #[default]
    #[serde(rename = "ru-RU")]
    Russian,
    #[serde(rename = "en-US")]
    English,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct ProviderConfig {
    pub refresh_seconds: u64,
    pub stale_seconds: u64,
    pub cache_expiry_seconds: u64,
    pub request_timeout_seconds: u64,
    pub executable: Option<PathBuf>,
}

impl Default for ProviderConfig {
    fn default() -> Self {
        Self {
            refresh_seconds: 120,
            stale_seconds: 300,
            cache_expiry_seconds: 86_400,
            request_timeout_seconds: 15,
            executable: None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct LimitsConfig {
    pub warning_percent: u8,
    pub critical_percent: u8,
}

impl Default for LimitsConfig {
    fn default() -> Self {
        Self {
            warning_percent: 40,
            critical_percent: 15,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct GeneralConfig {
    pub autostart: bool,
    pub notifications: bool,
    pub portable: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ConfigIssue {
    Unreadable,
    InvalidToml,
    InvalidThresholds,
    InvalidProviderSettings,
}

#[cfg(any(windows, test))]
pub(crate) struct StagedConfig {
    file: NamedTempFile,
    original: Option<String>,
}

#[cfg(any(windows, test))]
impl StagedConfig {
    pub(crate) fn commit(self, path: &Path) -> io::Result<()> {
        let Some(original) = self.original else {
            return self
                .file
                .persist_noclobber(path)
                .map(|_| ())
                .map_err(Into::into);
        };
        if Config::writable_text(path)?.as_deref() != Some(&original) {
            return Err(Config::changed_on_disk());
        }
        // shortcut: the last check and replacement are separate operations, use a
        // cooperative file lock if the app gains another configuration writer.
        self.file.persist(path).map(|_| ()).map_err(Into::into)
    }
}

impl Config {
    pub fn parse(text: &str) -> Result<Self, ConfigIssue> {
        let config: Self = toml::from_str(text).map_err(|_| ConfigIssue::InvalidToml)?;
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), ConfigIssue> {
        if Thresholds::new(self.limits.warning_percent, self.limits.critical_percent).is_none() {
            return Err(ConfigIssue::InvalidThresholds);
        }
        let provider = &self.provider;
        if provider.refresh_seconds == 0
            || provider.stale_seconds == 0
            || provider.cache_expiry_seconds <= provider.stale_seconds
            || provider.request_timeout_seconds == 0
            || provider
                .executable
                .as_ref()
                .is_some_and(|path| path.as_os_str().is_empty())
        {
            return Err(ConfigIssue::InvalidProviderSettings);
        }
        Ok(())
    }

    pub fn load(path: &Path) -> (Self, Option<ConfigIssue>) {
        let result = match fs::read_to_string(path) {
            Ok(text) => Self::parse(&text),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(_) => Err(ConfigIssue::Unreadable),
        };
        match result {
            Ok(config) => (config, None),
            Err(issue) => (Self::default(), Some(issue)),
        }
    }

    #[cfg(any(windows, test))]
    pub(crate) fn stage(&self, path: &Path, previous: &Self) -> io::Result<StagedConfig> {
        use std::io::Write;
        self.validate()
            .map_err(|issue| io::Error::new(io::ErrorKind::InvalidInput, format!("{issue:?}")))?;
        let original = Self::writable_text(path)?;
        if let Some(text) = &original {
            let current = Self::parse(text).map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "existing configuration is invalid",
                )
            })?;
            if &current != previous {
                return Err(Self::changed_on_disk());
            }
        }
        let directory = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::create_dir_all(directory)?;
        let encoded = toml::to_string_pretty(self)
            .map_err(|_| io::Error::other("could not serialize configuration"))?;
        let mut file = NamedTempFile::new_in(directory)?;
        file.write_all(encoded.as_bytes())?;
        file.as_file().sync_all()?;
        Ok(StagedConfig { file, original })
    }

    #[cfg(any(windows, test))]
    fn writable_text(path: &Path) -> io::Result<Option<String>> {
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_file() && !metadata.permissions().readonly() => {
                fs::read_to_string(path).map(Some)
            }
            Ok(_) => Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "configuration must be a writable regular file",
            )),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    #[cfg(any(windows, test))]
    fn changed_on_disk() -> io::Error {
        io::Error::other("configuration changed on disk; restart the app before editing")
    }
}

pub fn writable_portable_path(executable: &Path) -> Option<PathBuf> {
    let path = executable.with_file_name("config.toml");
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_file() && !metadata.permissions().readonly() => {
            fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
                .ok()?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            NamedTempFile::new_in(path.parent()?).ok()?;
        }
        _ => return None,
    }
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stages_atomic_replacement_and_protects_nonmatching_files() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("nested").join("config.toml");
        let previous = Config::default();
        let mut next = previous.clone();
        next.ui.theme = Theme::Dark;
        next.general.notifications = true;
        let staged = next.stage(&target, &previous).unwrap();
        assert!(!target.exists());
        staged.commit(&target).unwrap();
        assert_eq!(Config::load(&target), (next.clone(), None));
        assert!(previous.stage(&target, &previous).is_err());
        assert_eq!(Config::load(&target), (next.clone(), None));
        previous
            .stage(&target, &next)
            .unwrap()
            .commit(&target)
            .unwrap();
        assert_eq!(Config::load(&target), (previous.clone(), None));
        fs::write(&target, "[").unwrap();
        assert!(next.stage(&target, &previous).is_err());
        assert_eq!(fs::read_to_string(&target).unwrap(), "[");
    }

    #[test]
    fn detects_disk_changes_after_staging() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("config.toml");
        let previous = Config::default();
        let mut next = previous.clone();
        next.ui.theme = Theme::Dark;
        let staged = next.stage(&target, &previous).unwrap();
        let original = "[ui]\ntheme = 'system'\n";
        fs::write(&target, original).unwrap();
        assert!(staged.commit(&target).is_err());
        assert_eq!(fs::read_to_string(&target).unwrap(), original);

        let staged = next.stage(&target, &previous).unwrap();
        let edited = format!("{original}# edited while saving\n");
        fs::write(&target, &edited).unwrap();
        assert!(staged.commit(&target).is_err());
        assert_eq!(fs::read_to_string(&target).unwrap(), edited);

        let staged = next.stage(&target, &previous).unwrap();
        fs::remove_file(&target).unwrap();
        assert!(staged.commit(&target).is_err());
        assert!(!target.exists());
    }

    #[test]
    fn portable_path_must_be_writable() {
        let temp = tempfile::tempdir().unwrap();
        let exe = temp.path().join("monitor.exe");
        let config = temp.path().join("config.toml");
        assert_eq!(writable_portable_path(&exe), Some(config.clone()));
        assert!(!config.exists());
        fs::create_dir(&config).unwrap();
        assert_eq!(writable_portable_path(&exe), None);
    }

    #[test]
    fn example_and_partial_config_use_safe_defaults() {
        let example = Config::parse(include_str!("../config.example.toml")).unwrap();
        assert_eq!(example.provider.refresh_seconds, 120);
        assert_eq!(example.provider.stale_seconds, 300);
        assert!(!example.general.autostart);
        assert!(!example.general.notifications);
        let partial = Config::parse("[ui]\nmode = 'tray'").unwrap();
        assert!(matches!(partial.ui.mode, Mode::Tray));
        assert!(matches!(partial.ui.locale, Locale::Russian));
        assert_eq!(partial.limits.warning_percent, 40);
    }

    #[test]
    fn rejects_invalid_values_without_reporting_file_contents() {
        for (text, issue) in [
            ("[ui]\nmode = 'other'", ConfigIssue::InvalidToml),
            (
                "[provider]\ncredential = 'synthetic'",
                ConfigIssue::InvalidToml,
            ),
            (
                "[limits]\ncritical_percent = 40",
                ConfigIssue::InvalidThresholds,
            ),
            (
                "[limits]\nwarning_percent = 101",
                ConfigIssue::InvalidThresholds,
            ),
            (
                "[provider]\nrefresh_seconds = 0",
                ConfigIssue::InvalidProviderSettings,
            ),
            (
                "[provider]\ncache_expiry_seconds = 300",
                ConfigIssue::InvalidProviderSettings,
            ),
            (
                "[provider]\nexecutable = ''",
                ConfigIssue::InvalidProviderSettings,
            ),
        ] {
            assert_eq!(Config::parse(text).unwrap_err(), issue);
        }
    }
}
