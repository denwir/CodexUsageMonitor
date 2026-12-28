use std::{
    collections::BTreeMap,
    sync::mpsc::TryRecvError,
    time::{Duration, Instant},
};

use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor};

use super::{
    monitors::Display,
    taskbar::{Hook, MonitorScan, ScanRequest, Scanner, trace},
    widget::{Details, Overlay},
};
use crate::{
    config::{Mode, MonitorMode, UiConfig},
    domain::{
        state::Connection,
        usage::{LimitBand, RemainingPercent},
    },
    taskbar_visibility::accept_snapshot,
    ui::{Rect, ResolvedTheme, Tokens},
};

const DEBOUNCE: Duration = Duration::from_millis(150);
const GEOMETRY_INTERVAL: Duration = Duration::from_millis(600);
// A stable layout is still periodically remeasured, including XAML peers that might
// not raise a WinEvent. Never change the hard deadline for input/visual freshness.
const STABLE_INTERVAL: Duration = Duration::from_millis(900);
const FAST_SCAN: Duration = Duration::from_millis(120);
const TOPOLOGY_INTERVAL: Duration = Duration::from_secs(15);
const RECOVERY_INTERVAL: Duration = Duration::from_millis(60);
const RECOVERY_WINDOW: Duration = Duration::from_secs(5);

fn recovery_scan(now: Instant, until: Instant) -> Option<Instant> {
    let next = now + RECOVERY_INTERVAL;
    (next < until).then_some(next)
}

fn allow_backoff(
    observed: bool,
    uninterrupted: bool,
    same_layout: bool,
    rendered_current: bool,
    latency: Duration,
) -> bool {
    observed && uninterrupted && same_layout && rendered_current && latency <= FAST_SCAN
}

pub(super) struct WidgetFrame {
    pub appearance: ResolvedTheme,
    pub limits: [(Option<RemainingPercent>, LimitBand); 2],
    pub connection: Connection,
    pub details: Details,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct MonitorInfo {
    pub display: Display,
    pub dpi: Option<u32>,
}

pub(super) struct Manager {
    owner: HWND,
    scanner: Scanner,
    hooks: Option<[Hook; 2]>,
    pending: bool,
    undisturbed: bool,
    generation: u64,
    next_scan: Instant,
    next_topology: Instant,
    recover_until: Option<Instant>,
    has_scan: bool,
    displays: Vec<MonitorScan>,
    overlays: BTreeMap<String, Overlay>,
    last_motion: Option<(usize, usize, Rect)>,
}

impl Manager {
    pub fn new(owner: HWND) -> Option<Self> {
        let now = Instant::now();
        Some(Self {
            owner,
            scanner: Scanner::start()?,
            hooks: Hook::install(),
            pending: false,
            undisturbed: false,
            generation: 0,
            next_scan: now,
            next_topology: now,
            recover_until: None,
            has_scan: false,
            displays: Vec::new(),
            overlays: BTreeMap::new(),
            last_motion: None,
        })
    }

    pub fn invalidate(&mut self) {
        self.last_motion = None;
        self.undisturbed = false;
        self.generation = self.generation.wrapping_add(1);
        self.next_scan = Instant::now() + DEBOUNCE;
        self.next_topology = self.next_scan;
        self.recover_until = None;
        self.displays.clear();
        self.has_scan = false;
        for overlay in self.overlays.values_mut() {
            overlay.invalidate();
        }
    }

    pub fn taskbar_changed(&mut self, handle: usize, moved_child: HWND, reordered: bool) {
        // SetWindowPos may emit LOCATIONCHANGE without moving. Repeated notifications
        // must not starve the first scan, before an overlay footprint exists.
        let motion = (!reordered && !moved_child.is_invalid())
            .then(|| {
                // SAFETY: Read only a live child's root and bounds; no HWND is retained.
                (unsafe { GetAncestor(moved_child, GA_ROOT) }.0 as usize == handle)
                    .then(|| super::taskbar::window_rect(moved_child))
                    .flatten()
                    .map(|bounds| (handle, moved_child.0 as usize, bounds))
            })
            .flatten();
        if repeated_motion(&mut self.last_motion, motion) {
            return;
        }
        for item in &self.displays {
            if item
                .geometry
                .as_ref()
                .is_some_and(|geometry| geometry.taskbar.handle == handle)
                && let Some(overlay) = self.overlays.get_mut(&item.display.source)
            {
                // Native child movement outside a verified footprint cannot obscure it.
                // Periodic UI Automation scans still reconcile the full taskbar layout.
                if !reordered && overlay.child_moved_outside(moved_child) {
                    return;
                }
                overlay.taskbar_changed(reordered);
            }
        }
        self.undisturbed = false;
        if !reordered {
            self.generation = self.generation.wrapping_add(1);
        }
        let delay = if reordered { Duration::ZERO } else { DEBOUNCE };
        self.next_scan = self.next_scan.min(Instant::now() + delay);
    }

