//! Color types, sRGB -> Display P3 conversion (Ghostty macOS), and alpha blending.
//!
//! Mirrors `lua/diffbandit/kitty/color.lua` exactly.

/// 8-bit RGB color.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    #[inline]
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    /// Construct from a 24-bit `0xRRGGBB` integer.
    #[inline]
    pub const fn from_hex(hex: u32) -> Self {
        Self {
            r: ((hex >> 16) & 0xff) as u8,
            g: ((hex >> 8) & 0xff) as u8,
            b: (hex & 0xff) as u8,
        }
    }

    /// Parse a hex color string (`"#rrggbb"`, `"rrggbb"`, or `"#rgb"`).
    pub fn from_hex_str(s: &str) -> Option<Self> {
        let hex = s.trim().strip_prefix('#').unwrap_or(s.trim());
        match hex.len() {
            6 => {
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                Some(Self::new(r, g, b))
            }
            3 => {
                let r = u8::from_str_radix(&hex[0..1], 16).ok()?;
                let g = u8::from_str_radix(&hex[1..2], 16).ok()?;
                let b = u8::from_str_radix(&hex[2..3], 16).ok()?;
                Some(Self::new(r * 17, g * 17, b * 17))
            }
            _ => None,
        }
    }

    /// Relative perceptual luminance in `[0.0, 1.0]` (ITU-R BT.709 / sRGB).
    pub fn luminance(self) -> f64 {
        0.2126 * linearize(self.r) + 0.7152 * linearize(self.g) + 0.0722 * linearize(self.b)
    }

    /// Convert to `#rrggbb` lowercase hex string.
    pub fn to_hex_string(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }

    /// Convert from sRGB to Display P3 using Ghostty's D65 matrix.
    pub fn to_display_p3(self) -> Self {
        srgb_to_display_p3(self)
    }

    /// Linearly blend `self` toward `other` by `t` in `[0.0, 1.0]`.
    pub fn mix(self, other: Self, t: f64) -> Self {
        let t = t.clamp(0.0, 1.0);
        let inv = 1.0 - t;
        Self {
            r: (self.r as f64 * inv + other.r as f64 * t + 0.5).floor() as u8,
            g: (self.g as f64 * inv + other.g as f64 * t + 0.5).floor() as u8,
            b: (self.b as f64 * inv + other.b as f64 * t + 0.5).floor() as u8,
        }
    }
}

/// Target colorspace for rasterized Kitty image pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ImageColorspace {
    #[default]
    Srgb,
    DisplayP3,
}

/// User-facing colorspace preference (`auto` picks `DisplayP3` for Ghostty on
/// local macOS sessions).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ColorspacePreference {
    #[default]
    Auto,
    Srgb,
    DisplayP3,
}

/// Environment hints for [`detect_image_colorspace`].
#[derive(Debug, Clone, Copy, Default)]
pub struct TerminalEnv {
    pub is_ghostty: bool,
    pub is_macos: bool,
    pub is_ssh: bool,
}

impl TerminalEnv {
    /// Detect from the current process environment and target OS.
    pub fn from_process(outer_terminal: Option<&str>) -> Self {
        let is_ghostty = match outer_terminal {
            Some(name) => name.to_ascii_lowercase().contains("ghostty"),
            None => std::env::var_os("GHOSTTY_RESOURCES_DIR")
                .is_some_and(|v| !v.is_empty()),
        };
        let is_macos = cfg!(target_os = "macos");
        let is_ssh = std::env::var_os("SSH_CONNECTION").is_some_and(|v| !v.is_empty());
        Self {
            is_ghostty,
            is_macos,
            is_ssh,
        }
    }
}

/// Linear sRGB -> linear Display P3 (both D65), matching Ghostty's Metal shader.
const SRGB_TO_P3: [[f64; 3]; 3] = [
    [0.8224621, 0.1775380, 0.0000000],
    [0.0331941, 0.9668058, 0.0000000],
    [0.0170827, 0.0723974, 0.9105199],
];

