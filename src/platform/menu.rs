use std::{
    cell::{Cell, RefCell},
    mem::size_of,
    panic::{AssertUnwindSafe, catch_unwind},
};

pub(super) mod native;

use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::{DRAWITEMSTRUCT, ODS_FOCUS, ODS_SELECTED, WM_MOUSELEAVE},
            HiDpi::GetDpiForWindow,
            Input::KeyboardAndMouse::{
                GetFocus, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_DOWN, VK_END,
                VK_ESCAPE, VK_HOME, VK_RETURN, VK_UP,
            },
            WindowsAndMessaging::*,
        },
    },
    core::{Error, PCWSTR, Result, w},
};

use crate::{
    config::Locale,
    ui::{Font, Menu, Palette, Rgb, Tokens, px},
};

use super::{
    ABOUT, EXIT, OPEN, REFRESH, SETTINGS, SURFACE_ACTION, Window, colorref, popup::local, wide,
    widget::Object,
};

const CLASS: PCWSTR = w!("CodexUsageMonitor.Menu");
pub(super) const REPOSITORY: usize = 1006;
pub(super) type Entry = (usize, &'static str, &'static str, u16);
pub(super) const ENTRIES: [Entry; 5] = [
    (OPEN, "Открыть", "Open", 0xe8a7),
    (REFRESH, "Обновить", "Refresh", 0xe72c),
    (SETTINGS, "Настройки", "Settings", 0xe713),
    (ABOUT, "О программе", "About", 0xe946),
    (EXIT, "Выход", "Exit", 0xf3b1),
];
const ABOUT_BUTTONS: [Entry; 2] = [
    (
        REPOSITORY,
        "Репозиторий GitHub",
        "GitHub repository",
        0xe8a7,
    ),
    (0, "Закрыть", "Close", 0xe8bb),
];

pub(super) fn register(module: HINSTANCE) -> Result<()> {
    // SAFETY: Registration copies the class record and uses a static name and procedure.
    unsafe {
        let class = WNDCLASSW {
            style: CS_DROPSHADOW,
            lpfnWndProc: Some(window_proc),
            hInstance: module,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: CLASS,
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return Err(Error::from_thread());
        }
        Ok(())
    }
}

pub(super) struct Surface {
    window: Window,
    content: Box<Content>,
}

struct Content {
    owner: HWND,
    about: bool,
    body: Object,
    title: Object,
    icons: Object,
    colors: RefCell<SurfaceColors>,
    border_width: i32,
    focus_width: i32,
    hover: Cell<HWND>,
    rows: Vec<Row>,
    radius: i32,
    gutters: Vec<RECT>,
    row_radius: i32,
    icon_tile: i32,
    icon_radius: i32,
    icon_gap: i32,
    row_inset: i32,
}

struct SurfaceColors {
    palette: Palette,
    background: Object,
    border: Object,
    hover_brush: Object,
    pressed_brush: Object,
    focus_brush: Object,
    icon_brush: Object,
    accent_brush: Object,
}

impl SurfaceColors {
    fn new(tokens: &Tokens, palette: Palette, about: bool) -> Result<Self> {
        let base = if about { palette.window } else { palette.card };
        let interaction = |opacity| {
            if palette.high_contrast {
                palette.accent
            } else {
                tint(base, palette.text, opacity)
            }
        };
        let tile = |ink, opacity| {
            if palette.high_contrast {
                base
            } else {
                tint(base, ink, opacity)
            }
        };
        Ok(Self {
            palette,
            background: brush(base)?,
            border: brush(palette.border)?,
            hover_brush: brush(interaction(tokens.widget.hover_opacity))?,
            pressed_brush: brush(interaction(tokens.widget.pressed_opacity))?,
            focus_brush: brush(palette.accent)?,
            icon_brush: brush(tile(palette.text, tokens.menu.icon_tint))?,
            accent_brush: brush(tile(palette.accent, tokens.menu.accent_tint))?,
        })
    }
}

