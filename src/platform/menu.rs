use std::{
    cell::Cell,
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
    ABOUT, EXIT, OPEN, REFRESH, SETTINGS, SURFACE_ACTION, Window, accent_text, colorref,
    popup::local, settings::Painter, tray::Icon, wide, widget::Object,
};

const CLASS: PCWSTR = w!("CodexUsageMonitor.Menu");
const ABOUT_WIDTH: i32 = 360;
const ABOUT_HEIGHT: i32 = 216;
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
    palette: Palette,
    body: Object,
    about_details: Option<About>,
    icons: Object,
    background: Object,
    border: Object,
    hover_brush: Object,
    pressed_brush: Object,
    focus_brush: Object,
    icon_brush: Object,
    accent_brush: Object,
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

struct About {
    labels: [HWND; 4],
    title_font: Object,
    caption_font: Object,
    icon: Option<Icon>,
    icon_origin: i32,
    icon_top: i32,
    icon_size: i32,
    action_text: Rgb,
    button_radius: i32,
    hover_opacity: f64,
    pressed_opacity: f64,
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
        let window_caption = wide(caption);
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
                PCWSTR(window_caption.as_ptr()),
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
                tokens.popup.padding
            } else {
                menu.padding
            };
            let width = p(if about { ABOUT_WIDTH } else { menu.width });
            let height = p(if about {
                ABOUT_HEIGHT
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
                tokens.popup.radius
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

            let about_font = |(size, weight): (f32, u16)| {
                native::resolve_font(
                    [&tokens.font.widget_family, &tokens.font.fallback],
                    size.round() as i32,
                    weight,
                    dpi,
                    CLEARTYPE_QUALITY,
                )
                .map(|(font, _)| font)
            };
            let body = if about {
                about_font(tokens.font.body)?
            } else {
                font(&tokens.font, tokens.font.body, dpi)?
            };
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
                    173
                } else {
                    row_top(menu, index as i32)
                };
                let left = if about {
                    if index == 0 {
                        padding
                    } else {
                        ABOUT_WIDTH - padding - 88
                    }
                } else {
                    padding
                };
                let right = if about && index == 0 {
                    padding + 150
                } else {
                    (if about { ABOUT_WIDTH } else { menu.width }) - padding
                };
                let row_height = if about { 30 } else { menu.row_height };
                let button = CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("BUTTON"),
                    PCWSTR(label.as_ptr()),
                    WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
                    p(left),
                    p(top),
                    p(right) - p(left),
                    p(top + row_height) - p(top),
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
            let about_details = if about {
                let title_font = about_font(tokens.font.title)?;
                let caption_font = about_font(tokens.font.caption)?;
                let version = format!(
                    "{} {}",
                    local(locale, "Версия", "Version"),
                    env!("CARGO_PKG_VERSION")
                );
                let label = |text: &str, x, y, height| {
                    let text = wide(text);
                    let label = CreateWindowExW(
                        WINDOW_EX_STYLE::default(),
                        w!("STATIC"),
                        PCWSTR(text.as_ptr()),
                        WS_CHILD | WS_VISIBLE,
                        p(x),
                        p(y),
                        width - p(x) - p(padding),
                        p(y + height) - p(y),
                        Some(hwnd),
                        None,
                        Some(module),
                        None,
                    )?;
                    Ok::<_, Error>(label)
                };
                let labels = [
                    label(caption, padding, 8, 20)?,
                    label("Codex Usage Monitor", padding + 52, 53, 22)?,
                    label(&version, padding + 52, 77, 16)?,
                    label(
                        local(
                            locale,
                            "Мониторинг использования Codex и остатков лимитов в Windows.",
                            "Real-time Codex usage and rate limit monitoring for Windows.",
                        ),
                        padding,
                        108,
                        42,
                    )?,
                ];
                let icon_size = p(40);
                let icon = LoadImageW(
                    Some(module),
                    PCWSTR(std::ptr::without_provenance(1)),
                    IMAGE_ICON,
                    icon_size,
                    icon_size,
                    LR_DEFAULTCOLOR,
                )
                .map(|handle| Icon(HICON(handle.0)))
                .ok();
                Some(About {
                    labels,
                    title_font,
                    caption_font,
                    icon,
                    icon_origin: p(padding),
                    icon_top: p(52),
                    icon_size,
                    action_text: accent_text(palette, tokens.themes.light, tokens.themes.dark),
                    button_radius: p(tokens.widget.radius),
                    hover_opacity: tokens.widget.hover_opacity,
                    pressed_opacity: tokens.widget.pressed_opacity,
                })
            } else {
                None
            };
            let gutters = if about {
                [35, 161]
                    .map(|y| RECT {
                        left: 1,
                        top: p(y),
                        right: width - 1,
                        bottom: p(y + 1),
                    })
                    .to_vec()
            } else {
                let top = row_top(menu, 3) - menu.separator - menu.padding / 2;
                vec![RECT {
                    left: p(menu.padding + menu.row_inset),
                    top: p(top),
                    right: width - p(menu.padding + menu.row_inset),
                    bottom: p(top + menu.separator).max(p(top) + 1),
                }]
            };
            let base = if about { palette.window } else { palette.card };
            let content = Box::new(Content {
                owner,
                palette,
                body,
                about_details,
                icons,
                rows,
                radius,
                gutters,
                background: brush(base)?,
                border: brush(palette.border)?,
                hover_brush: brush(tint(base, palette.text, tokens.widget.hover_opacity))?,
                pressed_brush: brush(tint(base, palette.text, tokens.widget.pressed_opacity))?,
                focus_brush: brush(palette.accent)?,
                icon_brush: brush(tint(base, palette.text, menu.icon_tint))?,
                accent_brush: brush(tint(base, palette.accent, menu.accent_tint))?,
                hover: Cell::new(HWND::default()),
                row_radius: p(menu.row_radius),
                icon_tile: p(menu.icon_tile),
                icon_radius: p(menu.icon_radius),
                icon_gap: p(menu.icon_gap),
                row_inset: p(menu.row_inset),
            });
            if let Some(about) = &content.about_details {
                for (label, font) in about.labels.into_iter().zip([
                    &content.body,
                    &about.title_font,
                    &about.caption_font,
                    &content.body,
                ]) {
                    SendMessageW(label, WM_SETFONT, Some(WPARAM(font.0.0 as usize)), None);
                }
                for row in &content.rows {
                    SendMessageW(
                        row.hwnd,
                        WM_SETFONT,
                        Some(WPARAM(content.body.0.0 as usize)),
                        None,
                    );
                }
            }
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&raw const *content) as isize);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = SetForegroundWindow(hwnd);
            if GetForegroundWindow() == hwnd {
                let _ = SetFocus(Some(content.rows[usize::from(about)].hwnd));
            }
            Ok(Self { window, content })
        }
    }

    pub fn hwnd(&self) -> HWND {
        self.window.0
    }

    pub fn is_about(&self) -> bool {
        self.content.about_details.is_some()
    }

    pub fn set_about_palette(&mut self, tokens: &Tokens, palette: Palette) {
        let content = &mut *self.content;
        if let Some(about) = &mut content.about_details
            && content.palette != palette
            && let (Ok(background), Ok(border)) = (brush(palette.window), brush(palette.border))
        {
            about.action_text = accent_text(palette, tokens.themes.light, tokens.themes.dark);
            content.palette = palette;
            content.background = background;
            content.border = border;
            // SAFETY: The palette is fully updated before invalidating the live window.
            unsafe {
                let _ = RedrawWindow(
                    Some(self.window.0),
                    None,
                    None,
                    RDW_INVALIDATE | RDW_ALLCHILDREN,
                );
            }
        }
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
                        let row = &rows[current.unwrap_or(usize::from(self.is_about()))];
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
        // SAFETY: BeginPaint and EndPaint are paired for the current WM_PAINT. The temporary
        // region and all brushes live through the synchronous GDI calls.
        unsafe {
            let mut paint = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut paint);
            let mut bounds = RECT::default();
            if GetClientRect(hwnd, &mut bounds).is_ok() {
                FillRect(dc, &bounds, HBRUSH(self.background.0.0));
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
                    let _ = FrameRgn(dc, HRGN(region.0.0), HBRUSH(self.border.0.0), 1, 1);
                }
                for gutter in &self.gutters {
                    FillRect(dc, gutter, HBRUSH(self.border.0.0));
                }
                if let Some(about) = &self.about_details
                    && let Some(icon) = &about.icon
                {
                    let _ = DrawIconEx(
                        dc,
                        about.icon_origin,
                        about.icon_top,
                        icon.0,
                        about.icon_size,
                        about.icon_size,
                        0,
                        None,
                        DI_NORMAL,
                    );
                }
            }
            let _ = EndPaint(hwnd, &paint);
        }
    }

    fn draw_row(&self, item: &DRAWITEMSTRUCT, row: &Row) {
        if let Some(about) = &self.about_details {
            self.draw_about_button(item, row, about);
            return;
        }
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
            FillRect(dc, &item.rcItem, HBRUSH(self.background.0.0));
            let fill = if pressed {
                Some(&self.pressed_brush)
            } else if hovered {
                Some(&self.hover_brush)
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
                        let _ = FrameRgn(dc, region, HBRUSH(self.focus_brush.0.0), 1, 1);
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
            let tile = rounded_region(icon, self.icon_radius);
            let tile_brush = if primary {
                &self.accent_brush
            } else {
                &self.icon_brush
            };
            if !tile.0.is_invalid() {
                let _ = FillRgn(dc, HRGN(tile.0.0), HBRUSH(tile_brush.0.0));
            }
            let icon_color = if primary || hovered {
                self.palette.accent
            } else {
                self.palette.secondary
            };
            SetTextColor(dc, colorref(icon_color));
            let flags = DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX;
            SelectObject(dc, self.icons.0);
            DrawTextW(dc, &mut [row.icon], &mut icon, flags | DT_CENTER);
            label.left = icon.right + self.icon_gap;
            label.right -= self.row_inset;
            SetTextColor(dc, colorref(self.palette.text));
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

    fn draw_about_button(&self, item: &DRAWITEMSTRUCT, row: &Row, about: &About) {
        let palette = self.palette;
        let primary = row.id == 0;
        let pressed = item.itemState.0 & ODS_SELECTED.0 != 0;
        let focused = item.itemState.0 & ODS_FOCUS.0 != 0;
        let (base, ink) = if primary {
            (palette.accent, about.action_text)
        } else {
            (palette.control, palette.text)
        };
        let fill = if pressed {
            tint(base, ink, about.pressed_opacity)
        } else if self.hover.get() == row.hwnd {
            tint(base, ink, about.hover_opacity)
        } else {
            base
        };
        let border = if primary { fill } else { palette.secondary };
        // SAFETY: WM_DRAWITEM supplies this DC and bounds. Painter restores the DC state.
        unsafe {
            let Some(painter) = Painter::new(item.hDC) else {
                return;
            };
            painter.fill(item.rcItem, palette.window);
            painter.frame(item.rcItem, fill, border, about.button_radius);
            let mut label = item.rcItem;
            let inset = (about.button_radius * 2).max(1);
            let _ = InflateRect(&mut label, -inset, -2);
            painter.text(
                self.body.0,
                ink,
                label,
                row.label.clone(),
                DT_CENTER | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
            );
            if focused {
                let _ = DrawFocusRect(item.hDC, &label);
            }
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
                WM_CANCELMODE | WM_DPICHANGED if content.about_details.is_none() => {
                    content.post(hwnd, 0)
                }
                WM_ACTIVATE
                    if content.about_details.is_none() && wp.0 & 0xffff == WA_INACTIVE as usize =>
                {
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
                    let version = content
                        .about_details
                        .as_ref()
                        .is_some_and(|about| about.labels[2].0 as isize == lp.0);
                    let ink = if version {
                        content.palette.secondary
                    } else {
                        content.palette.text
                    };
                    SetTextColor(dc, colorref(ink));
                    SetBkColor(dc, colorref(content.palette.window));
                    return Some(LRESULT(content.background.0.0 as isize));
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
            let mut about = open(true);
            let details = about.content.about_details.as_ref().unwrap();
            let dpi = GetDpiForWindow(about.hwnd()).max(96);
            for (label, (size, weight)) in
                details
                    .labels
                    .into_iter()
                    .zip([(13, 400), (16, 600), (11, 400), (13, 400)])
            {
                let font = SendMessageW(label, WM_GETFONT, None, None);
                let mut log = LOGFONTW::default();
                assert_eq!(
                    GetObjectW(
                        HGDIOBJ(font.0 as *mut _),
                        size_of::<LOGFONTW>() as i32,
                        Some((&mut log as *mut LOGFONTW).cast())
                    ),
                    size_of::<LOGFONTW>() as i32,
                );
                assert_eq!(
                    (log.lfHeight, log.lfWeight, log.lfQuality),
                    (-px(size, dpi), weight, CLEARTYPE_QUALITY)
                );
            }
            let version = details.labels[2];
            let dc = CreateCompatibleDC(None);
            for palette in [tokens.themes.light, tokens.themes.dark] {
                about.set_about_palette(&tokens, palette);
                SendMessageW(
                    about.hwnd(),
                    WM_CTLCOLORSTATIC,
                    Some(WPARAM(dc.0 as usize)),
                    Some(LPARAM(version.0 as isize)),
                );
                assert_eq!(GetTextColor(dc), colorref(palette.secondary));
                assert_eq!(GetBkColor(dc), colorref(palette.window));
            }
            let _ = DeleteDC(dc);
            SendMessageW(about.content.rows[0].hwnd, BM_CLICK, None, None);
            action(&about, REPOSITORY);
            SendMessageW(about.content.rows[1].hwnd, BM_CLICK, None, None);
            action(&about, 0);
        }
    }
}
