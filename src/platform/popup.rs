use std::f32::consts::TAU;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use windows::{
    Win32::{
        Foundation::{FILETIME, RECT, SYSTEMTIME},
        Graphics::{
            Direct2D::{Common::*, *},
            DirectWrite::*,
            Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
            Gdi::HDC,
        },
        System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTimeEx},
    },
    core::{BOOL, PCWSTR, Result, w},
};
use windows_numerics::Vector2;

use crate::{
    analytics::{Confidence, Forecast, Pace, PaceBand, Policy, TrendPoint, WindowAnalytics},
    config::{AnalyticsConfig, DashboardConfig, DashboardMode, Locale},
    domain::{
        state::{Connection, Freshness, UsageView},
        usage::{LimitWindow, ResetStatus, Thresholds, WindowKind},
    },
    history::AnalyticsSnapshot,
    ui::{
        Palette, Rgb, Tokens,
        dashboard::{Dashboard, Insight, WeeklyBudget, insight},
    },
};

use super::value_text;

const WINDOW_KINDS: [WindowKind; 2] = [WindowKind::FiveHours, WindowKind::SevenDays];
const INSIGHT_TITLE_WIDTH: f32 = 110.0;
const INSIGHT_HEADER_TOP: f32 = 3.0;
const INSIGHT_HEADER_BOTTOM: f32 = 22.0;

pub(super) fn local<'a>(locale: &Locale, ru: &'a str, en: &'a str) -> &'a str {
    match locale {
        Locale::Russian => ru,
        Locale::English => en,
    }
}

/// Localized semantic rows are shared by the D2D card and accessible native settings text.
pub(super) fn subscription_rows(
    locale: &Locale,
    sub: &crate::subscription::View,
    connection: Connection,
    now: SystemTime,
) -> [String; 6] {
    use crate::subscription::State;
    let t = |ru, en| local(locale, ru, en);
    let title = match sub.plan {
        Some(plan) => format!("{} · {plan}", t("Подписка", "Subscription")),
        None => t("Подписка · тариф неизвестен", "Subscription · unknown plan").to_owned(),
    };
    let period = sub.manual_end.map_or_else(
        || {
            if matches!(sub.state, State::Free) {
                t("Бесплатный тариф", "Free plan")
            } else {
                t("Конец периода неизвестен", "Period end unknown")
            }
            .to_owned()
        },
        |d| format!("{} {d} UTC", t("Оплаченный период до", "Paid period ends")),
    );
    let status = match sub.state {
        State::Error => t(
            "Не удалось обновить сведения",
            "Could not update subscription details",
        ),
        _ if sub.stale => t("Неактуальные данные", "Stale account data"),
        _ if connection == Connection::Offline => t("Codex недоступен", "Codex offline"),
        State::Free => t("Источник: Codex", "Source: Codex"),
        State::Manual => t("Дата указана вручную", "Manually entered date"),
        _ => t("Нет даты от Codex", "No date from Codex"),
    };
    let status = if sub.manual_end.is_some() && (sub.stale || matches!(sub.state, State::Error)) {
        format!("{} · {status}", t("Вручную", "Manual"))
    } else {
        status.to_owned()
    };
    let remaining = match sub.remaining {
        Some(_) if sub.manual_end.is_some_and(|date| date.utc() <= now) => {
            t("Срок указанного периода прошёл", "Entered period has ended").to_owned()
        }
        Some((0, 0)) => t("Осталось менее часа", "Less than one hour left").to_owned(),
        Some((d, h)) => format!(
            "{}: {d} {} {h} {}",
            t("Осталось", "Remaining"),
            t("д", "d"),
            t("ч", "h")
        ),
        None => t("Остаток: неизвестно", "Remaining: unknown").to_owned(),
    };
    let renewal = match sub.auto_renew {
        Some(true) => t("Вкл.", "On"),
        Some(false) => t("Выкл.", "Off"),
        None => t("неизвестно", "unknown"),
    };
    let checked = sub
        .checked_at
        .and_then(crate::subscription::format_utc)
        .map_or_else(
            || t("не проверен", "not checked").to_owned(),
            |v| format!("{v} UTC"),
        );
    let progress = sub
        .elapsed_percent
        .map(|percent| format!("{}%", percent.min(100)))
        .unwrap_or_else(|| "—".into());
    [
        title,
        period,
        status,
        remaining,
        format!(
            "{}: {renewal} · {}: {progress}",
            t("Автопродление", "Auto-renew"),
            t("Прогресс", "Progress")
        ),
        format!("{}: {checked}", t("Проверка аккаунта", "Account check")),
    ]
}

pub(super) fn local_time(time: SystemTime) -> Option<SYSTEMTIME> {
    let seconds = time.duration_since(UNIX_EPOCH).ok()?.as_secs();
    let ticks = seconds
        .checked_add(11_644_473_600)?
        .checked_mul(10_000_000)?;
    let file_time = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    // SAFETY: All structures are initialized and their buffers outlive both synchronous calls.
    unsafe {
        FileTimeToSystemTime(&file_time, &mut utc).ok()?;
        SystemTimeToTzSpecificLocalTimeEx(None, &utc, &mut local).ok()?;
    }
    Some(local)
}

fn date_label(time: SystemTime, locale: &Locale) -> String {
    let Some(time) = local_time(time) else {
        return "—".into();
    };
    match locale {
        Locale::Russian => format!(
            "{:02}.{:02}.{:04} {:02}:{:02}",
            time.wDay, time.wMonth, time.wYear, time.wHour, time.wMinute
        ),
        Locale::English => format!(
            "{:04}-{:02}-{:02} {:02}:{:02}",
            time.wYear, time.wMonth, time.wDay, time.wHour, time.wMinute
        ),
    }
}

struct Card {
    label: &'static str,
    value: String,
    countdown: String,
    date: String,
    fraction: f32,
    color: Rgb,
    caption: &'static str,
}

impl Card {
    fn new(label: &'static str, limit: Option<LimitWindow>, frame: &Frame<'_>) -> Self {
        let locale = frame.locale;
        let now = frame.now;
        let remaining = limit.map(|limit| limit.remaining);
        let band = frame.thresholds.classify(remaining);
        let stale = frame.view.freshness == Freshness::Stale;
        let countdown = match limit.map(|limit| limit.reset_status(now)) {
            Some(ResetStatus::Remaining(duration)) => {
                let seconds = duration.as_secs() + u64::from(duration.subsec_nanos() > 0);
                let (days, hours, minutes) =
                    (seconds / 86_400, seconds / 3600 % 24, seconds / 60 % 60);
                if days > 0 {
                    let d = local(locale, "д", "d");
                    let h = local(locale, "ч", "h");
                    format!("{days} {d} {hours} {h}")
                } else if hours > 0 {
                    let h = local(locale, "ч", "h");
                    let min = local(locale, "мин", "m");
                    format!("{hours} {h} {minutes} {min}")
                } else {
                    let min = local(locale, "мин", "m");
                    let sec = local(locale, "с", "s");
                    format!("{minutes} {min} {} {sec}", seconds % 60)
                }
            }
            Some(ResetStatus::AwaitingRefresh) => {
                local(locale, "Ждём обновления", "Awaiting update").into()
            }
            _ => "—".into(),
        };
        Self {
            label,
            value: value_text(remaining, frame.view.connection),
            countdown,
            date: limit
                .and_then(|limit| limit.reset_at_utc)
                .map_or_else(|| "—".into(), |date| date_label(date, locale)),
            fraction: remaining.map_or(0.0, |value| value.fraction() as f32),
            color: if stale {
                frame.palette.stale
            } else {
                frame.palette.band(band)
            },
            caption: match if stale {
                0
            } else {
                frame.palette.limit_mark(band)
            } {
                1 => local(locale, "Низкий остаток", "Low remaining"),
                2 => local(locale, "Критический остаток", "Critical remaining"),
                _ => local(locale, "осталось", "remaining"),
            },
        }
    }
}