struct Row {
    hwnd: HWND,
    id: usize,
    label: Vec<u16>,
    icon: u16,
}

fn row_top(menu: &Menu, index: i32) -> i32 {
    menu.padding + index * menu.row_height + i32::from(index >= 3) * (menu.padding + menu.separator)
}

fn origin(point: POINT, work: RECT, width: i32, height: i32, centered: bool) -> POINT {
    let x = if centered {
        work.left + (work.right - work.left - width) / 2
    } else {
        point.x
    };
    let y = if centered {
        work.top + (work.bottom - work.top - height) / 2
    } else if point.y + height > work.bottom {
        point.y - height
    } else {
        point.y
    };
    POINT {
        x: x.clamp(work.left, (work.right - width).max(work.left)),
        y: y.clamp(work.top, (work.bottom - height).max(work.top)),
    }
}

impl Surface {
    pub fn open(
        owner: HWND,
        point: POINT,
        locale: &Locale,
        tokens: &Tokens,
        palette: Palette,
        about: bool,
    ) -> Result<Self> {
        let menu = &tokens.menu;
        let caption = if about {
            local(locale, "О программе", "About")
        } else {
            local(
                locale,
                "Меню Codex Usage Monitor",
                "Codex Usage Monitor menu",
            )
        };
        let caption = wide(caption);
        // SAFETY: Windows and GDI objects are created on the UI thread. The popup is initially
        // hidden. Its boxed content is attached after all controls have been created.
        unsafe {
            let monitor = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if !GetMonitorInfoW(monitor, &mut info).as_bool() {
                return Err(Error::from_thread());
            }
            let module = HINSTANCE(GetModuleHandleW(None)?.0);
            let window = Window(CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                CLASS,
                PCWSTR(caption.as_ptr()),
                WS_POPUP | WS_CLIPCHILDREN,
                point.x,
                point.y,
                1,
                1,
                Some(owner),
                None,
                Some(module),
                None,
            )?);
            let hwnd = window.0;
            let dpi = GetDpiForWindow(hwnd).max(96);
            let p = |dip| px(dip, dpi);
            let padding = if about {
                tokens.dashboard.padding
            } else {
                menu.padding
            };
            let width = p(if about { 360 } else { menu.width });
            let height = p(if about {
                140 + menu.row_height
            } else {
                row_top(menu, ENTRIES.len() as i32) + padding
            });
            let position = origin(point, info.rcWork, width, height, about);
            SetWindowPos(
                hwnd,
                None,
                position.x,
                position.y,
                width,
                height,
                SWP_NOACTIVATE | SWP_NOZORDER,
            )?;
            let radius = p(if about {
                tokens
                    .dashboard
                    .radius(crate::config::DashboardMode::Compact)
            } else {
                menu.radius
            });
            let region = CreateRoundRectRgn(0, 0, width + 1, height + 1, radius * 2, radius * 2);
            if region.is_invalid() {
                return Err(Error::from_thread());
            }
            if SetWindowRgn(hwnd, Some(region), false) == 0 {
                let _ = DeleteObject(region.into());
                return Err(Error::from_thread());
            }

            let body = font(&tokens.font, tokens.font.body, dpi)?;
            let title = font(&tokens.font, tokens.font.title, dpi)?;
            let icons = make_font(w!("Segoe Fluent Icons"), menu.icon_size, 400, dpi)?;
            let mut rows = Vec::new();
            let entries = if about {
                &ABOUT_BUTTONS[..]
            } else {
                &ENTRIES[..]
            };
            for (index, &(id, ru, en, icon)) in entries.iter().enumerate() {
                let mut label = wide(local(locale, ru, en));
                let top = if about {
                    124
                } else {
                    row_top(menu, index as i32)
                };
                let left = if about {
                    padding + index as i32 * 206
                } else {
                    padding
                };
                let right = if about && index == 0 {
                    216
                } else {
                    (if about { 360 } else { menu.width }) - padding
                };
                let button = CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("BUTTON"),
                    PCWSTR(label.as_ptr()),
                    WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
                    p(left),
                    p(top),
                    p(right) - p(left),
                    p(top + menu.row_height) - p(top),
                    Some(hwnd),
                    Some(HMENU(id as *mut _)),
                    Some(module),
                    None,
                )?;
                label.pop();
                rows.push(Row {
                    hwnd: button,
                    id,
                    label,
                    icon,
                });
            }
            let mut labels = Vec::new();
            if about {
                let version = format!(
                    "{} {}",
                    local(locale, "Версия", "Version"),
                    env!("CARGO_PKG_VERSION")
                );
                for (text, y, height) in [
                    ("Codex Usage Monitor", 16, 24),
                    (version.as_str(), 44, 20),
                    (
                        local(
                            locale,
                            "Мониторинг использования Codex и остатков лимитов в Windows.",
                            "Real-time Codex usage and rate limit monitoring for Windows.",
                        ),
                        74,
                        42,
                    ),
                ] {
                    let text = wide(text);
                    let label = CreateWindowExW(
                        WINDOW_EX_STYLE::default(),
                        w!("STATIC"),
                        PCWSTR(text.as_ptr()),
                        WS_CHILD | WS_VISIBLE,
                        p(padding),
                        p(y),
                        width - p(padding * 2),
                        p(y + height) - p(y),
                        Some(hwnd),
                        None,
                        Some(module),
                        None,
                    )?;
                    labels.push(label);
                }
            }
            let gutters = if about {
                vec![RECT {
                    left: p(padding),
                    top: p(116),
                    right: width - p(padding),
                    bottom: p(117),
                }]
            } else {
                let top = row_top(menu, 3) - menu.separator - menu.padding / 2;
                vec![RECT {
                    left: p(menu.padding + menu.row_inset),
                    top: p(top),
                    right: width - p(menu.padding + menu.row_inset),
                    bottom: p(top + menu.separator).max(p(top) + 1),
                }]
            };
            let content = Box::new(Content {
                owner,
                about,
                body,
                title,
                icons,
                rows,
                radius,
                gutters,
                colors: RefCell::new(SurfaceColors::new(tokens, palette, about)?),
                border_width: p(tokens.borders.line).max(1),
                focus_width: p(tokens.borders.focus).max(1),
                hover: Cell::new(HWND::default()),
                row_radius: p(menu.row_radius),
                icon_tile: p(menu.icon_tile),
                icon_radius: p(menu.icon_radius),
                icon_gap: p(menu.icon_gap),
                row_inset: p(menu.row_inset),
            });
            for (index, label) in labels.into_iter().enumerate() {
                let font = if index == 0 {
                    &content.title
                } else {
                    &content.body
                };
                SendMessageW(label, WM_SETFONT, Some(WPARAM(font.0.0 as usize)), None);
            }
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&raw const *content) as isize);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = SetForegroundWindow(hwnd);
            if GetForegroundWindow() == hwnd {
                let _ = SetFocus(Some(content.rows[0].hwnd));
            }
            Ok(Self { window, content })
        }
    }

    pub fn hwnd(&self) -> HWND {
        self.window.0
    }

    pub fn is_about(&self) -> bool {
        self.content.about
    }

    pub fn set_palette(&self, tokens: &Tokens, palette: Palette) -> Result<()> {
        if self.content.colors.borrow().palette != palette {
            self.content
                .colors
                .replace(SurfaceColors::new(tokens, palette, self.content.about)?);
            // SAFETY: Invalidation is deferred. This window and its controls belong to the UI thread.
            unsafe {
                let _ = RedrawWindow(
                    Some(self.hwnd()),
                    None,
                    None,
                    RDW_INVALIDATE | RDW_ALLCHILDREN,
                );
            }
        }
        Ok(())
    }

    pub fn filter_message(&self, message: &MSG) -> bool {
        // SAFETY: The message and child HWNDs belong to the UI thread. This runs before
        // dispatch with the surface alive, so synchronous button messages can reach it.
        unsafe {
            if GetAncestor(message.hwnd, GA_ROOT) != self.hwnd() {
                return false;
            }
            let rows = &self.content.rows;
            if message.message == WM_KEYDOWN {
                let focus = GetFocus();
                let current = rows.iter().position(|row| row.hwnd == focus);
                let key = message.wParam.0 as u16;
                let next = match key {
                    key if key == VK_ESCAPE.0 => {
                        self.content.post(self.hwnd(), 0);
                        return true;
                    }
                    key if key == VK_RETURN.0 => {
                        let row = &rows[current.unwrap_or(0)];
                        SendMessageW(row.hwnd, BM_CLICK, None, None);
                        return true;
                    }
                    key if key == VK_DOWN.0 => Some(current.map_or(0, |i| (i + 1) % rows.len())),
                    key if key == VK_UP.0 => {
                        Some(current.map_or(rows.len() - 1, |i| (i + rows.len() - 1) % rows.len()))
                    }
                    key if key == VK_HOME.0 => Some(0),
                    key if key == VK_END.0 => Some(rows.len() - 1),
                    _ => None,
                };
                if let Some(next) = next {
                    let _ = SetFocus(Some(rows[next].hwnd));
                    return true;
                }
            }
            if message.message == WM_MOUSEMOVE
                && rows.iter().any(|row| row.hwnd == message.hwnd)
                && self.content.hover.get() != message.hwnd
            {
                self.content.set_hover(message.hwnd);
                let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: message.hwnd,
                    dwHoverTime: 0,
                });
            }
            if message.message == WM_MOUSELEAVE && self.content.hover.get() == message.hwnd {
                self.content.set_hover(HWND::default());
            }
            if message.message == WM_RBUTTONUP
                && !self.is_about()
                && rows.iter().any(|row| row.hwnd == message.hwnd)
            {
                SendMessageW(message.hwnd, BM_CLICK, None, None);
                return true;
            }
            IsDialogMessageW(self.hwnd(), message).as_bool()
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        // SAFETY: Detach the pointer on the UI thread before destruction can send messages.
        // Window drops before Content, so the static controls keep their fonts until destroyed.
        unsafe { SetWindowLongPtrW(self.hwnd(), GWLP_USERDATA, 0) };
    }
}

