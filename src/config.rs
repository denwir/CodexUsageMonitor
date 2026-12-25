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
    pub notifications: NotificationConfig,
    #[serde(skip_serializing_if = "SubscriptionConfig::disabled")]
    pub subscription: SubscriptionConfig,
}

/// No billing data or account identity is stored in the application configuration.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct SubscriptionConfig {
    pub enabled: bool,
}
impl SubscriptionConfig {
    fn disabled(&self) -> bool {
        !self.enabled
    }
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
enum LegacyPopupMode {
    Compact,
    #[default]
    Expanded,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
struct LegacySmartMonitor {
    popup_mode: LegacyPopupMode,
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
    #[serde(skip_serializing_if = "AppearanceConfig::is_default")]
    pub appearance: AppearanceConfig,
    #[serde(skip_serializing_if = "WidgetConfig::is_default")]
    pub widget: WidgetConfig,
    #[serde(skip_serializing_if = "DashboardConfig::is_default")]
    pub dashboard: DashboardConfig,
    #[serde(skip_serializing_if = "MonitorConfig::is_default")]
    pub monitors: MonitorConfig,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct MonitorConfig {
    pub mode: MonitorMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected: Option<String>,
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub overrides: std::collections::BTreeMap<String, MonitorOverride>,
}

impl MonitorConfig {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub(crate) fn widget_for(
        &self,
        id: Option<&str>,
        primary: bool,
        ui: &UiConfig,
    ) -> Option<(WidgetConfig, Option<WidgetPosition>)> {
        match self.mode {
            MonitorMode::Primary if !primary => return None,
            MonitorMode::Selected if id.is_none() || id != self.selected.as_deref() => return None,
            MonitorMode::Custom if id.is_none() => return None,
            _ => {}
        }
        let overrides = id
            .and_then(|id| self.overrides.get(id))
            .filter(|_| self.mode == MonitorMode::Custom);
        if overrides.is_some_and(|rule| !rule.enabled) {
            return None;
        }
        let mut widget = ui.widget;
        let mut position = ui.position;
        if let Some(rule) = overrides {
            widget.style = rule.style.unwrap_or(widget.style);
            widget.size = rule.size.unwrap_or(widget.size);
            widget.adaptive_size = rule.adaptive_size.unwrap_or(widget.adaptive_size);
            widget.allow_style_fallback = rule
                .allow_style_fallback
                .unwrap_or(widget.allow_style_fallback);
            position = match rule.position {
                None => position,
                Some(MonitorPosition::Auto) => None,
                Some(MonitorPosition::Left) => Some(WidgetPosition::Left),
                Some(MonitorPosition::Right) => Some(WidgetPosition::Right),
                Some(MonitorPosition::Before) => Some(WidgetPosition::Before),
                Some(MonitorPosition::Beside) => Some(WidgetPosition::Beside),
            };
        }
        Some((widget, position))
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MonitorMode {
    #[default]
    Primary,
    Selected,
    All,
    Custom,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MonitorPosition {
    Auto,
    Left,
    Right,
    Before,
    Beside,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct MonitorOverride {
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub style: Option<WidgetStyle>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<WidgetSize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<MonitorPosition>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub adaptive_size: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_style_fallback: Option<bool>,
}

impl Default for MonitorOverride {
    fn default() -> Self {
        Self {
            enabled: true,
            style: None,
            size: None,
            position: None,
            adaptive_size: None,
            allow_style_fallback: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum DashboardMode {
    Compact,
    #[default]
    #[serde(alias = "detailed")]
    Standard,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct DashboardConfig {
    pub mode: DashboardMode,
    pub adaptive_layout: bool,
    pub show_forecast: bool,
    pub show_pace: bool,
    pub show_trends: bool,
    pub show_weekly_budget: bool,
}

impl DashboardConfig {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

impl Default for DashboardConfig {
    fn default() -> Self {
        Self {
            mode: DashboardMode::Standard,
            adaptive_layout: true,
            show_forecast: true,
            show_pace: true,
            show_trends: true,
            show_weekly_budget: true,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct WidgetConfig {
    pub style: WidgetStyle,
    pub size: WidgetSize,
    pub adaptive_size: bool,
    pub allow_style_fallback: bool,
}

impl WidgetConfig {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

impl Default for WidgetConfig {
    fn default() -> Self {
        Self {
            style: WidgetStyle::DualBar,
            size: WidgetSize::Medium,
            adaptive_size: true,
            allow_style_fallback: true,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum WidgetStyle {
    DualBar,
    DualRing,
    Minimal,
    Extended,
    TrendBar,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WidgetSize {
    Small,
    Medium,
    Large,
    Auto,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct AppearanceConfig {
    pub color_scheme: ColorScheme,
    pub color_mode: ColorMode,
}

impl AppearanceConfig {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ColorScheme {
    #[default]
    Classic,
    Fluent,
    Emerald,
    Aurora,
    Violet,
    Graphite,
}

#[cfg(windows)]
impl ColorScheme {
    pub(crate) const ALL: [Self; 6] = [
        Self::Classic,
        Self::Fluent,
        Self::Emerald,
        Self::Aurora,
        Self::Violet,
        Self::Graphite,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Classic => "Classic",
            Self::Fluent => "Fluent",
            Self::Emerald => "Emerald",
            Self::Aurora => "Aurora",
            Self::Violet => "Violet",
            Self::Graphite => "Graphite",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ColorMode {
    #[default]
    Semantic,
    Accent,
    Monochrome,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

#[cfg(any(windows, test))]
pub(crate) struct ConfigRecovery {
    path: PathBuf,
    original: Vec<u8>,
}

#[cfg(any(windows, test))]
impl ConfigRecovery {
    pub(crate) fn prepare(path: &Path) -> io::Result<Self> {
        let original = Config::writable_bytes(path)?.ok_or_else(Config::changed_on_disk)?;
        if std::str::from_utf8(&original).is_ok_and(|text| Config::parse(text).is_ok()) {
            return Err(Config::changed_on_disk());
        }
        Ok(Self {
            path: path.to_owned(),
            original,
        })
    }

    pub(crate) fn backup_and_reset(self) -> io::Result<PathBuf> {
        use std::io::Write;

        self.check_original()?;
        let replacement = Config::default().stage_file(&self.path)?;
        let directory = Config::directory(&self.path);
        let mut backup = tempfile::Builder::new()
            .prefix("config-invalid-")
            .suffix(".toml.bak")
            .tempfile_in(directory)?;
        backup.write_all(&self.original)?;
        backup.as_file().sync_all()?;
        self.check_original()?;
        let (file, backup_path) = backup.keep()?;
        drop(file);

        // Retain the backup if the final replacement fails or an editor changed the file.
        if let Err(error) = self.check_original().and_then(|()| {
            replacement
                .persist(&self.path)
                .map(|_| ())
                .map_err(Into::into)
        }) {
            return Err(io::Error::other(format!(
                "{error}\n{}",
                backup_path.display()
            )));
        }
        Ok(backup_path)
    }

    fn check_original(&self) -> io::Result<()> {
        if Config::writable_bytes(&self.path)?.as_deref() != Some(self.original.as_slice()) {
            return Err(Config::changed_on_disk());
        }
        Ok(())
    }
}

impl Config {
    pub fn parse(text: &str) -> Result<Self, ConfigIssue> {
        let invalid = ConfigIssue::InvalidToml;
        let mut table: toml::Table = toml::from_str(text).map_err(|_| invalid)?;
        if let Some(legacy) = table.remove("smart_monitor") {
            let legacy: LegacySmartMonitor = legacy.try_into().map_err(|_| invalid)?;
            if legacy.popup_mode == LegacyPopupMode::Compact {
                let ui = table
                    .entry("ui")
                    .or_insert_with(|| toml::Value::Table(toml::Table::new()))
                    .as_table_mut()
                    .ok_or(invalid)?;
                let dashboard = ui
                    .entry("dashboard")
                    .or_insert_with(|| toml::Value::Table(toml::Table::new()))
                    .as_table_mut()
                    .ok_or(invalid)?;
                dashboard
                    .entry("mode")
                    .or_insert_with(|| toml::Value::String("compact".into()));
            }
        }
        let config: Self = toml::Value::Table(table).try_into().map_err(|_| invalid)?;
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
            Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                Err(ConfigIssue::InvalidToml)
            }
            Err(_) => Err(ConfigIssue::Unreadable),
        };
        match result {
            Ok(config) => (config, None),
            Err(issue) => {
                // Invalid preferences are not consent to start recording again.
                let mut temporary = Self::default();
                temporary.history.enabled = false;
                (temporary, Some(issue))
            }
        }
    }

    #[cfg(any(windows, test))]
    pub(crate) fn stage(&self, path: &Path, previous: &Self) -> io::Result<StagedConfig> {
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
        let file = self.stage_file(path)?;
        Ok(StagedConfig { file, original })
    }

    #[cfg(any(windows, test))]
    fn directory(path: &Path) -> &Path {
        path.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
    }

    #[cfg(any(windows, test))]
    fn stage_file(&self, path: &Path) -> io::Result<NamedTempFile> {
        use std::io::Write;
        let directory = Self::directory(path);
        fs::create_dir_all(directory)?;
        let encoded = toml::to_string_pretty(self)
            .map_err(|_| io::Error::other("could not serialize configuration"))?;
        let mut file = NamedTempFile::new_in(directory)?;
        file.write_all(encoded.as_bytes())?;
        file.as_file().sync_all()?;
        Ok(file)
    }

    #[cfg(any(windows, test))]
    fn writable_text(path: &Path) -> io::Result<Option<String>> {
        Self::writable_bytes(path)?
            .map(|bytes| {
                String::from_utf8(bytes)
                    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
            })
            .transpose()
    }

    #[cfg(any(windows, test))]
    fn writable_bytes(path: &Path) -> io::Result<Option<Vec<u8>>> {
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_file() && !metadata.permissions().readonly() => {
                fs::read(path).map(Some)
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

#[cfg(test)]
mod recovery_tests {
    use super::*;

    #[test]
    fn recovers_invalid_toml_and_utf8_with_byte_for_byte_backups() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        let mut backups = Vec::new();
        for invalid in [
            &b"[ui\nmode = 'tray'\r\n"[..],
            &b"\xff\xfe"[..],
            &b"[history]\nretention_days = 5\n"[..],
        ] {
            fs::write(&path, invalid).unwrap();
            let (temporary, issue) = Config::load(&path);
            assert!(issue.is_some());
            assert!(!temporary.history.enabled);
            assert!(!temporary.general.notifications);
            let recovery = ConfigRecovery::prepare(&path).unwrap();
            assert_eq!(fs::read(&path).unwrap(), invalid);
            assert!(Config::default().stage(&path, &Config::default()).is_err());
            let backup = recovery.backup_and_reset().unwrap();
            assert_ne!(backup, path);
            assert_eq!(backup.parent(), path.parent());
            assert_eq!(fs::read(&backup).unwrap(), invalid);
            assert_eq!(Config::load(&path), (Config::default(), None));
            let changed = Config::parse("[general]\nnotifications = true").unwrap();
            changed
                .stage(&path, &Config::default())
                .unwrap()
                .commit(&path)
                .unwrap();
            assert_eq!(Config::load(&path), (changed, None));
            backups.push((backup, invalid));
        }
        for (backup, invalid) in backups {
            assert_eq!(fs::read(backup).unwrap(), invalid);
        }
    }

    #[test]
    fn only_a_genuinely_missing_file_gets_first_run_defaults() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        assert_eq!(Config::load(&path), (Config::default(), None));
        fs::create_dir(&path).unwrap();
        let (temporary, issue) = Config::load(&path);
        assert_eq!(issue, Some(ConfigIssue::Unreadable));
        assert!(!temporary.history.enabled);
        assert!(!temporary.general.notifications);
    }

    #[test]
    fn refuses_valid_missing_or_changed_config_without_creating_a_backup() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        assert!(ConfigRecovery::prepare(&path).is_err());
        fs::write(&path, "[ui").unwrap();
        let recovery = ConfigRecovery::prepare(&path).unwrap();
        let edited = "[general]\nnotifications = true";
        fs::write(&path, edited).unwrap();
        assert!(recovery.backup_and_reset().is_err());
        assert!(ConfigRecovery::prepare(&path).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), edited);
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[test]
    fn refuses_read_only_config() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        fs::write(&path, "[ui").unwrap();
        let original_permissions = fs::metadata(&path).unwrap().permissions();
        let mut permissions = original_permissions.clone();
        permissions.set_readonly(true);
        fs::set_permissions(&path, permissions).unwrap();
        let rejected = ConfigRecovery::prepare(&path).is_err();
        fs::set_permissions(&path, original_permissions).unwrap();
        assert!(rejected);
        assert_eq!(fs::read_to_string(&path).unwrap(), "[ui");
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
    fn dashboard_migrates_legacy_mode_and_prioritizes_an_explicit_mode() {
        let migrated = Config::parse("[smart_monitor]\npopup_mode = \"compact\"").unwrap();
        assert_eq!(migrated.ui.dashboard.mode, DashboardMode::Compact);
        let encoding = toml::to_string(&migrated).unwrap();
        assert!(!encoding.contains("smart_monitor"));
        assert_eq!(Config::parse(&encoding).unwrap(), migrated);
        let expanded = Config::parse("[smart_monitor]\npopup_mode = \"expanded\"").unwrap();
        assert_eq!(expanded.ui.dashboard.mode, DashboardMode::Standard);
        let both = Config::parse(
            "[smart_monitor]\npopup_mode = \"compact\"\n[ui.dashboard]\nmode = \"detailed\"\nshow_trends = false",
        ).unwrap();
        assert_eq!(both.ui.dashboard.mode, DashboardMode::Standard);
        assert!(!both.ui.dashboard.show_trends);
        assert_eq!(
            Config::parse("[smart_monitor]\npopup_mode = \"expanded\"\nother = true"),
            Err(ConfigIssue::InvalidToml)
        );
    }

    #[test]
    fn widget_preferences_round_trip_without_changing_legacy_placement() {
        let old = Config::parse("[ui]\nmode = \"tray\"\nposition = \"right\"").unwrap();
        assert_eq!(old.ui.widget, WidgetConfig::default());
        let input = r#"
[ui]
mode = "tray"
position = "right"

[ui.widget]
style = "trend_bar"
size = "auto"
adaptive_size = false
allow_style_fallback = false
"#;
        let config = Config::parse(input).unwrap();
        assert_eq!(config.ui.mode, old.ui.mode);
        assert_eq!(config.ui.position, old.ui.position);
        assert_eq!(config.ui.widget.style, WidgetStyle::TrendBar);
        assert_eq!(config.ui.widget.size, WidgetSize::Auto);
        assert_eq!(
            Config::parse(&toml::to_string(&config).unwrap()).unwrap(),
            config
        );
    }

    #[test]
    fn monitor_preferences_choose_exact_identity_and_inherit_by_field() {
        let legacy = Config::parse("[ui]\nposition = \"right\"").unwrap();
        assert_eq!(legacy.ui.monitors.mode, MonitorMode::Primary);
        assert!(
            legacy
                .ui
                .monitors
                .widget_for(None, true, &legacy.ui)
                .is_some()
        );
        assert!(
            legacy
                .ui
                .monitors
                .widget_for(Some("desk"), false, &legacy.ui)
                .is_none()
        );
        let mut config = Config::parse(
            r#"
[ui]
position = "right"
[ui.widget]
style = "dual_ring"
allow_style_fallback = false
[ui.monitors]
mode = "custom"
selected = "desk"
[ui.monitors.overrides.desk]
size = "large"
position = "auto"
adaptive_size = false
[ui.monitors.overrides.laptop]
enabled = false
"#,
        )
        .unwrap();
        let ui = &config.ui;
        let (preferred, position) = ui.monitors.widget_for(Some("desk"), false, ui).unwrap();
        assert_eq!(preferred.style, WidgetStyle::DualRing);
        assert_eq!(preferred.size, WidgetSize::Large);
        assert!(!preferred.adaptive_size);
        assert!(!preferred.allow_style_fallback);
        assert_eq!(position, None);
        assert!(ui.monitors.widget_for(Some("laptop"), true, ui).is_none());
        assert_eq!(
            ui.monitors.widget_for(Some("new-dock"), false, ui),
            Some((ui.widget, ui.position))
        );
        assert_eq!(
            Config::parse(&toml::to_string(&config).unwrap()).unwrap(),
            config
        );
        config.ui.monitors.mode = MonitorMode::Selected;
        for id in [None, Some("new-dock"), Some("Desk")] {
            assert!(
                config
                    .ui
                    .monitors
                    .widget_for(id, true, &config.ui)
                    .is_none()
            );
        }
        assert!(
            config
                .ui
                .monitors
                .widget_for(Some("desk"), false, &config.ui)
                .is_some()
        );
        config.ui.monitors.mode = MonitorMode::All;
        assert!(
            config
                .ui
                .monitors
                .widget_for(None, false, &config.ui)
                .is_some()
        );
    }

    #[test]
    fn appearance_keeps_legacy_defaults_and_round_trips_new_preferences() {
        let legacy = Config::parse("[ui]\ntheme = \"dark\"\nposition = \"before\"").unwrap();
        assert_eq!(legacy.ui.appearance, AppearanceConfig::default());
        assert!(
            !toml::to_string(&legacy)
                .unwrap()
                .contains("[ui.appearance]")
        );
        let styled = Config::parse(
            "[ui]\ntheme = \"dark\"\nposition = \"before\"\n[ui.appearance]\ncolor_scheme = \"emerald\"\ncolor_mode = \"monochrome\"",
        )
        .unwrap();
        assert_eq!(styled.ui.theme, legacy.ui.theme);
        assert_eq!(styled.ui.position, legacy.ui.position);
        assert_eq!(styled.ui.appearance.color_scheme, ColorScheme::Emerald);
        assert_eq!(styled.ui.appearance.color_mode, ColorMode::Monochrome);
        assert_eq!(
            Config::parse(&toml::to_string(&styled).unwrap()).unwrap(),
            styled
        );
    }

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
