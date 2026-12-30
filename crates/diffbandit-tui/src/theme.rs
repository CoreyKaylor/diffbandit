//! Themes, built-in color presets, live OSC terminal theme derivation, and
//! `diffbandit.nvim` theme cache loading shared across panes, syntax tinting,
//! Kitty bezier ribbons, commit graphs, and pixel-resolution overview minimaps.

use diffbandit_gfx::{GraphPalette, MinimapPalette, Rgb, RibbonColors, RibbonPalette};

use crate::detect::{detect_colorfgbg_is_dark, TerminalPalette};

#[derive(Debug, Clone, Copy)]
pub struct Theme {
    /// When true, surface backgrounds (`bg`, `bg_alt`, `bg_bar`) render with no
    /// SGR background color so the terminal's native background shows through,
    /// while concrete `bg`/`bg_alt`/`bg_bar` remain available as reference
    /// colors for inverted badge foregrounds and cursor-row blending.
    pub transparent: bool,
    pub bg: Rgb,
    pub bg_alt: Rgb,
    pub bg_bar: Rgb,
    pub bg_selected: Rgb,
    pub border: Rgb,
    pub border_focused: Rgb,
    pub fg: Rgb,
    pub fg_muted: Rgb,
    pub fg_dim: Rgb,
    pub accent: Rgb,
    pub accent_alt: Rgb,
    pub warn: Rgb,
    pub error: Rgb,
    pub ok: Rgb,
    pub emph_add: Rgb,
    pub emph_delete: Rgb,
    pub emph_change: Rgb,
    pub move_bg: Rgb,
    pub move_emph: Rgb,
    pub move_badge_fg: Rgb,
    pub search_bg: Rgb,
    pub search_fg: Rgb,
    pub search_cur_bg: Rgb,
    pub search_cur_fg: Rgb,
    pub fold_bg: Rgb,
    pub fold_fg: Rgb,
    pub syn_keyword: Rgb,
    pub syn_string: Rgb,
    pub syn_comment: Rgb,
    pub syn_number: Rgb,
    pub syn_type: Rgb,
    pub syn_function: Rgb,
    pub syn_macro: Rgb,
    pub syn_constant: Rgb,
    pub syn_operator: Rgb,
    pub syn_property: Rgb,
    pub syn_lifetime: Rgb,
    pub syn_heading: Rgb,
    pub ribbons: RibbonPalette,
    pub minimap: MinimapPalette,
    pub graph_head_core: Rgb,
    pub graph_lanes: [Rgb; 8],
}

/// Canonical list of built-in theme names (shown by `--list-themes` and shell
/// completions).
pub const BUILTIN_THEME_NAMES: &[&str] = &[
    "dark",
    "light",
    "terminal",
    "nvim",
    "catppuccin-mocha",
    "catppuccin-latte",
    "tokyo-night",
    "gruvbox-dark",
    "gruvbox-light",
    "nord",
    "rose-pine",
    "kanagawa",
    "dracula",
    "one-dark",
];

impl Theme {
    /// Background color to paint for primary surfaces (`None` when transparent).
    #[inline]
    pub const fn surface_bg(&self) -> Option<Rgb> {
        if self.transparent {
            None
        } else {
            Some(self.bg)
        }
    }

    /// Background color to paint for secondary surfaces (sidebar, detail panes,
    /// modals) (`None` when transparent).
    #[inline]
    pub const fn surface_bg_alt(&self) -> Option<Rgb> {
        if self.transparent {
            None
        } else {
            Some(self.bg_alt)
        }
    }

    /// Background color to paint for top/bottom chrome bars (`None` when
    /// transparent).
    #[inline]
    pub const fn surface_bg_bar(&self) -> Option<Rgb> {
        if self.transparent {
            None
        } else {
            Some(self.bg_bar)
        }
    }

    /// Build the Kitty Bezier commit/branch graph palette from this theme.
    #[inline]
    pub const fn graph_palette(&self) -> GraphPalette {
        GraphPalette {
            bg: self.bg,
            selected_bg: self.bg_selected,
            head_core: self.graph_head_core,
            lane_colors: self.graph_lanes,
        }
    }

    /// Look up a static built-in preset by name (case-insensitive, `_` and `-`
    /// interchangeable). Does not handle dynamic themes (`terminal`, `nvim`).
    pub fn builtin_static(name: &str) -> Option<Self> {
        let norm = name.trim().to_ascii_lowercase().replace('_', "-");
        match norm.as_str() {
            "dark" | "catppuccin-mocha" | "catppuccin" | "mocha" => Some(Self::dark()),
            "light" | "github-light" => Some(Self::light()),
            "catppuccin-latte" | "latte" => Some(Self::catppuccin_latte()),
            "tokyo-night" | "tokyonight" => Some(Self::tokyo_night()),
            "gruvbox-dark" | "gruvbox" => Some(Self::gruvbox_dark()),
            "gruvbox-light" => Some(Self::gruvbox_light()),
            "nord" => Some(Self::nord()),
            "rose-pine" | "rosepine" => Some(Self::rose_pine()),
            "kanagawa" | "kanagawa-wave" => Some(Self::kanagawa()),
            "dracula" => Some(Self::dracula()),
            "one-dark" | "onedark" => Some(Self::one_dark()),
            _ => None,
        }
    }

