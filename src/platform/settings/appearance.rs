use std::{
    cell::{Cell, RefCell},
    mem::size_of,
    panic::{AssertUnwindSafe, catch_unwind},
};

use windows::{
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        UI::{
            Controls::{
                DRAWITEMSTRUCT, ODS_COMBOBOXEDIT, ODS_FOCUS, ODS_SELECTED, ODT_COMBOBOX,
                SetScrollInfo, ShowScrollBar,
            },
            HiDpi::GetSystemMetricsForDpi,
            Input::KeyboardAndMouse::GetFocus,
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::*,
        },
    },
    core::{Error, Result},
};

use crate::ui::{Font, Palette, Rgb, Tokens, px};

use super::super::{colorref, menu::native::resolve_font, widget::Object};
use super::{APPLY, FORM_HEIGHT, HEIGHT, PANELS, WIDTH, fit_window};

const REVEAL_FOCUSED: u32 = WM_APP + 1;
const SCROLL_AXES: [SCROLLBAR_CONSTANTS; 2] = [SB_HORZ, SB_VERT];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Title,
    Section,
    Body,
    Caption,
    Hint,
    Combo,
    Edit,
    Check,
    Button,
}

pub(super) struct Control {
    pub handle: HWND,
    pub bounds: [i32; 4],
    pub kind: Kind,
}

pub(super) struct Appearance {
    palette: Cell<Palette>,
    dark: Palette,
    light: Palette,
    dpi: Cell<u32>,
    font_tokens: Font,
    fonts: RefCell<[Object; 4]>,
    edit_brush: RefCell<Object>,
    controls: Vec<Control>,
    viewport: HWND,
    pub(super) form: HWND,
    offset: Cell<[i32; 2]>,
    card_radius: i32,
    radius: i32,
}

impl Appearance {
    pub fn new(
        tokens: &Tokens,
        palette: Palette,
        dpi: u32,
        controls: Vec<Control>,
        viewport: HWND,
        form: HWND,
    ) -> Result<Self> {
        Ok(Self {
            palette: Cell::new(palette),
            dark: tokens.themes.dark,
            light: tokens.themes.light,
            dpi: Cell::new(dpi),
            font_tokens: tokens.font.clone(),
            fonts: RefCell::new(fonts(&tokens.font, dpi)?),
            edit_brush: RefCell::new(brush(palette.control)?),
            controls,
            viewport,
            form,
            offset: Cell::new([0; 2]),
            card_radius: tokens.menu.row_radius,
            radius: tokens.widget.radius,
        })
    }

    pub fn attach(&self, hwnd: HWND) -> Result<()> {
        // SAFETY: The boxed appearance outlives the parent and its child windows.
        unsafe {
            for window in [hwnd, self.viewport, self.form] {
                SetWindowLongPtrW(window, GWLP_USERDATA, self as *const Self as isize);
            }
            for control in &self.controls {
                if matches!(
                    control.kind,
                    Kind::Combo | Kind::Edit | Kind::Check | Kind::Button
                ) && !SetWindowSubclass(control.handle, Some(control_proc), 1, hwnd.0 as usize)
                    .as_bool()
                {
                    return Err(Error::from_thread());
                }
            }
        }
        self.caption(hwnd);
        self.layout(hwnd, &self.fonts.borrow())?;
        Ok(())
    }

    pub fn set_palette(&self, hwnd: HWND, palette: Palette) {
        if self.palette.get() != palette
            && let Ok(brush) = brush(palette.control)
        {
            self.edit_brush.replace(brush);
            self.palette.set(palette);
            self.caption(hwnd);
            // SAFETY: Invalidate the window and its child controls on their owning thread.
            unsafe {
                let _ = RedrawWindow(Some(hwnd), None, None, RDW_INVALIDATE | RDW_ALLCHILDREN);
            }
        }
    }

