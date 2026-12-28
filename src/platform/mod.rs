mod autostart;
mod corners;
mod live;
mod menu;
mod monitor_manager;
mod monitors;
mod mouse_menu;
mod notifications;
mod popup;
mod settings;
mod taskbar;
mod tray;
mod widget;

use std::{
    cell::RefCell,
    mem::size_of,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::{Duration, Instant, SystemTime},
};

use windows::{
    UI::ViewManagement::{UIColorType, UISettings},
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::{
            LibraryLoader::GetModuleHandleW,
            Threading::CreateMutexW,
            WinRT::{RO_INIT_SINGLETHREADED, RoInitialize, RoUninitialize},
        },
        UI::{
            Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW},
            Controls::{DRAWITEMSTRUCT, ODS_DISABLED, ODS_FOCUS, ODS_SELECTED, WM_MOUSELEAVE},
            HiDpi::{
                DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow,
                GetSystemMetricsForDpi, SetProcessDpiAwarenessContext,
            },
            Input::KeyboardAndMouse::{
                EnableWindow, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_ESCAPE,
                VK_F5,
            },
            Shell::{NIN_SELECT, NINF_KEY},
            WindowsAndMessaging::*,
        },
    },
    core::{Error, PCWSTR, Result, w},
};

use crate::{
    analytics::Forecast,
    config::{
        Config, ConfigIssue, ConfigRecovery, DashboardMode, Locale, Mode, MonitorMode,
        ProviderConfig, Theme, UiConfig,
    },
    dashboard_cache::DashboardCache,
    domain::{
        clock::{Clock, SystemClock},
        notifications::{Crossings, SmartAlerts},
        state::{Connection, Freshness, UsageView},
        usage::{LimitBand, RemainingPercent, ResetStatus, Thresholds, WindowKind},
    },
    history::{self, History},
    provider::app_server::{ProviderError, ProviderUpdate, Refresh},
    ui::{Palette, Rect, ResolvedTheme, Rgb, Tokens, icon_pixels, place_popup, px},
};

use self::{
    live::Live,
    monitor_manager::{Manager, WidgetFrame},
    popup::{Frame, Renderer, local},
    tray::Tray,
    widget::Hover,
};

const CLASS: PCWSTR = w!("CodexUsageMonitor.TrayPopup");
const CALLBACK: u32 = WM_APP + 1;
const OPEN_POPUP: u32 = WM_APP + 2;
const SAVE_SETTINGS: u32 = WM_APP + 3;
const CLOSE_SETTINGS: u32 = WM_APP + 4;
const WIDGET_DIRTY: u32 = WM_APP + 5;
const USAGE_CHANGED: u32 = WM_APP + 6;
const WIDGET_FOREGROUND: u32 = WM_APP + 7;
const WIDGET_CONTEXT_MENU: u32 = WM_APP + 8;
const SURFACE_ACTION: u32 = WM_APP + 9;
const SHOW_CONTEXT_MENU: u32 = WM_APP + 10;
const TRAY_UNAVAILABLE: u32 = WM_APP + 11;
const CLEAR_HISTORY: u32 = WM_APP + 12;
const HISTORY_CHANGED: u32 = WM_APP + 13;
const SAVE_READY: u32 = WM_APP + 14;
const STARTUP_STATUS_READY: u32 = WM_APP + 15;
const TRAY_WARNING_ATTEMPTS: u8 = 10;
const NIN_KEYSELECT: u32 = NIN_SELECT | NINF_KEY; // ShellAPI.h macro
const OPEN: usize = 1001;
const REFRESH: usize = 1002;
const SETTINGS: usize = 1003;
const EXIT: usize = 1004;
const ABOUT: usize = 1005;
const AGE_TIMER: usize = 2;
const SAVE_TIMER: usize = 3;
const WIDGET_TIMER: usize = 4;

struct Apartment;

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: The apartment is initialized on this same thread and dropped last.
        unsafe { RoUninitialize() };
    }
}

struct Instance(HANDLE);

impl Drop for Instance {
    fn drop(&mut self) {
        // SAFETY: This is the owned mutex handle returned by CreateMutexW.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

struct Window(HWND);

impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: This wrapper owns a top-level window created on the current thread.
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

struct Attachment(HWND);

impl Drop for Attachment {
    fn drop(&mut self) {
        // SAFETY: Clear the pointer before dropping the state or destroying its window.
        unsafe {
            SetWindowLongPtrW(self.0, GWLP_USERDATA, 0);
        }
    }
}

struct Menu(HMENU);

impl Drop for Menu {
    fn drop(&mut self) {
        // SAFETY: CreatePopupMenu transferred ownership; the menu has already closed.
        unsafe {
            let _ = DestroyMenu(self.0);
        }
    }
}

pub fn detach_console() {
    // SAFETY: FreeConsole only detaches the current process.
    unsafe {
        let _ = windows::Win32::System::Console::FreeConsole();
    }
}

fn offer_config_recovery(path: &Path, issue: ConfigIssue, locale: &Locale) -> bool {
    let title = wide(local(
        locale,
        "Настройки Codex Usage",
        "Codex Usage settings",
    ));
    let show = |text: &str, flags| {
        let text = wide(text);
        // SAFETY: Both strings remain valid for the modal call, before the app creates its windows.
        unsafe { MessageBoxW(None, PCWSTR(text.as_ptr()), PCWSTR(title.as_ptr()), flags) }
    };
    let recovery = if issue == ConfigIssue::Unreadable {
        None
    } else {
        ConfigRecovery::prepare(path).ok()
    };
    let Some(recovery) = recovery else {
        show(
            &format!(
                "{}\n\n{}",
                local(
                    locale,
                    "Не удалось прочитать или безопасно заменить настройки. Файл не изменён. История и уведомления временно выключены. Проверьте файл и перезапустите приложение.",
                    "Settings could not be read or safely replaced. The file was not changed. History and notifications are temporarily disabled. Check the file and restart the app.",
                ),
                path.display()
            ),
            MB_OK | MB_ICONWARNING,
        );
        return false;
    };
    let answer = show(
        &format!(
            "{}\n\n{}\n\n{}",
            local(
                locale,
                "Файл настроек повреждён или содержит неподдерживаемые параметры.",
                "The settings file is damaged or contains unsupported values.",
            ),
            path.display(),
            local(
                locale,
                "Создать резервную копию рядом и сбросить настройки? Если выбрать «Нет», файл останется без изменений, а история и уведомления будут временно выключены.",
                "Back up the file next to the original and reset settings? Choose No to keep the file unchanged with history and notifications temporarily disabled.",
            )
        ),
        MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING,
    );
    if answer != IDYES {
        return false;
    }
    let reset = recovery.backup_and_reset();
    let restored = reset.is_ok();
    match reset {
        Ok(backup) => show(
            &format!(
                "{}\n\n{}",
                local(
                    locale,
                    "Настройки сброшены. Исходный файл сохранён здесь:",
                    "Settings reset. The original file was backed up here:",
                ),
                backup.display()
            ),
            MB_OK | MB_ICONINFORMATION,
        ),
        Err(error) => show(
            &format!(
                "{}\n\n{}",
                local(
                    locale,
                    "Не удалось сбросить настройки. История и уведомления временно выключены.",
                    "Could not reset settings. History and notifications are temporarily disabled.",
                ),
                error
            ),
            MB_OK | MB_ICONERROR,
        ),
    };
    restored
}

pub fn run_tray(
    mut config: Config,
    config_path: Option<PathBuf>,
    config_issue: Option<ConfigIssue>,
    portable: bool,
) -> Result<()> {
    let tokens = Tokens::load().map_err(|error| Error::new(E_FAIL, error.to_string()))?;
    // SAFETY: Startup creates Win32/COM resources on the message-loop thread, and RAII
    // wrappers drop them before the apartment and process exit.
    unsafe {
        let instance = Instance(CreateMutexW(
            None,
            false,
            w!("Local\\CodexUsageMonitor.Tray"),
        )?);
        if GetLastError() == ERROR_ALREADY_EXISTS {
            for _ in 0..16 {
                if let Ok(existing) = FindWindowW(CLASS, None) {
                    let _ = SetForegroundWindow(existing);
                    return PostMessageW(Some(existing), OPEN_POPUP, WPARAM(0), LPARAM(0));
                }
                thread::sleep(Duration::from_millis(30));
            }
            return Err(Error::new(E_FAIL, "Notification window is still starting"));
        }
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)?;
        if let (Some(path), Some(issue)) = (config_path.as_deref(), config_issue)
            && offer_config_recovery(path, issue, &config.ui.locale)
        {
            config = Config::load(path).0;
        }
        RoInitialize(RO_INIT_SINGLETHREADED)?;
        let _apartment = Apartment;
        let module = HINSTANCE(GetModuleHandleW(None)?.0);
        let registration = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: module,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: CLASS,
            ..Default::default()
        };
        if RegisterClassW(&registration) == 0 {
            return Err(Error::from_thread());
        }
        menu::register(module)?;
        menu::native::register(module)?;
        let window = Window(CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            CLASS,
            w!("Codex Usage"),
            WS_POPUP | WS_CLIPCHILDREN,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(module),
            None,
        )?);
        let hwnd = window.0;
        let button = |id, label: &str| {
            let title = wide(label);
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("BUTTON"),
                PCWSTR(title.as_ptr()),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
                0,
                0,
                1,
                1,
                Some(hwnd),
                Some(HMENU(id as *mut _)),
                Some(module),
                None,
            )
        };
        let locale = config.ui.locale;
        let settings = button(SETTINGS, local(&locale, "Настройки", "Settings"))?;
        let refresh = button(REFRESH, local(&locale, "Обновить", "Refresh"))?;
        let system_ui = UISettings::new().ok();
        let appearance = resolve_theme(&tokens, &config.ui, system_ui.as_ref());
        let thresholds = Thresholds::new(
            config.limits.warning_percent,
            config.limits.critical_percent,
        )
        .ok_or_else(|| Error::new(E_FAIL, "Invalid limit thresholds"))?;
        let created = RegisterWindowMessageW(w!("TaskbarCreated"));
        if created == 0 {
            return Err(Error::from_thread());
        }
        let local_app_data = std::env::var_os("LOCALAPPDATA")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        let owner = hwnd.0 as isize;
        let history = History::start(
            history::path(config_path.as_deref(), local_app_data.as_deref(), portable),
            config.history,
            config.general.notifications,
            move || {
                // The worker is joined before the owning HWND is destroyed.
                let _ = PostMessageW(
                    Some(HWND(owner as *mut _)),
                    HISTORY_CHANGED,
                    WPARAM(0),
                    LPARAM(0),
                );
            },
        )
        .ok();
        let app = RefCell::new(App {
            hwnd,
            settings,
            refresh,
            renderer: DashboardCache::cold(),
            dashboard_edge: None,
            tokens,
            appearance,
            thresholds,
            locale,
            system_ui,
            created,
            tray: Tray::new(hwnd, CALLBACK),
            tray_retry: Some(TRAY_WARNING_ATTEMPTS),
            live: Live::start(
                hwnd,
                config.provider.clone(),
                history.as_ref().map(|history| history.capture.clone()),
            )
            .map_err(|error| Error::new(E_FAIL, error.to_string()))?,
            history,
            update: ProviderUpdate::default(),
            provider_revision: 0,
            freshness: Freshness::Missing,
            requested_resets: [None; 2],
            dpi: GetDpiForWindow(hwnd).max(96),
            button_hover: HWND::default(),
            showing: false,
            dashboard_mode: DashboardMode::Compact,
            hover: Hover::Idle,
            popup_anchor: None,
            settings_placement: settings::Placement::load(config_path.as_deref()),
            config_path,
            portable,
            config,
            dialog: None,
            surface: None,
            mouse_menu: mouse_menu::MouseMenu::install(),
            pending: None,
            startup_check: None,
            startup_recheck: false,
            close_after_save: false,
            crossings: Crossings::default(),
            smart_alerts: SmartAlerts::default(),
            notification_scope: None,
            monitors: None,
            menu_source: None,
        });
        if SetTimer(Some(hwnd), AGE_TIMER, 1000, None) == 0 {
            return Err(Error::from_thread());
        }
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, &raw const app as isize);
        let _attachment = Attachment(hwnd);
        app.borrow_mut().try_register_tray();
        app.borrow_mut().configure_widget();
        let result = message_loop(hwnd, &app);
        app.borrow_mut().close_settings();
        let _ = KillTimer(Some(hwnd), AGE_TIMER);
        let _ = KillTimer(Some(hwnd), SAVE_TIMER);
        let _ = KillTimer(Some(hwnd), WIDGET_TIMER);
        if let Some(save) = app.borrow_mut().pending.take() {
            let _ = save.worker.join();
        }
        if let Some(check) = app.borrow_mut().startup_check.take() {
            let _ = check.worker.join();
        }
        // Keep the mutex until the icon, state and window have all been destroyed.
        drop(_attachment);
        drop(app);
        drop(window);
        drop(instance);
        result
    }
}