    /// Returns true if the requested theme name needs live OSC 10/11/4 terminal
    /// palette probing at startup.
    pub fn needs_terminal_probe(name: Option<&str>) -> bool {
        let Some(raw) = name else {
            return false;
        };
        let norm = raw.trim().to_ascii_lowercase().replace('_', "-");
        matches!(norm.as_str(), "terminal" | "term" | "ansi" | "auto")
    }

    /// Catppuccin Mocha-inspired dark theme (default).
    pub const fn dark() -> Self {
        Self {
            transparent: false,
            bg: Rgb::from_hex(0x1e1e2e),
            bg_alt: Rgb::from_hex(0x181825),
            bg_bar: Rgb::from_hex(0x11111b),
            bg_selected: Rgb::from_hex(0x313244),
            border: Rgb::from_hex(0x45475a),
            border_focused: Rgb::from_hex(0x89b4fa),
            fg: Rgb::from_hex(0xcdd6f4),
            fg_muted: Rgb::from_hex(0xa6adc8),
            fg_dim: Rgb::from_hex(0x6c7086),
            accent: Rgb::from_hex(0x89b4fa),
            accent_alt: Rgb::from_hex(0xcba6f7),
            warn: Rgb::from_hex(0xf9e2af),
            error: Rgb::from_hex(0xf38ba8),
            ok: Rgb::from_hex(0xa6e3a1),
            emph_add: Rgb::from_hex(0x3b7a5e),
            emph_delete: Rgb::from_hex(0x8f3f57),
            emph_change: Rgb::from_hex(0x4e74b5),
            move_bg: Rgb::from_hex(0x302748),
            move_emph: Rgb::from_hex(0x5b4490),
            move_badge_fg: Rgb::from_hex(0xcba6f7),
            search_bg: Rgb::from_hex(0x5c4d2e),
            search_fg: Rgb::from_hex(0xf9e2af),
            search_cur_bg: Rgb::from_hex(0xf9e2af),
            search_cur_fg: Rgb::from_hex(0x11111b),
            fold_bg: Rgb::from_hex(0x28293b),
            fold_fg: Rgb::from_hex(0x7f849c),
            syn_keyword: Rgb::from_hex(0xcba6f7),
            syn_string: Rgb::from_hex(0xa6e3a1),
            syn_comment: Rgb::from_hex(0x6c7086),
            syn_number: Rgb::from_hex(0xfab387),
            syn_type: Rgb::from_hex(0xf9e2af),
            syn_function: Rgb::from_hex(0x89b4fa),
            syn_macro: Rgb::from_hex(0x94e2d5),
            syn_constant: Rgb::from_hex(0xfab387),
            syn_operator: Rgb::from_hex(0x89dceb),
            syn_property: Rgb::from_hex(0xb4befe),
            syn_lifetime: Rgb::from_hex(0xf2cdcd),
            syn_heading: Rgb::from_hex(0x89b4fa),
            ribbons: RibbonPalette::dark_default(),
            minimap: MinimapPalette::dark_default(),
            graph_head_core: GraphPalette::dark_default().head_core,
            graph_lanes: GraphPalette::dark_default().lane_colors,
        }
    }

