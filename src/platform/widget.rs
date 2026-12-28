use std::{
    ffi::c_void,
    mem::size_of,
    ptr, slice,
    time::{Duration, Instant},
};

use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, POINT, RECT, SIZE},
        Graphics::Gdi::*,
        UI::{
            Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON},
            WindowsAndMessaging::*,
        },
    },
    core::{PCWSTR, w},
};

use crate::{
    analytics::TrendDirection,
    config::{Locale, WidgetConfig, WidgetPosition, WidgetStyle},
    domain::{
        state::Connection,
        usage::{LimitBand, RemainingPercent},
    },
    taskbar_visibility::{Gate, Insertion, can_reuse_lease, insertion, retain_shell_visual},
    ui::{
        Font, Palette, Rect, ResolvedTheme, Rgb, Tokens, Widget, contrast, fill_length,
        place_widget, px,
        widget_layout::{Graphic, Layout, Variant},
    },
};

use super::{
    Window, colorref,
    mouse_menu::{MouseMenu, Target},
    taskbar::{Geometry, taskbar_focus_if_in_place, trace},
    value_text, wide,
};

const LAYOUT_GRACE: Duration = Duration::from_millis(250);
const PRIMARY_FOCUS_GRACE: Duration = Duration::from_millis(500);
pub(super) const MAX_AGE: Duration = Duration::from_millis(1200);
const SAMPLES: i32 = 2;

