mod appearance;
mod monitor_editor;
mod preview;
mod sections;

use std::{
    cell::{Cell, RefCell},
    ffi::OsString,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
};

use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::{
            COLOR_WINDOW, GetMonitorInfoW, GetSysColorBrush, MONITOR_DEFAULTTONULL,
            MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint,
        },
        System::{
            LibraryLoader::GetModuleHandleW,
            SystemServices::{SS_NOPREFIX, SS_PATHELLIPSIS},
        },
        UI::{
            HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow},
            Input::KeyboardAndMouse::SetFocus,
            WindowsAndMessaging::*,
        },
    },
    core::{Error, PCWSTR, Result, w},
};

use super::{CLEAR_HISTORY, CLOSE_SETTINGS, SAVE_SETTINGS, Window, popup::local, wide};
use crate::{
    config::{
        ColorMode, ColorScheme, Config, DashboardMode, Locale, Mode, Theme, WidgetPosition,
        WidgetSize, WidgetStyle,
    },
    ui::{Palette, Tokens, px},
};
use appearance::{Appearance, Control, Kind};
use sections::{COLOR_MODES, SIZES, STYLES, Section, Value, fields};

const CLASS: PCWSTR = w!("CodexUsageMonitor.Settings");
const THEME: usize = 2101;
const MODE: usize = 2102;
const LANGUAGE: usize = 2103;
const INTERVAL: usize = 2104;
const WARNING: usize = 2105;
const CRITICAL: usize = 2106;
const AUTOSTART: usize = 2107;
const NOTIFICATIONS: usize = 2108;
const EXECUTABLE: usize = 2109;
const APPLY: usize = 2110;
const CANCEL: usize = 2111;
const POSITION: usize = 2112;
const HISTORY: usize = 2113;
const RETENTION: usize = 2114;
const CLEAR_SAMPLES: usize = 2115;
const HISTORY_STATUS: usize = 2116;
const FORECAST: usize = 2117;
const PACE: usize = 2118;
const CHARTS: usize = 2119;
const POPUP_MODE: usize = 2120;
const DASHBOARD_MODES: [DashboardMode; 2] = [DashboardMode::Compact, DashboardMode::Standard];
const NOTIFY_FORECAST: usize = 2121;
const NOTIFY_EXHAUSTED: usize = 2122;
const NOTIFY_RESET: usize = 2123;
const NOTIFY_PACE: usize = 2124;
const NOTIFY_SPIKE: usize = 2125;
const NOTIFY_LOST: usize = 2126;
const NOTIFY_RESTORED: usize = 2127;
const QUIET_HOURS: usize = 2128;
const QUIET_START: usize = 2129;
const QUIET_END: usize = 2130;
const RETENTION_DAYS: [u8; 3] = [7, 30, 90];
const POSITIONS: [Option<WidgetPosition>; 5] = [
    None,
    Some(WidgetPosition::Left),
    Some(WidgetPosition::Right),
    Some(WidgetPosition::Before),
    Some(WidgetPosition::Beside),
];

const SAVE: usize = 2131;
const RESET: usize = 2132;
const SCHEME: usize = 2133;
const COLOR_MODE: usize = 2134;
const WIDGET_STYLE: usize = 2135;
const WIDGET_SIZE: usize = 2136;
const ADAPT_SIZE: usize = 2137;
const STYLE_FALLBACK: usize = 2138;
const ADAPT_DASHBOARD: usize = 2139;
const SHOW_FORECAST: usize = 2140;
const SHOW_PACE: usize = 2141;
const SHOW_TRENDS: usize = 2142;
const SHOW_BUDGET: usize = 2143;
const STALE: usize = 2144;
const EXPIRY: usize = 2145;
const TIMEOUT: usize = 2146;
const HISTORY_DEPENDENCY: usize = 2147;
const SUB_ENABLED: usize = 2148;
const SUB_DATE: usize = 2149;
const SUB_STATUS: usize = 2150;
const SUB_SUMMARY: usize = 2151;
const NAV: usize = 2200;

const FORM_WIDTH: i32 = 340;
const FIELD_WIDTH: i32 = 302;
const FOOTER: i32 = 52;
const STYLE: WINDOW_STYLE = WINDOW_STYLE(WS_CAPTION.0 | WS_SYSMENU.0 | WS_CLIPCHILDREN.0);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct WindowState {
    point: Option<POINT>,
    section: Section,
}

impl WindowState {
    fn parse(value: &str) -> Option<Self> {
        let mut parts = value.split_whitespace();
        let point = Some(POINT {
            x: parts.next()?.parse().ok()?,
            y: parts.next()?.parse().ok()?,
        });
        // Older profiles stored client width and height before the section ID.
        let section = match (parts.next(), parts.next(), parts.next()) {
            (id, None, None) | (_, Some(_), id) => id,
            _ => None,
        }
        .and_then(|part| part.parse().ok())
        .and_then(Section::from_index)
        .unwrap_or_default();
        Some(Self { point, section })
    }
}

pub(super) struct Dialog {
    window: Window,
    appearance: Box<Appearance>,
}

pub(super) struct Placement {
    pub state: WindowState,
    path: Option<PathBuf>,
    writer: Option<(mpsc::Sender<WindowState>, thread::JoinHandle<()>)>,
}

impl Placement {
    pub fn load(config: Option<&Path>) -> Self {
        let path = config.map(|path| {
            let mut name = path.as_os_str().to_owned();
            name.push(".window-position");
            PathBuf::from(name)
        });
        let state = path
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|value| WindowState::parse(&value))
            .unwrap_or_default();
        Self {
            state,
            path,
            writer: None,
        }
    }

    pub fn remember(&mut self, state: WindowState) {
        if self.state == state {
            return;
        }
        self.state = state;
        if self.writer.is_none()
            && let Some(path) = self.path.clone()
        {
            let (send, receive) = mpsc::channel::<WindowState>();
            if let Ok(task) = thread::Builder::new()
                .name("settings-position".into())
                .spawn(move || {
                    for state in receive {
                        let _ = save_position(&path, state);
                    }
                })
            {
                self.writer = Some((send, task));
            }
        }
        if let Some((send, _)) = &self.writer {
            let _ = send.send(state);
        }
    }
}