pub(super) struct Frame<'a> {
    pub palette: Palette,
    pub thresholds: Thresholds,
    pub locale: &'a Locale,
    pub view: UsageView<'a>,
    pub plan: Option<&'static str>,
    pub subscription: Option<&'a crate::subscription::View>,
    pub status: &'static str,
    pub history: Option<&'static str>,
    pub mode: DashboardMode,
    pub options: DashboardConfig,
    pub analytics: Option<&'a AnalyticsSnapshot>,
    pub analytics_config: AnalyticsConfig,
    pub now: SystemTime,
}

#[derive(Debug, PartialEq, Eq)]
enum MissingPace {
    Data,
    Timing,
}

impl Frame<'_> {
    fn insight(&self) -> Insight {
        insight(
            &self.view,
            [0, 1].map(|index| self.analytics.map(|sample| &sample.windows[index])),
            self.options,
            self.analytics_config,
            self.now,
        )
    }

    fn window_pace(&self, index: usize) -> std::result::Result<Pace, MissingPace> {
        let window = self
            .view
            .snapshot
            .and_then(|sample| sample.window(WINDOW_KINDS[index]))
            .ok_or(MissingPace::Data)?;
        let reset = window.reset_status(self.now);
        if self.view.freshness != Freshness::Fresh
            || !matches!(
                self.view.connection,
                Connection::Online | Connection::Refreshing
            )
            || reset == ResetStatus::AwaitingRefresh
        {
            return Err(MissingPace::Data);
        }
        let snapshot = self.analytics.ok_or(MissingPace::Data)?;
        let data = &snapshot.windows[index];
        if matches!(reset, ResetStatus::Remaining(_)) && data.pace != Pace::Unavailable {
            return Ok(data.pace);
        }
        // Analyzed data includes the current observation. Don't infer unknown
        // timing just from an unavailable/default Pace value.
        if reset == ResetStatus::Unknown
            || data.trend.last().is_some_and(|point| {
                point.at == snapshot.utc && point.remaining == window.remaining
            })
        {
            Err(MissingPace::Timing)
        } else {
            Err(MissingPace::Data)
        }
    }

    fn pace_note(&self) -> Option<String> {
        if !self.pace() {
            return None;
        }
        let [short, long] = [0, 1].map(|index| self.window_pace(index).err());
        let (label, timing) = match (short, long) {
            (None, None) => return None,
            (Some(reason), None) => ("5H", reason == MissingPace::Timing),
            (None, Some(reason)) => ("7D", reason == MissingPace::Timing),
            (Some(short), Some(long)) => (
                "5H/7D",
                short == MissingPace::Timing && long == MissingPace::Timing,
            ),
        };
        let reason = if timing {
            local(
                self.locale,
                "границы не подтверждены",
                "window timing unconfirmed",
            )
        } else {
            local(self.locale, "не хватает данных", "not enough data")
        };
        Some(format!(
            "{} {label}: {reason}",
            local(self.locale, "Темп", "Pace")
        ))
    }
    fn forecasts(&self) -> bool {
        self.options.show_forecast && self.analytics_config.forecast_enabled
    }

    fn pace(&self) -> bool {
        self.options.show_pace && self.analytics_config.pace_enabled
    }

    fn trends(&self) -> bool {
        self.options.show_trends && self.analytics_config.mini_charts_enabled
    }

    fn status_color(&self) -> Rgb {
        match (self.view.connection, self.view.freshness) {
            (Connection::Online, Freshness::Fresh) => self.palette.healthy,
            (
                Connection::Loading | Connection::Refreshing,
                Freshness::Missing | Freshness::Fresh,
            ) => self.palette.accent,
            _ => self.palette.unknown,
        }
    }
}

struct Surface {
    target: ID2D1DCRenderTarget,
    brush: ID2D1SolidColorBrush,
    dpi: u32,
}

pub(super) struct Renderer {
    surface: Option<Surface>,
    factory: ID2D1Factory,
    write: IDWriteFactory,
    tabular: IDWriteTypography,
    rounded: ID2D1StrokeStyle,
    display: IDWriteTextFormat,
    display_v2: IDWriteTextFormat,
    title: IDWriteTextFormat,
    body: IDWriteTextFormat,
    heading: IDWriteTextFormat,
    section: IDWriteTextFormat,
    dashboard_body: IDWriteTextFormat,
    countdown: IDWriteTextFormat,
    caption: IDWriteTextFormat,
    footer: IDWriteTextFormat,
    charts: Option<(Instant, i64, [Vec<TrendPoint>; 2])>,
}

impl Renderer {
    pub fn new(tokens: &Tokens, locale: &Locale) -> Result<Self> {
        // SAFETY: The factories and text formats are created and used on the owning UI thread.
        unsafe {
            let factory =
                D2D1CreateFactory::<ID2D1Factory>(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let write = DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED)?;
            let mut collection = None;
            write.GetSystemFontCollection(&mut collection, false)?;
            let family: Vec<_> = tokens
                .font
                .widget_family
                .encode_utf16()
                .chain(Some(0))
                .collect();
            let fallback: Vec<_> = tokens.font.fallback.encode_utf16().chain(Some(0)).collect();
            let mut found = BOOL(0);
            let mut index = 0;
            if let Some(collection) = collection.as_ref() {
                collection.FindFamilyName(PCWSTR(family.as_ptr()), &mut index, &mut found)?;
            }
            let family = PCWSTR(if found.as_bool() {
                family.as_ptr()
            } else {
                fallback.as_ptr()
            });
            let locale = match locale {
                Locale::Russian => w!("ru-ru"),
                Locale::English => w!("en-us"),
            };
            let format = |(size, weight), alignment| -> Result<IDWriteTextFormat> {
                let text = write.CreateTextFormat(
                    family,
                    None,
                    DWRITE_FONT_WEIGHT(i32::from(weight)),
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    locale,
                )?;
                text.SetTextAlignment(alignment)?;
                text.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                text.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                let ellipsis = write.CreateEllipsisTrimmingSign(&text)?;
                text.SetTrimming(
                    &DWRITE_TRIMMING {
                        granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                        ..Default::default()
                    },
                    &ellipsis,
                )?;
                Ok(text)
            };
            let rounded = factory.CreateStrokeStyle(
                &D2D1_STROKE_STYLE_PROPERTIES {
                    startCap: D2D1_CAP_STYLE_ROUND,
                    endCap: D2D1_CAP_STYLE_ROUND,
                    miterLimit: 10.0,
                    ..Default::default()
                },
                None,
            )?;
            let tabular = write.CreateTypography()?;
            tabular.AddFontFeature(DWRITE_FONT_FEATURE {
                nameTag: DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES,
                parameter: 1,
            })?;
            Ok(Self {
                surface: None,
                factory,
                write: write.clone(),
                tabular,
                rounded,
                display: format(tokens.font.display, DWRITE_TEXT_ALIGNMENT_CENTER)?,
                display_v2: format(tokens.dashboard.display, DWRITE_TEXT_ALIGNMENT_CENTER)?,
                title: format(tokens.font.title, DWRITE_TEXT_ALIGNMENT_LEADING)?,
                body: format(tokens.font.body, DWRITE_TEXT_ALIGNMENT_CENTER)?,
                heading: format(tokens.dashboard.heading, DWRITE_TEXT_ALIGNMENT_CENTER)?,
                section: format(tokens.dashboard.heading, DWRITE_TEXT_ALIGNMENT_LEADING)?,
                dashboard_body: format(tokens.dashboard.body, DWRITE_TEXT_ALIGNMENT_LEADING)?,
                countdown: format(
                    (tokens.font.title.0, tokens.font.body.1),
                    DWRITE_TEXT_ALIGNMENT_CENTER,
                )?,
                caption: format(tokens.font.caption, DWRITE_TEXT_ALIGNMENT_CENTER)?,
                footer: format(tokens.font.caption, DWRITE_TEXT_ALIGNMENT_LEADING)?,
                charts: None,
            })
        }
    }