unsafe fn message_loop(hwnd: HWND, state: &RefCell<App>) -> Result<()> {
    let mut message = MSG::default();
    // SAFETY: MSG is valid for the loop; dispatch and dialog navigation are limited to
    // HWNDs on this thread, and the window attachment outlives the loop.
    unsafe {
        loop {
            let posted = GetMessageW(&mut message, None, 0, 0).0;
            if posted <= 0 {
                return if posted == 0 && message.wParam.0 == 0 {
                    Ok(())
                } else if posted < 0 {
                    Err(Error::from_thread())
                } else {
                    Err(Error::new(E_FAIL, "Notification window failed"))
                };
            }
            if message.hwnd == hwnd {
                match message.message {
                    TRAY_UNAVAILABLE => {
                        let app = state.borrow();
                        let warning = app.tray_retry == Some(0);
                        let locale = app.locale;
                        drop(app);
                        if warning {
                            let text = wide(local(
                                &locale,
                                "Значок Codex Usage недоступен. Приложение продолжит попытки восстановления.",
                                "The Codex Usage tray icon is unavailable. The app will keep trying to restore it.",
                            ));
                            MessageBoxW(
                                Some(hwnd),
                                PCWSTR(text.as_ptr()),
                                w!("Codex Usage"),
                                MB_OK | MB_ICONWARNING,
                            );
                        }
                        continue;
                    }
                    SAVE_SETTINGS => {
                        state
                            .borrow_mut()
                            .start_save(message.wParam.0 == 1, message.wParam.0 == 2);
                        continue;
                    }
                    CLOSE_SETTINGS => {
                        state
                            .borrow_mut()
                            .settings_close_action(message.wParam.0, message.lParam.0 as usize);
                        continue;
                    }
                    STARTUP_STATUS_READY => {
                        state.borrow_mut().finish_startup_check();
                        continue;
                    }
                    SAVE_READY => {
                        state.borrow_mut().finish_save();
                        continue;
                    }
                    WM_TIMER if message.wParam.0 == SAVE_TIMER => {
                        state.borrow_mut().finish_save();
                        continue;
                    }
                    SURFACE_ACTION => {
                        state
                            .borrow_mut()
                            .surface_action(message.wParam.0, message.lParam);
                        continue;
                    }
                    SHOW_CONTEXT_MENU => {
                        let point = POINT {
                            x: message.wParam.0 as i32,
                            y: message.lParam.0 as i32,
                        };
                        let (point, menu) = state.borrow_mut().prepare_context_menu(point);
                        let chosen = menu.map_or(0, |menu| menu.track());
                        let mut app = state.borrow_mut();
                        if chosen == ABOUT {
                            app.menu_source = None;
                            app.open_about(point);
                        } else {
                            app.command(chosen);
                        }
                        continue;
                    }
                    _ => {}
                }
            }
            if matches!(message.message, WM_MOUSEMOVE | WM_MOUSELEAVE) {
                state.borrow_mut().button_pointer(&message);
            }
            if state
                .borrow()
                .surface
                .as_ref()
                .is_some_and(|surface| surface.filter_message(&message))
            {
                continue;
            }
            let settings = state.borrow().dialog.as_ref().map(settings::Dialog::hwnd);
            let settings_focused =
                settings.is_some_and(|window| GetAncestor(message.hwnd, GA_ROOT) == window);
            if settings_focused
                && message.message == WM_KEYDOWN
                && message.wParam.0 as u16 == VK_ESCAPE.0
            {
                if !state
                    .borrow()
                    .dialog
                    .as_ref()
                    .is_some_and(settings::Dialog::dismiss_dropdown)
                {
                    let _ = PostMessageW(Some(hwnd), CLOSE_SETTINGS, WPARAM(0), LPARAM(0));
                }
                continue;
            }
            if message.message == WM_KEYDOWN && GetAncestor(message.hwnd, GA_ROOT) == hwnd {
                let key = message.wParam.0 as u16;
                if key == VK_ESCAPE.0 || key == VK_F5.0 {
                    let (message, param) = if key == VK_ESCAPE.0 {
                        (WM_CLOSE, WPARAM(0))
                    } else {
                        (WM_COMMAND, WPARAM(REFRESH))
                    };
                    let _ = PostMessageW(Some(hwnd), message, param, LPARAM(0));
                    continue;
                }
            }
            let navigation_window = settings.filter(|_| settings_focused).unwrap_or(hwnd);
            if !IsDialogMessageW(navigation_window, &message).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: USER32 calls on the owning thread. GWLP_USERDATA points to the live RefCell
    // until Attachment drops. Reentrant native messages get the default procedure while borrowed.
    unsafe {
        let result = catch_unwind(AssertUnwindSafe(|| {
            if message == WM_DESTROY {
                PostQuitMessage(0);
                return Some(LRESULT(0));
            }
            let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<App>;
            let mut app = state.as_ref()?.try_borrow_mut().ok()?;
            app.handle(message, wparam, lparam)
        }));
        match result {
            Ok(Some(value)) => value,
            Ok(None) => DefWindowProcW(hwnd, message, wparam, lparam),
            Err(_) => {
                PostQuitMessage(1);
                LRESULT(0)
            }
        }
    }
}

struct App {
    hwnd: HWND,
    settings: HWND,
    refresh: HWND,
    renderer: DashboardCache<Renderer>,
    dashboard_edge: Option<Window>,
    tokens: Tokens,
    appearance: ResolvedTheme,
    thresholds: Thresholds,
    locale: Locale,
    system_ui: Option<UISettings>,
    created: u32,
    tray: Tray,
    tray_retry: Option<u8>,
    live: Live,
    history: Option<History>,
    update: ProviderUpdate,
    provider_revision: u64,
    freshness: Freshness,
    requested_resets: [Option<SystemTime>; 2],
    dpi: u32,
    button_hover: HWND,
    showing: bool,
    dashboard_mode: DashboardMode,
    hover: Hover,
    popup_anchor: Option<Rect>,
    config_path: Option<PathBuf>,
    portable: bool,
    config: Config,
    dialog: Option<settings::Dialog>,
    surface: Option<menu::Surface>,
    mouse_menu: Option<mouse_menu::MouseMenu>,
    settings_placement: settings::Placement,
    pending: Option<PendingSave>,
    startup_check: Option<StartupCheck>,
    startup_recheck: bool,
    close_after_save: bool,
    crossings: Crossings,
    smart_alerts: SmartAlerts,
    notification_scope: Option<String>,
    monitors: Option<Manager>,
    menu_source: Option<(POINT, Option<String>)>,
}

struct PendingSave {
    worker: thread::JoinHandle<()>,
    result: mpsc::Receiver<std::result::Result<Config, String>>,
}

struct StartupCheck {
    worker: thread::JoinHandle<()>,
    result: mpsc::Receiver<autostart::Status>,
}

impl App {
    fn handle(&mut self, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        // SAFETY: The window procedure supplies the standard message parameters on the UI
        // thread. WM_DRAWITEM carries a valid DRAWITEMSTRUCT for this synchronous callback.
        unsafe {
            match message {
                message if message == self.created => {
                    self.configure_widget();
                    self.widget_dirty();
                    self.tray_retry = Some(TRAY_WARNING_ATTEMPTS);
                    self.try_register_tray();
                }
                CALLBACK => {
                    let code = (lparam.0 as u32) & 0xFFFF;
                    match code {
                        NIN_SELECT | NIN_KEYSELECT => {
                            self.close_surface();
                            if self.showing {
                                self.hide();
                            } else {
                                let _ = self.show();
                            }
                        }
                        WM_CONTEXTMENU => self.request_context_menu(POINT {
                            x: wparam.0 as i16 as i32,
                            y: (wparam.0 >> 16) as i16 as i32,
                        }),
                        _ => {}
                    }
                }
                OPEN_POPUP => {
                    self.close_surface();
                    let _ = self.show();
                }
                WM_ACTIVATE if wparam.0 & 0xFFFF == WA_INACTIVE as usize => self.hide(),
                WM_CLOSE => self.hide(),
                USAGE_CHANGED => self.sync_usage(),
                CLEAR_HISTORY => self.clear_history(),
                HISTORY_CHANGED => {
                    self.observe_smart_analytics();
                    self.show_reserved_notifications();
                    if let Some(dialog) = &self.dialog {
                        dialog.set_history_message(self.history_settings_label());
                    }
                    self.invalidate();
                }
                WM_TIMER if wparam.0 == AGE_TIMER => {
                    if self.tray_retry.is_some() {
                        self.try_register_tray();
                    }
                    self.finish_startup_check();
                    self.sync_usage();
                    self.refresh_if_due();
                    if self.showing {
                        self.invalidate();
                    } else {
                        self.renderer.release_if_idle(Instant::now);
                    }
                }
                WM_TIMER if wparam.0 == WIDGET_TIMER => self.tick_widget(),
                WIDGET_DIRTY => {
                    if let Some(monitors) = &mut self.monitors {
                        monitors.taskbar_changed(
                            wparam.0,
                            HWND(lparam.0 as *mut _),
                            lparam.0 == -1,
                        );
                    }
                }
                WIDGET_FOREGROUND => {
                    if let Some(monitors) = &mut self.monitors {
                        monitors.foreground_changed();
                    }
                }
                WIDGET_CONTEXT_MENU => {
                    let point = POINT {
                        x: wparam.0 as i32,
                        y: lparam.0 as i32,
                    };
                    if mouse_menu::MouseMenu::has_target_at(self.hwnd, point) {
                        self.request_context_menu(point);
                    }
                }
                WM_POWERBROADCAST
                    if matches!(wparam.0 as u32, PBT_APMRESUMEAUTOMATIC | PBT_APMSUSPEND) =>
                {
                    self.widget_dirty();
                    if self.hover.is_open() {
                        self.hide();
                    }
                    return Some(LRESULT(1));
                }
                WM_TIMECHANGE => {
                    self.sync_usage();
                    self.refresh_if_due();
                    self.invalidate();
                }
                WM_SETTINGCHANGE | WM_THEMECHANGED | WM_SYSCOLORCHANGE | WM_DISPLAYCHANGE
                | WM_DPICHANGED => {
                    if self
                        .surface
                        .as_ref()
                        .is_some_and(|surface| !surface.is_about())
                    {
                        self.close_surface();
                    }
                    if message != WM_DPICHANGED {
                        self.widget_dirty();
                    }
                    if matches!(message, WM_DISPLAYCHANGE | WM_SETTINGCHANGE)
                        && self.hover.is_open()
                    {
                        self.hide();
                    }
                    if message == WM_DISPLAYCHANGE {
                        self.popup_anchor = None;
                    }
                    self.appearance =
                        resolve_theme(&self.tokens, &self.config.ui, self.system_ui.as_ref());
                    if let Some(dialog) = &self.dialog {
                        dialog.set_palette(
                            self.appearance.palette,
                            system_is_dark(self.system_ui.as_ref()),
                        );
                    }
                    if let Some(surface) = &self.surface {
                        let _ = surface.set_palette(&self.tokens, self.appearance.palette);
                    }
                    self.dpi = GetDpiForWindow(self.hwnd).max(96);
                    if let Some(renderer) = self.renderer.get_mut() {
                        renderer.reset_surface();
                    }
                    let _ = self.update_tray(false);
                    if self.showing {
                        let _ = self.position();
                        self.invalidate();
                        let _ = InvalidateRect(Some(self.settings), None, false);
                        let _ = InvalidateRect(Some(self.refresh), None, false);
                    }
                }
                WM_PAINT => self.paint(),
                WM_PRINTCLIENT => self.paint_client(HDC(wparam.0 as *mut _)),
                WM_ERASEBKGND => return Some(LRESULT(1)),
                WM_DRAWITEM => {
                    let item = (lparam.0 as *const DRAWITEMSTRUCT).as_ref()?;
                    if item.hwndItem != self.settings && item.hwndItem != self.refresh {
                        return None;
                    }
                    self.paint_button(item);
                    return Some(LRESULT(1));
                }
                WM_COMMAND => self.command(wparam.0 & 0xFFFF),
                _ => return None,
            }
        }
        Some(LRESULT(0))
    }

    fn remaining(&self) -> [Option<RemainingPercent>; 2] {
        let snapshot = usage_view(
            &self.update,
            &self.config.provider,
            SystemClock.now().monotonic,
        )
        .snapshot;
        [WindowKind::FiveHours, WindowKind::SevenDays].map(|kind| {
            snapshot
                .and_then(|reading| reading.window(kind))
                .map(|window| window.remaining)
        })
    }

    fn title(&self) -> String {
        let [short, long] = self
            .remaining()
            .map(|value| value_text(value, self.update.state.connection()));
        let status = status_text(
            &self.locale,
            self.update.state.connection(),
            self.freshness,
            self.update.error,
        );
        format!("Codex Usage · {status} · 5H {short} · 7D {long}")
    }

    fn update_title(&self) {
        let title = wide(&self.title());
        // SAFETY: The UI owns the window and the null-terminated title lives through the call.
        unsafe {
            let _ = SetWindowTextW(self.hwnd, PCWSTR(title.as_ptr()));
        }
    }

    fn try_register_tray(&mut self) {
        let registered = self.update_tray(true).is_ok();
        if tray_registration_result(&mut self.tray_retry, registered) {
            // SAFETY: Post a payload-free message to the owning loop, which shows the warning
            // after the window procedure releases its mutable borrow.
            unsafe {
                let _ = PostMessageW(Some(self.hwnd), TRAY_UNAVAILABLE, WPARAM(0), LPARAM(0));
            }
        }
    }

    fn update_tray(&mut self, add: bool) -> Result<()> {
        if !add && self.tray_retry.is_some() {
            return Ok(());
        }
        // SAFETY: GetSystemMetricsForDpi has no pointer parameters.
        let system_size = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, self.dpi) };
        let size = [16_i32, 20, 24, 32, 48]
            .into_iter()
            .min_by_key(|size| size.abs_diff(system_size))
            .unwrap_or(16) as usize;
        let palette = if self.freshness == Freshness::Stale {
            self.appearance.palette.stale_limits()
        } else {
            self.appearance.palette
        };
        let pixels = icon_pixels(size, palette, self.thresholds, self.remaining());
        self.tray.update(add, size, &pixels, &self.title())
    }

    fn sync_usage(&mut self) {
        let previous = (
            self.remaining(),
            self.update.state.connection(),
            self.update.error,
            self.freshness,
        );
        let next = self.live.take_update(self.provider_revision);
        let updated = next.is_some();
        if let Some(next) = next {
            if next.account_epoch != self.update.account_epoch {
                self.crossings = Crossings::default();
                self.smart_alerts.forget_usage();
                self.requested_resets = [None; 2];
            }
            self.update = next;
            self.observe_limit_notifications();
        }
        self.freshness = usage_view(
            &self.update,
            &self.config.provider,
            SystemClock.now().monotonic,
        )
        .freshness;
        self.observe_connection_notifications();
        self.observe_smart_analytics();
        if previous
            != (
                self.remaining(),
                self.update.state.connection(),
                self.update.error,
                self.freshness,
            )
        {
            let _ = self.update_tray(false);
            self.update_title();
        }
        if updated && self.showing {
            self.invalidate();
        }
    }

    fn refresh_if_due(&mut self) {
        let now = SystemClock.now();
        let view = usage_view(&self.update, &self.config.provider, now.monotonic);
        let Some(snapshot) = view.snapshot else {
            return;
        };
        let mut refresh = false;
        for (kind, requested) in [WindowKind::FiveHours, WindowKind::SevenDays]
            .into_iter()
            .zip(&mut self.requested_resets)
        {
            if let Some(reset) = snapshot.window(kind).and_then(|window| window.reset_at_utc)
                && reset <= now.utc
                && *requested != Some(reset)
            {
                *requested = Some(reset);
                refresh = true;
            }
        }
        if refresh {
            self.live.request_refresh(Refresh::Scheduled);
        }
    }

    fn show(&mut self) -> Result<()> {
        self.hover = Hover::Idle;
        self.popup_anchor = None;
        self.show_popup(true)
    }

    fn show_popup(&mut self, activate: bool) -> Result<()> {
        self.refresh_if_due();
        // Only a successful show cancels the grace period. Positioning can allocate
        // a separate border HWND; don't retain it if opening the hidden popup fails.
        if let Err(error) = self.position().and_then(|()| {
            self.renderer
                .show(|| Renderer::new(&self.tokens, &self.locale))
        }) {
            if !self.showing {
                self.dashboard_edge = None;
            }
            return Err(error);
        }
        self.update_title();
        // SAFETY: The UI thread owns the window and its controls.
        unsafe {
            self.showing = true;
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            if let Some(edge) = &self.dashboard_edge {
                let _ = ShowWindow(edge.0, SW_SHOWNOACTIVATE);
            }
            if activate {
                let _ = SetForegroundWindow(self.hwnd);
                let _ = SetFocus(Some(self.refresh));
            }
        }
        self.invalidate();
        Ok(())
    }

    fn hide(&mut self) {
        self.button_hover = HWND::default();
        if self.showing {
            if self.hover.is_open() {
                self.hover = Hover::Blocked;
            }
            self.showing = false;
            self.dashboard_edge = None;
            self.renderer.hide(Instant::now(), Renderer::reset_surface);
            // SAFETY: The window is owned by the UI thread.
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
    }

    fn position(&mut self) -> Result<()> {
        // SAFETY: The cursor/monitor structures stay live for synchronous Win32 calls.
        unsafe {
            let anchor = match self
                .popup_anchor
                .map(|bounds| RECT {
                    left: bounds.left,
                    top: bounds.top,
                    right: bounds.right,
                    bottom: bounds.bottom,
                })
                .or_else(|| self.tray.anchor())
            {
                Some(rect) => rect,
                None => {
                    let mut cursor = POINT::default();
                    GetCursorPos(&mut cursor)?;
                    RECT {
                        left: cursor.x,
                        top: cursor.y,
                        right: cursor.x + 1,
                        bottom: cursor.y + 1,
                    }
                }
            };
            let monitor = MonitorFromRect(&anchor, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            GetMonitorInfoW(monitor, &mut info).ok()?;
            if MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST) != monitor {
                SetWindowPos(
                    self.hwnd,
                    None,
                    info.rcWork.left,
                    info.rcWork.top,
                    1,
                    1,
                    SWP_NOACTIVATE | SWP_NOZORDER,
                )?;
            }
            let dpi = GetDpiForWindow(self.hwnd).max(96);
            if self.dpi != dpi {
                self.dpi = dpi;
                let _ = self.update_tray(false);
            }
            let dashboard = &self.tokens.dashboard;
            let work = as_rect(info.rcWork);
            let Some(mode) = dashboard.fit(self.config.ui.dashboard, work, dpi) else {
                self.hide();
                return Err(Error::new(
                    E_FAIL,
                    "Dashboard does not fit the monitor work area",
                ));
            };
            self.dashboard_mode = mode;
            let (width, height) = dashboard.size(mode);
            let bounds = place_popup(
                as_rect(anchor),
                work,
                px(width, dpi),
                px(height, dpi),
                px(8, dpi),
            );
            let (width, height) = (bounds.width(), bounds.height());
            SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                bounds.left,
                bounds.top,
                width,
                height,
                SWP_NOACTIVATE,
            )?;
            let radius = px(dashboard.radius(mode), dpi);
            self.dashboard_edge =
                corners::dashboard(self.hwnd, bounds, radius, self.appearance.palette);
            if let Some(edge) = &self.dashboard_edge {
                if self.showing {
                    let _ = ShowWindow(edge.0, SW_SHOWNOACTIVATE);
                }
            } else {
                let region =
                    CreateRoundRectRgn(0, 0, width + 1, height + 1, radius * 2, radius * 2);
                if !region.is_invalid() && SetWindowRgn(self.hwnd, Some(region), true) == 0 {
                    let _ = DeleteObject(region.into());
                }
            }
            for (button, rect) in [self.settings, self.refresh]
                .into_iter()
                .zip(dashboard.buttons(mode))
            {
                let (left, top) = (px(rect.left, dpi), px(rect.top, dpi));
                SetWindowPos(
                    button,
                    None,
                    left,
                    top,
                    px(rect.right, dpi) - left,
                    px(rect.bottom, dpi) - top,
                    SWP_NOACTIVATE | SWP_NOZORDER,
                )?;
            }
            if let Some(renderer) = self.renderer.get_mut() {
                renderer.reset_surface();
            }
        }
        Ok(())
    }

    fn request_context_menu(&self, point: POINT) {
        if !mouse_menu::MouseMenu::native_active() {
            // SAFETY: Coordinates are copied into scalar parameters for the owning message loop.
            unsafe {
                let _ = PostMessageW(
                    Some(self.hwnd),
                    SHOW_CONTEXT_MENU,
                    WPARAM(point.x as isize as usize),
                    LPARAM(point.y as isize),
                );
            }
        }
    }

    fn prepare_context_menu(
        &mut self,
        mut point: POINT,
    ) -> (POINT, Option<menu::native::NativeMenu>) {
        self.hide();
        if self
            .surface
            .as_ref()
            .is_some_and(|surface| !surface.is_about())
        {
            self.close_surface();
            return (point, None);
        }
        self.close_surface();
        // SAFETY: Tray anchor and cursor coordinates are copied before the window opens.
        unsafe {
            if point.x == -1 && point.y == -1 {
                if let Some(rect) = self.tray.anchor() {
                    point = POINT {
                        x: rect.left,
                        y: rect.top,
                    };
                } else {
                    let _ = GetCursorPos(&mut point);
                }
            }
        }
        let monitor = self
            .monitors
            .as_ref()
            .and_then(|monitors| monitors.id_at(point))
            .map(str::to_owned);
        let mut menu_ui = self.config.ui.clone();
        let custom = menu_ui.monitors.mode == MonitorMode::Custom;
        if custom
            && let Some(id) = monitor.as_deref()
            && let Some((widget, position)) = menu_ui.monitors.widget_for(Some(id), false, &menu_ui)
        {
            menu_ui.widget = widget;
            menu_ui.position = position;
        }
        let can_change_widget = !custom || monitor.is_some();
        self.menu_source = Some((point, monitor));
        let taskbar_dark = (self.config.ui.theme == Theme::System)
            .then(|| {
                self.monitors
                    .as_ref()
                    .and_then(|monitors| monitors.dark_at(point))
            })
            .flatten();
        let palette = self
            .appearance
            .alternative
            .filter(|palette| Some(palette.dark) == taskbar_dark)
            .unwrap_or(self.appearance.palette);
        let (utc, date, _) = notifications::time_fields(SystemClock.now().utc);
        let menu = menu::native::NativeMenu::new(menu::native::Context {
            owner: self.hwnd,
            point,
            tokens: &self.tokens,
            palette,
            ui: &menu_ui,
            dnd: self.config.notifications.dnd.effective(utc, date),
            can_save: self.pending.is_none() && self.dialog.is_none() && self.config_path.is_some(),
            can_change_widget,
            saving: self.pending.is_some(),
        });
        if menu.is_err()
            && self.mouse_menu.is_some()
            && let Ok(surface) =
                menu::Surface::open(self.hwnd, point, &self.locale, &self.tokens, palette, false)
        {
            mouse_menu::MouseMenu::set_popup(Some(surface.hwnd()));
            self.surface = Some(surface);
        }
        (point, menu.ok())
    }

    fn close_surface(&mut self) {
        mouse_menu::MouseMenu::set_popup(None);
        self.surface = None;
    }

    fn surface_action(&mut self, command: usize, source: LPARAM) {
        let Some(surface) = &self.surface else { return };
        if surface.hwnd().0 as isize != source.0 {
            return;
        }
        if command == menu::REPOSITORY {
            self.command(command);
            return;
        }
        let mut bounds = RECT::default();
        if command == ABOUT {
            // SAFETY: The owned menu is still live while its bounds are copied.
            unsafe {
                let _ = GetWindowRect(surface.hwnd(), &mut bounds);
            }
        }
        self.close_surface();
        if command == ABOUT {
            self.open_about(POINT {
                x: bounds.left,
                y: bounds.top,
            });
        } else {
            self.command(command);
        }
    }

    fn open_about(&mut self, point: POINT) {
        self.surface = menu::Surface::open(
            self.hwnd,
            point,
            &self.locale,
            &self.tokens,
            self.appearance.palette,
            true,
        )
        .ok();
    }

    fn command(&mut self, command: usize) {
        let source = self.menu_source.take();
        match command {
            OPEN => {
                self.hover = Hover::Idle;
                self.popup_anchor =
                    source.and_then(|(point, _)| self.monitors.as_ref()?.anchor_at(point));
                let _ = self.show_popup(true);
            }
            REFRESH => self.live.request_refresh(Refresh::Manual),
            menu::REPOSITORY => {
                let _ = thread::Builder::new()
                    .name("open-repository".into())
                    .spawn(|| {
                        // SAFETY: Opens a fixed URL after a user command, in the worker's COM apartment.
                        unsafe {
                            if RoInitialize(RO_INIT_SINGLETHREADED).is_ok() {
                                let _apartment = Apartment;
                                windows::Win32::UI::Shell::ShellExecuteW(
                                    None,
                                    w!("open"),
                                    w!("https://github.com/denwir/CodexUsageMonitor"),
                                    None,
                                    None,
                                    SW_SHOWNORMAL,
                                );
                            }
                        }
                    });
            }
            SETTINGS | menu::native::MONITOR_SETTINGS => {
                if self.pending.is_some() && self.dialog.is_none() {
                    return;
                }
                self.hide();
                if let Some(dialog) = &self.dialog {
                    dialog.show();
                    self.refresh_startup_status();
                } else {
                    self.open_settings();
                }
                if command == menu::native::MONITOR_SETTINGS
                    && let Some(dialog) = &self.dialog
                {
                    dialog.show_monitors();
                }
            }
            // SAFETY: This requests shutdown of the current thread's message pump.
            EXIT => unsafe { PostQuitMessage(0) },
            _ if command >= menu::native::TOGGLE_WIDGET
                && self.pending.is_none()
                && self.dialog.is_none()
                && self.config_path.is_some() =>
            {
                let mut next = self.config.clone();
                let (utc, date, _) = notifications::time_fields(SystemClock.now().utc);
                if let Some(mode) = menu::native::monitor_selection(command) {
                    if mode == MonitorMode::Selected && next.ui.monitors.selected.is_none() {
                        self.command(menu::native::MONITOR_SETTINGS);
                    } else if next.ui.monitors.mode != mode {
                        next.ui.monitors.mode = mode;
                        self.queue_save(next);
                    }
                } else if let Some(mode) = menu::native::popup_selection(command) {
                    if next.ui.dashboard.mode != mode {
                        next.ui.dashboard.mode = mode;
                        self.queue_save(next);
                    }
                } else if let Some(scheme) = menu::native::scheme_selection(command) {
                    if next.ui.appearance.color_scheme != scheme {
                        next.ui.appearance.color_scheme = scheme;
                        self.queue_save(next);
                    }
                } else if let Some(dnd) = menu::native::dnd_selection(command, utc, date) {
                    if next.notifications.dnd != dnd {
                        next.notifications.dnd = dnd;
                        self.queue_save(next);
                    }
                } else if next.ui.monitors.mode == MonitorMode::Custom {
                    if let Some((point, Some(id))) = source
                        && self
                            .monitors
                            .as_ref()
                            .and_then(|monitors| monitors.id_at(point))
                            == Some(id.as_str())
                        && menu::native::widget_override_selection(&mut next.ui, &id, command)
                    {
                        self.queue_save(next);
                    }
                } else if menu::native::widget_selection(&mut next.ui, command) {
                    self.queue_save(next);
                }
            }
            _ => {}
        }
    }

    fn configure_widget(&mut self) {
        // Tray has no overlay. Keep monitor discovery only while Settings consumes it.
        if self.config.ui.mode == Mode::Tray && self.dialog.is_none() {
            // SAFETY: this timer belongs to the message-loop window.
            unsafe {
                let _ = KillTimer(Some(self.hwnd), WIDGET_TIMER);
            }
            self.monitors = None;
            if self.hover.is_open() {
                self.hide();
            }
            self.popup_anchor = None;
            self.hover = Hover::Idle;
            return;
        }
        if self.monitors.is_none() {
            self.monitors = Manager::new(self.hwnd);
        }
        if let Some(monitors) = &mut self.monitors {
            monitors.configure(&self.config.ui);
            let delay = if self.config.ui.mode == Mode::Auto {
                60
            } else {
                250
            };
            // SAFETY: The sampling timer belongs to the UI thread's tray window.
            if unsafe { SetTimer(Some(self.hwnd), WIDGET_TIMER, delay, None) } == 0 {
                self.monitors = None;
            }
        }
    }

    fn widget_dirty(&mut self) {
        if let Some(monitors) = &mut self.monitors {
            monitors.invalidate();
        }
    }

    fn tick_widget(&mut self) {
        let now = SystemClock.now();
        let view = usage_view(&self.update, &self.config.provider, now.monotonic);
        let windows = [WindowKind::FiveHours, WindowKind::SevenDays]
            .map(|kind| view.snapshot.and_then(|snapshot| snapshot.window(kind)));
        let limits = windows.map(|window| {
            let value = window.map(|window| window.remaining);
            let band = if view.freshness == Freshness::Stale {
                LimitBand::Unknown
            } else {
                self.thresholds.classify(value)
            };
            (value, band)
        });
        let mut details = widget::Details {
            locale: self.locale,
            ..Default::default()
        };
        if view.freshness == Freshness::Fresh {
            details.reset_minutes = windows.map(|window| match window?.reset_status(now.utc) {
                ResetStatus::Remaining(duration) => Some(
                    duration
                        .as_secs()
                        .saturating_add(u64::from(duration.subsec_nanos() > 0))
                        .div_ceil(60),
                ),
                _ => None,
            });
            if let Some(snapshot) = self.current_analytics() {
                details.trends = std::array::from_fn(|i| snapshot.windows[i].trend_direction());
            }
        }
        let hover_suppressed = mouse_menu::MouseMenu::native_active()
            || self.surface.is_some()
            || self.dialog.is_some()
            || (self.showing && !self.hover.is_open());
        let anchor = if let Some(monitors) = &mut self.monitors {
            if monitors.update(&self.config.ui)
                && let Some(dialog) = &self.dialog
            {
                dialog.update_monitors(monitors.monitors());
            }
            monitors.draw(
                &self.tokens,
                &self.config.ui,
                &WidgetFrame {
                    appearance: self.appearance,
                    limits,
                    connection: view.connection,
                    details,
                },
            );
            monitors.hover_anchor(self.hover.is_open())
        } else {
            None
        };
        if self.showing
            && self.popup_anchor.is_some_and(|anchor| {
                self.monitors
                    .as_ref()
                    .is_none_or(|monitors| !monitors.owns_anchor(anchor))
            })
        {
            if self.hover.is_open() {
                self.hide();
            } else {
                self.popup_anchor = None;
                let _ = self.position();
                self.invalidate();
            }
        } else if self.hover.is_open() && anchor.is_some() && self.popup_anchor != anchor {
            self.popup_anchor = anchor;
            let _ = self.position();
            self.invalidate();
        }
        if hover_suppressed {
            self.hover = Hover::Idle;
            return;
        }

        let was_open = self.hover.is_open();
        let over_popup = if was_open {
            // SAFETY: The popup belongs to this thread and both output buffers are valid.
            unsafe {
                let mut cursor = POINT::default();
                let mut bounds = RECT::default();
                GetCursorPos(&mut cursor).is_ok()
                    && GetWindowRect(self.hwnd, &mut bounds).is_ok()
                    && as_rect(bounds).contains_point(cursor.x, cursor.y)
            }
        } else {
            false
        };
        self.hover = self
            .hover
            .advance(Instant::now(), anchor.is_some(), over_popup);
        if was_open && !self.hover.is_open() {
            self.hide();
        } else if !was_open && self.hover.is_open() {
            self.popup_anchor = anchor;
            if self.show_popup(false).is_err() {
                self.hover = Hover::Blocked;
            }
        }
    }

    fn open_settings(&mut self) {
        match settings::Dialog::open(
            self.hwnd,
            &self.config,
            self.config_path.as_deref(),
            self.settings_placement.state,
            &self.tokens,
            self.appearance.palette,
            system_is_dark(self.system_ui.as_ref()),
        ) {
            Ok(dialog) => {
                dialog.set_history_message(self.history_settings_label());
                self.dialog = Some(dialog);
                self.refresh_startup_status();
                if self.config.ui.mode == Mode::Tray {
                    self.configure_widget();
                    if let Some(monitors) = &mut self.monitors {
                        // Start async discovery now rather than waiting for the timer.
                        monitors.update(&self.config.ui);
                    }
                }
                if let (Some(dialog), Some(monitors)) = (&self.dialog, &self.monitors) {
                    dialog.update_monitors(monitors.monitors());
                }
            }
            Err(error) => self.settings_error(&error.to_string()),
        }
    }

    fn refresh_startup_status(&mut self) {
        let Some(dialog) = &self.dialog else { return };
        if self.startup_check.is_some() {
            self.startup_recheck = true;
            return;
        }
        dialog.set_startup_message(local(
            &self.locale,
            "Проверяем ярлык автозагрузки…",
            "Checking Startup shortcut…",
        ));
        let path = self.config_path.clone();
        let portable = self.portable;
        let owner = self.hwnd.0 as isize;
        let (send, result) = mpsc::sync_channel(1);
        // One on-demand worker, no file or registry I/O in the window procedure.
        match thread::Builder::new()
            .name("startup-status".into())
            .spawn(move || {
                let status = catch_unwind(AssertUnwindSafe(|| {
                    // SAFETY: Shell shortcut inspection uses this worker's own STA.
                    if unsafe { RoInitialize(RO_INIT_SINGLETHREADED) }.is_err() {
                        return autostart::Status::unknown();
                    }
                    let _apartment = Apartment;
                    autostart::status(path.as_deref(), portable)
                }))
                .unwrap_or_else(|_| autostart::Status::unknown());
                if send.send(status).is_ok() {
                    // SAFETY: The worker is joined before destroying its owner.
                    unsafe {
                        let _ = PostMessageW(
                            Some(HWND(owner as *mut _)),
                            STARTUP_STATUS_READY,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                }
            }) {
            Ok(worker) => self.startup_check = Some(StartupCheck { worker, result }),
            Err(_) => {
                dialog.set_startup_message(autostart::Status::unknown().message(&self.locale))
            }
        }
    }

    fn finish_startup_check(&mut self) {
        let status = match self
            .startup_check
            .as_ref()
            .map(|check| check.result.try_recv())
        {
            Some(Ok(status)) => status,
            Some(Err(mpsc::TryRecvError::Disconnected)) => autostart::Status::unknown(),
            _ => return,
        };
        if let Some(check) = self.startup_check.take() {
            let _ = check.worker.join();
        }
        if std::mem::take(&mut self.startup_recheck) {
            self.refresh_startup_status();
        } else if let Some(dialog) = &self.dialog {
            dialog.set_startup_message(status.message(&self.locale));
        }
    }

    fn start_save(&mut self, close: bool, sync_startup: bool) {
        if self.pending.is_some() {
            return;
        }
        let Some(dialog) = &self.dialog else { return };
        if self.config_path.is_none() {
            self.settings_error(local(
                &self.locale,
                "Не указан путь конфигурации.",
                "No configuration path is available.",
            ));
            return;
        }
        let next = match dialog.read(&self.config) {
            Ok(next) => next,
            Err(reason) => {
                self.settings_error(reason);
                return;
            }
        };
        if next == self.config && !sync_startup {
            if close {
                self.close_settings();
            }
            return;
        }
        self.queue_settings_save(next, sync_startup);
        self.close_after_save = close && self.pending.is_some();
    }

    fn queue_save(&mut self, next: Config) {
        self.queue_settings_save(next, false);
    }

    fn queue_settings_save(&mut self, next: Config, sync_startup: bool) {
        // SAFETY: The dialog and timer belong to the UI thread. The worker owns its data
        // and performs file and shortcut operations without touching any native controls.
        unsafe {
            if SetTimer(Some(self.hwnd), SAVE_TIMER, 250, None) == 0 {
                self.settings_error("Could not start the settings save");
                return;
            }
        }
        let previous = self.config.clone();
        let path = self.config_path.clone();
        let portable = self.portable;
        let owner = self.hwnd.0 as isize;
        let (publish, result) = mpsc::sync_channel(1);
        let save = thread::Builder::new()
            .name("save-settings".into())
            .spawn(move || {
                let outcome = catch_unwind(AssertUnwindSafe(|| {
                    let path =
                        path.ok_or_else(|| "No configuration path is available".to_owned())?;
                    persist_settings(&path, &previous, &next, portable, sync_startup)?;
                    Ok(next)
                }))
                .unwrap_or_else(|_| Err("Settings save failed".into()));
                if publish.send(outcome).is_ok() {
                    // SAFETY: Shutdown joins this worker before destroying its owner.
                    // The message carries no pointers. The immutable result is in the channel.
                    unsafe {
                        let _ = PostMessageW(
                            Some(HWND(owner as *mut _)),
                            SAVE_READY,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                }
            });
        match save {
            Ok(worker) => {
                self.pending = Some(PendingSave { worker, result });
                // SAFETY: The settings window is owned by this thread and lives through EnableWindow.
                if let Some(dialog) = &self.dialog {
                    unsafe {
                        let _ = EnableWindow(dialog.hwnd(), false);
                    }
                }
            }
            Err(error) => {
                // SAFETY: Stop the timer allocated above before reporting the spawn failure.
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), SAVE_TIMER);
                }
                self.settings_error(&error.to_string());
            }
        }
    }

    fn finish_save(&mut self) {
        let result = match self.pending.as_ref().map(|save| save.result.try_recv()) {
            Some(Ok(result)) => result,
            Some(Err(mpsc::TryRecvError::Disconnected)) => Err("Settings save failed".into()),
            _ => return,
        };
        if let Some(save) = self.pending.take() {
            // The worker has completed file I/O and only posts its UI notification.
            let _ = save.worker.join();
        }
        // SAFETY: The save timer and the active dialog are owned by this thread.
        unsafe {
            let _ = KillTimer(Some(self.hwnd), SAVE_TIMER);
            if let Some(dialog) = &self.dialog {
                let _ = EnableWindow(dialog.hwnd(), true);
            }
        }
        let close = std::mem::take(&mut self.close_after_save);
        match result {
            Ok(config) => {
                let reopen =
                    !close && self.dialog.is_some() && self.config.ui.locale != config.ui.locale;
                if close || reopen {
                    self.close_settings();
                }
                self.apply_settings(config);
                if reopen {
                    self.open_settings();
                }
            }
            Err(error) => self.settings_error(&error),
        }
        self.refresh_startup_status();
    }

    fn apply_settings(&mut self, config: Config) {
        if self.config.ui.locale != config.ui.locale {
            if !self.showing {
                // Invalidate stale language-specific formats without building
                // replacements for a hidden Dashboard.
                self.renderer = DashboardCache::cold();
            } else if let Some(current) = self.renderer.get_mut()
                && let Ok(renderer) = Renderer::new(&self.tokens, &config.ui.locale)
            {
                *current = renderer;
            }
            // SAFETY: All windows are live and the title buffers remain valid during the calls.
            unsafe {
                for (button, title) in [
                    (
                        self.settings,
                        local(&config.ui.locale, "Настройки", "Settings"),
                    ),
                    (
                        self.refresh,
                        local(&config.ui.locale, "Обновить", "Refresh"),
                    ),
                ] {
                    let title = wide(title);
                    let _ = SetWindowTextW(button, PCWSTR(title.as_ptr()));
                }
            }
        }
        if let Some(thresholds) = Thresholds::new(
            config.limits.warning_percent,
            config.limits.critical_percent,
        ) {
            if self.thresholds != thresholds {
                self.crossings.rebase();
            }
            self.thresholds = thresholds;
        }
        if self.config.provider != config.provider {
            self.provider_revision = self.provider_revision.wrapping_add(1);
            self.live
                .reconfigure(self.provider_revision, config.provider.clone());
            self.update = ProviderUpdate::default();
            self.freshness = Freshness::Missing;
            self.crossings = Crossings::default();
            self.smart_alerts.forget_usage();
            self.requested_resets = [None; 2];
        }
        if (self.config.history != config.history
            || self.config.general.notifications != config.general.notifications)
            && let Some(history) = &self.history
        {
            history.configure(config.history, config.general.notifications);
        }
        self.locale = config.ui.locale;
        self.config = config;
        let appearance = resolve_theme(&self.tokens, &self.config.ui, self.system_ui.as_ref());
        self.appearance = appearance;
        if let Some(surface) = &self.surface {
            let _ = surface.set_palette(&self.tokens, self.appearance.palette);
        }
        if let Some(dialog) = &self.dialog {
            dialog.set_palette(
                self.appearance.palette,
                system_is_dark(self.system_ui.as_ref()),
            );
            dialog.set_history_message(self.history_settings_label());
        }
        self.configure_widget();
        if self.monitors.is_some() {
            self.tick_widget();
        }
        if self.showing {
            let _ = self.position();
        }
        self.update_title();
        let _ = self.update_tray(false);
        self.invalidate();
    }

    fn close_settings(&mut self) {
        if let Some(dialog) = self.dialog.take()
            && let Some(placement) = dialog.placement()
        {
            self.settings_placement.remember(placement);
        }
        if self.config.ui.mode == Mode::Tray {
            self.configure_widget();
        }
    }

    fn settings_close_action(&mut self, action: usize, section: usize) {
        if self.pending.is_some() {
            return;
        }
        let Some(dialog) = &self.dialog else { return };
        if action == 2 {
            dialog.reset_section(section, &self.locale);
            return;
        }
        if action == 1
            || dialog
                .read(&self.config)
                .is_ok_and(|draft| draft == self.config)
        {
            self.close_settings();
            return;
        }
        let title = wide(local(
            &self.locale,
            "Несохранённые изменения",
            "Unsaved changes",
        ));
        let question = wide(local(
            &self.locale,
            "Сохранить изменения перед закрытием?",
            "Save changes before closing?",
        ));
        // SAFETY: The dialog and both text buffers remain live for the modal prompt.
        let answer = unsafe {
            MessageBoxW(
                Some(dialog.hwnd()),
                PCWSTR(question.as_ptr()),
                PCWSTR(title.as_ptr()),
                MB_YESNOCANCEL | MB_ICONQUESTION | MB_DEFBUTTON3,
            )
        };
        match answer {
            IDYES => self.start_save(true, false),
            IDNO => self.close_settings(),
            _ => {}
        }
    }

    fn settings_error(&self, message: &str) {
        let title = wide(local(
            &self.locale,
            "Настройки Codex Usage",
            "Codex Usage settings",
        ));
        let message = wide(message);
        let owner = self
            .dialog
            .as_ref()
            .map(settings::Dialog::hwnd)
            .unwrap_or(self.hwnd);
        // SAFETY: Text buffers and the parent window stay live through MessageBoxW.
        unsafe {
            MessageBoxW(
                Some(owner),
                PCWSTR(message.as_ptr()),
                PCWSTR(title.as_ptr()),
                MB_OK | MB_ICONERROR,
            );
        }
    }

    fn clear_history(&self) {
        let Some(dialog) = &self.dialog else { return };
        let Some(history) = &self.history else {
            self.settings_error(local(
                &self.locale,
                "История недоступна.",
                "History is unavailable.",
            ));
            return;
        };
        let title = wide(local(&self.locale, "История лимитов", "Usage history"));
        let message = wide(local(
            &self.locale,
            "Удалить все сохранённые наблюдения? Это действие нельзя отменить.",
            "Delete all saved observations? This cannot be undone.",
        ));
        // SAFETY: The dialog and text remain live during the modal confirmation.
        let confirmed = unsafe {
            MessageBoxW(
                Some(dialog.hwnd()),
                PCWSTR(message.as_ptr()),
                PCWSTR(title.as_ptr()),
                MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING,
            ) == IDYES
        };
        if confirmed {
            history.clear();
        }
    }

    fn history_settings_label(&self) -> &'static str {
        let status = self.history.as_ref().map(History::status);
        let collecting = status == Some(history::Status::Ready) && self.history_is_collecting();
        settings::history_storage_status(&self.locale, status, collecting)
    }

    fn history_is_collecting(&self) -> bool {
        self.current_analytics().is_some_and(|snapshot| {
            snapshot
                .windows
                .iter()
                .any(|window| window.forecast == Forecast::Collecting)
        })
    }

    fn history_label(&self) -> Option<&'static str> {
        if self.history.as_ref().map(History::status) == Some(history::Status::ClearPending) {
            return Some(local(&self.locale, "Ожидает очистки", "Clear pending"));
        }
        if !self.config.history.enabled {
            return Some(local(&self.locale, "История выключена", "History disabled"));
        }
        let status = self.history.as_ref().map(History::status);
        match status {
            Some(history::Status::Unavailable) => Some(local(
                &self.locale,
                "История недоступна",
                "History unavailable",
            )),
            Some(history::Status::Cleared) => {
                Some(local(&self.locale, "История очищена", "History cleared"))
            }
            Some(history::Status::Ready) if self.history_is_collecting() => {
                Some(local(&self.locale, "Сбор статистики", "Collecting history"))
            }
            None => Some(local(
                &self.locale,
                "История недоступна",
                "History unavailable",
            )),
            _ => None,
        }
    }

    fn current_analytics(&self) -> Option<std::sync::Arc<history::AnalyticsSnapshot>> {
        if !self.config.history.enabled
            || self.freshness != Freshness::Fresh
            || !matches!(
                self.update.state.connection(),
                Connection::Online | Connection::Refreshing
            )
        {
            return None;
        }
        let snapshot = self
            .history
            .as_ref()?
            .analytics(self.update.confirmed_at?)?;
        let now = SystemClock
            .now()
            .utc
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_secs();
        (i64::try_from(now).ok()? >= snapshot.utc).then_some(snapshot)
    }

    fn paint(&mut self) {
        // SAFETY: Pair BeginPaint and EndPaint on the owning UI thread.
        unsafe {
            let mut paint = PAINTSTRUCT::default();
            let dc = BeginPaint(self.hwnd, &mut paint);
            self.paint_client(dc);
            let _ = EndPaint(self.hwnd, &paint);
        }
    }

    fn paint_client(&mut self, dc: HDC) {
        if !self.showing || dc.is_invalid() {
            return;
        }
        let history = self.history_label();
        let analytics = (self.dashboard_mode != DashboardMode::Compact)
            .then(|| self.current_analytics())
            .flatten();
        // SAFETY: The client rectangle lives through the synchronous window query.
        unsafe {
            let mut client = RECT::default();
            if GetClientRect(self.hwnd, &mut client).is_ok()
                && client.right > 0
                && client.bottom > 0
                && let Some(renderer) = self.renderer.get_mut()
            {
                let now = SystemClock.now();
                let view = usage_view(&self.update, &self.config.provider, now.monotonic);
                let status = status_text(
                    &self.locale,
                    view.connection,
                    view.freshness,
                    self.update.error,
                );
                let frame = Frame {
                    palette: self.appearance.palette,
                    thresholds: self.thresholds,
                    locale: &self.locale,
                    view,
                    status,
                    plan: self.update.plan,
                    history,
                    mode: self.dashboard_mode,
                    options: self.config.ui.dashboard,
                    analytics: analytics.as_deref(),
                    analytics_config: self.config.analytics,
                    now: now.utc,
                };
                let _ = renderer.paint_to_dc(dc, self.dpi, &client, &self.tokens.dashboard, frame);
            }
        }
    }

    fn button_pointer(&mut self, message: &MSG) {
        if message.hwnd != self.settings && message.hwnd != self.refresh {
            return;
        }
        if message.message == WM_MOUSELEAVE && self.button_hover != message.hwnd {
            return;
        }
        let next = if message.message == WM_MOUSELEAVE {
            HWND::default()
        } else {
            message.hwnd
        };
        if next == self.button_hover {
            return;
        }
        let previous = std::mem::replace(&mut self.button_hover, next);
        // SAFETY: Both controls and mouse tracking belong to this UI thread.
        unsafe {
            if !previous.is_invalid() {
                let _ = InvalidateRect(Some(previous), None, false);
            }
            let _ = InvalidateRect(Some(message.hwnd), None, false);
            if !next.is_invalid() {
                let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: next,
                    dwHoverTime: 0,
                });
            }
        }
    }

    fn paint_button(&self, item: &DRAWITEMSTRUCT) {
        let selected = item.itemState.0 & ODS_SELECTED.0 != 0;
        let hovered = self.button_hover == item.hwndItem;
        let palette = self.appearance.palette;
        let highlighted = (hovered || selected) && item.itemState.0 & ODS_DISABLED.0 == 0;
        let background = if highlighted && palette.high_contrast {
            palette.accent
        } else if selected {
            palette.card
        } else if hovered {
            palette.control
        } else {
            palette.window
        };
        let ink = if item.itemState.0 & ODS_DISABLED.0 != 0 {
            palette.secondary
        } else if highlighted && palette.high_contrast {
            palette.on_accent
        } else if highlighted {
            palette.accent
        } else {
            palette.text
        };
        let mut label = [if item.hwndItem == self.settings {
            0xE713
        } else {
            0xE72C
        }];
        // SAFETY: WM_DRAWITEM supplies a live HDC. Restore GDI state before dropping the font.
        unsafe {
            corners::control(
                item.hDC,
                item.rcItem,
                px(self.tokens.widget.radius, self.dpi),
                px(self.tokens.borders.focus, self.dpi),
                [
                    palette.window,
                    if item.itemState.0 & ODS_FOCUS.0 != 0 {
                        palette.accent
                    } else {
                        background
                    },
                    background,
                ],
            );
            let previous_mode = SetBkMode(item.hDC, TRANSPARENT);
            let previous_color = SetTextColor(item.hDC, colorref(ink));
            if let Ok((font, _)) = menu::native::resolve_font(
                ["Segoe Fluent Icons", "Segoe MDL2 Assets"],
                16,
                FW_NORMAL.0 as u16,
                self.dpi,
                ANTIALIASED_QUALITY,
            ) {
                let previous_font = SelectObject(item.hDC, font.0);
                let mut bounds = item.rcItem;
                DrawTextW(
                    item.hDC,
                    &mut label,
                    &mut bounds,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                if !previous_font.is_invalid() {
                    SelectObject(item.hDC, previous_font);
                }
            }
            SetTextColor(item.hDC, previous_color);
            if previous_mode > 0 {
                SetBkMode(item.hDC, BACKGROUND_MODE(previous_mode as u32));
            }
        }
    }

    fn invalidate(&self) {
        if self.showing {
            // SAFETY: All windows are live and owned by this thread.
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
        }
    }
}

