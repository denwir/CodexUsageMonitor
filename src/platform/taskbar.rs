use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::time::Instant;
use std::{
    cell::Cell,
    mem::size_of,
    panic::{AssertUnwindSafe, catch_unwind},
    thread,
};

use windows::{
    Win32::{
        Foundation::{CloseHandle, HWND, LPARAM, RECT, WPARAM},
        Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
        Graphics::Gdi::{
            GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
        },
        System::{
            Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
            Diagnostics::Debug::OutputDebugStringW,
            SystemInformation::GetSystemWindowsDirectoryW,
            Threading::{
                OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
                QueryFullProcessImageNameW,
            },
            WinRT::{RO_INIT_MULTITHREADED, RoInitialize},
        },
        UI::{Accessibility::*, HiDpi::GetDpiForWindow, Shell::*, WindowsAndMessaging::*},
    },
    core::{BOOL, BSTR, PCWSTR, PWSTR, w},
};

use super::{
    Apartment, CLASS, WIDGET_DIRTY, WIDGET_FOREGROUND, as_rect,
    monitors::{self, Display},
};
use crate::{
    taskbar_visibility::{
        Foreground, Gate, RetryResource, ShellState, accept_snapshot, after_focus_change, decide,
        trusted_shell_image, verified_layout,
    },
    ui::Rect,
};

pub(super) const TASKBAR_CLASS: windows::core::PCWSTR = w!("Shell_TrayWnd");

const SECONDARY_CLASS: windows::core::PCWSTR = w!("Shell_SecondaryTrayWnd");

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Taskbar {
    pub handle: usize,
    pid: u32,
}

impl Taskbar {
    pub fn hwnd(self) -> HWND {
        HWND(self.handle as *mut _)
    }