impl Drop for Placement {
    fn drop(&mut self) {
        if let Some((send, task)) = self.writer.take() {
            drop(send);
            let _ = task.join();
        }
    }
}

fn save_position(path: &Path, state: WindowState) -> std::io::Result<()> {
    use std::io::Write;
    let parent = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    let point = state.point.unwrap_or_default();
    writeln!(temp, "{} {} {}", point.x, point.y, state.section.index())?;
    temp.persist(path)?;
    Ok(())
}

fn window_origin(work: RECT, width: i32, height: i32, saved: Option<POINT>) -> POINT {
    let right = (work.right - width).max(work.left);
    let bottom = (work.bottom - height).max(work.top);
    saved.map_or(
        POINT {
            x: work.left + (right - work.left) / 2,
            y: work.top + (bottom - work.top) / 2,
        },
        |point| POINT {
            x: point.x.clamp(work.left, right),
            y: point.y.clamp(work.top, bottom),
        },
    )
}

fn fit_window(work: RECT, dpi: u32, saved: Option<POINT>, size: [i32; 2]) -> Result<(RECT, u32)> {
    let mut frame = RECT::default();
    // SAFETY: The caller supplies the monitor DPI and the frame rectangle is writable.
    unsafe { AdjustWindowRectExForDpi(&mut frame, STYLE, false, WS_EX_DLGMODALFRAME, dpi)? };
    let [frame_width, frame_height] = [frame.right - frame.left, frame.bottom - frame.top];
    let client_width = (work.right - work.left - frame_width).max(1);
    let client_height = (work.bottom - work.top - frame_height).max(1);
    let layout_dpi = dpi.min(
        (client_width * 96 / size[0])
            .min(client_height * 96 / size[1])
            .max(1) as u32,
    );
    let width = px(size[0], layout_dpi) + frame_width;
    let height = px(size[1], layout_dpi) + frame_height;
    let origin = window_origin(work, width, height, saved);
    Ok((
        RECT {
            left: origin.x,
            top: origin.y,
            right: origin.x + width,
            bottom: origin.y + height,
        },
        layout_dpi,
    ))
}

fn history_dependency_text(locale: &Locale, enabled: bool) -> &'static str {
    if enabled {
        local(
            locale,
            "Прогноз, Usage Pace и мини-графики используют историю лимитов.",
            "Forecast, Usage Pace and mini charts use usage history.",
        )
    } else {
        local(
            locale,
            "Без истории прогноз, Usage Pace и мини-графики не работают. Выбор сохраняется.",
            "Without history, forecast, Usage Pace and mini charts are inactive. Your choices are kept.",
        )
    }
}

pub(super) fn history_storage_status(
    locale: &Locale,
    status: Option<crate::history::Status>,
    collecting: bool,
) -> &'static str {
    use crate::history::Status;
    match status {
        Some(Status::ClearPending) => local(
            locale,
            "Очистка не удалась. Повторим автоматически.",
            "Could not clear history. Will retry automatically.",
        ),
        Some(Status::Cleared) => local(locale, "История очищена", "History cleared"),
        None | Some(Status::Unavailable) => local(
            locale,
            "Хранилище истории недоступно",
            "History storage unavailable",
        ),
        Some(Status::Saving) => local(locale, "Открываем хранилище", "Opening history storage"),
        Some(Status::Ready) if collecting => {
            local(locale, "Сейчас: сбор статистики", "Now: collecting history")
        }
        _ => "",
    }
}

impl Dialog {
    pub fn set_history_message(&self, message: &str) {
        // SAFETY: The UI owns the form and the buffer stays live for SetWindowTextW.
        unsafe {
            if let Ok(status) = GetDlgItem(Some(self.appearance.form), HISTORY_STATUS as i32) {
                let text = wide(message);
                let _ = SetWindowTextW(status, PCWSTR(text.as_ptr()));
            }
        }
    }

    pub fn hwnd(&self) -> HWND {
        self.window.0
    }

    pub fn set_palette(&self, palette: Palette, system_dark: bool) {
        self.appearance.preview.system_dark(system_dark);
        self.appearance.set_palette(self.hwnd(), palette);
        self.appearance.redraw(self.hwnd());
    }

    pub fn show(&self) {
        // SAFETY: This live window is owned by the calling UI thread.
        unsafe {
            let _ = ShowWindow(self.hwnd(), SW_SHOW);
            let _ = SetForegroundWindow(self.hwnd());
        }
    }

    pub fn placement(&self) -> Option<WindowState> {
        // SAFETY: The window is owned by the UI thread and the output buffers are valid.
        unsafe {
            let mut rect = RECT::default();
            GetWindowRect(self.hwnd(), &mut rect).ok()?;
            Some(WindowState {
                point: Some(POINT {
                    x: rect.left,
                    y: rect.top,
                }),
                section: self.appearance.section(),
            })
        }
    }

    /// Update the binding atomically from the UI thread; never retain an old account's date.
    pub fn bind_subscription(&self, date: &str, editable: bool, locale: &Locale) {
        let message = if editable {
            local(
                locale,
                "Дата указывается вручную. Очистите поле, чтобы удалить её. При отключении приложение попытается удалить сохранённую дату.",
                "Manual date. Clear the field to remove it. Turning off monitoring requests deletion of the saved date.",
            )
        } else {
            local(
                locale,
                "Чтобы задать дату, включите мониторинг, нажмите «Применить» и подключите платный аккаунт ChatGPT.",
                "To enter a date, enable monitoring, click Apply, and connect a paid ChatGPT account.",
            )
        };
        // SAFETY: Both controls and strings live through the synchronous calls.
        unsafe {
            if let Ok(edit) = GetDlgItem(Some(self.appearance.form), SUB_DATE as i32) {
                let _ = SetWindowTextW(edit, PCWSTR(wide(date).as_ptr()));
                self.appearance.subscription_editable.set(editable);
                self.appearance.sync_subscription_draft();
            }
        }
        self.subscription_message(message);
    }

