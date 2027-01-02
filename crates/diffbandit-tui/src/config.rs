//! Zero-dependency XDG config (`config.toml`) and custom theme loader.
//!
//! Resolution precedence:
//!   CLI flags > `DIFFBANDIT_*` env vars > `config.toml` > defaults
//!
//! Config file lookup:
//!   1. `$DIFFBANDIT_CONFIG` (if set and non-empty)
//!   2. `$XDG_CONFIG_HOME/diffbandit/config.toml`
//!   3. `~/.config/diffbandit/config.toml` (or `%APPDATA%\diffbandit\config.toml` on Windows)
//!
//! Custom theme files:
//!   - Explicit path (contains `/`, `\`, or ends with `.toml`/`.json`)
//!   - `$XDG_CONFIG_HOME/diffbandit/themes/<name>.toml` (or `.json`)

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use diffbandit_gfx::Rgb;

use crate::cli::RendererMode;
use crate::detect::{detect_colorfgbg_is_dark, TerminalPalette};
use crate::theme::{Theme, BUILTIN_THEME_NAMES};

#[derive(Debug, Clone, Default)]
pub struct AppConfig {
    pub renderer: Option<RendererMode>,
    pub cell_wedges: Option<bool>,
    pub fold: Option<bool>,
    pub fold_context: Option<usize>,
    pub log_page_size: Option<usize>,
    pub ignore_whitespace: Option<bool>,
    pub theme_name: Option<String>,
    pub transparent: Option<bool>,
    pub theme_overrides: ThemeOverrides,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThemeOverrides {
    pub base: Option<String>,
    pub transparent: Option<bool>,
    pub bg: Option<Rgb>,
    pub bg_alt: Option<Rgb>,
    pub bg_bar: Option<Rgb>,
    pub bg_selected: Option<Rgb>,
    pub border: Option<Rgb>,
    pub border_focused: Option<Rgb>,
    pub fg: Option<Rgb>,
    pub fg_muted: Option<Rgb>,
    pub fg_dim: Option<Rgb>,
    pub accent: Option<Rgb>,
    pub accent_alt: Option<Rgb>,
    pub warn: Option<Rgb>,
    pub error: Option<Rgb>,
    pub ok: Option<Rgb>,
    pub emph_add: Option<Rgb>,
    pub emph_delete: Option<Rgb>,
    pub emph_change: Option<Rgb>,
    pub move_bg: Option<Rgb>,
    pub move_emph: Option<Rgb>,
    pub move_badge_fg: Option<Rgb>,
    pub search_bg: Option<Rgb>,
    pub search_fg: Option<Rgb>,
    pub search_cur_bg: Option<Rgb>,
    pub search_cur_fg: Option<Rgb>,
    pub fold_bg: Option<Rgb>,
    pub fold_fg: Option<Rgb>,
    pub syn_keyword: Option<Rgb>,
    pub syn_string: Option<Rgb>,
    pub syn_comment: Option<Rgb>,
    pub syn_number: Option<Rgb>,
    pub syn_type: Option<Rgb>,
    pub syn_function: Option<Rgb>,
    pub syn_macro: Option<Rgb>,
    pub syn_constant: Option<Rgb>,
    pub syn_operator: Option<Rgb>,
    pub syn_property: Option<Rgb>,
    pub syn_lifetime: Option<Rgb>,
    pub syn_heading: Option<Rgb>,
    pub ribbon_add: Option<Rgb>,
    pub ribbon_add_border: Option<Rgb>,
    pub ribbon_add_insertion: Option<Rgb>,
    pub ribbon_delete: Option<Rgb>,
    pub ribbon_delete_border: Option<Rgb>,
    pub ribbon_delete_insertion: Option<Rgb>,
    pub ribbon_change: Option<Rgb>,
    pub ribbon_change_border: Option<Rgb>,
    pub ribbon_moved: Option<Rgb>,
    pub ribbon_moved_border: Option<Rgb>,
    pub minimap_add: Option<Rgb>,
    pub minimap_delete: Option<Rgb>,
    pub minimap_change: Option<Rgb>,
    pub minimap_active_border: Option<Rgb>,
    pub minimap_viewport_fill: Option<Rgb>,
    pub minimap_viewport_border: Option<Rgb>,
    pub minimap_cursor: Option<Rgb>,
    pub graph_head_core: Option<Rgb>,
    pub graph_lanes: Option<Vec<Rgb>>,
}

impl ThemeOverrides {
    pub fn apply_to(&self, t: &mut Theme) {
        if let Some(c) = self.bg {
            t.bg = c;
        }
        if let Some(c) = self.bg_alt {
            t.bg_alt = c;
        }
        if let Some(c) = self.bg_bar {
            t.bg_bar = c;
        }
        if let Some(c) = self.bg_selected {
            t.bg_selected = c;
        }
        if let Some(c) = self.border {
            t.border = c;
        }
        if let Some(c) = self.border_focused {
            t.border_focused = c;
        }
        if let Some(c) = self.fg {
            t.fg = c;
        }
        if let Some(c) = self.fg_muted {
            t.fg_muted = c;
        }
        if let Some(c) = self.fg_dim {
            t.fg_dim = c;
        }
        if let Some(c) = self.accent {
            t.accent = c;
        }
        if let Some(c) = self.accent_alt {
            t.accent_alt = c;
        }
        if let Some(c) = self.warn {
            t.warn = c;
        }
        if let Some(c) = self.error {
            t.error = c;
        }
        if let Some(c) = self.ok {
            t.ok = c;
        }
        if let Some(c) = self.emph_add {
            t.emph_add = c;
        }
        if let Some(c) = self.emph_delete {
            t.emph_delete = c;
        }
        if let Some(c) = self.emph_change {
            t.emph_change = c;
        }
        if let Some(c) = self.move_bg {
            t.move_bg = c;
            t.ribbons.moved.fill = c;
        }
        if let Some(c) = self.move_emph {
            t.move_emph = c;
        }
        if let Some(c) = self.move_badge_fg {
            t.move_badge_fg = c;
        }
        if let Some(c) = self.search_bg {
            t.search_bg = c;
        }
        if let Some(c) = self.search_fg {
            t.search_fg = c;
        }
        if let Some(c) = self.search_cur_bg {
            t.search_cur_bg = c;
        }
        if let Some(c) = self.search_cur_fg {
            t.search_cur_fg = c;
        }
        if let Some(c) = self.fold_bg {
            t.fold_bg = c;
        }
        if let Some(c) = self.fold_fg {
            t.fold_fg = c;
        }
        if let Some(c) = self.syn_keyword {
            t.syn_keyword = c;
        }
        if let Some(c) = self.syn_string {
            t.syn_string = c;
        }
        if let Some(c) = self.syn_comment {
            t.syn_comment = c;
        }
        if let Some(c) = self.syn_number {
            t.syn_number = c;
        }
        if let Some(c) = self.syn_type {
            t.syn_type = c;
        }
        if let Some(c) = self.syn_function {
            t.syn_function = c;
        }
        if let Some(c) = self.syn_macro {
            t.syn_macro = c;
        }
        if let Some(c) = self.syn_constant {
            t.syn_constant = c;
        }
        if let Some(c) = self.syn_operator {
            t.syn_operator = c;
        }
        if let Some(c) = self.syn_property {
            t.syn_property = c;
        }
        if let Some(c) = self.syn_lifetime {
            t.syn_lifetime = c;
        }
        if let Some(c) = self.syn_heading {
            t.syn_heading = c;
        }
        if let Some(c) = self.ribbon_add {
            t.ribbons.add.fill = c;
            if self.ribbon_add_border.is_none() {
                t.ribbons.add.border = Some(c);
            }
        }
        if let Some(c) = self.ribbon_add_border {
            t.ribbons.add.border = Some(c);
        }
        if let Some(c) = self.ribbon_add_insertion {
            t.ribbons.add.insertion = Some(c);
        }
        if let Some(c) = self.ribbon_delete {
            t.ribbons.delete.fill = c;
            if self.ribbon_delete_border.is_none() {
                t.ribbons.delete.border = Some(c);
            }
        }
        if let Some(c) = self.ribbon_delete_border {
            t.ribbons.delete.border = Some(c);
        }
        if let Some(c) = self.ribbon_delete_insertion {
            t.ribbons.delete.insertion = Some(c);
        }
        if let Some(c) = self.ribbon_change {
            t.ribbons.change.fill = c;
            if self.ribbon_change_border.is_none() {
                t.ribbons.change.border = Some(c);
            }
        }
        if let Some(c) = self.ribbon_change_border {
            t.ribbons.change.border = Some(c);
        }
        if let Some(c) = self.ribbon_moved {
            t.ribbons.moved.fill = c;
        }
        if let Some(c) = self.ribbon_moved_border {
            t.ribbons.moved.border = Some(c);
        }
        if let Some(c) = self.minimap_add {
            t.minimap.add = c;
        }
        if let Some(c) = self.minimap_delete {
            t.minimap.delete = c;
        }
        if let Some(c) = self.minimap_change {
            t.minimap.change = c;
        }
        if let Some(c) = self.minimap_active_border {
            t.minimap.active_border = c;
        }
        if let Some(c) = self.minimap_viewport_fill {
            t.minimap.viewport_fill = c;
        }
        if let Some(c) = self.minimap_viewport_border {
            t.minimap.viewport_border = c;
        }
        if let Some(c) = self.minimap_cursor {
            t.minimap.cursor = c;
        }
        if let Some(c) = self.graph_head_core {
            t.graph_head_core = c;
        }
        if let Some(ref lanes) = self.graph_lanes {
            if !lanes.is_empty() {
                for i in 0..8 {
                    t.graph_lanes[i] = lanes[i % lanes.len()];
                }
            }
        }
    }
}

/// Resolve the XDG config directory for DiffBandit (`~/.config/diffbandit`).
pub fn config_dir() -> Option<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.trim().is_empty() {
            return Some(PathBuf::from(xdg).join("diffbandit"));
        }
    }
    #[cfg(windows)]
    if let Ok(appdata) = std::env::var("APPDATA") {
        if !appdata.trim().is_empty() {
            return Some(PathBuf::from(appdata).join("diffbandit"));
        }
    }
    std::env::var("HOME")
        .ok()
        .filter(|h| !h.trim().is_empty())
        .map(|h| PathBuf::from(h).join(".config").join("diffbandit"))
}

