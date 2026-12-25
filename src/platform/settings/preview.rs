use std::time::{Duration, Instant, UNIX_EPOCH};

use windows::Win32::Graphics::Gdi::{CreateSolidBrush, FillRect, HBRUSH, HDC};

use super::{
    super::{colorref, popup, status_text, widget},
    appearance::Appearance,
    sections::Section,
    *,
};
use crate::{
    analytics::{Observation, analyze},
    config::{AnalyticsConfig, AppearanceConfig, DashboardConfig, WidgetConfig},
    domain::{
        state::{Connection, Freshness, UsageView},
        usage::{LimitWindow, RemainingPercent, Thresholds, UsageSnapshot, WindowKind},
    },
    history::AnalyticsSnapshot,
};

pub(super) const SCENARIO: usize = 2250;
pub(super) const TASKBAR: usize = 2260;
pub(super) const FULL: usize = 2270;
pub(super) const X: i32 = FORM_WIDTH;
const APPEARANCE_DASHBOARD_WIDTH: i32 = 270;

fn dashboard_top(section: Section) -> i32 {
    if section == Section::Appearance {
        251
    } else {
        66
    }
}

fn dashboard_width(form: HWND, section: Section, width: i32) -> i32 {
    match section {
        Section::Appearance => width.min(APPEARANCE_DASHBOARD_WIDTH),
        _ if checked(form, FULL + section.index()) => width,
        _ => width.min(FIELD_WIDTH - 4),
    }
}

#[derive(Clone, Copy)]
struct Scenario {
    ru: &'static str,
    en: &'static str,
    remaining: Option<[f64; 2]>,
    connection: Connection,
    freshness: Freshness,
}

impl Scenario {
    const fn online(ru: &'static str, en: &'static str, remaining: [f64; 2]) -> Self {
        Self {
            ru,
            en,
            remaining: Some(remaining),
            connection: Connection::Online,
            freshness: Freshness::Fresh,
        }
    }
}

const SCENARIOS: [Scenario; 8] = [
    Scenario::online("Обычный", "Normal", [82.0, 56.0]),
    Scenario::online("Предупреждение", "Warning", [35.0, 28.0]),
    Scenario::online("Критический", "Critical", [12.0, 8.0]),
    Scenario::online("Исчерпан", "Exhausted", [0.0, 0.0]),
    Scenario::online("Смешанный", "Mixed", [85.0, 10.0]),
    Scenario {
        ru: "Без связи",
        en: "Offline",
        remaining: None,
        connection: Connection::Offline,
        freshness: Freshness::Missing,
    },
    Scenario {
        freshness: Freshness::Stale,
        connection: Connection::Offline,
        ..Scenario::online("Устарел", "Stale", [65.0, 42.0])
    },
    Scenario {
        ru: "Загрузка",
        en: "Loading",
        remaining: None,
        connection: Connection::Loading,
        freshness: Freshness::Missing,
    },
];

pub(super) fn labels(locale: &Locale) -> [&'static str; 8] {
    SCENARIOS.map(|item| local(locale, item.ru, item.en))
}

struct Fixture {
    scenario: Scenario,
    snapshot: Option<UsageSnapshot>,
    analytics: Option<AnalyticsSnapshot>,
}

const UTC: i64 = 1_800_000_000;
const LEFT: [i64; 2] = [8_100, 288_000];