    /// Clean GitHub-inspired light theme.
    pub const fn light() -> Self {
        Self {
            transparent: false,
            bg: Rgb::from_hex(0xffffff),
            bg_alt: Rgb::from_hex(0xf6f8fa),
            bg_bar: Rgb::from_hex(0xf0f3f6),
            bg_selected: Rgb::from_hex(0xddf4ff),
            border: Rgb::from_hex(0xd0d7de),
            border_focused: Rgb::from_hex(0x0969da),
            fg: Rgb::from_hex(0x1f2328),
            fg_muted: Rgb::from_hex(0x57606a),
            fg_dim: Rgb::from_hex(0x6e7781),
            accent: Rgb::from_hex(0x0969da),
            accent_alt: Rgb::from_hex(0x8250df),
            warn: Rgb::from_hex(0x9a6700),
            error: Rgb::from_hex(0xcf222e),
            ok: Rgb::from_hex(0x1a7f37),
            emph_add: Rgb::from_hex(0xaceebb),
            emph_delete: Rgb::from_hex(0xffcecb),
            emph_change: Rgb::from_hex(0xb2d1fc),
            move_bg: Rgb::new(235, 224, 255),
            move_emph: Rgb::new(214, 194, 255),
            move_badge_fg: Rgb::new(130, 80, 223),
            search_bg: Rgb::from_hex(0xfff8c5),
            search_fg: Rgb::from_hex(0x1f2328),
            search_cur_bg: Rgb::from_hex(0xfae17d),
            search_cur_fg: Rgb::from_hex(0x1f2328),
            fold_bg: Rgb::from_hex(0xf0f3f6),
            fold_fg: Rgb::from_hex(0x57606a),
            syn_keyword: Rgb::from_hex(0xcf222e),
            syn_string: Rgb::from_hex(0x0a3069),
            syn_comment: Rgb::from_hex(0x6a737d),
            syn_number: Rgb::from_hex(0x0550ae),
            syn_type: Rgb::from_hex(0x953800),
            syn_function: Rgb::from_hex(0x8250df),
            syn_macro: Rgb::from_hex(0x953800),
            syn_constant: Rgb::from_hex(0x0550ae),
            syn_operator: Rgb::from_hex(0xcf222e),
            syn_property: Rgb::from_hex(0x0550ae),
            syn_lifetime: Rgb::from_hex(0x953800),
            syn_heading: Rgb::from_hex(0x8250df),
            ribbons: RibbonPalette::light_default(),
            minimap: MinimapPalette::light_default(),
            graph_head_core: GraphPalette::light_default().head_core,
            graph_lanes: GraphPalette::light_default().lane_colors,
        }
    }

    /// Catppuccin Latte light theme.
    pub fn catppuccin_latte() -> Self {
        Self::from_base_colors(BasePalette {
            bg: Rgb::from_hex(0xeff1f5),
            bg_alt: Rgb::from_hex(0xe6e9ef),
            bg_bar: Rgb::from_hex(0xdce0e8),
            bg_selected: Rgb::from_hex(0xccd0da),
            border: Rgb::from_hex(0xbcc0cc),
            fg: Rgb::from_hex(0x4c4f69),
            fg_muted: Rgb::from_hex(0x5c5f77),
            fg_dim: Rgb::from_hex(0x8c8fa1),
            red: Rgb::from_hex(0xd20f39),
            green: Rgb::from_hex(0x40a02b),
            yellow: Rgb::from_hex(0xdf8e1d),
            blue: Rgb::from_hex(0x1e66f5),
            magenta: Rgb::from_hex(0x8839ef),
            cyan: Rgb::from_hex(0x179299),
            orange: Rgb::from_hex(0xfe640b),
            lavender: Rgb::from_hex(0x7287fd),
        })
    }

    /// Tokyo Night theme.
    pub fn tokyo_night() -> Self {
        Self::from_base_colors(BasePalette {
            bg: Rgb::from_hex(0x1a1b26),
            bg_alt: Rgb::from_hex(0x16161e),
            bg_bar: Rgb::from_hex(0x13131a),
            bg_selected: Rgb::from_hex(0x283457),
            border: Rgb::from_hex(0x3b4261),
            fg: Rgb::from_hex(0xc0caf5),
            fg_muted: Rgb::from_hex(0xa9b1d6),
            fg_dim: Rgb::from_hex(0x565f89),
            red: Rgb::from_hex(0xf7768e),
            green: Rgb::from_hex(0x9ece6a),
            yellow: Rgb::from_hex(0xe0af68),
            blue: Rgb::from_hex(0x7aa2f7),
            magenta: Rgb::from_hex(0xbb9af7),
            cyan: Rgb::from_hex(0x7dcfff),
            orange: Rgb::from_hex(0xff9e64),
            lavender: Rgb::from_hex(0x73daca),
        })
    }

    /// Gruvbox Dark theme.
    pub fn gruvbox_dark() -> Self {
        Self::from_base_colors(BasePalette {
            bg: Rgb::from_hex(0x282828),
            bg_alt: Rgb::from_hex(0x1d2021),
            bg_bar: Rgb::from_hex(0x191b1c),
            bg_selected: Rgb::from_hex(0x3c3836),
            border: Rgb::from_hex(0x504945),
            fg: Rgb::from_hex(0xebdbb2),
            fg_muted: Rgb::from_hex(0xd5c4a1),
            fg_dim: Rgb::from_hex(0x928374),
            red: Rgb::from_hex(0xfb4934),
            green: Rgb::from_hex(0xb8bb26),
            yellow: Rgb::from_hex(0xfabd2f),
            blue: Rgb::from_hex(0x83a598),
            magenta: Rgb::from_hex(0xd3869b),
            cyan: Rgb::from_hex(0x8ec07c),
            orange: Rgb::from_hex(0xfe8019),
            lavender: Rgb::from_hex(0x83a598),
        })
    }

