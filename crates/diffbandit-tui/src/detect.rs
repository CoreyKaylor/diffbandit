//! Terminal Kitty Graphics + Unicode placeholder capability detection.
//!
//! Mirrors `diffbandit.nvim/lua/diffbandit/kitty/{detect,tmux}.lua`:
//! - Explicit overrides (`--cells`, `--kitty`, `--renderer`,
//!   `DIFFBANDIT_CONNECTOR_RENDERER`) take precedence.
//! - Inside tmux (`$TMUX` set and owning our TTY), queries tmux out-of-band for
//!   version >= 3.3, `allow-passthrough` (`on`/`all`), known Kitty+Unicode
//!   placeholder client terminal (`ghostty` / `kitty`), and `RGB` feature.
//! - Outside tmux, performs a non-blocking in-band Kitty Graphics Protocol
//!   query (`a=q,U=1,t=d,f=24`) followed by a `DA1` sentinel (`\x1b[c`) over
//!   `/dev/tty` in raw mode — never blindly trusting `$TERM`.

#[cfg(unix)]
use std::io::{Read, Write};
use std::process::Command;
use std::time::Duration;
#[cfg(unix)]
use std::time::Instant;

use diffbandit_gfx::{kitty, CellSize, Rgb};

use crate::cli::RendererMode;

/// Terminal color palette queried in-band via OSC 10 (fg), OSC 11 (bg), and
/// OSC 4;0..15 (16-color ANSI palette).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TerminalPalette {
    pub fg: Option<Rgb>,
    pub bg: Option<Rgb>,
    pub ansi: [Option<Rgb>; 16],
}

impl TerminalPalette {
    pub fn is_empty(&self) -> bool {
        self.fg.is_none() && self.bg.is_none() && self.ansi.iter().all(Option::is_none)
    }
}

#[cfg(any(unix, test))]
const QUERY_ID: u32 = 0x00DB_0F01;
const MIN_TMUX_VERSION: (u32, u32) = (3, 3);
const KNOWN_TMUX_KITTY_TERMINALS: &[&str] = &["ghostty", "kitty"];