impl Fixture {
    fn new(index: usize, scenario: Scenario, start: Instant) -> Self {
        let now = UNIX_EPOCH + Duration::from_secs(UTC as u64);
        let observed_at_utc = if scenario.freshness == Freshness::Stale {
            now - Duration::from_secs(900)
        } else {
            now
        };
        let snapshot = scenario.remaining.map(|[short, long]| {
            let window = |remaining, seconds| LimitWindow {
                remaining: RemainingPercent::new(remaining).expect("fixed demo percentage"),
                reset_at_utc: Some(now + Duration::from_secs(seconds)),
            };
            UsageSnapshot {
                short: Some(window(short, LEFT[0] as u64)),
                long: Some(window(long, LEFT[1] as u64)),
                observed_at_utc,
                source: "mock",
                account_scope: None,
            }
        });
        let analytics = scenario
            .remaining
            .filter(|_| scenario.freshness == Freshness::Fresh)
            .map(|remaining| {
                let windows = [WindowKind::FiveHours, WindowKind::SevenDays].map(|kind| {
                    let index = usize::from(kind == WindowKind::SevenDays);
                    let current = remaining[index];
                    let step = [600, 7200][index];
                    let reset = UTC + LEFT[index];
                    let observations: Vec<_> = (0..=6)
                        .rev()
                        .map(|sample| Observation {
                            at: UTC - sample * step,
                            reset,
                            remaining: RemainingPercent::new(
                                (current + 1.7 * sample as f64).min(100.0),
                            )
                            .expect("fixed demo history"),
                            connected: true,
                        })
                        .collect();
                    analyze(
                        kind,
                        &observations,
                        UTC,
                        Some(reset - kind.duration().as_secs() as i64),
                        120,
                        step * 2,
                    )
                });
                AnalyticsSnapshot {
                    observed_at: start + Duration::from_millis(index as u64),
                    utc: UTC,
                    windows,
                }
            });
        Self {
            scenario,
            snapshot,
            analytics,
        }
    }
}

pub(super) struct Preview {
    tokens: Tokens,
    fixtures: [Fixture; 8],
    renderer: RefCell<Option<(Locale, popup::Renderer)>>,
    system_dark: Cell<bool>,
}

impl Preview {
    pub fn new(system_dark: bool) -> Result<Self> {
        let tokens = Tokens::load().map_err(|error| Error::new(E_FAIL, error.to_string()))?;
        let start = Instant::now();
        Ok(Self {
            tokens,
            fixtures: std::array::from_fn(|index| Fixture::new(index, SCENARIOS[index], start)),
            renderer: RefCell::new(None),
            system_dark: Cell::new(system_dark),
        })
    }

    pub fn system_dark(&self, dark: bool) {
        self.system_dark.set(dark);
    }

    pub fn dimensions(&self, form: HWND, section: Section) -> [i32; 2] {
        let size = self.tokens.dashboard.size(dashboard(form).mode);
        let width = dashboard_width(form, section, size.0);
        let height = (size.1 * width + size.0 - 1) / size.0;
        [
            (width + 36).max(FORM_WIDTH),
            dashboard_top(section) + height + 12,
        ]
    }

