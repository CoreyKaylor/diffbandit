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
        }
    }

    pub const fn light() -> Self {
        Self {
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
            minimap: MinimapPalette::dark_default(),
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

    fn apply_pager_json(&mut self, val: &diffbandit_vcs::json::JsonValue) {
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
