use std::{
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
            COLOR_WINDOW, DEFAULT_GUI_FONT, GetMonitorInfoW, GetStockObject, GetSysColorBrush,
            MONITOR_DEFAULTTONULL, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow},
            Input::KeyboardAndMouse::SetFocus,
            WindowsAndMessaging::*,
        },
    },
    core::{Error, PCWSTR, Result, w},
};

use super::{CLOSE_SETTINGS, SAVE_SETTINGS, Window, popup::local, wide};
use crate::{
    config::{Config, Locale, Mode, Theme, WidgetPosition},
    ui::px,
};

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
const POSITIONS: [Option<WidgetPosition>; 5] = [
    None,
    Some(WidgetPosition::Left),
    Some(WidgetPosition::Right),
    Some(WidgetPosition::Before),
    Some(WidgetPosition::Beside),
];

pub(super) struct Dialog(Window);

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

impl Dialog {
    pub fn hwnd(&self) -> HWND {
        self.0.0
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
            let style = WS_CAPTION | WS_SYSMENU;
            let title = wide(t("Настройки Codex Usage", "Codex Usage settings"));
            let hwnd = CreateWindowExW(
                WS_EX_DLGMODALFRAME,
                CLASS,
                PCWSTR(title.as_ptr()),
                style,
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
            let mut bounds = RECT {
                right: px(620, dpi),
                bottom: px(420, dpi),
                ..Default::default()
            };
            AdjustWindowRectExForDpi(&mut bounds, style, false, WS_EX_DLGMODALFRAME, dpi)?;
            let (width, height) = (bounds.right - bounds.left, bounds.bottom - bounds.top);
            let position = window_origin(
                info.rcWork,
                width,
                height,
                saved.filter(|_| target.is_some()),
            );
            SetWindowPos(
                hwnd,
                None,
                position.x,
                position.y,
                width,
                height,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )?;
            let font = GetStockObject(DEFAULT_GUI_FONT);
            let control = |class, text: &[u16], id, style: WINDOW_STYLE, pos: [i32; 4]| {
                let [x, y, width, height] = pos.map(|dip| px(dip, dpi));
                let handle = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    class,
                    PCWSTR(text.as_ptr()),
                    WS_CHILD | WS_VISIBLE | style,
                    x,
                    y,
                    width,
                    height,
                    Some(hwnd),
                    (id != 0).then_some(HMENU(id as *mut _)),
                    Some(module),
                    None,
                )?;
                SendMessageW(
                    handle,
                    WM_SETFONT,
                    Some(WPARAM(font.0 as usize)),
                    Some(LPARAM(0)),
                );
                Ok::<_, Error>(handle)
            };
            let label =
                |text: &str, pos| control(w!("STATIC"), &wide(text), 0, WINDOW_STYLE(0), pos);
            let combo = |id, caption, x, y, options: &[&str], selected| -> Result<HWND> {
                label(caption, [x, y, 270, 18])?;
                let ctrl = control(
                    w!("COMBOBOX"),
                    &[0],
                    id,
                    WS_TABSTOP | WS_VSCROLL | WINDOW_STYLE(CBS_DROPDOWNLIST as u32),
                    [x, y + 19, 270, 130],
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
                label(caption, [x, y, width, 18])?;
                let style = WS_TABSTOP
                    | WS_BORDER
                    | WINDOW_STYLE((ES_AUTOHSCROLL | if numeric { ES_NUMBER } else { 0 }) as u32);
                control(w!("EDIT"), text, id, style, [x, y + 20, width, 23])?;
                Ok(())
            };
            let checkbox = |id, caption, checked, x, y| -> Result<()> {
                let ctrl = control(
                    w!("BUTTON"),
                    &wide(caption),
                    id,
                    WS_TABSTOP | WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
                    [x, y, 280, 24],
                )?;
                SendMessageW(ctrl, BM_SETCHECK, Some(WPARAM(usize::from(checked))), None);
                Ok(())
            };
            let first = combo(
                MODE,
                t("Режим показа", "Display mode"),
                22,
                17,
                &["Dual Bar", t("Только трей", "Tray only")],
                usize::from(config.ui.mode == Mode::Tray),
            )?;
            combo(
                POSITION,
                t("Положение Dual Bar", "Dual Bar position"),
                324,
                17,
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
                t("Тема", "Theme"),
                22,
                72,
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
                324,
                72,
                &["Русский", "English"],
                usize::from(config.ui.locale == Locale::English),
            )?;
            edit(
                WARNING,
                t("Порог предупреждения, %", "Warning threshold, %"),
                &wide(&config.limits.warning_percent.to_string()),
                22,
                125,
                270,
                true,
            )?;
            edit(
                CRITICAL,
                t("Критический порог, %", "Critical threshold, %"),
                &wide(&config.limits.critical_percent.to_string()),
                324,
                125,
                270,
                true,
            )?;
            edit(
                INTERVAL,
                t("Обновление, секунд", "Refresh interval in seconds"),
                &wide(&config.provider.refresh_seconds.to_string()),
                22,
                179,
                270,
                true,
            )?;
            checkbox(
                NOTIFICATIONS,
                t(
                    "Уведомлять о снижении лимита",
                    "Notify when remaining quota crosses a threshold",
                ),
                config.general.notifications,
                22,
                234,
            )?;
            checkbox(
                AUTOSTART,
                t(
                    "Запускать при входе в Windows",
                    "Start when I sign in to Windows",
                ),
                config.general.autostart,
                324,
                234,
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
                t(
                    "Путь к codex.exe (пусто — поиск в PATH)",
                    "Path to codex.exe (blank searches PATH)",
                ),
                &cli,
                22,
                272,
                572,
                false,
            )?;
            label(
                &format!(
                    "{}  {}",
                    t("Конфигурация", "Configuration"),
                    path.map_or_else(|| "—".into(), |p| p.display().to_string())
                ),
                [22, 326, 572, 33],
            )?;
            control(
                w!("BUTTON"),
                &wide(t("Сохранить", "Save")),
                APPLY,
                WS_TABSTOP | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
                [383, 369, 101, 30],
            )?;
            control(
                w!("BUTTON"),
                &wide(t("Отмена", "Cancel")),
                CANCEL,
                WS_TABSTOP,
                [493, 369, 101, 30],
            )?;
            let dialog = Self(window);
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
            let item = |id| GetDlgItem(Some(self.hwnd()), id as i32).map_err(|_| invalid);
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
            let path = text(EXECUTABLE)?;
            next.provider.executable =
                (!path.is_empty()).then(|| PathBuf::from(OsString::from_wide(&path)));
            next.validate().map_err(|_| invalid)?;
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
        // SAFETY: Unhandled messages are passed through with the unchanged parameters.
        _ => return unsafe { DefWindowProcW(hwnd, message, key, param) },
    };
    // SAFETY: The owner is obtained from USER32 and no pointers are sent in messages.
    unsafe {
        if let Ok(owner) = GetWindow(hwnd, GW_OWNER) {
            let _ = PostMessageW(Some(owner), notify, WPARAM(0), LPARAM(0));
        }
    }
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::*;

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
