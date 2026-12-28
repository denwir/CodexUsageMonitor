//! Pure visibility policy; OS evidence is produced by the Win32 platform.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShellState {
    Accepts,
    Quiet,
    Busy,
    Exclusive,
    App,
    Blocked,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Foreground {
    Regular { covers_monitor: bool },
    Desktop,
    TaskSwitcher,
    VerifiedShell,
    Transition,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Gate {
    Normal,
    Shell,
    Transition,
    Blocked,
}

impl Gate {
    pub(crate) fn fresh(self) -> bool {
        matches!(self, Self::Normal | Self::Shell)
    }

    pub(crate) fn interactive(self) -> bool {
        self == Self::Normal
    }
}

pub(crate) fn after_focus_change(
    state: ShellState,
    foreground: Foreground,
    previous: Gate,
) -> Gate {
    // Start can release focus before Windows clears QUNS_APP. Only lease existing pixels.
    if state == ShellState::App
        && matches!(previous, Gate::Shell | Gate::Transition)
        && matches!(
            foreground,
            Foreground::Transition
                | Foreground::Regular {
                    covers_monitor: false
                }
        )
    {
        return Gate::Transition;
    }
    decide(state, foreground)
}

pub(crate) fn decide(state: ShellState, foreground: Foreground) -> Gate {
    use Foreground::*;
    use Gate::*;
    use ShellState::*;
    match (state, foreground) {
        // Lock, presentation mode and failed shell queries cannot be overridden.
        (ShellState::Blocked | Unknown, _) => Gate::Blocked,
        (Accepts | Quiet, Desktop) => Normal,
        // Start can release focus to the desktop before its App state clears.
        (App, Desktop) => Gate::Shell,
        (Accepts | Quiet | App, TaskSwitcher) => Gate::Shell,
        (
            Accepts | Quiet,
            Regular {
                covers_monitor: false,
            },
        ) => Normal,
        (Accepts | Quiet | Busy | Exclusive | App, VerifiedShell) => Shell,
        (Accepts | Quiet, Foreground::Transition) => Gate::Transition,
        _ => Gate::Blocked,
    }
}

/// A reusable worker resource may fail to initialize during Explorer startup.
/// None is absence, never a cached permanent failure. The next request tries again.
pub(crate) struct RetryResource<T>(Option<T>);

impl<T> RetryResource<T> {
    pub(crate) fn new() -> Self {
        Self(None)
    }

    pub(crate) fn get_or_try_init(&mut self, init: impl FnOnce() -> Option<T>) -> Option<&T> {
        if self.0.is_none() {
            self.0 = init();
        }
        self.0.as_ref()
    }

    pub(crate) fn invalidate(&mut self) {
        self.0 = None;
    }
}

/// QueryFullProcessImageNameW returns a Win32 path. Compare only exact protected
/// SystemApps package paths rooted in the operating system's Windows directory.
/// A similarly named EXE in a user directory is not shell evidence.
pub(crate) fn trusted_shell_image(windows_dir: &str, image: &str) -> bool {
    let root = windows_dir.trim_end_matches('\\');
    if root.is_empty()
        || !image
            .get(..root.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(root))
    {
        return false;
    }
    let Some(relative) = image.get(root.len()..) else {
        return false;
    };
    [
        r"\SystemApps\Microsoft.Windows.StartMenuExperienceHost_cw5n1h2txyewy\StartMenuExperienceHost.exe",
        r"\SystemApps\MicrosoftWindows.Client.CBS_cw5n1h2txyewy\SearchHost.exe",
        r"\SystemApps\Microsoft.Windows.Search_cw5n1h2txyewy\SearchApp.exe",
    ].iter().any(|expected| relative.eq_ignore_ascii_case(expected))
}

pub(crate) fn accept_snapshot(measured: Gate, live: Gate) -> bool {
    measured == live && live.fresh()
}

pub(crate) fn verified_layout(same_taskbar: bool, measured_dpi: u32, live_dpi: u32) -> bool {
    same_taskbar && measured_dpi != 0 && measured_dpi == live_dpi
}

pub(crate) fn can_reuse_lease(drawn: bool, live: bool, young: bool, within_grace: bool) -> bool {
    drawn && live && young && within_grace
}

/// A fresh normal layout may rebuild an old frame that Explorer hid or moved,
/// without changing configuration. Shell/transition leases cannot repaint it.
pub(crate) fn recover_hidden_frame(gate: Gate, window_drawn_at: bool) -> bool {
    gate == Gate::Normal && !window_drawn_at
}

pub(crate) fn retain_shell_visual(gate: Gate, drawn: bool, layout_dirty: bool) -> bool {
    gate == Gate::Shell && drawn && !layout_dirty
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Insertion {
    BandHead,
    AfterPreceding,
}

pub(crate) fn insertion(bar_topmost: bool, preceding_topmost: Option<bool>) -> Insertion {
    if preceding_topmost == Some(bar_topmost) {
        Insertion::AfterPreceding
    } else {
        Insertion::BandHead
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn transient_cache_or_condition_initialization_failure_retries_next_request() {
        // Model the extra fallible cache/condition constructors. A failed
        // first call must not poison successful subsequent scans.
        for fail_stage in [0, 1] {
            let mut attempts = 0;
            let mut cache = RetryResource::new();
            for attempt in 0..3 {
                let resource = cache.get_or_try_init(|| {
                    attempts += 1;
                    let prepare = |stage| (attempt != 0 || stage != fail_stage).then_some(stage);
                    Some((prepare(0)?, prepare(1)?))
                });
                assert_eq!(resource.copied(), (attempt != 0).then_some((0, 1)));
            }
            assert_eq!(attempts, 2);
            // After a later COM read failure, discard the query context. No
            // stale resource may be published on the following request.
            cache.invalidate();
            assert!(cache.get_or_try_init(|| None).is_none());
            assert_eq!(cache.get_or_try_init(|| Some((2, 3))), Some(&(2, 3)));
        }
    }

    #[test]
    fn hidden_frame_is_recoverable_for_an_identical_fresh_normal_layout_only() {
        assert!(recover_hidden_frame(Gate::Normal, false));
        assert!(!recover_hidden_frame(Gate::Normal, true));
        for gate in [Gate::Shell, Gate::Transition, Gate::Blocked] {
            assert!(!recover_hidden_frame(gate, false));
            assert!(!recover_hidden_frame(gate, true));
        }
    }

    #[test]
    fn task_switcher_keeps_the_visual_without_enabling_input() {
        use ShellState::*;
        for state in [Accepts, Quiet, App] {
            assert_eq!(decide(state, Foreground::TaskSwitcher), Gate::Shell);
            assert!(!decide(state, Foreground::TaskSwitcher).interactive());
        }
        for state in [Busy, Exclusive, Blocked, Unknown] {
            assert_eq!(decide(state, Foreground::TaskSwitcher), Gate::Blocked);
        }
    }

    #[test]
    fn start_to_window_keeps_only_a_noninteractive_transition() {
        use ShellState::*;
        let window = Foreground::Regular {
            covers_monitor: false,
        };
        for previous in [Gate::Shell, Gate::Transition] {
            for focus in [Foreground::Transition, window] {
                let gate = after_focus_change(App, focus, previous);
                assert_eq!(gate, Gate::Transition);
                assert!(!gate.fresh() && !gate.interactive());
            }
            assert_eq!(after_focus_change(Accepts, window, previous), Gate::Normal);
            assert_eq!(
                after_focus_change(
                    App,
                    Foreground::Regular {
                        covers_monitor: true
                    },
                    previous
                ),
                Gate::Blocked
            );
            for state in [Busy, Exclusive, Blocked, Unknown] {
                assert_eq!(after_focus_change(state, window, previous), Gate::Blocked);
            }
        }
        assert_eq!(after_focus_change(App, window, Gate::Normal), Gate::Blocked);
    }

    #[test]
    fn desktop_focus_preserves_interaction_only_in_normal_notification_states() {
        use ShellState::*;
        for state in [Accepts, Quiet] {
            assert_eq!(decide(state, Foreground::Desktop), Gate::Normal);
            assert_eq!(
                decide(
                    state,
                    Foreground::Regular {
                        covers_monitor: true
                    }
                ),
                Gate::Blocked
            );
        }
        assert_eq!(decide(App, Foreground::Desktop), Gate::Shell);
        assert!(!decide(App, Foreground::Desktop).interactive());
        for state in [Busy, Exclusive, Blocked, Unknown] {
            assert_eq!(decide(state, Foreground::Desktop), Gate::Blocked);
        }
    }

    #[test]
    fn shell_exception_does_not_disable_fullscreen_or_presentation_safety() {
        for state in [
            ShellState::Accepts,
            ShellState::Quiet,
            ShellState::Busy,
            ShellState::Exclusive,
            ShellState::App,
        ] {
            assert_eq!(decide(state, Foreground::VerifiedShell), Gate::Shell);
            assert!(
                !decide(
                    state,
                    Foreground::Regular {
                        covers_monitor: true
                    }
                )
                .fresh()
            );
        }
        for state in [ShellState::Blocked, ShellState::Unknown] {
            assert_eq!(decide(state, Foreground::VerifiedShell), Gate::Blocked);
        }
        assert_eq!(
            decide(ShellState::Accepts, Foreground::Transition),
            Gate::Transition
        );
        assert_eq!(
            decide(ShellState::Busy, Foreground::Transition),
            Gate::Blocked
        );
        assert!(!Gate::Transition.fresh());
        assert!(!Gate::Shell.interactive());
        assert!(Gate::Normal.interactive());
        assert_eq!(
            decide(
                ShellState::Accepts,
                Foreground::Regular {
                    covers_monitor: false
                }
            ),
            Gate::Normal
        );
        assert_eq!(
            decide(
                ShellState::App,
                Foreground::Regular {
                    covers_monitor: false
                }
            ),
            Gate::Blocked
        );
    }

    #[test]
    fn reuse_requires_a_live_drawn_unexpired_slot_and_bounded_grace() {
        assert!(can_reuse_lease(true, true, true, true));
        assert!(accept_snapshot(Gate::Normal, Gate::Normal));
        assert!(accept_snapshot(Gate::Shell, Gate::Shell));
        assert!(!accept_snapshot(Gate::Normal, Gate::Shell));
        assert!(!accept_snapshot(Gate::Shell, Gate::Normal));
        assert!(!accept_snapshot(Gate::Transition, Gate::Transition));
        assert!(!accept_snapshot(Gate::Normal, Gate::Blocked));
        // Explorer PID/HWND or monitor bounds changed; mixed-DPI migration.
        assert!(!verified_layout(false, 96, 96));
        assert!(!verified_layout(true, 96, 144));
        assert!(!verified_layout(true, 0, 0));
        assert!(verified_layout(true, 144, 144));
        for inputs in [
            (false, true, true, true),
            (true, false, true, true),
            (true, true, false, true),
            (true, true, true, false),
        ] {
            assert!(!can_reuse_lease(inputs.0, inputs.1, inputs.2, inputs.3));
        }
        // A non-topmost bar following the last topmost window must never
        // promote the widget into that band's foreground.
        assert_eq!(insertion(false, Some(true)), Insertion::BandHead);
        assert_eq!(insertion(true, None), Insertion::BandHead);
        assert_eq!(insertion(false, Some(false)), Insertion::AfterPreceding);
        assert_eq!(insertion(true, Some(true)), Insertion::AfterPreceding);
    }

    #[test]
    fn retaining_a_shell_visual_requires_a_verified_gate_and_clean_existing_layout() {
        assert!(retain_shell_visual(Gate::Shell, true, false));
        for gate in [Gate::Normal, Gate::Transition, Gate::Blocked] {
            assert!(!retain_shell_visual(gate, true, false));
        }
        assert!(!retain_shell_visual(Gate::Shell, false, false));
        assert!(!retain_shell_visual(Gate::Shell, true, true));
    }

    #[test]
    fn only_exact_start_and_search_systemapps_paths_are_recognized() {
        let root = r"C:\Windows";
        for image in [
            r"C:\Windows\SystemApps\Microsoft.Windows.StartMenuExperienceHost_cw5n1h2txyewy\StartMenuExperienceHost.exe",
            r"c:\windows\systemapps\MicrosoftWindows.Client.CBS_cw5n1h2txyewy\SearchHost.exe",
            r"C:\Windows\SystemApps\Microsoft.Windows.Search_cw5n1h2txyewy\SearchApp.exe",
        ] {
            assert!(trusted_shell_image(root, image));
        }
        for image in [
            r"C:\Users\Test\StartMenuExperienceHost.exe",
            r"C:\Windows.old\SystemApps\Microsoft.Windows.StartMenuExperienceHost_cw5n1h2txyewy\StartMenuExperienceHost.exe",
            r"C:\Windows\SystemApps\MicrosoftWindows.Client.CBS_cw5n1h2txyewy\SearchHost.exe.bad",
            r"C:\Windows\SystemApps\MicrosoftWindows.Client.CBS_fake\SearchHost.exe",
            r"C:\Windows\SystemApps\..\SearchHost.exe",
        ] {
            assert!(!trusted_shell_image(root, image));
        }
    }
}
