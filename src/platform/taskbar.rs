use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::thread;
use std::time::Instant;

use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, RECT, WPARAM},
        Graphics::Gdi::{
            GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
        },
        System::{
            Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
            WinRT::{RO_INIT_MULTITHREADED, RoInitialize},
        },
        UI::{Accessibility::*, HiDpi::GetDpiForWindow, Shell::*, WindowsAndMessaging::*},
    },
    core::{BSTR, w},
};

use super::{Apartment, CLASS, WIDGET_DIRTY, WIDGET_FOREGROUND, as_rect};
use crate::ui::Rect;

pub(super) const TASKBAR_CLASS: windows::core::PCWSTR = w!("Shell_TrayWnd");

pub(super) struct Geometry {
    pub bar: Rect,
    pub group: Rect,
    pub tray: Rect,
    pub occupied: Vec<Rect>,
    pub dpi: u32,
}

pub(super) struct Scanner {
    requests: SyncSender<()>,
    results: Receiver<(Instant, Option<Geometry>)>,
}

impl Scanner {
    pub fn start() -> Option<Self> {
        let (requests, receive) = mpsc::sync_channel(1);
        let (publish, results) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("taskbar-uia".into())
            .spawn(move || {
                if let Some((_apartment, automation)) = automation() {
                    while receive.recv().is_ok() {
                        let started = Instant::now();
                        if publish.send((started, scan(&automation))).is_err() {
                            break;
                        }
                    }
                }
            })
            .ok()?;
        Some(Self { requests, results })
    }

    pub fn request(&self) -> bool {
        self.requests.try_send(()).is_ok()
    }

    pub fn result(&self) -> Result<(Instant, Option<Geometry>), TryRecvError> {
        self.results.try_recv()
    }
}

fn automation() -> Option<(Apartment, IUIAutomation)> {
    // SAFETY: This is a windowless worker and COM objects never leave its apartment.
    unsafe {
        RoInitialize(RO_INIT_MULTITHREADED).ok()?;
        let apartment = Apartment;
        let automation: IUIAutomation =
            CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;
        Some((apartment, automation))
    }
}

fn scan(automation: &IUIAutomation) -> Option<Geometry> {
    // SAFETY: No pointers cross threads. Native geometry is copied before sending a snapshot.
    unsafe {
        let hwnd = FindWindowW(TASKBAR_CLASS, None).ok()?;
        if !shell_allows_overlay() || !IsWindowVisible(hwnd).as_bool() {
            return None;
        }
        let mut appbar = APPBARDATA {
            cbSize: std::mem::size_of::<APPBARDATA>() as u32,
            ..Default::default()
        };
        if SHAppBarMessage(ABM_GETTASKBARPOS, &mut appbar) == 0
            || SHAppBarMessage(ABM_GETSTATE, &mut appbar) & ABS_AUTOHIDE as usize != 0
        {
            return None;
        }
        let bar = as_rect(appbar.rc);
        let mut actual = RECT::default();
        GetWindowRect(hwnd, &mut actual).ok()?;
        if as_rect(actual) != bar {
            return None;
        }
        let mut monitor = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        GetMonitorInfoW(
            MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST),
            &mut monitor,
        )
        .ok()
        .ok()?;
        if monitor.rcWork.bottom != bar.top
            || monitor.rcMonitor.bottom != bar.bottom
            || monitor.rcMonitor.left != bar.left
            || monitor.rcMonitor.right != bar.right
        {
            return None;
        }
        let root = automation.ElementFromHandle(hwnd).ok()?;
        let cache = automation.CreateCacheRequest().ok()?;
        cache
            .SetAutomationElementMode(AutomationElementMode_None)
            .ok()?;
        for property in [
            UIA_ClassNamePropertyId,
            UIA_ControlTypePropertyId,
            UIA_BoundingRectanglePropertyId,
            UIA_IsOffscreenPropertyId,
        ] {
            cache.AddProperty(property).ok()?;
        }
        let nodes = root
            .FindAllBuildCache(
                TreeScope_Descendants,
                &automation.CreateTrueCondition().ok()?,
                &cache,
            )
            .ok()?;
        let count = nodes.Length().ok()?;
        if !(1..=256).contains(&count) {
            return None;
        }
        let mut group: Option<Rect> = None;
        let mut tray: Option<Rect> = None;
        let mut occupied = Vec::with_capacity(count as usize);
        for index in 0..count {
            let node = nodes.GetElement(index).ok()?;
            if node.CachedIsOffscreen().ok()?.as_bool() {
                continue;
            }
            let bounds = as_rect(node.CachedBoundingRectangle().ok()?);
            if bounds.width() <= 0 || bounds.height() <= 0 || !bar.intersects(bounds) {
                continue;
            }
            let class = node.CachedClassName().ok()?;
            let role = node.CachedControlType().ok()?;
            if is_taskbar_container(bar, bounds, &class, role) {
                continue;
            }
            if class == "Taskbar.TaskListButtonAutomationPeer" && role == UIA_ButtonControlTypeId {
                if !bar.contains(bounds) {
                    return None;
                }
                group = Some(group.map_or(bounds, |previous| Rect {
                    left: previous.left.min(bounds.left),
                    top: previous.top.min(bounds.top),
                    right: previous.right.max(bounds.right),
                    bottom: previous.bottom.max(bounds.bottom),
                }));
            } else if class == "TrayNotifyWnd"
                && role == UIA_PaneControlTypeId
                && (tray.replace(bounds).is_some() || !bar.contains(bounds))
            {
                return None;
            }
            occupied.push(bounds);
        }
        GetWindowRect(hwnd, &mut actual).ok()?;
        if as_rect(actual) != bar || !shell_allows_overlay() {
            return None;
        }
        Some(Geometry {
            bar,
            group: group?,
            tray: tray?,
            occupied,
            dpi: GetDpiForWindow(hwnd),
        })
    }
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

