pub(crate) mod dashboard;
mod theme;
pub(crate) mod widget_layout;

use std::collections::BTreeMap;

use serde::Deserialize;

use crate::{
    config::{WidgetPosition, WidgetStyle},
    domain::usage::{LimitBand, RemainingPercent, Thresholds},
};

use theme::{AccentPalettes, Themes};
pub(crate) use theme::{Palette, ResolvedTheme, Rgb, contrast};

#[derive(Clone, Deserialize)]
pub(crate) struct Font {
    pub family: String,
    pub fallback: String,
    pub display: (f32, u16),
    pub title: (f32, u16),
    pub body: (f32, u16),
    pub caption: (f32, u16),
    #[serde(rename = "widgetFamily")]
    pub widget_family: String,
    #[serde(rename = "widgetLabel")]
    pub widget_label: (f32, u16),
    #[serde(rename = "widgetValue")]
    pub widget_value: (f32, u16),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Widget {
    sizes: BTreeMap<WidgetStyle, [(i32, i32); 3]>,
    pub track_height: i32,
    pub small_track_height: i32,
    pub ring_stroke: f64,
    pub compact_value_sizes: [f32; 3],
    pub detail_size: f32,
    pub radius: i32,
    pub hover_opacity: f64,
    pub pressed_opacity: f64,
}

impl Widget {
    #[cfg(test)]
    pub fn dual_bar_size(&self) -> (i32, i32) {
        self.sizes[&WidgetStyle::DualBar][1]
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Menu {
    pub width: i32,
    pub radius: i32,
    pub padding: i32,
    pub row_height: i32,
    pub row_radius: i32,
    pub row_inset: i32,
    pub icon_size: i32,
    pub icon_tile: i32,
    pub icon_radius: i32,
    pub icon_gap: i32,
    pub icon_tint: f64,
    pub accent_tint: f64,
    pub separator: i32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ContextMenu {
    pub minimum_width: i32,
    pub row_height: i32,
    pub separator_height: i32,
    pub text_family: String,
    pub text_size: i32,
    pub icon_size: i32,
    pub chevron_size: i32,
    pub icon_inset: i32,
    pub label_inset: i32,
    pub end_inset: i32,
    pub hover_inset: i32,
    pub hover_radius: i32,
    pub dark: MenuColors,
    pub light: MenuColors,
}

#[derive(Clone, Copy, Deserialize)]
pub(crate) struct MenuColors {
    pub background: Rgb,
    pub hover: Rgb,
    pub text: Rgb,
    pub disabled: Rgb,
    pub separator: Rgb,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Tokens {
    pub themes: Themes,
    pub accents: AccentPalettes,
    pub font: Font,
    pub dashboard: dashboard::Dashboard,
    pub widget: Widget,
    pub menu: Menu,
    pub context_menu: ContextMenu,
    pub borders: Borders,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub settings: Settings,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) struct Settings {
    pub window_size: [i32; 2],
    pub navigation_width: i32,
}

#[derive(Deserialize)]
pub(crate) struct Borders {
    pub line: i32,
    pub focus: i32,
}

impl Tokens {
    pub fn load() -> Result<Self, serde_json::Error> {
        use serde::de::Error;

        let mut tokens: Self = serde_json::from_str(include_str!("../../design/tokens.json"))?;
        if tokens.widget.sizes.len() != 5
            || tokens.widget.sizes.values().any(|sizes| {
                sizes
                    .iter()
                    .any(|&(width, height)| width <= 0 || height <= 0)
                    || sizes
                        .windows(2)
                        .any(|s| s[0].0 >= s[1].0 || s[0].1 > s[1].1)
            })
        {
            return Err(serde_json::Error::custom("invalid widget size matrix"));
        }
        tokens.themes.dark.dark = true;
        Ok(tokens)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub fn width(self) -> i32 {
        self.right - self.left
    }

    pub fn height(self) -> i32 {
        self.bottom - self.top
    }

    pub fn contains(self, other: Self) -> bool {
        other.width() > 0
            && other.height() > 0
            && self.left <= other.left
            && self.top <= other.top
            && self.right >= other.right
            && self.bottom >= other.bottom
    }

    pub fn intersects(self, other: Self) -> bool {
        self.left < other.right
            && other.left < self.right
            && self.top < other.bottom
            && other.top < self.bottom
    }

    pub fn contains_point(self, x: i32, y: i32) -> bool {
        (self.left..self.right).contains(&x) && (self.top..self.bottom).contains(&y)
    }
}

pub(crate) fn px(dip: i32, dpi: u32) -> i32 {
    ((i64::from(dip) * i64::from(dpi) + 48) / 96) as i32
}

pub(crate) fn place_widget(
    size: (i32, i32),
    dpi: u32,
    bar: Rect,
    group: Rect,
    tray: Rect,
    occupied: &[Rect],
    position: Option<WidgetPosition>,
) -> Option<Rect> {
    if dpi == 0 || !bar.contains(group) || !bar.contains(tray) {
        return None;
    }
    let (width, height) = size;
    let (width, height) = (px(width, dpi), px(height, dpi));
    let gap = px(8, dpi);
    let top = bar.top + (bar.height() - height) / 2;
    let fits = |left| {
        let region = Rect {
            left,
            top,
            right: left + width,
            bottom: top + height,
        };
        (bar.contains(region)
            && region.right <= tray.left
            && !region.intersects(group)
            && !occupied.iter().any(|item| region.intersects(*item)))
        .then_some(region)
    };
    let beside = || fits(group.right + gap);
    let leading_edge = || {
        // Start/Search/Task View may be separate UIA elements immediately beside the app list.
        let mut leading_edge = group.left;
        while let Some(next) = occupied
            .iter()
            .filter(|item| {
                item.left < leading_edge
                    && item.right >= leading_edge - gap
                    && item.top < top + height
                    && top < item.bottom
            })
            .map(|item| item.left)
            .min()
        {
            leading_edge = next;
        }
        leading_edge
    };
    let before = || fits(leading_edge() - gap - width);
    let in_row = || {
        occupied
            .iter()
            .filter(|item| item.top < top + height && top < item.bottom)
    };
    match position {
        None => beside().or_else(before),
        Some(WidgetPosition::Beside) => std::iter::once(group.right + gap)
            .chain(in_row().map(|item| item.right + gap))
            .filter(|left| *left >= group.right + gap && *left + width + gap <= tray.left)
            .filter_map(fits)
            .min_by_key(|region| region.left),
        Some(WidgetPosition::Before) => before(),
        Some(WidgetPosition::Left) => {
            let leading = leading_edge();
            if leading <= bar.left + gap * 2 {
                return beside();
            }
            std::iter::once(bar.left + gap)
                .chain(in_row().map(|item| item.right + gap))
                .filter(|left| *left >= bar.left + gap && *left + width + gap <= leading)
                .filter_map(fits)
                .min_by_key(|region| region.left)
        }
        Some(WidgetPosition::Right) => std::iter::once(tray.left - gap - width)
            .chain(in_row().map(|item| item.left - gap - width))
            .filter(|left| *left >= group.right + gap && *left + width + gap <= tray.left)
            .filter_map(fits)
            .max_by_key(|region| region.right),
    }
}

pub(crate) fn fill_length(width: i32, value: Option<RemainingPercent>) -> i32 {
    value
        .filter(|value| value.fraction() > 0.0)
        .map_or(0, |value| {
            (f64::from(width) * value.fraction()).round().max(1.0) as i32
        })
}

pub(crate) fn place_popup(anchor: Rect, work: Rect, width: i32, height: i32, gap: i32) -> Rect {
    let width = width.min(work.width());
    let height = height.min(work.height());
    let left = (anchor.left + (anchor.width() - width) / 2).clamp(work.left, work.right - width);
    let above = anchor.top - gap - height;
    let top = if above >= work.top {
        above
    } else {
        anchor.bottom + gap
    }
    .clamp(work.top, work.bottom - height);
    Rect {
        left,
        top,
        right: left + width,
        bottom: top + height,
    }
}

pub(crate) fn icon_pixels(
    size: usize,
    palette: Palette,
    thresholds: Thresholds,
    remaining: [Option<RemainingPercent>; 2],
) -> Vec<u8> {
    let mut pixels = vec![0; size * size * 4];
    let mut pixel = |x: usize, y: usize, rgb: Rgb| {
        let i = (y * size + x) * 4;
        pixels[i..i + 4].copy_from_slice(&[rgb.2, rgb.1, rgb.0, 255]);
    };
    let top = size / 8;
    let bottom = size - top;
    let width = size / 4;
    let edge = (size / 16).max(1);
    for (left, value) in [size / 8, size - size / 8 - width]
        .into_iter()
        .zip(remaining)
    {
        let band = thresholds.classify(value);
        let color = palette.band(band);
        for x in left..left + width.min(edge * palette.limit_mark(band)) {
            for y in top.saturating_sub(edge)..top {
                pixel(x, y, color);
            }
        }
        let Some(value) = value else {
            for y in size / 2..size / 2 + edge {
                for x in left..left + width {
                    pixel(x, y, color);
                }
            }
            continue;
        };
        let height = bottom - top;
        let fill = if value.fraction() > 0.0 {
            (height as f64 * value.fraction()).round().max(1.0) as usize
        } else {
            0
        };
        for y in top..bottom {
            for x in left..left + width {
                let color = if y >= bottom - fill
                    || (band == LimitBand::Exhausted
                        && (x < left + edge || x >= left + width - edge))
                {
                    color
                } else {
                    palette.track
                };
                pixel(x, y, color);
            }
        }
    }
    pixels
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AppearanceConfig, ColorMode, ColorScheme, Theme};

    #[test]
    fn design_theme_resolves_each_scheme_and_preserves_contrast() {
        let tokens = Tokens::load().unwrap();
        let mut light_accents = Vec::new();
        let mut dark_accents = Vec::new();
        for color_scheme in [
            ColorScheme::Classic,
            ColorScheme::Fluent,
            ColorScheme::Emerald,
            ColorScheme::Aurora,
            ColorScheme::Violet,
            ColorScheme::Graphite,
        ] {
            for dark in [false, true] {
                for color_mode in [
                    ColorMode::Semantic,
                    ColorMode::Accent,
                    ColorMode::Monochrome,
                ] {
                    let result = tokens.accents.resolve(
                        &tokens.themes,
                        Theme::System,
                        AppearanceConfig {
                            color_scheme,
                            color_mode,
                        },
                        dark,
                        None,
                    );
                    let colors = result.palette;
                    assert_eq!(colors.dark, dark);
                    assert_eq!(result.alternative.unwrap().dark, !dark);
                    for background in [colors.window, colors.card, colors.control] {
                        for text in [colors.text, colors.secondary, colors.stale, colors.accent] {
                            assert!(contrast(text, background) >= 4.5);
                        }
                        for graphic in [
                            colors.control_border,
                            colors.healthy,
                            colors.warning,
                            colors.critical,
                            colors.exhausted,
                            colors.unknown,
                        ] {
                            assert!(contrast(graphic, background) >= 3.0);
                        }
                    }
                    assert!(contrast(colors.on_accent, colors.accent) >= 4.5);
                    assert_eq!(
                        colors.limit_mark(LimitBand::Critical),
                        if color_mode == ColorMode::Monochrome {
                            2
                        } else {
                            0
                        }
                    );
                    match color_mode {
                        ColorMode::Semantic => {
                            let accents = if dark {
                                &mut dark_accents
                            } else {
                                &mut light_accents
                            };
                            assert!(!accents.contains(&colors.accent));
                            accents.push(colors.accent);
                        }
                        ColorMode::Accent => {
                            assert_eq!(colors.healthy, colors.accent);
                            assert_ne!(colors.warning, colors.accent);
                        }
                        ColorMode::Monochrome => {
                            assert_eq!(colors.healthy, colors.text);
                            assert_eq!(colors.critical, colors.text);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn system_high_contrast_takes_precedence_and_disables_palette_fallback() {
        let tokens = Tokens::load().unwrap();
        let system = Palette {
            high_contrast: true,
            indicate_without_color: true,
            accent: Rgb(50, 180, 90),
            ..tokens.themes.dark
        };
        let appearance = AppearanceConfig {
            color_scheme: ColorScheme::Violet,
            color_mode: ColorMode::Accent,
        };
        let colors =
            tokens
                .accents
                .resolve(&tokens.themes, Theme::Light, appearance, true, Some(system));
        assert_eq!(colors.palette, system);
        assert!(colors.alternative.is_none());
        assert_eq!(colors.palette.limit_mark(LimitBand::Warning), 1);
        assert!(
            !tokens
                .accents
                .resolve(&tokens.themes, Theme::Light, appearance, true, None)
                .palette
                .dark
        );
    }

    #[test]
    fn widget_sizes_match_the_approved_matrix() {
        let tokens = Tokens::load().unwrap();
        for (style, dimensions) in [
            (WidgetStyle::DualBar, [(104, 32), (124, 40), (152, 40)]),
            (WidgetStyle::DualRing, [(92, 32), (112, 40), (144, 40)]),
            (WidgetStyle::Minimal, [(88, 32), (104, 40), (128, 40)]),
            (WidgetStyle::Extended, [(144, 32), (180, 40), (212, 40)]),
            (WidgetStyle::TrendBar, [(120, 32), (148, 40), (184, 40)]),
        ] {
            assert_eq!(tokens.widget.sizes[&style], dimensions);
        }
    }

    #[test]
    fn widget_fits_only_a_verified_gap_and_respects_obstacles() {
        let widget = Tokens::load().unwrap().widget;
        for dpi in [96, 120, 144, 192] {
            let bar = Rect {
                left: -2000,
                top: 0,
                right: 0,
                bottom: px(48, dpi),
            };
            let group = Rect {
                left: -1200,
                top: 0,
                right: -900,
                bottom: bar.bottom,
            };
            let boundary = group.right + px(8, dpi) + px(124, dpi);
            let tray = Rect {
                left: boundary,
                top: 0,
                right: 0,
                bottom: bar.bottom,
            };
            let region =
                place_widget(widget.dual_bar_size(), dpi, bar, group, tray, &[], None).unwrap();
            assert_eq!((region.right, region.height()), (boundary, px(40, dpi)));
            let overlap = Rect {
                left: boundary - 1,
                ..tray
            };
            let fallback =
                place_widget(widget.dual_bar_size(), dpi, bar, group, overlap, &[], None).unwrap();
            assert_eq!(fallback.right, group.left - px(8, dpi));
            let search = Rect {
                left: group.left - px(40, dpi),
                right: group.left,
                ..group
            };
            let start = Rect {
                left: search.left - px(40, dpi),
                right: search.left,
                ..group
            };
            let fallback = place_widget(
                widget.dual_bar_size(),
                dpi,
                bar,
                group,
                tray,
                &[overlap, start, search],
                None,
            )
            .unwrap();
            assert_eq!(fallback.right, start.left - px(8, dpi));
            let blocked_left = Rect {
                right: group.left - px(20, dpi),
                ..bar
            };
            assert_eq!(
                place_widget(
                    widget.dual_bar_size(),
                    dpi,
                    bar,
                    group,
                    tray,
                    &[overlap, blocked_left],
                    None
                ),
                None
            );
            assert_eq!(
                place_widget(widget.dual_bar_size(), dpi, bar, bar, tray, &[], None),
                None
            );
        }
        assert_eq!(fill_length(52, None), 0);
        assert_eq!(fill_length(52, RemainingPercent::new(0.0)), 0);
        assert_eq!(fill_length(52, RemainingPercent::new(0.0001)), 1);
        assert_eq!(fill_length(52, RemainingPercent::new(100.0)), 52);
    }

    #[test]
    fn places_each_preset_without_crossing_buttons_or_widgets() {
        let tokens = Tokens::load().unwrap();
        let bar = Rect {
            left: 0,
            top: 0,
            right: 1200,
            bottom: 48,
        };
        let span = |left, right| Rect { left, right, ..bar };
        let group = span(440, 650);
        let tray = span(1040, 1200);
        let occupied = [span(0, 80), span(400, 440), span(950, 1040)];
        for (position, left) in [
            (WidgetPosition::Left, 88),
            (WidgetPosition::Right, 818),
            (WidgetPosition::Before, 268),
            (WidgetPosition::Beside, 658),
        ] {
            let placement = place_widget(
                tokens.widget.dual_bar_size(),
                96,
                bar,
                group,
                tray,
                &occupied,
                Some(position),
            );
            assert_eq!(placement.unwrap().left, left);
        }
        let left_group = span(48, 350);
        let start = [span(0, 48)];
        assert_eq!(
            place_widget(
                tokens.widget.dual_bar_size(),
                96,
                bar,
                left_group,
                tray,
                &start,
                Some(WidgetPosition::Before)
            ),
            None
        );
        assert_eq!(
            place_widget(
                tokens.widget.dual_bar_size(),
                96,
                bar,
                left_group,
                tray,
                &start,
                Some(WidgetPosition::Left)
            )
            .unwrap()
            .left,
            358
        );
        let crowded = [span(654, 1040)];
        let neighbor = [span(656, 755)];
        assert_eq!(
            place_widget(
                tokens.widget.dual_bar_size(),
                96,
                bar,
                group,
                tray,
                &neighbor,
                Some(WidgetPosition::Beside)
            )
            .unwrap()
            .left,
            763,
        );
        for position in [WidgetPosition::Beside, WidgetPosition::Right] {
            assert_eq!(
                place_widget(
                    tokens.widget.dual_bar_size(),
                    96,
                    bar,
                    group,
                    tray,
                    &crowded,
                    Some(position)
                ),
                None
            );
        }
    }

    #[test]
    fn popup_scales_and_clamps_to_a_negative_monitor() {
        let tokens = Tokens::load().unwrap();
        let work = Rect {
            left: -1920,
            top: -200,
            right: 0,
            bottom: 840,
        };
        let tray = Rect {
            left: -50,
            top: 840,
            right: -30,
            bottom: 860,
        };
        for (dpi, width, height) in [
            (96, 340, 332),
            (120, 425, 415),
            (144, 510, 498),
            (192, 680, 664),
        ] {
            let (compact_width, compact_height) =
                tokens.dashboard.size(crate::config::DashboardMode::Compact);
            let placed = place_popup(
                tray,
                work,
                px(compact_width, dpi),
                px(compact_height, dpi),
                px(8, dpi),
            );
            assert_eq!(
                (placed.width(), placed.height(), placed.right),
                (width, height, 0)
            );
            assert_eq!(placed.bottom, work.bottom - px(8, dpi));
        }
        let top_tray = Rect {
            left: -1910,
            top: -200,
            right: -1890,
            bottom: -180,
        };
        assert_eq!(place_popup(top_tray, work, 340, 332, 8).top, -172);
        let tiny = Rect {
            left: -100,
            top: -100,
            right: 0,
            bottom: 0,
        };
        assert_eq!(place_popup(top_tray, tiny, 340, 332, 8), tiny);
    }

    #[test]
    fn icons_are_transparent_and_distinguish_unknown_from_exhausted() {
        let palette = Tokens::load().unwrap().themes.dark;
        let thresholds = Thresholds::new(40, 15).unwrap();
        for size in [16, 20, 24, 32, 48] {
            let zero = RemainingPercent::new(0.0);
            let full = RemainingPercent::new(100.0);
            let mixed = icon_pixels(size, palette, thresholds, [None, zero]);
            let empty = icon_pixels(size, palette, thresholds, [zero, zero]);
            let full = icon_pixels(size, palette, thresholds, [full, full]);
            assert_eq!(mixed.len(), 4 * size * size);
            assert_eq!(&mixed[..4], &[0; 4]);
            assert!(
                mixed
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .filter(|pixel| pixel[3] == 255)
                    .count()
                    < empty
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .filter(|pixel| pixel[3] == 255)
                        .count()
            );
            assert_ne!(mixed, full);
            assert_ne!(empty, full);
        }
    }
}
