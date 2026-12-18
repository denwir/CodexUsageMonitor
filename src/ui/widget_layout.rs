use crate::config::{WidgetConfig, WidgetSize, WidgetStyle};

use super::{Rect, Widget};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Variant {
    pub style: WidgetStyle,
    pub size: WidgetSize,
    pub dimensions: (i32, i32),
}

impl Widget {
    pub fn variants(&self, config: WidgetConfig) -> impl Iterator<Item = Variant> + '_ {
        const SIZES: [WidgetSize; 3] = [WidgetSize::Small, WidgetSize::Medium, WidgetSize::Large];
        let largest = match config.size {
            WidgetSize::Small => 0,
            WidgetSize::Medium => 1,
            WidgetSize::Large | WidgetSize::Auto => 2,
        };
        let smallest = if config.adaptive_size || config.size == WidgetSize::Auto {
            0
        } else {
            largest
        };
        let fallback = config.allow_style_fallback && config.style != WidgetStyle::Minimal;
        std::iter::once(config.style)
            .chain(fallback.then_some(WidgetStyle::Minimal))
            .flat_map(move |style| {
                (smallest..=largest).rev().map(move |index| Variant {
                    style,
                    size: SIZES[index],
                    dimensions: self.sizes[&style][index],
                })
            })
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Graphic {
    Bar(Rect),
    Ring(Rect),
    None,
}

pub(crate) struct Row {
    pub label: Rect,
    pub value: Rect,
    pub graphic: Graphic,
    pub detail: Option<Rect>,
    pub marker: (i32, i32),
}

pub(crate) struct Layout {
    pub rows: [Row; 2],
    pub separator: Option<Rect>,
}

fn rect(left: i32, top: i32, right: i32, height: i32) -> Rect {
    Rect {
        left,
        top,
        right,
        bottom: top + height,
    }
}

impl Layout {
    pub fn new(variant: Variant, tokens: &Widget) -> Self {
        let (width, height) = variant.dimensions;
        let small = variant.size == WidgetSize::Small;
        let center = width / 2;
        let rows = std::array::from_fn(|index| {
            let index = index as i32;
            match variant.style {
                WidgetStyle::DualRing => {
                    let cell = index * center;
                    let x = cell + center / 2;
                    let radius = (height - 4) / 2;
                    let value_half = if small { 12 } else { 14 };
                    Row {
                        label: rect(x - 10, height / 2 + 1, x + 10, 11),
                        value: rect(x - value_half, height / 2 - 13, x + value_half, 14),
                        graphic: Graphic::Ring(rect(x - radius, 2, x + radius, 2 * radius)),
                        detail: None,
                        marker: (cell + center - 5, 6),
                    }
                }
                WidgetStyle::Minimal => {
                    let gap = if small { 1 } else { 3 };
                    let left = if index == 0 { 1 } else { center + gap };
                    let right = if index == 0 { center - gap } else { width - 1 };
                    let label_right = left + if small { 14 } else { 16 };
                    Row {
                        label: rect(left, height / 2 - 7, label_right, 14),
                        value: rect(label_right, height / 2 - 7, right, 14),
                        graphic: Graphic::None,
                        detail: None,
                        marker: (right - 3, 3),
                    }
                }
                style => {
                    let top = if small {
                        2 + 14 * index
                    } else {
                        4 + 18 * index
                    };
                    let track_height = if small {
                        tokens.small_track_height
                    } else {
                        tokens.track_height
                    };
                    let detail_width = match style {
                        WidgetStyle::Extended => 49,
                        WidgetStyle::TrendBar => 15,
                        _ => 0,
                    };
                    let right = width - 6 - detail_width;
                    let left = if small { 4 } else { 6 };
                    let value_width = if small { 32 } else { 34 };
                    let track_top = top + (14 - track_height) / 2;
                    Row {
                        label: rect(left, top, left + 18, 14),
                        value: rect(right - value_width, top, right, 14),
                        graphic: Graphic::Bar(rect(
                            left + 22,
                            track_top,
                            right - value_width - 4,
                            track_height,
                        )),
                        detail: (detail_width > 0).then(|| rect(right + 3, top, width - 5, 14)),
                        marker: (width - 4, top + 2),
                    }
                }
            }
        });
        Self {
            rows,
            separator: (variant.style == WidgetStyle::Minimal)
                .then(|| rect(center - 1, height / 2 - 1, center + 1, 2)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::WidgetPosition,
        ui::{Tokens, place_widget, px},
    };

    #[test]
    fn fallback_checks_the_requested_style_before_minimal() {
        let tokens = Tokens::load().unwrap();
        let mut config = WidgetConfig {
            style: WidgetStyle::Extended,
            size: WidgetSize::Auto,
            ..Default::default()
        };
        let choose = |config, dpi, gap: i32, height| {
            let rect = |left, right| Rect {
                left: px(left, dpi),
                top: 0,
                right: px(right, dpi),
                bottom: px(height, dpi),
            };
            tokens
                .widget
                .variants(config)
                .find(|variant| {
                    place_widget(
                        variant.dimensions,
                        dpi,
                        rect(-400, 0),
                        rect(-400, -gap - 8),
                        rect(-2, 0),
                        &[],
                        Some(WidgetPosition::Beside),
                    )
                    .is_some()
                })
                .map(|variant| (variant.style, variant.size))
        };
        for dpi in [96, 120, 144, 168, 192] {
            assert_eq!(
                choose(config, dpi, 240, 40),
                Some((WidgetStyle::Extended, WidgetSize::Large))
            );
            assert_eq!(
                choose(config, dpi, 240, 32),
                Some((WidgetStyle::Extended, WidgetSize::Small))
            );
            assert_eq!(
                choose(config, dpi, 130, 40),
                Some((WidgetStyle::Minimal, WidgetSize::Medium))
            );
            assert_eq!(choose(config, dpi, 74, 40), None);
        }
        config.allow_style_fallback = false;
        assert_eq!(choose(config, 96, 130, 40), None);
        config.size = WidgetSize::Large;
        config.adaptive_size = false;
        assert_eq!(choose(config, 96, 240, 32), None);
    }
}