    pub fn foreground_changed(&mut self) {
        self.undisturbed = false;
        let now = Instant::now();
        for overlay in self.overlays.values_mut() {
            overlay.foreground_changed();
        }
        // Explorer can take several seconds to expose its taskbar after Start closes.
        self.recover_until = Some(now + RECOVERY_WINDOW);
        self.next_scan = now;
    }

    pub fn configure(&mut self, ui: &UiConfig) {
        self.undisturbed = false;
        self.overlays.retain(|source, _| {
            ui.mode == Mode::Auto
                && self.displays.iter().any(|item| {
                    item.display.source == *source
                        && ui
                            .monitors
                            .widget_for(item.display.id.as_deref(), item.display.primary, ui)
                            .is_some()
                })
        });
        self.next_scan = self.next_scan.min(Instant::now());
    }

    pub fn update(&mut self, ui: &UiConfig) -> bool {
        let now = Instant::now();
        let mut changed = false;
        match self.scanner.result() {
            Ok(mut scan) => {
                self.pending = false;
                if scan.generation == self.generation {
                    // A changed shell gate may invalidate the measured layout.
                    // Never publish a snapshot crossing that transition.
                    for item in &mut scan.displays {
                        if let Some(geometry) = &mut item.geometry {
                            let gate = geometry.live_gate();
                            if !accept_snapshot(geometry.gate, gate) {
                                trace("discard-cross-focus-snapshot");
                                item.geometry = None;
                            }
                        }
                    }
                    self.overlays.retain(|source, overlay| {
                        ui.mode == Mode::Auto
                            && scan.displays.iter().any(|item| {
                                item.display.source == *source
                                    && item.geometry.as_ref().is_none_or(|geometry| {
                                        overlay.belongs_to(geometry.taskbar.hwnd())
                                    })
                                    && ui
                                        .monitors
                                        .widget_for(
                                            item.display.id.as_deref(),
                                            item.display.primary,
                                            ui,
                                        )
                                        .is_some()
                                    && self
                                        .displays
                                        .iter()
                                        .any(|previous| previous.display == item.display)
                            })
                    });
                    if ui.mode == Mode::Auto
                        && allow_backoff(
                            self.hooks.is_some(),
                            self.undisturbed && self.recover_until.is_none(),
                            scan.displays == self.displays,
                            self.rendered_layout(ui, &scan.displays),
                            now.saturating_duration_since(scan.started),
                        )
                    {
                        // Only two matching complete snapshots qualify. When hooks are absent,
                        // results are slow, or an event arrived in flight, leave the original
                        // 600 ms fallback (or the earlier event/recovery deadline) intact.
                        self.next_scan = scan.started + STABLE_INTERVAL;
                    }
                    let lost_layout = scan.displays.iter().any(|item| {
                        item.geometry.is_none() && self.overlays.contains_key(&item.display.source)
                    });
                    if !lost_layout {
                        self.recover_until = None;
                    } else if let Some(next) = self
                        .recover_until
                        .and_then(|until| recovery_scan(now, until))
                    {
                        self.next_scan = self.next_scan.min(next);
                    }
                    for item in &scan.displays {
                        if let Some(overlay) = self.overlays.get_mut(&item.display.source) {
                            overlay.update_geometry(scan.started, item.geometry.clone());
                        } else if ui.mode == Mode::Auto
                            && let Some(geometry) = &item.geometry
                            && let Some((_, position)) = ui.monitors.widget_for(
                                item.display.id.as_deref(),
                                item.display.primary,
                                ui,
                            )
                            && let Some(mut overlay) = Overlay::new(self.owner, position, geometry)
                        {
                            overlay.update_geometry(scan.started, item.geometry.clone());
                            self.overlays.insert(item.display.source.clone(), overlay);
                        }
                    }
                    changed = !self.has_scan
                        || !scan
                            .displays
                            .iter()
                            .map(info)
                            .eq(self.displays.iter().map(info));
                    self.displays = scan.displays;
                    self.has_scan = true;
                } else {
                    trace("discard-generation");
                    self.next_scan = self.next_scan.min(now + DEBOUNCE);
                }
            }
            Err(TryRecvError::Disconnected) => {
                self.overlays.clear();
                self.displays.clear();
                return std::mem::take(&mut self.has_scan);
            }
            Err(TryRecvError::Empty) => (),
        }
        if !self.pending && now >= self.next_scan {
            let discover = now >= self.next_topology;
            self.undisturbed = true;
            self.pending = self.scanner.request(ScanRequest {
                generation: self.generation,
                discover,
                secondary: ui.monitors.mode != MonitorMode::Primary,
            });
            if self.pending && discover {
                self.next_topology = now + TOPOLOGY_INTERVAL;
            }
            self.next_scan = now
                + if ui.mode == Mode::Auto {
                    GEOMETRY_INTERVAL
                } else {
                    TOPOLOGY_INTERVAL
                };
        }
        changed
    }