fn layout_grace_active(deadline: &mut Option<Instant>, now: Instant) -> bool {
    now < *deadline.get_or_insert(now + LAYOUT_GRACE)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Hover {
    #[default]
    Idle,
    Waiting(Instant),
    Open(Option<Instant>),
    Blocked,
}

impl Hover {
    pub fn is_open(self) -> bool {
        matches!(self, Self::Open(_))
    }

    pub fn advance(self, now: Instant, over_bar: bool, over_popup: bool) -> Self {
        match self {
            Self::Blocked if over_bar => Self::Blocked,
            Self::Open(_) if over_bar || over_popup => Self::Open(None),
            Self::Open(None) => Self::Open(Some(now)),
            Self::Open(Some(left)) if now.duration_since(left) < Duration::from_millis(250) => self,
            Self::Waiting(entered) if over_bar => {
                if now.duration_since(entered) >= Duration::from_millis(200) {
                    Self::Open(None)
                } else {
                    self
                }
            }
            Self::Idle if over_bar => Self::Waiting(now),
            _ => Self::Idle,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Drawing {
    region: Rect,
    dpi: u32,
    palette: Palette,
    limits: [(Option<RemainingPercent>, LimitBand); 2],
    connection: Connection,
    interaction: Interaction,
    variant: Variant,
    details: Details,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Details {
    pub locale: Locale,
    pub reset_minutes: [Option<u64>; 2],
    pub trends: [TrendDirection; 2],
}

impl Drawing {
    fn same_surface(self, other: Self) -> bool {
        self.region == other.region && self.dpi == other.dpi
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Interaction {
    Idle,
    Hover,
    Pressed,
}

impl Interaction {
    fn at(region: Rect, x: i32, y: i32, pressed: bool) -> Self {
        if !region.contains_point(x, y) {
            Self::Idle
        } else if pressed {
            Self::Pressed
        } else {
            Self::Hover
        }
    }

    fn opacity(self, widget: &Widget) -> u8 {
        let ratio = match self {
            Self::Idle => 0.0,
            Self::Hover => widget.hover_opacity,
            Self::Pressed => widget.pressed_opacity,
        };
        (ratio.clamp(0.0, 1.0) * 255.0).round() as u8
    }
}

fn pointer(region: Rect, taskbar: HWND, widget: HWND) -> Interaction {
    let mut position = POINT::default();
    // SAFETY: This reads input state without capturing or sending any input.
    unsafe {
        if GetCursorPos(&mut position).is_err() || !region.contains_point(position.x, position.y) {
            return Interaction::Idle;
        }
        // The visual is below any higher shell popup. Avoid opening our own
        // dashboard on hover if that popup (or another window) actually
        // occupies this point. No additional work when the cursor is elsewhere.
        let hit = GetAncestor(WindowFromPoint(position), GA_ROOT);
        if hit != taskbar && hit != widget {
            return Interaction::Idle;
        }
        let primary = if GetSystemMetrics(SM_SWAPBUTTON) == 0 {
            VK_LBUTTON
        } else {
            VK_RBUTTON
        };
        Interaction::at(
            region,
            position.x,
            position.y,
            GetAsyncKeyState(i32::from(primary.0)) < 0,
        )
    }
}

type Slot = (Variant, Rect);

// Cache only the pure placement calculation, never its eligibility for painting or
// input. A negative result is also valid for exactly the same geometry and options.
#[derive(Default)]
struct Placement {
    value: Option<(WidgetConfig, Option<WidgetPosition>, Option<Slot>)>,
}

impl Placement {
    fn resolve(
        &mut self,
        config: WidgetConfig,
        position: Option<WidgetPosition>,
        compute: impl FnOnce() -> Option<Slot>,
    ) -> Option<Slot> {
        if let Some((old_config, old_position, slot)) = self.value
            && (old_config, old_position) == (config, position)
        {
            return slot;
        }
        let slot = compute();
        self.value = Some((config, position, slot));
        slot
    }

    fn clear(&mut self) {
        self.value = None;
    }
}

pub(super) struct Overlay {
    pub position: Option<WidgetPosition>,
    window: Window,
    owner: HWND,
    layout_deadline: Option<Instant>,
    layout_dirty: bool,
    input_paused: bool,
    geometry: Option<(Instant, Geometry)>,
    placement: Placement,
    gate: Gate,
    background: Option<[Rgb; 5]>,
    drawing: Option<Drawing>,
    appearance: Option<ResolvedTheme>,
}

impl Overlay {
    pub fn new(owner: HWND, position: Option<WidgetPosition>, geometry: &Geometry) -> Option<Self> {
        let child = geometry.primary;
        let bar = geometry.taskbar.hwnd();
        let mut extended = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT;
        let style = if child {
            WS_CHILD | WS_CLIPSIBLINGS
        } else {
            extended |= WS_EX_TOPMOST;
            WS_POPUP
        };
        // SAFETY: This is our private, non-activating window. Layered + transparent forwards
        // mouse input to windows below it, including while Explorer is changing its layout.
        let window = Window(unsafe {
            CreateWindowExW(
                extended,
                w!("STATIC"),
                w!("Codex Usage Widget"),
                style,
                0,
                0,
                0,
                0,
                child.then_some(bar),
                None,
                None,
                None,
            )
            .ok()?
        });
        let overlay = Self {
            position,
            window,
            owner,
            layout_deadline: None,
            layout_dirty: false,
            input_paused: false,
            geometry: None,
            placement: Placement::default(),
            gate: Gate::Blocked,
            background: None,
            drawing: None,
            appearance: None,
        };
        overlay.belongs_to(bar).then_some(overlay)
    }

    pub fn belongs_to(&self, bar: HWND) -> bool {
        // SAFETY: Inspect only our live window and its current parent.
        unsafe {
            IsWindow(Some(self.window.0)).as_bool()
                && (GetWindowLongW(self.window.0, GWL_STYLE) as u32 & WS_CHILD.0 == 0
                    || GetParent(self.window.0).ok() == Some(bar))
        }
    }

    fn unchanged_visible_child(&self, geometry: &Geometry) -> bool {
        // SAFETY: Read our HWND only. An absent, reparented or hidden child cannot
        // take this shortcut. Existing visible children are already clipped by Explorer.
        unsafe {
            IsWindowVisible(self.window.0).as_bool()
                && GetWindowLongW(self.window.0, GWL_STYLE) as u32 & WS_CHILD.0 != 0
                && GetParent(self.window.0).ok() == Some(geometry.taskbar.hwnd())
                && geometry.current()
        }
    }

    fn set_gate(&mut self, gate: Gate) {
        if self.gate != gate {
            trace(match gate {
                Gate::Normal => "gate-normal",
                Gate::Shell => "gate-verified-shell",
                Gate::Transition => "gate-transition",
                Gate::Blocked => "gate-blocked",
            });
            self.gate = gate;
        }
        if !gate.interactive() {
            MouseMenu::set_target(self.window.0, None);
        }
    }

    pub fn invalidate(&mut self) {
        self.input_paused = false;
        self.layout_deadline = None;
        self.layout_dirty = false;
        self.geometry = None;
        self.placement.clear();
        self.set_gate(Gate::Blocked);
        self.hide_for("hide-invalidate");
    }

    pub fn child_moved_outside(&self, child: HWND) -> bool {
        self.geometry
            .as_ref()
            .zip(self.drawing)
            .is_some_and(|((_, geometry), drawing)| {
                geometry.child_moved_outside(child, drawing.region)
            })
    }

    pub fn taskbar_changed(&mut self, reordered: bool) {
        if reordered
            && self.geometry.as_ref().is_some_and(|(_, geometry)| {
                geometry.primary
                    || self.gate == Gate::Shell
                    || self.gate == Gate::Transition
                    || geometry.live_gate() == Gate::Shell
            })
        {
            // Start emits taskbar reorder events before its foreground changes.
            // Keep the clean frame, but wait for the next scan to restore input.
            self.recheck_foreground(true);
            return;
        }
        if !self.gate.interactive() {
            trace("reset-layout-taskbar-event");
            self.invalidate();
            return;
        }
        self.layout_dirty = true;
        if self
            .geometry
            .as_ref()
            .is_some_and(|(_, geometry)| geometry.primary)
        {
            self.layout_deadline
                .get_or_insert(Instant::now() + LAYOUT_GRACE);
            self.update_menu_target();
        } else {
            self.invalidate();
        }
    }

    pub fn update_geometry(&mut self, started: Instant, geometry: Option<Geometry>) {
        if let Some(geometry) = geometry {
            self.input_paused = false;
            self.set_gate(geometry.gate);
            if self
                .geometry
                .as_ref()
                .is_none_or(|(_, old)| *old != geometry)
            {
                self.placement.clear();
            }
            self.geometry = Some((started, geometry));
            self.layout_deadline = None;
            self.layout_dirty = false;
        } else if !self.keep_layout_after_empty_scan(Instant::now()) {
            trace("reset-layout-empty-scan");
            self.invalidate();
        }
    }

    pub fn foreground_changed(&mut self) {
        self.recheck_foreground(false);
    }

    fn recheck_foreground(&mut self, pause_input: bool) {
        let Some((_, geometry)) = &self.geometry else {
            return;
        };
        let gate = geometry.live_gate_after(self.gate);
        match gate {
            Gate::Blocked => {
                trace("reset-layout-blocked-gate");
                self.invalidate();
            }
            Gate::Transition => {
                // A momentarily absent foreground HWND is not positive evidence
                // of fullscreen, but cannot authorize a new or interactive slot.
                self.set_gate(Gate::Transition);
                if !self.bounded_existing_layout(Instant::now()) {
                    trace("reset-layout-transition-expired");
                    self.invalidate();
                } else {
                    self.restore_or_hide(false);
                }
            }
            Gate::Normal | Gate::Shell => {
                // After a shell excursion wait for the next fresh UIA result
                // before restoring the hit target, even if focus is normal now.
                if gate == Gate::Normal && self.gate != Gate::Normal {
                    self.set_gate(Gate::Transition);
                    if !self.bounded_existing_layout(Instant::now()) {
                        trace("reset-layout-return-expired");
                        self.invalidate();
                        return;
                    }
                } else {
                    self.set_gate(gate);
                    if gate == Gate::Normal && pause_input {
                        self.input_paused = true;
                        self.layout_deadline
                            .get_or_insert(Instant::now() + LAYOUT_GRACE);
                    }
                    if gate == Gate::Shell
                        && self.layout_dirty
                        && !self.bounded_existing_layout(Instant::now())
                    {
                        self.invalidate();
                        return;
                    }
                }
                if self.drawing.is_some() {
                    self.restore_or_hide(false);
                    self.update_menu_target();
                }
            }
        }
    }

    fn bounded_existing_layout(&mut self, now: Instant) -> bool {
        let (live, young, primary) =
            self.geometry
                .as_ref()
                .map_or((false, false, false), |(started, geometry)| {
                    (
                        // The primary child stays clipped to the panel during a short reflow.
                        geometry.current() && (!self.layout_dirty || geometry.primary),
                        now.saturating_duration_since(*started) < MAX_AGE,
                        geometry.primary,
                    )
                });
        if primary && !self.gate.interactive() {
            self.layout_deadline
                .get_or_insert(now + PRIMARY_FOCUS_GRACE);
        }
        can_reuse_lease(
            self.drawing.is_some(),
            live,
            young,
            layout_grace_active(&mut self.layout_deadline, now),
        )
    }

    fn restore_or_hide(&mut self, show: bool) {
        if !self.restore_above_taskbar(show) {
            self.hide_for("hide-z-order");
        }
    }

    fn restore_above_taskbar(&self, show: bool) -> bool {
        let Some((_, geometry)) = &self.geometry else {
            return false;
        };
        if !geometry.current() || !self.belongs_to(geometry.taskbar.hwnd()) {
            trace("z-order-geometry-before");
            return false;
        }
        // SAFETY: Only our HWND is changed. Read the shell's actual Z-order
        // band and position the widget immediately above it, below every
        // other window above the shell (including Start, flyouts and games).
        unsafe {
            let widget = self.window.0;
            let bar = geometry.taskbar.hwnd();
            let topmost = |hwnd| GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0;
            let band = topmost(bar);
            let wanted_visible = show || self.drawing.is_some();
            let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
            if geometry.primary {
                if !wanted_visible {
                    return true;
                }
                if show || !IsWindowVisible(widget).as_bool() {
                    if SetWindowPos(widget, Some(HWND_TOP), 0, 0, 0, 0, flags | SWP_SHOWWINDOW)
                        .is_err()
                    {
                        trace("child-show-failed");
                        return false;
                    }
                    trace("child-raised");
                }
                return IsWindowVisible(widget).as_bool() && geometry.current();
            }
            let band_head = if band { HWND_TOPMOST } else { HWND_NOTOPMOST };
            let current_band = topmost(widget);
            if current_band == band
                && GetWindow(bar, GW_HWNDPREV).ok() == Some(widget)
                && (!wanted_visible || IsWindowVisible(widget).as_bool())
            {
                return true;
            }
            // Changing bands may move to the head of a band. Temporarily hide
            // our own HWND while doing this, not the taskbar or any shell UI.
            if current_band != band
                && SetWindowPos(widget, Some(band_head), 0, 0, 0, 0, flags | SWP_HIDEWINDOW)
                    .is_err()
            {
                trace("z-order-band-change-failed");
                return false;
            }
            let preceding = GetWindow(bar, GW_HWNDPREV).ok();
            if preceding == Some(widget) {
                if wanted_visible
                    && !IsWindowVisible(widget).as_bool()
                    && SetWindowPos(
                        widget,
                        None,
                        0,
                        0,
                        0,
                        0,
                        flags | SWP_NOZORDER | SWP_SHOWWINDOW,
                    )
                    .is_err()
                {
                    trace("z-order-show-failed");
                    return false;
                }
            } else {
                // Inserting after the last topmost window could promote a
                // non-topmost widget. Use the head of the non-topmost band.
                let after = match insertion(band, preceding.map(topmost)) {
                    Insertion::AfterPreceding => preceding.unwrap_or(band_head),
                    Insertion::BandHead => band_head,
                };
                let flags = if wanted_visible {
                    flags | SWP_SHOWWINDOW
                } else {
                    flags
                };
                if SetWindowPos(widget, Some(after), 0, 0, 0, 0, flags).is_err() {
                    trace("z-order-insert-failed");
                    return false;
                }
            }
            // A concurrent shell reflow or Z-order change may invalidate our
            // insertion. Do not leave the widget floating over other windows.
            let reason = if !geometry.current() {
                "z-order-geometry-after"
            } else if topmost(widget) != topmost(bar) {
                "z-order-band-mismatch"
            } else if GetWindow(bar, GW_HWNDPREV).ok() != Some(widget)
                && !(self.gate == Gate::Shell && self.safe_shell_order(widget, bar))
            {
                "z-order-not-adjacent"
            } else if wanted_visible && !IsWindowVisible(widget).as_bool() {
                "z-order-not-visible"
            } else {
                return true;
            };
            trace(reason);
            false
        }
    }

    fn safe_shell_order(&self, widget: HWND, bar: HWND) -> bool {
        let Some((_, geometry)) = &self.geometry else {
            return false;
        };
        // SAFETY: Walk the live Z-order without modifying other windows.
        // A window whose bounds cannot be read cannot be skipped.
        unsafe {
            let foreground = GetForegroundWindow();
            if foreground == bar || geometry.live_gate() != Gate::Shell {
                return false;
            }
            let mut bounds = RECT::default();
            if GetWindowRect(widget, &mut bounds).is_err() {
                return false;
            }
            let region = super::as_rect(bounds);
            let mut window = bar;
            let mut reached_widget = false;
            // shortcut: bound the Z-order walk, revisit if real shell sessions exceed it.
            for _ in 0..64 {
                let Ok(previous) = GetWindow(window, GW_HWNDPREV) else {
                    return false;
                };
                window = previous;
                if window == foreground {
                    return reached_widget && GetForegroundWindow() == foreground;
                }
                if window == widget {
                    reached_widget = true;
                } else if !reached_widget
                    && IsWindowVisible(window).as_bool()
                    && (GetWindowRect(window, &mut bounds).is_err()
                        || super::as_rect(bounds).intersects(region))
                {
                    return false;
                }
            }
            false
        }
    }

    fn hide_for(&mut self, reason: &'static str) {
        MouseMenu::set_target(self.window.0, None);
        self.background = None;
        self.appearance = None;
        if self.drawing.take().is_some() {
            trace(reason);
            // SAFETY: The widget window is still live and belongs to this UI thread.
            unsafe {
                let _ = ShowWindow(self.window.0, SW_HIDE);
            }
        }
    }

    #[cfg(test)]
    fn hide(&mut self) {
        self.hide_for("hide-test");
    }

    pub fn anchor(&self) -> Option<Rect> {
        if !self.gate.interactive() || self.input_paused {
            return None;
        }
        if self
            .layout_deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            return None;
        }
        self.geometry
            .as_ref()
            .filter(|(started, _)| started.elapsed() < MAX_AGE)?;
        self.drawing.map(|drawing| drawing.region)
    }

    pub fn hover_anchor(&self, popup_open: bool) -> Option<Rect> {
        self.drawing.filter(|drawing| {
            drawing.interaction == Interaction::Hover
                || (popup_open && drawing.interaction == Interaction::Pressed)
        })?;
        self.anchor()
    }

    fn update_menu_target(&self) {
        if !self.gate.interactive() || self.input_paused {
            MouseMenu::set_target(self.window.0, None);
            return;
        }
        MouseMenu::set_target(
            self.window.0,
            self.drawing
                .zip(self.geometry.as_ref())
                .map(|(drawing, (started, geometry))| {
                    let expires = *started + MAX_AGE;
                    let deadline = self
                        .layout_deadline
                        .map_or(expires, |layout| layout.min(expires));
                    (
                        Target {
                            owner: self.owner,
                            window: self.window.0,
                            area: drawing.region,
                            bar: geometry.bar,
                            dpi: geometry.dpi,
                            taskbar: geometry.taskbar,
                        },
                        deadline,
                    )
                }),
        );
    }

    pub fn taskbar_is_dark(&self) -> Option<bool> {
        self.background.map(|samples| {
            samples
                .into_iter()
                .filter(|&sample| {
                    contrast(sample, Rgb(255, 255, 255)) > contrast(sample, Rgb(0, 0, 0))
                })
                .count()
                >= 3
        })
    }

    pub fn tick(
        &mut self,
        tokens: &Tokens,
        appearance: ResolvedTheme,
        config: WidgetConfig,
        limits: [(Option<RemainingPercent>, LimitBand); 2],
        connection: Connection,
        details: Details,
    ) {
        let palette = appearance.palette;
        let now = Instant::now();
        if matches!(self.gate, Gate::Shell | Gate::Transition) && self.drawing.is_some() {
            // UI Automation can lose the layout during Start. Keep only the
            // existing visual and revalidate the real panel and shell on each tick.
            self.foreground_changed();
            return;
        }
        if self
            .geometry
            .as_ref()
            .is_some_and(|(_, geometry)| !geometry.current())
        {
            self.invalidate();
            return;
        }
        let geometry_expired = self.geometry.as_ref().is_some_and(|(started, _)| {
            now.duration_since(*started) >= MAX_AGE
                || self.layout_deadline.is_some_and(|deadline| now >= deadline)
        });
        if geometry_expired {
            if self.gate == Gate::Normal && self.taskbar_focus_if_in_place() == Some(true) {
                self.restore_or_hide(false);
                self.update_menu_target();
            } else {
                self.hide_for("hide-geometry-expired");
            }
            return;
        }
        if self.layout_deadline.is_some() {
            // While Explorer reflows, keep the current hit region until a new
            // scan confirms the gap. A style change cannot move it in this interval.
            self.restore_or_hide(false);
            self.update_menu_target();
            return;
        }
        if !self.gate.fresh() {
            self.hide_for("hide-unverified-gate");
            return;
        }
        let candidate = self.geometry.as_ref().and_then(|(_, g)| {
            let position = self.position;
            let (variant, region) = self.placement.resolve(config, position, || {
                trace("slot-solve");
                tokens.widget.variants(config).find_map(|variant| {
                    let region = place_widget(
                        variant.dimensions,
                        g.dpi,
                        g.bar,
                        g.group,
                        g.tray,
                        &g.occupied,
                        position,
                    )?;
                    Some((variant, region))
                })
            })?;
            Some(Drawing {
                region,
                dpi: g.dpi,
                palette,
                limits,
                connection,
                interaction: if self.gate.interactive() {
                    pointer(region, g.taskbar.hwnd(), self.window.0)
                } else {
                    Interaction::Idle
                },
                variant,
                details: if matches!(variant.style, WidgetStyle::Extended | WidgetStyle::TrendBar) {
                    details
                } else {
                    Details::default()
                },
            })
        });
        // A palette-only change reuses the verified geometry and its background samples.
        if self.appearance == Some(appearance)
            && self.drawing.map(|old| Drawing { palette, ..old }) == candidate
        {
            // The primary widget is a child: its parent supplies its Z-order band.
            // Geometry/DPI/age were just validated above. Avoid the full restore path
            // unless the observed parent/visibility changed. Secondary windows still
            // require the real Z-order check on every tick.
            if !self
                .geometry
                .as_ref()
                .is_some_and(|(_, g)| g.primary && self.unchanged_visible_child(g))
            {
                self.restore_or_hide(false);
            }
            self.update_menu_target();
            return;
        }
        let Some(mut candidate) = candidate else {
            self.hide_for("hide-no-safe-slot");
            return;
        };
        let same_surface = self.drawing.is_some_and(|old| old.same_surface(candidate));
        if !same_surface {
            self.hide_for("hide-surface-change");
            self.background = self.geometry.as_ref().and_then(|(_, geometry)| {
                taskbar_background(geometry.taskbar.hwnd(), candidate.region)
            });
        }
        let Some(palette) = self
            .background
            .and_then(|background| readable_palette(candidate, background, appearance.alternative))
        else {
            self.hide_for("hide-unreadable-background");
            return;
        };
        candidate.palette = palette;
        trace("widget-paint");
        if paint(self.window.0, &tokens.widget, &tokens.font, candidate).is_none() {
            self.hide_for("hide-paint-failed");
            return;
        }
        self.drawing = Some(candidate);
        self.appearance = Some(appearance);
        self.restore_or_hide(!same_surface);
        self.update_menu_target();
    }

    fn keep_layout_after_empty_scan(&mut self, now: Instant) -> bool {
        let Some((_, geometry)) = &self.geometry else {
            return false;
        };
        let gate = geometry.live_gate_after(self.gate);
        if gate == Gate::Blocked {
            return false;
        }
        if retain_shell_visual(gate, self.drawing.is_some(), self.layout_dirty) {
            self.set_gate(Gate::Shell);
            return true;
        }
        // An unknown foreground or a verified Start/Search host is not the
        // Explorer context menu. Keep only already drawn, leased pixels for a
        // short bounded transition. Do not keep extending the same lease.
        if gate != Gate::Normal || self.gate != Gate::Normal {
            self.set_gate(if gate == Gate::Shell {
                Gate::Shell
            } else {
                Gate::Transition
            });
            if self.bounded_existing_layout(now) {
                trace("reuse-bounded-shell-layout");
                return true;
            }
            return false;
        }
        match self.taskbar_focus_if_in_place() {
            // Preserve the existing Explorer context-menu visual grace.
            Some(true) => true,
            Some(false) if layout_grace_active(&mut self.layout_deadline, now) => true,
            _ => false,
        }
    }

    fn taskbar_focus_if_in_place(&self) -> Option<bool> {
        self.drawing?;
        let geometry = &self.geometry.as_ref()?.1;
        if geometry.primary {
            taskbar_focus_if_in_place(geometry)
        } else {
            None
        }
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        MouseMenu::set_target(self.window.0, None);
    }
}

struct Screen(HDC);

impl Screen {
    fn acquire() -> Option<Self> {
        // SAFETY: Screen resources are acquired and released on the same UI thread.
        let dc = unsafe { GetDC(None) };
        (!dc.is_invalid()).then_some(Self(dc))
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        // SAFETY: GetDC(None) returned this DC and it is no longer used.
        unsafe {
            ReleaseDC(None, self.0);
        }
    }
}

pub(super) struct Memory(pub HDC);

impl Drop for Memory {
    fn drop(&mut self) {
        // SAFETY: The memory DC is ours and all previous selections were restored.
        unsafe {
            let _ = DeleteDC(self.0);
        }
    }
}

pub(super) struct Object(pub HGDIOBJ);

impl Drop for Object {
    fn drop(&mut self) {
        // SAFETY: Each private GDI object outlives its selection guard.
        unsafe {
            let _ = DeleteObject(self.0);
        }
    }
}

pub(super) struct Selected(HDC, HGDIOBJ);

impl Selected {
    pub(super) fn new(dc: &Memory, object: HGDIOBJ) -> Option<Self> {
        // SAFETY: Callers supply a live DC and keep the selected object alive until restore.
        let previous = unsafe { SelectObject(dc.0, object) };
        (!previous.is_invalid()).then_some(Self(dc.0, previous))
    }
}

impl Drop for Selected {
    fn drop(&mut self) {
        // SAFETY: The previous handle was returned by SelectObject for this still-live DC.
        unsafe {
            SelectObject(self.0, self.1);
        }
    }
}

fn taskbar_background(taskbar: HWND, region: Rect) -> Option<[Rgb; 5]> {
    let screen = Screen::acquire()?;
    // SAFETY: The samples are inside the proposed rectangle. The widget is hidden.
    unsafe {
        let left = region.left + 2;
        let right = region.right - 3;
        let top = region.top + 2;
        let bottom = region.bottom - 3;
        let mut samples = [Rgb(0, 0, 0); 5];
        for (sample, (x, y)) in samples.iter_mut().zip([
            (left, top),
            (right, top),
            (left, bottom),
            (right, bottom),
            ((left + right) / 2, (top + bottom) / 2),
        ]) {
            if GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) != taskbar {
                return None;
            }
            let raw = GetPixel(screen.0, x, y).0;
            if raw == u32::MAX {
                return None;
            }
            *sample = Rgb(raw as u8, (raw >> 8) as u8, (raw >> 16) as u8);
        }
        Some(samples)
    }
}

fn readable_palette(
    drawing: Drawing,
    samples: [Rgb; 5],
    alternative: Option<Palette>,
) -> Option<Palette> {
    if readable(drawing, samples) {
        return Some(drawing.palette);
    }
    let palette = alternative?;
    readable(Drawing { palette, ..drawing }, samples).then_some(palette)
}

fn readable(drawing: Drawing, samples: [Rgb; 5]) -> bool {
    for background in samples {
        if [drawing.palette.text, drawing.palette.secondary]
            .into_iter()
            .any(|color| contrast(background, color) < 4.5)
        {
            return false;
        }
        for (value, band) in drawing.limits {
            let minimum = match (drawing.variant.style, band) {
                (WidgetStyle::Minimal, _) | (_, LimitBand::Exhausted | LimitBand::Unknown) => 4.5,
                _ => 3.0,
            };
            if contrast(background, limit_color(drawing.palette, value, band)) < minimum {
                return false;
            }
        }
    }
    true
}

fn limit_color(palette: Palette, value: Option<RemainingPercent>, band: LimitBand) -> Rgb {
    if band == LimitBand::Unknown && value.is_some() {
        palette.stale
    } else {
        palette.band(band)
    }
}

fn paint(hwnd: HWND, widget: &Widget, font: &Font, drawing: Drawing) -> Option<()> {
    render_surface(widget, font, drawing, |screen, dc, size| {
        // SAFETY: The layered window copies from the selected DIB synchronously.
        unsafe {
            let mut destination = POINT {
                x: drawing.region.left,
                y: drawing.region.top,
            };
            if GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_CHILD.0 != 0
                && !ScreenToClient(GetParent(hwnd).ok()?, &mut destination).as_bool()
            {
                return None;
            }
            UpdateLayeredWindow(
                hwnd,
                Some(screen),
                Some(&destination),
                Some(&size),
                Some(dc),
                Some(&POINT::default()),
                COLORREF(0),
                Some(&BLENDFUNCTION {
                    BlendOp: AC_SRC_OVER as u8,
                    SourceConstantAlpha: 255,
                    AlphaFormat: AC_SRC_ALPHA as u8,
                    BlendFlags: 0,
                }),
                ULW_ALPHA,
            )
            .ok()
        }
    })
}

pub(super) struct PreviewFrame {
    pub origin: POINT,
    pub dpi: u32,
    pub theme: crate::ui::ResolvedTheme,
    pub background: Rgb,
    pub limits: [(Option<RemainingPercent>, LimitBand); 2],
    pub connection: Connection,
    pub variant: Variant,
    pub details: Details,
}

pub(super) fn paint_preview(
    dc: HDC,
    tokens: &crate::ui::Tokens,
    frame: PreviewFrame,
) -> Option<()> {
    let (width, height) = frame.variant.dimensions;
    let mut drawing = Drawing {
        region: Rect {
            left: 0,
            top: 0,
            right: px(width, frame.dpi),
            bottom: px(height, frame.dpi),
        },
        dpi: frame.dpi,
        palette: frame.theme.palette,
        limits: frame.limits,
        connection: frame.connection,
        interaction: Interaction::Idle,
        variant: frame.variant,
        details: frame.details,
    };
    if !drawing.palette.high_contrast {
        drawing.palette =
            readable_palette(drawing, [frame.background; 5], frame.theme.alternative)?;
    }
    render_surface(&tokens.widget, &tokens.font, drawing, |_, source, size| {
        // SAFETY: Both DCs are live. The source rectangle fits a premultiplied BGRA DIB.
        unsafe {
            AlphaBlend(
                dc,
                frame.origin.x,
                frame.origin.y,
                size.cx,
                size.cy,
                source,
                0,
                0,
                size.cx,
                size.cy,
                BLENDFUNCTION {
                    BlendOp: AC_SRC_OVER as u8,
                    SourceConstantAlpha: 255,
                    AlphaFormat: AC_SRC_ALPHA as u8,
                    BlendFlags: 0,
                },
            )
            .as_bool()
            .then_some(())
        }
    })
}

fn render_surface(
    widget: &Widget,
    font: &Font,
    drawing: Drawing,
    output: impl FnOnce(HDC, HDC, SIZE) -> Option<()>,
) -> Option<()> {
    let screen = Screen::acquire()?;
    let width = drawing.region.width();
    let height = drawing.region.height();
    let palette = drawing.palette;
    let scale = |value| px(value, drawing.dpi) * SAMPLES;
    let scale_rect = |rect: Rect| Rect {
        left: scale(rect.left),
        right: scale(rect.right),
        top: scale(rect.top),
        bottom: scale(rect.bottom),
    };
    let layout = Layout::new(drawing.variant, widget);
    let sample_width = width * SAMPLES;
    let sample_height = height * SAMPLES;
    let mut keys = (1..=16).map(|n| Rgb(1, 2, n)).filter(|color| {
        ![
            palette.text,
            palette.secondary,
            palette.track,
            palette.healthy,
            palette.warning,
            palette.critical,
            palette.exhausted,
            palette.unknown,
            palette.stale,
        ]
        .contains(color)
    });
    let key = keys.next()?;
    let shading = keys.next()?;
    let opacity = drawing.interaction.opacity(widget);
    // SAFETY: The DIB is top-down BGRA and exactly sample_width×sample_height×4 bytes. GDI selections
    // are restored before destruction. The output callback borrows the live DCs synchronously.
    unsafe {
        let dc = Memory(CreateCompatibleDC(Some(screen.0)));
        if dc.0.is_invalid() {
            return None;
        }
        let (dib, bits) = dib_section(screen.0, sample_width, sample_height)?;
        let _dib_selection = Selected::new(&dc, dib.0)?;
        let _pen_selection = Selected::new(&dc, GetStockObject(NULL_PEN))?;
        let clear = Object(CreateSolidBrush(colorref(key)).into());
        if clear.0.is_invalid() {
            return None;
        }
        FillRect(
            dc.0,
            &RECT {
                left: 0,
                top: 0,
                right: sample_width,
                bottom: sample_height,
            },
            HBRUSH(clear.0.0),
        );
        if opacity > 0 {
            let brush = Object(CreateSolidBrush(colorref(shading)).into());
            if brush.0.is_invalid() {
                return None;
            }
            let _selected = Selected::new(&dc, brush.0)?;
            let diameter = scale(widget.radius * 2);
            let _ = RoundRect(
                dc.0,
                0,
                0,
                sample_width + 1,
                sample_height + 1,
                diameter,
                diameter,
            );
        }
        let _ = GdiFlush();
        let pixels =
            slice::from_raw_parts_mut(bits, sample_width as usize * sample_height as usize);
        for (row, (value, band)) in layout.rows.iter().zip(drawing.limits) {
            let stride = sample_width as usize;
            if let Graphic::Bar(bounds) = row.graphic {
                let track = scale_rect(bounds);
                round_track(pixels, stride, track, palette.track);
                let fill = fill_length(track.width() / SAMPLES, value) * SAMPLES;
                round_track(
                    pixels,
                    stride,
                    Rect {
                        right: track.left + fill,
                        ..track
                    },
                    limit_color(palette, value, band),
                );
            }
            for mark in 0..palette.limit_mark(band) as i32 {
                let (left, top) = row.marker;
                let (left, top) = if drawing.variant.style == WidgetStyle::Minimal {
                    (left - mark * 4, top)
                } else {
                    (left, top + mark * 4)
                };
                round_track(
                    pixels,
                    stride,
                    scale_rect(Rect {
                        left,
                        top,
                        right: left + 3,
                        bottom: top + 3,
                    }),
                    palette.text,
                );
            }
        }
        if let Some(bounds) = layout.separator {
            round_track(
                pixels,
                sample_width as usize,
                scale_rect(bounds),
                palette.secondary,
            );
        }
        let tint = premultiplied(palette.text, opacity);
        for pixel in &mut *pixels {
            if pixel[..3] == [key.2, key.1, key.0] {
                *pixel = [0; 4];
            } else if pixel[..3] == [shading.2, shading.1, shading.0] {
                *pixel = tint;
            } else {
                pixel[3] = 255;
            }
        }
        downsample(pixels, sample_width as usize);
        // The native-size image occupies the upper-left corner of the strided DIB.
        let ring_stroke = (widget.ring_stroke * f64::from(drawing.dpi) / 96.0).max(2.0);
        for (row, (value, band)) in layout.rows.iter().zip(drawing.limits) {
            if let Graphic::Ring(bounds) = row.graphic {
                let px = |dip| px(dip, drawing.dpi);
                ring(
                    pixels,
                    sample_width as usize,
                    Rect {
                        left: px(bounds.left),
                        top: px(bounds.top),
                        right: px(bounds.right),
                        bottom: px(bounds.bottom),
                    },
                    ring_stroke,
                    value.map_or(0.0, RemainingPercent::fraction),
                    palette.track,
                    limit_color(palette, value, band),
                );
            }
        }
        paint_text(&dc, screen.0, drawing, &layout, widget, font, pixels)?;
        output(
            screen.0,
            dc.0,
            SIZE {
                cx: width,
                cy: height,
            },
        )
    }
}

pub(super) fn dib_section(dc: HDC, width: i32, height: i32) -> Option<(Object, *mut [u8; 4])> {
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut c_void = ptr::null_mut();
    // SAFETY: A top-down 32-bit DIB has exactly four bytes per pixel. Object owns the bitmap.
    let dib = Object(unsafe {
        CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)
            .ok()?
            .into()
    });
    (!bits.is_null()).then_some((dib, bits.cast()))
}

fn paint_text(
    dc: &Memory,
    screen: HDC,
    drawing: Drawing,
    layout: &Layout,
    widget: &Widget,
    font: &Font,
    pixels: &mut [[u8; 4]],
) -> Option<()> {
    let width = drawing.region.width();
    let height = drawing.region.height();
    let p = |dip| px(dip, drawing.dpi);
    let palette = drawing.palette;
    let white = Rgb(255, 255, 255);
    let black = Rgb(0, 0, 0);
    let dark_text = contrast(palette.text, white) > contrast(palette.text, black);
    let (bitmap, bits) = dib_section(screen, width, height)?;
    let _bitmap = Selected::new(dc, bitmap.0)?;
    let style = drawing.variant.style;
    let compact = matches!(style, WidgetStyle::DualRing | WidgetStyle::Minimal);
    let label_font = widget_font(dc, font, font.widget_label, drawing.dpi)?;
    let (size, weight) = font.widget_value;
    let fallback_sizes = if compact {
        &widget.compact_value_sizes[..]
    } else {
        &widget.compact_value_sizes[..1]
    };
    let value_fonts = std::iter::once(size)
        .chain(fallback_sizes.iter().copied())
        .map(|size| widget_font(dc, font, (size, weight), drawing.dpi))
        .collect::<Option<Vec<_>>>()?;
    let detail = layout
        .rows
        .iter()
        .any(|row| row.detail.is_some())
        .then(|| widget_font(dc, font, (widget.detail_size, weight), drawing.dpi))
        .flatten();
    let mut layers = Vec::with_capacity(6);
    // SAFETY: GDI only draws to the selected mask DIB. After GdiFlush the mask and the
    // output are distinct initialized buffers, and all selected GDI objects are restored by RAII.
    unsafe {
        let background = GetStockObject(if dark_text { WHITE_BRUSH } else { BLACK_BRUSH });
        FillRect(
            dc.0,
            &RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            },
            HBRUSH(background.0),
        );
        SetBkMode(dc.0, TRANSPARENT);
        SetTextColor(dc.0, colorref(if dark_text { black } else { white }));
        let flags = DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX;
        let mut field = |bounds: Rect, text: &str, fonts: &[Object], ink, alignment| {
            let mut text: Vec<_> = text.encode_utf16().collect();
            let mut bounds = RECT {
                left: p(bounds.left),
                top: p(bounds.top),
                right: p(bounds.right),
                bottom: p(bounds.bottom),
            };
            for font in fonts {
                let _selected = Selected::new(dc, font.0)?;
                let mut measured = SIZE::default();
                if GetTextExtentPoint32W(dc.0, &text, &mut measured).as_bool()
                    && measured.cx <= bounds.right - bounds.left
                {
                    DrawTextW(dc.0, &mut text, &mut bounds, flags | alignment);
                    layers.push((bounds, ink));
                    return Some(());
                }
            }
            None
        };
        let centered = style == WidgetStyle::DualRing;
        for (index, (row, (value, band))) in layout.rows.iter().zip(drawing.limits).enumerate() {
            field(
                row.label,
                ["5H", "7D"][index],
                std::slice::from_ref(&label_font),
                palette.secondary,
                if centered { DT_CENTER } else { DT_LEFT },
            )?;
            let digit_color = match (style, band) {
                (WidgetStyle::Minimal, _) | (_, LimitBand::Unknown | LimitBand::Exhausted) => {
                    limit_color(palette, value, band)
                }
                _ => palette.text,
            };
            field(
                row.value,
                &value_text(value, drawing.connection),
                &value_fonts,
                digit_color,
                if centered { DT_CENTER } else { DT_RIGHT },
            )?;
            if let Some(bounds) = row.detail {
                let (label, alignment) = if style == WidgetStyle::Extended {
                    (
                        reset_text(
                            drawing.details.reset_minutes[index],
                            drawing.details.locale,
                            drawing.connection,
                        ),
                        DT_RIGHT,
                    )
                } else {
                    (trend_text(drawing.details.trends[index]).into(), DT_CENTER)
                };
                let font = std::slice::from_ref(detail.as_ref()?);
                field(bounds, &label, font, palette.secondary, alignment)?;
            }
        }
        let _ = GdiFlush();
        let mask = slice::from_raw_parts(bits, (width * height) as usize);
        for (bounds, color) in layers {
            for y in bounds.top..bounds.bottom {
                let source = (y * width + bounds.left) as usize;
                // Downsampling writes into the upper-left corner of the original, strided DIB.
                let target = (y * width * SAMPLES + bounds.left) as usize;
                let length = (bounds.right - bounds.left) as usize;
                for (pixel, sample) in pixels[target..target + length]
                    .iter_mut()
                    .zip(&mask[source..source + length])
                {
                    blend_mask(pixel, *sample, color, dark_text);
                }
            }
        }
    }
    Some(())
}

fn trend_text(trend: TrendDirection) -> &'static str {
    match trend {
        TrendDirection::Unknown => "·",
        TrendDirection::Stable => "→",
        TrendDirection::Decreasing => "↘",
        TrendDirection::Accelerating => "⇊",
        TrendDirection::Reset => "↺",
    }
}

fn reset_text(minutes: Option<u64>, locale: Locale, connection: Connection) -> String {
    let Some(minutes) = minutes else {
        return match (connection, locale) {
            (
                Connection::Offline | Connection::Unauthorized | Connection::Unsupported,
                Locale::Russian,
            ) => "— сбой",
            (
                Connection::Offline | Connection::Unauthorized | Connection::Unsupported,
                Locale::English,
            ) => "— off",
            _ => "—",
        }
        .into();
    };
    let (d, h, m) = match locale {
        Locale::Russian => ("д", "ч", "м"),
        Locale::English => ("d", "h", "m"),
    };
    match (minutes / 1440, minutes / 60 % 24, minutes % 60) {
        (days, _, _) if days > 99 => format!(">99{d}"),
        (days, hours, _) if days > 0 => format!("{days}{d} {hours}{h}"),
        (_, hours, minutes) if hours > 0 => format!("{hours}{h} {minutes}{m}"),
        (_, _, minutes) => format!("{minutes}{m}"),
    }
}

fn blend_mask(pixel: &mut [u8; 4], sample: [u8; 4], color: Rgb, dark_text: bool) {
    // Average the ClearType channels into one alpha value for the transparent surface.
    let light = (sample[..3]
        .iter()
        .map(|&channel| u16::from(channel))
        .sum::<u16>()
        / 3) as u8;
    let coverage = if dark_text { 255 - light } else { light };
    blend_coverage(pixel, color, coverage);
}

fn blend_coverage(pixel: &mut [u8; 4], color: Rgb, coverage: u8) {
    if coverage == 0 {
        return;
    }
    let inverse = u16::from(255 - coverage);
    let foreground = premultiplied(color, coverage);
    for (channel, source) in pixel.iter_mut().zip(foreground) {
        *channel = source + ((u16::from(*channel) * inverse + 127) / 255) as u8;
    }
}

fn round_track(pixels: &mut [[u8; 4]], stride: usize, rect: Rect, color: Rgb) {
    let radius = f64::from(rect.width().min(rect.height())) / 2.0;
    for y in rect.top..rect.bottom {
        let dy = radius - (f64::from((y - rect.top).min(rect.bottom - 1 - y)) + 0.5);
        for x in rect.left..rect.right {
            let dx = radius - (f64::from((x - rect.left).min(rect.right - 1 - x)) + 0.5);
            if dx.max(0.0).powi(2) + dy.max(0.0).powi(2) <= radius * radius {
                pixels[y as usize * stride + x as usize] = [color.2, color.1, color.0, 255];
            }
        }
    }
}

fn ring(
    pixels: &mut [[u8; 4]],
    stride: usize,
    rect: Rect,
    stroke: f64,
    fraction: f64,
    track: Rgb,
    fill: Rgb,
) {
    let outer = f64::from(rect.width().min(rect.height())) / 2.0;
    let inner = outer - stroke;
    let centerline = (inner + outer) / 2.0;
    let cap = outer - centerline;
    let end = std::f64::consts::TAU * fraction;
    let (end_x, end_y) = (end.sin() * centerline, -end.cos() * centerline);
    let center_x = f64::from(rect.left + rect.right) / 2.0;
    let center_y = f64::from(rect.top + rect.bottom) / 2.0;
    for y in rect.top..rect.bottom {
        for x in rect.left..rect.right {
            let dx = f64::from(x) + 0.5 - center_x;
            let dy = f64::from(y) + 0.5 - center_y;
            let distance = dx.hypot(dy);
            let coverage =
                (outer - distance + 0.5).clamp(0.0, 1.0) * (distance - inner + 0.5).clamp(0.0, 1.0);
            if coverage == 0.0 {
                continue;
            }
            let arc = if fraction == 0.0 {
                0.0
            } else if dx.atan2(-dy).rem_euclid(std::f64::consts::TAU) <= end {
                1.0
            } else {
                let tip_distance = dx
                    .hypot(dy + centerline)
                    .min((dx - end_x).hypot(dy - end_y));
                (cap - tip_distance + 0.5).clamp(0.0, 1.0)
            };
            let mix = |track: u8, fill: u8| {
                (f64::from(track) * (1.0 - arc) + f64::from(fill) * arc).round() as u8
            };
            let color = Rgb(
                mix(track.0, fill.0),
                mix(track.1, fill.1),
                mix(track.2, fill.2),
            );
            blend_coverage(
                &mut pixels[y as usize * stride + x as usize],
                color,
                (coverage * 255.0).round() as u8,
            );
        }
    }
}

fn downsample(pixels: &mut [[u8; 4]], stride: usize) {
    for y in 0..pixels.len() / stride / 2 {
        for x in 0..stride / 2 {
            let top = 2 * (y * stride + x);
            let samples = [
                pixels[top],
                pixels[top + 1],
                pixels[top + stride],
                pixels[top + stride + 1],
            ];
            pixels[y * stride + x] = std::array::from_fn(|channel| {
                ((samples
                    .iter()
                    .map(|pixel| u16::from(pixel[channel]))
                    .sum::<u16>()
                    + 2)
                    / 4) as u8
            });
        }
    }
}

fn premultiplied(Rgb(r, g, b): Rgb, opacity: u8) -> [u8; 4] {
    let channel = |value| ((u16::from(value) * u16::from(opacity) + 127) / 255) as u8;
    [channel(b), channel(g), channel(r), opacity]
}

fn widget_font(dc: &Memory, font: &Font, (size, weight): (f32, u16), dpi: u32) -> Option<Object> {
    let create = |family: &str, size: i32| {
        let family = wide(family);
        // SAFETY: The family is null-terminated and lives through the GDI call.
        let font = unsafe {
            CreateFontW(
                -px(size, dpi),
                0,
                0,
                0,
                i32::from(weight),
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                0,
                PCWSTR(family.as_ptr()),
            )
        };
        (!font.is_invalid()).then_some(Object(font.into()))
    };
    if let Some(preferred) = create(&font.widget_family, size as i32) {
        let selection = Selected::new(dc, preferred.0)?;
        let mut name = [0; 64];
        // SAFETY: The mutable buffer is bounded and the font remains selected during the call.
        let length = unsafe { GetTextFaceW(dc.0, Some(&mut name)) }.max(0) as usize;
        drop(selection);
        if length > 0
            && String::from_utf16_lossy(&name[..length.min(name.len())])
                .trim_end_matches('\0')
                .eq_ignore_ascii_case(&font.widget_family)
        {
            return Some(preferred);
        }
    }
    create(&font.fallback, size as i32 - 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::WidgetSize;

    #[test]
    fn placement_caches_positive_and_negative_results_only_for_the_same_inputs() {
        let config = WidgetConfig::default();
        let tokens = Tokens::load().unwrap();
        let variant = tokens.widget.variants(config).next().unwrap();
        let rect = Rect {
            left: 1,
            top: 2,
            right: 3,
            bottom: 4,
        };
        let mut placement = Placement::default();
        assert_eq!(
            placement.resolve(config, None, || Some((variant, rect))),
            Some((variant, rect))
        );
        assert_eq!(
            placement.resolve(config, None, || panic!("duplicate slot search")),
            Some((variant, rect))
        );
        let position = Some(WidgetPosition::Right);
        assert!(placement.resolve(config, position, || None).is_none());
        assert!(
            placement
                .resolve(config, position, || panic!("duplicate failed search"))
                .is_none()
        );
        let next = WidgetConfig {
            adaptive_size: !config.adaptive_size,
            ..config
        };
        assert_eq!(
            placement.resolve(next, position, || Some((variant, rect))),
            Some((variant, rect))
        );
        placement.clear(); // geometry or DPI changed
        assert!(placement.resolve(next, position, || None).is_none());
    }

    #[test]
    fn ring_endpoints_and_clockwise_direction_are_distinct() {
        let track = Rgb(68, 68, 68);
        let fill = Rgb(255, 255, 255);
        let rect = Rect {
            left: 0,
            top: 0,
            right: 32,
            bottom: 32,
        };
        let render = |fraction| {
            let mut pixels = [[0; 4]; 32 * 32];
            ring(&mut pixels, 32, rect, 4.0, fraction, track, fill);
            pixels
        };
        assert!(render(0.0).iter().all(|pixel| pixel[0] != 255));
        assert!(render(1.0).iter().any(|pixel| pixel[0] == 255));
        assert!(render(1.0).iter().all(|pixel| pixel[0] == pixel[3]));
        let quarter = render(0.25);
        assert_eq!(quarter[2 * 32 + 16][0], 255);
        assert_eq!(quarter[16 * 32 + 30][0], 255);
        assert_eq!(quarter[30 * 32 + 16][0], 68);
        assert_eq!(quarter[16 * 32 + 2][0], 68);
    }

    #[test]
    fn ring_edges_keep_fractional_coverage_at_native_dpi() {
        let tokens = Tokens::load().unwrap();
        for (dpi, inner_edge, alpha) in [(96, 33, 130), (120, 41, 32)] {
            let diameter = px(36, dpi);
            let stride = (diameter * SAMPLES) as usize;
            let mut pixels = vec![[0; 4]; stride * diameter as usize];
            let ink = Rgb(255, 255, 255);
            ring(
                &mut pixels,
                stride,
                Rect {
                    left: 0,
                    top: 0,
                    right: diameter,
                    bottom: diameter,
                },
                tokens.widget.ring_stroke * f64::from(dpi) / 96.0,
                1.0,
                ink,
                ink,
            );
            let row = (diameter as usize / 2) * stride;
            assert_eq!(pixels[row + inner_edge - 1], [0; 4]);
            assert_eq!(pixels[row + inner_edge], [alpha; 4]);
            assert_eq!(pixels[row + inner_edge + 1], [255; 4]);
        }
    }

    #[test]
    fn widget_sizes_fit_long_values_in_both_languages() {
        let tokens = Tokens::load().unwrap();
        let dc = Memory(unsafe { CreateCompatibleDC(None) });
        assert!(!dc.0.is_invalid());
        for style in [
            WidgetStyle::DualBar,
            WidgetStyle::DualRing,
            WidgetStyle::Minimal,
            WidgetStyle::Extended,
            WidgetStyle::TrendBar,
        ] {
            let settings = WidgetConfig {
                style,
                size: WidgetSize::Auto,
                allow_style_fallback: false,
                ..Default::default()
            };
            for variant in tokens.widget.variants(settings) {
                for dpi in [96, 120, 144, 168, 192, 240] {
                    let (width, height) =
                        (px(variant.dimensions.0, dpi), px(variant.dimensions.1, dpi));
                    let region = Rect {
                        left: 0,
                        top: 0,
                        right: width,
                        bottom: height,
                    };
                    let layout = Layout::new(variant, &tokens.widget);
                    for locale in [Locale::Russian, Locale::English] {
                        let drawing = Drawing {
                            region,
                            dpi,
                            palette: tokens.themes.dark,
                            limits: [
                                (RemainingPercent::new(100.0), LimitBand::Healthy),
                                (RemainingPercent::new(0.5), LimitBand::Critical),
                            ],
                            connection: Connection::Online,
                            interaction: Interaction::Idle,
                            variant,
                            details: Details {
                                locale,
                                reset_minutes: [Some(23 * 60 + 59), Some(99 * 1440 + 23 * 60)],
                                trends: [TrendDirection::Accelerating, TrendDirection::Reset],
                            },
                        };
                        let stride = (width * SAMPLES) as usize;
                        let mut pixels = vec![[0; 4]; stride * height as usize];
                        assert!(
                            paint_text(
                                &dc,
                                dc.0,
                                drawing,
                                &layout,
                                &tokens.widget,
                                &tokens.font,
                                &mut pixels
                            )
                            .is_some(),
                            "{style:?}, {:?}, {locale:?}, {dpi} DPI",
                            variant.size
                        );
                        for row in &layout.rows {
                            for field in [row.label, row.value] {
                                let ink = (px(field.top, dpi)..px(field.bottom, dpi)).any(|y| {
                                    (px(field.left, dpi)..px(field.right, dpi))
                                        .any(|x| pixels[y as usize * stride + x as usize][3] > 0)
                                });
                                assert!(ink);
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn extended_countdown_uses_compact_time_and_unknown_status() {
        assert_eq!(
            reset_text(Some(135), Locale::Russian, Connection::Online),
            "2ч 15м"
        );
        assert_eq!(
            reset_text(Some(3 * 1440 + 8 * 60), Locale::English, Connection::Online),
            "3d 8h"
        );
        assert_eq!(reset_text(None, Locale::Russian, Connection::Online), "—");
        assert_eq!(
            reset_text(None, Locale::English, Connection::Offline),
            "— off"
        );
    }

    #[test]
    fn empty_layout_retries_do_not_extend_the_grace_period() {
        let now = Instant::now();
        let mut deadline = None;
        assert!(layout_grace_active(&mut deadline, now));
        assert!(layout_grace_active(
            &mut deadline,
            now + Duration::from_millis(150)
        ));
        assert!(!layout_grace_active(&mut deadline, now + LAYOUT_GRACE));
        assert_eq!(deadline, Some(now + LAYOUT_GRACE));
    }

    #[test]
    fn widget_palette_preserves_contrast_on_the_sampled_taskbar() {
        let tokens = Tokens::load().unwrap();
        let themes = &tokens.themes;
        let light = [Rgb(243, 243, 243); 5];
        let dark = [Rgb(32, 32, 32); 5];
        for band in [
            LimitBand::Healthy,
            LimitBand::Warning,
            LimitBand::Critical,
            LimitBand::Exhausted,
            LimitBand::Unknown,
        ] {
            let mut drawing = Drawing {
                region: Rect {
                    left: 0,
                    top: 0,
                    right: 124,
                    bottom: 40,
                },
                dpi: 96,
                palette: themes.light,
                limits: [(None, band); 2],
                connection: Connection::Online,
                interaction: Interaction::Idle,
                variant: tokens
                    .widget
                    .variants(WidgetConfig::default())
                    .next()
                    .unwrap(),
                details: Details::default(),
            };
            assert_eq!(
                readable_palette(drawing, dark, Some(themes.dark)),
                Some(themes.dark)
            );
            assert_eq!(
                readable_palette(drawing, light, Some(themes.dark)),
                Some(themes.light)
            );
            drawing.palette = themes.dark;
            assert_eq!(
                readable_palette(drawing, light, Some(themes.light)),
                Some(themes.light)
            );
            assert_eq!(
                readable_palette(drawing, dark, Some(themes.light)),
                Some(themes.dark)
            );
            let mut mixed = light;
            mixed[0] = dark[0];
            assert!(readable_palette(drawing, mixed, Some(themes.light)).is_none());
            drawing.palette.text = Rgb(1, 2, 3);
            assert!(readable_palette(drawing, dark, None).is_none());
        }
    }

    #[test]
    fn hover_waits_and_allows_crossing_to_the_popup() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let waiting = Hover::Idle.advance(start, true, false);
        assert_eq!(waiting.advance(at(199), true, false), waiting);
        assert_eq!(waiting.advance(at(199), false, false), Hover::Idle);
        let open = waiting.advance(at(200), true, false);
        assert!(open.is_open());
        let crossing_gap = open.advance(at(300), false, false);
        assert_eq!(crossing_gap.advance(at(450), false, true), open);
        assert_eq!(crossing_gap.advance(at(550), false, false), Hover::Idle);
        assert_eq!(Hover::Blocked.advance(at(550), true, false), Hover::Blocked);
        assert_eq!(Hover::Blocked.advance(at(550), false, false), Hover::Idle);
    }

    #[test]
    fn downsampling_preserves_transparency_and_antialiases_edges() {
        let ink = [245, 245, 245, 255];
        let clear = [0; 4];
        let mut pixels = [
            clear, ink, ink, ink, clear, clear, ink, ink, clear, clear, ink, ink, clear, clear,
            ink, ink,
        ];
        downsample(&mut pixels, 4);
        assert_eq!(pixels[0], [61, 61, 61, 64]);
        assert_eq!(pixels[1], ink);
        assert_eq!(pixels[4], clear);
        assert_eq!(pixels[5], ink);
    }

    #[test]
    fn glyph_mask_blends_themed_ink_without_colored_fringes() {
        let base = [25, 25, 25, 64];
        let mut light_ink = base;
        let mut dark_ink = base;
        let color = Rgb(200, 100, 50);
        blend_mask(&mut light_ink, [255, 129, 0, 0], color, false);
        blend_mask(&mut dark_ink, [0, 126, 255, 0], color, true);
        assert_eq!(light_ink, [37, 62, 112, 160]);
        assert_eq!(dark_ink, light_ink);
        blend_mask(&mut light_ink, [0; 4], color, false);
        assert_eq!(light_ink, dark_ink);
    }

    #[test]
    fn dual_bar_percentages_fit_at_supported_dpi() {
        let tokens = Tokens::load().unwrap();
        // SAFETY: The font and DC used by this layout probe are private to this thread.
        unsafe {
            let dc = Memory(CreateCompatibleDC(None));
            assert!(!dc.0.is_invalid());
            for dpi in [96, 120, 144, 192] {
                let font = widget_font(&dc, &tokens.font, tokens.font.widget_value, dpi).unwrap();
                let _font = Selected::new(&dc, font.0).unwrap();
                let mut name = [0; 64];
                assert!(GetTextFaceW(dc.0, Some(&mut name)) > 0);
                let face = String::from_utf16_lossy(&name);
                let face = face.trim_end_matches('\0');
                assert!(face == tokens.font.widget_family || face == tokens.font.fallback);
                let mut logical = LOGFONTW::default();
                let bytes = size_of::<LOGFONTW>() as i32;
                assert_eq!(
                    GetObjectW(font.0, bytes, Some((&raw mut logical).cast())),
                    bytes
                );
                assert_eq!(logical.lfQuality, CLEARTYPE_QUALITY);
                assert_eq!(logical.lfWeight, 400);
                let size = if face == tokens.font.widget_family {
                    13
                } else {
                    12
                };
                assert_eq!(logical.lfHeight, -px(size, dpi));
                for label in ["100%", "<1%"] {
                    let mut extent = SIZE::default();
                    let text: Vec<_> = label.encode_utf16().collect();
                    assert!(GetTextExtentPoint32W(dc.0, &text, &mut extent).as_bool());
                    assert!(
                        extent.cx <= px(118, dpi) - px(84, dpi),
                        "{label} exceeds the value box at {dpi} DPI"
                    );
                }
            }
        }
    }

    #[test]
    fn widget_text_stays_in_the_four_fields_of_the_strided_surface() {
        let tokens = Tokens::load().unwrap();
        // SAFETY: This offscreen DC and its temporary bitmap belong to the test thread.
        let dc = Memory(unsafe { CreateCompatibleDC(None) });
        assert!(!dc.0.is_invalid());
        let (width, height) = tokens.widget.dual_bar_size();
        let stride = (width * SAMPLES) as usize;
        for palette in [tokens.themes.dark, tokens.themes.light] {
            let mut pixels = vec![[0; 4]; stride * height as usize];
            let drawing = Drawing {
                region: Rect {
                    left: 0,
                    top: 0,
                    right: width,
                    bottom: height,
                },
                dpi: 96,
                palette,
                limits: [
                    (RemainingPercent::new(100.0), LimitBand::Healthy),
                    (RemainingPercent::new(0.5), LimitBand::Critical),
                ],
                connection: Connection::Online,
                interaction: Interaction::Idle,
                variant: tokens
                    .widget
                    .variants(WidgetConfig::default())
                    .next()
                    .unwrap(),
                details: Details::default(),
            };
            paint_text(
                &dc,
                dc.0,
                drawing,
                &Layout::new(drawing.variant, &tokens.widget),
                &tokens.widget,
                &tokens.font,
                &mut pixels,
            )
            .unwrap();
            let mut visible = [false; 4];
            for (y, row) in pixels.chunks_exact(stride).enumerate() {
                for (x, _) in row.iter().enumerate().filter(|(_, pixel)| pixel[3] > 0) {
                    let index = if (4..18).contains(&y) {
                        0
                    } else {
                        assert!((22..36).contains(&y));
                        2
                    };
                    let field = if (6..24).contains(&x) {
                        0
                    } else {
                        assert!((84..118).contains(&x));
                        1
                    };
                    visible[index + field] = true;
                }
            }
            assert_eq!(visible, [true; 4]);
        }
    }

    #[test]
    fn rounded_track_covers_the_full_nominal_width_and_height() {
        let mut pixels = [[0; 4]; 104 * 12];
        let track = Rect {
            left: 0,
            top: 0,
            right: 104,
            bottom: 12,
        };
        round_track(&mut pixels, 104, track, Rgb(69, 69, 69));
        round_track(
            &mut pixels,
            104,
            Rect { right: 60, ..track },
            Rgb(84, 199, 139),
        );
        downsample(&mut pixels, 104);
        let center = &pixels[2 * 104..2 * 104 + 52];
        assert!(
            center[..30]
                .iter()
                .all(|pixel| *pixel == [139, 199, 84, 255])
        );
        assert!(center[30..].iter().all(|pixel| *pixel == [69, 69, 69, 255]));
        assert!((0..6).all(|y| pixels[y * 104 + 46] == [69, 69, 69, 255]));
        assert_eq!(pixels[0][3], 0);
    }

    #[test]
    fn interaction_uses_the_configured_alpha_and_half_open_widget_bounds() {
        let widget = Tokens::load().unwrap().widget;
        let view = Rect {
            left: -100,
            top: 5,
            right: 24,
            bottom: 45,
        };
        let state = Interaction::at(view, -100, 5, false);
        assert_eq!(state, Interaction::Hover);
        assert_eq!(
            premultiplied(Rgb(245, 245, 245), state.opacity(&widget)),
            [14, 14, 14, 15]
        );
        assert_eq!(Interaction::at(view, 23, 44, true).opacity(&widget), 26);
        assert_eq!(Interaction::at(view, 24, 44, true), Interaction::Idle);
    }

    #[test]
    fn builds_a_click_through_layered_surface_without_showing_a_window() {
        // SAFETY: The temporary window and associated GDI resources belong to this test thread.
        unsafe {
            let style = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
            let window = Window(
                CreateWindowExW(
                    style,
                    w!("STATIC"),
                    w!("Dual Bar test"),
                    WS_POPUP,
                    0,
                    0,
                    0,
                    0,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap(),
            );
            let tokens = Tokens::load().unwrap();
            for dpi in [96, 120, 144, 192] {
                let (width, height) = tokens.widget.dual_bar_size();
                let size = (px(width, dpi), px(height, dpi));
                let drawing = Drawing {
                    region: Rect {
                        left: 0,
                        top: 0,
                        right: size.0,
                        bottom: size.1,
                    },
                    dpi,
                    palette: tokens.themes.dark,
                    limits: [
                        (RemainingPercent::new(100.0), LimitBand::Healthy),
                        (None, LimitBand::Unknown),
                    ],
                    connection: Connection::Online,
                    interaction: Interaction::Hover,
                    variant: tokens
                        .widget
                        .variants(WidgetConfig::default())
                        .next()
                        .unwrap(),
                    details: Details::default(),
                };
                let updated = Drawing {
                    limits: [
                        (RemainingPercent::new(50.0), LimitBand::Healthy),
                        (None, LimitBand::Unknown),
                    ],
                    interaction: Interaction::Pressed,
                    ..drawing
                };
                assert!(drawing != updated && drawing.same_surface(updated));
                assert!(!drawing.same_surface(Drawing {
                    dpi: dpi + 1,
                    ..updated
                }));
                assert_eq!(
                    paint(window.0, &tokens.widget, &tokens.font, drawing),
                    Some(())
                );
                let mut bounds = RECT::default();
                GetWindowRect(window.0, &mut bounds).unwrap();
                assert_eq!(
                    (bounds.right - bounds.left, bounds.bottom - bounds.top),
                    size
                );
                assert!(!IsWindowVisible(window.0).as_bool());
                assert_eq!(
                    (GetWindowLongPtrW(window.0, GWL_EXSTYLE) as u32) & style.0,
                    style.0
                );
            }
        }
    }

    #[test]
    #[ignore = "requires a visible Windows 11 taskbar and an available Dual Bar position"]
    fn installed_widget_keeps_right_click_during_layout_recheck() {
        use super::super::{WIDGET_CONTEXT_MENU, mouse_menu::handle_button};

        let tokens = Tokens::load().unwrap();
        use crate::platform::taskbar::{ScanRequest, Scanner};
        use std::sync::mpsc::TryRecvError;
        let scanner = Scanner::start().unwrap();
        assert!(scanner.request(ScanRequest {
            generation: 0,
            discover: true,
            secondary: false
        }));
        let deadline = Instant::now() + Duration::from_secs(2);
        let (started, geometry) = loop {
            match scanner.result() {
                Ok(scan) => {
                    break (
                        scan.started,
                        scan.displays
                            .into_iter()
                            .find(|item| item.display.primary)
                            .unwrap()
                            .geometry
                            .unwrap(),
                    );
                }
                Err(TryRecvError::Empty) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                _ => panic!("no verified taskbar layout"),
            }
        };
        let mut overlay = Overlay::new(HWND::default(), None, &geometry).unwrap();
        assert!(overlay.belongs_to(geometry.taskbar.hwnd()));
        let region = [
            None,
            Some(WidgetPosition::Left),
            Some(WidgetPosition::Right),
        ]
        .into_iter()
        .find_map(|position| {
            place_widget(
                tokens.widget.dual_bar_size(),
                geometry.dpi,
                geometry.bar,
                geometry.group,
                geometry.tray,
                &geometry.occupied,
                position,
            )
        })
        .expect("a free Dual Bar position");
        let drawing = Drawing {
            region,
            dpi: geometry.dpi,
            palette: tokens.themes.dark,
            limits: [(None, LimitBand::Unknown); 2],
            connection: Connection::Online,
            interaction: Interaction::Hover,
            variant: tokens
                .widget
                .variants(WidgetConfig::default())
                .next()
                .unwrap(),
            details: Details::default(),
        };
        assert_eq!(
            paint(overlay.window.0, &tokens.widget, &tokens.font, drawing),
            Some(())
        );
        // SAFETY: Only the test's own overlay is shown. No desktop inputs are injected.
        // The hook posts its test result to this thread because the owner is null.
        unsafe {
            let _ = ShowWindow(overlay.window.0, SW_SHOWNOACTIVATE);
        }
        overlay.drawing = Some(drawing);
        overlay.update_geometry(started, Some(geometry));
        assert!(
            overlay.restore_above_taskbar(true),
            "verified taskbar Z-order placement"
        );
        overlay.update_menu_target();
        let center = POINT {
            x: (region.left + region.right) / 2,
            y: (region.top + region.bottom) / 2,
        };
        let assert_posted = || {
            let mut msg = MSG::default();
            // SAFETY: The queue belongs to this thread. Only the test command is removed.
            assert!(
                unsafe {
                    PeekMessageW(
                        &mut msg,
                        None,
                        WIDGET_CONTEXT_MENU,
                        WIDGET_CONTEXT_MENU,
                        PM_REMOVE,
                    )
                }
                .as_bool()
            );
            assert_eq!(
                (msg.wParam.0 as i32, msg.lParam.0 as i32),
                (center.x, center.y)
            );
        };

        assert!(handle_button(WM_RBUTTONDOWN, center));
        overlay.taskbar_changed(false);
        assert!(handle_button(WM_RBUTTONUP, center));
        assert_posted();

        // A press begun while valid still opens a menu, but at the tray
        // anchor (never at a stale widget point) if its lease expires.
        assert!(handle_button(WM_RBUTTONDOWN, center));
        overlay.geometry.as_mut().unwrap().0 = Instant::now() - MAX_AGE;
        assert!(overlay.anchor().is_none());
        overlay.update_menu_target();
        assert!(handle_button(WM_RBUTTONUP, center));
        let mut fallback = MSG::default();
        // SAFETY: only the test's own thread message is read.
        assert!(
            unsafe {
                PeekMessageW(
                    &mut fallback,
                    None,
                    super::super::SHOW_CONTEXT_MENU,
                    super::super::SHOW_CONTEXT_MENU,
                    PM_REMOVE,
                )
            }
            .as_bool()
        );
        assert_eq!(
            (fallback.wParam.0 as i32, fallback.lParam.0 as i32),
            (-1, -1)
        );
        assert!(!handle_button(WM_RBUTTONDOWN, center));
        assert!(!handle_button(WM_RBUTTONUP, center));
        assert!(!MouseMenu::has_target_at(HWND::default(), center));

        overlay.geometry.as_mut().unwrap().0 = Instant::now();

        overlay.geometry.as_mut().unwrap().1.bar.left += 1;
        overlay.update_menu_target();
        assert!(!handle_button(WM_RBUTTONDOWN, center));
        overlay.hide();
        assert!(!MouseMenu::has_target_at(HWND::default(), center));
    }
}