    pub fn subscription_message(&self, message: &str) {
        // SAFETY: Status text is copied synchronously by the form's static control.
        unsafe {
            if let Ok(label) = GetDlgItem(Some(self.appearance.form), SUB_STATUS as i32) {
                let _ = SetWindowTextW(label, PCWSTR(wide(message).as_ptr()));
            }
        }
    }

    pub fn subscription_summary(&self, text: &str) {
        // SAFETY: SetWindowText copies the text into this form's read-only summary.
        unsafe {
            if let Ok(label) = GetDlgItem(Some(self.appearance.form), SUB_SUMMARY as i32) {
                let _ = SetWindowTextW(label, PCWSTR(wide(text).as_ptr()));
            }
        }
    }

    pub fn manual_date(&self) -> String {
        // SAFETY: The edit is owned by this form; the fixed buffer bounds all reads.
        unsafe {
            let Ok(edit) = GetDlgItem(Some(self.appearance.form), SUB_DATE as i32) else {
                return String::new();
            };
            let mut buf = [0u16; 32];
            let n = GetWindowTextW(edit, &mut buf).max(0) as usize;
            String::from_utf16_lossy(&buf[..n])
        }
    }

    pub fn update_monitors(&self, monitors: Option<Vec<super::monitor_manager::MonitorInfo>>) {
        self.appearance.monitor_editor.borrow_mut().update(monitors);
    }

    pub fn show_monitors(&self) {
        let _ = self.appearance.select(self.hwnd(), Section::Monitors);
        // SAFETY: The navigation button belongs to this UI thread and is visible.
        unsafe {
            if let Ok(nav) = GetDlgItem(Some(self.hwnd()), (NAV + Section::Monitors.index()) as i32)
            {
                let _ = SetFocus(Some(nav));
            }
        }
    }

    pub fn reset_section(&self, section: usize, locale: &Locale) {
        let Some(section) = Section::from_index(section) else {
            return;
        };
        if section == Section::Monitors {
            self.appearance.monitor_editor.borrow_mut().reset();
        }
        for field in fields(section, &Config::default(), locale) {
            // SAFETY: All field controls are children owned by this UI thread.
            if let Ok(hwnd) = unsafe { GetDlgItem(Some(self.appearance.form), field.id as i32) } {
                field.value.write(hwnd);
            }
        }
        if section == Section::Subscription {
            self.appearance.sync_subscription_draft();
        }
        if section == Section::General {
            self.appearance.sync_history_draft();
        }
        self.appearance.relayout(self.hwnd());
    }

    pub fn dismiss_dropdown(&self) -> bool {
        self.appearance.dismiss_dropdown()
    }

    pub fn open(
        owner: HWND,
        config: &Config,
        path: Option<&Path>,
        saved: WindowState,
        tokens: &Tokens,
        palette: Palette,
        system_dark: bool,
    ) -> Result<Self> {
        let dialog = Self::create(owner, config, path, saved, tokens, palette, system_dark)?;
        dialog.show();
        // SAFETY: The navigation control belongs to the shown dialog on this UI thread.
        unsafe {
            if let Ok(nav) = GetDlgItem(Some(dialog.hwnd()), (NAV + saved.section.index()) as i32) {
                let _ = SetFocus(Some(nav));
            }
        }
        Ok(dialog)
    }