    pub fn current(self, bar: Rect) -> bool {
        // SAFETY: Validate the window identity and bounds again before using the shell HWND.
        unsafe {
            let hwnd = self.hwnd();
            let mut pid = 0;
            let mut actual = RECT::default();
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            pid == self.pid
                && IsWindowVisible(hwnd).as_bool()
                && GetWindowRect(hwnd, &mut actual).is_ok()
                && as_rect(actual) == bar
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Geometry {
    pub taskbar: Taskbar,
    pub screen: Rect,
    pub primary: bool,
    pub bar: Rect,
    pub group: Rect,
    pub tray: Rect,
    pub occupied: Vec<Rect>,
    pub dpi: u32,
    pub gate: Gate,
}

impl Geometry {
    pub fn current(&self) -> bool {
        let same_taskbar = self.taskbar.current(self.bar);
        // SAFETY: Only query DPI for an HWND whose identity was just verified.
        let live_dpi = if same_taskbar {
            unsafe { GetDpiForWindow(self.taskbar.hwnd()) }
        } else {
            0
        };
        verified_layout(same_taskbar, self.dpi, live_dpi)
    }

    pub fn live_gate(&self) -> Gate {
        self.live_gate_after(Gate::Blocked)
    }

    pub fn live_gate_after(&self, previous: Gate) -> Gate {
        if !self.current() {
            trace("gate-taskbar-identity-or-bounds");
            return Gate::Blocked;
        }
        if !live_bottom_band(self.taskbar, self.screen, self.bar, self.primary) {
            trace("gate-taskbar-band-unavailable");
            return Gate::Blocked;
        }
        foreground_gate(self.taskbar, self.screen, previous)
    }

    pub fn child_moved_outside(&self, child: HWND, footprint: Rect) -> bool {
        if child.is_invalid() || !self.taskbar.current(self.bar) {
            return false;
        }
        // SAFETY: Verify the live child's root before reading its new screen rectangle.
        let taskbar = self.taskbar.hwnd();
        if child == taskbar || unsafe { GetAncestor(child, GA_ROOT) } != taskbar {
            return false;
        }
        window_rect(child).is_some_and(|bounds| {
            bounds.width() > 0 && bounds.height() > 0 && !bounds.intersects(footprint)
        })
    }
}

#[derive(PartialEq, Eq)]
pub(super) struct MonitorScan {
    pub display: Display,
    pub geometry: Option<Geometry>,
}

#[derive(Clone, Copy)]
pub(super) struct ScanRequest {
    pub generation: u64,
    pub discover: bool,
    pub secondary: bool,
}

pub(super) struct Scan {
    pub generation: u64,
    pub started: Instant,
    pub displays: Vec<MonitorScan>,
}

pub(super) struct Scanner {
    requests: SyncSender<ScanRequest>,
    results: Receiver<Scan>,
}

impl Scanner {
    pub fn start() -> Option<Self> {
        let (requests, receive) = mpsc::sync_channel::<ScanRequest>(1);
        let (publish, results) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("taskbar-uia".into())
            .spawn(move || {
                // Keep the worker's apartment alive while query objects are reused
                // or rebuilt. Reverse local drop order releases them before RoUninitialize.
                let mut apartment = RetryResource::new();
                let mut automation = RetryResource::new();
                let mut topology = Vec::new();
                while let Ok(request) = receive.recv() {
                    let started = Instant::now();
                    if request.discover || topology.is_empty() {
                        topology = monitors::discover();
                    }
                    let uia = apartment
                        .get_or_try_init(apartment_init)
                        .and_then(|_| automation.get_or_try_init(automation_init));
                    let displays = scan_displays(&topology, request.secondary, uia);
                    if uia.is_some_and(|uia| uia.retry.get()) {
                        automation.invalidate();
                    }
                    if publish
                        .send(Scan {
                            generation: request.generation,
                            started,
                            displays,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .ok()?;
        Some(Self { requests, results })
    }

    pub fn request(&self, request: ScanRequest) -> bool {
        self.requests.try_send(request).is_ok()
    }

    pub fn result(&self) -> Result<Scan, TryRecvError> {
        self.results.try_recv()
    }
}

fn scan_displays(
    topology: &[Display],
    secondary: bool,
    automation: Option<&ScanAutomation>,
) -> Vec<MonitorScan> {
    let primary = primary_taskbar();
    if primary.is_none() {
        trace("scan-no-taskbar");
    }
    let candidates = if secondary {
        secondary_taskbars()
    } else {
        Vec::new()
    };
    topology
        .iter()
        .map(|display| {
            let geometry = primary
                .zip(automation)
                .and_then(|((hwnd, pid), automation)| {
                    if display.primary {
                        let taskbar = Taskbar {
                            handle: hwnd.0 as usize,
                            pid,
                        };
                        return scan(automation, display, taskbar);
                    }
                    let mut found = candidates.iter().filter_map(|&candidate| {
                        let bar = window_rect(candidate)?;
                        if display.screen.contains(bar) {
                            let mut candidate_pid = 0;
                            // SAFETY: This reads the owner PID of an enumerated top-level candidate.
                            unsafe {
                                GetWindowThreadProcessId(candidate, Some(&mut candidate_pid));
                            }
                            (candidate_pid == pid).then_some(Taskbar {
                                handle: candidate.0 as usize,
                                pid,
                            })
                        } else {
                            None
                        }
                    });
                    let unique = found.next().filter(|_| found.next().is_none())?;
                    scan(automation, display, unique)
                });
            MonitorScan {
                display: display.clone(),
                geometry,
            }
        })
        .collect()
}

fn primary_taskbar() -> Option<(HWND, u32)> {
    // SAFETY: The PID output and standard shell class name are valid for these read-only calls.
    unsafe {
        let hwnd = FindWindowW(TASKBAR_CLASS, None).ok()?;
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        (pid != 0).then_some((hwnd, pid))
    }
}

fn window_rect(hwnd: HWND) -> Option<Rect> {
    let mut bounds = RECT::default();
    // SAFETY: USER32 writes only to the initialized bounds.
    unsafe { GetWindowRect(hwnd, &mut bounds).ok()? };
    Some(as_rect(bounds))
}

fn secondary_taskbars() -> Vec<HWND> {
    let mut windows = Vec::new();
    // SAFETY: EnumWindows calls synchronously with a live vector on this thread.
    unsafe {
        let _ = EnumWindows(
            Some(collect_secondary),
            LPARAM((&mut windows as *mut Vec<HWND>) as isize),
        );
    }
    windows
}

unsafe extern "system" fn collect_secondary(hwnd: HWND, context: LPARAM) -> BOOL {
    BOOL::from(
        catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: HWND and the vector context belong to this enumeration.
            unsafe {
                if class_is(hwnd, SECONDARY_CLASS) {
                    (&mut *(context.0 as *mut Vec<HWND>)).push(hwnd);
                }
            }
        }))
        .is_ok(),
    )
}

fn class_is(hwnd: HWND, class: windows::core::PCWSTR) -> bool {
    let mut name = [0; 64];
    // SAFETY: Both are valid UTF-16 buffers; class points to a static class literal.
    unsafe {
        let count = GetClassNameW(hwnd, &mut name) as usize;
        count != 0 && name[..count] == *class.as_wide()
    }
}

// These describe which data to request, never yesterday's UIA elements or property
// values. Keep them on their creating MTA; each measurement still fetches a live tree.
struct ScanAutomation {
    automation: IUIAutomation,
    cache: IUIAutomationCacheRequest,
    condition: IUIAutomationCondition,
    retry: Cell<bool>,
}

fn apartment_init() -> Option<Apartment> {
    // SAFETY: Initialization and uninitialization belong to this windowless worker.
    unsafe { RoInitialize(RO_INIT_MULTITHREADED).ok() }
        .map(|()| Apartment)
        .or_else(|| {
            trace("scan-apartment-init-failed");
            None
        })
}

fn automation_init() -> Option<ScanAutomation> {
    // SAFETY: The caller owns a live MTA on this thread. None is retried
    // on the next bounded scan request, not stored as permanent failure.
    let initialized = unsafe {
        (|| {
            let automation: IUIAutomation =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;
            let cache = automation.CreateCacheRequest().ok()?;
            cache
                .SetAutomationElementMode(AutomationElementMode_None)
                .ok()?;
            for property in [
                UIA_ClassNamePropertyId,
                UIA_ControlTypePropertyId,
                UIA_BoundingRectanglePropertyId,
                UIA_IsOffscreenPropertyId,
                UIA_ProcessIdPropertyId,
            ] {
                cache.AddProperty(property).ok()?;
            }
            let condition = automation.CreateTrueCondition().ok()?;
            Some(ScanAutomation {
                automation,
                cache,
                condition,
                retry: Cell::new(false),
            })
        })()
    };
    if initialized.is_none() {
        trace("scan-uia-init-failed");
    }
    initialized
}

impl ScanAutomation {
    fn read<T>(&self, result: windows::core::Result<T>) -> Option<T> {
        result.ok().or_else(|| {
            self.retry.set(true);
            trace("scan-uia-read-failed");
            None
        })
    }

    fn missing<T>(&self, code: &'static str) -> Option<T> {
        self.retry.set(true);
        trace(code);
        None
    }
}

fn scan(automation: &ScanAutomation, display: &Display, taskbar: Taskbar) -> Option<Geometry> {
    // SAFETY: No pointers cross threads. Native geometry is copied before sending a snapshot.
    unsafe {
        let hwnd = taskbar.hwnd();
        let bar = window_rect(hwnd).or_else(|| {
            trace("scan-no-taskbar-bounds");
            None
        })?;
        let dpi = GetDpiForWindow(hwnd);
        if dpi == 0 {
            trace("scan-no-dpi");
            return None;
        }
        let initial_gate = eligible(display, taskbar, bar).or_else(|| {
            trace("scan-ineligible");
            None
        })?;
        let root = automation.read(automation.automation.ElementFromHandle(hwnd))?;
        trace("scan-uia-tree");
        let nodes = automation.read(root.FindAllBuildCache(
            TreeScope_Descendants,
            &automation.condition,
            &automation.cache,
        ))?;
        let count = automation.read(nodes.Length())?;
        if !(1..=256).contains(&count) {
            return automation.missing("scan-node-count-invalid");
        }
        let mut group: Option<Rect> = None;
        let mut tray: Option<Rect> = None;
        let mut occupied = Vec::with_capacity(count as usize);
        for index in 0..count {
            let node = automation.read(nodes.GetElement(index))?;
            if automation.read(node.CachedIsOffscreen())?.as_bool() {
                continue;
            }
            // The shell's UIA subtree may include our own widget.
            if automation.read(node.CachedProcessId())? as u32 == std::process::id() {
                continue;
            }
            let bounds = as_rect(automation.read(node.CachedBoundingRectangle())?);
            let role = automation.read(node.CachedControlType())?;
            if bounds.width() <= 0 || bounds.height() <= 0 || !bar.intersects(bounds) {
                if !display.primary
                    && [
                        UIA_ButtonControlTypeId,
                        UIA_ListItemControlTypeId,
                        UIA_MenuItemControlTypeId,
                    ]
                    .contains(&role)
                {
                    return None;
                }
                continue;
            }
            let class = if role == UIA_PaneControlTypeId || role == UIA_ButtonControlTypeId {
                let class = automation.read(node.CachedClassName())?;
                if is_taskbar_container(bar, bounds, &class, role) {
                    continue;
                }
                Some(class)
            } else {
                None
            };
            if role == UIA_ButtonControlTypeId
                && class
                    .as_ref()
                    .is_some_and(|s| *s == "Taskbar.TaskListButtonAutomationPeer")
            {
                if !bar.contains(bounds) {
                    return None;
                }
                group = Some(group.map_or(bounds, |previous| Rect {
                    left: previous.left.min(bounds.left),
                    top: previous.top.min(bounds.top),
                    right: previous.right.max(bounds.right),
                    bottom: previous.bottom.max(bounds.bottom),
                }));
            } else if role == UIA_PaneControlTypeId
                && class.as_ref().is_some_and(|s| *s == "TrayNotifyWnd")
                && (tray.replace(bounds).is_some() || !bar.contains(bounds))
            {
                return None;
            }
            if !display.primary && !bar.contains(bounds) {
                return None;
            }
            occupied.push(bounds);
        }
        let group = group.or_else(|| automation.missing("scan-group-missing"))?;
        let tray = tray
            .or_else(|| {
                if display.primary {
                    return None;
                }
                // SAFETY: Read a visible shell child on this verified candidate taskbar.
                let clock = FindWindowExW(Some(hwnd), None, w!("ClockButton"), None).ok()?;
                if !IsWindowVisible(clock).as_bool()
                    || FindWindowExW(Some(hwnd), Some(clock), w!("ClockButton"), None).is_ok()
                {
                    return None;
                }
                let clock = window_rect(clock)?;
                (bar.contains(clock) && clock.left >= group.right).then_some(clock)
            })
            .or_else(|| automation.missing("scan-tray-missing"))?;
        if GetDpiForWindow(hwnd) != dpi || (!display.primary && group.right > tray.left) {
            return None;
        }
        let gate = eligible(display, taskbar, bar)?;
        if !accept_snapshot(initial_gate, gate) {
            trace("scan-gate-changed");
            return None;
        }
        Some(Geometry {
            taskbar,
            screen: display.screen,
            primary: display.primary,
            bar,
            group,
            tray,
            occupied,
            dpi,
            gate,
        })
    }
}

fn eligible(display: &Display, taskbar: Taskbar, bar: Rect) -> Option<Gate> {
    if !bottom_bar(display.screen, display.work, bar)
        || !taskbar.current(bar)
        || !live_bottom_band(taskbar, display.screen, bar, display.primary)
    {
        return None;
    }
    let gate = foreground_gate(taskbar, display.screen, Gate::Blocked);
    gate.fresh().then_some(gate)
}

fn bottom_bar(screen: Rect, work: Rect, bar: Rect) -> bool {
    screen.contains(bar)
        && bar.left == screen.left
        && bar.right == screen.right
        && bar.bottom == screen.bottom
        && bar.top == work.bottom
}

fn is_taskbar_container(bar: Rect, bounds: Rect, class: &BSTR, role: UIA_CONTROLTYPE_ID) -> bool {
    // Explorer's tooltip host reports the full taskbar bounds. Its descendants are checked separately.
    bounds == bar
        && role == UIA_PaneControlTypeId
        && (*class == "Taskbar.TaskbarFrameAutomationPeer"
            || *class == "Windows.UI.Input.InputSite.WindowClass"
            || *class == "Windows.UI.Composition.DesktopWindowContentBridge"
            || *class == "Xaml_WindowedPopupClass")
}

// These are notification states, not physical occupancy evidence. Only known
// shell hosts can receive the narrow exception; the overlay is then placed in
// the taskbar's own Z-order band, never over an occluding shell window.
fn foreground_gate(taskbar: Taskbar, screen: Rect, previous: Gate) -> Gate {
    // SAFETY: These are read-only shell/window queries with live output buffers.
    unsafe {
        let state = match SHQueryUserNotificationState() {
            Ok(QUNS_ACCEPTS_NOTIFICATIONS) => ShellState::Accepts,
            Ok(QUNS_QUIET_TIME) => ShellState::Quiet,
            Ok(QUNS_BUSY) => ShellState::Busy,
            Ok(QUNS_RUNNING_D3D_FULL_SCREEN) => ShellState::Exclusive,
            Ok(QUNS_APP) => ShellState::App,
            Ok(_) => ShellState::Blocked,
            Err(_) => ShellState::Unknown,
        };
        if matches!(state, ShellState::Blocked | ShellState::Unknown) {
            trace("gate-notification-state-blocked-or-unknown");
            return Gate::Blocked;
        }
        let hwnd = GetForegroundWindow();
        if hwnd.is_invalid() {
            trace("foreground-hwnd-unavailable");
            return after_focus_change(state, Foreground::Transition, previous);
        }
        let Some(bounds) =
            window_rect(hwnd).filter(|bounds| bounds.width() > 0 && bounds.height() > 0)
        else {
            trace("foreground-bounds-unavailable");
            return after_focus_change(state, Foreground::Transition, previous);
        };
        let ordinary = Foreground::Regular {
            covers_monitor: bounds.contains(screen),
        };
        let normal = after_focus_change(state, ordinary, previous);
        // Fast path for ordinary windows. A XAML foreground may be Start or
        // Search even when notifications are accepted; its class only selects
        // whether to verify its protected executable, never grants an override.
        let mut class = [0u16; 64];
        let class_len = GetClassNameW(hwnd, &mut class).min(class.len() as i32) as usize;
        let task_switcher = class[..class_len] == *w!("XamlExplorerHostIslandWindow").as_wide();
        let possible_host = task_switcher
            || class_len != 0
                && [
                    w!("Windows.UI.Core.CoreWindow"),
                    w!("Windows.UI.Composition.DesktopWindowContentBridge"),
                    w!("Xaml_WindowedPopupClass"),
                ]
                .into_iter()
                .any(|expected| class[..class_len] == *expected.as_wide());
        if normal == Gate::Normal && !possible_host {
            return normal;
        }
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            if normal == Gate::Blocked {
                trace("gate-foreground-hidden-or-iconic");
            }
            return normal;
        }
        let mut cloaked = 0u32;
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&mut cloaked as *mut u32).cast(),
            size_of::<u32>() as u32,
        )
        .is_err()
            || cloaked != 0
        {
            if normal == Gate::Blocked {
                trace("gate-foreground-cloaked-or-unavailable");
            }
            return normal;
        }
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        // The desktop can span multiple monitors. Its full bounds are not a fullscreen app.
        if pid != 0 && pid == taskbar.pid && bounds.contains(screen) {
            let shell = GetShellWindow();
            let mut shell_pid = 0;
            GetWindowThreadProcessId(shell, Some(&mut shell_pid));
            if shell_pid == pid
                && (hwnd == shell
                    || (class_is(hwnd, w!("WorkerW"))
                        && FindWindowExW(Some(hwnd), None, w!("SHELLDLL_DefView"), None).is_ok()))
                && GetForegroundWindow() == hwnd
            {
                trace("foreground-verified-desktop");
                return decide(state, Foreground::Desktop);
            }
        }
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if monitor.is_invalid()
            || monitor != MonitorFromWindow(taskbar.hwnd(), MONITOR_DEFAULTTONEAREST)
        {
            if normal == Gate::Blocked {
                trace("gate-foreground-monitor-mismatch");
            }
            return normal;
        }
        let local_explorer =
            pid != 0 && pid == taskbar.pid && GetAncestor(hwnd, GA_ROOTOWNER) == taskbar.hwnd();
        if task_switcher && pid != 0 && pid == taskbar.pid && GetForegroundWindow() == hwnd {
            trace("foreground-verified-task-switcher");
            return decide(state, Foreground::TaskSwitcher);
        }
        if (local_explorer && normal != Gate::Normal)
            || (!local_explorer && trusted_shell_window(hwnd))
        {
            trace("foreground-verified-shell");
            return decide(state, Foreground::VerifiedShell);
        }
        if normal == Gate::Blocked {
            trace(if bounds.contains(screen) {
                "foreground-covering-monitor"
            } else {
                "gate-notification-state-not-accepted"
            });
        }
        normal
    }
}

fn trusted_shell_window(hwnd: HWND) -> bool {
    // SAFETY: Query only the foreground process with minimum query rights and
    // close the handle on every return. No file is opened and no path is logged.
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return false;
        }
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut image = [0u16; 1024];
        let mut size = image.len() as u32;
        let queried = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(image.as_mut_ptr()),
            &mut size,
        )
        .is_ok();
        let _ = CloseHandle(process);
        if !queried || size as usize >= image.len() {
            return false;
        }
        let mut root = [0u16; 260];
        let root_size = GetSystemWindowsDirectoryW(Some(&mut root)) as usize;
        if root_size == 0 || root_size >= root.len() {
            return false;
        }
        let (Ok(root), Ok(image)) = (
            String::from_utf16(&root[..root_size]),
            String::from_utf16(&image[..size as usize]),
        ) else {
            return false;
        };
        // Verify the foreground has not changed while the process was queried.
        let mut current_pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut current_pid));
        hwnd == GetForegroundWindow() && current_pid == pid && trusted_shell_image(&root, &image)
    }
}

