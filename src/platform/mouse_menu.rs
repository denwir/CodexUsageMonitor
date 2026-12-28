use std::{
    cell::{Cell, RefCell},
    time::Instant,
};

use windows::Win32::{
    Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    System::LibraryLoader::GetModuleHandleW,
    UI::{HiDpi::GetDpiForWindow, WindowsAndMessaging::*},
};

use crate::ui::Rect;

use super::{WIDGET_CONTEXT_MENU, as_rect, taskbar::Taskbar};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Target {
    pub owner: HWND,
    pub window: HWND,
    pub area: Rect,
    pub bar: Rect,
    pub dpi: u32,
    pub taskbar: Taskbar,
}

impl Target {
    fn hit(self, point: POINT) -> bool {
        if !self.area.contains_point(point.x, point.y) {
            return false;
        }
        // SAFETY: These calls only read live HWND state on the UI thread. The overlay
        // publishes its last drawn bounds and clears the target before hiding.
        unsafe {
            let taskbar = self.taskbar.hwnd();
            let mut bounds = RECT::default();
            if !IsWindowVisible(self.window).as_bool()
                || !self.taskbar.current(self.bar)
                || GetDpiForWindow(taskbar) != self.dpi
                || GetWindowRect(self.window, &mut bounds).is_err()
                || as_rect(bounds) != self.area
            {
                return false;
            }
            let hit = GetAncestor(WindowFromPoint(point), GA_ROOT);
            hit == taskbar || hit == self.window
        }
    }
}

thread_local! {
    static TARGETS: RefCell<Vec<(Target, Instant)>> = const { RefCell::new(Vec::new()) };
    static RIGHT_DOWN: Cell<Option<Target>> = const { Cell::new(None) };
    static POPUP: Cell<Option<HWND>> = const { Cell::new(None) };
    static NATIVE_OWNER: Cell<Option<HWND>> = const { Cell::new(None) };
    static DISMISS_RIGHT_UP: Cell<bool> = const { Cell::new(false) };
}

pub(super) struct MouseMenu {
    hook: HHOOK,
}

pub(super) struct NativeTracking;

impl Drop for NativeTracking {
    fn drop(&mut self) {
        NATIVE_OWNER.set(None);
    }
}

impl MouseMenu {
    pub fn install() -> Option<Self> {
        // SAFETY: WH_MOUSE_LL calls back on this message-loop thread, without loading code
        // into Explorer.
        let hook = unsafe {
            let module = HINSTANCE(GetModuleHandleW(None).ok()?.0);
            SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_event), Some(module), 0).ok()?
        };
        Some(Self { hook })
    }

    pub fn set_target(window: HWND, target: Option<(Target, Instant)>) {
        TARGETS.with_borrow_mut(|targets| {
            if let Some(index) = targets.iter().position(|(old, _)| old.window == window) {
                if let Some(target) = target {
                    targets[index] = target;
                } else {
                    targets.swap_remove(index);
                }
            } else if let Some(target) = target {
                targets.push(target);
            }
        });
    }

    pub fn has_target_at(owner: HWND, point: POINT) -> bool {
        target_at(point).is_some_and(|target| target.owner == owner)
    }

    pub fn set_popup(popup: Option<HWND>) {
        POPUP.set(popup);
        RIGHT_DOWN.set(None);
    }

    pub fn track_native(owner: HWND) -> NativeTracking {
        NATIVE_OWNER.set(Some(owner));
        RIGHT_DOWN.set(None);
        NativeTracking
    }

    pub fn native_active() -> bool {
        NATIVE_OWNER.get().is_some()
    }
}

impl Drop for MouseMenu {
    fn drop(&mut self) {
        TARGETS.with_borrow_mut(Vec::clear);
        POPUP.set(None);
        RIGHT_DOWN.set(None);
        DISMISS_RIGHT_UP.set(false);
        // SAFETY: The hook is installed and removed on this UI thread.
        unsafe {
            let _ = UnhookWindowsHookEx(self.hook);
        }
    }
}

fn right_click<T: Copy + PartialEq>(
    down: &Cell<Option<T>>,
    pressed: bool,
    current: Option<T>,
) -> (bool, bool) {
    if pressed {
        down.set(current);
        (current.is_some(), false)
    } else if let Some(started) = down.take() {
        (true, current == Some(started))
    } else {
        (false, false)
    }
}