#[inline]
fn linearize(v: u8) -> f64 {
    let f = v as f64 / 255.0;
    if f <= 0.04045 {
        f / 12.92
    } else {
        ((f + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
fn unlinearize(v: f64) -> u8 {
    let clamped = v.clamp(0.0, 1.0);
    let s = if clamped <= 0.0031308 {
        clamped * 12.92
    } else {
        1.055 * clamped.powf(1.0 / 2.4) - 0.055
    };
    (s * 255.0 + 0.5).floor() as u8
}

/// Convert an sRGB color into Display P3 so Ghostty on macOS renders Kitty
/// image pixels identically to sRGB terminal cell colors.
pub fn srgb_to_display_p3(rgb: Rgb) -> Rgb {
    let lin = [linearize(rgb.r), linearize(rgb.g), linearize(rgb.b)];
    Rgb {
        r: unlinearize(
            SRGB_TO_P3[0][0] * lin[0] + SRGB_TO_P3[0][1] * lin[1] + SRGB_TO_P3[0][2] * lin[2],
        ),
        g: unlinearize(
            SRGB_TO_P3[1][0] * lin[0] + SRGB_TO_P3[1][1] * lin[1] + SRGB_TO_P3[1][2] * lin[2],
        ),
        b: unlinearize(
            SRGB_TO_P3[2][0] * lin[0] + SRGB_TO_P3[2][1] * lin[1] + SRGB_TO_P3[2][2] * lin[2],
        ),
    }
}

/// Resolve the active [`ImageColorspace`] from preference and terminal environment.
pub fn detect_image_colorspace(
    pref: ColorspacePreference,
    env: TerminalEnv,
) -> ImageColorspace {
    match pref {
        ColorspacePreference::Srgb => ImageColorspace::Srgb,
        ColorspacePreference::DisplayP3 => ImageColorspace::DisplayP3,
        ColorspacePreference::Auto => {
            if env.is_ghostty && env.is_macos && !env.is_ssh {
                ImageColorspace::DisplayP3
            } else {
                ImageColorspace::Srgb
            }
        }
    }
}

/// Fill, active-border, and optional higher-contrast insertion-edge colors for
/// one semantic diff kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RibbonColors {
    pub fill: Rgb,
    pub border: Option<Rgb>,
    /// Optional higher-contrast color used at the thin insertion edge of an
    /// add/delete ribbon (smoothly blending into `fill` along the bezier curve
    /// so thin insertion lines stay crisp against dark terminal backgrounds).
    pub insertion: Option<Rgb>,
}

/// Semantic color palette for add, delete, change, and moved ribbons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RibbonPalette {
    pub add: RibbonColors,
    pub delete: RibbonColors,
    pub change: RibbonColors,
    pub moved: RibbonColors,
}

impl RibbonPalette {
    /// Default violet tint for moved-block cross-ribbons.
    pub const fn default_moved() -> RibbonColors {
        RibbonColors {
            fill: Rgb::from_hex(0x4b3b6b),
            border: Some(Rgb::from_hex(0xa78bfa)),
            insertion: None,
        }
    }

    /// Convert every palette entry to the requested target [`ImageColorspace`].
    pub fn convert(self, cs: ImageColorspace) -> Self {
        match cs {
            ImageColorspace::Srgb => self,
            ImageColorspace::DisplayP3 => Self {
                add: RibbonColors {
                    fill: self.add.fill.to_display_p3(),
                    border: self.add.border.map(Rgb::to_display_p3),
                    insertion: self.add.insertion.map(Rgb::to_display_p3),
                },
                delete: RibbonColors {
                    fill: self.delete.fill.to_display_p3(),
                    border: self.delete.border.map(Rgb::to_display_p3),
                    insertion: self.delete.insertion.map(Rgb::to_display_p3),
                },
                change: RibbonColors {
                    fill: self.change.fill.to_display_p3(),
                    border: self.change.border.map(Rgb::to_display_p3),
                    insertion: self.change.insertion.map(Rgb::to_display_p3),
                },
                moved: RibbonColors {
                    fill: self.moved.fill.to_display_p3(),
                    border: self.moved.border.map(Rgb::to_display_p3),
                    insertion: self.moved.insertion.map(Rgb::to_display_p3),
                },
            },
        }
    }

    /// Catppuccin Mocha-inspired dark semantic palette (great default for demos/TUIs).
    /// Uses a single uniform color per kind across underline, insertion neck,
    /// bezier ribbon, and target band for a completely fluid continuous flow.
    pub const fn dark_default() -> Self {
        Self {
            add: RibbonColors {
                fill: Rgb::from_hex(0x2b5942),
                border: Some(Rgb::from_hex(0x2b5942)),
                insertion: None,
            },
            delete: RibbonColors {
                fill: Rgb::from_hex(0x5e2e3d),
                border: Some(Rgb::from_hex(0x5e2e3d)),
                insertion: None,
            },
            change: RibbonColors {
                fill: Rgb::from_hex(0x2a4365),
                border: Some(Rgb::from_hex(0x2a4365)),
                insertion: None,
            },
            moved: Self::default_moved(),
        }
    }

    /// Clean light-mode semantic ribbon palette (matching `diffbandit.nvim`'s
    /// light pager defaults).
    pub const fn light_default() -> Self {
        Self {
            add: RibbonColors {
                fill: Rgb::new(221, 244, 230),
                border: Some(Rgb::new(34, 134, 58)),
                insertion: None,
            },
            delete: RibbonColors {
                fill: Rgb::new(248, 215, 218),
                border: Some(Rgb::new(203, 36, 49)),
                insertion: None,
            },
            change: RibbonColors {
                fill: Rgb::new(221, 235, 255),
                border: Some(Rgb::new(9, 105, 218)),
                insertion: None,
            },
            moved: RibbonColors {
                fill: Rgb::new(235, 224, 255),
                border: Some(Rgb::new(130, 80, 223)),
                insertion: None,
            },
        }
    }
}

/// Straight-alpha source-over compositing of an opaque RGB color at coverage
/// `alpha` (`0.0..=1.0`) into an RGBA pixel slice at byte offset `idx`.
#[inline]
pub fn blend_over(buf: &mut [u8], idx: usize, color: Rgb, alpha: f64) {
    if alpha <= 0.0 {
        return;
    }
    if alpha >= 1.0 {
        buf[idx] = color.r;
        buf[idx + 1] = color.g;
        buf[idx + 2] = color.b;
        buf[idx + 3] = 255;
        return;
    }
    let da = buf[idx + 3] as f64 / 255.0;
    let inv = da * (1.0 - alpha);
    let oa = alpha + inv;
    buf[idx] = ((color.r as f64 * alpha + buf[idx] as f64 * inv) / oa + 0.5).floor() as u8;
    buf[idx + 1] = ((color.g as f64 * alpha + buf[idx + 1] as f64 * inv) / oa + 0.5).floor() as u8;
    buf[idx + 2] = ((color.b as f64 * alpha + buf[idx + 2] as f64 * inv) / oa + 0.5).floor() as u8;
    buf[idx + 3] = (oa * 255.0 + 0.5).floor() as u8;
}