/// Resolve the config file path (`$DIFFBANDIT_CONFIG` or `<config_dir>/config.toml`).
pub fn config_file_path() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("DIFFBANDIT_CONFIG") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    config_dir().map(|d| d.join("config.toml"))
}

/// Load `config.toml` if it exists on disk. Missing config is not an error.
pub fn load_config() -> Result<AppConfig, String> {
    let Some(path) = config_file_path() else {
        return Ok(AppConfig::default());
    };
    if !path.exists() {
        return Ok(AppConfig::default());
    }
    let raw = std::fs::read_to_string(&path)
        .map_err(|e| format!("failed to read config {}: {e}", path.display()))?;
    parse_config_toml(&raw).map_err(|e| format!("{}: {e}", path.display()))
}

/// Parse a `config.toml` document into [`AppConfig`].
pub fn parse_config_toml(input: &str) -> Result<AppConfig, String> {
    let doc = parse_toml(input)?;
    let mut cfg = AppConfig::default();

    // Top-level or [ui] general options.
    for sec in ["", "ui"] {
        if let Some(table) = doc.get(sec) {
            if let Some(v) = table.get("renderer") {
                cfg.renderer = Some(parse_renderer_val(v)?);
            }
            if let Some(v) = table.get("cell_wedges") {
                cfg.cell_wedges = Some(v.as_bool("cell_wedges")?);
            }
            if let Some(v) = table.get("fold") {
                cfg.fold = Some(v.as_bool("fold")?);
            }
            if let Some(v) = table.get("fold_context") {
                cfg.fold_context = Some(v.as_usize("fold_context")?);
            }
            if let Some(v) = table.get("ignore_whitespace") {
                cfg.ignore_whitespace = Some(v.as_bool("ignore_whitespace")?);
            }
            if let Some(v) = table.get("transparent") {
                cfg.transparent = Some(v.as_bool("transparent")?);
            }
            if sec.is_empty() {
                if let Some(v) = table.get("theme") {
                    cfg.theme_name = Some(v.as_str("theme")?.to_string());
                }
            }
        }
    }

    if let Some(table) = doc.get("log") {
        if let Some(v) = table.get("page_size") {
            let n = v.as_usize("log.page_size")?;
            if n == 0 {
                return Err("log.page_size must be at least 1".to_string());
            }
            cfg.log_page_size = Some(n);
        }
    }

    if let Some(table) = doc.get("theme") {
        if let Some(v) = table.get("name") {
            cfg.theme_name = Some(v.as_str("theme.name")?.to_string());
        }
        if let Some(v) = table.get("transparent") {
            cfg.transparent = Some(v.as_bool("theme.transparent")?);
        }
    }

    cfg.theme_overrides = extract_theme_overrides(&doc, true)?;
    Ok(cfg)
}

