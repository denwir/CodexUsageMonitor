use std::cell::Cell;

use windows::Win32::{
    Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    System::LibraryLoader::GetModuleHandleW,
    UI::WindowsAndMessaging::*,
};

use crate::ui::Rect;

use super::{WIDGET_CONTEXT_MENU, as_rect, taskbar::TASKBAR_CLASS};

#[derive(Clone, Copy)]
pub(super) struct Target {
    pub owner: HWND,
    pub window: HWND,
    pub area: Rect,
    pub bar: Rect,
}

impl Target {
    fn hit(self, point: POINT) -> bool {
        if !self.area.contains_point(point.x, point.y) {
            return false;
        }
        // SAFETY: These calls only read live HWND state on the UI thread. The overlay
        // publishes its last drawn bounds and clears the target before hiding.
        unsafe {
            let Ok(taskbar) = FindWindowW(TASKBAR_CLASS, None) else {
                return false;
            };
            let mut bounds = RECT::default();
            if !IsWindowVisible(self.window).as_bool()
                || !IsWindowVisible(taskbar).as_bool()
                || GetWindowRect(taskbar, &mut bounds).is_err()
                || as_rect(bounds) != self.bar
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
    static TARGET: Cell<Option<Target>> = const { Cell::new(None) };
    static RIGHT_DOWN: Cell<Option<Rect>> = const { Cell::new(None) };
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

    pub fn set_target(target: Option<Target>) {
        TARGET.set(target);
    }

    pub fn has_target_at(owner: HWND, point: POINT) -> bool {
        TARGET
            .get()
            .is_some_and(|target| target.owner == owner && target.hit(point))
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
        TARGET.set(None);
        POPUP.set(None);
        RIGHT_DOWN.set(None);
        DISMISS_RIGHT_UP.set(false);
        // SAFETY: The hook is installed and removed on this UI thread.
        unsafe {
            let _ = UnhookWindowsHookEx(self.hook);
        }
    }
}

fn right_click(down: &Cell<Option<Rect>>, pressed: bool, current: Option<Rect>) -> (bool, bool) {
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
        let target = || TARGET.get().filter(|target| target.hit(point));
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
        let (consume, open) = RIGHT_DOWN.with(|down| {
            right_click(
                down,
                message == WM_RBUTTONDOWN,
                target.map(|target| target.area),
            )
        });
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