/// Result of terminal + multiplexer capability probing at startup.
#[derive(Debug, Clone)]
pub struct TerminalCaps {
    pub use_kitty: bool,
    pub in_tmux: bool,
    pub outer_term: Option<String>,
    pub tmux_cell: Option<CellSize>,
    pub palette: TerminalPalette,
    #[allow(dead_code)]
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TmuxInfo {
    pub version: String,
    pub passthrough: String,
    pub termname: String,
    pub termtype: String,
    pub has_rgb: bool,
    pub cell: Option<CellSize>,
    pub attached: bool,
    pub pane_tty: String,
}

const TMUX_FORMAT: &str = concat!(
    "#{version}\t",
    "#{allow-passthrough}\t",
    "#{client_termname}\t",
    "#{client_termtype}\t",
    "#{client_termfeatures}\t",
    "#{client_cell_width}\t",
    "#{client_cell_height}\t",
    "#{session_attached}\t",
    "#{pane_tty}",
);

pub fn parse_tmux_version(v: &str) -> Option<(u32, u32)> {
    let bytes = v.as_bytes();
    let mut i = 0;
    while i < bytes.len() && !bytes[i].is_ascii_digit() {
        i += 1;
    }
    let maj_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == maj_start || i >= bytes.len() || bytes[i] != b'.' {
        return None;
    }
    let major: u32 = v[maj_start..i].parse().ok()?;
    i += 1;
    let min_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == min_start {
        return None;
    }
    let minor: u32 = v[min_start..i].parse().ok()?;
    Some((major, minor))
}

pub fn parse_tmux_info(output: &str) -> Option<TmuxInfo> {
    let line = output.trim_end_matches(&['\r', '\n'][..]);
    let parts: Vec<&str> = line.split('\t').collect();
    if parts.len() < 9 {
        return None;
    }
    let has_rgb = parts[4].split(',').any(|f| f == "RGB");
    let cw = parts[5].parse::<u32>().ok();
    let ch = parts[6].parse::<u32>().ok();
    let cell = match (cw, ch) {
        (Some(w), Some(h)) if w > 0 && h > 0 => Some(CellSize::new(w, h)),
        _ => None,
    };
    let attached = parts[7].parse::<u32>().unwrap_or(0) > 0;
    Some(TmuxInfo {
        version: parts[0].to_string(),
        passthrough: parts[1].to_string(),
        termname: parts[2].to_string(),
        termtype: parts[3].to_string(),
        has_rgb,
        cell,
        attached,
        pane_tty: parts[8].to_string(),
    })
}

pub fn evaluate_tmux_info(info: &TmuxInfo) -> Result<(), String> {
    let Some((maj, min)) = parse_tmux_version(&info.version) else {
        return Err(format!("unparseable tmux version {:?}", info.version));
    };
    if (maj, min) < MIN_TMUX_VERSION {
        return Err(format!(
            "tmux {} is too old (needs {}.{})",
            info.version, MIN_TMUX_VERSION.0, MIN_TMUX_VERSION.1
        ));
    }
    if info.passthrough != "on" && info.passthrough != "all" {
        return Err("tmux allow-passthrough is off".to_string());
    }
    if !info.attached || (info.termname.is_empty() && info.termtype.is_empty()) {
        return Err("no tmux client attached".to_string());
    }
    let hay = format!(
        "{} {}",
        info.termtype.to_ascii_lowercase(),
        info.termname.to_ascii_lowercase()
    );
    if !KNOWN_TMUX_KITTY_TERMINALS
        .iter()
        .any(|pat| hay.contains(pat))
    {
        return Err(format!(
            "tmux client {:?} is not a known Kitty graphics terminal",
            if !info.termtype.is_empty() {
                &info.termtype
            } else {
                &info.termname
            }
        ));
    }
    if !info.has_rgb {
        return Err("tmux client lacks RGB feature".to_string());
    }
    Ok(())
}

fn own_tty_path() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        for fd in ["/proc/self/fd/0", "/proc/self/fd/1", "/proc/self/fd/2"] {
            if let Ok(path) = std::fs::read_link(fd) {
                let s = path.to_string_lossy();
                if s.starts_with("/dev/") {
                    return Some(s.into_owned());
                }
            }
        }
    }
    None
}

pub fn query_tmux() -> Option<TmuxInfo> {
    if std::env::var_os("TMUX").map_or(true, |v| v.is_empty()) {
        return None;
    }
    let mut cmd = Command::new("tmux");
    cmd.args(["display-message", "-p"]);
    if let Ok(pane) = std::env::var("TMUX_PANE") {
        if !pane.is_empty() {
            cmd.args(["-t", &pane]);
        }
    }
    cmd.arg(TMUX_FORMAT);
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let info = parse_tmux_info(&text)?;
    // Ignore inherited `$TMUX` if this process is attached to a different TTY.
    if let Some(mine) = own_tty_path() {
        if !info.pane_tty.is_empty() && info.pane_tty != mine {
            return None;
        }
    }
    Some(info)
}

/// Parse an accumulated terminal response buffer for a Kitty OK/error reply
/// matching `query_id` or a DA1 sentinel.
pub fn inspect_probe_buffer(buf: &str, query_id: u32) -> (Option<bool>, bool) {
    let mut kitty_ok: Option<bool> = None;
    let mut saw_da1 = false;

    let mut rest = buf;
    while let Some(pos) = rest.find("\x1b_G") {
        let after = &rest[pos..];
        let Some(end) = after[2..].find("\x1b\\") else {
            break;
        };
        let seq = &after[..end + 4];
        if let Some(resp) = kitty::parse_response(seq) {
            if resp.id == Some(query_id) {
                kitty_ok = Some(resp.ok);
            }
        }
        rest = &after[end + 4..];
    }

    // Look for a complete CSI DA1 sequence (`\x1b[? ... c`).
    let mut scan = buf;
    while let Some(pos) = scan.find("\x1b[?") {
        let after = &scan[pos..];
        if let Some(c_pos) = after.find('c') {
            let seq = &after[..=c_pos];
            if kitty::is_da1(seq) {
                saw_da1 = true;
                break;
            }
            scan = &after[c_pos + 1..];
        } else {
            break;
        }
    }

    (kitty_ok, saw_da1)
}