    fn rendered_layout(&self, ui: &UiConfig, next: &[MonitorScan]) -> bool {
        if self.overlays.is_empty() {
            return false;
        }
        next.iter().all(|item| {
            ui.monitors
                .widget_for(item.display.id.as_deref(), item.display.primary, ui)
                .is_none()
                || (self
                    .overlays
                    .get(&item.display.source)
                    .is_some_and(Overlay::rendered_current)
                    && item.geometry.as_ref().is_some_and(|geometry| {
                        geometry.gate == crate::taskbar_visibility::Gate::Normal
                    }))
        })
    }

    pub fn draw(&mut self, tokens: &Tokens, ui: &UiConfig, frame: &WidgetFrame) {
        for item in &self.displays {
            if let Some(overlay) = self.overlays.get_mut(&item.display.source)
                && let Some((config, position)) =
                    ui.monitors
                        .widget_for(item.display.id.as_deref(), item.display.primary, ui)
            {
                overlay.position = position;
                overlay.tick(
                    tokens,
                    frame.appearance,
                    config,
                    frame.limits,
                    frame.connection,
                    frame.details,
                );
            }
        }
    }

    pub fn monitors(&self) -> Option<Vec<MonitorInfo>> {
        self.has_scan
            .then(|| self.displays.iter().map(info).collect())
    }

    pub fn hover_anchor(&self, popup_open: bool) -> Option<Rect> {
        self.overlays
            .values()
            .find_map(|overlay| overlay.hover_anchor(popup_open))
    }

    pub fn anchor_at(&self, point: POINT) -> Option<Rect> {
        self.overlays
            .values()
            .filter_map(Overlay::anchor)
            .find(|rect| rect.contains_point(point.x, point.y))
    }

    pub fn owns_anchor(&self, anchor: Rect) -> bool {
        self.overlays
            .values()
            .filter_map(Overlay::anchor)
            .any(|rect| rect == anchor)
    }

    pub fn dark_at(&self, point: POINT) -> Option<bool> {
        self.overlays
            .values()
            .find(|overlay| {
                overlay
                    .anchor()
                    .is_some_and(|rect| rect.contains_point(point.x, point.y))
            })
            .and_then(Overlay::taskbar_is_dark)
    }

    pub fn id_at(&self, point: POINT) -> Option<&str> {
        self.displays
            .iter()
            .find(|item| {
                self.overlays
                    .get(&item.display.source)
                    .and_then(Overlay::anchor)
                    .is_some_and(|rect| rect.contains_point(point.x, point.y))
            })?
            .display
            .id
            .as_deref()
    }
}

fn repeated_motion(
    last: &mut Option<(usize, usize, Rect)>,
    current: Option<(usize, usize, Rect)>,
) -> bool {
    let repeated = current.is_some() && *last == current;
    *last = current;
    repeated
}

fn info(item: &MonitorScan) -> MonitorInfo {
    MonitorInfo {
        display: item.display.clone(),
        dpi: item.geometry.as_ref().map(|geometry| geometry.dpi),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_native_motion_cannot_starve_startup_scans() {
        let mut last = None;
        let bounds = Rect {
            left: 0,
            top: 10,
            right: 20,
            bottom: 30,
        };
        let motion = Some((1, 2, bounds));
        assert!(!repeated_motion(&mut last, motion));
        for _ in 0..100 {
            assert!(repeated_motion(&mut last, motion));
        }
        assert!(!repeated_motion(
            &mut last,
            Some((
                1,
                2,
                Rect {
                    right: 21,
                    ..bounds
                }
            ))
        ));
        assert!(!repeated_motion(&mut last, motion));
        assert!(!repeated_motion(&mut last, Some((1, 3, bounds))));
        assert!(!repeated_motion(&mut last, Some((4, 3, bounds))));
        assert!(!repeated_motion(&mut last, None));
        assert!(!repeated_motion(&mut last, None));
        assert!(!repeated_motion(&mut last, motion));
    }

    #[test]
    fn backoff_requires_an_unchanged_observed_fast_layout() {
        assert!(allow_backoff(true, true, true, true, FAST_SCAN));
        for (observed, quiet, same, rendered, latency) in [
            (false, true, true, true, FAST_SCAN),
            (true, false, true, true, FAST_SCAN),
            (true, true, false, true, FAST_SCAN),
            // Same geometry can still have no drawable slot or a hidden/expired HWND.
            (true, true, true, false, FAST_SCAN),
            (true, true, true, true, FAST_SCAN + Duration::from_millis(1)),
        ] {
            assert!(!allow_backoff(observed, quiet, same, rendered, latency));
        }
        // Leave headroom for scheduling, receiving a result and input updates.
        assert!(
            STABLE_INTERVAL + FAST_SCAN + Duration::from_millis(120)
                < super::super::widget::MAX_AGE
        );
    }

    #[test]
    fn recovery_retries_after_the_observed_shell_delay_and_expires() {
        let start = Instant::now();
        let until = start + RECOVERY_WINDOW;
        let delayed = start + Duration::from_millis(3500);
        assert_eq!(
            recovery_scan(delayed, until),
            Some(delayed + RECOVERY_INTERVAL)
        );
        assert_eq!(recovery_scan(until - RECOVERY_INTERVAL, until), None);
        assert_eq!(recovery_scan(until, until), None);
    }
}