    pub fn reset_surface(&mut self) {
        self.surface = None;
    }

    pub fn paint_to_dc(
        &mut self,
        dc: HDC,
        dpi: u32,
        bounds: &RECT,
        dashboard: &Dashboard,
        frame: Frame<'_>,
    ) -> Result<()> {
        self.prepare_charts(dashboard, &frame);
        // SAFETY: The caller lends a live DC for this draw. The reusable target and brush
        // stay on this thread. Every draw binds a current DC before making drawing calls.
        unsafe {
            if self
                .surface
                .as_ref()
                .is_none_or(|surface| surface.dpi != dpi)
            {
                let target = self
                    .factory
                    .CreateDCRenderTarget(&D2D1_RENDER_TARGET_PROPERTIES {
                        r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                        pixelFormat: D2D1_PIXEL_FORMAT {
                            format: DXGI_FORMAT_B8G8R8A8_UNORM,
                            alphaMode: D2D1_ALPHA_MODE_IGNORE,
                        },
                        dpiX: dpi as f32,
                        dpiY: dpi as f32,
                        ..Default::default()
                    })?;
                let brush = target.CreateSolidColorBrush(&color(frame.palette.text), None)?;
                self.surface = Some(Surface { target, brush, dpi });
            }
        }
        let Some(surface) = &self.surface else {
            return Ok(());
        };
        // SAFETY: The DC and client bounds stay live until EndDraw returns.
        let result = unsafe { surface.target.BindDC(dc, bounds) }
            .and_then(|()| self.draw_surface(surface, dashboard, frame));
        if result.is_err() {
            self.reset_surface();
        }
        result
    }

    fn prepare_charts(&mut self, dashboard: &Dashboard, frame: &Frame<'_>) {
        let (width, _) = dashboard.size(frame.mode);
        let columns = ((width - 2 * dashboard.padding) as f32 - dashboard.card_gap) / 2.0;
        let chart_width = (columns - 2.0 * dashboard.card_padding) as i64;
        if frame.trends()
            && let Some(data) = frame.analytics
            && self
                .charts
                .as_ref()
                .is_none_or(|(stamp, width, _)| (*stamp, *width) != (data.observed_at, chart_width))
        {
            let series = [WindowKind::FiveHours, WindowKind::SevenDays].map(|kind| {
                let index = usize::from(kind == WindowKind::SevenDays);
                let horizon = Policy::for_window(kind).horizon;
                thin_points(
                    &data.windows[index].trend,
                    data.utc - horizon,
                    horizon,
                    chart_width,
                )
            });
            self.charts = Some((data.observed_at, chart_width, series));
        }
    }

    fn draw_surface(
        &self,
        surface: &Surface,
        dashboard: &Dashboard,
        frame: Frame<'_>,
    ) -> Result<()> {
        // SAFETY: Both target and brush belong to this UI thread. EndDraw runs even
        // when building a ring or other geometry fails.
        unsafe {
            surface.target.BeginDraw();
            let draw = self.draw(surface, dashboard, frame);
            let end = surface.target.EndDraw(None, None);
            draw.and(end)
        }
    }

    fn draw(&self, surface: &Surface, dashboard: &Dashboard, frame: Frame<'_>) -> Result<()> {
        let palette = frame.palette;
        let locale = frame.locale;
        let compact = frame.mode == DashboardMode::Compact;
        let (width, height) =
            dashboard.size_with_subscription(frame.mode, frame.subscription.is_some());
        let (width, height) = (width as f32, height as f32);
        let padding = dashboard.padding as f32;
        let card_width = (width - 2.0 * padding - dashboard.card_gap) / 2.0;
        let (card_top, card_bottom, ring_y) = if compact {
            (72.0, 268.0, 158.0)
        } else {
            (64.0, 388.0, 144.0)
        };
        let windows =
            WINDOW_KINDS.map(|kind| frame.view.snapshot.and_then(|sample| sample.window(kind)));
        let summary = (!compact)
            .then(|| frame.insight())
            .filter(|result| *result != Insight::Disabled);
        let labels = if compact {
            [
                local(locale, "5-часовой лимит", "5-hour limit"),
                local(locale, "Недельный лимит", "Weekly limit"),
            ]
        } else {
            ["5H", "7D"]
        };
        // SAFETY: The render target is inside a draw pass and uses only its own live brush.
        unsafe {
            surface.target.Clear(Some(&color(palette.window)));
            surface.brush.SetColor(&color(palette.border));
            surface.target.DrawRoundedRectangle(
                &rounded(
                    rect(0.5, 0.5, width - 0.5, height - 0.5),
                    dashboard.radius(frame.mode) as f32,
                ),
                &surface.brush,
                1.0,
                None,
            );
            let heading_right = if compact {
                width - 64.0
            } else {
                width - padding - 84.0
            };
            surface.text(
                "Codex Usage",
                &self.title,
                rect(padding, 16.0, heading_right, 42.0),
                palette.text,
            );
            if compact {
                if let Some(plan) = frame.plan {
                    surface.text(
                        plan,
                        &self.footer,
                        rect(padding, 43.0, heading_right, 59.0),
                        palette.secondary,
                    );
                }
            } else {
                let text = frame.plan.map_or_else(
                    || frame.status.to_owned(),
                    |plan| format!("{plan} · {}", frame.status),
                );
                surface.text(
                    &text,
                    &self.footer,
                    rect(padding + 10.0, 40.0, heading_right, 56.0),
                    palette.secondary,
                );
                surface.status_dot(point(padding + 3.0, 48.0), frame.status_color());
            }
            for (index, (label, window)) in labels.into_iter().zip(windows).enumerate() {
                let card = Card::new(label, window, &frame);
                let x = padding + index as f32 * (card_width + dashboard.card_gap);
                let right = x + card_width;
                let center = x + card_width / 2.0;
                let card_radius = if compact { 8.0 } else { dashboard.card_radius };
                surface.panel(rect(x, card_top, right, card_bottom), card_radius, palette);
                let heading = if compact { &self.body } else { &self.heading };
                let heading_bottom = card_top + if compact { 29.0 } else { 25.0 };
                surface.text(
                    card.label,
                    heading,
                    rect(x + 6.0, card_top + 6.0, right - 6.0, heading_bottom),
                    palette.text,
                );
                self.ring(
                    surface,
                    dashboard,
                    palette.track,
                    &card,
                    point(center, ring_y),
                )?;
                let display = if compact {
                    &self.display
                } else {
                    &self.display_v2
                };
                let value_color = if frame.view.freshness == Freshness::Stale {
                    palette.stale
                } else {
                    palette.text
                };
                self.number(
                    surface,
                    &card.value,
                    display,
                    rect(x + 10.0, ring_y - 26.0, right - 10.0, ring_y + 13.0),
                    value_color,
                );
                surface.text(
                    card.caption,
                    &self.caption,
                    rect(x + 6.0, ring_y + 11.0, right - 6.0, ring_y + 28.0),
                    palette.secondary,
                );
                let reset = ring_y + 54.0;
                surface.text(
                    local(locale, "До сброса", "Resets in"),
                    &self.caption,
                    rect(x, reset, right, reset + 17.0),
                    palette.secondary,
                );
                self.number(
                    surface,
                    &card.countdown,
                    &self.countdown,
                    rect(x + 4.0, reset + 16.0, right - 4.0, reset + 36.0),
                    palette.text,
                );
                surface.text(
                    &card.date,
                    &self.caption,
                    rect(x + 4.0, reset + 34.0, right - 4.0, reset + 51.0),
                    palette.secondary,
                );
                if !compact {
                    let inset = dashboard.card_padding;
                    self.draw_analytics(
                        surface,
                        dashboard,
                        &frame,
                        index,
                        summary.as_ref(),
                        rect(x + inset, reset + 54.0, right - inset, card_bottom - 4.0),
                    );
                }
            }
            if !compact {
                let top = card_bottom + 12.0;
                let bounds = rect(padding, top, width - padding, top + 44.0);
                if let Some(summary) = &summary {
                    self.draw_insight(surface, dashboard, &frame, summary, bounds);
                }
                if let Some(note) = frame.pace_note() {
                    let inset = dashboard.card_padding;
                    let title = if summary.is_some() {
                        INSIGHT_TITLE_WIDTH
                    } else {
                        0.0
                    };
                    surface.text(
                        &note,
                        &self.footer,
                        rect(
                            bounds.left + inset + title,
                            top + INSIGHT_HEADER_TOP,
                            bounds.right - inset,
                            top + INSIGHT_HEADER_BOTTOM,
                        ),
                        palette.secondary,
                    );
                }
                if frame.options.show_weekly_budget {
                    self.draw_budget(
                        surface,
                        dashboard,
                        &frame,
                        rect(padding, top + 56.0, width - padding, top + 116.0),
                    );
                }
            }
            if let Some(sub) = frame.subscription {
                let top = if compact { 280.0 } else { 526.0 };
                self.draw_subscription(
                    surface,
                    dashboard,
                    &frame,
                    sub,
                    rect(padding, top, width - padding, top + 124.0),
                );
            }
            self.draw_footer(surface, &frame, padding, width, height);
        }
        Ok(())
    }