fn live_bottom_band(taskbar: Taskbar, screen: Rect, bar: Rect, primary: bool) -> bool {
    // SAFETY: Verify physical monitor/work area and autohide state; do not
    // accept an old slot after a taskbar relocation or display change.
    unsafe {
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let hwnd = taskbar.hwnd();
        if !GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut info).as_bool()
            || as_rect(info.rcMonitor) != screen
            || !bottom_bar(screen, as_rect(info.rcWork), bar)
        {
            return false;
        }
        let mut appbar = APPBARDATA {
            cbSize: size_of::<APPBARDATA>() as u32,
            ..Default::default()
        };
        if SHAppBarMessage(ABM_GETSTATE, &mut appbar) & ABS_AUTOHIDE as usize != 0 {
            return false;
        }
        if primary {
            // A missing AppBar response is not a changed position: the live
            // visible taskbar HWND and exact monitor/work-area reservation
            // were just checked. A conflicting response still fails closed.
            let reported = SHAppBarMessage(ABM_GETTASKBARPOS, &mut appbar);
            reported == 0 || as_rect(appbar.rc) == bar
        } else {
            appbar.uEdge = ABE_BOTTOM;
            appbar.rc = info.rcMonitor;
            SHAppBarMessage(ABM_GETAUTOHIDEBAREX, &mut appbar) == 0
        }
    }
}