    pub fn paint(
        &self,
        appearance: &Appearance,
        dc: HDC,
        palette: Palette,
        dpi: u32,
        at: [i32; 2],
    ) {
        let form = appearance.form;
        let section = appearance.section();
        let [x, y] = at;
        let fixture =
            &self.fixtures[choice(form, SCENARIO + section.index()).min(SCENARIOS.len() - 1)];
        let snapshot = fixture.snapshot.as_ref();
        let locale = if choice(form, LANGUAGE) == 1 {
            Locale::English
        } else {
            Locale::Russian
        };
        let theme = self.tokens.accents.resolve(
            &self.tokens.themes,
            [Theme::System, Theme::Light, Theme::Dark][choice(form, THEME).min(2)],
            AppearanceConfig {
                color_scheme: ColorScheme::ALL
                    [choice(form, SCHEME).min(ColorScheme::ALL.len() - 1)],
                color_mode: COLOR_MODES[choice(form, COLOR_MODE).min(COLOR_MODES.len() - 1)],
            },
            self.system_dark.get(),
            palette.high_contrast.then_some(palette),
        );
        let thresholds = Thresholds::new(number(form, WARNING, 40), number(form, CRITICAL, 15))
            .unwrap_or_else(|| Thresholds::new(40, 15).unwrap());
        if section != Section::Dashboard {
            let surface_palette = if palette.high_contrast {
                palette
            } else if choice(form, TASKBAR + section.index()) == 1 {
                self.tokens.themes.dark
            } else {
                self.tokens.themes.light
            };
            let taskbar = surface_palette.window;
            let config = WidgetConfig {
                style: STYLES[choice(form, WIDGET_STYLE).min(STYLES.len() - 1)],
                size: SIZES[choice(form, WIDGET_SIZE).min(SIZES.len() - 1)],
                adaptive_size: checked(form, ADAPT_SIZE),
                allow_style_fallback: checked(form, STYLE_FALLBACK),
            };
            let area = RECT {
                left: px(x + 22, dpi),
                top: px(y + 182, dpi),
                right: px(x + 22 + FIELD_WIDTH, dpi),
                bottom: px(y + 244, dpi),
            };
            // SAFETY: The DC is borrowed for this paint. The brush is owned by Object.
            unsafe {
                let brush = widget::Object(CreateSolidBrush(colorref(taskbar)).into());
                if !brush.0.is_invalid() {
                    FillRect(dc, &area, HBRUSH(brush.0.0));
                }
            }
            if mode(form) == Mode::Tray {
                appearance.preview_text(
                    dc,
                    area,
                    surface_palette,
                    local(&locale, "Режим «Только трей»", "Tray-only mode"),
                );
            } else if let Some(variant) = self.tokens.widget.variants(config).next() {
                let limits = [WindowKind::FiveHours, WindowKind::SevenDays].map(|kind| {
                    let value = snapshot
                        .and_then(|snapshot| snapshot.window(kind))
                        .map(|limit| limit.remaining);
                    let band = if fixture.scenario.freshness == Freshness::Stale {
                        crate::domain::usage::LimitBand::Unknown
                    } else {
                        thresholds.classify(value)
                    };
                    (value, band)
                });
                let frame = widget::PreviewFrame {
                    origin: POINT {
                        x: (area.left + area.right - px(variant.dimensions.0, dpi)) / 2,
                        y: (area.top + area.bottom - px(variant.dimensions.1, dpi)) / 2,
                    },
                    dpi,
                    theme,
                    background: taskbar,
                    limits,
                    connection: fixture.scenario.connection,
                    variant,
                    details: widget::Details {
                        locale,
                        reset_minutes: LEFT
                            .map(|seconds| snapshot.map(|_| (seconds as u64).div_ceil(60))),
                        trends: std::array::from_fn(|index| {
                            fixture
                                .analytics
                                .as_ref()
                                .map(|data| data.windows[index].trend_direction())
                                .unwrap_or_default()
                        }),
                    },
                };
                if widget::paint_preview(dc, &self.tokens, frame).is_none() {
                    appearance.preview_text(
                        dc,
                        area,
                        surface_palette,
                        local(
                            &locale,
                            "Недостаточный контраст · трей",
                            "Low contrast · tray fallback",
                        ),
                    );
                }
            }
        }
        let options = dashboard(form);
        let (width, height) = self.tokens.dashboard.size(options.mode);
        let scaled_dpi = dpi * dashboard_width(form, section, width) as u32 / width as u32;
        let top = y + dashboard_top(section);
        let bounds = RECT {
            left: px(x + 22, dpi),
            top: px(top, dpi),
            right: px(x + 22, dpi) + px(width, scaled_dpi),
            bottom: px(top, dpi) + px(height, scaled_dpi),
        };
        let mut renderer = self.renderer.borrow_mut();
        if renderer
            .as_ref()
            .is_none_or(|(current, _)| *current != locale)
        {
            *renderer = popup::Renderer::new(&self.tokens, &locale)
                .ok()
                .map(|renderer| (locale, renderer));
        }
        let drawn = renderer.as_mut().is_some_and(|(_, renderer)| {
            renderer
                .paint_to_dc(
                    dc,
                    scaled_dpi,
                    &bounds,
                    &self.tokens.dashboard,
                    popup::Frame {
                        palette: theme.palette,
                        thresholds,
                        locale: &locale,
                        view: UsageView {
                            connection: fixture.scenario.connection,
                            freshness: fixture.scenario.freshness,
                            snapshot,
                            last_success: snapshot.map(|snapshot| snapshot.observed_at_utc),
                        },
                        plan: None,
                        subscription: None,
                        status: status_text(
                            &locale,
                            fixture.scenario.connection,
                            fixture.scenario.freshness,
                            None,
                        ),
                        history: None,
                        mode: options.mode,
                        options,
                        analytics: fixture.analytics.as_ref(),
                        analytics_config: AnalyticsConfig {
                            forecast_enabled: checked(form, FORECAST),
                            pace_enabled: checked(form, PACE),
                            mini_charts_enabled: checked(form, CHARTS),
                        },
                        now: UNIX_EPOCH + Duration::from_secs(UTC as u64),
                    },
                )
                .is_ok()
        });
        if !drawn {
            appearance.preview_text(
                dc,
                bounds,
                palette,
                local(&locale, "Предпросмотр недоступен", "Preview unavailable"),
            );
        }
    }
}