    /// Gruvbox Light theme.
    pub fn gruvbox_light() -> Self {
        Self::from_base_colors(BasePalette {
            bg: Rgb::from_hex(0xfbf1c7),
            bg_alt: Rgb::from_hex(0xf2e5bc),
            bg_bar: Rgb::from_hex(0xebdbb2),
            bg_selected: Rgb::from_hex(0xd5c4a1),
            border: Rgb::from_hex(0xbdae93),
            fg: Rgb::from_hex(0x3c3836),
            fg_muted: Rgb::from_hex(0x504945),
            fg_dim: Rgb::from_hex(0x7c6f64),
            red: Rgb::from_hex(0x9d0006),
            green: Rgb::from_hex(0x79740e),
            yellow: Rgb::from_hex(0xb57614),
            blue: Rgb::from_hex(0x076678),
            magenta: Rgb::from_hex(0x8f3f71),
            cyan: Rgb::from_hex(0x427b58),
            orange: Rgb::from_hex(0xaf3a03),
            lavender: Rgb::from_hex(0x076678),
        })
    }

    /// Nord theme.
    pub fn nord() -> Self {
        Self::from_base_colors(BasePalette {
            bg: Rgb::from_hex(0x2e3440),
            bg_alt: Rgb::from_hex(0x272c36),
            bg_bar: Rgb::from_hex(0x232831),
            bg_selected: Rgb::from_hex(0x3b4252),
            border: Rgb::from_hex(0x4c566a),
            fg: Rgb::from_hex(0xd8dee9),
            fg_muted: Rgb::from_hex(0xe5e9f0),
            fg_dim: Rgb::from_hex(0x7b88a1),
            red: Rgb::from_hex(0xbf616a),
            green: Rgb::from_hex(0xa3be8c),
            yellow: Rgb::from_hex(0xebcb8b),
            blue: Rgb::from_hex(0x81a1c1),
            magenta: Rgb::from_hex(0xb48ead),
            cyan: Rgb::from_hex(0x88c0d0),
            orange: Rgb::from_hex(0xd08770),
            lavender: Rgb::from_hex(0x8fbcbb),
        })
    }

    /// Rosé Pine theme.
    pub fn rose_pine() -> Self {
        Self::from_base_colors(BasePalette {
            bg: Rgb::from_hex(0x191724),
            bg_alt: Rgb::from_hex(0x1f1d2e),
            bg_bar: Rgb::from_hex(0x14121d),
            bg_selected: Rgb::from_hex(0x26233a),
            border: Rgb::from_hex(0x403d52),
            fg: Rgb::from_hex(0xe0def4),
            fg_muted: Rgb::from_hex(0x908caa),
            fg_dim: Rgb::from_hex(0x6e6a86),
            red: Rgb::from_hex(0xeb6f92),
            green: Rgb::from_hex(0x9ccfd8),
            yellow: Rgb::from_hex(0xf6c177),
            blue: Rgb::from_hex(0x31748f),
            magenta: Rgb::from_hex(0xc4a7e7),
            cyan: Rgb::from_hex(0x9ccfd8),
            orange: Rgb::from_hex(0xebbcba),
            lavender: Rgb::from_hex(0xc4a7e7),
        })
    }

    /// Kanagawa Wave theme.
    pub fn kanagawa() -> Self {
        Self::from_base_colors(BasePalette {
            bg: Rgb::from_hex(0x1f1f28),
            bg_alt: Rgb::from_hex(0x16161d),
            bg_bar: Rgb::from_hex(0x121218),
            bg_selected: Rgb::from_hex(0x2d4f67),
            border: Rgb::from_hex(0x54546d),
            fg: Rgb::from_hex(0xdcd7ba),
            fg_muted: Rgb::from_hex(0xc8c093),
            fg_dim: Rgb::from_hex(0x727169),
            red: Rgb::from_hex(0xe82424),
            green: Rgb::from_hex(0x98bb6c),
            yellow: Rgb::from_hex(0xe6c384),
            blue: Rgb::from_hex(0x7e9cd8),
            magenta: Rgb::from_hex(0x957fb8),
            cyan: Rgb::from_hex(0x7aa89f),
            orange: Rgb::from_hex(0xffa066),
            lavender: Rgb::from_hex(0x7fb4ca),
        })
    }

    /// Dracula theme.
    pub fn dracula() -> Self {
        Self::from_base_colors(BasePalette {
            bg: Rgb::from_hex(0x282a36),
            bg_alt: Rgb::from_hex(0x21222c),
            bg_bar: Rgb::from_hex(0x191a21),
            bg_selected: Rgb::from_hex(0x44475a),
            border: Rgb::from_hex(0x6272a4),
            fg: Rgb::from_hex(0xf8f8f2),
            fg_muted: Rgb::from_hex(0xd6d8e5),
            fg_dim: Rgb::from_hex(0x6272a4),
            red: Rgb::from_hex(0xff5555),
            green: Rgb::from_hex(0x50fa7b),
            yellow: Rgb::from_hex(0xf1fa8c),
            blue: Rgb::from_hex(0x8be9fd),
            magenta: Rgb::from_hex(0xbd93f9),
            cyan: Rgb::from_hex(0x8be9fd),
            orange: Rgb::from_hex(0xffb86c),
            lavender: Rgb::from_hex(0xff79c6),
        })
    }

