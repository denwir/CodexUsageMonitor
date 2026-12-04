use std::{cell::Cell, time::Instant};

use windows::Win32::{
    Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM},
    System::LibraryLoader::GetModuleHandleW,
    UI::WindowsAndMessaging::*,
};

use crate::ui::Rect;

use super::{WIDGET_CONTEXT_MENU, taskbar::TASKBAR_CLASS};

#[derive(Clone, Copy)]
struct Target {
    owner: HWND,
    area: Rect,
    valid_until: Instant,
}

thread_local! {
    static TARGET: Cell<Option<Target>> = const { Cell::new(None) };
    static RIGHT_DOWN: Cell<Option<Rect>> = const { Cell::new(None) };
}

pub(super) struct MouseMenu {
    hook: HHOOK,
    owner: HWND,
}

impl MouseMenu {
    pub fn install(owner: HWND) -> Option<Self> {
        // SAFETY: WH_MOUSE_LL calls back on this message-loop thread, without loading code
        // into Explorer. The callback processes only the secondary mouse button.
        let hook = unsafe {
            let module = HINSTANCE(GetModuleHandleW(None).ok()?.0);
            SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_event), Some(module), 0).ok()?
        };
        Some(Self { hook, owner })
    }

    pub fn set_target(&self, target: Option<(Rect, Instant)>) {
        TARGET.set(target.map(|(area, valid_until)| Target {
            owner: self.owner,
            area,
            valid_until,
        }));
    }
}

impl Drop for MouseMenu {
    fn drop(&mut self) {
        self.set_target(None);
        RIGHT_DOWN.set(None);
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
            && matches!(message, WM_RBUTTONDOWN | WM_RBUTTONUP)
            && let Some(mouse) = (data.0 as *const MSLLHOOKSTRUCT).as_ref()
        {
            let POINT { x, y } = mouse.pt;
            let target = TARGET.get().filter(|target| {
                target.area.contains_point(x, y)
                    && Instant::now() < target.valid_until
                    && FindWindowW(TASKBAR_CLASS, None).is_ok_and(|taskbar| {
                        GetAncestor(WindowFromPoint(mouse.pt), GA_ROOT) == taskbar
                    })
            });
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
            if consume {
                return LRESULT(1);
            }
        }
        CallNextHookEx(None, code, event, data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires access to the interactive Windows desktop"]
    fn installed_mouse_menu_hook() {
        assert!(MouseMenu::install(HWND::default()).is_some());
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