    fn caption(&self, hwnd: HWND) {
        let palette = self.palette.get();
        // SAFETY: DWM copies these attributes synchronously. The sentinel restores system colors.
        unsafe {
            for (attribute, color) in [
                (DWMWA_CAPTION_COLOR, palette.window),
                (DWMWA_TEXT_COLOR, palette.text),
            ] {
                let value = if palette == self.dark || palette == self.light {
                    colorref(color).0
                } else {
                    u32::MAX
                };
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    attribute,
                    (&value as *const u32).cast(),
                    size_of::<u32>() as u32,
                );
            }
        }
    }

    fn layout(&self, hwnd: HWND, fonts: &[Object; 4]) -> Result<()> {
        let dpi = self.dpi.get();
        let mut result = Ok(());
        // SAFETY: Each HWND is a live child. Font handles remain owned by the dialog.
        unsafe {
            let mut client = RECT::default();
            GetClientRect(hwnd, &mut client)?;
            let form_height = px(FORM_HEIGHT, dpi);
            let footer_offset = client.bottom - px(HEIGHT, dpi);
            let viewport_height = (form_height + footer_offset).max(0);
            SetWindowPos(
                self.viewport,
                None,
                0,
                0,
                client.right,
                viewport_height,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )?;
            let vertical_width = GetSystemMetricsForDpi(SM_CXVSCROLL, dpi);
            let horizontal_height = GetSystemMetricsForDpi(SM_CYHSCROLL, dpi);
            let [horizontal, vertical] = scrollbars(
                [client.right, viewport_height],
                [px(WIDTH, dpi), form_height],
                [vertical_width, horizontal_height],
            );
            let _ = ShowScrollBar(self.viewport, SB_HORZ, horizontal);
            let _ = ShowScrollBar(self.viewport, SB_VERT, vertical);
            self.scroll_to(self.offset.get())?;
            for control in &self.controls {
                let mut rect = scaled(control.bounds, dpi);
                if control.bounds[1] >= FORM_HEIGHT {
                    let horizontal_offset = client.right - px(WIDTH, dpi);
                    if control.kind == Kind::Button {
                        let _ = OffsetRect(&mut rect, horizontal_offset, footer_offset);
                    } else {
                        let _ = OffsetRect(&mut rect, 0, footer_offset);
                        rect.right = rect
                            .right
                            .min(px(396, dpi) + horizontal_offset)
                            .max(rect.left);
                    }
                }
                let font = match control.kind {
                    Kind::Title => &fonts[0],
                    Kind::Section => &fonts[1],
                    Kind::Caption | Kind::Hint => &fonts[3],
                    _ => &fonts[2],
                };
                SendMessageW(
                    control.handle,
                    WM_SETFONT,
                    Some(WPARAM(font.0.0 as usize)),
                    None,
                );
                if control.kind == Kind::Combo {
                    for (item, height) in [(usize::MAX, 22), (0, 26)] {
                        SendMessageW(
                            control.handle,
                            CB_SETITEMHEIGHT,
                            Some(WPARAM(item)),
                            Some(LPARAM(px(height, dpi) as isize)),
                        );
                    }
                    rect.bottom = rect.top + px(166, dpi);
                } else if control.kind == Kind::Edit {
                    let _ = InflateRect(&mut rect, -px(8, dpi), -px(5, dpi));
                }
                let moved = SetWindowPos(
                    control.handle,
                    None,
                    rect.left,
                    rect.top,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                result = result.and(moved);
            }
        }
        result
    }

    fn dpi_changed(&self, hwnd: HWND, dpi: u32, suggested: RECT) {
        // SAFETY: USER32 supplied this suggested rectangle for the live dialog.
        unsafe {
            let mut monitor = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let bounds = if GetMonitorInfoW(
                MonitorFromRect(&suggested, MONITOR_DEFAULTTONEAREST),
                &mut monitor,
            )
            .as_bool()
            {
                fit_window(
                    monitor.rcWork,
                    dpi,
                    Some(POINT {
                        x: suggested.left,
                        y: suggested.top,
                    }),
                )
                .unwrap_or(suggested)
            } else {
                suggested
            };
            let _ = SetWindowPos(
                hwnd,
                None,
                bounds.left,
                bounds.top,
                bounds.right - bounds.left,
                bounds.bottom - bounds.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            if let Ok(next) = fonts(&self.font_tokens, dpi) {
                self.dpi.set(dpi);
                let _ = self.layout(hwnd, &next);
                self.fonts.replace(next);
            }
            let _ = RedrawWindow(Some(hwnd), None, None, RDW_INVALIDATE | RDW_ALLCHILDREN);
        }
    }

    fn page(&self) -> Result<[i32; 2]> {
        let mut client = RECT::default();
        // SAFETY: The viewport belongs to the dialog and client is writable.
        unsafe { GetClientRect(self.viewport, &mut client)? };
        Ok([client.right, client.bottom])
    }

    fn scroll_to(&self, requested: [i32; 2]) -> Result<()> {
        let dpi = self.dpi.get();
        let content = [px(WIDTH, dpi), px(FORM_HEIGHT, dpi)];
        let page = self.page()?;
        let offset = std::array::from_fn(|i| requested[i].clamp(0, (content[i] - page[i]).max(0)));
        // SAFETY: The ranges are copied synchronously and the form is a clipped child of the viewport.
        unsafe {
            for (i, bar) in SCROLL_AXES.into_iter().enumerate() {
                SetScrollInfo(
                    self.viewport,
                    bar,
                    &SCROLLINFO {
                        cbSize: size_of::<SCROLLINFO>() as u32,
                        fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
                        nMax: content[i] - 1,
                        nPage: page[i] as u32,
                        nPos: offset[i],
                        ..Default::default()
                    },
                    true,
                );
            }
            SetWindowPos(
                self.form,
                None,
                -offset[0],
                -offset[1],
                content[0],
                content[1],
                SWP_NOZORDER | SWP_NOACTIVATE,
            )?;
        }
        self.offset.set(offset);
        Ok(())
    }

    fn scroll(&self, axis: usize, code: i32) -> Option<()> {
        let mut offset = self.offset.get();
        let line = px(24, self.dpi.get());
        let page = self.page().ok()?[axis];
        let target = match SCROLLBAR_COMMAND(code) {
            SB_LINEUP => offset[axis] - line,
            SB_LINEDOWN => offset[axis] + line,
            SB_PAGEUP => offset[axis] - page,
            SB_PAGEDOWN => offset[axis] + page,
            SB_TOP => 0,
            SB_BOTTOM => i32::MAX,
            SB_THUMBTRACK | SB_THUMBPOSITION => {
                let mut info = SCROLLINFO {
                    cbSize: size_of::<SCROLLINFO>() as u32,
                    fMask: SIF_TRACKPOS,
                    ..Default::default()
                };
                // SAFETY: The viewport is live and thumb information is copied into info.
                unsafe { GetScrollInfo(self.viewport, SCROLL_AXES[axis], &mut info).ok()? };
                info.nTrackPos
            }
            _ => return None,
        };
        offset[axis] = target;
        self.scroll_to(offset).ok()
    }

    fn reveal_focused(&self) -> Option<()> {
        // SAFETY: Read the focus of the current UI thread.
        let focused = unsafe { GetFocus() };
        let control = self
            .controls
            .iter()
            .find(|c| c.handle == focused && c.bounds[1] < FORM_HEIGHT)?;
        let rect = scaled(control.bounds, self.dpi.get());
        let page = self.page().ok()?;
        let old = self.offset.get();
        let offset = [
            visible_offset(old[0], page[0], rect.left, rect.right),
            visible_offset(old[1], page[1], rect.top, rect.bottom),
        ];
        if offset != old {
            self.scroll_to(offset).ok()?;
        }
        Some(())
    }

    fn action_text(&self) -> Rgb {
        let palette = self.palette.get();
        if palette == self.light {
            palette.card
        } else if palette == self.dark {
            palette.window
        } else {
            // SAFETY: GetSysColor reads the live system high-contrast foreground.
            let raw = unsafe { GetSysColor(COLOR_HIGHLIGHTTEXT) };
            Rgb(raw as u8, (raw >> 8) as u8, (raw >> 16) as u8)
        }
    }

    fn paint(&self, hwnd: HWND, dc: HDC) {
        let palette = self.palette.get();
        let dpi = self.dpi.get();
        let mut client = RECT::default();
        // SAFETY: The DC is live for WM_PAINT or WM_PRINTCLIENT and Painter restores its state.
        unsafe {
            if GetClientRect(hwnd, &mut client).is_err() {
                return;
            }
            let Some(painter) = Painter::new(dc) else {
                return;
            };
            painter.fill(client, palette.window);
            if hwnd == self.viewport {
                return;
            }
            if hwnd != self.form {
                let y = client.bottom - (px(HEIGHT, dpi) - px(FORM_HEIGHT, dpi));
                painter.fill(
                    RECT {
                        left: px(16, dpi),
                        top: y,
                        right: client.right - px(16, dpi),
                        bottom: y + px(1, dpi),
                    },
                    palette.border,
                );
                return;
            }
            for bounds in PANELS {
                painter.frame(
                    scaled(bounds, dpi),
                    palette.card,
                    palette.border,
                    px(self.card_radius, dpi),
                );
            }
            let focused = GetFocus();
            for control in self
                .controls
                .iter()
                .filter(|control| control.kind == Kind::Edit)
            {
                let edge = if focused == control.handle {
                    palette.accent
                } else {
                    palette.secondary
                };
                painter.frame(
                    scaled(control.bounds, dpi),
                    palette.control,
                    edge,
                    px(self.radius, dpi),
                );
            }
        }
    }

    fn draw_control(&self, control: &Control, dc: HDC, bounds: RECT) {
        let palette = self.palette.get();
        let dpi = self.dpi.get();
        // SAFETY: The caller supplied this control's live DC and bounds.
        unsafe {
            let Some(painter) = Painter::new(dc) else {
                return;
            };
            let hwnd = control.handle;
            let focused = GetFocus() == hwnd;
            let text = if control.kind == Kind::Combo {
                let selected = SendMessageW(hwnd, CB_GETCURSEL, None, None).0;
                combo_text(hwnd, selected as usize)
            } else {
                let mut text = vec![0; GetWindowTextLengthW(hwnd).max(0) as usize + 1];
                let length = GetWindowTextW(hwnd, &mut text).max(0) as usize;
                text.truncate(length);
                text
            };
            let mut label = bounds;
            let edge = if focused {
                palette.accent
            } else {
                palette.secondary
            };
            let radius = px(self.radius, dpi);
            let body = self.fonts.borrow()[2].0;
            let mut ink = palette.text;
            let mut flags = DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS;
            match control.kind {
                Kind::Combo => {
                    painter.fill(bounds, palette.card);
                    painter.frame(bounds, palette.control, edge, radius);
                    label.left += px(9, dpi);
                    label.right -= px(27, dpi);
                    let x = bounds.right - px(14, dpi);
                    let y = (bounds.top + bounds.bottom) / 2;
                    let half = px(4, dpi);
                    painter.line(
                        palette.text,
                        &[
                            POINT {
                                x: x - half,
                                y: y - half / 2,
                            },
                            POINT { x, y: y + half / 2 },
                            POINT {
                                x: x + half,
                                y: y - half / 2,
                            },
                        ],
                    );
                }
                Kind::Check => {
                    painter.fill(bounds, palette.card);
                    let marked = SendMessageW(hwnd, BM_GETCHECK, None, None).0 == 1;
                    let size = px(14, dpi);
                    let y = (bounds.top + bounds.bottom - size) / 2;
                    let x = bounds.left + px(2, dpi);
                    let mark = RECT {
                        left: x,
                        top: y,
                        right: x + size,
                        bottom: y + size,
                    };
                    let color = if marked {
                        palette.accent
                    } else {
                        palette.control
                    };
                    painter.frame(mark, color, edge, px(3, dpi));
                    if marked {
                        painter.line(
                            self.action_text(),
                            &[
                                POINT {
                                    x: x + px(3, dpi),
                                    y: y + px(7, dpi),
                                },
                                POINT {
                                    x: x + px(6, dpi),
                                    y: y + px(10, dpi),
                                },
                                POINT {
                                    x: x + px(11, dpi),
                                    y: y + px(4, dpi),
                                },
                            ],
                        );
                    }
                    label.left = mark.right + px(7, dpi);
                }
                Kind::Button => {
                    painter.fill(bounds, palette.window);
                    let primary = GetDlgCtrlID(hwnd) == APPLY as i32;
                    let state = SendMessageW(hwnd, BM_GETSTATE, None, None).0;
                    let pressed = state & BST_PUSHED as isize != 0;
                    let fill = if primary {
                        ink = self.action_text();
                        palette.accent
                    } else if pressed {
                        palette.card
                    } else {
                        palette.control
                    };
                    let border = if primary && pressed {
                        ink
                    } else if primary {
                        fill
                    } else {
                        edge
                    };
                    painter.frame(bounds, fill, border, radius);
                    flags |= DT_CENTER;
                }
                _ => return,
            }
            painter.text(body, ink, label, text, flags);
            if focused && control.kind != Kind::Combo {
                let _ = InflateRect(&mut label, -px(2, dpi), -px(3, dpi));
                let _ = DrawFocusRect(dc, &label);
            }
        }
    }

    fn draw_combo_item(&self, item: &DRAWITEMSTRUCT) {
        let palette = self.palette.get();
        // SAFETY: Both the item and its HDC were provided by the native combo box.
        unsafe {
            let Some(painter) = Painter::new(item.hDC) else {
                return;
            };
            let closed = item.itemState.0 & ODS_COMBOBOXEDIT.0 != 0;
            let selected = !closed && item.itemState.0 & ODS_SELECTED.0 != 0;
            let (fill, ink) = if selected {
                (palette.accent, self.action_text())
            } else {
                (palette.control, palette.text)
            };
            painter.fill(item.rcItem, fill);
            let mut label = item.rcItem;
            label.left += px(8, self.dpi.get());
            label.right -= px(4, self.dpi.get());
            painter.text(
                self.fonts.borrow()[2].0,
                ink,
                label,
                combo_text(item.hwndItem, item.itemID as usize),
                DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
            );
            if !closed && item.itemState.0 & ODS_FOCUS.0 != 0 {
                let _ = DrawFocusRect(item.hDC, &item.rcItem);
            }
        }
    }
}

fn fonts(font: &Font, dpi: u32) -> Result<[Object; 4]> {
    let make = |(size, weight): (f32, u16)| {
        resolve_font(
            [&font.widget_family, &font.fallback],
            size.round() as i32,
            weight,
            dpi,
            CLEARTYPE_QUALITY,
        )
        .map(|(font, _)| font)
    };
    Ok([
        make(font.title)?,
        make((font.body.0, font.title.1))?,
        make(font.body)?,
        make(font.caption)?,
    ])
}

fn brush(rgb: Rgb) -> Result<Object> {
    // SAFETY: The returned brush is private and owned by Object.
    let handle = unsafe { CreateSolidBrush(colorref(rgb)) };
    if handle.is_invalid() {
        Err(Error::from_thread())
    } else {
        Ok(Object(handle.into()))
    }
}

fn scaled([x, y, w, h]: [i32; 4], dpi: u32) -> RECT {
    RECT {
        left: px(x, dpi),
        top: px(y, dpi),
        right: px(x + w, dpi),
        bottom: px(y + h, dpi),
    }
}

fn scrollbars(viewport: [i32; 2], content: [i32; 2], bar: [i32; 2]) -> [bool; 2] {
    let vertical = content[1] > viewport[1];
    let horizontal = content[0] > viewport[0] - if vertical { bar[0] } else { 0 };
    [
        horizontal,
        vertical || (horizontal && content[1] > viewport[1] - bar[1]),
    ]
}

fn visible_offset(offset: i32, page: i32, start: i32, end: i32) -> i32 {
    offset.clamp((end - page).min(start), start)
}

unsafe fn combo_text(hwnd: HWND, index: usize) -> Vec<u16> {
    // SAFETY: The combo owns these strings (CBS_HASSTRINGS). Both messages are synchronous.
    unsafe {
        let length = SendMessageW(hwnd, CB_GETLBTEXTLEN, Some(WPARAM(index)), None).0;
        if length < 0 {
            return Vec::new();
        }
        let mut text = vec![0; length as usize + 1];
        let copied = SendMessageW(
            hwnd,
            CB_GETLBTEXT,
            Some(WPARAM(index)),
            Some(LPARAM(text.as_mut_ptr() as isize)),
        )
        .0;
        text.truncate(copied.max(0) as usize);
        text
    }
}

struct Painter(HDC, i32);

impl Painter {
    // SAFETY for all drawing methods: The caller keeps the DC alive. Drop restores its state.
    unsafe fn new(dc: HDC) -> Option<Self> {
        let saved = unsafe { SaveDC(dc) };
        (saved != 0).then_some(Self(dc, saved))
    }

    fn fill(&self, rect: RECT, rgb: Rgb) {
        unsafe {
            SetDCBrushColor(self.0, colorref(rgb));
            FillRect(self.0, &rect, HBRUSH(GetStockObject(DC_BRUSH).0));
        }
    }

    fn frame(&self, rect: RECT, fill: Rgb, border: Rgb, radius: i32) {
        unsafe {
            SelectObject(self.0, GetStockObject(DC_BRUSH));
            SelectObject(self.0, GetStockObject(DC_PEN));
            SetDCBrushColor(self.0, colorref(fill));
            SetDCPenColor(self.0, colorref(border));
            let _ = RoundRect(
                self.0,
                rect.left,
                rect.top,
                rect.right,
                rect.bottom,
                2 * radius,
                2 * radius,
            );
        }
    }

    fn line(&self, color: Rgb, points: &[POINT]) {
        unsafe {
            SelectObject(self.0, GetStockObject(DC_PEN));
            SetDCPenColor(self.0, colorref(color));
            let _ = Polyline(self.0, points);
        }
    }

    fn text(
        &self,
        font: HGDIOBJ,
        ink: Rgb,
        mut rect: RECT,
        mut text: Vec<u16>,
        flags: DRAW_TEXT_FORMAT,
    ) {
        unsafe {
            SelectObject(self.0, font);
            SetBkMode(self.0, TRANSPARENT);
            SetTextColor(self.0, colorref(ink));
            DrawTextW(self.0, &mut text, &mut rect, flags);
        }
    }
}

impl Drop for Painter {
    fn drop(&mut self) {
        // SAFETY: The saved state belongs to this still-live DC.
        unsafe {
            let _ = RestoreDC(self.0, self.1);
        }
    }
}

pub(super) unsafe fn dispatch(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: USER32 provides these handles and synchronous message payloads. The window
    // is destroyed before its appearance, so the attached shared pointer remains valid.
    unsafe {
        let result = catch_unwind(AssertUnwindSafe(|| {
            let state = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Appearance).as_ref()?;
            let palette = state.palette.get();
            match msg {
                DM_GETDEFID => Some(LRESULT(((DC_HASDEFID as usize) << 16 | APPLY) as isize)),
                WM_ERASEBKGND => Some(LRESULT(1)),
                WM_PAINT => {
                    let mut paint = PAINTSTRUCT::default();
                    let dc = BeginPaint(hwnd, &mut paint);
                    state.paint(hwnd, dc);
                    let _ = EndPaint(hwnd, &paint);
                    Some(LRESULT(0))
                }
                WM_PRINTCLIENT => {
                    state.paint(hwnd, HDC(wp.0 as *mut _));
                    Some(LRESULT(0))
                }
                WM_CTLCOLORSTATIC => {
                    let child = HWND(lp.0 as *mut _);
                    let kind = state
                        .controls
                        .iter()
                        .find(|control| control.handle == child)?
                        .kind;
                    let (background, ink) = match kind {
                        Kind::Title => (palette.window, palette.text),
                        Kind::Caption => (palette.window, palette.secondary),
                        Kind::Hint => (palette.card, palette.secondary),
                        _ => (palette.card, palette.text),
                    };
                    let dc = HDC(wp.0 as *mut _);
                    SetTextColor(dc, colorref(ink));
                    SetBkColor(dc, colorref(background));
                    SetDCBrushColor(dc, colorref(background));
                    Some(LRESULT(GetStockObject(DC_BRUSH).0 as isize))
                }
                WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
                    let dc = HDC(wp.0 as *mut _);
                    SetTextColor(dc, colorref(palette.text));
                    SetBkColor(dc, colorref(palette.control));
                    Some(LRESULT(state.edit_brush.borrow().0.0 as isize))
                }
                WM_DRAWITEM => {
                    let item = (lp.0 as *const DRAWITEMSTRUCT).as_ref()?;
                    if item.CtlType != ODT_COMBOBOX {
                        return None;
                    }
                    state.draw_combo_item(item);
                    Some(LRESULT(1))
                }
                WM_DPICHANGED => {
                    state.dpi_changed(
                        hwnd,
                        (wp.0 & 0xffff) as u32,
                        *(lp.0 as *const RECT).as_ref()?,
                    );
                    Some(LRESULT(0))
                }
                WM_HSCROLL | WM_VSCROLL if hwnd == state.viewport => {
                    let _ = state.scroll(usize::from(msg == WM_VSCROLL), (wp.0 & 0xffff) as i32);
                    Some(LRESULT(0))
                }
                WM_MOUSEWHEEL => {
                    let mut offset = state.offset.get();
                    let delta = (wp.0 >> 16) as i16 as i32;
                    offset[1] -= delta * px(48, state.dpi.get()) / WHEEL_DELTA as i32;
                    let _ = state.scroll_to(offset);
                    Some(LRESULT(0))
                }
                REVEAL_FOCUSED => {
                    let _ = state.reveal_focused();
                    Some(LRESULT(0))
                }
                WM_COMMAND if matches!((wp.0 >> 16) as u32, EN_SETFOCUS | EN_KILLFOCUS) => {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                    None
                }
                _ => None,
            }
        }));
        match result {
            Ok(Some(value)) => value,
            Ok(None) => DefWindowProcW(hwnd, msg, wp, lp),
            Err(_) => LRESULT(0),
        }
    }
}