fn persist_settings(
    path: &Path,
    previous: &Config,
    next: &Config,
    portable: bool,
    sync_startup: bool,
) -> std::result::Result<(), String> {
    let staged = next
        .stage(path, previous)
        .map_err(|error| error.to_string())?;
    if !sync_startup && previous.general.autostart == next.general.autostart {
        return staged.commit(path).map_err(|error| error.to_string());
    }
    // SAFETY: This worker owns a single-threaded COM apartment for shell shortcut operations.
    unsafe { RoInitialize(RO_INIT_SINGLETHREADED).map_err(|error| error.to_string())? };
    let _apartment = Apartment;
    let startup = autostart::set_enabled(path, portable, next.general.autostart)?;
    if let Err(error) = staged.commit(path) {
        return match startup.rollback() {
            Ok(_) => Err(error.to_string()),
            Err(rollback) => Err(format!(
                "{error}; Startup shortcut rollback failed: {rollback}"
            )),
        };
    }
    Ok(())
}

fn usage_view<'a>(
    update: &'a ProviderUpdate,
    config: &ProviderConfig,
    now: Instant,
) -> UsageView<'a> {
    update.state.view(
        now,
        Duration::from_secs(config.stale_seconds),
        Duration::from_secs(config.cache_expiry_seconds),
    )
}

