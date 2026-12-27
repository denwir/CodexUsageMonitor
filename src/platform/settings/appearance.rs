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
                DRAWITEMSTRUCT, ODS_COMBOBOXEDIT, ODS_FOCUS, ODS_SELECTED, ODT_BUTTON, ODT_COMBOBOX,
            },
            HiDpi::GetDpiForWindow,
            Input::KeyboardAndMouse::{EnableWindow, GetFocus, IsWindowEnabled},
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::*,
        },
    },
    core::{Error, Result},
};

use crate::{
    config::Locale,
    ui::{Font, Palette, Rgb, Tokens, px},
};

use super::super::{colorref, menu::native::resolve_font, widget::Object};
use super::{
    CHARTS, FOOTER, FORECAST, FORM_WIDTH, HISTORY, HISTORY_DEPENDENCY, NAV, PACE, SAVE, Section,
    fit_window, history_dependency_text, settings_size, wide,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Title,
    Section,
    Body,
    Hint,
    Combo,
    Edit,
    Check,
    Button,
    Navigation(Section),
}

pub(super) struct Control {
    pub handle: HWND,
    pub bounds: [i32; 4],
    pub kind: Kind,
    pub page: Option<Section>,
    pub placed: Cell<Option<RECT>>,
}

pub(super) struct Pages {
    pub selected: Section,
    pub locale: Locale,
    pub heights: [[i32; 2]; 9],
    pub monitors: super::monitor_editor::Editor,
}

pub(super) struct Appearance {
    palette: Cell<Palette>,
    dpi: Cell<u32>,
    font_tokens: Font,
    locale: Locale,
    fonts: RefCell<[Object; 5]>,
    section: Cell<Section>,
    heights: [[i32; 2]; 9],
    pub(super) monitor_editor: RefCell<super::monitor_editor::Editor>,
    metrics: crate::ui::Settings,
    viewport_bounds: Cell<Option<RECT>>,
    form_bounds: Cell<Option<RECT>>,
    pub(super) preview: super::preview::Preview,
    edit_brush: RefCell<Object>,
    controls: Vec<Control>,
    viewport: HWND,
    pub(super) form: HWND,
    card_radius: i32,
    radius: i32,
}