/// Parse a standalone custom theme file (`.toml` or `.json`).
pub fn parse_theme_file(path: &Path) -> Result<ThemeOverrides, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read theme {}: {e}", path.display()))?;
    if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("json"))
    {
        let val = diffbandit_vcs::json::JsonValue::parse(&raw)
            .map_err(|e| format!("{}: invalid JSON theme: {e}", path.display()))?;
        return parse_theme_json_overrides(&val)
            .map_err(|e| format!("{}: {e}", path.display()));
    }
    let doc = parse_toml(&raw).map_err(|e| format!("{}: {e}", path.display()))?;
    extract_theme_overrides(&doc, false).map_err(|e| format!("{}: {e}", path.display()))
}

fn find_custom_theme_path(name: &str) -> Option<PathBuf> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return None;
    }
    let looks_like_path = trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.ends_with(".toml")
        || trimmed.ends_with(".json");
    if looks_like_path {
        let p = expand_tilde(trimmed);
        return Some(p);
    }
    let dir = config_dir()?.join("themes");
    for ext in ["toml", "json"] {
        let candidate = dir.join(format!("{trimmed}.{ext}"));
        if candidate.exists() {
            return Some(candidate);
        }
    }
    None
}

fn expand_tilde(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(path)
}

/// Inspect whether the configured theme (including `DIFFBANDIT_THEME` or a
/// custom theme file's `base = "terminal"`) requires an OSC 10/11/4 terminal
/// palette probe.
pub fn theme_needs_terminal_probe(requested_name: Option<&str>, cfg: &AppConfig) -> bool {
    let env_theme = std::env::var("DIFFBANDIT_THEME")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let name = requested_name
        .or(env_theme.as_deref())
        .or(cfg.theme_name.as_deref());
    if Theme::needs_terminal_probe(name) {
        return true;
    }
    if let Some(n) = name {
        if Theme::builtin_static(n).is_none() {
            if let Some(path) = find_custom_theme_path(n) {
                if let Ok(ov) = parse_theme_file(&path) {
                    if Theme::needs_terminal_probe(ov.base.as_deref()) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// Resolve the active [`Theme`] from CLI/env overrides, `config.toml`, custom
/// theme files, and (when requested) the live terminal OSC palette.
pub fn resolve_theme(
    cli_theme: Option<&str>,
    cli_transparent: Option<bool>,
    cfg: &AppConfig,
    terminal_palette: &TerminalPalette,
) -> Result<Theme, String> {
    let env_theme = std::env::var("DIFFBANDIT_THEME")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let env_transparent = parse_env_bool("DIFFBANDIT_TRANSPARENT");

    let theme_name = cli_theme
        .map(str::to_string)
        .or(env_theme)
        .or_else(|| cfg.theme_name.clone())
        .unwrap_or_else(|| "dark".to_string());

    let mut file_transparent: Option<bool> = None;
    let mut theme = resolve_named_theme(&theme_name, terminal_palette, &mut file_transparent)?;

    // Inline `[theme.colors]` / `[theme.syntax]` / ... overrides in config.toml
    // always layer on top of the selected base/custom theme.
    cfg.theme_overrides.apply_to(&mut theme);

    let transparent = cli_transparent
        .or(env_transparent)
        .or(cfg.transparent)
        .or(file_transparent)
        .unwrap_or(false);
    theme.transparent = transparent;

    Ok(theme)
}

fn resolve_named_theme(
    name: &str,
    terminal_palette: &TerminalPalette,
    file_transparent: &mut Option<bool>,
) -> Result<Theme, String> {
    let norm = name.trim().to_ascii_lowercase().replace('_', "-");
    if let Some(t) = Theme::builtin_static(&norm) {
        return Ok(t);
    }
    match norm.as_str() {
        "terminal" | "term" | "ansi" | "auto" => {
            return Ok(Theme::from_terminal_palette(terminal_palette, true));
        }
        "nvim" | "neovim" => {
            let dark = detect_colorfgbg_is_dark().unwrap_or(true);
            return Ok(Theme::load_nvim(dark));
        }
        "nvim-dark" | "neovim-dark" => return Ok(Theme::load_nvim(true)),
        "nvim-light" | "neovim-light" => return Ok(Theme::load_nvim(false)),
        _ => {}
    }

    if let Some(path) = find_custom_theme_path(name) {
        if !path.exists() {
            return Err(format!("theme file not found: {}", path.display()));
        }
        // Check if it's a diffbandit.nvim pager-theme JSON file directly.
        if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("json"))
        {
            let raw = std::fs::read_to_string(&path)
                .map_err(|e| format!("failed to read theme {}: {e}", path.display()))?;
            let val = diffbandit_vcs::json::JsonValue::parse(&raw)
                .map_err(|e| format!("{}: invalid JSON: {e}", path.display()))?;
            if val.get("normal_bg").is_some() || val.get("add_bg").is_some() {
                let mut t = Theme::dark();
                t.apply_pager_json(&val);
                return Ok(t);
            }
        }
        let ov = parse_theme_file(&path)?;
        *file_transparent = ov.transparent;
        let base_name = ov.base.as_deref().unwrap_or("dark");
        let mut ignored = None;
        let mut base = if base_name.eq_ignore_ascii_case(name) {
            Theme::dark()
        } else {
            resolve_named_theme(base_name, terminal_palette, &mut ignored)?
        };
        ov.apply_to(&mut base);
        return Ok(base);
    }

    Err(format!(
        "unknown theme {name:?} (built-in themes: {}; or place <name>.toml in ~/.config/diffbandit/themes/)",
        BUILTIN_THEME_NAMES.join(", ")
    ))
}

/// List custom theme names installed in `~/.config/diffbandit/themes/`.
pub fn list_custom_theme_names() -> Vec<String> {
    let Some(dir) = config_dir().map(|d| d.join("themes")) else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if let Some(ext) = p.extension().and_then(|e| e.to_str()) {
            if ext.eq_ignore_ascii_case("toml") || ext.eq_ignore_ascii_case("json") {
                if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                    names.push(stem.to_string());
                }
            }
        }
    }
    names.sort();
    names.dedup();
    names
}

pub fn parse_env_bool(key: &str) -> Option<bool> {
    let raw = std::env::var(key).ok()?;
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn parse_renderer_val(v: &TomlVal) -> Result<RendererMode, String> {
    match v.as_str("renderer")? {
        "auto" => Ok(RendererMode::Auto),
        "kitty" => Ok(RendererMode::Kitty),
        "cells" => Ok(RendererMode::Cells),
        other => Err(format!(
            "invalid renderer {other:?} (expected auto, kitty, or cells)"
        )),
    }
}

fn parse_hex_val(v: &TomlVal, key: &str) -> Result<Rgb, String> {
    let s = v.as_str(key)?;
    Rgb::from_hex_str(s).ok_or_else(|| format!("invalid hex color for {key}: {s:?} (expected #rrggbb)"))
}

fn parse_hex_array(v: &TomlVal, key: &str) -> Result<Vec<Rgb>, String> {
    let TomlVal::Array(items) = v else {
        return Err(format!("{key} must be an array of hex color strings"));
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        out.push(parse_hex_val(item, key)?);
    }
    Ok(out)
}

fn extract_theme_overrides(doc: &TomlDoc, config_mode: bool) -> Result<ThemeOverrides, String> {
    let mut ov = ThemeOverrides::default();

    if !config_mode {
        for sec in ["", "theme"] {
            if let Some(tbl) = doc.get(sec) {
                if let Some(v) = tbl.get("base") {
                    ov.base = Some(v.as_str("base")?.to_string());
                }
                if let Some(v) = tbl.get("transparent") {
                    ov.transparent = Some(v.as_bool("transparent")?);
                }
            }
        }
    }

    let color_sections: &[&str] = if config_mode {
        &["theme.colors"]
    } else {
        &["", "colors", "theme.colors"]
    };
    for &sec in color_sections {
        if let Some(tbl) = doc.get(sec) {
            for (k, v) in tbl {
                if sec.is_empty() && matches!(k.as_str(), "base" | "name" | "transparent") {
                    continue;
                }
                match k.as_str() {
                    "bg" => ov.bg = Some(parse_hex_val(v, k)?),
                    "bg_alt" => ov.bg_alt = Some(parse_hex_val(v, k)?),
                    "bg_bar" => ov.bg_bar = Some(parse_hex_val(v, k)?),
                    "bg_selected" => ov.bg_selected = Some(parse_hex_val(v, k)?),
                    "border" => ov.border = Some(parse_hex_val(v, k)?),
                    "border_focused" => ov.border_focused = Some(parse_hex_val(v, k)?),
                    "fg" => ov.fg = Some(parse_hex_val(v, k)?),
                    "fg_muted" => ov.fg_muted = Some(parse_hex_val(v, k)?),
                    "fg_dim" => ov.fg_dim = Some(parse_hex_val(v, k)?),
                    "accent" => ov.accent = Some(parse_hex_val(v, k)?),
                    "accent_alt" => ov.accent_alt = Some(parse_hex_val(v, k)?),
                    "warn" => ov.warn = Some(parse_hex_val(v, k)?),
                    "error" => ov.error = Some(parse_hex_val(v, k)?),
                    "ok" => ov.ok = Some(parse_hex_val(v, k)?),
                    "emph_add" => ov.emph_add = Some(parse_hex_val(v, k)?),
                    "emph_delete" => ov.emph_delete = Some(parse_hex_val(v, k)?),
                    "emph_change" => ov.emph_change = Some(parse_hex_val(v, k)?),
                    "move_bg" => ov.move_bg = Some(parse_hex_val(v, k)?),
                    "move_emph" => ov.move_emph = Some(parse_hex_val(v, k)?),
                    "move_badge_fg" => ov.move_badge_fg = Some(parse_hex_val(v, k)?),
                    "search_bg" => ov.search_bg = Some(parse_hex_val(v, k)?),
                    "search_fg" => ov.search_fg = Some(parse_hex_val(v, k)?),
                    "search_cur_bg" => ov.search_cur_bg = Some(parse_hex_val(v, k)?),
                    "search_cur_fg" => ov.search_cur_fg = Some(parse_hex_val(v, k)?),
                    "fold_bg" => ov.fold_bg = Some(parse_hex_val(v, k)?),
                    "fold_fg" => ov.fold_fg = Some(parse_hex_val(v, k)?),
                    _ => {}
                }
            }
        }
    }

    let syn_sections: &[&str] = if config_mode {
        &["theme.syntax"]
    } else {
        &["syntax", "theme.syntax"]
    };
    for &sec in syn_sections {
        if let Some(tbl) = doc.get(sec) {
            for (k, v) in tbl {
                match k.as_str() {
                    "keyword" => ov.syn_keyword = Some(parse_hex_val(v, k)?),
                    "string" => ov.syn_string = Some(parse_hex_val(v, k)?),
                    "comment" => ov.syn_comment = Some(parse_hex_val(v, k)?),
                    "number" => ov.syn_number = Some(parse_hex_val(v, k)?),
                    "type" => ov.syn_type = Some(parse_hex_val(v, k)?),
                    "function" | "func" => ov.syn_function = Some(parse_hex_val(v, k)?),
                    "macro" | "builtin" => ov.syn_macro = Some(parse_hex_val(v, k)?),
                    "constant" => ov.syn_constant = Some(parse_hex_val(v, k)?),
                    "operator" => ov.syn_operator = Some(parse_hex_val(v, k)?),
                    "property" => ov.syn_property = Some(parse_hex_val(v, k)?),
                    "lifetime" => ov.syn_lifetime = Some(parse_hex_val(v, k)?),
                    "heading" => ov.syn_heading = Some(parse_hex_val(v, k)?),
                    _ => {}
                }
            }
        }
    }

    let rib_sections: &[&str] = if config_mode {
        &["theme.ribbons"]
    } else {
        &["ribbons", "theme.ribbons"]
    };
    for &sec in rib_sections {
        if let Some(tbl) = doc.get(sec) {
            for (k, v) in tbl {
                match k.as_str() {
                    "add" => ov.ribbon_add = Some(parse_hex_val(v, k)?),
                    "add_border" => ov.ribbon_add_border = Some(parse_hex_val(v, k)?),
                    "add_insertion" => ov.ribbon_add_insertion = Some(parse_hex_val(v, k)?),
                    "delete" => ov.ribbon_delete = Some(parse_hex_val(v, k)?),
                    "delete_border" => ov.ribbon_delete_border = Some(parse_hex_val(v, k)?),
                    "delete_insertion" => ov.ribbon_delete_insertion = Some(parse_hex_val(v, k)?),
                    "change" => ov.ribbon_change = Some(parse_hex_val(v, k)?),
                    "change_border" => ov.ribbon_change_border = Some(parse_hex_val(v, k)?),
                    "moved" | "move" => ov.ribbon_moved = Some(parse_hex_val(v, k)?),
                    "moved_border" | "move_border" => {
                        ov.ribbon_moved_border = Some(parse_hex_val(v, k)?)
                    }
                    _ => {}
                }
            }
        }
    }

    let mm_sections: &[&str] = if config_mode {
        &["theme.minimap"]
    } else {
        &["minimap", "theme.minimap"]
    };
    for &sec in mm_sections {
        if let Some(tbl) = doc.get(sec) {
            for (k, v) in tbl {
                match k.as_str() {
                    "add" => ov.minimap_add = Some(parse_hex_val(v, k)?),
                    "delete" => ov.minimap_delete = Some(parse_hex_val(v, k)?),
                    "change" => ov.minimap_change = Some(parse_hex_val(v, k)?),
                    "active_border" => ov.minimap_active_border = Some(parse_hex_val(v, k)?),
                    "viewport_fill" => ov.minimap_viewport_fill = Some(parse_hex_val(v, k)?),
                    "viewport_border" => ov.minimap_viewport_border = Some(parse_hex_val(v, k)?),
                    "cursor" => ov.minimap_cursor = Some(parse_hex_val(v, k)?),
                    _ => {}
                }
            }
        }
    }

    let gr_sections: &[&str] = if config_mode {
        &["theme.graph"]
    } else {
        &["graph", "theme.graph"]
    };
    for &sec in gr_sections {
        if let Some(tbl) = doc.get(sec) {
            if let Some(v) = tbl.get("head_core") {
                ov.graph_head_core = Some(parse_hex_val(v, "head_core")?);
            }
            if let Some(v) = tbl.get("lanes") {
                ov.graph_lanes = Some(parse_hex_array(v, "lanes")?);
            }
        }
    }

    Ok(ov)
}

fn parse_theme_json_overrides(val: &diffbandit_vcs::json::JsonValue) -> Result<ThemeOverrides, String> {
    let mut doc: TomlDoc = HashMap::new();
    let json_to_toml = |v: &diffbandit_vcs::json::JsonValue| -> Option<TomlVal> {
        match v {
            diffbandit_vcs::json::JsonValue::String(s) => Some(TomlVal::Str(s.clone())),
            diffbandit_vcs::json::JsonValue::Bool(b) => Some(TomlVal::Bool(*b)),
            diffbandit_vcs::json::JsonValue::Int(i) => Some(TomlVal::Int(*i)),
            diffbandit_vcs::json::JsonValue::Array(items) => {
                let mut out = Vec::with_capacity(items.len());
                for it in items {
                    if let Some(s) = it.as_str() {
                        out.push(TomlVal::Str(s.to_string()));
                    }
                }
                Some(TomlVal::Array(out))
            }
            _ => None,
        }
    };
    if let diffbandit_vcs::json::JsonValue::Object(entries) = val {
        for (k, v) in entries {
            if let diffbandit_vcs::json::JsonValue::Object(sub) = v {
                let sec = doc.entry(k.clone()).or_default();
                for (sk, sv) in sub {
                    if let Some(tv) = json_to_toml(sv) {
                        sec.insert(sk.clone(), tv);
                    }
                }
            } else if let Some(tv) = json_to_toml(v) {
                doc.entry(String::new()).or_default().insert(k.clone(), tv);
            }
        }
    }
    extract_theme_overrides(&doc, false)
}

// ---------------------------------------------------------------------------
// Minimal zero-dependency TOML subset parser
// ---------------------------------------------------------------------------

type TomlDoc = HashMap<String, HashMap<String, TomlVal>>;

#[derive(Debug, Clone, PartialEq, Eq)]
enum TomlVal {
    Str(String),
    Bool(bool),
    Int(i64),
    Array(Vec<TomlVal>),
}

impl TomlVal {
    fn as_str(&self, key: &str) -> Result<&str, String> {
        match self {
            Self::Str(s) => Ok(s.as_str()),
            _ => Err(format!("{key} must be a string")),
        }
    }

    fn as_bool(&self, key: &str) -> Result<bool, String> {
        match self {
            Self::Bool(b) => Ok(*b),
            _ => Err(format!("{key} must be a boolean (true/false)")),
        }
    }

    fn as_usize(&self, key: &str) -> Result<usize, String> {
        match self {
            Self::Int(n) if *n >= 0 => Ok(*n as usize),
            _ => Err(format!("{key} must be a non-negative integer")),
        }
    }
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
        } else if in_single {
            if ch == '\'' {
                in_single = false;
            }
        } else {
            match ch {
                '"' => in_double = true,
                '\'' => in_single = true,
                '#' => return &line[..idx],
                _ => {}
            }
        }
    }
    line
}

fn parse_toml_string(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    if let Some(inner) = s.strip_prefix('"').and_then(|x| x.strip_suffix('"')) {
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('r') => out.push('\r'),
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => return Err("unterminated string escape".to_string()),
                }
            } else {
                out.push(ch);
            }
        }
        return Ok(out);
    }
    if let Some(inner) = s.strip_prefix('\'').and_then(|x| x.strip_suffix('\'')) {
        return Ok(inner.to_string());
    }
    Err(format!("invalid string literal: {s}"))
}

