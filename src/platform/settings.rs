mod appearance;

use std::{
    cell::RefCell,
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
    config::{Config, Locale, Mode, PopupMode, Theme, WidgetPosition},
    ui::{Palette, Tokens, px},
};
use appearance::{Appearance, Control, Kind};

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

const WIDTH: i32 = 620;
const HEIGHT: i32 = 852;
const FORM_HEIGHT: i32 = 805;
const STYLE: WINDOW_STYLE = WINDOW_STYLE(WS_CAPTION.0 | WS_SYSMENU.0 | WS_CLIPCHILDREN.0);
const PANELS: [[i32; 4]; 5] = [
    [16, 42, 588, 122],
    [16, 169, 588, 99],
    [16, 273, 588, 136],
    [16, 414, 588, 181],
    [16, 600, 588, 195],
];

pub(super) struct Dialog {
    window: Window,
    appearance: Box<Appearance>,
}

pub(super) struct Placement {
    pub point: Option<POINT>,
    path: Option<PathBuf>,
    writer: Option<(mpsc::Sender<POINT>, thread::JoinHandle<()>)>,
}

impl Placement {
    pub fn load(config: Option<&Path>) -> Self {
        let path = config.map(|path| {
            let mut name = path.as_os_str().to_owned();
            name.push(".window-position");
            PathBuf::from(name)
        });
        let point = path
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|value| {
                let (x, y) = value.trim().split_once(' ')?;
                Some(POINT {
                    x: x.parse().ok()?,
                    y: y.parse().ok()?,
                })
            });
        Self {
            point,
            path,
            writer: None,
        }
    }

    pub fn remember(&mut self, point: POINT) {
        if self.point == Some(point) {
            return;
        }
        self.point = Some(point);
        if self.writer.is_none()
            && let Some(path) = self.path.clone()
        {
            let (send, receive) = mpsc::channel::<POINT>();
            if let Ok(task) = thread::Builder::new()
                .name("settings-position".into())
                .spawn(move || {
                    for point in receive {
                        let _ = save_position(&path, point.x, point.y);
                    }
                })
            {
                self.writer = Some((send, task));
            }
        }
        if let Some((send, _)) = &self.writer {
            let _ = send.send(point);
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

fn save_position(path: &Path, x: i32, y: i32) -> std::io::Result<()> {
    use std::io::Write;
    let parent = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    writeln!(temp, "{x} {y}")?;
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

fn fit_window(work: RECT, dpi: u32, saved: Option<POINT>) -> Result<RECT> {
    let mut bounds = RECT {
        right: px(WIDTH, dpi),
        bottom: px(HEIGHT, dpi),
        ..Default::default()
    };
    // SAFETY: The caller supplies the monitor DPI and bounds is writable.
    unsafe { AdjustWindowRectExForDpi(&mut bounds, STYLE, false, WS_EX_DLGMODALFRAME, dpi)? };
    let width = (bounds.right - bounds.left).min(work.right - work.left);
    let height = (bounds.bottom - bounds.top).min(work.bottom - work.top);
    let origin = window_origin(work, width, height, saved);
    Ok(RECT {
        left: origin.x,
        top: origin.y,
        right: origin.x + width,
        bottom: origin.y + height,
    })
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

    pub fn set_palette(&self, palette: Palette) {
        self.appearance.set_palette(self.hwnd(), palette);
    }

    pub fn show(&self) {
        // SAFETY: This live window is owned by the calling UI thread.
        unsafe {
            let _ = ShowWindow(self.hwnd(), SW_SHOW);
            let _ = SetForegroundWindow(self.hwnd());
        }
    }

    pub fn position(&self) -> Option<POINT> {
        // SAFETY: The window is owned by the UI thread and the output buffer is valid.
        unsafe {
            let mut rect = RECT::default();
            GetWindowRect(self.hwnd(), &mut rect).ok()?;
            Some(POINT {
                x: rect.left,
                y: rect.top,
            })
        }
    }

    pub fn open(
        owner: HWND,
        config: &Config,
        path: Option<&Path>,
        saved: Option<POINT>,
        tokens: &Tokens,
        palette: Palette,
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
            let dpi = GetDpiForWindow(hwnd).max(96);
            let bounds = fit_window(info.rcWork, dpi, saved.filter(|_| target.is_some()))?;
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
                    Some(if bounds[1] < FORM_HEIGHT { form } else { hwnd }),
                    (id != 0).then_some(HMENU(id as *mut _)),
                    Some(module),
                    None,
                )?;
                controls.borrow_mut().push(Control {
                    handle,
                    bounds,
                    kind,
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
                field_label(caption, x, y, 276)?;
                let ctrl = control(
                    w!("COMBOBOX"),
                    &[0],
                    id,
                    WS_TABSTOP
                        | WS_VSCROLL
                        | WINDOW_STYLE(
                            (CBS_DROPDOWNLIST | CBS_OWNERDRAWFIXED | CBS_HASSTRINGS) as u32,
                        ),
                    [x, y + 17, 276, 28],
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
            label(
                t("Настройки", "Settings"),
                [16, 12, 588, 24],
                Kind::Title,
                0,
            )?;
            label(
                t("Внешний вид", "Appearance"),
                [28, 47, 390, 17],
                Kind::Section,
                0,
            )?;
            label(
                t("Лимиты и уведомления", "Limits and notifications"),
                [28, 174, 390, 17],
                Kind::Section,
                0,
            )?;
            label(
                t("Подключение и запуск", "Connection and startup"),
                [28, 278, 390, 17],
                Kind::Section,
                0,
            )?;
            let first = combo(
                MODE,
                t("Режим показа", "Display mode"),
                28,
                64,
                &["Dual Bar", t("Только трей", "Tray only")],
                usize::from(config.ui.mode == Mode::Tray),
            )?;
            combo(
                POSITION,
                t("Положение Dual Bar", "Dual Bar position"),
                316,
                64,
                &[
                    t("Автоматически", "Automatic"),
                    t("Слева", "Left"),
                    t("Справа", "Right"),
                    t("Перед значками", "Before app icons"),
                    t("Рядом со значками", "Beside app icons"),
                ],
                POSITIONS
                    .iter()
                    .position(|position| *position == config.ui.position)
                    .unwrap_or(0),
            )?;
            combo(
                THEME,
                t("Тема приложения", "App theme"),
                28,
                109,
                &[
                    t("Системная", "System"),
                    t("Светлая", "Light"),
                    t("Тёмная", "Dark"),
                ],
                match config.ui.theme {
                    Theme::System => 0,
                    Theme::Light => 1,
                    Theme::Dark => 2,
                },
            )?;
            combo(
                LANGUAGE,
                t("Язык", "Language"),
                316,
                109,
                &["Русский", "English"],
                usize::from(config.ui.locale == Locale::English),
            )?;
            edit(
                WARNING,
                t("Порог предупреждения, %", "Warning threshold, %"),
                &wide(&config.limits.warning_percent.to_string()),
                28,
                192,
                276,
                true,
            )?;
            edit(
                CRITICAL,
                t("Критический порог, %", "Critical threshold, %"),
                &wide(&config.limits.critical_percent.to_string()),
                316,
                192,
                276,
                true,
            )?;
            checkbox(
                NOTIFICATIONS,
                t(
                    "Уведомлять о снижении лимита",
                    "Notify when remaining quota crosses a threshold",
                ),
                config.general.notifications,
                [28, 239, 564, 24],
            )?;
            edit(
                INTERVAL,
                t("Обновление, секунд", "Refresh interval in seconds"),
                &wide(&config.provider.refresh_seconds.to_string()),
                28,
                296,
                276,
                true,
            )?;
            checkbox(
                AUTOSTART,
                t(
                    "Запускать при входе в Windows",
                    "Start when I sign in to Windows",
                ),
                config.general.autostart,
                [316, 313, 276, 28],
            )?;
            let cli: Vec<_> = config
                .provider
                .executable
                .as_ref()
                .into_iter()
                .flat_map(|p| p.as_os_str().encode_wide())
                .chain(Some(0))
                .collect();
            edit(
                EXECUTABLE,
                t("Путь к codex.exe", "Path to codex.exe"),
                &cli,
                28,
                341,
                564,
                false,
            )?;
            label(
                t("Пустое поле — поиск в PATH", "Blank searches PATH"),
                [28, 388, 564, 16],
                Kind::Hint,
                0,
            )?;
            label("Smart Monitor", [28, 419, 390, 17], Kind::Section, 0)?;
            checkbox(
                HISTORY,
                t("Сохранять историю лимитов", "Save usage history"),
                config.history.enabled,
                [28, 440, 276, 24],
            )?;
            combo(
                RETENTION,
                t("Срок хранения", "Keep history for"),
                316,
                440,
                &[
                    t("7 дней", "7 days"),
                    t("30 дней", "30 days"),
                    t("90 дней", "90 days"),
                ],
                RETENTION_DAYS
                    .iter()
                    .position(|days| *days == config.history.retention_days)
                    .unwrap_or(1),
            )?;
            control(
                w!("BUTTON"),
                &wide(t("Очистить историю", "Clear history")),
                CLEAR_SAMPLES,
                WS_TABSTOP,
                [28, 472, 154, 28],
                Kind::Button,
            )?;
            control(
                w!("STATIC"),
                &[0],
                HISTORY_STATUS,
                WINDOW_STYLE(SS_NOPREFIX.0),
                [190, 482, 126, 16],
                Kind::Hint,
            )?;
            for (id, caption, enabled, y) in [
                (
                    FORECAST,
                    t("Показывать прогноз", "Show forecast"),
                    config.analytics.forecast_enabled,
                    507,
                ),
                (
                    PACE,
                    t("Показывать Usage Pace", "Show Usage Pace"),
                    config.analytics.pace_enabled,
                    533,
                ),
                (
                    CHARTS,
                    t("Показывать мини-графики", "Show mini charts"),
                    config.analytics.mini_charts_enabled,
                    559,
                ),
            ] {
                checkbox(id, caption, enabled, [28, y, 276, 24])?;
            }
            combo(
                POPUP_MODE,
                t("Панель подробностей", "Details panel"),
                316,
                507,
                &[t("Компактная", "Compact"), t("Расширенная", "Expanded")],
                usize::from(config.smart_monitor.popup_mode == PopupMode::Expanded),
            )?;
            label(
                t("Умные уведомления", "Smart notifications"),
                [28, 605, 390, 17],
                Kind::Section,
                0,
            )?;
            let smart = config.notifications.smart;
            for (id, caption, enabled, x, y) in [
                (
                    NOTIFY_FORECAST,
                    t("Прогноз исчерпания", "Forecasted exhaustion"),
                    smart.forecast_risk,
                    28,
                    628,
                ),
                (
                    NOTIFY_EXHAUSTED,
                    t("Исчерпание лимита", "Limit exhausted"),
                    smart.limit_exhausted,
                    316,
                    628,
                ),
                (
                    NOTIFY_RESET,
                    t("Восстановление лимита", "Limit reset"),
                    smart.limit_reset,
                    28,
                    654,
                ),
                (
                    NOTIFY_PACE,
                    t("Высокий Usage Pace", "High usage pace"),
                    smart.high_usage_pace,
                    316,
                    654,
                ),
                (
                    NOTIFY_SPIKE,
                    t("Всплеск расхода", "Usage spike"),
                    smart.usage_spike,
                    28,
                    680,
                ),
                (
                    NOTIFY_LOST,
                    t("Потеря подключения", "Connection lost"),
                    smart.connection_lost,
                    316,
                    680,
                ),
                (
                    NOTIFY_RESTORED,
                    t("Восстановление подключения", "Connection restored"),
                    smart.connection_restored,
                    28,
                    706,
                ),
                (
                    QUIET_HOURS,
                    t("Тихие часы", "Quiet hours"),
                    config.notifications.quiet_hours.enabled,
                    316,
                    706,
                ),
            ] {
                checkbox(id, caption, enabled, [x, y, 276, 24])?;
            }
            edit(
                QUIET_START,
                t("Начало тихих часов", "Quiet hours start"),
                &wide(&config.notifications.quiet_hours.start),
                28,
                735,
                276,
                false,
            )?;
            edit(
                QUIET_END,
                t("Конец тихих часов", "Quiet hours end"),
                &wide(&config.notifications.quiet_hours.end),
                316,
                735,
                276,
                false,
            )?;
            label(
                t("Конфигурация", "Configuration"),
                [16, 812, 380, 15],
                Kind::Caption,
                0,
            )?;
            let config_path = path.map_or_else(|| "—".into(), |p| p.display().to_string());
            label(
                &config_path,
                [16, 828, 380, 15],
                Kind::Caption,
                SS_PATHELLIPSIS.0,
            )?;
            control(
                w!("BUTTON"),
                &wide(t("Отмена", "Cancel")),
                CANCEL,
                WS_TABSTOP,
                [412, 814, 92, 30],
                Kind::Button,
            )?;
            control(
                w!("BUTTON"),
                &wide(t("Сохранить", "Save")),
                APPLY,
                WS_TABSTOP | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
                [512, 814, 92, 30],
                Kind::Button,
            )?;
            let appearance = Box::new(Appearance::new(
                tokens,
                palette,
                dpi,
                controls.into_inner(),
                viewport,
                form,
            )?);
            let dialog = Self { window, appearance };
            dialog.appearance.attach(hwnd)?;
            dialog.show();
            let _ = SetFocus(Some(first));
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
            next.smart_monitor.popup_mode = if choice(POPUP_MODE)? == 0 {
                PopupMode::Compact
            } else {
                PopupMode::Expanded
            };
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
    let notify = match message {
        WM_CLOSE => CLOSE_SETTINGS,
        WM_COMMAND if key.0 & 0xFFFF == APPLY => SAVE_SETTINGS,
        WM_COMMAND if key.0 & 0xFFFF == CANCEL => CLOSE_SETTINGS,
        WM_COMMAND if key.0 & 0xFFFF == CLEAR_SAMPLES => CLEAR_HISTORY,
        // SAFETY: The callback is on the UI thread and the dialog owns the attached appearance.
        _ => return unsafe { appearance::dispatch(hwnd, message, key, param) },
    };
    // SAFETY: The owner is obtained from USER32 and no pointers are sent in messages.
    unsafe {
        if let Ok(owner) = GetWindow(GetAncestor(hwnd, GA_ROOT), GW_OWNER) {
            let _ = PostMessageW(Some(owner), notify, WPARAM(0), LPARAM(0));
        }
    }
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn high_dpi_settings_fit_the_available_work_area() {
        let work = RECT {
            left: -1280,
            top: 0,
            right: 0,
            bottom: 720,
        };
        let bounds = fit_window(work, 192, Some(POINT { x: -180, y: 450 })).unwrap();
        assert_eq!(bounds.bottom, work.bottom);
        assert_eq!(bounds.top, work.top);
        assert_eq!(bounds.right, work.right);
        assert!(bounds.left >= work.left);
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
            window_origin(work, 620, 420, placement.point),
            POINT { x: -1270, y: 310 }
        );
        placement.remember(POINT { x: -850, y: 900 });
        drop(placement);
        let restored = Placement::load(Some(&config));
        assert_eq!(restored.point, Some(POINT { x: -850, y: 900 }));
        assert_eq!(
            window_origin(work, 620, 420, restored.point),
            POINT { x: -850, y: 620 }
        );
        assert!(!config.exists());
    }
}