impl Content {
    fn post(&self, hwnd: HWND, command: usize) {
        // SAFETY: This posts a scalar command and HWND identity back to the owning UI thread.
        unsafe {
            let _ = PostMessageW(
                Some(self.owner),
                SURFACE_ACTION,
                WPARAM(command),
                LPARAM(hwnd.0 as isize),
            );
        }
    }

    fn set_hover(&self, hwnd: HWND) {
        let previous = self.hover.replace(hwnd);
        // SAFETY: Non-null handles are live children owned by this surface on the UI thread.
        unsafe {
            for button in [previous, hwnd] {
                if !button.is_invalid() {
                    let _ = InvalidateRect(Some(button), None, false);
                }
            }
        }
    }

    fn paint(&self, hwnd: HWND) {
        let colors = self.colors.borrow();
        // SAFETY: BeginPaint and EndPaint are paired for the current WM_PAINT. The temporary
        // region and all brushes live through the synchronous GDI calls.
        unsafe {
            let mut paint = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut paint);
            let mut bounds = RECT::default();
            if GetClientRect(hwnd, &mut bounds).is_ok() {
                FillRect(dc, &bounds, HBRUSH(colors.background.0.0));
                let region = Object(
                    CreateRoundRectRgn(
                        0,
                        0,
                        bounds.right + 1,
                        bounds.bottom + 1,
                        self.radius * 2,
                        self.radius * 2,
                    )
                    .into(),
                );
                if !region.0.is_invalid() {
                    let _ = FrameRgn(
                        dc,
                        HRGN(region.0.0),
                        HBRUSH(colors.border.0.0),
                        self.border_width,
                        self.border_width,
                    );
                }
                for gutter in &self.gutters {
                    FillRect(dc, gutter, HBRUSH(colors.border.0.0));
                }
            }
            let _ = EndPaint(hwnd, &paint);
        }
    }

    fn draw_row(&self, item: &DRAWITEMSTRUCT, row: &Row) {
        let colors = self.colors.borrow();
        let palette = colors.palette;
        // SAFETY: The DRAWITEM payload and HDC are valid for this message. Changes to the
        // borrowed HDC are saved and restored before returning.
        unsafe {
            let dc = item.hDC;
            let saved = SaveDC(dc);
            if saved == 0 {
                return;
            }
            let pressed = item.itemState.0 & ODS_SELECTED.0 != 0;
            let hovered = self.hover.get() == row.hwnd;
            let focused = item.itemState.0 & ODS_FOCUS.0 != 0;
            let selected = palette.high_contrast && (pressed || hovered);
            FillRect(dc, &item.rcItem, HBRUSH(colors.background.0.0));
            let fill = if pressed {
                Some(&colors.pressed_brush)
            } else if hovered {
                Some(&colors.hover_brush)
            } else if self.about {
                Some(&colors.icon_brush)
            } else {
                None
            };
            if fill.is_some() || focused {
                let shape = rounded_region(item.rcItem, self.row_radius);
                let region = HRGN(shape.0.0);
                if !region.is_invalid() {
                    if let Some(fill) = fill {
                        let _ = FillRgn(dc, region, HBRUSH(fill.0.0));
                    }
                    if focused {
                        let _ = FrameRgn(
                            dc,
                            region,
                            HBRUSH(colors.focus_brush.0.0),
                            self.focus_width,
                            self.focus_width,
                        );
                        if selected {
                            let _ = DrawFocusRect(dc, &item.rcItem);
                        }
                    }
                }
            }
            SetBkMode(dc, TRANSPARENT);
            let mut label = item.rcItem;
            label.left += self.row_inset;
            let icon_top = label.top + (label.bottom - label.top - self.icon_tile) / 2;
            let mut icon = RECT {
                top: icon_top,
                right: label.left + self.icon_tile,
                bottom: icon_top + self.icon_tile,
                ..label
            };
            let primary = row.id == OPEN;
            if !self.about && !palette.high_contrast {
                let tile = rounded_region(icon, self.icon_radius);
                let tile_brush = if primary {
                    &colors.accent_brush
                } else {
                    &colors.icon_brush
                };
                if !tile.0.is_invalid() {
                    let _ = FillRgn(dc, HRGN(tile.0.0), HBRUSH(tile_brush.0.0));
                }
            }
            let icon_color = if selected {
                palette.on_accent
            } else if palette.high_contrast {
                palette.text
            } else if primary || hovered {
                palette.accent
            } else {
                palette.secondary
            };
            SetTextColor(dc, colorref(icon_color));
            let flags = DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX;
            SelectObject(dc, self.icons.0);
            DrawTextW(dc, &mut [row.icon], &mut icon, flags | DT_CENTER);
            label.left = icon.right + self.icon_gap;
            label.right -= self.row_inset;
            SetTextColor(
                dc,
                colorref(if selected {
                    palette.on_accent
                } else {
                    palette.text
                }),
            );
            SelectObject(dc, self.body.0);
            DrawTextW(
                dc,
                &mut row.label.clone(),
                &mut label,
                flags | DT_END_ELLIPSIS,
            );
            let _ = RestoreDC(dc, saved);
        }
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: The boxed content is attached only while alive and USER32 calls this on its
    // owning thread. Commands are posted so they cannot destroy the window during a borrow.
    unsafe {
        let result = catch_unwind(AssertUnwindSafe(|| {
            let content = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Content).as_ref()?;
            match msg {
                WM_CLOSE => content.post(hwnd, 0),
                WM_CANCELMODE | WM_DPICHANGED if !content.about => content.post(hwnd, 0),
                WM_ACTIVATE if !content.about && wp.0 & 0xffff == WA_INACTIVE as usize => {
                    content.post(hwnd, 0);
                }
                WM_COMMAND
                    if wp.0 >> 16 == BN_CLICKED as usize
                        && content
                            .rows
                            .iter()
                            .any(|row| row.hwnd.0 as isize == lp.0 && row.id == wp.0 & 0xffff) =>
                {
                    content.post(hwnd, wp.0 & 0xffff);
                }
                WM_PAINT => content.paint(hwnd),
                WM_DRAWITEM => {
                    let item = (lp.0 as *const DRAWITEMSTRUCT).as_ref()?;
                    let row = content.rows.iter().find(|row| row.hwnd == item.hwndItem)?;
                    content.draw_row(item, row);
                    return Some(LRESULT(1));
                }
                WM_CTLCOLORSTATIC => {
                    let dc = HDC(wp.0 as *mut _);
                    let colors = content.colors.borrow();
                    SetTextColor(dc, colorref(colors.palette.text));
                    SetBkColor(dc, colorref(colors.palette.window));
                    return Some(LRESULT(colors.background.0.0 as isize));
                }
                WM_ERASEBKGND => return Some(LRESULT(1)),
                _ => return None,
            }
            Some(LRESULT(0))
        }));
        match result {
            Ok(Some(value)) => value,
            Ok(None) => DefWindowProcW(hwnd, msg, wp, lp),
            Err(_) => LRESULT(0),
        }
    }
}

