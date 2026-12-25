use super::*;

pub(super) const COLOR_MODES: [ColorMode; 3] = [
    ColorMode::Semantic,
    ColorMode::Accent,
    ColorMode::Monochrome,
];
pub(super) const STYLES: [WidgetStyle; 5] = [
    WidgetStyle::DualBar,
    WidgetStyle::DualRing,
    WidgetStyle::Minimal,
    WidgetStyle::Extended,
    WidgetStyle::TrendBar,
];
pub(super) const SIZES: [WidgetSize; 4] = [
    WidgetSize::Small,
    WidgetSize::Medium,
    WidgetSize::Large,
    WidgetSize::Auto,
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Section {
    #[default]
    General = 0,
    Appearance = 1,
    Dashboard = 3,
    Monitors = 4,
    Notifications = 6,
    Connection = 7,
    About = 8,
    Subscription = 9,
}

impl Section {
    pub(super) const ALL: [Self; 8] = [
        Self::General,
        Self::Appearance,
        Self::Dashboard,
        Self::Monitors,
        Self::Notifications,
        Self::Connection,
        Self::Subscription,
        Self::About,
    ];

    pub(super) fn title(self, locale: &Locale) -> &'static str {
        let (ru, en) = match self {
            Self::General => ("Общие", "General"),
            Self::Appearance => ("Виджет и стиль", "Widget & appearance"),
            Self::Dashboard => ("Панель подробностей", "Dashboard"),
            Self::Monitors => ("Мониторы", "Monitors"),
            Self::Notifications => ("Уведомления", "Notifications"),
            Self::Connection => ("Подключение", "Connection"),
            Self::Subscription => ("Подписка", "Subscription"),
            Self::About => ("О программе", "About"),
        };
        local(locale, ru, en)
    }

    pub(super) fn glyph(self) -> &'static str {
        match self {
            Self::General => "\u{e713}",
            Self::Appearance => "\u{e790}",
            Self::Dashboard => "\u{e9d9}",
            Self::Monitors => "\u{e7f4}",
            Self::Notifications => "\u{e7e7}",
            Self::Connection => "\u{e701}",
            Self::Subscription => "\u{e8c7}",
            Self::About => "\u{e946}",
        }
    }

    pub(super) fn index(self) -> usize {
        self as usize
    }

    pub(super) fn from_index(index: usize) -> Option<Self> {
        match index {
            2 => Some(Self::Appearance),
            5 => Some(Self::General),
            _ => Self::ALL
                .into_iter()
                .find(|section| section.index() == index),
        }
    }

    pub(super) fn has_preview(self) -> bool {
        matches!(self, Self::Appearance | Self::Dashboard)
    }
}