fn parse_toml_value(raw: &str) -> Result<TomlVal, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("missing value".to_string());
    }
    if s.starts_with('"') || s.starts_with('\'') {
        return Ok(TomlVal::Str(parse_toml_string(s)?));
    }
    if s == "true" {
        return Ok(TomlVal::Bool(true));
    }
    if s == "false" {
        return Ok(TomlVal::Bool(false));
    }
    if let Some(inner) = s.strip_prefix('[').and_then(|x| x.strip_suffix(']')) {
        let mut items = Vec::new();
        let mut cur = String::new();
        let mut in_double = false;
        let mut in_single = false;
        let mut escaped = false;
        for ch in inner.chars() {
            if in_double {
                cur.push(ch);
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    in_double = false;
                }
            } else if in_single {
                cur.push(ch);
                if ch == '\'' {
                    in_single = false;
                }
            } else if ch == ',' {
                let item = cur.trim();
                if !item.is_empty() {
                    items.push(parse_toml_value(item)?);
                }
                cur.clear();
            } else {
                if ch == '"' {
                    in_double = true;
                } else if ch == '\'' {
                    in_single = true;
                }
                cur.push(ch);
            }
        }
        let tail = cur.trim();
        if !tail.is_empty() {
            items.push(parse_toml_value(tail)?);
        }
        return Ok(TomlVal::Array(items));
    }
    if let Ok(n) = s.replace('_', "").parse::<i64>() {
        return Ok(TomlVal::Int(n));
    }
    Err(format!("invalid TOML value: {s}"))
}

