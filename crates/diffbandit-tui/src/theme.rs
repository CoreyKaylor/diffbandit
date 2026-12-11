//! Cohesive dark theme (Catppuccin Mocha-inspired) shared across panes, syntax
//! tinting, Kitty bezier ribbons, and pixel-resolution overview minimaps.

use diffbandit_gfx::{MinimapPalette, Rgb, RibbonPalette};

#[derive(Debug, Clone, Copy)]
pub struct Theme {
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
}

impl Theme {
    pub const fn dark() -> Self {
        Self {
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
            emph_add: Rgb::from_hex(0x416e58),
            emph_delete: Rgb::from_hex(0x753c4d),
            emph_change: Rgb::from_hex(0x3f5b8a),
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
        }
    }
}
