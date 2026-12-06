use std::f32::consts::TAU;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use windows::{
    Win32::{
        Foundation::{FILETIME, HWND, SYSTEMTIME},
        Graphics::{
            Direct2D::{Common::*, *},
            DirectWrite::*,
        },
        System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTimeEx},
    },
    core::{BOOL, PCWSTR, Result, w},
};
use windows_numerics::Vector2;

use crate::{
    analytics::{Confidence, Forecast, Pace, PaceBand, Policy, TrendPoint, WindowAnalytics},
    config::{AnalyticsConfig, Locale},
    domain::{
        state::{Connection, Freshness, UsageView},
        usage::{LimitWindow, ResetStatus, Thresholds, WindowKind},
    },
    history::AnalyticsSnapshot,
    ui::{Palette, Popup, Rgb, Tokens},
};

use super::value_text;

pub(super) fn local<'a>(locale: &Locale, ru: &'a str, en: &'a str) -> &'a str {
    match locale {
        Locale::Russian => ru,
        Locale::English => en,
    }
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
}

impl Card {
    fn new(label: &'static str, limit: Option<LimitWindow>, frame: &Frame<'_>) -> Self {
        let locale = frame.locale;
        let now = frame.now;
        let remaining = limit.map(|limit| limit.remaining);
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
            color: if frame.view.freshness == Freshness::Stale {
                frame.palette.unknown
            } else {
                frame.palette.band(frame.thresholds.classify(remaining))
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
    pub status: &'static str,
    pub history: Option<&'static str>,
    pub expanded: bool,
    pub analytics: Option<&'a AnalyticsSnapshot>,
    pub analytics_config: AnalyticsConfig,
    pub now: SystemTime,
}

struct Surface {
    target: ID2D1HwndRenderTarget,
    brush: ID2D1SolidColorBrush,
}

pub(super) struct Renderer {
    surface: Option<Surface>,
    factory: ID2D1Factory,
    rounded: ID2D1StrokeStyle,
    display: IDWriteTextFormat,
    title: IDWriteTextFormat,
    body: IDWriteTextFormat,
    countdown: IDWriteTextFormat,
    caption: IDWriteTextFormat,
    footer: IDWriteTextFormat,
    charts: Option<(Instant, [Vec<TrendPoint>; 2])>,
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
            let family: Vec<_> = tokens.font.family.encode_utf16().chain(Some(0)).collect();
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
            Ok(Self {
                surface: None,
                factory,
                rounded,
                display: format(tokens.font.display, DWRITE_TEXT_ALIGNMENT_CENTER)?,
                title: format(tokens.font.title, DWRITE_TEXT_ALIGNMENT_LEADING)?,
                body: format(tokens.font.body, DWRITE_TEXT_ALIGNMENT_CENTER)?,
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

    pub fn paint(
        &mut self,
        hwnd: HWND,
        dpi: u32,
        size: (u32, u32),
        popup: &Popup,
        frame: Frame<'_>,
    ) -> Result<()> {
        if frame.analytics_config.mini_charts_enabled
            && let Some(data) = frame.analytics
            && self
                .charts
                .as_ref()
                .is_none_or(|(stamp, _)| *stamp != data.observed_at)
        {
            let width = ((popup.expanded_width - 2 * popup.padding) as f32 - popup.card_gap) / 2.0;
            let series = [WindowKind::FiveHours, WindowKind::SevenDays].map(|kind| {
                let index = usize::from(kind == WindowKind::SevenDays);
                let horizon = Policy::for_window(kind).horizon;
                thin_points(
                    &data.windows[index].trend,
                    data.utc - horizon,
                    horizon,
                    (width - 16.0) as i64,
                )
            });
            self.charts = Some((data.observed_at, series));
        }
        // SAFETY: The caller paints a live window on its UI thread. Resources and geometry stay
        // in this renderer, and each BeginDraw is paired with EndDraw even after a geometry error.
        unsafe {
            if self.surface.is_none() {
                let target = self.factory.CreateHwndRenderTarget(
                    &D2D1_RENDER_TARGET_PROPERTIES {
                        r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                        dpiX: dpi as f32,
                        dpiY: dpi as f32,
                        ..Default::default()
                    },
                    &D2D1_HWND_RENDER_TARGET_PROPERTIES {
                        hwnd,
                        pixelSize: D2D_SIZE_U {
                            width: size.0,
                            height: size.1,
                        },
                        ..Default::default()
                    },
                )?;
                let brush = target.CreateSolidColorBrush(&color(frame.palette.text), None)?;
                self.surface = Some(Surface { target, brush });
            }
            let Some(surface) = &self.surface else {
                return Ok(());
            };
            surface.target.BeginDraw();
            let draw = self.draw(surface, popup, frame);
            let end = surface.target.EndDraw(None, None);
            if end.is_err() {
                self.reset_surface();
            }
            draw.and(end)
        }
    }

    unsafe fn draw(&self, surface: &Surface, popup: &Popup, frame: Frame<'_>) -> Result<()> {
        let palette = frame.palette;
        let locale = frame.locale;
        let (width, height) = popup.size(frame.expanded);
        let width = width as f32;
        let footer_shift = height as f32 - popup.height as f32;
        let padding = popup.padding as f32;
        let card_width = (width - 2.0 * padding - popup.card_gap) / 2.0;
        let card = |label, limit| Card::new(label, limit, &frame);
        let cards = [
            card(
                local(locale, "5-часовой лимит", "5-hour limit"),
                frame.view.snapshot.and_then(|snapshot| snapshot.short),
            ),
            card(
                local(locale, "Недельный лимит", "Weekly limit"),
                frame.view.snapshot.and_then(|snapshot| snapshot.long),
            ),
        ];
        // SAFETY: The render target is inside a draw pass and uses only its own live brush.
        unsafe {
            surface.target.Clear(Some(&color(palette.window)));
            let border = rounded(
                rect(0.5, 0.5, width - 0.5, height as f32 - 0.5),
                popup.radius as f32,
            );
            surface.brush.SetColor(&color(palette.border));
            surface
                .target
                .DrawRoundedRectangle(&border, &surface.brush, 1.0, None);
            surface.text(
                "Codex Usage",
                &self.title,
                rect(16.0, 17.0, 280.0, 43.0),
                palette.text,
            );
            if let Some(plan) = frame.plan {
                surface.text(
                    plan,
                    &self.footer,
                    rect(16.0, 43.0, 280.0, 59.0),
                    palette.secondary,
                );
            }
            for (index, card) in cards.iter().enumerate() {
                let x = padding + index as f32 * (card_width + popup.card_gap);
                let right = x + card_width;
                let center = x + card_width / 2.0;
                surface.brush.SetColor(&color(palette.card));
                surface.target.FillRoundedRectangle(
                    &rounded(
                        rect(x, 72.0, right, if frame.expanded { 408.0 } else { 268.0 }),
                        8.0,
                    ),
                    &surface.brush,
                );
                surface.text(
                    card.label,
                    &self.body,
                    rect(x + 6.0, 78.0, right - 6.0, 101.0),
                    palette.text,
                );
                self.ring(surface, popup, palette.track, card, center)?;
                surface.text(
                    &card.value,
                    &self.display,
                    rect(x + 10.0, 132.0, right - 10.0, 171.0),
                    if frame.view.freshness == Freshness::Stale {
                        palette.unknown
                    } else {
                        palette.text
                    },
                );
                surface.text(
                    local(locale, "осталось", "remaining"),
                    &self.caption,
                    rect(x, 169.0, right, 186.0),
                    palette.secondary,
                );
                surface.text(
                    local(locale, "До сброса", "Resets in"),
                    &self.caption,
                    rect(x, 212.0, right, 229.0),
                    palette.secondary,
                );
                surface.text(
                    &card.countdown,
                    &self.countdown,
                    rect(x + 4.0, 228.0, right - 4.0, 248.0),
                    palette.text,
                );
                surface.text(
                    &card.date,
                    &self.caption,
                    rect(x + 4.0, 246.0, right - 4.0, 263.0),
                    palette.secondary,
                );
                if frame.expanded {
                    self.draw_analytics(
                        surface,
                        popup,
                        &frame,
                        index,
                        rect(x + 8.0, 270.0, right - 8.0, 405.0),
                    );
                }
            }
            if frame.expanded {
                self.draw_budget(
                    surface,
                    &frame,
                    rect(padding, 415.0, width - padding, 465.0),
                );
            }
            surface.brush.SetColor(&color(palette.border));
            surface.target.FillRectangle(
                &rect(
                    padding,
                    282.5 + footer_shift,
                    width - padding,
                    283.5 + footer_shift,
                ),
                &surface.brush,
            );
            let status_color = match (frame.view.connection, frame.view.freshness) {
                (Connection::Online, Freshness::Fresh) => palette.healthy,
                (
                    Connection::Loading | Connection::Refreshing,
                    Freshness::Missing | Freshness::Fresh,
                ) => palette.accent,
                _ => palette.unknown,
            };
            surface.brush.SetColor(&color(status_color));
            surface.target.FillEllipse(
                &D2D1_ELLIPSE {
                    point: point(19.0, 302.0 + footer_shift),
                    radiusX: 3.0,
                    radiusY: 3.0,
                },
                &surface.brush,
            );
            let status = frame.status;
            let update = frame.view.snapshot.map_or_else(
                || status.to_owned(),
                |snapshot| {
                    let age = frame
                        .now
                        .duration_since(snapshot.observed_at_utc)
                        .unwrap_or_default()
                        .as_secs();
                    match locale {
                        Locale::Russian => format!("{status} · {age} с назад"),
                        Locale::English => format!("{status} · {age} s ago"),
                    }
                },
            );
            surface.text(
                &update,
                &self.footer,
                rect(
                    28.0,
                    288.0 + footer_shift,
                    width - 50.0,
                    316.0 + footer_shift,
                ),
                palette.secondary,
            );
            if let Some(history) = frame.history {
                surface.text(
                    history,
                    &self.footer,
                    rect(
                        28.0,
                        309.0 + footer_shift,
                        width - 50.0,
                        328.0 + footer_shift,
                    ),
                    palette.secondary,
                );
            }
        }
        Ok(())
    }

    fn draw_analytics(
        &self,
        surface: &Surface,
        popup: &Popup,
        frame: &Frame<'_>,
        index: usize,
        bounds: D2D_RECT_F,
    ) {
        let locale = frame.locale;
        let palette = frame.palette;
        let kind = if index == 0 {
            WindowKind::FiveHours
        } else {
            WindowKind::SevenDays
        };
        let data = frame.analytics.map(|data| &data.windows[index]);
        let pending_reset = frame
            .view
            .snapshot
            .and_then(|snapshot| snapshot.window(kind))
            .is_some_and(|window| window.reset_status(frame.now) == ResetStatus::AwaitingRefresh);
        let row = |top, bottom| rect(bounds.left, top, bounds.right, bottom);
        let text = |value: &str, top, bottom, ink| {
            // SAFETY: The caller owns an active draw pass and the text stays valid through DrawText.
            unsafe { surface.text(value, &self.caption, row(top, bottom), ink) }
        };
        if frame.analytics_config.forecast_enabled {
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
                        let h = local(locale, "ч", "h");
                        let m = local(locale, "мин", "m");
                        let detail = if minutes < 60 {
                            format!("≈{minutes} {m}")
                        } else {
                            format!("≈{} {h} {} {m}", minutes / 60, minutes % 60)
                        };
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
            text(label, 270.0, 287.0, ink);
            text(&detail, 287.0, 301.0, ink);
        }
        if let Some(rate) = data
            .filter(|_| !pending_reset)
            .and_then(|window| window.burn_rate_per_hour)
        {
            let rate = decimal(rate, locale);
            let unit = local(locale, "п.п./ч", "pp/h");
            let label = local(locale, "Расход", "Burn rate");
            text(
                &format!("{label} {rate} {unit}"),
                302.0,
                319.0,
                palette.secondary,
            );
        }
        if frame.analytics_config.pace_enabled {
            let (pace, ink) = match data.filter(|_| !pending_reset).map(|window| window.pace) {
                Some(Pace::Measured { ratio, band, .. }) => {
                    let label = local(locale, "Темп", "Pace");
                    (
                        format!("{label} {}×", decimal(ratio, locale)),
                        pace_color(band, palette),
                    )
                }
                Some(Pace::Collecting) => (
                    local(locale, "Окно только началось", "Window just started").into(),
                    palette.secondary,
                ),
                _ => (
                    local(locale, "Темп недоступен", "Pace unavailable").into(),
                    palette.secondary,
                ),
            };
            text(&pace, 320.0, 337.0, ink);
        }
        if frame.analytics_config.mini_charts_enabled {
            let period = if index == 0 {
                local(locale, "1 ч", "1 h")
            } else {
                local(locale, "24 ч", "24 h")
            };
            let value = data.and_then(|window| window.trend_drop);
            if let Some((snapshot, (_, charts))) = frame.analytics.zip(self.charts.as_ref())
                && charts[index].len() >= 2
            {
                let horizon = Policy::for_window(kind).horizon;
                draw_chart(
                    surface,
                    row(344.0, 344.0 + popup.chart_height),
                    &charts[index],
                    snapshot.utc - horizon,
                    horizon,
                    palette,
                );
            } else {
                text(
                    local(locale, "Сбор статистики", "Collecting history"),
                    344.0,
                    344.0 + popup.chart_height,
                    palette.secondary,
                );
            }
            let unit = local(locale, "п.п.", "pp");
            let footer = value.map_or_else(
                || period.to_owned(),
                |value| {
                    if value == 0.0 {
                        format!("{period} · 0 {unit}")
                    } else {
                        format!("{period} · −{} {unit}", decimal(value, locale))
                    }
                },
            );
            text(&footer, 389.0, 405.0, palette.secondary);
        }
    }

    fn draw_budget(&self, surface: &Surface, frame: &Frame<'_>, bounds: D2D_RECT_F) {
        let locale = frame.locale;
        let palette = frame.palette;
        let budget = frame
            .analytics
            .filter(|_| {
                frame
                    .view
                    .snapshot
                    .and_then(|sample| sample.long)
                    .is_some_and(|window| {
                        matches!(window.reset_status(frame.now), ResetStatus::Remaining(_))
                    })
            })
            .map(|data| &data.windows[1]);
        let label = local(locale, "Недельный бюджет", "Weekly budget");
        let rate = budget.and_then(|data| data.budget_per_day).map_or_else(
            || local(locale, "Бюджет недоступен", "Budget unavailable").into(),
            |rate| {
                format!(
                    "{} {}",
                    decimal(rate, locale),
                    local(locale, "п.п./сутки", "pp/day")
                )
            },
        );
        let (summary, summary_color) = match budget
            .filter(|_| frame.analytics_config.pace_enabled)
            .map(|data| data.pace)
        {
            Some(Pace::Measured {
                elapsed_percent,
                used_percent,
                band,
                ..
            }) => {
                let description = match band {
                    PaceBand::Economical => local(locale, "Экономный темп", "Economical pace"),
                    PaceBand::Balanced => local(locale, "Сбалансированный темп", "Balanced pace"),
                    PaceBand::Elevated => local(locale, "Повышенный темп", "Elevated pace"),
                    PaceBand::High => local(locale, "Высокий темп", "High pace"),
                };
                let elapsed = local(locale, "Прошло", "Elapsed");
                let used = local(locale, "расход", "used");
                (
                    format!(
                        "{elapsed} {}% · {used} {}% · {description}",
                        decimal(elapsed_percent, locale),
                        decimal(used_percent, locale)
                    ),
                    pace_color(band, palette),
                )
            }
            _ => (String::new(), palette.secondary),
        };
        // SAFETY: The surface and brush belong to the caller's active Direct2D draw pass.
        unsafe {
            surface.brush.SetColor(&color(palette.card));
            surface
                .target
                .FillRoundedRectangle(&rounded(bounds, 8.0), &surface.brush);
            surface.text(
                label,
                &self.footer,
                rect(bounds.left + 8.0, 418.0, bounds.right, 436.0),
                palette.text,
            );
            surface.text(
                &rate,
                &self.footer,
                rect(bounds.left + 8.0, 434.0, bounds.right, 449.0),
                palette.secondary,
            );
            surface.text(
                &summary,
                &self.footer,
                rect(bounds.left + 8.0, 448.0, bounds.right, 463.0),
                summary_color,
            );
        }
    }

    unsafe fn ring(
        &self,
        surface: &Surface,
        popup: &Popup,
        track: Rgb,
        card: &Card,
        x: f32,
    ) -> Result<()> {
        let y = 158.0;
        let stroke = popup.ring_stroke;
        let radius = (popup.ring_diameter - stroke) / 2.0;
        let ellipse = D2D1_ELLIPSE {
            point: point(x, y),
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
    use crate::domain::usage::RemainingPercent;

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
    fn expanded_popup_uses_compact_dimensions_when_the_scaled_panel_cannot_fit() {
        let tokens = Tokens::load().unwrap();
        let work = crate::ui::Rect {
            left: -800,
            top: 0,
            right: 0,
            bottom: 950,
        };
        assert!(tokens.popup.expanded_fits(work, 144));
        assert!(!tokens.popup.expanded_fits(work, 192));
        assert_eq!(tokens.popup.size(false), (340, 332));
        assert_eq!(tokens.popup.size(true), (380, 520));
    }
}