impl Appearance {
    pub fn new(
        tokens: &Tokens,
        palette: Palette,
        dpi: u32,
        controls: Vec<Control>,
        windows: [HWND; 2],
        pages: Pages,
        preview: super::preview::Preview,
    ) -> Result<Self> {
        Ok(Self {
            palette: Cell::new(palette),
            dpi: Cell::new(dpi),
            font_tokens: tokens.font.clone(),
            locale: pages.locale,
            fonts: RefCell::new(fonts(&tokens.font, dpi)?),
            edit_brush: RefCell::new(brush(palette.control)?),
            controls,
            viewport: windows[0],
            form: windows[1],
            section: Cell::new(pages.selected),
            heights: pages.heights,
            monitor_editor: RefCell::new(pages.monitors),
            metrics: tokens.settings,
            viewport_bounds: Cell::new(None),
            form_bounds: Cell::new(None),
            preview,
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
        self.apply_fonts(&self.fonts.borrow());
        self.sync_history_draft();
        self.select(hwnd, self.section.get())
    }

    pub(super) fn sync_history_draft(&self) {
        // SAFETY: These native children belong to the same settings form and UI thread.
        unsafe {
            let item = |id| GetDlgItem(Some(self.form), id as i32);
            let Ok(history) = item(HISTORY) else { return };
            let enabled = SendMessageW(history, BM_GETCHECK, None, None).0 == 1;
            for id in [FORECAST, PACE, CHARTS] {
                if let Ok(checkbox) = item(id) {
                    let _ = EnableWindow(checkbox, enabled);
                }
            }
            if let Ok(hint) = item(HISTORY_DEPENDENCY) {
                let text = wide(history_dependency_text(&self.locale, enabled));
                let _ = SetWindowTextW(hint, windows::core::PCWSTR(text.as_ptr()));
            }
        }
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
                let value = if palette.high_contrast {
                    u32::MAX
                } else {
                    colorref(color).0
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

    pub fn section(&self) -> Section {
        self.section.get()
    }

    pub fn redraw(&self, hwnd: HWND) {
        // SAFETY: Invalidation uses only live windows on this UI thread.
        unsafe {
            let _ = RedrawWindow(Some(hwnd), None, None, RDW_INVALIDATE | RDW_ALLCHILDREN);
        }
    }

    pub fn relayout(&self, hwnd: HWND) {
        let _ = self.fit_current(hwnd);
    }

    pub fn dismiss_dropdown(&self) -> bool {
        // SAFETY: Focus and combo messages are confined to this dialog's UI thread.
        unsafe {
            let focus = GetFocus();
            if self
                .controls
                .iter()
                .any(|control| control.handle == focus && control.kind == Kind::Combo)
                && SendMessageW(focus, CB_GETDROPPEDSTATE, None, None).0 != 0
            {
                SendMessageW(focus, CB_SHOWDROPDOWN, Some(WPARAM(0)), None);
                return true;
            }
        }
        false
    }

    pub(super) fn select(&self, hwnd: HWND, section: Section) -> Result<()> {
        self.section.set(section);
        // SAFETY: Visibility updates are confined to the form controls on this thread.
        unsafe {
            for control in &self.controls {
                if let Some(page) = control.page {
                    let _ = ShowWindow(
                        control.handle,
                        if page == section { SW_SHOWNA } else { SW_HIDE },
                    );
                } else if GetDlgCtrlID(control.handle) == super::RESET as i32 {
                    let _ = ShowWindow(
                        control.handle,
                        if matches!(section, Section::About) {
                            SW_HIDE
                        } else {
                            SW_SHOWNA
                        },
                    );
                }
            }
        }
        self.fit_current(hwnd)
    }

    fn apply_fonts(&self, fonts: &[Object; 5]) {
        let dpi = self.dpi.get();
        // SAFETY: Each HWND is a live child. Font handles remain owned by the dialog.
        unsafe {
            for control in &self.controls {
                let font = match control.kind {
                    Kind::Title => &fonts[0],
                    Kind::Section => &fonts[1],
                    Kind::Hint => &fonts[3],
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
                }
            }
        }
    }

    fn layout(&self, hwnd: HWND) -> Result<()> {
        let dpi = self.dpi.get();
        // SAFETY: The dialog and all children belong to this UI thread.
        unsafe {
            let mut client = RECT::default();
            GetClientRect(hwnd, &mut client)?;
            let navigation = px(self.metrics.navigation_width, dpi);
            let viewport_height = (client.bottom - px(FOOTER, dpi)).max(0);
            let viewport_width = (client.right - navigation).max(0);
            place(
                self.viewport,
                RECT {
                    left: navigation,
                    top: 0,
                    right: client.right,
                    bottom: viewport_height,
                },
                &self.viewport_bounds,
            )?;
            let section = self.section.get();
            place(
                self.form,
                RECT {
                    left: 0,
                    top: 0,
                    right: viewport_width,
                    bottom: viewport_height,
                },
                &self.form_bounds,
            )?;
            for control in self
                .controls
                .iter()
                .filter(|control| control.page.is_none_or(|page| page == section))
            {
                let mut rect = scaled(control.bounds, dpi);
                if matches!(control.kind, Kind::Navigation(_)) {
                    rect.right = navigation - px(8, dpi);
                } else if control.page.is_none() {
                    let x = if control.bounds[0] < 0 {
                        client.right
                    } else {
                        0
                    };
                    let _ = OffsetRect(&mut rect, x, viewport_height);
                }
                if control.kind == Kind::Combo {
                    rect.bottom = rect.top + px(254, dpi);
                } else if control.kind == Kind::Edit {
                    let _ = InflateRect(&mut rect, -px(8, dpi), -px(5, dpi));
                }
                place(control.handle, rect, &control.placed)?;
            }
        }
        Ok(())
    }

    fn fit_current(&self, hwnd: HWND) -> Result<()> {
        let mut bounds = RECT::default();
        // SAFETY: hwnd is the live outer dialog and bounds is writable.
        unsafe {
            GetWindowRect(hwnd, &mut bounds)?;
            self.fit_to_monitor(hwnd, GetDpiForWindow(hwnd), bounds)
        }
    }

    fn fit_to_monitor(&self, hwnd: HWND, monitor_dpi: u32, requested: RECT) -> Result<()> {
        // SAFETY: Monitor information and the requested rectangle belong to the live dialog.
        unsafe {
            let mut monitor = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let target = MonitorFromRect(&requested, MONITOR_DEFAULTTONEAREST);
            GetMonitorInfoW(target, &mut monitor).ok()?;
            let section = self.section.get();
            let preview_width = if section.has_preview() {
                self.preview.dimensions(self.form, section)[0]
            } else {
                FORM_WIDTH
            };
            let (bounds, layout_dpi) = fit_window(
                monitor.rcWork,
                monitor_dpi,
                Some(POINT {
                    x: requested.left,
                    y: requested.top,
                }),
                settings_size(self.metrics, preview_width),
            )?;
            if self.dpi.get() != layout_dpi {
                let next = fonts(&self.font_tokens, layout_dpi)?;
                self.dpi.set(layout_dpi);
                self.apply_fonts(&next);
                self.fonts.replace(next);
            }
            let mut current = RECT::default();
            GetWindowRect(hwnd, &mut current)?;
            if current != bounds {
                SetWindowPos(
                    hwnd,
                    None,
                    bounds.left,
                    bounds.top,
                    bounds.right - bounds.left,
                    bounds.bottom - bounds.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                )?;
            }
            self.layout(hwnd)?;
            self.redraw(hwnd);
            Ok(())
        }
    }

    pub fn preview_text(&self, dc: HDC, bounds: RECT, palette: Palette, text: &str) {
        // SAFETY: The caller lends a live DC and Painter restores all selections.
        unsafe {
            if let Some(painter) = Painter::new(dc) {
                painter.text(
                    self.fonts.borrow()[2].0,
                    palette.text,
                    bounds,
                    text.encode_utf16().collect(),
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
                );
            }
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
                let y = client.bottom - px(FOOTER, dpi);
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
            let section = self.section.get();
            for (x, height) in [0, FORM_WIDTH]
                .into_iter()
                .zip(self.heights[section.index()])
            {
                if height > 0 {
                    painter.frame(
                        scaled([x + 8, 54, FORM_WIDTH - 12, height - 58], dpi),
                        palette.window,
                        palette.card,
                        palette.border,
                        px(self.card_radius, dpi),
                    );
                }
            }
            let focused = GetFocus();
            for control in self
                .controls
                .iter()
                .filter(|control| control.kind == Kind::Edit && control.page == Some(section))
            {
                let edge = if focused == control.handle {
                    palette.accent
                } else {
                    palette.control_border
                };
                painter.frame(
                    scaled(control.bounds, dpi),
                    palette.card,
                    palette.control,
                    edge,
                    px(self.radius, dpi),
                );
            }
            if section.has_preview() {
                let x = super::preview::X;
                let [width, height] = self.preview.dimensions(self.form, section);
                let card = scaled([x + 8, 54, width - 12, height - 58], dpi);
                painter.frame(
                    card,
                    palette.window,
                    palette.card,
                    palette.border,
                    px(self.card_radius, dpi),
                );
                if RectVisible(dc, &card).as_bool() {
                    self.preview.paint(self, dc, palette, dpi, [x, 0]);
                }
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
                palette.control_border
            };
            let radius = px(self.radius, dpi);
            let body = self.fonts.borrow()[2].0;
            let enabled = IsWindowEnabled(hwnd).as_bool();
            let mut ink = if enabled {
                palette.text
            } else {
                palette.secondary
            };
            let mut flags = DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS;
            match control.kind {
                Kind::Combo => {
                    painter.fill(bounds, palette.card);
                    painter.frame(bounds, palette.card, palette.control, edge, radius);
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
                    let color = if marked && enabled {
                        palette.accent
                    } else {
                        palette.control
                    };
                    let outline = if marked && enabled { color } else { edge };
                    painter.frame(mark, palette.card, color, outline, px(3, dpi));
                    if marked {
                        super::super::corners::check_mark(
                            dc,
                            mark,
                            color,
                            if enabled {
                                palette.on_accent
                            } else {
                                palette.secondary
                            },
                        );
                    }
                    label.left = mark.right + px(7, dpi);
                }
                Kind::Button => {
                    painter.fill(bounds, palette.window);
                    let primary = GetDlgCtrlID(hwnd) == SAVE as i32;
                    let state = SendMessageW(hwnd, BM_GETSTATE, None, None).0;
                    let pressed = state & BST_PUSHED as isize != 0;
                    let fill = if primary {
                        ink = palette.on_accent;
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
                    painter.frame(bounds, palette.window, fill, border, radius);
                    flags |= DT_CENTER;
                }
                Kind::Navigation(section) => {
                    let selected = self.section.get() == section;
                    painter.fill(bounds, palette.window);
                    let mut row = bounds;
                    let _ = InflateRect(&mut row, -px(1, dpi), -px(1, dpi));
                    if selected || focused {
                        let outline = if focused {
                            palette.accent
                        } else {
                            palette.card
                        };
                        painter.frame(row, palette.window, palette.card, outline, radius);
                    }
                    if selected {
                        painter.frame(
                            RECT {
                                left: row.left + px(3, dpi),
                                right: row.left + px(6, dpi),
                                top: row.top + px(7, dpi),
                                bottom: row.bottom - px(7, dpi),
                            },
                            palette.card,
                            palette.accent,
                            palette.accent,
                            px(2, dpi),
                        );
                    }
                    let mut icon = label;
                    icon.left += px(11, dpi);
                    icon.right = icon.left + px(22, dpi);
                    painter.text(
                        self.fonts.borrow()[4].0,
                        ink,
                        icon,
                        section.glyph().encode_utf16().collect(),
                        flags | DT_CENTER,
                    );
                    label.left += px(39, dpi);
                    label.right -= px(6, dpi);
                }
                _ => return,
            }
            painter.text(body, ink, label, text, flags);
            if focused && !matches!(control.kind, Kind::Combo | Kind::Navigation(_)) {
                let mut focus = if control.kind == Kind::Check {
                    bounds
                } else {
                    label
                };
                let horizontal = if control.kind == Kind::Check {
                    0
                } else {
                    px(2, dpi)
                };
                let _ = InflateRect(&mut focus, -horizontal, -px(3, dpi));
                let _ = DrawFocusRect(dc, &focus);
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
                (palette.accent, palette.on_accent)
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

fn fonts(font: &Font, dpi: u32) -> Result<[Object; 5]> {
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
        resolve_font(
            ["Segoe Fluent Icons", "Segoe MDL2 Assets"],
            16,
            400,
            dpi,
            CLEARTYPE_QUALITY,
        )?
        .0,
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

fn combo_text(hwnd: HWND, index: usize) -> Vec<u16> {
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

    fn frame(&self, rect: RECT, backing: Rgb, fill: Rgb, border: Rgb, radius: i32) {
        super::super::corners::control(self.0, rect, radius, 1, [backing, border, fill]);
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
        // A native combo box can draw its closed field while it has no selection.
        if text.is_empty() {
            return;
        }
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

fn place(hwnd: HWND, rect: RECT, cache: &Cell<Option<RECT>>) -> Result<()> {
    if cache.get() != Some(rect) {
        // SAFETY: The caller supplies a live child HWND on the dialog's UI thread.
        unsafe {
            SetWindowPos(
                hwnd,
                None,
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )?;
        }
        cache.set(Some(rect));
    }
    Ok(())
}

pub(super) fn section_at(hwnd: HWND) -> Option<Section> {
    // SAFETY: The dialog owns the attached appearance on this UI thread through HWND destruction.
    unsafe {
        (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Appearance)
            .as_ref()
            .map(Appearance::section)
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
                DM_GETDEFID => Some(LRESULT(((DC_HASDEFID as usize) << 16 | SAVE) as isize)),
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
                    match item.CtlType {
                        ODT_COMBOBOX => state.draw_combo_item(item),
                        ODT_BUTTON => {
                            let control = state.controls.iter().find(|control| {
                                control.handle == item.hwndItem
                                    && matches!(control.kind, Kind::Navigation(_))
                            })?;
                            state.draw_control(control, item.hDC, item.rcItem);
                        }
                        _ => return None,
                    }
                    Some(LRESULT(1))
                }
                WM_COMMAND if (NAV..=NAV + Section::About.index()).contains(&(wp.0 & 0xffff)) => {
                    let section = Section::from_index((wp.0 & 0xffff) - NAV)?;
                    let _ = state.select(hwnd, section);
                    Some(LRESULT(0))
                }
                WM_DPICHANGED if hwnd != state.viewport && hwnd != state.form => {
                    let _ = state.fit_to_monitor(
                        hwnd,
                        (wp.0 & 0xffff) as u32,
                        *(lp.0 as *const RECT).as_ref()?,
                    );
                    Some(LRESULT(0))
                }
                WM_EXITSIZEMOVE | WM_DISPLAYCHANGE
                    if hwnd != state.viewport && hwnd != state.form =>
                {
                    let mut bounds = RECT::default();
                    if GetWindowRect(hwnd, &mut bounds).is_ok() {
                        let _ = state.fit_to_monitor(hwnd, GetDpiForWindow(hwnd), bounds);
                    }
                    Some(LRESULT(0))
                }
                WM_COMMAND if hwnd == state.form => {
                    let code = (wp.0 >> 16) as u32;
                    let id = wp.0 & 0xffff;
                    if id == HISTORY && code == BN_CLICKED {
                        state.sync_history_draft();
                    }
                    if matches!(code, BN_CLICKED | CBN_SELCHANGE)
                        && (super::monitor_editor::MODE..=super::monitor_editor::FALLBACK)
                            .contains(&id)
                        && let Ok(mut editor) = state.monitor_editor.try_borrow_mut()
                    {
                        editor.command(id);
                    }
                    if matches!(code, BN_CLICKED | CBN_SELCHANGE | EN_CHANGE) {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    if state.section.get() == Section::Dashboard
                        && ((id == super::preview::FULL + Section::Dashboard.index()
                            && code == BN_CLICKED)
                            || (id == super::POPUP_MODE && code == CBN_SELCHANGE))
                    {
                        let _ = state.fit_current(GetAncestor(hwnd, GA_ROOT));
                    }
                    if matches!(code, EN_SETFOCUS | EN_KILLFOCUS) {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    None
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
        platform::settings::{Dialog, MODE, NOTIFICATIONS, THEME, WindowState},
    };
    use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};

    #[test]
    #[ignore = "requires the interactive Windows desktop"]
    fn installed_settings_apply_palette_and_scale_native_fonts() {
        let tokens = Tokens::load().unwrap();
        let config = Config::default();
        let dialog = Dialog::open(
            HWND::default(),
            &config,
            None,
            WindowState::default(),
            &tokens,
            tokens.themes.light,
            false,
        )
        .unwrap();
        let hwnd = dialog.hwnd();
        // SAFETY: All HWNDs, the bitmap and the memory DC are local to this UI thread.
        unsafe {
            let mode = GetDlgItem(Some(dialog.appearance.form), MODE as i32).unwrap();
            let check = GetDlgItem(Some(dialog.appearance.form), NOTIFICATIONS as i32).unwrap();
            let save = GetDlgItem(Some(hwnd), SAVE as i32).unwrap();
            let theme = GetDlgItem(Some(dialog.appearance.form), THEME as i32).unwrap();
            dialog.appearance.select(hwnd, Section::Appearance).unwrap();
            let mut tab = save;
            let reaches_form = (0..dialog.appearance.controls.len()).any(|_| {
                tab = GetNextDlgTabItem(hwnd, Some(tab), false).unwrap();
                tab == theme
            });
            assert!(reaches_form);
            dialog
                .appearance
                .select(hwnd, Section::Notifications)
                .unwrap();
            SendMessageW(check, BM_CLICK, None, None);
            dialog.appearance.select(hwnd, Section::Appearance).unwrap();
            assert_ne!(
                dialog.read(&config).unwrap().general.notifications,
                config.general.notifications
            );
            SendMessageW(mode, CB_SETCURSEL, Some(WPARAM(1)), None);
            assert_eq!(
                dialog.read(&config).unwrap().ui.mode,
                crate::config::Mode::Tray
            );
            assert!(IsWindowVisible(mode).as_bool());
            assert!(IsWindowVisible(theme).as_bool());
            dialog.reset_section(Section::Appearance.index(), &config.ui.locale);
            let draft = dialog.read(&config).unwrap();
            assert_eq!(draft.ui.mode, config.ui.mode);
            assert_ne!(draft.general.notifications, config.general.notifications);
            let _ = ShowWindow(hwnd, SW_HIDE);

            for dpi in [96, 120, 144, 192] {
                let mut rect = scaled([0, 0, 900, 640], dpi);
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
                        Kind::Hint => (11, 400),
                        _ => (13, 400),
                    };
                    assert_eq!(
                        (log.lfHeight, log.lfWeight, log.lfQuality),
                        (
                            -px(size, dialog.appearance.dpi.get()),
                            weight,
                            CLEARTYPE_QUALITY
                        )
                    );
                }
            }

            let appearance = &dialog.appearance;
            assert_eq!(
                GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 & WS_THICKFRAME.0,
                0
            );
            for section in Section::ALL {
                appearance.select(hwnd, section).unwrap();
                if section == Section::Dashboard {
                    let full = GetDlgItem(
                        Some(appearance.form),
                        (super::super::preview::FULL + section.index()) as i32,
                    )
                    .unwrap();
                    SendMessageW(full, BM_SETCHECK, Some(WPARAM(1)), None);
                    appearance.fit_current(hwnd).unwrap();
                }
                let mut pane = RECT::default();
                GetWindowRect(appearance.form, &mut pane).unwrap();
                let dpi = appearance.dpi.get();
                let style = GetWindowLongPtrW(appearance.viewport, GWL_STYLE) as u32;
                assert_eq!(style & (WS_HSCROLL | WS_VSCROLL).0, 0);
                for control in appearance
                    .controls
                    .iter()
                    .filter(|control| control.page == Some(section))
                {
                    let [x, y, width, height] = control.bounds;
                    assert!(
                        px(x + width, dpi) <= pane.right - pane.left,
                        "{section:?} {:?} exceeds the form width",
                        control.bounds
                    );
                    assert!(px(y + height, dpi) <= pane.bottom - pane.top);
                }
                if section.has_preview() {
                    let [width, height] = appearance.preview.dimensions(appearance.form, section);
                    assert!(px(FORM_WIDTH + width, dpi) <= pane.right - pane.left);
                    assert!(px(height, dpi) <= pane.bottom - pane.top);
                }
            }

            appearance.select(hwnd, Section::Appearance).unwrap();
            let screen = GetDC(None);
            assert!(!screen.is_invalid());
            let dc = CreateCompatibleDC(Some(screen));
            let bitmap = Object(CreateCompatibleBitmap(screen, 160, 80).into());
            ReleaseDC(None, screen);
            let previous = SelectObject(dc, bitmap.0);
            assert!(!previous.is_invalid());
            for palette in [tokens.themes.light, tokens.themes.dark] {
                dialog.set_palette(palette, false);
                SendMessageW(save, WM_PRINTCLIENT, Some(WPARAM(dc.0 as usize)), None);
                assert_eq!(GetPixel(dc, 10, 10), colorref(palette.accent));
                SendMessageW(mode, WM_PRINTCLIENT, Some(WPARAM(dc.0 as usize)), None);
                let dpi = appearance.dpi.get();
                assert_eq!(
                    GetPixel(dc, px(4, dpi), px(14, dpi)),
                    colorref(palette.control)
                );
                appearance.draw_combo_item(&DRAWITEMSTRUCT {
                    hDC: dc,
                    hwndItem: theme,
                    itemID: u32::MAX,
                    itemState: ODS_COMBOBOXEDIT,
                    rcItem: RECT {
                        right: 120,
                        bottom: 24,
                        ..Default::default()
                    },
                    ..Default::default()
                });
                assert_eq!(GetPixel(dc, 10, 10), colorref(palette.control));
            }
            SelectObject(dc, previous);
            let _ = DeleteDC(dc);
        }
    }
}