    fn number(
        &self,
        surface: &Surface,
        value: &str,
        format: &IDWriteTextFormat,
        bounds: D2D_RECT_F,
        ink: Rgb,
    ) {
        let text: Vec<_> = value.encode_utf16().collect();
        // SAFETY: Layout, typography, and the brush remain live through the synchronous draw.
        unsafe {
            if let Ok(layout) = self.write.CreateTextLayout(
                &text,
                format,
                bounds.right - bounds.left,
                bounds.bottom - bounds.top,
            ) && layout
                .SetTypography(
                    &self.tabular,
                    DWRITE_TEXT_RANGE {
                        startPosition: 0,
                        length: text.len() as u32,
                    },
                )
                .is_ok()
            {
                surface.brush.SetColor(&color(ink));
                surface.target.DrawTextLayout(
                    point(bounds.left, bounds.top),
                    &layout,
                    &surface.brush,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                );
            } else {
                surface.text(value, format, bounds, ink);
            }
        }
    }

    fn draw_subscription(
        &self,
        surface: &Surface,
        dashboard: &Dashboard,
        frame: &Frame<'_>,
        sub: &crate::subscription::View,
        bounds: D2D_RECT_F,
    ) {
        let p = frame.palette;
        let x = bounds.left + dashboard.card_padding;
        let right = bounds.right - dashboard.card_padding;
        let row =
            |offset, height| rect(x, bounds.top + offset, right, bounds.top + offset + height);
        let [title, period, status, remaining, conditions, synced] =
            subscription_rows(frame.locale, sub, frame.view.connection, frame.now);
        // SAFETY: All drawing is synchronous inside the live target's draw pass.
        unsafe {
            surface.panel(bounds, dashboard.card_radius, p);
            surface.text(&title, &self.section, row(5., 23.), p.text);
            surface.text(&period, &self.dashboard_body, row(30., 19.), p.text);
            surface.text(&status, &self.footer, row(49., 16.), p.secondary);
            surface.text(&remaining, &self.dashboard_body, row(66., 18.), p.text);
            surface.text(&conditions, &self.footer, row(87., 15.), p.secondary);
            surface.text(&synced, &self.footer, row(103., 16.), p.secondary);
            if let Some(percent) = sub.elapsed_percent {
                let bottom = bounds.bottom - 3.;
                surface.brush.SetColor(&color(p.track));
                surface
                    .target
                    .FillRectangle(&rect(x, bottom - 2., right, bottom), &surface.brush);
                surface.brush.SetColor(&color(p.accent));
                surface.target.FillRectangle(
                    &rect(
                        x,
                        bottom - 2.,
                        x + (right - x) * f32::from(percent.min(100)) / 100.,
                        bottom,
                    ),
                    &surface.brush,
                );
            }
        }
    }