fn parse_toml(input: &str) -> Result<TomlDoc, String> {
    let mut doc: TomlDoc = HashMap::new();
    let mut section = String::new();
    let lines: Vec<&str> = input.lines().collect();
    let mut i = 0usize;

    while i < lines.len() {
        let line_no = i + 1;
        let cleaned = strip_toml_comment(lines[i]).trim();
        i += 1;
        if cleaned.is_empty() {
            continue;
        }
        if let Some(rest) = cleaned.strip_prefix('[') {
            let Some(header) = rest.strip_suffix(']') else {
                return Err(format!("line {line_no}: unclosed table header"));
            };
            section = header.trim().to_string();
            continue;
        }
        let Some((raw_key, raw_val)) = cleaned.split_once('=') else {
            return Err(format!("line {line_no}: expected `key = value`"));
        };
        let key = raw_key.trim().trim_matches('"').trim_matches('\'').to_string();
        if key.is_empty() {
            return Err(format!("line {line_no}: empty key"));
        }
        let mut val_buf = raw_val.trim().to_string();
        // Support multi-line arrays like `lanes = [\n  "#...",\n]`.
        if val_buf.starts_with('[') && !val_buf.ends_with(']') {
            while i < lines.len() {
                let next = strip_toml_comment(lines[i]).trim();
                i += 1;
                if !next.is_empty() {
                    val_buf.push(' ');
                    val_buf.push_str(next);
                }
                if val_buf.ends_with(']') {
                    break;
                }
            }
        }
        let val = parse_toml_value(&val_buf)
            .map_err(|e| format!("line {line_no}: {e}"))?;
        doc.entry(section.clone()).or_default().insert(key, val);
    }

    Ok(doc)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_config_toml_with_theme_and_overrides() {
        let raw = r##"
# DiffBandit user configuration
renderer = "kitty"
fold = true
fold_context = 5

[log]
page_size = 150

[theme]
name = "tokyo-night"
transparent = true

[theme.colors]
accent = "#ff9e64" # inline comment after hex color!
bg_selected = "#292e42"

[theme.ribbons]
add = "#1f4d3a"

[theme.graph]
lanes = [
  "#7aa2f7",
  "#9ece6a",
]
"##;
        let cfg = parse_config_toml(raw).expect("valid config");
        assert_eq!(cfg.renderer, Some(RendererMode::Kitty));
        assert_eq!(cfg.fold, Some(true));
        assert_eq!(cfg.fold_context, Some(5));
        assert_eq!(cfg.log_page_size, Some(150));
        assert_eq!(cfg.theme_name.as_deref(), Some("tokyo-night"));
        assert_eq!(cfg.transparent, Some(true));
        assert!(parse_config_toml("[log]\npage_size = 0\n").is_err());
        assert_eq!(cfg.theme_overrides.accent, Some(Rgb::from_hex(0xff9e64)));
        assert_eq!(cfg.theme_overrides.bg_selected, Some(Rgb::from_hex(0x292e42)));
        assert_eq!(cfg.theme_overrides.ribbon_add, Some(Rgb::from_hex(0x1f4d3a)));
        assert_eq!(
            cfg.theme_overrides.graph_lanes.as_deref(),
            Some(&[Rgb::from_hex(0x7aa2f7), Rgb::from_hex(0x9ece6a)][..])
        );

        let theme = resolve_theme(None, None, &cfg, &TerminalPalette::default()).unwrap();
        assert!(theme.transparent);
        assert_eq!(theme.accent, Rgb::from_hex(0xff9e64));
        assert_eq!(theme.ribbons.add.fill, Rgb::from_hex(0x1f4d3a));
        assert_eq!(theme.graph_lanes[0], Rgb::from_hex(0x7aa2f7));
        assert_eq!(theme.graph_lanes[1], Rgb::from_hex(0x9ece6a));
        assert_eq!(theme.graph_lanes[2], Rgb::from_hex(0x7aa2f7));

        // CLI `--no-transparent` overrides config.toml `transparent = true`.
        let opaque = resolve_theme(None, Some(false), &cfg, &TerminalPalette::default()).unwrap();
        assert!(!opaque.transparent);
    }

    #[test]
    fn loads_custom_theme_file_inheriting_base() {
        let dir = std::env::temp_dir().join(format!("db-theme-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("my-custom.toml");
        std::fs::write(
            &path,
            r##"
base = "nord"
transparent = true

[colors]
accent = "#bf616a"

[syntax]
keyword = "#ebcb8b"
"##,
        )
        .unwrap();

        let cfg = AppConfig::default();
        let theme = resolve_theme(
            Some(path.to_str().unwrap()),
            None,
            &cfg,
            &TerminalPalette::default(),
        )
        .unwrap();
        assert!(theme.transparent);
        assert_eq!(theme.bg, Theme::nord().bg);
        assert_eq!(theme.accent, Rgb::from_hex(0xbf616a));
        assert_eq!(theme.syn_keyword, Rgb::from_hex(0xebcb8b));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