fn tray_registration_result(retry: &mut Option<u8>, registered: bool) -> bool {
    if registered {
        *retry = None;
        return false;
    }
    let remaining = retry.unwrap_or(TRAY_WARNING_ATTEMPTS);
    *retry = Some(remaining.saturating_sub(1));
    remaining == 1
}

pub(super) fn value_text(value: Option<RemainingPercent>, connection: Connection) -> String {
    value.map_or_else(
        || {
            if connection == Connection::Loading {
                "…".into()
            } else {
                "—".into()
            }
        },
        |value| value.to_string(),
    )
}

fn status_text(
    locale: &Locale,
    connection: Connection,
    freshness: Freshness,
    error: Option<ProviderError>,
) -> &'static str {
    match error {
        Some(ProviderError::ExecutableNotFound) => {
            return local(locale, "Укажите путь к Codex CLI", "Set the Codex CLI path");
        }
        Some(ProviderError::CannotStart) => {
            return local(
                locale,
                "Не удалось запустить CLI",
                "Could not start Codex CLI",
            );
        }
        Some(ProviderError::UnsupportedAccount) => {
            return local(locale, "Нужен аккаунт ChatGPT", "ChatGPT account required");
        }
        Some(ProviderError::Unsupported) => {
            return local(
                locale,
                "CLI несовместим · обновите",
                "Incompatible CLI · update it",
            );
        }
        _ => {}
    }
    if freshness == Freshness::Stale {
        return match connection {
            Connection::Offline => local(
                locale,
                "Нет связи · данные устарели",
                "Offline · stale data",
            ),
            Connection::Refreshing => local(
                locale,
                "Обновление · данные устарели",
                "Refreshing · stale data",
            ),
            _ => local(locale, "Данные устарели", "Stale data"),
        };
    }
    if freshness == Freshness::Expired && connection == Connection::Online {
        return local(locale, "Срок данных истёк", "Data expired");
    }
    match connection {
        Connection::Loading => local(locale, "Загрузка", "Loading"),
        Connection::Refreshing => local(locale, "Обновление", "Refreshing"),
        Connection::Online => local(locale, "Подключено", "Connected"),
        Connection::Offline => local(locale, "Нет связи", "Offline"),
        Connection::Unauthorized => local(locale, "Войдите в Codex CLI", "Sign in to Codex CLI"),
        Connection::Unsupported => local(locale, "Не поддерживается", "Unsupported"),
    }
}