    fn draw_footer(
        &self,
        surface: &Surface,
        frame: &Frame<'_>,
        padding: f32,
        width: f32,
        height: f32,
    ) {
        let locale = frame.locale;
        let palette = frame.palette;
        let compact = frame.mode == DashboardMode::Compact;
        let top = height - if compact { 49.0 } else { 40.0 };
        // SAFETY: The footer only uses the current target and brush during their draw pass.
        unsafe {
            surface.brush.SetColor(&color(palette.border));
            surface.target.FillRectangle(
                &rect(padding, top, width - padding, top + 1.0),
                &surface.brush,
            );
            let last = frame.view.last_success.map(|time| date_label(time, locale));
            if compact {
                surface.status_dot(point(padding + 3.0, top + 19.0), frame.status_color());
                let status = frame.view.last_success.map_or_else(
                    || frame.status.to_owned(),
                    |time| {
                        let age = frame.now.duration_since(time).unwrap_or_default().as_secs();
                        format!(
                            "{} · {age} {}",
                            frame.status,
                            local(locale, "с назад", "s ago")
                        )
                    },
                );
                surface.text(
                    &status,
                    &self.footer,
                    rect(padding + 12.0, top + 5.0, width - 50.0, top + 33.0),
                    palette.secondary,
                );
                if let Some(history) = frame.history {
                    surface.text(
                        history,
                        &self.footer,
                        rect(padding + 12.0, top + 26.0, width - 50.0, top + 45.0),
                        palette.secondary,
                    );
                }
            } else {
                let source = if let Some(snapshot) = frame.view.snapshot {
                    snapshot.source
                } else {
                    "App Server"
                };
                let source = match source {
                    "codex-app-server" => "App Server",
                    "mock" => local(locale, "Демонстрационные данные", "Demo data"),
                    other => other,
                };
                let status = format!("{source} · {}", frame.status);
                let last = format!(
                    "{} · {}",
                    local(locale, "Обновлено", "Last update"),
                    last.as_deref().unwrap_or("—")
                );
                surface.text(
                    &status,
                    &self.footer,
                    rect(padding, top + 3.0, width - padding, top + 20.0),
                    palette.secondary,
                );
                surface.text(
                    &last,
                    &self.footer,
                    rect(padding, top + 19.0, width - padding, top + 37.0),
                    palette.secondary,
                );
            }
        }
    }
    fn draw_analytics(
        &self,
        surface: &Surface,
        dashboard: &Dashboard,
        frame: &Frame<'_>,
        index: usize,
        summary: Option<&Insight>,
        bounds: D2D_RECT_F,
    ) {
        let locale = frame.locale;
        let palette = frame.palette;
        let kind = WINDOW_KINDS[index];
        let data = frame.analytics.map(|data| &data.windows[index]);
        let pending_reset = frame
            .view
            .snapshot
            .and_then(|snapshot| snapshot.window(kind))
            .is_some_and(|window| window.reset_status(frame.now) == ResetStatus::AwaitingRefresh);
        let row = |top, bottom| {
            rect(
                bounds.left,
                bounds.top + top,
                bounds.right,
                bounds.top + bottom,
            )
        };
        let text = |value: &str, top, bottom, ink| {
            // SAFETY: The caller owns an active draw pass and the text stays valid through DrawText.
            unsafe { surface.text(value, &self.caption, row(top, bottom), ink) }
        };
        if frame.forecasts() {
            let default = WindowAnalytics::default();
            let window = data.filter(|_| !pending_reset).unwrap_or(&default);
            let (label, detail) = if window.confidence == Confidence::Low
                && matches!(
                    window.forecast,
                    Forecast::Safe | Forecast::AtRisk | Forecast::Critical { .. }
                ) {
                (
                    local(locale, "Низкая достоверность", "Low confidence"),
                    String::new(),
                )
            } else {
                match window.forecast {
                    Forecast::Collecting => (
                        local(locale, "Сбор статистики", "Collecting history"),
                        String::new(),
                    ),
                    Forecast::Stable => (
                        local(locale, "Нет заметного расхода", "No significant usage"),
                        String::new(),
                    ),
                    Forecast::Safe => (
                        local(locale, "Хватит до сброса", "On track until reset"),
                        String::new(),
                    ),
                    Forecast::AtRisk => (
                        local(locale, "Возможен дефицит", "May run out early"),
                        String::new(),
                    ),
                    Forecast::Critical { hours } => {
                        let minutes = (hours * 60.0).ceil() as u64;
                        let detail = format!("≈{}", duration_label(minutes, locale));
                        (
                            local(locale, "Может закончиться через", "May run out in"),
                            detail,
                        )
                    }
                    Forecast::Exhausted => (
                        local(locale, "Лимит исчерпан", "Limit exhausted"),
                        String::new(),
                    ),
                    Forecast::Unavailable => (
                        local(locale, "Прогноз недоступен", "Forecast unavailable"),
                        String::new(),
                    ),
                }
            };
            let ink = match (window.forecast, window.confidence) {
                (Forecast::Exhausted, _) => palette.critical,
                (_, Confidence::Low) => palette.secondary,
                (Forecast::Critical { .. }, _) => palette.critical,
                (Forecast::AtRisk, _) => palette.warning,
                (Forecast::Safe, _) => palette.healthy,
                _ => palette.secondary,
            };
            if !critical_in_summary(summary, kind, window.forecast) {
                text(label, 0.0, 15.0, ink);
                text(&detail, 15.0, 29.0, ink);
            }
        }
        if let Some(rate) = data
            .filter(|_| !pending_reset)
            .and_then(|window| window.burn_rate_per_hour)
        {
            let rate = decimal(rate, locale);
            let unit = local(locale, "%/ч", "%/h");
            let label = local(locale, "Расход", "Burn rate");
            text(
                &format!("{label} {rate}{unit}"),
                29.0,
                44.0,
                palette.secondary,
            );
        }
        if frame.pace() {
            match frame.window_pace(index) {
                Ok(Pace::Measured { ratio, band, .. }) => {
                    let label = local(locale, "Темп", "Pace");
                    text(
                        &format!("{label} {}×", decimal(ratio, locale)),
                        44.0,
                        60.0,
                        pace_color(band, palette),
                    );
                }
                Ok(Pace::Collecting) => text(
                    local(locale, "Окно только началось", "Window just started"),
                    44.0,
                    60.0,
                    palette.secondary,
                ),
                _ => {}
            }
        }
        if frame.trends() {
            let period = if index == 0 {
                local(locale, "1 ч", "1 h")
            } else {
                local(locale, "24 ч", "24 h")
            };
            let value = data.and_then(|window| window.trend_drop);
            let chart_bottom = 64.0 + dashboard.chart_height;
            if let Some((snapshot, (_, _, charts))) = frame.analytics.zip(self.charts.as_ref())
                && charts[index].len() >= 2
            {
                let horizon = Policy::for_window(kind).horizon;
                draw_chart(
                    surface,
                    row(64.0, chart_bottom),
                    &charts[index],
                    snapshot.utc - horizon,
                    horizon,
                    palette,
                );
            } else {
                text(
                    frame
                        .history
                        .unwrap_or(local(locale, "Сбор статистики", "Collecting history")),
                    64.0,
                    chart_bottom,
                    palette.secondary,
                );
            }
            let footer = value.map_or_else(
                || period.to_owned(),
                |value| {
                    if value == 0.0 {
                        format!("{period} · 0%")
                    } else {
                        format!("{period} · −{}%", decimal(value, locale))
                    }
                },
            );
            text(
                &footer,
                chart_bottom,
                chart_bottom + 16.0,
                palette.secondary,
            );
        }
    }

    fn draw_insight(
        &self,
        surface: &Surface,
        dashboard: &Dashboard,
        frame: &Frame<'_>,
        result: &Insight,
        bounds: D2D_RECT_F,
    ) {
        let locale = frame.locale;
        let palette = frame.palette;
        let (message, ink) = match *result {
            Insight::Exhausted => (
                local(locale, "Лимит исчерпан", "Limit exhausted").to_owned(),
                palette.exhausted,
            ),
            Insight::Stale => (
                local(locale, "Данные устарели", "Data is stale").to_owned(),
                palette.stale,
            ),
            Insight::Unavailable => {
                let message = if matches!(
                    frame.view.connection,
                    Connection::Online | Connection::Refreshing
                ) && frame.view.freshness == Freshness::Fresh
                {
                    local(
                        locale,
                        "Ждём подтверждения лимитов",
                        "Awaiting confirmed limits",
                    )
                } else {
                    frame.status
                };
                (message.to_owned(), palette.secondary)
            }
            Insight::Partial => (
                local(
                    locale,
                    "Один из лимитов недоступен",
                    "One limit is unavailable",
                )
                .to_owned(),
                palette.secondary,
            ),
            Insight::Critical { kind, minutes } => {
                let limit = match kind {
                    WindowKind::FiveHours => "5H",
                    WindowKind::SevenDays => "7D",
                };
                (
                    format!(
                        "{limit} · {} ≈{}",
                        local(locale, "может закончиться через", "may run out in"),
                        duration_label(minutes, locale)
                    ),
                    palette.critical,
                )
            }
            Insight::Risk => (
                local(
                    locale,
                    "Лимит может закончиться до сброса",
                    "Limit may run out before reset",
                )
                .to_owned(),
                palette.warning,
            ),
            Insight::HighPace => (
                local(locale, "Повышенная скорость расхода", "High usage pace").to_owned(),
                palette.warning,
            ),
            Insight::OnTrack => (
                local(locale, "Лимитов хватит до сброса", "On track until reset").to_owned(),
                palette.healthy,
            ),
            Insight::Collecting => (
                local(
                    locale,
                    "Недостаточно данных для оценки",
                    "Collecting data for an estimate",
                )
                .to_owned(),
                palette.secondary,
            ),
            Insight::Disabled => return,
        };
        let left = bounds.left + dashboard.card_padding;
        let right = bounds.right - dashboard.card_padding;
        let top = bounds.top;
        // SAFETY: All coordinates, text, and colors belong to the current draw pass.
        unsafe {
            surface.panel(bounds, dashboard.card_radius, palette);
            surface.text(
                "Smart Insights",
                &self.section,
                rect(
                    left,
                    top + INSIGHT_HEADER_TOP,
                    left + INSIGHT_TITLE_WIDTH,
                    top + INSIGHT_HEADER_BOTTOM,
                ),
                palette.text,
            );
            surface.text(
                &message,
                &self.dashboard_body,
                rect(left, top + 22.0, right, top + 40.0),
                ink,
            );
        }
    }