    /// Atom One Dark theme.
    pub fn one_dark() -> Self {
        Self::from_base_colors(BasePalette {
            bg: Rgb::from_hex(0x282c34),
            bg_alt: Rgb::from_hex(0x21252b),
            bg_bar: Rgb::from_hex(0x1b1f27),
            bg_selected: Rgb::from_hex(0x3e4451),
            border: Rgb::from_hex(0x4b5263),
            fg: Rgb::from_hex(0xabb2bf),
            fg_muted: Rgb::from_hex(0x828997),
            fg_dim: Rgb::from_hex(0x5c6370),
            red: Rgb::from_hex(0xe06c75),
            green: Rgb::from_hex(0x98c379),
            yellow: Rgb::from_hex(0xe5c07b),
            blue: Rgb::from_hex(0x61afef),
            magenta: Rgb::from_hex(0xc678dd),
            cyan: Rgb::from_hex(0x56b6c2),
            orange: Rgb::from_hex(0xd19a66),
            lavender: Rgb::from_hex(0x61afef),
        })
    }

    /// Derive a cohesive theme directly from the terminal's queried OSC
    /// 10 (fg), OSC 11 (bg), and OSC 4;0..15 (ANSI 16-color) palette.
    ///
    /// Automatically detects dark vs light polarity from the terminal's actual
    /// background luminance, blends readable semantic diff bands/emphasis into
    /// `bg`, and maps syntax/graph/minimap accents straight to the terminal's
    /// palette. Falls back cleanly via `$COLORFGBG` → `dark()` / `light()` when
    /// OSC probing is unavailable.
    pub fn from_terminal_palette(pal: &TerminalPalette, fallback_dark: bool) -> Self {
        let default_dark = detect_colorfgbg_is_dark().unwrap_or(fallback_dark);
        if pal.is_empty() {
            return if default_dark {
                Self::dark()
            } else {
                Self::light()
            };
        }

        let bg = pal.bg.unwrap_or_else(|| {
            if default_dark {
                Rgb::from_hex(0x1e1e2e)
            } else {
                Rgb::from_hex(0xffffff)
            }
        });
        let is_dark = bg.luminance() < 0.5;
        let fg = pal.fg.unwrap_or_else(|| {
            if is_dark {
                Rgb::from_hex(0xd8dee9)
            } else {
                Rgb::from_hex(0x1f2328)
            }
        });

        let fallback = if is_dark { Self::dark() } else { Self::light() };
        let red = pal.ansi[1].or(pal.ansi[9]).unwrap_or(fallback.error);
        let green = pal.ansi[2].or(pal.ansi[10]).unwrap_or(fallback.ok);
        let yellow = pal.ansi[3].or(pal.ansi[11]).unwrap_or(fallback.warn);
        let blue = pal.ansi[4].or(pal.ansi[12]).unwrap_or(fallback.accent);
        let magenta = pal.ansi[5].or(pal.ansi[13]).unwrap_or(fallback.accent_alt);
        let cyan = pal.ansi[6].or(pal.ansi[14]).unwrap_or(fallback.syn_operator);
        let orange = pal.ansi[9]
            .filter(|&c| c != red)
            .unwrap_or_else(|| red.mix(yellow, 0.52));
        let lavender = pal.ansi[12]
            .filter(|&c| c != blue)
            .unwrap_or_else(|| blue.mix(magenta, 0.45));

        let (bg_alt, bg_bar, bg_selected, border) = if is_dark {
            // If the terminal background is pure/near black, gently lift alt/bar
            // surfaces so chrome stays distinguishable in opaque mode.
            let near_black = bg.luminance() < 0.008;
            let alt = if near_black {
                bg.mix(fg, 0.04)
            } else {
                bg.mix(Rgb::new(0, 0, 0), 0.18)
            };
            let bar = if near_black {
                bg.mix(fg, 0.07)
            } else {
                bg.mix(Rgb::new(0, 0, 0), 0.34)
            };
            (alt, bar, bg.mix(fg, 0.13), bg.mix(fg, 0.24))
        } else {
            (
                bg.mix(fg, 0.04),
                bg.mix(fg, 0.08),
                bg.mix(blue, 0.16),
                bg.mix(fg, 0.18),
            )
        };

        let fg_muted = fg.mix(bg, 0.24);
        let fg_dim = pal.ansi[8]
            .filter(|c| (c.luminance() - bg.luminance()).abs() > 0.06)
            .unwrap_or_else(|| fg.mix(bg, 0.46));

        let mut theme = Self::from_base_colors(BasePalette {
            bg,
            bg_alt,
            bg_bar,
            bg_selected,
            border,
            fg,
            fg_muted,
            fg_dim,
            red,
            green,
            yellow,
            blue,
            magenta,
            cyan,
            orange,
            lavender,
        });

        // Use bright ANSI colors for secondary graph lanes when provided.
        theme.graph_lanes = [
            blue,
            green,
            magenta,
            orange,
            cyan,
            red,
            yellow,
            pal.ansi[14].or(pal.ansi[12]).unwrap_or(lavender),
        ];
        theme
    }