fn shell_allows_overlay() -> bool {
    // SAFETY: This reads the shell's current notification state without changing it.
    let state = unsafe { SHQueryUserNotificationState() }.ok();
    matches!(state, Some(QUNS_ACCEPTS_NOTIFICATIONS | QUNS_QUIET_TIME))
        && foreground_is_fullscreen() == Some(false)
}

pub(super) fn taskbar_focus_if_in_place(bar: Rect) -> Option<bool> {
    // SAFETY: These queries inspect the live shell window and never change its state.
    unsafe {
        let taskbar = FindWindowW(TASKBAR_CLASS, None).ok()?;
        let mut actual = RECT::default();
        let mut appbar = APPBARDATA {
            cbSize: std::mem::size_of::<APPBARDATA>() as u32,
            ..Default::default()
        };
        (IsWindowVisible(taskbar).as_bool()
            && GetWindowRect(taskbar, &mut actual).is_ok()
            && as_rect(actual) == bar
            && SHAppBarMessage(ABM_GETSTATE, &mut appbar) & ABS_AUTOHIDE as usize == 0
            && shell_allows_overlay())
        .then(|| GetAncestor(GetForegroundWindow(), GA_ROOTOWNER) == taskbar)
    }
}

pub(super) fn foreground_is_fullscreen() -> Option<bool> {
    // SAFETY: All screen-query arguments are valid and none of the handles are retained.
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_invalid() {
            return None;
        }
        let mut window = RECT::default();
        GetWindowRect(hwnd, &mut window).ok()?;
        let mut monitor = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        GetMonitorInfoW(
            MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST),
            &mut monitor,
        )
        .ok()
        .ok()?;
        Some(as_rect(window).contains(as_rect(monitor.rcMonitor)))
    }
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
        let message = if event_type == EVENT_SYSTEM_FOREGROUND {
            WIDGET_FOREGROUND
        } else if !hwnd.is_invalid()
            && matches!(
                event_type,
                EVENT_OBJECT_CREATE
                    | EVENT_OBJECT_DESTROY
                    | EVENT_OBJECT_SHOW
                    | EVENT_OBJECT_HIDE
                    | EVENT_OBJECT_REORDER
                    | EVENT_OBJECT_LOCATIONCHANGE
            )
            && (object == OBJID_WINDOW.0 || object == OBJID_CLIENT.0)
            && FindWindowW(TASKBAR_CLASS, None)
                .is_ok_and(|bar| hwnd == bar || GetAncestor(hwnd, GA_ROOT) == bar)
        {
            WIDGET_DIRTY
        } else if event_type == EVENT_OBJECT_LOCATIONCHANGE
            && !hwnd.is_invalid()
            && object == OBJID_WINDOW.0
            && hwnd == GetForegroundWindow()
        {
            WIDGET_FOREGROUND
        } else {
            return;
        };
        if let Ok(owner) = FindWindowW(CLASS, None) {
            let _ = PostMessageW(Some(owner), message, WPARAM(0), LPARAM(0));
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
        let (_apartment, automation) = automation().expect("UIA apartment");
        let geometry = scan(&automation).expect("complete primary taskbar snapshot");
        let tokens = Tokens::load().unwrap();
        let distance = geometry
            .occupied
            .iter()
            .filter(|rect| rect.left >= geometry.group.right)
            .map(|rect| rect.left - geometry.group.right)
            .min()
            .unwrap_or(geometry.tray.left - geometry.group.right);
        let placed = place_widget(
            &tokens.widget,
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
            px(8, geometry.dpi) + px(tokens.widget.width, geometry.dpi),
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
                &tokens.widget,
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