pub(super) fn taskbar_focus_if_in_place(geometry: &Geometry) -> Option<bool> {
    // Preserve the existing visual-only Explorer context menu accommodation,
    // but never use it for a different shell host or a changed monitor/DPI.
    if geometry.live_gate() != Gate::Normal {
        return None;
    }
    // SAFETY: This is a read-only window query; the live gate just checked the taskbar.
    Some(unsafe { GetAncestor(GetForegroundWindow(), GA_ROOTOWNER) == geometry.taskbar.hwnd() })
}

/// Optional finite diagnostic codes. No process names, paths, HWNDs, account
/// information, titles, coordinates or files. Disabled unless explicitly enabled.
pub(super) fn trace(code: &'static str) {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ENABLED.get_or_init(|| {
        std::env::var_os("CODEX_USAGE_MONITOR_TRACE_TASKBAR").is_some_and(|v| v == "1")
    }) {
        return;
    }
    #[cfg(debug_assertions)]
    eprintln!("{code}");
    let text = super::wide(&format!("CodexUsageMonitor taskbar: {code}"));
    // SAFETY: text is a terminated buffer, valid for the synchronous call.
    unsafe { OutputDebugStringW(PCWSTR(text.as_ptr())) };
}

pub(super) struct Hook(HWINEVENTHOOK);