fn rounded_region(bounds: RECT, radius: i32) -> Object {
    // SAFETY: The region owns its geometry and Object releases the GDI handle.
    Object(
        unsafe {
            CreateRoundRectRgn(
                bounds.left,
                bounds.top,
                bounds.right,
                bounds.bottom,
                radius * 2,
                radius * 2,
            )
        }
        .into(),
    )
}

fn tint(base: Rgb, overlay: Rgb, amount: f64) -> Rgb {
    let channel = |base: u8, text: u8| {
        f64::from(base)
            .mul_add(1.0 - amount, f64::from(text) * amount)
            .round() as u8
    };
    Rgb(
        channel(base.0, overlay.0),
        channel(base.1, overlay.1),
        channel(base.2, overlay.2),
    )
}

fn brush(color: Rgb) -> Result<Object> {
    // SAFETY: CreateSolidBrush returns an owned brush; Object releases it on the UI thread.
    let brush = unsafe { CreateSolidBrush(colorref(color)) };
    if brush.is_invalid() {
        Err(Error::from_thread())
    } else {
        Ok(Object(brush.into()))
    }
}

fn font(tokens: &Font, style: (f32, u16), dpi: u32) -> Result<Object> {
    let family = wide(&tokens.family);
    let fallback = wide(&tokens.fallback);
    make_font(
        PCWSTR(family.as_ptr()),
        style.0.round() as i32,
        style.1,
        dpi,
    )
    .or_else(|_| {
        make_font(
            PCWSTR(fallback.as_ptr()),
            style.0.round() as i32,
            style.1,
            dpi,
        )
    })
}

