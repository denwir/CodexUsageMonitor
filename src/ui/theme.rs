use serde::{Deserialize, Deserializer, de::Error};

use crate::{
    config::{AppearanceConfig, ColorMode, ColorScheme, Theme},
    domain::usage::LimitBand,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Rgb(pub u8, pub u8, pub u8);

impl<'de> Deserialize<'de> for Rgb {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        let hex = raw.strip_prefix('#').filter(|hex| hex.len() == 6);
        let value = hex
            .and_then(|hex| u32::from_str_radix(hex, 16).ok())
            .ok_or_else(|| D::Error::custom("expected #RRGGBB"))?;
        Ok(Self((value >> 16) as u8, (value >> 8) as u8, value as u8))
    }
}

pub(crate) fn contrast(a: Rgb, b: Rgb) -> f64 {
    fn luminance(Rgb(r, g, b): Rgb) -> f64 {
        let linear = |byte: u8| {
            let value = f64::from(byte) / 255.0;
            if value <= 0.04045 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b) + 0.05
    }
    let (a, b) = (luminance(a), luminance(b));
    a.max(b) / a.min(b)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Palette {
    pub window: Rgb,
    pub card: Rgb,
    pub control: Rgb,
    pub border: Rgb,
    pub control_border: Rgb,
    pub text: Rgb,
    pub secondary: Rgb,
    pub track: Rgb,
    pub healthy: Rgb,
    pub warning: Rgb,
    pub critical: Rgb,
    pub exhausted: Rgb,
    pub unknown: Rgb,
    pub stale: Rgb,
    pub accent: Rgb,
    pub on_accent: Rgb,
    #[serde(skip)]
    pub dark: bool,
    #[serde(skip)]
    pub high_contrast: bool,
    #[serde(skip)]
    pub indicate_without_color: bool,
}

impl Palette {
    pub fn band(self, band: LimitBand) -> Rgb {
        match band {
            LimitBand::Healthy => self.healthy,
            LimitBand::Warning => self.warning,
            LimitBand::Critical => self.critical,
            LimitBand::Exhausted => self.exhausted,
            LimitBand::Unknown => self.unknown,
        }
    }

    pub fn stale_limits(self) -> Self {
        Self {
            healthy: self.stale,
            warning: self.stale,
            critical: self.stale,
            exhausted: self.stale,
            indicate_without_color: false,
            ..self
        }
    }

    pub fn limit_mark(self, band: LimitBand) -> usize {
        if self.indicate_without_color {
            match band {
                LimitBand::Warning => 1,
                LimitBand::Critical => 2,
                _ => 0,
            }
        } else {
            0
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct Themes {
    pub light: Palette,
    pub dark: Palette,
}

#[derive(Deserialize)]
struct AccentPair {
    light: Rgb,
    dark: Rgb,
}

#[derive(Deserialize)]
pub(crate) struct AccentPalettes {
    fluent: AccentPair,
    emerald: AccentPair,
    aurora: AccentPair,
    violet: AccentPair,
    graphite: AccentPair,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct ResolvedTheme {
    pub palette: Palette,
    pub alternative: Option<Palette>,
}

impl AccentPalettes {
    pub fn resolve(
        &self,
        themes: &Themes,
        requested: Theme,
        appearance: AppearanceConfig,
        system_dark: bool,
        high_contrast: Option<Palette>,
    ) -> ResolvedTheme {
        if let Some(palette) = high_contrast {
            return ResolvedTheme {
                palette,
                alternative: None,
            };
        }

        let dark = match requested {
            Theme::System => system_dark,
            Theme::Light => false,
            Theme::Dark => true,
        };
        let pair = match appearance.color_scheme {
            ColorScheme::Classic => None,
            ColorScheme::Fluent => Some(&self.fluent),
            ColorScheme::Emerald => Some(&self.emerald),
            ColorScheme::Aurora => Some(&self.aurora),
            ColorScheme::Violet => Some(&self.violet),
            ColorScheme::Graphite => Some(&self.graphite),
        };
        let resolve = |dark| {
            let mut palette = if dark { themes.dark } else { themes.light };
            if let Some(pair) = pair {
                palette.accent = if dark { pair.dark } else { pair.light };
            }
            match appearance.color_mode {
                ColorMode::Semantic => {}
                ColorMode::Accent => palette.healthy = palette.accent,
                ColorMode::Monochrome => {
                    palette.healthy = palette.text;
                    palette.warning = palette.text;
                    palette.critical = palette.text;
                    palette.exhausted = palette.text;
                    palette.indicate_without_color = true;
                }
            }
            palette
        };
        ResolvedTheme {
            palette: resolve(dark),
            alternative: Some(resolve(!dark)),
        }
    }
}