    fn draw_budget(
        &self,
        surface: &Surface,
        dashboard: &Dashboard,
        frame: &Frame<'_>,
        bounds: D2D_RECT_F,
    ) {
        let locale = frame.locale;
        let palette = frame.palette;
        let budget = WeeklyBudget::from_view(
            &frame.view,
            frame.analytics.map(|data| &data.windows[1]),
            frame.now,
        );
        let rate = budget.allowance_per_day.map_or_else(
            || "—".into(),
            |rate| {
                format!(
                    "{}{}",
                    decimal(rate, locale),
                    local(locale, "%/сут", "%/day")
                )
            },
        );
        let remaining = budget
            .remaining
            .map_or_else(|| "—".into(), |value| value.to_string());
        let used = budget.remaining.map_or_else(
            || "—".into(),
            |value| format!("{}%", decimal(100.0 - value.percent(), locale)),
        );
        let elapsed = budget.elapsed.map_or_else(
            || "—".into(),
            |value| format!("{}%", decimal(value, locale)),
        );
        let left = bounds.left + dashboard.card_padding;
        let right = bounds.right - dashboard.card_padding;
        let mid = (left + right) / 2.0;
        let top = bounds.top;
        let line = |name, value: &str| format!("{name} · {value}");
        let used_elapsed = format!(
            "{} / {} · {used} / {elapsed}",
            local(locale, "Расход", "Used"),
            local(locale, "время", "elapsed")
        );
        // SAFETY: The native surface, brush, coordinates and strings live through the draw.
        unsafe {
            surface.panel(bounds, dashboard.card_radius, palette);
            surface.text(
                local(locale, "Недельный бюджет", "Weekly budget"),
                &self.section,
                rect(left, top + 5.0, right, top + 23.0),
                palette.text,
            );
            surface.text(
                &line(local(locale, "Осталось", "Remaining"), &remaining),
                &self.footer,
                rect(left, top + 23.0, mid - 4.0, top + 38.0),
                palette.secondary,
            );
            surface.text(
                &line(local(locale, "Допустимо", "Allowance"), &rate),
                &self.footer,
                rect(mid, top + 23.0, right, top + 38.0),
                palette.secondary,
            );
            surface.text(
                &used_elapsed,
                &self.footer,
                rect(left, top + 38.0, mid - 4.0, top + 55.0),
                palette.secondary,
            );
            if frame.pace()
                && let Some((ratio, band)) = budget.pace
            {
                surface.text(
                    &line("Usage Pace", &format!("{}×", decimal(ratio, locale))),
                    &self.footer,
                    rect(mid, top + 38.0, right, top + 55.0),
                    pace_color(band, palette),
                );
            }
        }
    }
    unsafe fn ring(
        &self,
        surface: &Surface,
        dashboard: &Dashboard,
        track: Rgb,
        card: &Card,
        center: Vector2,
    ) -> Result<()> {
        let (x, y) = (center.x, center.y);
        let stroke = dashboard.ring_stroke;
        let radius = (dashboard.ring_diameter - stroke) / 2.0;
        let ellipse = D2D1_ELLIPSE {
            point: center,
            radiusX: radius,
            radiusY: radius,
        };
        // SAFETY: All the interfaces are owned by the UI thread; Arc and ellipse parameters
        // are initialized for the synchronous Direct2D calls.
        unsafe {
            surface.brush.SetColor(&color(track));
            surface
                .target
                .DrawEllipse(&ellipse, &surface.brush, stroke, None);
            surface.brush.SetColor(&color(card.color));
            if card.fraction == 1.0 {
                surface
                    .target
                    .DrawEllipse(&ellipse, &surface.brush, stroke, None);
            } else if card.fraction > 0.0 {
                let angle = card.fraction * TAU;
                let geometry = self.factory.CreatePathGeometry()?;
                let sink = geometry.Open()?;
                sink.BeginFigure(point(x, y - radius), D2D1_FIGURE_BEGIN_HOLLOW);
                sink.AddArc(&D2D1_ARC_SEGMENT {
                    point: point(x + angle.sin() * radius, y - angle.cos() * radius),
                    size: D2D_SIZE_F {
                        width: radius,
                        height: radius,
                    },
                    rotationAngle: 0.0,
                    sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                    arcSize: if card.fraction > 0.5 {
                        D2D1_ARC_SIZE_LARGE
                    } else {
                        D2D1_ARC_SIZE_SMALL
                    },
                });
                sink.EndFigure(D2D1_FIGURE_END_OPEN);
                sink.Close()?;
                surface
                    .target
                    .DrawGeometry(&geometry, &surface.brush, stroke, &self.rounded);
            }
        }
        Ok(())
    }
}

fn decimal(value: f64, locale: &Locale) -> String {
    let text = format!("{value:.1}");
    match locale {
        Locale::Russian => text.replace('.', ","),
        Locale::English => text,
    }
}

fn critical_in_summary(summary: Option<&Insight>, kind: WindowKind, forecast: Forecast) -> bool {
    matches!((summary, forecast), (Some(Insight::Critical { kind: covered, .. }), Forecast::Critical { .. }) if *covered == kind)
}

fn duration_label(minutes: u64, locale: &Locale) -> String {
    let m = local(locale, "мин", "m");
    let h = local(locale, "ч", "h");
    if minutes < 60 {
        format!("{minutes} {m}")
    } else {
        format!("{} {h} {} {m}", minutes / 60, minutes % 60)
    }
}

fn pace_color(band: PaceBand, palette: Palette) -> Rgb {
    match band {
        PaceBand::Economical | PaceBand::Balanced => palette.healthy,
        PaceBand::Elevated => palette.warning,
        PaceBand::High => palette.critical,
    }
}

fn thin_points(points: &[TrendPoint], start: i64, horizon: i64, width: i64) -> Vec<TrendPoint> {
    let column = |point: &TrendPoint| (point.at - start) * width / horizon;
    let mut result = Vec::new();
    let mut first = 0;
    while first < points.len() {
        let mut next = first + 1;
        let mut min = first;
        let mut max = first;
        while next < points.len()
            && points[next].connected
            && !points[next].reset
            && column(&points[next]) == column(&points[first])
        {
            if points[next].remaining.percent() < points[min].remaining.percent() {
                min = next;
            }
            if points[next].remaining.percent() > points[max].remaining.percent() {
                max = next;
            }
            next += 1;
        }
        let mut indexes = [first, min, max, next - 1];
        indexes.sort_unstable();
        for (i, &index) in indexes.iter().enumerate() {
            if i == 0 || index != indexes[i - 1] {
                result.push(points[index]);
            }
        }
        first = next;
    }
    result
}

fn draw_chart(
    surface: &Surface,
    bounds: D2D_RECT_F,
    points: &[TrendPoint],
    start: i64,
    horizon: i64,
    palette: Palette,
) {
    let x = |sample: TrendPoint| {
        bounds.left
            + (bounds.right - bounds.left)
                * ((sample.at - start) as f32 / horizon as f32).clamp(0.0, 1.0)
    };
    let y = |sample: TrendPoint| {
        bounds.bottom - (bounds.bottom - bounds.top) * sample.remaining.fraction() as f32
    };
    // SAFETY: The caller has begun drawing with the surface and its own brush.
    unsafe {
        surface.brush.SetColor(&color(palette.border));
        for y in [bounds.top, bounds.bottom] {
            surface.target.DrawLine(
                point(bounds.left, y),
                point(bounds.right, y),
                &surface.brush,
                1.0,
                None,
            );
        }
        for &sample in points.iter().filter(|sample| sample.reset) {
            surface.target.DrawLine(
                point(x(sample), bounds.top),
                point(x(sample), bounds.bottom),
                &surface.brush,
                1.0,
                None,
            );
        }
        surface.brush.SetColor(&color(palette.accent));
        for pair in points.windows(2).filter(|pair| pair[1].connected) {
            let (before, after) = (pair[0], pair[1]);
            let pivot = point(x(after), y(before));
            surface.target.DrawLine(
                point(x(before), y(before)),
                pivot,
                &surface.brush,
                1.5,
                None,
            );
            surface
                .target
                .DrawLine(pivot, point(x(after), y(after)), &surface.brush, 1.5, None);
        }
    }
}

impl Surface {
    unsafe fn status_dot(&self, center: Vector2, ink: Rgb) {
        // SAFETY: The ellipse and brush are valid throughout the current draw pass.
        unsafe {
            self.brush.SetColor(&color(ink));
            self.target.FillEllipse(
                &D2D1_ELLIPSE {
                    point: center,
                    radiusX: 3.0,
                    radiusY: 3.0,
                },
                &self.brush,
            );
        }
    }