    fn from_base_colors(p: BasePalette) -> Self {
        let is_dark = p.bg.luminance() < 0.5;
        let band_mix = if is_dark { 0.22 } else { 0.16 };
        let emph_mix = if is_dark { 0.40 } else { 0.32 };
        let move_mix = if is_dark { 0.20 } else { 0.14 };
        let move_emph_mix = if is_dark { 0.36 } else { 0.28 };

        let add_fill = p.bg.mix(p.green, band_mix);
        let del_fill = p.bg.mix(p.red, band_mix);
        let chg_fill = p.bg.mix(p.blue, band_mix);
        let move_bg = p.bg.mix(p.magenta, move_mix);

        let ribbons = RibbonPalette {
            add: RibbonColors {
                fill: add_fill,
                border: Some(if is_dark { add_fill } else { p.green }),
                insertion: None,
            },
            delete: RibbonColors {
                fill: del_fill,
                border: Some(if is_dark { del_fill } else { p.red }),
                insertion: None,
            },
            change: RibbonColors {
                fill: chg_fill,
                border: Some(if is_dark { chg_fill } else { p.blue }),
                insertion: None,
            },
            moved: RibbonColors {
                fill: move_bg,
                border: Some(p.magenta),
                insertion: None,
            },
        };

        let minimap = MinimapPalette {
            track_bg: None,
            add: p.green,
            delete: p.red,
            change: p.blue,
            active_border: p.yellow,
            viewport_fill: p.fg,
            viewport_border: p.fg_dim,
            cursor: if is_dark { p.fg } else { p.yellow },
        };

        let search_bg = p.bg.mix(p.yellow, if is_dark { 0.30 } else { 0.28 });
        let fold_bg = p.bg.mix(p.fg, if is_dark { 0.06 } else { 0.05 });

        Self {
            transparent: false,
            bg: p.bg,
            bg_alt: p.bg_alt,
            bg_bar: p.bg_bar,
            bg_selected: p.bg_selected,
            border: p.border,
            border_focused: p.blue,
            fg: p.fg,
            fg_muted: p.fg_muted,
            fg_dim: p.fg_dim,
            accent: p.blue,
            accent_alt: p.magenta,
            warn: p.yellow,
            error: p.red,
            ok: p.green,
            emph_add: p.bg.mix(p.green, emph_mix),
            emph_delete: p.bg.mix(p.red, emph_mix),
            emph_change: p.bg.mix(p.blue, emph_mix),
            move_bg,
            move_emph: p.bg.mix(p.magenta, move_emph_mix),
            move_badge_fg: p.magenta,
            search_bg,
            search_fg: if is_dark { p.yellow } else { p.fg },
            search_cur_bg: p.yellow,
            search_cur_fg: p.bg_bar,
            fold_bg,
            fold_fg: p.fg_dim,
            syn_keyword: p.magenta,
            syn_string: p.green,
            syn_comment: p.fg_dim,
            syn_number: p.orange,
            syn_type: p.yellow,
            syn_function: p.blue,
            syn_macro: p.cyan,
            syn_constant: p.orange,
            syn_operator: p.cyan,
            syn_property: p.lavender,
            syn_lifetime: p.red.mix(p.fg, 0.35),
            syn_heading: p.blue,
            ribbons,
            minimap,
            graph_head_core: p.yellow,
            graph_lanes: [
                p.blue,
                p.green,
                p.magenta,
                p.orange,
                p.cyan,
                p.red,
                p.yellow,
                p.lavender,
            ],
        }
    }

    /// Load the pager theme for `dark`/`light`, automatically overlaying the
    /// Neovim colorscheme snapshot cached by `diffbandit.nvim`
    /// (`pager-theme-<dark|light>.json`) when present on disk.
    pub fn load_pager(dark: bool) -> Self {
        let mut theme = if dark { Self::dark() } else { Self::light() };
        let Some(path) = pager_theme_cache_path(dark) else {
            return theme;
        };
        let Ok(raw) = std::fs::read_to_string(path) else {
            return theme;
        };
        let Ok(val) = diffbandit_vcs::json::JsonValue::parse(&raw) else {
            return theme;
        };
        theme.apply_pager_json(&val);
        theme
    }

