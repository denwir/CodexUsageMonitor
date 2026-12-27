use std::{mem::size_of, slice};

use super::{
    Window, colorref,
    widget::{Memory, Object, Selected, dib_section},
};
use crate::ui::{Palette, Rect, Rgb};
use windows::{
    Win32::{Foundation::*, Graphics::Gdi::*, UI::WindowsAndMessaging::*},
    core::w,
};

const SAMPLES: i32 = 8;
const FULL: i32 = SAMPLES * SAMPLES;

fn coverage(x: i32, y: i32, radius: i32) -> i32 {
    if x < 0 || y < 0 {
        return 0;
    }
    if x >= radius || y >= radius {
        return FULL;
    }
    let scale = SAMPLES * 2;
    let dx = (radius - x) * scale;
    let dy = (radius - y) * scale;
    let limit = (radius * scale).pow(2);
    if dx * dx + dy * dy <= limit {
        return FULL;
    }
    if (dx - scale).pow(2) + (dy - scale).pow(2) >= limit {
        return 0;
    }
    (0..SAMPLES)
        .flat_map(|sy| (0..SAMPLES).map(move |sx| (sx, sy)))
        .filter(|&(sx, sy)| (dx - 2 * sx - 1).pow(2) + (dy - 2 * sy - 1).pow(2) <= limit)
        .count() as i32
}

fn pixel(colors: [Rgb; 3], weights: [i32; 3], alpha: i32) -> [u8; 4] {
    let channel = |values: [u8; 3]| {
        let sum: i32 = values
            .into_iter()
            .zip(weights)
            .map(|(v, w)| i32::from(v) * w)
            .sum();
        ((sum + FULL / 2) / FULL) as u8
    };
    let [a, b, c] = colors;
    [
        channel([a.2, b.2, c.2]),
        channel([a.1, b.1, c.1]),
        channel([a.0, b.0, c.0]),
        ((255 * alpha + FULL / 2) / FULL) as u8,
    ]
}

