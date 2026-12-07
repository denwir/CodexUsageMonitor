mod autostart;
mod live;
mod menu;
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
            Controls::{DRAWITEMSTRUCT, ODS_FOCUS, ODS_SELECTED},
            HiDpi::{
                DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow,
                GetSystemMetricsForDpi, SetProcessDpiAwarenessContext,
            },
            Input::KeyboardAndMouse::{EnableWindow, SetFocus, VK_ESCAPE, VK_F5},
            Shell::{NIN_SELECT, NINF_KEY},
            WindowsAndMessaging::*,
        },
    },
    core::{Error, PCWSTR, Result, w},
};

use crate::{
    analytics::Forecast,
    config::{Config, Locale, Mode, PopupMode, ProviderConfig, Theme},
    domain::{
        clock::{Clock, SystemClock},
        notifications::{Crossings, SmartAlerts},
        state::{Connection, Freshness, UsageView},
        usage::{LimitBand, RemainingPercent, Thresholds, WindowKind},
    },
    history::{self, History},
    provider::app_server::{ProviderError, ProviderUpdate},
    ui::{Palette, Rect, Rgb, Tokens, icon_pixels, place_popup, px},
};

use self::{
    live::Live,
    popup::{Frame, Renderer, local},
    tray::Tray,
    widget::{Hover, Overlay},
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

pub fn run_tray(config: Config, config_path: Option<PathBuf>, portable: bool) -> Result<()> {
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
        let palette = select_palette(&tokens, &config.ui.theme, system_ui.as_ref());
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
            renderer: None,
            tokens,
            palette,
            thresholds,
            locale,
            theme: config.ui.theme,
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
            showing: false,
            expanded: false,
            hover: Hover::Idle,
            popup_anchor: None,
            settings_placement: settings::Placement::load(config_path.as_deref()),
            config_path,
            config,
            dialog: None,
            surface: None,
            mouse_menu: mouse_menu::MouseMenu::install(),
            pending: None,
            crossings: Crossings::default(),
            smart_alerts: SmartAlerts::default(),
            notification_scope: None,
            overlay: None,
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
            let _ = save.join();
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
                        state.borrow_mut().start_save();
                        continue;
                    }
                    CLOSE_SETTINGS => {
                        let mut app = state.borrow_mut();
                        if app.pending.is_none() {
                            app.close_settings();
                        }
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
                            app.open_about(point);
                        } else {
                            app.command(chosen);
                        }
                        continue;
                    }
                    _ => {}
                }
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
                let _ = PostMessageW(Some(hwnd), CLOSE_SETTINGS, WPARAM(0), LPARAM(0));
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
    renderer: Option<Renderer>,
    tokens: Tokens,
    palette: Palette,
    thresholds: Thresholds,
    locale: Locale,
    theme: Theme,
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
    showing: bool,
    expanded: bool,
    hover: Hover,
    popup_anchor: Option<Rect>,
    config_path: Option<PathBuf>,
    config: Config,
    dialog: Option<settings::Dialog>,
    surface: Option<menu::Surface>,
    mouse_menu: Option<mouse_menu::MouseMenu>,
    settings_placement: settings::Placement,
    pending: Option<thread::JoinHandle<std::result::Result<Config, String>>>,
    crossings: Crossings,
    smart_alerts: SmartAlerts,
    notification_scope: Option<String>,
    overlay: Option<Overlay>,
}