fn control(form: HWND, id: usize) -> Option<HWND> {
    // SAFETY: The form is owned by this UI thread. IDs select its native children.
    unsafe { GetDlgItem(Some(form), id as i32).ok() }
}

fn choice(form: HWND, id: usize) -> usize {
    // SAFETY: The choice IDs belong to native combo boxes.
    control(form, id)
        .and_then(|hwnd| {
            usize::try_from(unsafe { SendMessageW(hwnd, CB_GETCURSEL, None, None).0 }).ok()
        })
        .unwrap_or_default()
}

fn checked(form: HWND, id: usize) -> bool {
    // SAFETY: Check IDs belong to native checkbox buttons.
    control(form, id)
        .is_some_and(|hwnd| unsafe { SendMessageW(hwnd, BM_GETCHECK, None, None).0 == 1 })
}

fn number(form: HWND, id: usize, default: u8) -> u8 {
    // SAFETY: GetWindowTextW is bounded by the initialized buffer.
    let mut buffer = [0; 8];
    control(form, id)
        .and_then(|hwnd| {
            let length = unsafe { GetWindowTextW(hwnd, &mut buffer) } as usize;
            String::from_utf16_lossy(&buffer[..length]).parse().ok()
        })
        .unwrap_or(default)
}

fn mode(form: HWND) -> Mode {
    if choice(form, MODE) == 1 {
        Mode::Tray
    } else {
        Mode::Auto
    }
}

fn dashboard(form: HWND) -> DashboardConfig {
    DashboardConfig {
        mode: DASHBOARD_MODES[choice(form, POPUP_MODE).min(DASHBOARD_MODES.len() - 1)],
        adaptive_layout: checked(form, ADAPT_DASHBOARD),
        show_forecast: checked(form, SHOW_FORECAST),
        show_pace: checked(form, SHOW_PACE),
        show_trends: checked(form, SHOW_TRENDS),
        show_weekly_budget: checked(form, SHOW_BUDGET),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_fixtures_keep_limits_history_and_reset_times_consistent() {
        let start = Instant::now();
        for (index, scenario) in SCENARIOS.into_iter().enumerate() {
            let fixture = Fixture::new(index, scenario, start);
            assert_eq!(fixture.snapshot.is_some(), scenario.remaining.is_some());
            assert_eq!(
                fixture.analytics.is_some(),
                scenario.freshness == Freshness::Fresh
            );
            let Some(snapshot) = fixture.snapshot else {
                continue;
            };
            for (window, current, seconds) in [
                (WindowKind::FiveHours, snapshot.short.unwrap(), LEFT[0]),
                (WindowKind::SevenDays, snapshot.long.unwrap(), LEFT[1]),
            ] {
                let i = usize::from(window == WindowKind::SevenDays);
                assert_eq!(current.remaining.percent(), scenario.remaining.unwrap()[i]);
                assert_eq!(
                    current.reset_at_utc,
                    Some(UNIX_EPOCH + Duration::from_secs((UTC + seconds) as u64))
                );
                if let Some(analytics) = &fixture.analytics {
                    let trend = &analytics.windows[i].trend;
                    assert_eq!(trend.last().unwrap().remaining, current.remaining);
                    assert!(trend.windows(2).all(|pair| pair[0].at < pair[1].at));
                }
            }
        }
    }
}
