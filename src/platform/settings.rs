use std::{
    ffi::OsString,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};

use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::{COLOR_WINDOW, DEFAULT_GUI_FONT, GetStockObject, GetSysColorBrush},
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
    config::{Config, Locale, Mode, Theme},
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

pub(super) struct Dialog(Window);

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

    pub fn open(owner: HWND, config: &Config, path: Option<&Path>) -> Result<Self> {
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
            let dpi = GetDpiForWindow(owner).max(96);
            let style = WS_CAPTION | WS_SYSMENU;
            let mut bounds = RECT {
                right: px(620, dpi),
                bottom: px(420, dpi),
                ..Default::default()
            };
            AdjustWindowRectExForDpi(&mut bounds, style, false, WS_EX_DLGMODALFRAME, dpi)?;
            let title = wide(t("Настройки Codex Usage", "Codex Usage settings"));
            let hwnd = CreateWindowExW(
                WS_EX_DLGMODALFRAME,
                CLASS,
                PCWSTR(title.as_ptr()),
                style,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                bounds.right - bounds.left,
                bounds.bottom - bounds.top,
                Some(owner),
                None,
                Some(module),
                None,
            )?;
            let window = Window(hwnd);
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
                    WS_TABSTOP | WINDOW_STYLE(CBS_DROPDOWNLIST as u32),
                    [x, y + 19, 270, 108],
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
                THEME,
                t("Тема", "Theme"),
                22,
                17,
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
                MODE,
                t("Режим показа", "Display mode"),
                324,
                17,
                &[t("Авто", "Auto"), t("Трей", "Tray")],
                usize::from(config.ui.mode == Mode::Tray),
            )?;
            combo(
                LANGUAGE,
                t("Язык", "Language"),
                22,
                72,
                &["Русский", "English"],
                usize::from(config.ui.locale == Locale::English),
            )?;
            edit(
                INTERVAL,
                t("Обновление, секунд", "Refresh interval in seconds"),
                &wide(&config.provider.refresh_seconds.to_string()),
                324,
                72,
                270,
                true,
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
            checkbox(
                NOTIFICATIONS,
                t(
                    "Уведомлять о снижении лимита",
                    "Notify when remaining quota crosses a threshold",
                ),
                config.general.notifications,
                22,
                179,
            )?;
            checkbox(
                AUTOSTART,
                t(
                    "Запускать при входе в Windows",
                    "Start when I sign in to Windows",
                ),
                config.general.autostart,
                324,
                179,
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
                218,
                572,
                false,
            )?;
            label(
                &format!(
                    "{}  {}",
                    t("Конфигурация", "Configuration"),
                    path.map_or_else(|| "—".into(), |p| p.display().to_string())
                ),
                [22, 279, 572, 33],
            )?;
            label(
                t(
                    "Авто показывает Dual Bar при свободном месте. Трей доступен всегда.",
                    "Auto shows Dual Bar when space permits. The tray remains available.",
                ),
                [22, 318, 572, 35],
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