    unsafe fn panel(&self, bounds: D2D_RECT_F, radius: f32, palette: Palette) {
        let shape = rounded(bounds, radius);
        // SAFETY: This brush and target are live throughout the draw pass.
        unsafe {
            self.brush.SetColor(&color(palette.card));
            self.target.FillRoundedRectangle(&shape, &self.brush);
            self.brush.SetColor(&color(palette.border));
            self.target
                .DrawRoundedRectangle(&shape, &self.brush, 1.0, None);
        }
    }

    unsafe fn text(&self, text: &str, format: &IDWriteTextFormat, bounds: D2D_RECT_F, rgb: Rgb) {
        let text: Vec<_> = text.encode_utf16().collect();
        // SAFETY: Text and bounds remain alive during DrawText and the brush belongs to this target.
        unsafe {
            self.brush.SetColor(&color(rgb));
            self.target.DrawText(
                &text,
                format,
                &bounds,
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }
}

fn color(Rgb(r, g, b): Rgb) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: f32::from(r) / 255.0,
        g: f32::from(g) / 255.0,
        b: f32::from(b) / 255.0,
        a: 1.0,
    }
}

fn point(x: f32, y: f32) -> Vector2 {
    Vector2 { x, y }
}

fn rect(left: f32, top: f32, right: f32, bottom: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left,
        top,
        right,
        bottom,
    }
}

