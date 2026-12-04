use std::f32::consts::TAU;
use std::time::{SystemTime, UNIX_EPOCH};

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
    config::Locale,
    domain::{
        state::{Connection, Freshness, UsageView},
        usage::{LimitWindow, ResetStatus, Thresholds},
    },
    ui::{Palette, Popup, Rgb, Tokens},
};

use super::value_text;

pub(super) fn local<'a>(locale: &Locale, ru: &'a str, en: &'a str) -> &'a str {
    match locale {
        Locale::Russian => ru,
        Locale::English => en,
    }
}

fn local_time(time: SystemTime) -> Option<SYSTEMTIME> {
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
                rect(
                    0.5,
                    0.5,
                    popup.width as f32 - 0.5,
                    popup.height as f32 - 0.5,
                ),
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
                let x = 16.0 + index as f32 * 160.0;
                let center = x + 74.0;
                surface.brush.SetColor(&color(palette.card));
                surface.target.FillRoundedRectangle(
                    &rounded(rect(x, 72.0, x + 148.0, 268.0), 8.0),
                    &surface.brush,
                );
                surface.text(
                    card.label,
                    &self.body,
                    rect(x + 6.0, 78.0, x + 142.0, 101.0),
                    palette.text,
                );
                self.ring(surface, popup, palette.track, card, center)?;
                surface.text(
                    &card.value,
                    &self.display,
                    rect(x + 10.0, 132.0, x + 138.0, 171.0),
                    if frame.view.freshness == Freshness::Stale {
                        palette.unknown
                    } else {
                        palette.text
                    },
                );
                surface.text(
                    local(locale, "осталось", "remaining"),
                    &self.caption,
                    rect(x, 169.0, x + 148.0, 186.0),
                    palette.secondary,
                );
                surface.text(
                    local(locale, "До сброса", "Resets in"),
                    &self.caption,
                    rect(x, 212.0, x + 148.0, 229.0),
                    palette.secondary,
                );
                surface.text(
                    &card.countdown,
                    &self.countdown,
                    rect(x + 4.0, 228.0, x + 144.0, 248.0),
                    palette.text,
                );
                surface.text(
                    &card.date,
                    &self.caption,
                    rect(x + 4.0, 246.0, x + 144.0, 263.0),
                    palette.secondary,
                );
            }
            surface.brush.SetColor(&color(palette.border));
            surface
                .target
                .FillRectangle(&rect(16.0, 282.5, 324.0, 283.5), &surface.brush);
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
                    point: point(19.0, 302.0),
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
                rect(28.0, 288.0, 290.0, 316.0),
                palette.secondary,
            );
        }
        Ok(())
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
    Vector2 { X: x, Y: y }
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
