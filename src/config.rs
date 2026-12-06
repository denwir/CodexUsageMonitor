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
    pub history: HistoryConfig,
    pub analytics: AnalyticsConfig,
    pub smart_monitor: SmartMonitorConfig,
    pub notifications: NotificationConfig,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct AnalyticsConfig {
    pub forecast_enabled: bool,
    pub pace_enabled: bool,
    pub mini_charts_enabled: bool,
}

impl Default for AnalyticsConfig {
    fn default() -> Self {
        Self {
            forecast_enabled: true,
            pace_enabled: true,
            mini_charts_enabled: true,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum PopupMode {
    Compact,
    #[default]
    Expanded,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct SmartMonitorConfig {
    pub popup_mode: PopupMode,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct NotificationConfig {
    pub smart: SmartNotifications,
    pub quiet_hours: QuietHours,
    pub dnd: DoNotDisturb,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct SmartNotifications {
    pub forecast_risk: bool,
    pub limit_exhausted: bool,
    pub limit_reset: bool,
    pub high_usage_pace: bool,
    pub usage_spike: bool,
    pub connection_lost: bool,
    pub connection_restored: bool,
}

impl Default for SmartNotifications {
    fn default() -> Self {
        Self {
            forecast_risk: true,
            limit_exhausted: true,
            limit_reset: true,
            high_usage_pace: false,
            usage_spike: false,
            connection_lost: false,
            connection_restored: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "mode", content = "expires", rename_all = "snake_case")]
pub enum DoNotDisturb {
    #[default]
    Off,
    OneHour(u64),
    FourHours(u64),
    UntilTomorrow(u32),
    Manual,
}

impl DoNotDisturb {
    pub fn effective(self, utc_seconds: u64, date: u32) -> Self {
        match self {
            Self::OneHour(until) | Self::FourHours(until) if utc_seconds >= until => Self::Off,
            Self::UntilTomorrow(today) if date > today => Self::Off,
            other => other,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct QuietHours {
    pub enabled: bool,
    pub start: String,
    pub end: String,
}

impl Default for QuietHours {
    fn default() -> Self {
        Self {
            enabled: false,
            start: "23:00".into(),
            end: "08:00".into(),
        }
    }
}

impl QuietHours {
    pub fn contains(&self, minute: u16) -> bool {
        let Some((start, end)) = parse_hhmm(&self.start).zip(parse_hhmm(&self.end)) else {
            return false;
        };
        if self.enabled && start > end {
            minute >= start || minute < end
        } else {
            self.enabled && (start..end).contains(&minute)
        }
    }
}

fn parse_hhmm(text: &str) -> Option<u16> {
    let (hour, minute) = text.split_once(':')?;
    if hour.len() != 2
        || minute.len() != 2
        || !hour
            .bytes()
            .chain(minute.bytes())
            .all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let hour = hour.parse::<u16>().ok()?;
    let minute = minute.parse::<u16>().ok()?;
    (hour < 24 && minute < 60).then_some(hour * 60 + minute)
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct HistoryConfig {
    pub enabled: bool,
    pub retention_days: u8,
    pub checkpoint_seconds: u16,
}

impl Default for HistoryConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            retention_days: 30,
            checkpoint_seconds: 300,
        }
    }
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
    InvalidHistorySettings,
    InvalidQuietHours,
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
        if !matches!(self.history.retention_days, 7 | 30 | 90)
            || !(1..=300).contains(&self.history.checkpoint_seconds)
        {
            return Err(ConfigIssue::InvalidHistorySettings);
        }
        let quiet_hours = &self.notifications.quiet_hours;
        if parse_hhmm(&quiet_hours.start)
            .zip(parse_hhmm(&quiet_hours.end))
            .is_none()
        {
            return Err(ConfigIssue::InvalidQuietHours);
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
    fn quiet_hours_cross_midnight_and_snooze_survives_round_trip() {
        let mut config = Config::default();
        config.notifications.quiet_hours.enabled = true;
        config.notifications.dnd = DoNotDisturb::UntilTomorrow(20261206);
        let restored = Config::parse(&toml::to_string(&config).unwrap()).unwrap();
        let quiet = restored.notifications.quiet_hours;
        assert!(quiet.contains(23 * 60));
        assert!(quiet.contains(7 * 60 + 59));
        assert!(!quiet.contains(8 * 60));
        assert!(!quiet.contains(22 * 60 + 59));
        assert_eq!(
            restored.notifications.dnd.effective(123, 20261206),
            DoNotDisturb::UntilTomorrow(20261206)
        );
        assert_eq!(
            restored.notifications.dnd.effective(124, 20261207),
            DoNotDisturb::Off
        );
        assert_eq!(
            DoNotDisturb::OneHour(500).effective(500, 20261206),
            DoNotDisturb::Off
        );
        assert_eq!(
            Config::parse("[notifications.quiet_hours]\nstart = \"24:00\""),
            Err(ConfigIssue::InvalidQuietHours)
        );
    }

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