fn rounded(rect: D2D_RECT_F, radius: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT {
        rect,
        radiusX: radius,
        radiusY: radius,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::usage::{RemainingPercent, UsageSnapshot};
    use crate::platform::widget::{Memory, Selected, dib_section};
    use std::time::Duration;
    use windows::Win32::Graphics::Gdi::{CreateCompatibleDC, GetPixel};

    #[test]
    fn subscription_copy_distinguishes_period_end_from_cancellation_and_labels_manual_cache() {
        use crate::subscription::{EndDate, State, View};
        let now = EndDate::parse("2030-07-12").unwrap().utc();
        let sub = View {
            enabled: true,
            plan: Some("ChatGPT Plus"),
            state: State::Stale,
            stale: true,
            manual_end: EndDate::parse("2030-07-12"),
            remaining: Some((0, 0)),
            checked_at: Some(now),
            ..Default::default()
        };
        let [title, period, source, remaining, renewal, last] =
            subscription_rows(&Locale::English, &sub, Connection::Offline, now);
        assert!(title.contains("ChatGPT Plus"));
        assert_eq!(period, "Paid period ends 2030-07-12 UTC");
        assert_eq!(source, "Manual · Stale account data");
        assert_eq!(remaining, "Entered period has ended");
        assert_eq!(renewal, "Auto-renew: unknown · Progress: —");
        assert_eq!(last, "Account check: 2030-07-12 00:00 UTC");
        let blank = subscription_rows(&Locale::Russian, &View::default(), Connection::Offline, now);
        assert_eq!(blank[1], "Конец периода неизвестен");
        assert_eq!(blank[2], "Codex недоступен");
    }

    #[test]
    fn native_dc_draws_all_dashboard_modes_in_both_palettes() {
        let tokens = Tokens::load().unwrap();
        let locale = Locale::Russian;
        let mut renderer = Renderer::new(&tokens, &locale).unwrap();
        let utc = 1_800_000_000;
        let now = UNIX_EPOCH + Duration::from_secs(utc as u64);
        let window = |remaining, seconds| LimitWindow {
            remaining: RemainingPercent::new(remaining).unwrap(),
            reset_at_utc: Some(now + Duration::from_secs(seconds)),
        };
        let snapshot = UsageSnapshot {
            short: Some(window(12.0, 8_100)),
            long: Some(window(56.0, 288_000)),
            source: "mock",
            observed_at_utc: now,
            account_scope: None,
        };
        let analytics = AnalyticsSnapshot {
            observed_at: Instant::now(),
            utc,
            windows: [
                (Forecast::Critical { hours: 0.75 }, 12.0, 16.0, 3600),
                (Forecast::Critical { hours: 2.0 }, 56.0, 28.0, 86_400),
            ]
            .map(|(forecast, current, rate, horizon)| WindowAnalytics {
                forecast,
                confidence: Confidence::High,
                burn_rate_per_hour: Some(rate),
                trend_drop: Some(11.0),
                trend: [(0, 12.0), (1, 10.0), (2, 6.0), (3, 5.0), (4, 0.0)]
                    .map(|(index, delta)| TrendPoint {
                        at: utc - horizon + index * horizon / 4,
                        remaining: RemainingPercent::new(current + delta).unwrap(),
                        connected: index > 0 && index != 2,
                        reset: index == 2,
                    })
                    .into(),
                ..Default::default()
            }),
        };
        for palette in [tokens.themes.dark, tokens.themes.light] {
            for mode in [DashboardMode::Compact, DashboardMode::Standard] {
                for card in [false, true] {
                    let sub = crate::subscription::View {
                        enabled: true,
                        plan: Some("ChatGPT Plus"),
                        state: crate::subscription::State::Manual,
                        manual_end: crate::subscription::EndDate::parse("2030-07-12"),
                        remaining: Some((12, 3)),
                        checked_at: Some(now),
                        ..Default::default()
                    };
                    let (width, height) = tokens.dashboard.size_with_subscription(mode, card);
                    // SAFETY: The DC and its selected bitmap are private, 32-bit test resources.
                    let dc = Memory(unsafe { CreateCompatibleDC(None) });
                    assert!(!dc.0.is_invalid());
                    let (bitmap, _) = dib_section(dc.0, width, height).unwrap();
                    let _selected = Selected::new(&dc, bitmap.0).unwrap();
                    renderer
                        .paint_to_dc(
                            dc.0,
                            96,
                            &RECT {
                                left: 0,
                                top: 0,
                                right: width,
                                bottom: height,
                            },
                            &tokens.dashboard,
                            Frame {
                                palette,
                                thresholds: Thresholds::new(40, 15).unwrap(),
                                locale: &locale,
                                view: UsageView {
                                    connection: Connection::Online,
                                    freshness: Freshness::Fresh,
                                    snapshot: Some(&snapshot),
                                    last_success: Some(now),
                                },
                                plan: Some("Plus · демо"),
                                subscription: card.then_some(&sub),
                                status: "Подключено",
                                history: None,
                                mode,
                                options: DashboardConfig::default(),
                                analytics: Some(&analytics),
                                analytics_config: AnalyticsConfig::default(),
                                now,
                            },
                        )
                        .unwrap();
                    let sample = |x, y| {
                        // SAFETY: Coordinates and DC belong to this initialized bitmap.
                        unsafe { GetPixel(dc.0, x, y) }
                    };
                    assert_eq!(sample(8, 51), crate::platform::colorref(palette.window));
                    assert_eq!(sample(35, 110), crate::platform::colorref(palette.card));
                    if card {
                        let top = if mode == DashboardMode::Compact {
                            280
                        } else {
                            526
                        };
                        let bg = crate::platform::colorref(palette.card);
                        // The actual Dashboard entry point must draw the card and all six rows.
                        assert_eq!(sample(22, top + 60), bg);
                        for (start, end) in
                            [(5, 28), (30, 49), (49, 65), (66, 84), (87, 102), (103, 119)]
                        {
                            assert!(
                                (top + start..top + end)
                                    .any(|y| (28..width - 28).any(|x| sample(x, y) != bg))
                            );
                        }
                    }
                    if mode != DashboardMode::Compact {
                        assert_eq!(sample(28, 420), crate::platform::colorref(palette.card));
                        let card = crate::platform::colorref(palette.card);
                        // The 5H forecast appears only in the summary, the 7D forecast still
                        // appears in its card, and the Pace note occupies the heading row.
                        assert!((252..281).all(|y| (40..174).all(|x| sample(x, y) == card)));
                        assert!((252..281).any(|y| (225..355).any(|x| sample(x, y) != card)));
                        assert!((405..422).any(|y| (138..365).any(|x| sample(x, y) != card)));
                        let accent = crate::platform::colorref(palette.accent).0.to_le_bytes();
                        assert!((320..363).any(|line| (30..178).any(|x| {
                            let ink = sample(x, line).0.to_le_bytes();
                            ink[..3]
                                .iter()
                                .zip(accent)
                                .map(|(&actual, expected)| {
                                    (i32::from(actual) - i32::from(expected)).pow(2)
                                })
                                .sum::<i32>()
                                < 70_i32.pow(2)
                        })));
                    }
                }
            }
        }
    }

    #[test]
    fn only_a_critical_forecast_with_a_matching_visible_summary_is_deduplicated() {
        let kind = WindowKind::FiveHours;
        let forecast = Forecast::Critical { hours: 0.5 };
        let summary = Insight::Critical { kind, minutes: 30 };
        assert!(critical_in_summary(Some(&summary), kind, forecast));
        assert!(!critical_in_summary(None, kind, forecast));
        assert!(!critical_in_summary(Some(&Insight::Stale), kind, forecast));
        assert!(!critical_in_summary(
            Some(&summary),
            WindowKind::SevenDays,
            forecast
        ));
        assert!(!critical_in_summary(Some(&summary), kind, Forecast::AtRisk));
    }

    #[test]
    fn pace_note_fits_and_only_names_windows_without_measured_or_collecting_pace() {
        let tokens = Tokens::load().unwrap();
        let utc = 1_800_000_000;
        let now = UNIX_EPOCH + Duration::from_secs(utc as u64);
        let remaining = RemainingPercent::new(50.0).unwrap();
        let limit = LimitWindow {
            remaining,
            reset_at_utc: Some(now + Duration::from_secs(1800)),
        };
        let sample = UsageSnapshot {
            short: Some(limit),
            long: Some(limit),
            observed_at_utc: now,
            source: "mock",
            account_scope: None,
        };
        let points = vec![TrendPoint {
            at: utc,
            remaining,
            connected: true,
            reset: false,
        }];
        let unavailable = || WindowAnalytics {
            trend: points.clone(),
            ..Default::default()
        };
        let analytics = |windows| AnalyticsSnapshot {
            utc,
            observed_at: Instant::now(),
            windows,
        };
        let both_missing_timing = analytics([unavailable(), unavailable()]);
        let measured = Pace::Measured {
            ratio: 1.0,
            band: PaceBand::Balanced,
            elapsed_percent: 50.0,
            used_percent: 50.0,
        };
        let short_measured = analytics([
            WindowAnalytics {
                pace: measured,
                ..Default::default()
            },
            unavailable(),
        ]);
        let both_known = analytics([
            WindowAnalytics {
                pace: measured,
                ..Default::default()
            },
            WindowAnalytics {
                pace: Pace::Collecting,
                ..Default::default()
            },
        ]);
        let data_not_ready = analytics([WindowAnalytics::default(), WindowAnalytics::default()]);
        for locale in [Locale::Russian, Locale::English] {
            let renderer = Renderer::new(&tokens, &locale).unwrap();
            let mut frame = Frame {
                palette: tokens.themes.dark,
                thresholds: Thresholds::new(40, 15).unwrap(),
                locale: &locale,
                view: UsageView {
                    connection: Connection::Online,
                    freshness: Freshness::Fresh,
                    snapshot: Some(&sample),
                    last_success: Some(now),
                },
                plan: None,
                subscription: None,
                status: "",
                history: None,
                mode: DashboardMode::Standard,
                options: DashboardConfig::default(),
                analytics: None,
                analytics_config: AnalyticsConfig::default(),
                now,
            };
            let width = tokens.dashboard.size(frame.mode).0 as f32
                - 2.0 * (tokens.dashboard.padding as f32 + tokens.dashboard.card_padding);
            let fits = |text: &str, format: &IDWriteTextFormat, width: f32| {
                let text: Vec<_> = text.encode_utf16().collect();
                let mut metrics = DWRITE_TEXT_METRICS::default();
                // SAFETY: DirectWrite receives a live buffer and the output reference stays valid.
                unsafe {
                    renderer
                        .write
                        .CreateTextLayout(&text, format, 1024.0, 100.0)
                        .unwrap()
                        .GetMetrics(&mut metrics)
                        .unwrap();
                }
                assert!(
                    metrics.widthIncludingTrailingWhitespace <= width,
                    "{metrics:?}"
                );
                assert!(
                    metrics.height <= INSIGHT_HEADER_BOTTOM - INSIGHT_HEADER_TOP,
                    "{metrics:?}"
                );
            };
            fits("Smart Insights", &renderer.section, INSIGHT_TITLE_WIDTH);
            let note = frame.pace_note().unwrap();
            assert!(note.contains("5H/7D"));
            assert!(note.ends_with(local(&locale, "не хватает данных", "not enough data")));
            fits(&note, &renderer.footer, width - INSIGHT_TITLE_WIDTH);
            frame.analytics = Some(&data_not_ready);
            assert_eq!(frame.pace_note().as_deref(), Some(note.as_str()));

            frame.analytics = Some(&both_missing_timing);
            let timing = frame.pace_note().unwrap();
            assert!(timing.contains("5H/7D"));
            assert!(timing.ends_with(local(
                &locale,
                "границы не подтверждены",
                "window timing unconfirmed"
            )));
            fits(&timing, &renderer.footer, width - INSIGHT_TITLE_WIDTH);
            frame.analytics = Some(&short_measured);
            assert_eq!(frame.window_pace(0), Ok(measured));
            assert!(frame.pace_note().unwrap().contains(" 7D:"));

            frame.analytics = Some(&both_known);
            assert_eq!(frame.window_pace(1), Ok(Pace::Collecting));
            assert_eq!(frame.pace_note(), None);
            frame.view.freshness = Freshness::Stale;
            assert_eq!(frame.window_pace(0), Err(MissingPace::Data));
            assert_eq!(frame.pace_note().as_deref(), Some(note.as_str()));
            frame.options.show_pace = false;
            assert_eq!(frame.pace_note(), None);
        }
    }

    #[test]
    fn chart_thinning_preserves_extrema_resets_and_disconnections() {
        let mut points = [50.0, 62.0, 52.0, 31.0, 44.0, 27.0, 24.0].map(|remaining| TrendPoint {
            at: 0,
            remaining: RemainingPercent::new(remaining).unwrap(),
            connected: true,
            reset: false,
        });
        for (index, point) in points.iter_mut().enumerate() {
            point.at = index as i64;
        }
        points[5].connected = false;
        points[5].reset = true;
        let simplified = thin_points(&points, 0, 60, 2);
        assert_eq!(
            simplified.iter().map(|point| point.at).collect::<Vec<_>>(),
            [0, 1, 3, 4, 5, 6]
        );
        assert!(simplified[4].reset && !simplified[4].connected);
    }

    #[test]
    fn dashboard_uses_the_largest_requested_mode_that_fits() {
        let tokens = Tokens::load().unwrap();
        let work = crate::ui::Rect {
            left: -800,
            top: 0,
            right: 0,
            bottom: 950,
        };
        let mut config = DashboardConfig::default();
        assert_eq!(
            tokens.dashboard.fit(config, work, 144, false),
            Some(DashboardMode::Standard)
        );
        assert_eq!(
            tokens.dashboard.fit(config, work, 192, false),
            Some(DashboardMode::Compact)
        );
        config.adaptive_layout = false;
        assert_eq!(tokens.dashboard.fit(config, work, 192, false), None);
        assert_eq!(tokens.dashboard.size(DashboardMode::Compact), (340, 332));
        assert_eq!(tokens.dashboard.size(DashboardMode::Standard), (400, 560));
    }
}