impl App {
    fn handle(&mut self, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        // SAFETY: The window procedure supplies the standard message parameters on the UI
        // thread. WM_DRAWITEM carries a valid DRAWITEMSTRUCT for this synchronous callback.
        unsafe {
            match message {
                message if message == self.created => {
                    self.configure_widget();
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
                        dialog.set_history_message(self.history_label().unwrap_or(""));
                    }
                    self.invalidate();
                }
                WM_TIMER if wparam.0 == AGE_TIMER => {
                    if self.tray_retry.is_some() {
                        self.try_register_tray();
                    }
                    self.sync_usage();
                    self.refresh_if_due();
                    if self.showing {
                        self.invalidate();
                    }
                }
                WM_TIMER if wparam.0 == WIDGET_TIMER => self.tick_widget(),
                WIDGET_DIRTY => {
                    if let Some(widget) = &mut self.overlay {
                        widget.taskbar_changed();
                    }
                }
                WIDGET_FOREGROUND => {
                    if let Some(widget) = &mut self.overlay {
                        widget.foreground_changed();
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
                    if message == WM_DISPLAYCHANGE {
                        self.popup_anchor = None;
                    }
                    self.widget_dirty();
                    self.palette =
                        select_palette(&self.tokens, &self.theme, self.system_ui.as_ref());
                    if let Some(dialog) = &self.dialog {
                        dialog.set_palette(self.palette);
                    }
                    self.dpi = GetDpiForWindow(self.hwnd).max(96);
                    if let Some(renderer) = &mut self.renderer {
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
        let mut palette = self.palette;
        if self.freshness == Freshness::Stale {
            palette.healthy = palette.unknown;
            palette.warning = palette.unknown;
            palette.critical = palette.unknown;
        }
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
            self.live.request_refresh();
        }
    }

    fn show(&mut self) -> Result<()> {
        self.hover = Hover::Idle;
        if !self.showing {
            self.popup_anchor = self.overlay.as_ref().and_then(Overlay::anchor);
        }
        self.show_popup(true)
    }

    fn show_popup(&mut self, activate: bool) -> Result<()> {
        self.refresh_if_due();
        self.position()?;
        if self.renderer.is_none() {
            self.renderer = Some(Renderer::new(&self.tokens, &self.locale)?);
        }
        self.update_title();
        // SAFETY: The UI thread owns the window and its controls.
        unsafe {
            self.showing = true;
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            if activate {
                let _ = SetForegroundWindow(self.hwnd);
                let _ = SetFocus(Some(self.refresh));
            }
        }
        self.invalidate();
        Ok(())
    }

    fn hide(&mut self) {
        if self.showing {
            if self.hover.is_open() {
                self.hover = Hover::Blocked;
            }
            self.showing = false;
            if let Some(renderer) = &mut self.renderer {
                renderer.reset_surface();
            }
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
            let popup = &self.tokens.popup;
            let work = as_rect(info.rcWork);
            let expanded = self.config.smart_monitor.popup_mode == PopupMode::Expanded
                && popup.expanded_fits(work, dpi);
            if self.expanded != expanded
                && let Some(renderer) = &mut self.renderer
            {
                renderer.reset_surface();
            }
            self.expanded = expanded;
            let (width, height) = popup.size(expanded);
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
            let diameter = px(popup.radius * 2, dpi);
            let region = CreateRoundRectRgn(0, 0, width + 1, height + 1, diameter, diameter);
            if !region.is_invalid() && SetWindowRgn(self.hwnd, Some(region), true) == 0 {
                let _ = DeleteObject(region.into());
            }
            let (width, height) = popup.size(expanded);
            for (button, x, y, size) in [
                (self.settings, width - 48, 20, 32),
                (self.refresh, width - 44, height - 44, 28),
            ] {
                let (left, top) = (px(x, dpi), px(y, dpi));
                SetWindowPos(
                    button,
                    None,
                    left,
                    top,
                    px(x + size, dpi) - left,
                    px(y + size, dpi) - top,
                    SWP_NOACTIVATE | SWP_NOZORDER,
                )?;
            }
            if let Some(renderer) = &mut self.renderer {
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
        let menu_theme = match self.overlay.as_ref().and_then(Overlay::taskbar_is_dark) {
            Some(true) => Theme::Dark,
            Some(false) => Theme::Light,
            None => Theme::System,
        };
        let palette = select_palette(&self.tokens, &menu_theme, self.system_ui.as_ref());
        let (utc, date, _) = notifications::time_fields(SystemClock.now().utc);
        let menu = menu::native::NativeMenu::new(menu::native::Context {
            owner: self.hwnd,
            point,
            tokens: &self.tokens,
            palette,
            ui: &self.config.ui,
            popup_mode: self.config.smart_monitor.popup_mode,
            dnd: self.config.notifications.dnd.effective(utc, date),
            can_save: self.pending.is_none() && self.dialog.is_none() && self.config_path.is_some(),
            saving: self.pending.is_some(),
        });
        if menu.is_err()
            && self.mouse_menu.is_some()
            && let Ok(surface) = menu::Surface::open(
                self.hwnd,
                point,
                &self.locale,
                &self.tokens,
                self.palette,
                false,
            )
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
            self.palette,
            true,
        )
        .ok();
    }

    fn command(&mut self, command: usize) {
        match command {
            OPEN => {
                let _ = self.show();
            }
            REFRESH => self.live.request_refresh(),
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
            SETTINGS => {
                if self.pending.is_some() && self.dialog.is_none() {
                    return;
                }
                self.hide();
                if let Some(dialog) = &self.dialog {
                    dialog.show();
                } else {
                    match settings::Dialog::open(
                        self.hwnd,
                        &self.config,
                        self.config_path.as_deref(),
                        self.settings_placement.point,
                        &self.tokens,
                        self.palette,
                    ) {
                        Ok(dialog) => {
                            dialog.set_history_message(self.history_label().unwrap_or(""));
                            self.dialog = Some(dialog);
                        }
                        Err(error) => self.settings_error(&error.to_string()),
                    }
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
                if let Some(mode) = menu::native::popup_selection(command) {
                    if next.smart_monitor.popup_mode != mode {
                        next.smart_monitor.popup_mode = mode;
                        self.queue_save(next);
                    }
                } else if let Some(dnd) = menu::native::dnd_selection(command, utc, date) {
                    if next.notifications.dnd != dnd {
                        next.notifications.dnd = dnd;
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
        if self.config.ui.mode == Mode::Auto {
            if self.overlay.is_none() {
                self.overlay = Overlay::new(self.hwnd, self.config.ui.position);
                // SAFETY: The sampling timer belongs to this UI thread's live tray window.
                if self.overlay.is_some()
                    && unsafe { SetTimer(Some(self.hwnd), WIDGET_TIMER, 60, None) } == 0
                {
                    self.overlay = None;
                }
            }
            if let Some(widget) = &mut self.overlay {
                widget.position = self.config.ui.position;
            }
            self.widget_dirty();
        } else {
            self.overlay = None;
            // SAFETY: Removing this optional timer from the owning window is idempotent.
            unsafe {
                let _ = KillTimer(Some(self.hwnd), WIDGET_TIMER);
            }
        }
    }

    fn widget_dirty(&mut self) {
        if let Some(widget) = &mut self.overlay {
            widget.invalidate();
        }
    }

    fn tick_widget(&mut self) {
        let limits = self.remaining().map(|value| {
            let band = if self.freshness == Freshness::Stale {
                LimitBand::Unknown
            } else {
                self.thresholds.classify(value)
            };
            (value, band)
        });
        let hover_suppressed = mouse_menu::MouseMenu::native_active()
            || self.surface.is_some()
            || self.dialog.is_some()
            || (self.showing && !self.hover.is_open());
        let anchor = if let Some(widget) = &mut self.overlay {
            widget.tick(
                &self.tokens,
                self.palette,
                limits,
                self.update.state.connection(),
            );
            widget.hover_anchor(self.hover.is_open())
        } else {
            None
        };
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

    fn start_save(&mut self) {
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
        self.queue_save(next);
    }

    fn queue_save(&mut self, next: Config) {
        // SAFETY: The dialog and timer belong to the UI thread. The worker owns its data
        // and performs file and shortcut operations without touching any native controls.
        unsafe {
            if SetTimer(Some(self.hwnd), SAVE_TIMER, 50, None) == 0 {
                self.settings_error("Could not start the settings save");
                return;
            }
        }
        let previous = self.config.clone();
        let path = self.config_path.clone();
        let save = thread::Builder::new()
            .name("save-settings".into())
            .spawn(move || {
                let path = path.ok_or_else(|| "No configuration path is available".to_owned())?;
                persist_settings(&path, &previous, &next)?;
                Ok(next)
            });
        match save {
            Ok(save) => {
                self.pending = Some(save);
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
        if self.pending.as_ref().is_none_or(|save| !save.is_finished()) {
            return;
        }
        let Some(save) = self.pending.take() else {
            return;
        };
        // SAFETY: The save timer and the active dialog are owned by this thread.
        unsafe {
            let _ = KillTimer(Some(self.hwnd), SAVE_TIMER);
            if let Some(dialog) = &self.dialog {
                let _ = EnableWindow(dialog.hwnd(), true);
            }
        }
        let result = save
            .join()
            .unwrap_or_else(|_| Err("Settings save failed".into()));
        match result {
            Ok(config) => self.apply_settings(config),
            Err(error) => self.settings_error(&error),
        }
    }

    fn apply_settings(&mut self, config: Config) {
        if self.config.ui.locale != config.ui.locale {
            if self.renderer.is_some()
                && let Ok(renderer) = Renderer::new(&self.tokens, &config.ui.locale)
            {
                self.renderer = Some(renderer);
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
        self.theme = config.ui.theme;
        self.locale = config.ui.locale;
        self.config = config;
        self.palette = select_palette(&self.tokens, &self.theme, self.system_ui.as_ref());
        self.close_settings();
        self.configure_widget();
        if self.showing {
            let _ = self.position();
        }
        self.update_title();
        let _ = self.update_tray(false);
        self.invalidate();
    }

    fn close_settings(&mut self) {
        if let Some(dialog) = self.dialog.take()
            && let Some(point) = dialog.position()
        {
            self.settings_placement.remember(point);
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

    fn history_label(&self) -> Option<&'static str> {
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
            Some(history::Status::Ready)
                if self.current_analytics().is_some_and(|snapshot| {
                    snapshot
                        .windows
                        .iter()
                        .any(|window| window.forecast == Forecast::Collecting)
                }) =>
            {
                Some(local(&self.locale, "Сбор статистики", "Collecting history"))
            }
            None if self.config.history.enabled => Some(local(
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
        let history = self.history_label();
        let analytics = self.expanded.then(|| self.current_analytics()).flatten();
        // SAFETY: Pair every BeginPaint with EndPaint; rendering uses this thread's window.
        unsafe {
            let mut paint = PAINTSTRUCT::default();
            BeginPaint(self.hwnd, &mut paint);
            let mut client = RECT::default();
            if self.showing
                && GetClientRect(self.hwnd, &mut client).is_ok()
                && client.right > 0
                && client.bottom > 0
                && let Some(renderer) = &mut self.renderer
            {
                let frame = Frame {
                    palette: self.palette,
                    thresholds: self.thresholds,
                    locale: &self.locale,
                    view: usage_view(
                        &self.update,
                        &self.config.provider,
                        SystemClock.now().monotonic,
                    ),
                    status: status_text(
                        &self.locale,
                        self.update.state.connection(),
                        self.freshness,
                        self.update.error,
                    ),
                    plan: self.update.plan,
                    history,
                    expanded: self.expanded,
                    analytics: analytics.as_deref(),
                    analytics_config: self.config.analytics,
                    now: SystemClock.now().utc,
                };
                let _ = renderer.paint(
                    self.hwnd,
                    self.dpi,
                    (client.right as u32, client.bottom as u32),
                    &self.tokens.popup,
                    frame,
                );
            }
            let _ = EndPaint(self.hwnd, &paint);
        }
    }

    fn paint_button(&self, item: &DRAWITEMSTRUCT) {
        let selected = item.itemState.0 & ODS_SELECTED.0 != 0;
        let rgb = if selected {
            self.palette.card
        } else {
            self.palette.control
        };
        let (mut label, size) = if item.hwndItem == self.settings {
            (['⚙' as u16], 20)
        } else {
            (['↻' as u16], 18)
        };
        // SAFETY: The HDC and RECT are supplied by WM_DRAWITEM, and the private brush is
        // deleted after FillRect. The icon font is restored before deletion.
        unsafe {
            let brush = CreateSolidBrush(colorref(rgb));
            if !brush.is_invalid() {
                FillRect(item.hDC, &item.rcItem, brush);
                let _ = DeleteObject(brush.into());
            }
            let previous_mode = SetBkMode(item.hDC, TRANSPARENT);
            let previous_color = SetTextColor(item.hDC, colorref(self.palette.text));
            let font = CreateFontW(
                -px(size, self.dpi),
                0,
                0,
                0,
                FW_NORMAL.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY,
                0,
                w!("Segoe UI Symbol"),
            );
            let previous_font = if font.is_invalid() {
                HGDIOBJ::default()
            } else {
                SelectObject(item.hDC, font.into())
            };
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
            if !font.is_invalid() {
                let _ = DeleteObject(font.into());
            }
            SetTextColor(item.hDC, previous_color);
            if previous_mode > 0 {
                SetBkMode(item.hDC, BACKGROUND_MODE(previous_mode as u32));
            }
            if item.itemState.0 & ODS_FOCUS.0 != 0 {
                let focus = CreateSolidBrush(colorref(self.palette.accent));
                if !focus.is_invalid() {
                    let mut edge = item.rcItem;
                    for _ in 0..px(2, self.dpi) {
                        FrameRect(item.hDC, &edge, focus);
                        let _ = InflateRect(&mut edge, -1, -1);
                    }
                    let _ = DeleteObject(focus.into());
                }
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
) -> std::result::Result<(), String> {
    let staged = next
        .stage(path, previous)
        .map_err(|error| error.to_string())?;
    if previous.general.autostart == next.general.autostart {
        return staged.commit(path).map_err(|error| error.to_string());
    }
    // SAFETY: This worker owns a single-threaded COM apartment for shell shortcut operations.
    unsafe { RoInitialize(RO_INIT_SINGLETHREADED).map_err(|error| error.to_string())? };
    let _apartment = Apartment;
    let previous_startup = autostart::set_enabled(path, next.general.autostart)?;
    if let Err(error) = staged.commit(path) {
        return match autostart::set_enabled(path, previous_startup) {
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
    if error == Some(ProviderError::ExecutableNotFound) {
        return local(locale, "Укажите путь к Codex CLI", "Set the Codex CLI path");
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
        Connection::Unsupported => {
            local(locale, "Нужен аккаунт ChatGPT", "ChatGPT account required")
        }
    }
}

fn select_palette(tokens: &Tokens, theme: &Theme, system: Option<&UISettings>) -> Palette {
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
    if high_contrast {
        let color = |index| {
            // SAFETY: These valid system color indices require no caller-owned pointers.
            let value = unsafe { GetSysColor(index) };
            Rgb(value as u8, (value >> 8) as u8, (value >> 16) as u8)
        };
        let background = color(COLOR_WINDOW);
        let foreground = color(COLOR_WINDOWTEXT);
        let accent = color(COLOR_HIGHLIGHT);
        return Palette {
            window: background,
            card: background,
            control: color(COLOR_BTNFACE),
            border: foreground,
            text: foreground,
            secondary: foreground,
            track: color(COLOR_GRAYTEXT),
            healthy: accent,
            warning: accent,
            critical: accent,
            unknown: foreground,
            accent,
        };
    }
    let dark = match theme {
        Theme::Light => false,
        Theme::Dark => true,
        Theme::System => system
            .and_then(|ui| ui.GetColorValue(UIColorType::Background).ok())
            .is_some_and(|color| {
                u16::from(color.R) + u16::from(color.G) + u16::from(color.B) < 384
            }),
    };
    if dark {
        tokens.themes.dark
    } else {
        tokens.themes.light
    }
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
