use std::{
    ffi::c_void,
    mem::size_of,
    ptr, slice,
    sync::mpsc::TryRecvError,
    time::{Duration, Instant},
};

use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, POINT, RECT, SIZE},
        Graphics::Gdi::*,
        UI::{
            Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON},
            WindowsAndMessaging::*,
        },
    },
    core::{PCWSTR, w},
};

use crate::{
    config::WidgetPosition,
    domain::{
        state::Connection,
        usage::{LimitBand, RemainingPercent},
    },
    ui::{Font, Palette, Rect, Rgb, Widget, fill_length, place_widget, px},
};

use super::{
    Window, colorref,
    mouse_menu::MouseMenu,
    taskbar::{
        Geometry, Hook, Scanner, TASKBAR_CLASS, foreground_is_fullscreen, taskbar_still_in_place,
    },
    value_text, wide,
};

const DEBOUNCE: Duration = Duration::from_millis(100);
const LAYOUT_GRACE: Duration = Duration::from_millis(250);
const INTERVAL: Duration = Duration::from_millis(600);
const MAX_AGE: Duration = Duration::from_millis(1200);
const SAMPLES: i32 = 2;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Hover {
    #[default]
    Idle,
    Waiting(Instant),
    Open(Option<Instant>),
    Blocked,
}

impl Hover {
    pub fn is_open(self) -> bool {
        matches!(self, Self::Open(_))
    }