    fn create(
        owner: HWND,
        config: &Config,
        path: Option<&Path>,
        saved: WindowState,
        tokens: &Tokens,
        palette: Palette,
        system_dark: bool,
    ) -> Result<Self> {
        let t = |ru, en| local(&config.ui.locale, ru, en);
        // SAFETY: HWND creation, class registration and synchronous control messages
        // are confined to the owner thread and all string buffers outlive the calls.
        unsafe {
            let module = HINSTANCE(GetModuleHandleW(None)?.0);
            let class = WNDCLASSW {
                lpfnWndProc: Some(dialog_proc),
                hInstance: module,
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                hbrBackground: GetSysColorBrush(COLOR_WINDOW),
                lpszClassName: CLASS,
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err(Error::from_thread());
            }
            let target = saved
                .point
                .map(|point| MonitorFromPoint(point, MONITOR_DEFAULTTONULL))
                .filter(|monitor| !monitor.is_invalid());
            let monitor = target
                .unwrap_or_else(|| MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY));
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            GetMonitorInfoW(monitor, &mut info).ok()?;
            let title = wide(t("Настройки Codex Usage", "Codex Usage settings"));
            let hwnd = CreateWindowExW(
                WS_EX_DLGMODALFRAME,
                CLASS,
                PCWSTR(title.as_ptr()),
                STYLE,
                info.rcWork.left,
                info.rcWork.top,
                1,
                1,
                Some(owner),
                None,
                Some(module),
                None,
            )?;
            let window = Window(hwnd);
            let (bounds, dpi) = fit_window(
                info.rcWork,
                GetDpiForWindow(hwnd),
                saved.point.filter(|_| target.is_some()),
                tokens.settings.window_size,
            )?;
            SetWindowPos(
                hwnd,
                None,
                bounds.left,
                bounds.top,
                bounds.right - bounds.left,
                bounds.bottom - bounds.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )?;
            let form_window = |parent| {
                CreateWindowExW(
                    WS_EX_CONTROLPARENT,
                    CLASS,
                    PCWSTR::null(),
                    WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
                    0,
                    0,
                    0,
                    0,
                    Some(parent),
                    None,
                    Some(module),
                    None,
                )
            };
            let viewport = form_window(hwnd)?;
            let form = form_window(viewport)?;
            let controls = RefCell::new(Vec::new());
            let page = Cell::new(None);
            let heights = Cell::new([[0; 2]; 10]);
            let control = |class, text: &[u16], id, style: WINDOW_STYLE, bounds: [i32; 4], kind| {
                let handle = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    class,
                    PCWSTR(text.as_ptr()),
                    WS_CHILD | WS_VISIBLE | style,
                    0,
                    0,
                    0,
                    0,
                    Some(if page.get().is_some() { form } else { hwnd }),
                    (id != 0).then_some(HMENU(id as *mut _)),
                    Some(module),
                    None,
                )?;
                controls.borrow_mut().push(Control {
                    handle,
                    bounds,
                    kind,
                    page: page.get(),
                    placed: Cell::new(None),
                });
                Ok::<_, Error>(handle)
            };
            let label = |text: &str, bounds, kind, flags| {
                control(
                    w!("STATIC"),
                    &wide(text),
                    0,
                    WINDOW_STYLE(SS_NOPREFIX.0 | flags),
                    bounds,
                    kind,
                )
            };
            let field_label = |text, x, y, width| label(text, [x, y, width, 17], Kind::Body, 0);
            let combo = |id, caption, x, y, options: &[&str], selected| -> Result<HWND> {
                field_label(caption, x, y, FIELD_WIDTH)?;
                let ctrl = control(
                    w!("COMBOBOX"),
                    &[0],
                    id,
                    WS_TABSTOP
                        | WS_VSCROLL
                        | WINDOW_STYLE(
                            (CBS_DROPDOWNLIST | CBS_OWNERDRAWFIXED | CBS_HASSTRINGS) as u32,
                        ),
                    [x, y + 17, FIELD_WIDTH, 28],
                    Kind::Combo,
                )?;
                for option in options {
                    let text = wide(option);
                    SendMessageW(
                        ctrl,
                        CB_ADDSTRING,
                        None,
                        Some(LPARAM(text.as_ptr() as isize)),
                    );
                }
                SendMessageW(ctrl, CB_SETCURSEL, Some(WPARAM(selected)), None);
                Ok(ctrl)
            };
            let edit = |id, caption, text: &[u16], x, y, width, numeric| -> Result<()> {
                field_label(caption, x, y, width)?;
                let style = WS_TABSTOP
                    | WINDOW_STYLE((ES_AUTOHSCROLL | if numeric { ES_NUMBER } else { 0 }) as u32);
                control(
                    w!("EDIT"),
                    text,
                    id,
                    style,
                    [x, y + 17, width, 28],
                    Kind::Edit,
                )?;
                Ok(())
            };
            let checkbox = |id, caption, checked, bounds| -> Result<()> {
                let ctrl = control(
                    w!("BUTTON"),
                    &wide(caption),
                    id,
                    WS_TABSTOP | WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
                    bounds,
                    Kind::Check,
                )?;
                SendMessageW(ctrl, BM_SETCHECK, Some(WPARAM(usize::from(checked))), None);
                Ok(())
            };
            for (row, section) in Section::ALL.into_iter().enumerate() {
                control(
                    w!("BUTTON"),
                    &wide(section.title(&config.ui.locale)),
                    NAV + section.index(),
                    WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
                    [8, 14 + row as i32 * 38, 0, 34],
                    Kind::Navigation(section),
                )?;
            }
            for section in Section::ALL {
                page.set(Some(section));
                label(
                    section.title(&config.ui.locale),
                    [16, 16, 336, 30],
                    Kind::Title,
                    0,
                )?;
                let mut x = 22;
                let mut y = 66;
                let mut left_height = None;
                for field in fields(section, config, &config.ui.locale) {
                    if field.id == HISTORY {
                        left_height = Some(y + 16);
                        x += FORM_WIDTH;
                        y = 66;
                        label("Smart Monitor", [x, y, FIELD_WIDTH, 22], Kind::Section, 0)?;
                        y += 32;
                    }
                    let height = field.height();
                    match field.value {
                        Value::Choice(options, selected) => {
                            combo(field.id, field.label, x, y, &options, selected)?;
                        }
                        Value::Check(checked) => {
                            checkbox(field.id, field.label, checked, [x, y, FIELD_WIDTH, 28])?
                        }
                        Value::Edit(text, numeric) => {
                            edit(field.id, field.label, &text, x, y, FIELD_WIDTH, numeric)?
                        }
                    }
                    y += height;
                    if field.id == HISTORY {
                        control(
                            w!("STATIC"),
                            &[0],
                            HISTORY_DEPENDENCY,
                            WINDOW_STYLE(SS_NOPREFIX.0),
                            [x, y, FIELD_WIDTH, 42],
                            Kind::Hint,
                        )?;
                        y += 46;
                    }
                }
                match section {
                    Section::General => {
                        control(
                            w!("BUTTON"),
                            &wide(t("Очистить историю", "Clear history")),
                            CLEAR_SAMPLES,
                            WS_TABSTOP,
                            [x, y, 152, 28],
                            Kind::Button,
                        )?;
                        control(
                            w!("STATIC"),
                            &[0],
                            HISTORY_STATUS,
                            WINDOW_STYLE(SS_NOPREFIX.0),
                            [x, y + 34, FIELD_WIDTH, 20],
                            Kind::Hint,
                        )?;
                        y += 58;
                    }
                    Section::Subscription => {
                        control(
                            w!("STATIC"),
                            &[0],
                            SUB_STATUS,
                            WINDOW_STYLE(SS_NOPREFIX.0),
                            [x, y + 8, FIELD_WIDTH, 98],
                            Kind::Hint,
                        )?;
                        control(
                            w!("STATIC"),
                            &[0],
                            SUB_SUMMARY,
                            WINDOW_STYLE(SS_NOPREFIX.0),
                            [x, y + 100, FIELD_WIDTH, 132],
                            Kind::Body,
                        )?;
                        y += 240;
                    }
                    Section::Monitors => {
                        use monitor_editor as m;
                        combo(
                            m::MODE,
                            t("Размещение", "Placement"),
                            22,
                            y,
                            &[
                                t("Основной", "Primary"),
                                t("Выбранный", "Selected"),
                                t("Все", "All"),
                                t("Индивидуально", "Custom"),
                            ],
                            0,
                        )?;
                        y += 52;
                        control(
                            w!("STATIC"),
                            &[0],
                            m::STATUS,
                            WINDOW_STYLE(SS_NOPREFIX.0),
                            [22, y, FIELD_WIDTH, 38],
                            Kind::Hint,
                        )?;
                        y += 42;
                        combo(
                            m::SELECTED,
                            t(
                                "Монитор для режима «Выбранный»",
                                "Monitor for Selected mode",
                            ),
                            22,
                            y,
                            &[],
                            0,
                        )?;
                        y += 56;
                        combo(
                            m::TARGET,
                            t("Изменить параметры монитора", "Edit monitor settings"),
                            22,
                            y,
                            &[],
                            0,
                        )?;
                        y += 49;
                        checkbox(
                            m::ENABLED,
                            t("Показывать виджет", "Show widget"),
                            true,
                            [22, y, FIELD_WIDTH, 28],
                        )?;
                        y += 36;
                        let inherit = t("Наследовать", "Inherit");
                        let flags = [inherit, t("Включено", "On"), t("Выключено", "Off")];
                        for (id, caption, options) in [
                            (
                                m::STYLE,
                                t("Стиль", "Style"),
                                &[
                                    inherit,
                                    "Dual Bar",
                                    "Dual Ring",
                                    "Minimal",
                                    "Extended",
                                    "Trend Bar",
                                ][..],
                            ),
                            (
                                m::SIZE,
                                t("Размер", "Size"),
                                &[inherit, "S", "M", "L", t("Авто", "Auto")][..],
                            ),
                            (
                                m::POSITION,
                                t("Положение", "Position"),
                                &[
                                    inherit,
                                    t("Авто", "Auto"),
                                    t("Слева", "Left"),
                                    t("Справа", "Right"),
                                    t("Перед значками", "Before app icons"),
                                    t("Рядом со значками", "Beside app icons"),
                                ][..],
                            ),
                            (
                                m::ADAPT,
                                t(
                                    "Уменьшать при нехватке места",
                                    "Reduce size when space is limited",
                                ),
                                &flags,
                            ),
                            (
                                m::FALLBACK,
                                t("Переходить к Minimal", "Allow fallback to Minimal"),
                                &flags,
                            ),
                        ] {
                            combo(id, caption, 22, y, options, 0)?;
                            y += 56;
                        }
                    }
                    Section::About => {
                        label(
                            &format!("Codex Usage Monitor {}", env!("CARGO_PKG_VERSION")),
                            [22, y, FIELD_WIDTH, 24],
                            Kind::Section,
                            0,
                        )?;
                        label(
                            t("Файл конфигурации", "Configuration file"),
                            [22, y + 36, FIELD_WIDTH, 18],
                            Kind::Body,
                            0,
                        )?;
                        let config_path =
                            path.map_or_else(|| "—".into(), |p| p.display().to_string());
                        label(
                            &config_path,
                            [22, y + 60, FIELD_WIDTH, 36],
                            Kind::Hint,
                            SS_PATHELLIPSIS.0,
                        )?;
                        label(
                            "https://github.com/denwir/CodexUsageMonitor",
                            [22, y + 100, FIELD_WIDTH, 22],
                            Kind::Body,
                            0,
                        )?;
                        label(
                            "GPL-3.0-only",
                            [22, y + 128, FIELD_WIDTH, 20],
                            Kind::Body,
                            0,
                        )?;
                        y += 156;
                    }
                    _ => {}
                }
                if section.has_preview() {
                    let (x, top) = if section == Section::Dashboard {
                        (22, y + 8)
                    } else {
                        (preview::X + 22, 66)
                    };
                    label(
                        t("Демонстрационные данные", "Demo data"),
                        [x, top, FIELD_WIDTH, 21],
                        Kind::Section,
                        0,
                    )?;
                    combo(
                        preview::SCENARIO + section.index(),
                        t("Сценарий", "Scenario"),
                        x,
                        top + 28,
                        &preview::labels(&config.ui.locale),
                        0,
                    )?;
                    if section != Section::Dashboard {
                        combo(
                            preview::TASKBAR + section.index(),
                            t("Фон панели задач", "Taskbar background"),
                            x,
                            top + 73,
                            &[t("Светлый", "Light"), t("Тёмный", "Dark")],
                            usize::from(system_dark),
                        )?;
                    } else {
                        checkbox(
                            preview::FULL + section.index(),
                            t("Полный размер Dashboard", "Full Dashboard size"),
                            false,
                            [x, top + 77, FIELD_WIDTH, 28],
                        )?;
                        y = top + 105;
                    }
                }
                let mut pages = heights.get();
                let height = y + 16;
                pages[section.index()] = left_height.map_or([height, 0], |left| [left, height]);
                heights.set(pages);
            }
            page.set(None);
            for (id, caption, x, width) in [
                (RESET, t("Сбросить раздел", "Reset section"), 16, 140),
                (CANCEL, t("Отмена", "Cancel"), -316, 96),
                (APPLY, t("Применить", "Apply"), -212, 96),
                (SAVE, t("Сохранить", "Save"), -108, 92),
            ] {
                control(
                    w!("BUTTON"),
                    &wide(caption),
                    id,
                    WS_TABSTOP,
                    [x, 11, width, 30],
                    Kind::Button,
                )?;
            }
            let appearance = Box::new(Appearance::new(
                tokens,
                palette,
                dpi,
                controls.into_inner(),
                [viewport, form],
                appearance::Pages {
                    selected: saved.section,
                    locale: config.ui.locale,
                    heights: heights.get(),
                    monitors: monitor_editor::Editor::new(
                        form,
                        config.ui.monitors.clone(),
                        config.ui.locale,
                    ),
                },
                preview::Preview::new(system_dark)?,
            )?);
            let dialog = Self { window, appearance };
            dialog.appearance.attach(hwnd)?;
            dialog.update_monitors(None);
            Ok(dialog)
        }
    }

    pub fn read(&self, current: &Config) -> std::result::Result<Config, &'static str> {
        let t = |ru, en| local(&current.ui.locale, ru, en);
        let invalid = t(
            "Проверьте числовые поля и пороги.",
            "Check the numbers and thresholds.",
        );
        // SAFETY: The controls are children of the owned dialog. String buffers are sized
        // by GetWindowTextLengthW and remain valid through GetWindowTextW.
        unsafe {
            let item = |id| GetDlgItem(Some(self.appearance.form), id as i32).map_err(|_| invalid);
            let text = |id| -> std::result::Result<Vec<u16>, &'static str> {
                let ctrl = item(id)?;
                let mut value = vec![0; GetWindowTextLengthW(ctrl).max(0) as usize + 1];
                let length = GetWindowTextW(ctrl, &mut value).max(0) as usize;
                value.truncate(length);
                Ok(value)
            };
            let number = |id| {
                String::from_utf16_lossy(&text(id)?)
                    .parse::<u64>()
                    .map_err(|_| invalid)
            };
            let choice = |id| Ok(SendMessageW(item(id)?, CB_GETCURSEL, None, None).0);
            let checked = |id| Ok(SendMessageW(item(id)?, BM_GETCHECK, None, None).0 == 1);
            let mut next = current.clone();
            next.subscription.enabled = checked(SUB_ENABLED)?;
            next.ui.monitors = self.appearance.monitor_editor.borrow().read();
            next.ui.appearance.color_scheme = *ColorScheme::ALL
                .get(choice(SCHEME)? as usize)
                .ok_or(invalid)?;
            next.ui.appearance.color_mode = *COLOR_MODES
                .get(choice(COLOR_MODE)? as usize)
                .ok_or(invalid)?;
            next.ui.widget.style = *STYLES.get(choice(WIDGET_STYLE)? as usize).ok_or(invalid)?;
            next.ui.widget.size = *SIZES.get(choice(WIDGET_SIZE)? as usize).ok_or(invalid)?;
            next.ui.widget.adaptive_size = checked(ADAPT_SIZE)?;
            next.ui.widget.allow_style_fallback = checked(STYLE_FALLBACK)?;
            next.ui.dashboard.adaptive_layout = checked(ADAPT_DASHBOARD)?;
            next.ui.dashboard.show_forecast = checked(SHOW_FORECAST)?;
            next.ui.dashboard.show_pace = checked(SHOW_PACE)?;
            next.ui.dashboard.show_trends = checked(SHOW_TRENDS)?;
            next.ui.dashboard.show_weekly_budget = checked(SHOW_BUDGET)?;
            next.provider.stale_seconds = number(STALE)?;
            next.provider.cache_expiry_seconds = number(EXPIRY)?;
            next.provider.request_timeout_seconds = number(TIMEOUT)?;
            next.ui.theme = match choice(THEME)? {
                0 => Theme::System,
                1 => Theme::Light,
                2 => Theme::Dark,
                _ => return Err(invalid),
            };
            next.ui.mode = if choice(MODE)? == 1 {
                Mode::Tray
            } else {
                Mode::Auto
            };
            next.ui.position = *POSITIONS.get(choice(POSITION)? as usize).ok_or(invalid)?;
            next.ui.locale = if choice(LANGUAGE)? == 1 {
                Locale::English
            } else {
                Locale::Russian
            };
            next.provider.refresh_seconds = number(INTERVAL)?;
            next.limits.warning_percent = u8::try_from(number(WARNING)?).map_err(|_| invalid)?;
            next.limits.critical_percent = u8::try_from(number(CRITICAL)?).map_err(|_| invalid)?;
            next.general.autostart = checked(AUTOSTART)?;
            next.general.notifications = checked(NOTIFICATIONS)?;
            next.history.enabled = checked(HISTORY)?;
            next.analytics.forecast_enabled = checked(FORECAST)?;
            next.analytics.pace_enabled = checked(PACE)?;
            next.analytics.mini_charts_enabled = checked(CHARTS)?;
            next.ui.dashboard.mode = *DASHBOARD_MODES
                .get(choice(POPUP_MODE)? as usize)
                .ok_or(invalid)?;
            let smart = &mut next.notifications.smart;
            smart.forecast_risk = checked(NOTIFY_FORECAST)?;
            smart.limit_exhausted = checked(NOTIFY_EXHAUSTED)?;
            smart.limit_reset = checked(NOTIFY_RESET)?;
            smart.high_usage_pace = checked(NOTIFY_PACE)?;
            smart.usage_spike = checked(NOTIFY_SPIKE)?;
            smart.connection_lost = checked(NOTIFY_LOST)?;
            smart.connection_restored = checked(NOTIFY_RESTORED)?;
            let quiet = &mut next.notifications.quiet_hours;
            quiet.enabled = checked(QUIET_HOURS)?;
            quiet.start = String::from_utf16_lossy(&text(QUIET_START)?)
                .trim()
                .to_owned();
            quiet.end = String::from_utf16_lossy(&text(QUIET_END)?)
                .trim()
                .to_owned();
            next.history.retention_days = *RETENTION_DAYS
                .get(choice(RETENTION)? as usize)
                .ok_or(invalid)?;
            let path = text(EXECUTABLE)?;
            next.provider.executable =
                (!path.is_empty()).then(|| PathBuf::from(OsString::from_wide(&path)));
            next.validate().map_err(|error| {
                if error == crate::config::ConfigIssue::InvalidQuietHours {
                    t(
                        "Введите время тихих часов в формате ЧЧ:ММ.",
                        "Enter quiet hours in HH:MM format.",
                    )
                } else {
                    invalid
                }
            })?;
            Ok(next)
        }
    }
}

