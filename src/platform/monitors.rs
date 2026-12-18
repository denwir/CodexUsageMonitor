use std::{
    collections::BTreeMap,
    mem::size_of,
    panic::{AssertUnwindSafe, catch_unwind},
};

use sha2::{Digest, Sha256};
use windows::{
    Win32::{
        Devices::Display::*,
        Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, LPARAM, RECT},
        Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW},
        UI::WindowsAndMessaging::MONITORINFOF_PRIMARY,
    },
    core::BOOL,
};

use super::as_rect;
use crate::ui::Rect;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Display {
    pub source: String,
    pub id: Option<String>,
    pub label: String,
    pub primary: bool,
    pub screen: Rect,
    pub work: Rect,
}

#[derive(Default)]
struct Path {
    source: String,
    target: Option<(String, String)>,
}

pub(super) fn discover() -> Vec<Display> {
    let mut displays: Vec<Display> = Vec::new();
    // SAFETY: EnumDisplayMonitors calls synchronously, using the live local vector as its context.
    let complete = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(monitor),
            LPARAM((&mut displays as *mut Vec<Display>) as isize),
        )
    };
    if !complete.as_bool() {
        return Vec::new();
    }
    bind_paths(&mut displays, active_paths().unwrap_or_default());
    displays.sort_by(|left, right| {
        right
            .primary
            .cmp(&left.primary)
            .then_with(|| left.source.cmp(&right.source))
    });
    displays
}

fn bind_paths(displays: &mut [Display], paths: Vec<Path>) {
    let mut sources: BTreeMap<String, Vec<Option<(String, String)>>> = BTreeMap::new();
    let mut target_counts = BTreeMap::new();
    for path in paths {
        if let Some((id, _)) = &path.target {
            *target_counts.entry(id.clone()).or_insert(0_u32) += 1;
        }
        sources.entry(path.source).or_default().push(path.target);
    }
    let mut source_counts = BTreeMap::new();
    for display in displays.iter() {
        *source_counts.entry(display.source.clone()).or_insert(0_u32) += 1;
    }
    for display in displays {
        if source_counts.get(&display.source) == Some(&1)
            && let Some(entries) = sources.remove(&display.source)
            && let [Some((id, label))] = entries.as_slice()
            && target_counts.get(id) == Some(&1)
        {
            display.id = Some(id.clone());
            if !label.is_empty() {
                display.label.clone_from(label);
            }
        }
    }
}

unsafe extern "system" fn monitor(handle: HMONITOR, _: HDC, _: *mut RECT, context: LPARAM) -> BOOL {
    BOOL::from(
        catch_unwind(AssertUnwindSafe(|| {
            let mut info = MONITORINFOEXW::default();
            info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
            // SAFETY: The synchronous call supplied the live enumerated HMONITOR and vector context.
            unsafe {
                if GetMonitorInfoW(handle, &mut info.monitorInfo).as_bool() {
                    let name = terminated(&info.szDevice);
                    if !name.is_empty() {
                        let records = &mut *(context.0 as *mut Vec<Display>);
                        records.push(Display {
                            source: name.to_ascii_uppercase(),
                            id: None,
                            label: name,
                            primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
                            screen: as_rect(info.monitorInfo.rcMonitor),
                            work: as_rect(info.monitorInfo.rcWork),
                        });
                    }
                }
            }
        }))
        .is_ok(),
    )
}

fn active_paths() -> Option<Vec<Path>> {
    let flags = QDC_ONLY_ACTIVE_PATHS;
    // SAFETY: Writable, correctly sized arrays live through QueryDisplayConfig. Buffer-size
    // races are retried; no caller accesses the unions returned in the mode/path records.
    unsafe {
        for _ in 0..3 {
            let (mut path_count, mut mode_count) = (0, 0);
            if GetDisplayConfigBufferSizes(flags, &mut path_count, &mut mode_count) != ERROR_SUCCESS
                || path_count > 1024
                || mode_count > 4096
            {
                return None;
            }
            if path_count == 0 || mode_count == 0 {
                return Some(Vec::new());
            }
            let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
            let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
            let status = QueryDisplayConfig(
                flags,
                &mut path_count,
                paths.as_mut_ptr(),
                &mut mode_count,
                modes.as_mut_ptr(),
                None,
            );
            if status == ERROR_INSUFFICIENT_BUFFER {
                continue;
            }
            if status != ERROR_SUCCESS {
                return None;
            }
            paths.truncate(path_count as usize);
            return paths.iter().map(path_names).collect();
        }
    }
    None
}

fn path_names(path: &DISPLAYCONFIG_PATH_INFO) -> Option<Path> {
    let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
            size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
            adapterId: path.sourceInfo.adapterId,
            id: path.sourceInfo.id,
        },
        ..Default::default()
    };
    let mut target = DISPLAYCONFIG_TARGET_DEVICE_NAME {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
            size: size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
            adapterId: path.targetInfo.adapterId,
            id: path.targetInfo.id,
        },
        ..Default::default()
    };
    // SAFETY: Both headers are the first field of the writable packet indicated by type and size.
    unsafe {
        if DisplayConfigGetDeviceInfo(&mut source.header) != 0 {
            return None;
        }
        let source = terminated(&source.viewGdiDeviceName).to_ascii_uppercase();
        let target = (path.targetInfo.targetAvailable.as_bool()
            && DisplayConfigGetDeviceInfo(&mut target.header) == 0)
            .then(|| {
                (
                    terminated(&target.monitorDevicePath),
                    terminated(&target.monitorFriendlyDeviceName),
                )
            })
            .filter(|(device, _)| !device.is_empty())
            .map(|(device, label)| {
                (
                    format!("{:x}", Sha256::digest(device.to_lowercase().as_bytes())),
                    label,
                )
            });
        Some(Path { source, target })
    }
}

fn terminated(wide: &[u16]) -> String {
    String::from_utf16_lossy(wide.split(|&unit| unit == 0).next().unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clone_and_duplicate_paths_do_not_claim_an_identity() {
        let rect = Rect {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1080,
        };
        let display = |source: &str| Display {
            source: source.into(),
            id: None,
            label: source.into(),
            primary: false,
            screen: rect,
            work: rect,
        };
        let path = |source: &str, id: &str| Path {
            source: source.into(),
            target: Some((id.into(), "Model".into())),
        };
        let mut displays = [
            display("first"),
            display("clone"),
            display("third"),
            display("fourth"),
        ];
        bind_paths(
            &mut displays,
            vec![
                path("first", "a"),
                path("clone", "b"),
                Path {
                    source: "clone".into(),
                    target: None,
                },
                path("third", "c"),
                path("fourth", "c"),
            ],
        );
        assert_eq!(displays[0].id.as_deref(), Some("a"));
        assert!(displays[1..].iter().all(|d| d.id.is_none()));
    }
}