    /// Load `diffbandit.nvim`'s cached colorscheme snapshot for the TUI, falling
    /// back cleanly to `dark()`/`light()` if no cache file exists yet.
    pub fn load_nvim(dark: bool) -> Self {
        let mut theme = Self::load_pager(dark);
        let is_dark = theme.bg.luminance() < 0.5;
        // Derive complementary surface tones from the Neovim Normal background
        // so sidebar, selection, and cursor highlights stay cohesive.
        if is_dark {
            theme.bg_alt = theme.bg.mix(Rgb::new(0, 0, 0), 0.16);
            theme.bg_selected = theme.bg.mix(theme.fg, 0.13);
        } else {
            theme.bg_alt = theme.bg.mix(theme.fg, 0.04);
            theme.bg_selected = theme.bg.mix(theme.accent, 0.16);
        }
        theme.border_focused = theme.accent;
        theme.minimap.add = theme.ok;
        theme.minimap.delete = theme.error;
        theme.minimap.change = theme.accent;
        theme.graph_lanes = [
            theme.accent,
            theme.ok,
            theme.accent_alt,
            theme.syn_number,
            theme.syn_operator,
            theme.error,
            theme.warn,
            theme.syn_property,
        ];
        theme
    }

    pub(crate) fn apply_pager_json(&mut self, val: &diffbandit_vcs::json::JsonValue) {
        let rgb = |key: &str| -> Option<Rgb> { parse_rgb_array(val.get(key)?) };
        let syn = |key: &str| -> Option<Rgb> { parse_rgb_array(val.path(&["syntax", key])?) };

        if let Some(c) = rgb("normal_bg") {
            self.bg = c;
        }
        if let Some(c) = rgb("normal_fg") {
            self.fg = c;
        }
        if let Some(c) = rgb("add_bg") {
            self.ribbons.add.fill = c;
        }
        if let Some(c) = rgb("add_stroke") {
            self.ribbons.add.border = Some(c);
        }
        if let Some(c) = rgb("delete_bg") {
            self.ribbons.delete.fill = c;
        }
        if let Some(c) = rgb("delete_stroke") {
            self.ribbons.delete.border = Some(c);
        }
        if let Some(c) = rgb("change_bg") {
            self.ribbons.change.fill = c;
        }
        if let Some(c) = rgb("change_stroke") {
            self.ribbons.change.border = Some(c);
        }
        if let Some(c) = rgb("change_emph_bg") {
            self.emph_change = c;
        }
        if let Some(c) = rgb("move_bg") {
            self.move_bg = c;
            self.ribbons.moved.fill = c;
        }
        if let Some(c) = rgb("move_emph_bg") {
            self.move_emph = c;
        }
        if let Some(c) = rgb("move_stroke") {
            self.ribbons.moved.border = Some(c);
        }
        if let Some(c) = rgb("move_badge") {
            self.move_badge_fg = c;
        }
        if let Some(c) = rgb("add_badge") {
            self.ok = c;
        }
        if let Some(c) = rgb("delete_badge") {
            self.error = c;
        }
        if let Some(c) = rgb("change_badge") {
            self.accent = c;
        }
        if let Some(c) = rgb("line_nr_fg") {
            self.fg_dim = c;
        }
        if let Some(c) = rgb("line_nr_band_fg") {
            self.fg_muted = c;
        }
        if let Some(c) = rgb("border_fg") {
            self.border = c;
        }
        if let Some(c) = rgb("header_bg") {
            self.bg_bar = c;
        }
        if let Some(c) = rgb("fold_bg") {
            self.fold_bg = c;
        }
        if let Some(c) = rgb("fold_fg") {
            self.fold_fg = c;
        }
        if let Some(c) = rgb("accent_fg") {
            self.accent = c;
        }
        if let Some(c) = rgb("ref_fg") {
            self.accent_alt = c;
        }
        if let Some(c) = syn("comment") {
            self.syn_comment = c;
        }
        if let Some(c) = syn("keyword") {
            self.syn_keyword = c;
        }
        if let Some(c) = syn("func") {
            self.syn_function = c;
            self.syn_heading = c;
        }
        if let Some(c) = syn("str") {
            self.syn_string = c;
        }
        if let Some(c) = syn("number") {
            self.syn_number = c;
        }
        if let Some(c) = syn("constant") {
            self.syn_constant = c;
        }
        if let Some(c) = syn("type") {
            self.syn_type = c;
        }
        if let Some(c) = syn("property") {
            self.syn_property = c;
        }
        if let Some(c) = syn("operator") {
            self.syn_operator = c;
        }
        if let Some(c) = syn("builtin") {
            self.syn_macro = c;
        }
    }
}