pub(super) enum Value {
    Choice(Vec<&'static str>, usize),
    Check(bool),
    Edit(Vec<u16>, bool),
}

pub(super) struct Field {
    pub id: usize,
    pub label: &'static str,
    pub value: Value,
}

impl Field {
    pub fn height(&self) -> i32 {
        match self.value {
            Value::Check(_) => 34,
            Value::Choice(..) | Value::Edit(..) => 56,
        }
    }
}

pub(super) fn fields(section: Section, config: &Config, locale: &Locale) -> Vec<Field> {
    let t = |ru, en| local(locale, ru, en);
    let choice = |id, label, options: &[&'static str], index| Field {
        id,
        label,
        value: Value::Choice(options.to_vec(), index),
    };
    let check = |id, label, enabled| Field {
        id,
        label,
        value: Value::Check(enabled),
    };
    let edit = |id, label, text, numeric| Field {
        id,
        label,
        value: Value::Edit(text, numeric),
    };
    let number = |id, label, value: u64| edit(id, label, wide(&value.to_string()), true);
    let ui = &config.ui;
    let smart = config.notifications.smart;
    let quiet = &config.notifications.quiet_hours;
    match section {
        Section::General => vec![
            choice(
                LANGUAGE,
                t("Язык", "Language"),
                &["Русский", "English"],
                usize::from(ui.locale == Locale::English),
            ),
            check(
                AUTOSTART,
                t(
                    "Запускать при входе в Windows",
                    "Start when I sign in to Windows",
                ),
                config.general.autostart,
            ),
            check(
                HISTORY,
                t("Сохранять историю лимитов", "Save usage history"),
                config.history.enabled,
            ),
            choice(
                RETENTION,
                t("Срок хранения", "Keep history for"),
                &[
                    t("7 дней", "7 days"),
                    t("30 дней", "30 days"),
                    t("90 дней", "90 days"),
                ],
                index(&RETENTION_DAYS, config.history.retention_days),
            ),
            check(
                FORECAST,
                t("Вычислять прогноз", "Enable forecasting"),
                config.analytics.forecast_enabled,
            ),
            check(
                PACE,
                t("Вычислять Usage Pace", "Enable Usage Pace"),
                config.analytics.pace_enabled,
            ),
            check(
                CHARTS,
                t("Строить мини-графики", "Enable mini charts"),
                config.analytics.mini_charts_enabled,
            ),
        ],
        Section::Appearance => vec![
            choice(
                THEME,
                t("Тема приложения", "App theme"),
                &[
                    t("Системная", "System"),
                    t("Светлая", "Light"),
                    t("Тёмная", "Dark"),
                ],
                index(&[Theme::System, Theme::Light, Theme::Dark], ui.theme),
            ),
            choice(
                SCHEME,
                t("Цветовая схема", "Color scheme"),
                &ColorScheme::ALL.map(ColorScheme::label),
                index(&ColorScheme::ALL, ui.appearance.color_scheme),
            ),
            choice(
                COLOR_MODE,
                t("Режим индикации", "Color mode"),
                &[
                    t("Семантический", "Semantic"),
                    t("Акцентный", "Accent"),
                    t("Монохромный", "Monochrome"),
                ],
                index(&COLOR_MODES, ui.appearance.color_mode),
            ),
            choice(
                MODE,
                t("Режим показа", "Display mode"),
                &[t("Виджет", "Widget"), t("Только трей", "Tray only")],
                usize::from(ui.mode == Mode::Tray),
            ),
            choice(
                WIDGET_STYLE,
                t("Стиль", "Style"),
                &["Dual Bar", "Dual Ring", "Minimal", "Extended", "Trend Bar"],
                index(&STYLES, ui.widget.style),
            ),
            choice(
                WIDGET_SIZE,
                t("Размер", "Size"),
                &["S", "M", "L", t("Авто", "Auto")],
                index(&SIZES, ui.widget.size),
            ),
            choice(
                POSITION,
                t("Положение виджета", "Widget position"),
                &[
                    t("Автоматически", "Automatic"),
                    t("Слева", "Left"),
                    t("Справа", "Right"),
                    t("Перед значками", "Before app icons"),
                    t("Рядом со значками", "Beside app icons"),
                ],
                index(&POSITIONS, ui.position),
            ),
            check(
                ADAPT_SIZE,
                t(
                    "Уменьшать при нехватке места",
                    "Reduce size when space is limited",
                ),
                ui.widget.adaptive_size,
            ),
            check(
                STYLE_FALLBACK,
                t("Переходить к Minimal", "Allow fallback to Minimal"),
                ui.widget.allow_style_fallback,
            ),
        ],
        Section::Subscription => vec![
            check(
                SUB_ENABLED,
                t(
                    "Включить мониторинг подписки",
                    "Enable subscription monitor",
                ),
                config.subscription.enabled,
            ),
            edit(
                SUB_DATE,
                t(
                    "Конец периода (ГГГГ-ММ-ДД, 00:00 UTC)",
                    "Period end (YYYY-MM-DD, 00:00 UTC)",
                ),
                wide(""),
                false,
            ),
        ],
        Section::Dashboard => vec![
            choice(
                POPUP_MODE,
                t("Режим панели", "Dashboard mode"),
                &[t("Компактный", "Compact"), t("Стандартный", "Standard")],
                index(&DASHBOARD_MODES, ui.dashboard.mode),
            ),
            check(
                ADAPT_DASHBOARD,
                t(
                    "Подбирать режим по рабочей области",
                    "Fit the mode to the work area",
                ),
                ui.dashboard.adaptive_layout,
            ),
            check(
                SHOW_FORECAST,
                t("Прогноз", "Forecast"),
                ui.dashboard.show_forecast,
            ),
            check(SHOW_PACE, "Usage Pace", ui.dashboard.show_pace),
            check(SHOW_TRENDS, t("Тренды", "Trends"), ui.dashboard.show_trends),
            check(
                SHOW_BUDGET,
                t("Недельный бюджет", "Weekly budget"),
                ui.dashboard.show_weekly_budget,
            ),
        ],
        Section::Notifications => vec![
            check(
                NOTIFICATIONS,
                t("Уведомлять о снижении лимита", "Notify at quota thresholds"),
                config.general.notifications,
            ),
            number(
                WARNING,
                t("Порог предупреждения, %", "Warning threshold, %"),
                u64::from(config.limits.warning_percent),
            ),
            number(
                CRITICAL,
                t("Критический порог, %", "Critical threshold, %"),
                u64::from(config.limits.critical_percent),
            ),
            check(
                NOTIFY_FORECAST,
                t("Прогноз исчерпания", "Forecasted exhaustion"),
                smart.forecast_risk,
            ),
            check(
                NOTIFY_EXHAUSTED,
                t("Исчерпание лимита", "Limit exhausted"),
                smart.limit_exhausted,
            ),
            check(
                NOTIFY_RESET,
                t("Восстановление лимита", "Limit reset"),
                smart.limit_reset,
            ),
            check(
                NOTIFY_PACE,
                t("Высокий Usage Pace", "High usage pace"),
                smart.high_usage_pace,
            ),
            check(
                NOTIFY_SPIKE,
                t("Всплеск расхода", "Usage spike"),
                smart.usage_spike,
            ),
            check(
                NOTIFY_LOST,
                t("Потеря подключения", "Connection lost"),
                smart.connection_lost,
            ),
            check(
                NOTIFY_RESTORED,
                t("Восстановление подключения", "Connection restored"),
                smart.connection_restored,
            ),
            check(QUIET_HOURS, t("Тихие часы", "Quiet hours"), quiet.enabled),
            edit(
                QUIET_START,
                t("Начало тихих часов", "Quiet hours start"),
                wide(&quiet.start),
                false,
            ),
            edit(
                QUIET_END,
                t("Конец тихих часов", "Quiet hours end"),
                wide(&quiet.end),
                false,
            ),
        ],
        Section::Connection => vec![
            edit(
                EXECUTABLE,
                t(
                    "Путь к codex.exe (пусто — поиск в PATH)",
                    "Path to codex.exe (blank searches PATH)",
                ),
                config
                    .provider
                    .executable
                    .as_ref()
                    .into_iter()
                    .flat_map(|p| p.as_os_str().encode_wide())
                    .chain(Some(0))
                    .collect(),
                false,
            ),
            number(
                INTERVAL,
                t("Интервал обновления, с", "Refresh interval, s"),
                config.provider.refresh_seconds,
            ),
            number(
                STALE,
                t("Данные устаревают через, с", "Mark data stale after, s"),
                config.provider.stale_seconds,
            ),
            number(
                EXPIRY,
                t("Срок хранения снимка, с", "Cached snapshot lifetime, s"),
                config.provider.cache_expiry_seconds,
            ),
            number(
                TIMEOUT,
                t("Тайм-аут запроса, с", "Request timeout, s"),
                config.provider.request_timeout_seconds,
            ),
        ],
        Section::Monitors | Section::About => Vec::new(),
    }
}

fn index<T: PartialEq>(choices: &[T], value: T) -> usize {
    choices
        .iter()
        .position(|item| *item == value)
        .unwrap_or_default()
}

impl Value {
    pub fn write(&self, hwnd: HWND) {
        // SAFETY: Each value is paired with its own UI-thread control class.
        unsafe {
            match self {
                Self::Choice(_, selected) => {
                    SendMessageW(hwnd, CB_SETCURSEL, Some(WPARAM(*selected)), None);
                }
                Self::Check(checked) => {
                    SendMessageW(hwnd, BM_SETCHECK, Some(WPARAM(usize::from(*checked))), None);
                }
                Self::Edit(text, _) => {
                    let _ = SetWindowTextW(hwnd, PCWSTR(text.as_ptr()));
                }
            }
        }
    }
}
