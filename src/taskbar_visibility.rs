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

pub(crate) fn decide(state: ShellState, foreground: Foreground) -> Gate {
    use Foreground::*;
    use Gate::*;
    use ShellState::*;
    match (state, foreground) {
        // Lock, presentation mode and failed shell queries cannot be overridden.
        (ShellState::Blocked | Unknown, _) => Gate::Blocked,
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