unsafe extern "system" fn control_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    parent: usize,
) -> LRESULT {
    // SAFETY: The parent owns the appearance and all subclassed children on this thread.
    unsafe {
        if msg == WM_NCDESTROY {
            let _ = RemoveWindowSubclass(hwnd, Some(control_proc), id);
        }
        if matches!(msg, WM_PAINT | WM_PRINTCLIENT | WM_ERASEBKGND) {
            let result = catch_unwind(AssertUnwindSafe(|| {
                let parent = HWND(parent as *mut _);
                let state =
                    (GetWindowLongPtrW(parent, GWLP_USERDATA) as *const Appearance).as_ref()?;
                let control = state
                    .controls
                    .iter()
                    .find(|control| control.handle == hwnd)?;
                if control.kind == Kind::Edit {
                    return None;
                }
                if msg == WM_ERASEBKGND {
                    return Some(LRESULT(1));
                }
                let mut rect = RECT::default();
                GetClientRect(hwnd, &mut rect).ok()?;
                if msg == WM_PRINTCLIENT {
                    state.draw_control(control, HDC(wp.0 as *mut _), rect);
                } else {
                    let mut paint = PAINTSTRUCT::default();
                    let dc = BeginPaint(hwnd, &mut paint);
                    state.draw_control(control, dc, rect);
                    let _ = EndPaint(hwnd, &paint);
                }
                Some(LRESULT(0))
            }));
            if let Ok(Some(value)) = result {
                return value;
            }
        }
        let value = DefSubclassProc(hwnd, msg, wp, lp);
        if msg == WM_SETFOCUS {
            let _ = PostMessageW(
                Some(HWND(parent as *mut _)),
                REVEAL_FOCUSED,
                WPARAM(0),
                LPARAM(0),
            );
        }
        if matches!(
            msg,
            WM_SETFOCUS
                | WM_KILLFOCUS
                | WM_ENABLE
                | BM_SETCHECK
                | BM_SETSTATE
                | CB_SETCURSEL
                | CB_SHOWDROPDOWN
        ) {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::Config,
        platform::settings::{Dialog, HEIGHT, MODE, NOTIFICATIONS, THEME},
    };
    use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};

    #[test]
    fn compact_settings_scroll_only_on_the_axes_that_need_it() {
        assert_eq!(
            scrollbars([1240, 838], [1240, 838], [34, 34]),
            [false, false]
        );
        assert_eq!(scrollbars([1240, 640], [1240, 838], [34, 34]), [true, true]);
        assert_eq!(
            scrollbars([1280, 640], [1240, 838], [34, 34]),
            [false, true]
        );
        assert_eq!(visible_offset(0, 606, 682, 780), 174);
        assert_eq!(visible_offset(174, 606, 40, 100), 40);
        assert_eq!(visible_offset(40, 606, 200, 300), 40);
    }

    #[test]
    #[ignore = "requires the interactive Windows desktop"]
    fn installed_settings_apply_palette_and_scale_native_fonts() {
        let tokens = Tokens::load().unwrap();
        let config = Config::default();
        let dialog = Dialog::open(
            HWND::default(),
            &config,
            None,
            None,
            &tokens,
            tokens.themes.light,
        )
        .unwrap();
        let hwnd = dialog.hwnd();
        // SAFETY: All HWNDs, the bitmap and the memory DC are local to this UI thread.
        unsafe {
            let mode = GetDlgItem(Some(dialog.appearance.form), MODE as i32).unwrap();
            let check = GetDlgItem(Some(dialog.appearance.form), NOTIFICATIONS as i32).unwrap();
            let save = GetDlgItem(Some(hwnd), APPLY as i32).unwrap();
            let theme = GetDlgItem(Some(dialog.appearance.form), THEME as i32).unwrap();
            let mut tab = save;
            let reaches_form = (0..dialog.appearance.controls.len()).any(|_| {
                tab = GetNextDlgTabItem(hwnd, Some(tab), false).unwrap();
                tab == theme
            });
            assert!(reaches_form);
            SendMessageW(check, BM_CLICK, None, None);
            assert_ne!(
                dialog.read(&config).unwrap().general.notifications,
                config.general.notifications
            );
            SendMessageW(mode, CB_SETCURSEL, Some(WPARAM(1)), None);
            assert_eq!(
                dialog.read(&config).unwrap().ui.mode,
                crate::config::Mode::Tray
            );
            let _ = ShowWindow(hwnd, SW_HIDE);

            for dpi in [96, 120, 144, 192] {
                let mut rect = scaled([0, 0, WIDTH, HEIGHT], dpi);
                AdjustWindowRectExForDpi(
                    &mut rect,
                    WS_CAPTION | WS_SYSMENU,
                    false,
                    WS_EX_DLGMODALFRAME,
                    GetDpiForWindow(hwnd),
                )
                .unwrap();
                SendMessageW(
                    hwnd,
                    WM_DPICHANGED,
                    Some(WPARAM(dpi as usize)),
                    Some(LPARAM((&rect as *const RECT) as isize)),
                );
                let mut footer = RECT::default();
                GetWindowRect(save, &mut footer).unwrap();
                let mut settings = RECT::default();
                GetWindowRect(hwnd, &mut settings).unwrap();
                assert!(footer.bottom <= settings.bottom && footer.right <= settings.right);
                for control in &dialog.appearance.controls {
                    let font = SendMessageW(control.handle, WM_GETFONT, None, None);
                    let mut log = LOGFONTW::default();
                    assert_eq!(
                        GetObjectW(
                            HGDIOBJ(font.0 as *mut _),
                            size_of::<LOGFONTW>() as i32,
                            Some((&mut log as *mut LOGFONTW).cast())
                        ),
                        size_of::<LOGFONTW>() as i32,
                    );
                    let (size, weight) = match control.kind {
                        Kind::Title => (16, 600),
                        Kind::Section => (13, 600),
                        Kind::Caption | Kind::Hint => (11, 400),
                        _ => (13, 400),
                    };
                    assert_eq!(
                        (log.lfHeight, log.lfWeight, log.lfQuality),
                        (-px(size, dpi), weight, CLEARTYPE_QUALITY)
                    );
                }
            }

            SetWindowPos(
                hwnd,
                None,
                0,
                0,
                1024,
                720,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
            .unwrap();
            let appearance = &dialog.appearance;
            appearance.layout(hwnd, &appearance.fonts.borrow()).unwrap();
            let mut footer = RECT::default();
            GetWindowRect(save, &mut footer).unwrap();
            let mut viewport = RECT::default();
            GetWindowRect(appearance.viewport, &mut viewport).unwrap();
            assert!(footer.top >= viewport.bottom);
            assert!(appearance.page().unwrap()[1] < px(FORM_HEIGHT, 192));
            let style = GetWindowLongPtrW(appearance.viewport, GWL_STYLE) as u32;
            assert_eq!(
                style & (WS_VSCROLL | WS_HSCROLL).0,
                (WS_VSCROLL | WS_HSCROLL).0
            );
            SendMessageW(
                appearance.viewport,
                WM_VSCROLL,
                Some(WPARAM(SB_BOTTOM.0 as usize)),
                None,
            );
            let mut scrolled_footer = RECT::default();
            GetWindowRect(save, &mut scrolled_footer).unwrap();
            assert!(appearance.offset.get()[1] > 0);
            assert_eq!(footer, scrolled_footer);

            let screen = GetDC(None);
            assert!(!screen.is_invalid());
            let dc = CreateCompatibleDC(Some(screen));
            let bitmap = Object(CreateCompatibleBitmap(screen, 160, 80).into());
            ReleaseDC(None, screen);
            let previous = SelectObject(dc, bitmap.0);
            assert!(!previous.is_invalid());
            for palette in [tokens.themes.light, tokens.themes.dark] {
                dialog.set_palette(palette);
                SendMessageW(save, WM_PRINTCLIENT, Some(WPARAM(dc.0 as usize)), None);
                assert_eq!(GetPixel(dc, 10, 10), colorref(palette.accent));
                SendMessageW(mode, WM_PRINTCLIENT, Some(WPARAM(dc.0 as usize)), None);
                assert_eq!(GetPixel(dc, 10, 10), colorref(palette.control));
            }
            SelectObject(dc, previous);
            let _ = DeleteDC(dc);
        }
    }
}