#[test]
fn provider_status_distinguishes_missing_cli_account_and_method() {
    for (connection, error, expected) in [
        (
            Connection::Unsupported,
            ProviderError::ExecutableNotFound,
            "Set the Codex CLI path",
        ),
        (
            Connection::Offline,
            ProviderError::CannotStart,
            "Could not start Codex CLI",
        ),
        (
            Connection::Unauthorized,
            ProviderError::Unauthorized,
            "Sign in to Codex CLI",
        ),
        (
            Connection::Unsupported,
            ProviderError::UnsupportedAccount,
            "ChatGPT account required",
        ),
        (
            Connection::Unsupported,
            ProviderError::Unsupported,
            "Incompatible CLI · update it",
        ),
    ] {
        assert_eq!(
            status_text(
                &Locale::English,
                connection,
                Freshness::Missing,
                Some(error)
            ),
            expected
        );
    }
}

fn resolve_theme(tokens: &Tokens, ui: &UiConfig, system: Option<&UISettings>) -> ResolvedTheme {
    let mut contrast = HIGHCONTRASTW {
        cbSize: size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    // SAFETY: SPI_GETHIGHCONTRAST writes to an initialized HIGHCONTRASTW and changes no settings.
    let high_contrast = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            contrast.cbSize,
            Some((&mut contrast as *mut HIGHCONTRASTW).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
            && contrast.dwFlags.0 & HCF_HIGHCONTRASTON.0 != 0
    };
    let high_contrast = high_contrast.then(|| {
        let color = |index| {
            // SAFETY: These valid system color indices require no caller-owned pointers.
            let value = unsafe { GetSysColor(index) };
            Rgb(value as u8, (value >> 8) as u8, (value >> 16) as u8)
        };
        let background = color(COLOR_WINDOW);
        let foreground = color(COLOR_WINDOWTEXT);
        let accent = color(COLOR_HIGHLIGHT);
        Palette {
            window: background,
            card: background,
            control: background,
            border: foreground,
            control_border: foreground,
            text: foreground,
            secondary: foreground,
            track: color(COLOR_GRAYTEXT),
            healthy: foreground,
            warning: foreground,
            critical: foreground,
            exhausted: foreground,
            unknown: foreground,
            stale: foreground,
            accent,
            on_accent: color(COLOR_HIGHLIGHTTEXT),
            dark: false,
            high_contrast: true,
            indicate_without_color: true,
        }
    });
    let system_dark = system_is_dark(system);
    tokens.accents.resolve(
        &tokens.themes,
        ui.theme,
        ui.appearance,
        system_dark,
        high_contrast,
    )
}

fn system_is_dark(system: Option<&UISettings>) -> bool {
    system
        .and_then(|ui| ui.GetColorValue(UIColorType::Background).ok())
        .is_some_and(|color| u16::from(color.R) + u16::from(color.G) + u16::from(color.B) < 384)
}

fn as_rect(rect: RECT) -> Rect {
    Rect {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

fn colorref(Rgb(r, g, b): Rgb) -> COLORREF {
    COLORREF(u32::from(r) | u32::from(g) << 8 | u32::from(b) << 16)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dashboard_action_icons_fit_their_buttons_at_supported_dpi() {
        // SAFETY: The test owns its memory DC and restores the font before RAII cleanup.
        unsafe {
            let dc = widget::Memory(CreateCompatibleDC(None));
            assert!(!dc.0.is_invalid());
            for dpi in [96, 120, 144, 192] {
                let (font, _) = menu::native::resolve_font(
                    ["Segoe Fluent Icons", "Segoe MDL2 Assets"],
                    16,
                    FW_NORMAL.0 as u16,
                    dpi,
                    ANTIALIASED_QUALITY,
                )
                .unwrap();
                let _selected = widget::Selected::new(&dc, font.0).unwrap();
                for icon in [0xE713, 0xE72C] {
                    let mut size = SIZE::default();
                    assert!(GetTextExtentPoint32W(dc.0, &[icon], &mut size).as_bool());
                    assert!(size.cx > 0 && size.cx <= px(24, dpi));
                    assert!(size.cy > 0 && size.cy <= px(24, dpi));
                }
            }
        }
    }

    #[test]
    fn tray_registration_warns_once_and_can_still_recover() {
        let mut retry = Some(TRAY_WARNING_ATTEMPTS);
        for _ in 1..TRAY_WARNING_ATTEMPTS {
            assert!(!tray_registration_result(&mut retry, false));
        }
        assert!(tray_registration_result(&mut retry, false));
        assert!(!tray_registration_result(&mut retry, false));
        assert_eq!(retry, Some(0));
        assert!(!tray_registration_result(&mut retry, true));
        assert_eq!(retry, None);
    }
}