impl Hook {
    pub fn install() -> Option<[Self; 2]> {
        // SAFETY: Out-of-context hooks run on this UI thread; no code is loaded into Explorer.
        unsafe {
            let create = |min, max| {
                let hook = SetWinEventHook(
                    min,
                    max,
                    None,
                    Some(event),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                );
                (!hook.is_invalid()).then(|| Self(hook))
            };
            Some([
                create(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND)?,
                create(EVENT_OBJECT_CREATE, EVENT_OBJECT_LOCATIONCHANGE)?,
            ])
        }
    }
}

impl Drop for Hook {
    fn drop(&mut self) {
        // SAFETY: The hook is removed from its owning UI thread.
        unsafe {
            let _ = UnhookWinEvent(self.0);
        }
    }
}

unsafe extern "system" fn event(
    _: HWINEVENTHOOK,
    event_type: u32,
    hwnd: HWND,
    object: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    // SAFETY: This callback runs out of context, sends only a scalar window message, and never unwinds.
    unsafe {
        let (message, root) = if event_type == EVENT_SYSTEM_FOREGROUND {
            (WIDGET_FOREGROUND, HWND::default())
        } else {
            if hwnd.is_invalid()
                || !matches!(
                    event_type,
                    EVENT_OBJECT_CREATE
                        | EVENT_OBJECT_DESTROY
                        | EVENT_OBJECT_SHOW
                        | EVENT_OBJECT_HIDE
                        | EVENT_OBJECT_REORDER
                        | EVENT_OBJECT_LOCATIONCHANGE
                )
                || (object != OBJID_WINDOW.0 && object != OBJID_CLIENT.0)
            {
                return;
            }
            let root = GetAncestor(hwnd, GA_ROOT);
            if class_is(root, TASKBAR_CLASS) || class_is(root, SECONDARY_CLASS) {
                (WIDGET_DIRTY, root)
            } else if event_type == EVENT_OBJECT_LOCATIONCHANGE
                && object == OBJID_WINDOW.0
                && hwnd == GetForegroundWindow()
            {
                (WIDGET_FOREGROUND, HWND::default())
            } else {
                return;
            }
        };
        let moved_child = if message == WIDGET_DIRTY && event_type == EVENT_OBJECT_REORDER {
            LPARAM(-1)
        } else if message == WIDGET_DIRTY
            && matches!(
                event_type,
                EVENT_OBJECT_CREATE
                    | EVENT_OBJECT_SHOW
                    | EVENT_OBJECT_HIDE
                    | EVENT_OBJECT_LOCATIONCHANGE
            )
            && object == OBJID_WINDOW.0
            && hwnd != root
        {
            LPARAM(hwnd.0 as isize)
        } else {
            LPARAM(0)
        };
        if let Ok(owner) = FindWindowW(CLASS, None) {
            let _ = PostMessageW(Some(owner), message, WPARAM(root.0 as usize), moved_child);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::WidgetPosition,
        ui::{Tokens, place_widget, px},
    };
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
    };

    #[test]
    fn secondary_bottom_band_requires_matching_physical_work_area() {
        let screen = Rect {
            left: -1920,
            top: -160,
            right: 0,
            bottom: 920,
        };
        let work = Rect {
            bottom: 860,
            ..screen
        };
        let bar = Rect { top: 860, ..screen };
        assert!(bottom_bar(screen, work, bar));
        assert!(!bottom_bar(screen, screen, bar));
        assert!(!bottom_bar(screen, work, Rect { left: -1919, ..bar }));
        assert!(!bottom_bar(screen, work, Rect { bottom: 921, ..bar }));
    }

    #[test]
    fn adjacent_taskbars_keep_independent_widget_and_popup_coordinates_at_mixed_dpi() {
        let tokens = Tokens::load().unwrap();
        let widget = tokens.widget.dual_bar_size();
        for dpi in [96, 120, 144, 168, 192] {
            let screens = [
                (
                    Rect {
                        left: -1600,
                        top: -240,
                        right: 0,
                        bottom: 1440,
                    },
                    dpi,
                ),
                (
                    Rect {
                        left: 0,
                        top: 0,
                        right: 1920,
                        bottom: 1080,
                    },
                    96,
                ),
            ];
            let places = screens.map(|(screen, dpi)| {
                let bar = Rect {
                    top: screen.bottom - px(48, dpi),
                    ..screen
                };
                let group = Rect {
                    left: bar.left + px(100, dpi),
                    right: bar.left + px(320, dpi),
                    ..bar
                };
                let tray = Rect {
                    left: bar.right - px(100, dpi),
                    ..bar
                };
                let work = Rect {
                    bottom: bar.top,
                    ..screen
                };
                assert!(bottom_bar(screen, work, bar));
                let widget =
                    place_widget(widget, dpi, bar, group, tray, &[group, tray], None).unwrap();
                let (width, height) = tokens.dashboard.size(crate::config::DashboardMode::Compact);
                let popup = crate::ui::place_popup(
                    widget,
                    work,
                    px(width, dpi),
                    px(height, dpi),
                    px(8, dpi),
                );
                assert!(bar.contains(widget));
                assert!(work.contains(popup));
                (widget, popup)
            });
            assert!(!places[0].0.intersects(places[1].0));
            assert!(!places[0].1.intersects(places[1].1));
            assert_eq!(places[0].0.width(), px(widget.0, dpi));
        }
    }

    #[test]
    fn skips_only_the_full_bar_tooltip_container() {
        let bar = Rect {
            left: 0,
            top: 1392,
            right: 3440,
            bottom: 1440,
        };
        let popup = BSTR::from("Xaml_WindowedPopupClass");
        assert!(is_taskbar_container(
            bar,
            bar,
            &popup,
            UIA_PaneControlTypeId
        ));
        assert!(!is_taskbar_container(
            bar,
            Rect { right: 2000, ..bar },
            &popup,
            UIA_PaneControlTypeId,
        ));
        assert!(!is_taskbar_container(
            bar,
            bar,
            &popup,
            UIA_ToolTipControlTypeId
        ));
        assert!(!is_taskbar_container(
            bar,
            bar,
            &BSTR::from("UnknownPane"),
            UIA_PaneControlTypeId,
        ));
    }

    #[test]
    #[ignore = "requires a visible Windows 11 taskbar and non-fullscreen foreground"]
    fn installed_shell_snapshot() {
        // SAFETY: Only this test process's DPI context is changed, before the UIA queries.
        unsafe {
            SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).unwrap();
        }
        let _apartment = apartment_init().expect("UIA apartment");
        let automation = automation_init().expect("UIA query context");
        let geometry = scan_displays(&monitors::discover(), false, Some(&automation))
            .into_iter()
            .find(|monitor| monitor.display.primary)
            .and_then(|monitor| monitor.geometry)
            .expect("complete primary taskbar snapshot");
        let tokens = Tokens::load().unwrap();
        let distance = geometry
            .occupied
            .iter()
            .filter(|rect| rect.left >= geometry.group.right)
            .map(|rect| rect.left - geometry.group.right)
            .min()
            .unwrap_or(geometry.tray.left - geometry.group.right);
        let placed = place_widget(
            tokens.widget.dual_bar_size(),
            geometry.dpi,
            geometry.bar,
            geometry.group,
            geometry.tray,
            &geometry.occupied,
            None,
        );
        println!(
            "Taskbar DPI {}, first right-hand obstacle {} px away, needed {} px, widget placement: {}",
            geometry.dpi,
            distance,
            px(8, geometry.dpi) + px(tokens.widget.dual_bar_size().0, geometry.dpi),
            if placed.is_some() {
                "available"
            } else {
                "hidden"
            }
        );
        for position in [
            WidgetPosition::Left,
            WidgetPosition::Right,
            WidgetPosition::Before,
            WidgetPosition::Beside,
        ] {
            let candidate = place_widget(
                tokens.widget.dual_bar_size(),
                geometry.dpi,
                geometry.bar,
                geometry.group,
                geometry.tray,
                &geometry.occupied,
                Some(position),
            );
            println!("{position:?}: {candidate:?}");
            if let Some(candidate) = candidate {
                assert!(geometry.bar.contains(candidate));
                assert!(
                    !geometry
                        .occupied
                        .iter()
                        .any(|item| item.intersects(candidate))
                );
            }
        }
        assert!(geometry.bar.contains(geometry.group));
        assert!(geometry.bar.contains(geometry.tray));
    }
}