unsafe extern "system" fn dialog_proc(
    hwnd: HWND,
    message: u32,
    key: WPARAM,
    param: LPARAM,
) -> LRESULT {
    let (notify, action) = match message {
        WM_CLOSE => (CLOSE_SETTINGS, 0),
        WM_COMMAND if matches!(key.0 & 0xFFFF, APPLY | SAVE) => {
            (SAVE_SETTINGS, usize::from(key.0 & 0xFFFF == SAVE))
        }
        WM_COMMAND if key.0 & 0xFFFF == CANCEL => (CLOSE_SETTINGS, 1),
        WM_COMMAND if key.0 & 0xFFFF == RESET => (CLOSE_SETTINGS, 2),
        WM_COMMAND if key.0 & 0xFFFF == CLEAR_SAMPLES => (CLEAR_HISTORY, 0),
        // SAFETY: The callback is on the UI thread and the dialog owns the attached appearance.
        _ => return unsafe { appearance::dispatch(hwnd, message, key, param) },
    };
    // SAFETY: The owner is obtained from USER32 and no pointers are sent in messages.
    unsafe {
        let root = GetAncestor(hwnd, GA_ROOT);
        if let Ok(owner) = GetWindow(root, GW_OWNER) {
            let section = if action == 2 {
                appearance::section_at(root).map_or(-1, |section| section.index() as isize)
            } else {
                0
            };
            let _ = PostMessageW(Some(owner), notify, WPARAM(action), LPARAM(section));
        }
    }
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subscription_form_is_opt_in_and_clears_the_previous_accounts_date() {
        use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
        let config = Config::default();
        let tokens = Tokens::load().unwrap();
        // SAFETY: These synthetic settings and hidden windows are local to the test thread.
        unsafe {
            let owner = Window(
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("STATIC"),
                    PCWSTR::null(),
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
            let dialog = Dialog::create(
                owner.0,
                &config,
                None,
                WindowState::default(),
                &tokens,
                tokens.themes.light,
                false,
            )
            .unwrap();
            let form = dialog.appearance.form;
            let check = GetDlgItem(Some(form), SUB_ENABLED as i32).unwrap();
            let edit = GetDlgItem(Some(form), SUB_DATE as i32).unwrap();
            assert!(!dialog.read(&config).unwrap().subscription.enabled);
            assert!(!IsWindowEnabled(edit).as_bool());
            SendMessageW(check, BM_SETCHECK, Some(WPARAM(1)), None);
            dialog.bind_subscription("2030-04-15", true, &Locale::English);
            assert!(dialog.read(&config).unwrap().subscription.enabled);
            assert_eq!(dialog.manual_date(), "2030-04-15");
            assert!(IsWindowEnabled(edit).as_bool());
            dialog.bind_subscription("", false, &Locale::English);
            assert!(dialog.manual_date().is_empty());
            assert!(!IsWindowEnabled(edit).as_bool());
        }
    }

    #[test]
    fn history_draft_disables_analytics_without_changing_preferences_or_blocking_clear() {
        use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;

        let mut config = Config::default();
        config.analytics.pace_enabled = false;
        let tokens = Tokens::load().unwrap();
        // SAFETY: All controls and messages are confined to a hidden test window on this
        // thread. No application window, config file, or history database is involved.
        unsafe {
            let owner = Window(
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("STATIC"),
                    PCWSTR::null(),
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
            let dialog = Dialog::create(
                owner.0,
                &config,
                None,
                WindowState::default(),
                &tokens,
                tokens.themes.dark,
                true,
            )
            .unwrap();
            let form = dialog.appearance.form;
            let item = |id| GetDlgItem(Some(form), id as i32).unwrap();
            let history = item(HISTORY);
            let clear = item(CLEAR_SAMPLES);
            let hint = item(HISTORY_DEPENDENCY);
            let text = || {
                let mut value = vec![0; GetWindowTextLengthW(hint) as usize + 1];
                let copied = GetWindowTextW(hint, &mut value) as usize;
                String::from_utf16_lossy(&value[..copied])
            };
            let draft_history = |enabled| {
                SendMessageW(
                    history,
                    BM_SETCHECK,
                    Some(WPARAM(usize::from(enabled))),
                    None,
                );
                SendMessageW(
                    form,
                    WM_COMMAND,
                    Some(WPARAM(HISTORY)),
                    Some(LPARAM(history.0 as isize)),
                );
            };
            let checkboxes = [FORECAST, PACE, CHARTS];
            assert_eq!(text(), history_dependency_text(&config.ui.locale, true));
            assert!(
                checkboxes
                    .iter()
                    .all(|&id| IsWindowEnabled(item(id)).as_bool())
            );
            draft_history(false);
            assert!(
                checkboxes
                    .iter()
                    .all(|&id| !IsWindowEnabled(item(id)).as_bool())
            );
            assert_eq!(text(), history_dependency_text(&config.ui.locale, false));
            assert!(IsWindowEnabled(clear).as_bool());
            assert_ne!(GetWindowLongPtrW(clear, GWL_STYLE) as u32 & WS_TABSTOP.0, 0);
            let draft = dialog.read(&config).unwrap();
            assert!(config.history.enabled);
            assert!(!draft.history.enabled);
            assert_eq!(draft.analytics, config.analytics);
            assert_eq!(SendMessageW(item(FORECAST), BM_GETCHECK, None, None).0, 1);
            assert_eq!(SendMessageW(item(PACE), BM_GETCHECK, None, None).0, 0);

            SendMessageW(
                form,
                WM_COMMAND,
                Some(WPARAM(CLEAR_SAMPLES)),
                Some(LPARAM(clear.0 as isize)),
            );
            let mut message = MSG::default();
            assert!(
                PeekMessageW(
                    &mut message,
                    Some(owner.0),
                    CLEAR_HISTORY,
                    CLEAR_HISTORY,
                    PM_REMOVE
                )
                .as_bool()
            );

            draft_history(true);
            assert!(
                checkboxes
                    .iter()
                    .all(|&id| IsWindowEnabled(item(id)).as_bool())
            );
            assert_eq!(dialog.read(&config).unwrap().analytics, config.analytics);
            draft_history(false);
            dialog.reset_section(Section::General.index(), &config.ui.locale);
            assert!(
                checkboxes
                    .iter()
                    .all(|&id| IsWindowEnabled(item(id)).as_bool())
            );
            assert_eq!(text(), history_dependency_text(&config.ui.locale, true));
            assert_eq!(
                dialog.read(&config).unwrap().analytics,
                Config::default().analytics
            );
        }
    }

    #[test]
    fn monitor_picker_distinguishes_first_scan_from_disconnected_selection() {
        let mut config = Config::default();
        config.ui.locale = Locale::English;
        config.ui.monitors.mode = crate::config::MonitorMode::Selected;
        config.ui.monitors.selected = Some("saved-id".into());
        let tokens = Tokens::load().unwrap();
        let dialog = Dialog::create(
            HWND::default(),
            &config,
            None,
            WindowState::default(),
            &tokens,
            tokens.themes.dark,
            true,
        )
        .unwrap();
        let label = || {
            // SAFETY: Read the hidden test dialog's own static child on its UI thread.
            unsafe {
                let child = GetDlgItem(Some(dialog.appearance.form), monitor_editor::STATUS as i32)
                    .unwrap();
                let mut buf = vec![0; GetWindowTextLengthW(child) as usize + 1];
                let len = GetWindowTextW(child, &mut buf) as usize;
                String::from_utf16_lossy(&buf[..len])
            }
        };
        assert_eq!(label(), "Monitor list not available yet");
        dialog.update_monitors(Some(Vec::new()));
        assert_eq!(label(), "Selected monitor unavailable. Use the tray icon.");
        assert_eq!(
            dialog.read(&config).unwrap().ui.monitors.selected,
            config.ui.monitors.selected
        );
    }

    #[test]
    fn history_dependency_and_storage_messages_are_distinct_in_both_languages() {
        use crate::history::Status;
        for locale in [Locale::Russian, Locale::English] {
            let enabled = history_dependency_text(&locale, true);
            let disabled = history_dependency_text(&locale, false);
            assert_ne!(enabled, disabled);
            assert!(enabled.contains("Usage Pace") && disabled.contains("Usage Pace"));
            let unavailable = history_storage_status(&locale, Some(Status::Unavailable), false);
            assert_eq!(history_storage_status(&locale, None, false), unavailable);
            let collecting = history_storage_status(&locale, Some(Status::Ready), true);
            let cleared = history_storage_status(&locale, Some(Status::Cleared), false);
            assert_ne!(unavailable, collecting);
            assert_ne!(cleared, unavailable);
            assert_eq!(
                history_storage_status(&locale, Some(Status::Disabled), false),
                ""
            );
            assert!(!cleared.is_empty());
        }
    }

    #[test]
    fn high_dpi_settings_fit_the_available_work_area() {
        let work = RECT {
            left: -1280,
            top: 0,
            right: 0,
            bottom: 720,
        };
        let size = Tokens::load().unwrap().settings.window_size;
        let (bounds, dpi) = fit_window(work, 192, Some(POINT { x: -180, y: 450 }), size).unwrap();
        assert!(dpi < 192);
        assert_eq!(bounds.bottom, work.bottom);
        assert_eq!(bounds.right, work.right);
        assert!(bounds.left >= work.left && bounds.top >= work.top);
        let mut client = bounds;
        // SAFETY: Adjust the writable rectangle for the test window's native style and DPI.
        unsafe {
            AdjustWindowRectExForDpi(&mut client, STYLE, false, WS_EX_DLGMODALFRAME, 192).unwrap()
        };
        let frame_width = (client.right - client.left) - (bounds.right - bounds.left);
        let frame_height = (client.bottom - client.top) - (bounds.bottom - bounds.top);
        assert_eq!(bounds.right - bounds.left - frame_width, px(size[0], dpi));
        assert_eq!(bounds.bottom - bounds.top - frame_height, px(size[1], dpi));
    }

    #[test]
    fn settings_position_survives_restart_and_stays_in_the_work_area() {
        let directory = tempfile::tempdir().unwrap();
        let config = directory.path().join("config.toml");
        let work = RECT {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1040,
        };
        let mut placement = Placement::load(Some(&config));
        assert_eq!(
            window_origin(work, 620, 420, placement.state.point),
            POINT { x: -1270, y: 310 }
        );
        let state = WindowState {
            point: Some(POINT { x: -850, y: 900 }),
            section: Section::Dashboard,
        };
        placement.remember(state);
        drop(placement);
        let restored = Placement::load(Some(&config));
        assert_eq!(restored.state.point, Some(POINT { x: -850, y: 900 }));
        assert_eq!(
            window_origin(work, 620, 420, restored.state.point),
            POINT { x: -850, y: 620 }
        );
        assert_eq!(restored.state, state);
        assert_eq!(
            WindowState::parse("-180 450").unwrap().section,
            Section::General
        );
        assert_eq!(WindowState::parse("-850 900 850 580 3"), Some(state));
        assert_eq!(
            WindowState::parse("-850 900 850 580 5").unwrap().section,
            Section::General
        );
        assert_eq!(Section::from_index(2), Some(Section::Appearance));
        assert_eq!(
            Section::from_index(Section::Dashboard.index()),
            Some(Section::Dashboard)
        );
        assert!(!config.exists());
    }
}
