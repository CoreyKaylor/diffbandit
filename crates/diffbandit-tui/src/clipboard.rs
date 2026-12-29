//! Zero-dependency system clipboard helper using native OS tools + OSC 52.

use std::io::Write;
use std::process::{Command, Stdio};

use diffbandit_gfx::kitty;

/// Maximum raw payload size (bytes) sent via OSC 52 to avoid choking terminal
/// parsers on multi-megabyte exports.
const MAX_OSC52_BYTES: usize = 512 * 1024;

/// Outcome of a clipboard copy request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardOutcome {
    /// Human-readable description of the transport(s) used (e.g. `"wl-copy"`, `"OSC 52"`).
    pub method: String,
    /// Optional OSC 52 escape sequence for the terminal to flush alongside the next draw.
    pub osc52: Option<String>,
}

/// Encode `input` as standard RFC 4648 base64 without line wrapping.
pub fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;

        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Build an OSC 52 clipboard escape sequence (wrapped in tmux DCS passthrough
/// when `in_tmux` is true).
pub fn osc52_sequence(text: &str, in_tmux: bool) -> Option<String> {
    if text.len() > MAX_OSC52_BYTES {
        return None;
    }
    let b64 = encode_base64(text.as_bytes());
    let seq = format!("\x1b]52;c;{b64}\x07");
    if in_tmux {
        Some(kitty::wrap_tmux_passthrough(&seq))
    } else {
        Some(seq)
    }
}

fn try_command(program: &str, args: &[&str], text: &str) -> Result<(), String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{program}: {e}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(text.as_bytes())
            .map_err(|e| format!("{program} stdin: {e}"))?;
    }

    let output = child
        .wait_with_output()
        .map_err(|e| format!("{program} wait: {e}"))?;
    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        Err(if stderr.is_empty() {
            format!("{program} exited with {}", output.status)
        } else {
            format!("{program}: {stderr}")
        })
    }
}

/// Copy `text` to the system clipboard.
///
/// Honors `DIFFBANDIT_CLIPBOARD_CMD` if set; otherwise tries platform clipboard
/// binaries (`wl-copy`, `xclip`, `xsel`, `pbcopy`, `clip.exe`) and also builds
/// an OSC 52 sequence so Kitty/Ghostty/SSH terminals receive the payload even
/// without a local clipboard utility.
pub fn copy_to_clipboard(text: &str, in_tmux: bool) -> Result<ClipboardOutcome, String> {
    if let Ok(custom) = std::env::var("DIFFBANDIT_CLIPBOARD_CMD") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            if trimmed == "osc52" {
                let osc = osc52_sequence(text, in_tmux)
                    .ok_or_else(|| "text too large for OSC 52 clipboard".to_string())?;
                return Ok(ClipboardOutcome {
                    method: "OSC 52".to_string(),
                    osc52: Some(osc),
                });
            }
            let mut parts = trimmed.split_whitespace();
            if let Some(prog) = parts.next() {
                let args: Vec<&str> = parts.collect();
                try_command(prog, &args, text)?;
                return Ok(ClipboardOutcome {
                    method: prog.to_string(),
                    osc52: None,
                });
            }
        }
    }

    let osc52 = osc52_sequence(text, in_tmux);

    let mut native_used: Option<&'static str> = None;
    #[cfg(target_os = "macos")]
    {
        if try_command("pbcopy", &[], text).is_ok() {
            native_used = Some("pbcopy");
        }
    }
    #[cfg(target_os = "windows")]
    {
        if try_command("clip.exe", &[], text).is_ok() {
            native_used = Some("clip.exe");
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let has_wayland = std::env::var_os("WAYLAND_DISPLAY")
            .is_some_and(|v| !v.is_empty());
        let has_x11 = std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty());
        if has_wayland && try_command("wl-copy", &[], text).is_ok() {
            native_used = Some("wl-copy");
        } else if has_x11 && try_command("xclip", &["-selection", "clipboard"], text).is_ok() {
            native_used = Some("xclip");
        } else if has_x11 && try_command("xsel", &["--clipboard", "--input"], text).is_ok() {
            native_used = Some("xsel");
        } else if try_command("wl-copy", &[], text).is_ok() {
            native_used = Some("wl-copy");
        } else if try_command("clip.exe", &[], text).is_ok() {
            native_used = Some("clip.exe");
        }
    }

    match (native_used, osc52) {
        (Some(bin), osc) => Ok(ClipboardOutcome {
            method: bin.to_string(),
            osc52: osc,
        }),
        (None, Some(osc)) => Ok(ClipboardOutcome {
            method: "OSC 52".to_string(),
            osc52: Some(osc),
        }),
        (None, None) => Err(
            "no clipboard tool found (install wl-copy, xclip, xsel, or pbcopy) and text exceeds OSC 52 limit"
                .to_string(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_encodes_rfc4648_vectors() {
        assert_eq!(encode_base64(b""), "");
        assert_eq!(encode_base64(b"f"), "Zg==");
        assert_eq!(encode_base64(b"fo"), "Zm8=");
        assert_eq!(encode_base64(b"foo"), "Zm9v");
        assert_eq!(encode_base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn osc52_wraps_for_tmux() {
        let plain = osc52_sequence("hi", false).unwrap();
        assert_eq!(plain, "\x1b]52;c;aGk=\x07");

        let tmux = osc52_sequence("hi", true).unwrap();
        assert!(tmux.starts_with("\x1bPtmux;"));
        assert!(tmux.contains("aGk="));
        assert!(tmux.ends_with("\x1b\\"));
    }
}