struct BasePalette {
    bg: Rgb,
    bg_alt: Rgb,
    bg_bar: Rgb,
    bg_selected: Rgb,
    border: Rgb,
    fg: Rgb,
    fg_muted: Rgb,
    fg_dim: Rgb,
    red: Rgb,
    green: Rgb,
    yellow: Rgb,
    blue: Rgb,
    magenta: Rgb,
    cyan: Rgb,
    orange: Rgb,
    lavender: Rgb,
}

fn parse_rgb_array(v: &diffbandit_vcs::json::JsonValue) -> Option<Rgb> {
    let arr = v.as_array()?;
    if arr.len() != 3 {
        return None;
    }
    let r = u8::try_from(arr[0].as_i64()?).ok()?;
    let g = u8::try_from(arr[1].as_i64()?).ok()?;
    let b = u8::try_from(arr[2].as_i64()?).ok()?;
    Some(Rgb::new(r, g, b))
}

fn pager_theme_cache_path(dark: bool) -> Option<std::path::PathBuf> {
    let app = std::env::var("DIFFBANDIT_NVIM_APPNAME")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("NVIM_APPNAME").ok().filter(|s| !s.is_empty()))
        .unwrap_or_else(|| "nvim".to_string());
    let base = std::env::var("XDG_CACHE_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var("HOME")
                .ok()
                .filter(|s| !s.is_empty())
                .map(|h| std::path::PathBuf::from(h).join(".cache"))
        })?;
    let name = if dark {
        "pager-theme-dark.json"
    } else {
        "pager-theme-light.json"
    };
    Some(base.join(app).join("diffbandit").join(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_all_static_builtin_presets() {
        for &name in BUILTIN_THEME_NAMES {
            if matches!(name, "terminal" | "nvim") {
                continue;
            }
            assert!(
                Theme::builtin_static(name).is_some(),
                "missing builtin theme {name:?}"
            );
        }
        assert!(Theme::builtin_static("TOKYO_NIGHT").is_some());
        assert!(Theme::builtin_static("unknown-theme").is_none());
    }

    #[test]
    fn derives_dark_and_light_themes_from_terminal_osc_palette() {
        let mut dark_pal = TerminalPalette {
            fg: Some(Rgb::from_hex(0xebdbb2)),
            bg: Some(Rgb::from_hex(0x282828)),
            ansi: [None; 16],
        };
        dark_pal.ansi[1] = Some(Rgb::from_hex(0xfb4934));
        dark_pal.ansi[2] = Some(Rgb::from_hex(0xb8bb26));
        dark_pal.ansi[4] = Some(Rgb::from_hex(0x83a598));
        dark_pal.ansi[5] = Some(Rgb::from_hex(0xd3869b));

        let dark_t = Theme::from_terminal_palette(&dark_pal, true);
        assert_eq!(dark_t.bg, Rgb::from_hex(0x282828));
        assert_eq!(dark_t.fg, Rgb::from_hex(0xebdbb2));
        assert_eq!(dark_t.ok, Rgb::from_hex(0xb8bb26));
        assert_eq!(dark_t.error, Rgb::from_hex(0xfb4934));
        assert_eq!(dark_t.accent, Rgb::from_hex(0x83a598));
        assert_eq!(dark_t.syn_keyword, Rgb::from_hex(0xd3869b));
        // Diff band fill must be blended between bg and green, not raw neon green.
        assert_ne!(dark_t.ribbons.add.fill, dark_t.bg);
        assert_ne!(dark_t.ribbons.add.fill, dark_t.ok);

        let mut light_pal = TerminalPalette {
            fg: Some(Rgb::from_hex(0x3c3836)),
            bg: Some(Rgb::from_hex(0xfbf1c7)),
            ansi: [None; 16],
        };
        light_pal.ansi[2] = Some(Rgb::from_hex(0x79740e));
        light_pal.ansi[4] = Some(Rgb::from_hex(0x076678));
        let light_t = Theme::from_terminal_palette(&light_pal, true);
        assert_eq!(light_t.bg, Rgb::from_hex(0xfbf1c7));
        assert!(light_t.bg_alt.luminance() < light_t.bg.luminance());
        assert_eq!(light_t.accent, Rgb::from_hex(0x076678));
    }

    #[test]
    fn transparent_surfaces_omit_bg_while_keeping_reference_rgb() {
        let mut t = Theme::dark();
        assert_eq!(t.surface_bg(), Some(t.bg));
        assert_eq!(t.surface_bg_alt(), Some(t.bg_alt));
        assert_eq!(t.surface_bg_bar(), Some(t.bg_bar));

        t.transparent = true;
        assert_eq!(t.surface_bg(), None);
        assert_eq!(t.surface_bg_alt(), None);
        assert_eq!(t.surface_bg_bar(), None);
        assert_eq!(t.bg, Rgb::from_hex(0x1e1e2e));
    }
}