fn parse_osc_hex_component(s: &str) -> Option<u8> {
    let s = s.trim();
    let len = s.len();
    if !(1..=4).contains(&len) {
        return None;
    }
    let val = u32::from_str_radix(s, 16).ok()?;
    let max = (1u32 << (len * 4)) - 1;
    Some(((val * 255 + max / 2) / max) as u8)
}

/// Parse an X11 `rgb:r/g/b` (1..4 hex digits per channel) or `#rrggbb` color.
pub fn parse_osc_rgb(spec: &str) -> Option<Rgb> {
    let s = spec.trim();
    if let Some(rest) = s.strip_prefix("rgb:").or_else(|| s.strip_prefix("RGB:")) {
        let mut parts = rest.split('/');
        let r = parse_osc_hex_component(parts.next()?)?;
        let g = parse_osc_hex_component(parts.next()?)?;
        let b = parse_osc_hex_component(parts.next()?)?;
        if parts.next().is_some() {
            return None;
        }
        return Some(Rgb::new(r, g, b));
    }
    Rgb::from_hex_str(s)
}

/// Parse OSC 10 (foreground), OSC 11 (background), and OSC 4;0..15 (ANSI
/// palette) replies from an accumulated terminal response buffer.
///
/// Accepts both ST (`ESC \`) and BEL (`0x07`) terminators.
pub fn parse_osc_palette(buf: &str) -> TerminalPalette {
    let mut pal = TerminalPalette::default();
    let mut rest = buf;

    while let Some(pos) = rest.find("\x1b]") {
        let body = &rest[pos + 2..];
        let st = body.find("\x1b\\");
        let bel = body.find('\x07');
        let (end, advance) = match (st, bel) {
            (Some(s), Some(b)) if s < b => (s, s + 2),
            (Some(_), Some(b)) => (b, b + 1),
            (Some(s), None) => (s, s + 2),
            (None, Some(b)) => (b, b + 1),
            (None, None) => break,
        };
        let payload = &body[..end];
        if let Some((code, val)) = payload.split_once(';') {
            match code.trim() {
                "10" => {
                    if let Some(c) = parse_osc_rgb(val) {
                        pal.fg = Some(c);
                    }
                }
                "11" => {
                    if let Some(c) = parse_osc_rgb(val) {
                        pal.bg = Some(c);
                    }
                }
                "4" => {
                    let mut parts = val.split(';');
                    while let (Some(idx_str), Some(col_str)) = (parts.next(), parts.next()) {
                        if let Ok(idx) = idx_str.trim().parse::<usize>() {
                            if idx < 16 {
                                if let Some(c) = parse_osc_rgb(col_str) {
                                    pal.ansi[idx] = Some(c);
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        rest = &body[advance..];
    }

    pal
}

/// Build an in-band OSC query sequence for foreground (10), background (11),
/// and ANSI palette indices 0..15 (4).
#[cfg(unix)]
fn osc_palette_query() -> String {
    let mut out = String::with_capacity(256);
    out.push_str("\x1b]10;?\x1b\\\x1b]11;?\x1b\\");
    for i in 0..16 {
        use std::fmt::Write;
        let _ = write!(out, "\x1b]4;{i};?\x1b\\");
    }
    out
}

/// Fallback dark/light detection via `$COLORFGBG` (e.g. `15;0` = dark, `0;15` = light).
pub fn detect_colorfgbg_is_dark() -> Option<bool> {
    let raw = std::env::var("COLORFGBG").ok()?;
    let bg_str = raw.rsplit(';').next()?.trim();
    let bg: u8 = bg_str.parse().ok()?;
    Some(matches!(bg, 0..=6 | 8))
}

#[cfg(unix)]
fn probe_in_band(
    probe_kitty: bool,
    probe_palette: bool,
    timeout: Duration,
) -> Option<(Option<(bool, String)>, TerminalPalette)> {
    use std::fs::OpenOptions;
    use std::os::unix::fs::OpenOptionsExt;

    if !probe_kitty && !probe_palette {
        return None;
    }

    #[cfg(target_os = "linux")]
    const O_NONBLOCK: i32 = 0x800;
    #[cfg(not(target_os = "linux"))]
    const O_NONBLOCK: i32 = 0x0004;

    let mut tty = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(O_NONBLOCK)
        .open("/dev/tty")
        .ok()?;

    if crossterm::terminal::enable_raw_mode().is_err() {
        return None;
    }

    let result = (|| -> (Option<(bool, String)>, TerminalPalette) {
        let mut payload = String::new();
        if probe_palette {
            payload.push_str(&osc_palette_query());
        }
        if probe_kitty {
            payload.push_str(&kitty::query(QUERY_ID, None));
        }
        payload.push_str(kitty::DA1);

        if tty.write_all(payload.as_bytes()).is_err() || tty.flush().is_err() {
            let k = probe_kitty.then(|| (false, "tty write failed".to_string()));
            return (k, TerminalPalette::default());
        }

        let start = Instant::now();
        let mut buf = String::new();
        let mut tmp = [0u8; 1024];
        let mut da1_seen_at: Option<Instant> = None;

        while start.elapsed() < timeout {
            match tty.read(&mut tmp) {
                Ok(n) if n > 0 => {
                    buf.push_str(&String::from_utf8_lossy(&tmp[..n]));
                    let (kitty_ok, saw_da1) = inspect_probe_buffer(&buf, QUERY_ID);

                    // When OSC queries precede Kitty + DA1, seeing DA1 means
                    // all earlier OSC replies have been flushed by the terminal.
                    if saw_da1 && da1_seen_at.is_none() {
                        da1_seen_at = Some(Instant::now());
                    }

                    if probe_kitty {
                        if let Some(ok) = kitty_ok {
                            // Drain trailing DA1 briefly so it never leaks into crossterm.
                            if !saw_da1 {
                                let drain_start = Instant::now();
                                while drain_start.elapsed() < Duration::from_millis(35) {
                                    match tty.read(&mut tmp) {
                                        Ok(m) if m > 0 => {
                                            buf.push_str(&String::from_utf8_lossy(&tmp[..m]));
                                            if inspect_probe_buffer(&buf, QUERY_ID).1 {
                                                break;
                                            }
                                        }
                                        _ => std::thread::sleep(Duration::from_millis(2)),
                                    }
                                }
                            }
                            let k = if ok {
                                (true, "in-band Kitty graphics probe OK".to_string())
                            } else {
                                (false, "terminal rejected Kitty graphics query".to_string())
                            };
                            let pal = if probe_palette {
                                parse_osc_palette(&buf)
                            } else {
                                TerminalPalette::default()
                            };
                            return (Some(k), pal);
                        }
                    } else if saw_da1 {
                        // Palette-only probe finished cleanly at DA1 sentinel.
                        return (None, parse_osc_palette(&buf));
                    }
                }
                Ok(_) => std::thread::sleep(Duration::from_millis(2)),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if let Some(t) = da1_seen_at {
                        let wait = if probe_kitty { 30 } else { 10 };
                        if t.elapsed() >= Duration::from_millis(wait) {
                            let k = probe_kitty
                                .then(|| (false, "no Kitty reply before DA1".to_string()));
                            let pal = if probe_palette {
                                parse_osc_palette(&buf)
                            } else {
                                TerminalPalette::default()
                            };
                            return (k, pal);
                        }
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(_) => break,
            }
        }

        let (kitty_ok, saw_da1) = inspect_probe_buffer(&buf, QUERY_ID);
        let k = probe_kitty.then(|| {
            if kitty_ok == Some(true) {
                (true, "in-band Kitty graphics probe OK".to_string())
            } else if saw_da1 {
                (false, "no Kitty reply before DA1".to_string())
            } else {
                (false, "Kitty graphics probe timed out".to_string())
            }
        });
        let pal = if probe_palette {
            parse_osc_palette(&buf)
        } else {
            TerminalPalette::default()
        };
        (k, pal)
    })();

    let _ = crossterm::terminal::disable_raw_mode();
    Some(result)
}

#[cfg(not(unix))]
fn probe_in_band(
    _probe_kitty: bool,
    _probe_palette: bool,
    _timeout: Duration,
) -> Option<(Option<(bool, String)>, TerminalPalette)> {
    None
}

fn env_heuristic_kitty() -> bool {
    if std::env::var_os("KITTY_WINDOW_ID").is_some_and(|v| !v.is_empty()) {
        return true;
    }
    if std::env::var_os("GHOSTTY_RESOURCES_DIR").is_some_and(|v| !v.is_empty()) {
        return true;
    }
    if let Ok(tp) = std::env::var("TERM_PROGRAM") {
        let lower = tp.to_ascii_lowercase();
        if lower.contains("ghostty") || lower.contains("kitty") {
            return true;
        }
    }
    false
}

/// Detect Kitty Graphics support, tmux transport parameters, and (optionally)
/// the terminal's live OSC 10/11/4 color palette at startup.
pub fn detect_terminal_caps(mode: RendererMode, probe_palette: bool) -> TerminalCaps {
    let tmux_info = query_tmux();
    let in_tmux = tmux_info.is_some();
    let outer_term = tmux_info.as_ref().and_then(|info| {
        if !info.termtype.is_empty() {
            Some(info.termtype.clone())
        } else if !info.termname.is_empty() {
            Some(info.termname.clone())
        } else {
            None
        }
    });
    let tmux_cell = tmux_info.as_ref().and_then(|i| i.cell);

    let probe_only_palette = || -> TerminalPalette {
        if !probe_palette {
            return TerminalPalette::default();
        }
        probe_in_band(false, true, Duration::from_millis(150))
            .map(|(_, pal)| pal)
            .unwrap_or_default()
    };

    match mode {
        RendererMode::Cells => TerminalCaps {
            use_kitty: false,
            in_tmux,
            outer_term,
            tmux_cell,
            palette: probe_only_palette(),
            reason: "forced cells mode".to_string(),
        },
        RendererMode::Kitty => TerminalCaps {
            use_kitty: true,
            in_tmux,
            outer_term,
            tmux_cell,
            palette: probe_only_palette(),
            reason: "forced kitty mode".to_string(),
        },
        RendererMode::Auto => {
            if let Some(info) = tmux_info {
                let palette = probe_only_palette();
                match evaluate_tmux_info(&info) {
                    Ok(()) => TerminalCaps {
                        use_kitty: true,
                        in_tmux: true,
                        outer_term,
                        tmux_cell,
                        palette,
                        reason: "tmux client supports Kitty graphics + passthrough".to_string(),
                    },
                    Err(reason) => TerminalCaps {
                        use_kitty: false,
                        in_tmux: true,
                        outer_term,
                        tmux_cell,
                        palette,
                        reason,
                    },
                }
            } else if let Some((Some((ok, reason)), palette)) =
                probe_in_band(true, probe_palette, Duration::from_millis(180))
            {
                TerminalCaps {
                    use_kitty: ok,
                    in_tmux: false,
                    outer_term,
                    tmux_cell,
                    palette,
                    reason,
                }
            } else {
                let ok = env_heuristic_kitty();
                TerminalCaps {
                    use_kitty: ok,
                    in_tmux: false,
                    outer_term,
                    tmux_cell,
                    palette: TerminalPalette::default(),
                    reason: if ok {
                        "terminal env indicates Kitty graphics".to_string()
                    } else {
                        "no tty available; defaulting to cell connectors".to_string()
                    },
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_evaluates_tmux_info() {
        assert_eq!(parse_tmux_version("3.5a"), Some((3, 5)));
        assert_eq!(parse_tmux_version("next-3.6"), Some((3, 6)));
        assert_eq!(parse_tmux_version("3.2"), Some((3, 2)));

        let ok_raw = "3.5a\ton\txterm-ghostty\tghostty 1.1.0\tRGB,hyperlinks\t18\t36\t1\t/dev/pts/4\n";
        let info = parse_tmux_info(ok_raw).unwrap();
        assert_eq!(info.cell, Some(CellSize::new(18, 36)));
        assert!(evaluate_tmux_info(&info).is_ok());

        let mut no_pt = info.clone();
        no_pt.passthrough = "off".to_string();
        assert!(evaluate_tmux_info(&no_pt).is_err());

        let mut unknown_term = info.clone();
        unknown_term.termname = "alacritty".to_string();
        unknown_term.termtype = "alacritty 0.13".to_string();
        assert!(evaluate_tmux_info(&unknown_term).is_err());

        let mut no_rgb = info.clone();
        no_rgb.has_rgb = false;
        assert!(evaluate_tmux_info(&no_rgb).is_err());
    }

    #[test]
    fn inspects_in_band_kitty_and_da1_replies() {
        let ok_seq = format!("\x1b_Gi={QUERY_ID};OK\x1b\\\x1b[?62;22c");
        assert_eq!(inspect_probe_buffer(&ok_seq, QUERY_ID), (Some(true), true));

        let da1_only = "\x1b[?62;4;22c";
        assert_eq!(inspect_probe_buffer(da1_only, QUERY_ID), (None, true));

        let err_seq = format!("\x1b_Gi={QUERY_ID};ENOTSUP:nope\x1b\\\x1b[?62c");
        assert_eq!(inspect_probe_buffer(&err_seq, QUERY_ID), (Some(false), true));
    }

    #[test]
    fn parses_osc_terminal_palette_with_st_and_bel() {
        let raw = concat!(
            "\x1b]10;rgb:cdcd/d6d6/f4f4\x1b\\",
            "\x1b]11;rgb:1e1e/1e1e/2e2e\x07",
            "\x1b]4;1;rgb:f3/8b/a8\x1b\\",
            "\x1b]4;2;rgb:a6a6/e3e3/a1a1\x07",
            "\x1b]4;4;rgb:8989/b4b4/fafa\x1b\\",
            "\x1b]4;8;rgb:6c6c/7070/8686\x1b\\",
            "\x1b_Gi=14356225;OK\x1b\\\x1b[?62;22c",
        );
        let pal = parse_osc_palette(raw);
        assert_eq!(pal.fg, Some(Rgb::from_hex(0xcdd6f4)));
        assert_eq!(pal.bg, Some(Rgb::from_hex(0x1e1e2e)));
        assert_eq!(pal.ansi[1], Some(Rgb::from_hex(0xf38ba8)));
        assert_eq!(pal.ansi[2], Some(Rgb::from_hex(0xa6e3a1)));
        assert_eq!(pal.ansi[4], Some(Rgb::from_hex(0x89b4fa)));
        assert_eq!(pal.ansi[8], Some(Rgb::from_hex(0x6c7086)));
        assert_eq!(pal.ansi[0], None);
    }
}