pub(super) fn control(dc: HDC, rect: RECT, radius: i32, stroke: i32, colors: [Rgb; 3]) {
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    let radius = radius.clamp(0, (width.min(height) / 2).max(0));
    let [_, border, fill] = colors;
    // SAFETY: The caller owns the live paint DC. This only uses a stock brush.
    unsafe {
        let brush = HBRUSH(GetStockObject(DC_BRUSH).0);
        SetDCBrushColor(dc, colorref(fill));
        FillRect(dc, &rect, brush);
        if border != fill {
            SetDCBrushColor(dc, colorref(border));
            let mut edge = rect;
            for _ in 0..stroke {
                FrameRect(dc, &edge, brush);
                let _ = InflateRect(&mut edge, -1, -1);
            }
        }
        if radius == 0 {
            return;
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: radius,
                biHeight: -radius,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let tile: Vec<_> = (0..radius)
            .flat_map(|y| {
                (0..radius).map(move |x| {
                    let outer = coverage(x, y, radius);
                    let inner = coverage(x - stroke, y - stroke, radius - stroke);
                    pixel(colors, [FULL - outer, outer - inner, inner], FULL)
                })
            })
            .collect();
        let mut mirrored = Vec::with_capacity(tile.len());
        for bottom in [false, true] {
            for right in [false, true] {
                mirrored.clear();
                for y in 0..radius {
                    for x in 0..radius {
                        let sx = if right { radius - 1 - x } else { x };
                        let sy = if bottom { radius - 1 - y } else { y };
                        mirrored.push(tile[(sy * radius + sx) as usize]);
                    }
                }
                SetDIBitsToDevice(
                    dc,
                    if right {
                        rect.right - radius
                    } else {
                        rect.left
                    },
                    if bottom {
                        rect.bottom - radius
                    } else {
                        rect.top
                    },
                    radius as u32,
                    radius as u32,
                    0,
                    0,
                    0,
                    radius as u32,
                    mirrored.as_ptr().cast(),
                    &info,
                    DIB_RGB_COLORS,
                );
            }
        }
    }
}

fn check_coverage(x: i32, y: i32, size: i32) -> i32 {
    let segments = [((3.5, 7.0), (6.0, 9.5)), ((6.0, 9.5), (10.5, 4.5))];
    let coordinate = |pixel, sample| {
        (f64::from(pixel) + (f64::from(sample) + 0.5) / f64::from(SAMPLES)) * 14.0 / f64::from(size)
    };
    (0..SAMPLES)
        .flat_map(|sy| (0..SAMPLES).map(move |sx| (sx, sy)))
        .filter(|&(sx, sy)| {
            let (x, y) = (coordinate(x, sx), coordinate(y, sy));
            segments.iter().any(|&((ax, ay), (bx, by))| {
                let (dx, dy) = (bx - ax, by - ay);
                let t = (((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
                (x - (ax + t * dx)).powi(2) + (y - (ay + t * dy)).powi(2) <= 1.0
            })
        })
        .count() as i32
}

pub(super) fn check_mark(dc: HDC, bounds: RECT, backing: Rgb, ink: Rgb) {
    let size = bounds.right - bounds.left;
    for y in 0..size {
        for x in 0..size {
            let covered = check_coverage(x, y, size);
            if covered != 0 {
                let [b, g, r, _] = pixel([backing, ink, ink], [FULL - covered, covered, 0], FULL);
                // SAFETY: Coordinates remain within the checkbox on the caller's paint DC.
                let _ = unsafe {
                    SetPixelV(dc, bounds.left + x, bounds.top + y, colorref(Rgb(r, g, b)))
                };
            }
        }
    }
}

pub(super) fn dashboard(
    owner: HWND,
    bounds: Rect,
    radius: i32,
    palette: Palette,
) -> Option<Window> {
    let (width, height) = (bounds.width(), bounds.height());
    let radius = radius.min(width / 2).min(height / 2);
    if radius < 1 || palette.high_contrast {
        return None;
    }
    // SAFETY: The UI thread owns both windows. The frame passes mouse input through.
    unsafe {
        let frame = Window(
            CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE
                    | WS_EX_TOPMOST,
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                0,
                0,
                0,
                0,
                Some(owner),
                None,
                None,
                None,
            )
            .ok()?,
        );
        let dc = Memory(CreateCompatibleDC(None));
        if dc.0.is_invalid() {
            return None;
        }
        let (bitmap, bits) = dib_section(dc.0, width, height)?;
        let _selected = Selected::new(&dc, bitmap.0)?;
        let pixels = slice::from_raw_parts_mut(bits, (width * height) as usize);
        pixels.fill([0; 4]);
        let region = Object(CreateRectRgn(0, radius, width, height - radius).into());
        let row = Object(CreateRectRgn(0, 0, 0, 0).into());
        if region.0.is_invalid() || row.0.is_invalid() {
            return None;
        }
        for y in 0..radius {
            let cut = radius - (radius * radius - (radius - y).pow(2)).isqrt();
            for py in [y, height - 1 - y] {
                if !SetRectRgn(HRGN(row.0.0), cut, py, width - cut, py + 1).as_bool()
                    || CombineRgn(
                        Some(HRGN(region.0.0)),
                        Some(HRGN(region.0.0)),
                        Some(HRGN(row.0.0)),
                        RGN_OR,
                    ) == RGN_ERROR
                {
                    return None;
                }
                for x in 0..radius {
                    let outer = coverage(x, y, radius);
                    let inner = coverage(x - 1, y - 1, radius - 1);
                    if inner != FULL {
                        let edge = pixel(
                            [Rgb(0, 0, 0), palette.border, palette.window],
                            [0, outer - inner, inner],
                            outer,
                        );
                        for px in [x, width - 1 - x] {
                            pixels[(py * width + px) as usize] = edge;
                        }
                    }
                }
            }
        }
        UpdateLayeredWindow(
            frame.0,
            None,
            Some(&POINT {
                x: bounds.left,
                y: bounds.top,
            }),
            Some(&SIZE {
                cx: width,
                cy: height,
            }),
            Some(dc.0),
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
        .ok()?;
        if SetWindowRgn(owner, Some(HRGN(region.0.0)), true) == 0 {
            return None;
        }
        std::mem::forget(region); // Windows owns the region after SetWindowRgn succeeds.
        Some(frame)
    }
}

#[cfg(test)]
#[test]
fn curved_edges_have_partial_coverage_and_premultiplied_color() {
    assert_eq!(coverage(0, 0, 8), 0);
    assert_eq!(coverage(8, 0, 8), FULL);
    let edge = coverage(2, 2, 8);
    assert!((1..FULL).contains(&edge));
    let pixel = pixel([Rgb(255, 255, 255); 3], [0, edge, 0], edge);
    assert_eq!(pixel, [pixel[3]; 4]);
}

#[cfg(test)]
#[test]
fn check_stroke_has_an_opaque_core_and_smoothed_edges_at_96_dpi() {
    assert_eq!(check_coverage(9, 5, 14), FULL);
    assert_eq!(check_coverage(0, 0, 14), 0);
    assert!((1..FULL).contains(&check_coverage(9, 4, 14)));
}

#[cfg(test)]
#[test]
#[ignore = "requires an interactive Windows desktop for layered windows"]
fn dashboard_edge_is_owned_and_does_not_take_input() {
    let tokens = crate::ui::Tokens::load().unwrap();
    let bounds = Rect {
        left: 40,
        top: 40,
        right: 200,
        bottom: 160,
    };
    // SAFETY: Both HWNDs are private to this test and remain hidden.
    unsafe {
        let owner = Window(
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                bounds.left,
                bounds.top,
                bounds.width(),
                bounds.height(),
                None,
                None,
                None,
                None,
            )
            .unwrap(),
        );
        let frame = dashboard(owner.0, bounds, 12, tokens.themes.dark).unwrap();
        assert_eq!(GetWindow(frame.0, GW_OWNER).unwrap(), owner.0);
        let style = GetWindowLongW(frame.0, GWL_EXSTYLE) as u32;
        let expected = (WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE).0;
        assert_eq!(style & expected, expected);
        let mut actual = RECT::default();
        GetWindowRect(frame.0, &mut actual).unwrap();
        assert_eq!(super::as_rect(actual), bounds);
    }
}