unsafe extern "system" fn mouse_event(code: i32, event: WPARAM, data: LPARAM) -> LRESULT {
    // SAFETY: HC_ACTION on a mouse button carries a live MSLLHOOKSTRUCT for this call.
    // The callback posts scalar coordinates, never calls into App, and does no I/O.
    unsafe {
        let message = event.0 as u32;
        if code == HC_ACTION as i32
            && (matches!(message, WM_RBUTTONDOWN | WM_RBUTTONUP)
                || ((POPUP.get().is_some() || MouseMenu::native_active())
                    && matches!(message, WM_LBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN)))
            && let Some(mouse) = (data.0 as *const MSLLHOOKSTRUCT).as_ref()
            && handle_button(message, mouse.pt)
        {
            return LRESULT(1);
        }
        CallNextHookEx(None, code, event, data)
    }
}

fn target_at(point: POINT) -> Option<Target> {
    let now = Instant::now();
    TARGETS.with_borrow(|targets| {
        targets
            .iter()
            .find_map(|&(target, deadline)| (now < deadline && target.hit(point)).then_some(target))
    })
}

pub(super) fn handle_button(message: u32, point: POINT) -> bool {
    let POINT { x, y } = point;
    if message == WM_RBUTTONUP && DISMISS_RIGHT_UP.replace(false) {
        return true;
    }
    if message == WM_RBUTTONDOWN {
        DISMISS_RIGHT_UP.set(false);
    }
    // SAFETY: Hit testing only reads window identities. Both posted messages target our own
    // UI thread and carry no pointers to Rust objects.
    unsafe {
        let target = || target_at(point);
        if let Some(owner) = NATIVE_OWNER.get() {
            if message != WM_RBUTTONUP
                && !super::menu::native::is_menu_window(WindowFromPoint(point))
            {
                let _ = PostMessageW(Some(owner), WM_CANCELMODE, WPARAM(0), LPARAM(0));
                if message == WM_RBUTTONDOWN && target().is_some() {
                    DISMISS_RIGHT_UP.set(true);
                    return true;
                }
            }
            return false;
        }
        if let Some(popup) = POPUP.get() {
            if message != WM_RBUTTONUP && GetAncestor(WindowFromPoint(point), GA_ROOT) != popup {
                let _ = PostMessageW(Some(popup), WM_CANCELMODE, WPARAM(0), LPARAM(0));
                if message == WM_RBUTTONDOWN && target().is_some() {
                    DISMISS_RIGHT_UP.set(true);
                    return true;
                }
            }
            return false;
        }
        let target = target();
        // A gesture begun on a verified widget owns its up event. If only its
        // geometry lease expired, do not use that stale point as a new widget
        // target. Open the global tray menu instead. Moved/hidden targets,
        // drags off the widget and new clicks on an expired region stay inert.
        if message == WM_RBUTTONUP
            && target.is_none()
            && let Some(started) = RIGHT_DOWN.get()
            && TARGETS.with_borrow(|targets| {
                targets.iter().any(|&(candidate, deadline)| {
                    candidate == started && Instant::now() >= deadline && candidate.hit(point)
                })
            })
        {
            RIGHT_DOWN.set(None);
            let _ = PostMessageW(
                Some(started.owner),
                super::SHOW_CONTEXT_MENU,
                WPARAM(usize::MAX),
                LPARAM(-1),
            );
            return true;
        }
        let (consume, open) =
            RIGHT_DOWN.with(|down| right_click(down, message == WM_RBUTTONDOWN, target));
        if open && let Some(target) = target {
            let _ = PostMessageW(
                Some(target.owner),
                WIDGET_CONTEXT_MENU,
                WPARAM(x as isize as usize),
                LPARAM(y as isize),
            );
        }
        consume
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires access to the interactive Windows desktop"]
    fn installed_mouse_menu_hook() {
        assert!(MouseMenu::install().is_some());
    }

    #[test]
    fn only_a_complete_right_click_on_the_same_widget_opens_the_menu() {
        let area = Rect {
            left: -150,
            top: 50,
            right: -20,
            bottom: 90,
        };
        let down = Cell::new(None);
        assert_eq!(right_click(&down, true, None), (false, false));
        assert_eq!(right_click(&down, false, Some(area)), (false, false));
        assert_eq!(right_click(&down, true, Some(area)), (true, false));
        assert_eq!(right_click(&down, false, None), (true, false));
        assert_eq!(right_click(&down, true, Some(area)), (true, false));
        assert_eq!(right_click(&down, false, Some(area)), (true, true));
    }
}