    pub fn advance(self, now: Instant, over_bar: bool, over_popup: bool) -> Self {
        match self {
            Self::Blocked if over_bar => Self::Blocked,
            Self::Open(_) if over_bar || over_popup => Self::Open(None),
            Self::Open(None) => Self::Open(Some(now)),
            Self::Open(Some(left)) if now.duration_since(left) < Duration::from_millis(250) => self,
            Self::Waiting(entered) if over_bar => {
                if now.duration_since(entered) >= Duration::from_millis(200) {
                    Self::Open(None)
                } else {
                    self
                }
            }
            Self::Idle if over_bar => Self::Waiting(now),
            _ => Self::Idle,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Drawing {
    region: Rect,
    dpi: u32,
    palette: Palette,
    limits: [(Option<RemainingPercent>, LimitBand); 2],
    connection: Connection,
    interaction: Interaction,
}

impl Drawing {
    fn same_surface(self, other: Self) -> bool {
        self.region == other.region && self.dpi == other.dpi
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Interaction {
    Idle,
    Hover,
    Pressed,
}

impl Interaction {
    fn at(region: Rect, x: i32, y: i32, pressed: bool) -> Self {
        if !region.contains_point(x, y) {
            Self::Idle
        } else if pressed {
            Self::Pressed
        } else {
            Self::Hover
        }
    }

    fn opacity(self, widget: &Widget) -> u8 {
        let ratio = match self {
            Self::Idle => 0.0,
            Self::Hover => widget.hover_opacity,
            Self::Pressed => widget.pressed_opacity,
        };
        (ratio.clamp(0.0, 1.0) * 255.0).round() as u8
    }
}

fn pointer(region: Rect) -> Interaction {
    let mut position = POINT::default();
    // SAFETY: This reads input state without capturing or sending any input.
    unsafe {
        if GetCursorPos(&mut position).is_err() || !region.contains_point(position.x, position.y) {
            return Interaction::Idle;
        }
        let primary = if GetSystemMetrics(SM_SWAPBUTTON) == 0 {
            VK_LBUTTON
        } else {
            VK_RBUTTON
        };
        Interaction::at(
            region,
            position.x,
            position.y,
            GetAsyncKeyState(i32::from(primary.0)) < 0,
        )
    }
}

pub(super) struct Overlay {
    pub position: Option<WidgetPosition>,
    window: Window,
    _hooks: [Hook; 2],
    mouse_menu: Option<MouseMenu>,
    scanner: Scanner,
    pending: bool,
    next_scan: Instant,
    changed: Instant,
    layout_deadline: Option<Instant>,
    geometry: Option<(Instant, Geometry)>,
    background: Option<[Rgb; 5]>,
    drawing: Option<Drawing>,
}

impl Overlay {
    pub fn new(owner: HWND, position: Option<WidgetPosition>) -> Option<Self> {
        // SAFETY: This is our private, non-activating window. Layered + transparent forwards
        // mouse input to windows below it, including while Explorer is changing its layout.
        let window = Window(unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW
                    | WS_EX_TOPMOST
                    | WS_EX_NOACTIVATE
                    | WS_EX_LAYERED
                    | WS_EX_TRANSPARENT,
                w!("STATIC"),
                w!("Codex Usage Dual Bar"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                None,
                None,
            )
            .ok()?
        });
        let now = Instant::now();
        Some(Self {
            position,
            window,
            _hooks: Hook::install()?,
            mouse_menu: MouseMenu::install(owner),
            scanner: Scanner::start()?,
            pending: false,
            next_scan: now,
            changed: now,
            layout_deadline: None,
            geometry: None,
            background: None,
            drawing: None,
        })
    }

    pub fn invalidate(&mut self) {
        let now = Instant::now();
        self.changed = now;
        self.next_scan = now + DEBOUNCE;
        self.layout_deadline = None;
        self.geometry = None;
        self.hide();
    }

    pub fn taskbar_changed(&mut self) {
        self.clear_menu_target();
        let now = Instant::now();
        if self.layout_deadline.is_none() {
            self.changed = now;
            self.layout_deadline = Some(now + LAYOUT_GRACE);
        }
        self.next_scan = self.next_scan.min(now + DEBOUNCE);
    }

    pub fn foreground_changed(&mut self) {
        match foreground_is_fullscreen() {
            Some(true) => self.invalidate(),
            None => self.taskbar_changed(),
            Some(false) if self.geometry.is_none() => {
                self.next_scan = self.next_scan.min(Instant::now());
            }
            Some(false) => self.restore_above_taskbar(),
        }
    }

    fn restore_above_taskbar(&self) {
        if self.drawing.is_none() {
            return;
        }
        // SAFETY: Change only our owned window's Z-order, leaving the shell and focus alone.
        unsafe {
            let Ok(taskbar) = FindWindowW(TASKBAR_CLASS, None) else {
                return;
            };
            if !IsWindowVisible(taskbar).as_bool()
                || GetWindowLongPtrW(taskbar, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 == 0
            {
                return;
            }
            let preceding = GetWindow(taskbar, GW_HWNDPREV).unwrap_or(HWND_TOPMOST);
            if preceding != self.window.0 {
                let _ = SetWindowPos(
                    self.window.0,
                    Some(preceding),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
                );
            }
        }
    }

    fn hide(&mut self) {
        self.clear_menu_target();
        self.background = None;
        if self.drawing.take().is_some() {
            // SAFETY: The widget window is still live and belongs to this UI thread.
            unsafe {
                let _ = ShowWindow(self.window.0, SW_HIDE);
            }
        }
    }

    pub fn anchor(&self) -> Option<Rect> {
        if self
            .layout_deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            return None;
        }
        self.geometry
            .as_ref()
            .filter(|(started, _)| started.elapsed() < MAX_AGE)?;
        self.drawing.map(|drawing| drawing.region)
    }

    fn menu_target(&self) -> Option<(Rect, Instant)> {
        if self.layout_deadline.is_some() {
            return None;
        }
        Some((self.anchor()?, self.geometry.as_ref()?.0 + MAX_AGE))
    }

    pub fn has_menu_target(&self, point: POINT) -> bool {
        self.menu_target()
            .is_some_and(|(area, _)| area.contains_point(point.x, point.y))
    }

    pub fn clear_menu_target(&self) {
        if let Some(menu) = &self.mouse_menu {
            menu.set_target(None);
        }
    }

    fn update_menu_target(&self) {
        if let Some(menu) = &self.mouse_menu {
            menu.set_target(self.menu_target());
        }
    }

    pub fn hover_anchor(&self, popup_open: bool) -> Option<Rect> {
        self.drawing.filter(|drawing| {
            drawing.interaction == Interaction::Hover
                || (popup_open && drawing.interaction == Interaction::Pressed)
        })?;
        self.anchor()
    }

    pub fn tick(
        &mut self,
        widget: &Widget,
        font: &Font,
        palette: Palette,
        limits: [(Option<RemainingPercent>, LimitBand); 2],
        connection: Connection,
    ) {
        let now = Instant::now();
        let rechecked = match self.scanner.result() {
            Ok((started, geometry)) => {
                self.pending = false;
                if started >= self.changed
                    && (geometry.is_some() || !self.can_keep_taskbar_position())
                {
                    self.geometry = geometry.map(|geometry| (started, geometry));
                    self.layout_deadline = None;
                    true
                } else {
                    if started < self.changed {
                        self.next_scan = self.next_scan.min(now + DEBOUNCE);
                    }
                    false
                }
            }
            Err(TryRecvError::Disconnected) => {
                self.geometry = None;
                self.hide();
                return;
            }
            Err(TryRecvError::Empty) => false,
        };
        if !self.pending && now >= self.next_scan {
            self.pending = self.scanner.request();
            self.next_scan = now + INTERVAL;
        }
        let geometry_expired = self.geometry.as_ref().is_some_and(|(started, _)| {
            now.duration_since(*started) >= MAX_AGE
                || self.layout_deadline.is_some_and(|deadline| now >= deadline)
        });
        let keep_drawing = geometry_expired && self.can_keep_taskbar_position();
        let candidate = self.geometry.as_ref().and_then(|(_, g)| {
            if geometry_expired && !keep_drawing {
                return None;
            }
            let region = place_widget(
                widget,
                g.dpi,
                g.bar,
                g.group,
                g.tray,
                &g.occupied,
                self.position,
            )?;
            Some(Drawing {
                region,
                dpi: g.dpi,
                palette,
                limits,
                connection,
                interaction: pointer(region),
            })
        });
        if self.drawing == candidate {
            if rechecked || keep_drawing {
                self.restore_above_taskbar();
            }
            self.update_menu_target();
            return;
        }
        let Some(candidate) = candidate else {
            self.hide();
            return;
        };
        let same_surface = self.drawing.is_some_and(|old| old.same_surface(candidate));
        if !same_surface {
            self.hide();
            self.background = taskbar_background(candidate.region);
        }
        if !self
            .background
            .is_some_and(|background| readable(candidate, background))
            || paint(self.window.0, widget, font, candidate).is_none()
        {
            self.hide();
            return;
        }
        if !same_surface {
            // SAFETY: The layered surface is populated and the window does not activate.
            unsafe {
                let _ = ShowWindow(self.window.0, SW_SHOWNOACTIVATE);
            }
        }
        self.drawing = Some(candidate);
        self.restore_above_taskbar();
        self.update_menu_target();
    }

    fn can_keep_taskbar_position(&self) -> bool {
        // Explorer can withhold UI Automation geometry throughout its context menu.
        self.drawing.is_some()
            && self
                .geometry
                .as_ref()
                .is_some_and(|(_, geometry)| taskbar_still_in_place(geometry.bar))
    }
}

struct Screen(HDC);

impl Screen {
    fn acquire() -> Option<Self> {
        // SAFETY: Screen resources are acquired and released on the same UI thread.
        let dc = unsafe { GetDC(None) };
        (!dc.is_invalid()).then_some(Self(dc))
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        // SAFETY: GetDC(None) returned this DC and it is no longer used.
        unsafe {
            ReleaseDC(None, self.0);
        }
    }
}

struct Memory(HDC);

impl Drop for Memory {
    fn drop(&mut self) {
        // SAFETY: The memory DC is ours and all previous selections were restored.
        unsafe {
            let _ = DeleteDC(self.0);
        }
    }
}

struct Object(HGDIOBJ);

impl Drop for Object {
    fn drop(&mut self) {
        // SAFETY: Each private GDI object outlives its selection guard.
        unsafe {
            let _ = DeleteObject(self.0);
        }
    }
}

struct Selected(HDC, HGDIOBJ);

impl Selected {
    fn new(dc: &Memory, object: HGDIOBJ) -> Option<Self> {
        // SAFETY: Callers supply a live DC and keep the selected object alive until restore.
        let previous = unsafe { SelectObject(dc.0, object) };
        (!previous.is_invalid()).then_some(Self(dc.0, previous))
    }
}

impl Drop for Selected {
    fn drop(&mut self) {
        // SAFETY: The previous handle was returned by SelectObject for this still-live DC.
        unsafe {
            SelectObject(self.0, self.1);
        }
    }
}

fn taskbar_background(region: Rect) -> Option<[Rgb; 5]> {
    let screen = Screen::acquire()?;
    // SAFETY: The samples are inside the proposed rectangle. The widget is hidden.
    unsafe {
        let taskbar = FindWindowW(TASKBAR_CLASS, None).ok()?;
        let left = region.left + 2;
        let right = region.right - 3;
        let top = region.top + 2;
        let bottom = region.bottom - 3;
        let mut samples = [Rgb(0, 0, 0); 5];
        for (sample, (x, y)) in samples.iter_mut().zip([
            (left, top),
            (right, top),
            (left, bottom),
            (right, bottom),
            ((left + right) / 2, (top + bottom) / 2),
        ]) {
            if GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) != taskbar {
                return None;
            }
            let raw = GetPixel(screen.0, x, y).0;
            if raw == u32::MAX {
                return None;
            }
            *sample = Rgb(raw as u8, (raw >> 8) as u8, (raw >> 16) as u8);
        }
        Some(samples)
    }
}

fn readable(drawing: Drawing, samples: [Rgb; 5]) -> bool {
    for background in samples {
        if [drawing.palette.text, drawing.palette.secondary]
            .into_iter()
            .any(|color| contrast(background, color) < 4.5)
        {
            return false;
        }
        for (_, band) in drawing.limits {
            let minimum = match band {
                LimitBand::Exhausted | LimitBand::Unknown => 4.5,
                _ => 3.0,
            };
            if contrast(background, drawing.palette.band(band)) < minimum {
                return false;
            }
        }
    }
    true
}

fn contrast(a: Rgb, b: Rgb) -> f64 {
    let channel = |byte: u8| {
        let value = f64::from(byte) / 255.0;
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    let light = |Rgb(red, green, blue)| {
        0.2126 * channel(red) + 0.7152 * channel(green) + 0.0722 * channel(blue) + 0.05
    };
    let (a, b) = (light(a), light(b));
    a.max(b) / a.min(b)
}

fn paint(hwnd: HWND, widget: &Widget, font: &Font, drawing: Drawing) -> Option<()> {
    let screen = Screen::acquire()?;
    let width = drawing.region.width();
    let height = drawing.region.height();
    let palette = drawing.palette;
    let scale = |value| px(value, drawing.dpi) * SAMPLES;
    let sample_width = width * SAMPLES;
    let sample_height = height * SAMPLES;
    let sample_dpi = drawing.dpi * SAMPLES as u32;
    let mut keys = (1..=16).map(|n| Rgb(1, 2, n)).filter(|color| {
        ![
            palette.text,
            palette.secondary,
            palette.track,
            palette.healthy,
            palette.warning,
            palette.critical,
            palette.unknown,
        ]
        .contains(color)
    });
    let key = keys.next()?;
    let shading = keys.next()?;
    let opacity = drawing.interaction.opacity(widget);
    // SAFETY: The DIB is top-down BGRA and exactly sample_width×sample_height×4 bytes. GDI selections
    // are restored before destruction. The layered window copies the pixels synchronously.
    unsafe {
        let dc = Memory(CreateCompatibleDC(Some(screen.0)));
        if dc.0.is_invalid() {
            return None;
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: sample_width,
                biHeight: -sample_height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = ptr::null_mut();
        let dib = Object(
            CreateDIBSection(Some(screen.0), &info, DIB_RGB_COLORS, &mut bits, None, 0)
                .ok()?
                .into(),
        );
        if bits.is_null() {
            return None;
        }
        let _dib_selection = Selected::new(&dc, dib.0)?;
        let _pen_selection = Selected::new(&dc, GetStockObject(NULL_PEN))?;
        let clear = Object(CreateSolidBrush(colorref(key)).into());
        if clear.0.is_invalid() {
            return None;
        }
        FillRect(
            dc.0,
            &RECT {
                left: 0,
                top: 0,
                right: sample_width,
                bottom: sample_height,
            },
            HBRUSH(clear.0.0),
        );
        if opacity > 0 {
            let brush = Object(CreateSolidBrush(colorref(shading)).into());
            if brush.0.is_invalid() {
                return None;
            }
            let _selected = Selected::new(&dc, brush.0)?;
            let diameter = scale(widget.radius * 2);
            let _ = RoundRect(
                dc.0,
                0,
                0,
                sample_width + 1,
                sample_height + 1,
                diameter,
                diameter,
            );
        }
        SetBkMode(dc.0, TRANSPARENT);
        let label_font = widget_font(&dc, font, font.widget_label, sample_dpi)?;
        let value_font = widget_font(&dc, font, font.widget_value, sample_dpi)?;
        for (index, (label, (value, band))) in
            ["5H", "7D"].into_iter().zip(drawing.limits).enumerate()
        {
            let row = 4 + index as i32 * 18;
            let mut title = [b'0' as u16; 2];
            title.copy_from_slice(&label.encode_utf16().collect::<Vec<_>>());
            let mut label_box = RECT {
                left: scale(6),
                top: scale(row),
                right: scale(24),
                bottom: scale(row + 14),
            };
            {
                let _selected = Selected::new(&dc, label_font.0)?;
                SetTextColor(dc.0, colorref(palette.secondary));
                DrawTextW(
                    dc.0,
                    &mut title,
                    &mut label_box,
                    DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
                );
            }
            let digit_color = match band {
                LimitBand::Unknown | LimitBand::Exhausted => palette.band(band),
                _ => palette.text,
            };
            SetTextColor(dc.0, colorref(digit_color));
            let mut text: Vec<_> = value_text(value, drawing.connection)
                .encode_utf16()
                .collect();
            let mut value_box = RECT {
                left: scale(84),
                top: scale(row),
                right: scale(118),
                bottom: scale(row + 14),
            };
            let _selected = Selected::new(&dc, value_font.0)?;
            let mut measured = SIZE::default();
            let small;
            let _small_selection = if GetTextExtentPoint32W(dc.0, &text, &mut measured).as_bool()
                && measured.cx > value_box.right - value_box.left
            {
                small = widget_font(&dc, font, (11.0, font.widget_value.1), sample_dpi)?;
                Some(Selected::new(&dc, small.0)?)
            } else {
                None
            };
            DrawTextW(
                dc.0,
                &mut text,
                &mut value_box,
                DT_SINGLELINE | DT_VCENTER | DT_RIGHT | DT_NOPREFIX,
            );
        }
        let _ = GdiFlush();
        let pixels = slice::from_raw_parts_mut(
            bits.cast::<[u8; 4]>(),
            sample_width as usize * sample_height as usize,
        );
        for (index, (value, band)) in drawing.limits.into_iter().enumerate() {
            let row = 8 + index as i32 * 18;
            let track = Rect {
                left: scale(28),
                top: scale(row),
                right: scale(28 + widget.track_width),
                bottom: scale(row + widget.track_height),
            };
            round_track(pixels, sample_width as usize, track, palette.track);
            let fill = fill_length(track.width() / SAMPLES, value) * SAMPLES;
            round_track(
                pixels,
                sample_width as usize,
                Rect {
                    right: track.left + fill,
                    ..track
                },
                palette.band(band),
            );
        }
        let tint = premultiplied(palette.text, opacity);
        for pixel in &mut *pixels {
            if pixel[..3] == [key.2, key.1, key.0] {
                *pixel = [0; 4];
            } else if pixel[..3] == [shading.2, shading.1, shading.0] {
                *pixel = tint;
            } else {
                pixel[3] = 255;
            }
        }
        // Average premultiplied samples so text edges blend with the taskbar at any color.
        downsample(pixels, sample_width as usize);
        UpdateLayeredWindow(
            hwnd,
            Some(screen.0),
            Some(&POINT {
                x: drawing.region.left,
                y: drawing.region.top,
            }),
            Some(&SIZE {
                cx: width,
                cy: height,
            }),
            Some(dc.0),
            Some(&POINT::default()),
            COLORREF(0),
            Some(&BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            }),
            ULW_ALPHA,
        )
        .ok()?;
        Some(())
    }
}

fn round_track(pixels: &mut [[u8; 4]], stride: usize, rect: Rect, color: Rgb) {
    let radius = f64::from(rect.width().min(rect.height())) / 2.0;
    for y in rect.top..rect.bottom {
        let dy = radius - (f64::from((y - rect.top).min(rect.bottom - 1 - y)) + 0.5);
        for x in rect.left..rect.right {
            let dx = radius - (f64::from((x - rect.left).min(rect.right - 1 - x)) + 0.5);
            if dx.max(0.0).powi(2) + dy.max(0.0).powi(2) <= radius * radius {
                pixels[y as usize * stride + x as usize] = [color.2, color.1, color.0, 255];
            }
        }
    }
}

fn downsample(pixels: &mut [[u8; 4]], stride: usize) {
    for y in 0..pixels.len() / stride / 2 {
        for x in 0..stride / 2 {
            let top = 2 * (y * stride + x);
            let samples = [
                pixels[top],
                pixels[top + 1],
                pixels[top + stride],
                pixels[top + stride + 1],
            ];
            pixels[y * stride + x] = std::array::from_fn(|channel| {
                ((samples
                    .iter()
                    .map(|pixel| u16::from(pixel[channel]))
                    .sum::<u16>()
                    + 2)
                    / 4) as u8
            });
        }
    }
}

fn premultiplied(Rgb(r, g, b): Rgb, opacity: u8) -> [u8; 4] {
    let channel = |value| ((u16::from(value) * u16::from(opacity) + 127) / 255) as u8;
    [channel(b), channel(g), channel(r), opacity]
}

fn widget_font(dc: &Memory, font: &Font, (size, weight): (f32, u16), dpi: u32) -> Option<Object> {
    let create = |family: &str| {
        let family = wide(family);
        // SAFETY: The family is null-terminated and lives through the GDI call.
        let font = unsafe {
            CreateFontW(
                -px(size as i32, dpi),
                0,
                0,
                0,
                i32::from(weight),
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                NONANTIALIASED_QUALITY,
                0,
                PCWSTR(family.as_ptr()),
            )
        };
        (!font.is_invalid()).then_some(Object(font.into()))
    };
    if let Some(preferred) = create(&font.family) {
        let selection = Selected::new(dc, preferred.0)?;
        let mut name = [0; 64];
        // SAFETY: The mutable buffer is bounded and the font remains selected during the call.
        let length = unsafe { GetTextFaceW(dc.0, Some(&mut name)) }.max(0) as usize;
        drop(selection);
        if length > 0
            && String::from_utf16_lossy(&name[..length.min(name.len())]).trim_end_matches('\0')
                == font.family
        {
            return Some(preferred);
        }
    }
    create(&font.fallback)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::Tokens;

    #[test]
    fn hover_waits_and_allows_crossing_to_the_popup() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let waiting = Hover::Idle.advance(start, true, false);
        assert_eq!(waiting.advance(at(199), true, false), waiting);
        assert_eq!(waiting.advance(at(199), false, false), Hover::Idle);
        let open = waiting.advance(at(200), true, false);
        assert!(open.is_open());
        let crossing_gap = open.advance(at(300), false, false);
        assert_eq!(crossing_gap.advance(at(450), false, true), open);
        assert_eq!(crossing_gap.advance(at(550), false, false), Hover::Idle);
        assert_eq!(Hover::Blocked.advance(at(550), true, false), Hover::Blocked);
        assert_eq!(Hover::Blocked.advance(at(550), false, false), Hover::Idle);
    }

    #[test]
    fn downsampling_preserves_transparency_and_antialiases_edges() {
        let ink = [245, 245, 245, 255];
        let clear = [0; 4];
        let mut pixels = [
            clear, ink, ink, ink, clear, clear, ink, ink, clear, clear, ink, ink, clear, clear,
            ink, ink,
        ];
        downsample(&mut pixels, 4);
        assert_eq!(pixels[0], [61, 61, 61, 64]);
        assert_eq!(pixels[1], ink);
        assert_eq!(pixels[4], clear);
        assert_eq!(pixels[5], ink);
    }

    #[test]
    fn rounded_track_covers_the_full_nominal_width_and_height() {
        let mut pixels = [[0; 4]; 104 * 12];
        let track = Rect {
            left: 0,
            top: 0,
            right: 104,
            bottom: 12,
        };
        round_track(&mut pixels, 104, track, Rgb(69, 69, 69));
        round_track(
            &mut pixels,
            104,
            Rect { right: 60, ..track },
            Rgb(84, 199, 139),
        );
        downsample(&mut pixels, 104);
        let center = &pixels[2 * 104..2 * 104 + 52];
        assert!(
            center[..30]
                .iter()
                .all(|pixel| *pixel == [139, 199, 84, 255])
        );
        assert!(center[30..].iter().all(|pixel| *pixel == [69, 69, 69, 255]));
        assert!((0..6).all(|y| pixels[y * 104 + 46] == [69, 69, 69, 255]));
        assert_eq!(pixels[0][3], 0);
    }

    #[test]
    fn interaction_uses_the_configured_alpha_and_half_open_widget_bounds() {
        let widget = Tokens::load().unwrap().widget;
        let view = Rect {
            left: -100,
            top: 5,
            right: 24,
            bottom: 45,
        };
        let state = Interaction::at(view, -100, 5, false);
        assert_eq!(state, Interaction::Hover);
        assert_eq!(
            premultiplied(Rgb(245, 245, 245), state.opacity(&widget)),
            [14, 14, 14, 15]
        );
        assert_eq!(Interaction::at(view, 23, 44, true).opacity(&widget), 26);
        assert_eq!(Interaction::at(view, 24, 44, true), Interaction::Idle);
    }

    #[test]
    fn builds_a_click_through_layered_surface_without_showing_a_window() {
        // SAFETY: The temporary window and associated GDI resources belong to this test thread.
        unsafe {
            let style = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
            let window = Window(
                CreateWindowExW(
                    style,
                    w!("STATIC"),
                    w!("Dual Bar test"),
                    WS_POPUP,
                    0,
                    0,
                    0,
                    0,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap(),
            );
            let tokens = Tokens::load().unwrap();
            for dpi in [96, 120, 144, 192] {
                let size = (px(tokens.widget.width, dpi), px(tokens.widget.height, dpi));
                let drawing = Drawing {
                    region: Rect {
                        left: 0,
                        top: 0,
                        right: size.0,
                        bottom: size.1,
                    },
                    dpi,
                    palette: tokens.themes.dark,
                    limits: [
                        (RemainingPercent::new(100.0), LimitBand::Healthy),
                        (None, LimitBand::Unknown),
                    ],
                    connection: Connection::Online,
                    interaction: Interaction::Hover,
                };
                let updated = Drawing {
                    limits: [
                        (RemainingPercent::new(50.0), LimitBand::Healthy),
                        (None, LimitBand::Unknown),
                    ],
                    interaction: Interaction::Pressed,
                    ..drawing
                };
                assert!(drawing != updated && drawing.same_surface(updated));
                assert!(!drawing.same_surface(Drawing {
                    dpi: dpi + 1,
                    ..updated
                }));
                assert_eq!(
                    paint(window.0, &tokens.widget, &tokens.font, drawing),
                    Some(())
                );
                let mut bounds = RECT::default();
                GetWindowRect(window.0, &mut bounds).unwrap();
                assert_eq!(
                    (bounds.right - bounds.left, bounds.bottom - bounds.top),
                    size
                );
                assert!(!IsWindowVisible(window.0).as_bool());
                assert_eq!(
                    (GetWindowLongPtrW(window.0, GWL_EXSTYLE) as u32) & style.0,
                    style.0
                );
            }
        }
    }
}