fn make_font(family: PCWSTR, size: i32, weight: u16, dpi: u32) -> Result<Object> {
    make_font_with_quality(family, size, weight, dpi, ANTIALIASED_QUALITY)
}

fn make_font_with_quality(
    family: PCWSTR,
    size: i32,
    weight: u16,
    dpi: u32,
    quality: FONT_QUALITY,
) -> Result<Object> {
    // SAFETY: The family is a live NUL-terminated string. Object owns the returned font.
    let font = unsafe {
        CreateFontW(
            -px(size, dpi),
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
            quality,
            0,
            family,
        )
    };
    if font.is_invalid() {
        Err(Error::from_thread())
    } else {
        Ok(Object(font.into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_rows_and_placement_scale_without_crossing_the_work_area() {
        let menu = Tokens::load().unwrap().menu;
        let work = RECT {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1040,
        };
        for dpi in [96, 120, 144, 192] {
            let width = px(menu.width, dpi);
            let height = px(row_top(&menu, 5) + menu.padding, dpi);
            let point = origin(POINT { x: -10, y: 1070 }, work, width, height, false);
            assert_eq!(point.x + width, work.right);
            assert_eq!(point.y + height, work.bottom);
            for index in 0..4 {
                let bottom = px(row_top(&menu, index) + menu.row_height, dpi);
                let next_top = px(row_top(&menu, index + 1), dpi);
                assert_eq!(bottom == next_top, index != 2);
            }
        }
    }

    #[test]
    #[ignore = "requires access to the interactive Windows desktop"]
    fn installed_menu_surface_routes_actions_and_dismissal() {
        // SAFETY: The probe creates only its own windows on its own UI thread. Synthetic
        // messages go directly to those windows and do not inject desktop input.
        unsafe {
            let module = HINSTANCE(GetModuleHandleW(None).unwrap().0);
            register(module).unwrap();
            let owner = Window(
                CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("STATIC"),
                    w!("Codex Usage Monitor test owner"),
                    WS_POPUP,
                    0,
                    0,
                    1,
                    1,
                    None,
                    None,
                    Some(module),
                    None,
                )
                .unwrap(),
            );
            let tokens = Tokens::load().unwrap();
            let open = |about| {
                Surface::open(
                    owner.0,
                    POINT { x: 100, y: 100 },
                    &Locale::Russian,
                    &tokens,
                    tokens.themes.dark,
                    about,
                )
                .unwrap()
            };
            let action = |surface: &Surface, id| {
                let mut message = MSG::default();
                assert!(
                    PeekMessageW(
                        &mut message,
                        Some(owner.0),
                        SURFACE_ACTION,
                        SURFACE_ACTION,
                        PM_REMOVE,
                    )
                    .as_bool()
                );
                assert_eq!(message.wParam.0, id);
                assert_eq!(message.lParam.0, surface.hwnd().0 as isize);
            };
            let menu = open(false);
            SendMessageW(menu.content.rows[3].hwnd, BM_CLICK, None, None);
            action(&menu, ABOUT);
            super::super::mouse_menu::MouseMenu::set_popup(Some(menu.hwnd()));
            let outside = POINT {
                x: GetSystemMetrics(SM_XVIRTUALSCREEN) - 16,
                y: GetSystemMetrics(SM_YVIRTUALSCREEN) - 16,
            };
            for button in [WM_LBUTTONDOWN, WM_RBUTTONDOWN] {
                assert!(!super::super::mouse_menu::handle_button(button, outside));
                let mut cancel = MSG::default();
                assert!(
                    PeekMessageW(
                        &mut cancel,
                        Some(menu.hwnd()),
                        WM_CANCELMODE,
                        WM_CANCELMODE,
                        PM_REMOVE,
                    )
                    .as_bool()
                );
                DispatchMessageW(&cancel);
                action(&menu, 0);
            }
            super::super::mouse_menu::MouseMenu::set_popup(None);
            SendMessageW(
                menu.hwnd(),
                WM_ACTIVATE,
                Some(WPARAM(WA_INACTIVE as usize)),
                None,
            );
            action(&menu, 0);
            assert!(menu.filter_message(&MSG {
                hwnd: menu.content.rows[0].hwnd,
                message: WM_KEYDOWN,
                wParam: WPARAM(VK_ESCAPE.0.into()),
                ..MSG::default()
            }));
            action(&menu, 0);
            drop(menu);
            let about = open(true);
            SendMessageW(about.content.rows[0].hwnd, BM_CLICK, None, None);
            action(&about, REPOSITORY);
            SendMessageW(about.content.rows[1].hwnd, BM_CLICK, None, None);
            action(&about, 0);
        }
    }
}
