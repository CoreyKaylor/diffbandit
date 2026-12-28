#!/usr/bin/env python3
"""Record crisp Kitty-Graphics Ghostty keyframe GIFs for DiffBandit's README.

Usage:
  demo/record.py                  # record all 6 demos
  demo/record.py 01 02            # record matching demos by prefix
"""

import fcntl
import json
import os
import pathlib
import pty
import select
import shutil
import signal
import struct
import subprocess
import sys
import termios
import time
import zlib

ROOT = pathlib.Path(__file__).resolve().parent.parent
DEMO_DIR = ROOT / "demo"
OUT_GIF_DIR = ROOT / "docs" / "demo" / "ghostty"
STILLS_DIR = pathlib.Path("/tmp/diffbandit-tui-demo-stills")
WORK = pathlib.Path("/tmp/diffbandit-tui-demo")
BIN = ROOT / "target" / "release" / "diffbandit"
HYPR_CLASS = "com.diffbandit.tuidemo"
DEMO_WS = os.environ.get("DEMO_WORKSPACE", "99")


# ---------------------------------------------------------------------------
# Minimal PNG writer (zero external Python deps) for crisp UI badge assets

def encode_png(w: int, h: int, rgba: bytes) -> bytes:
    def chunk(tag: bytes, data: bytes) -> bytes:
        crc = zlib.crc32(tag + data) & 0xFFFFFFFF
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", crc)

    raw = bytearray()
    stride = w * 4
    for y in range(h):
        raw.append(0)
        raw.extend(rgba[y * stride : (y + 1) * stride])
    ihdr = struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", ihdr)
        + chunk(b"IDAT", zlib.compress(bytes(raw), 6))
        + chunk(b"IEND", b"")
    )


def make_badge_png(variant: str) -> bytes:
    w, h = 360, 220
    buf = bytearray(w * h * 4)

    def set_px(x, y, r, g, b, a=255):
        if 0 <= x < w and 0 <= y < h:
            i = (y * w + x) * 4
            buf[i : i + 4] = bytes((r, g, b, a))

    def fill_rect(x0, y0, rw, rh, col):
        r, g, b, a = col
        for y in range(max(0, y0), min(h, y0 + rh)):
            for x in range(max(0, x0), min(w, x0 + rw)):
                i = (y * w + x) * 4
                buf[i : i + 4] = bytes((r, g, b, a))

    def fill_circle(cx, cy, rad, col):
        r2 = rad * rad
        for y in range(cy - rad, cy + rad + 1):
            for x in range(cx - rad, cx + rad + 1):
                if (x - cx) ** 2 + (y - cy) ** 2 <= r2:
                    set_px(x, y, *col)

    # Dark card backdrop with subtle gradient
    for y in range(h):
        t = y / max(1, h - 1)
        br = int(24 + t * 12)
        bg = int(24 + t * 14)
        bb = int(38 + t * 20)
        for x in range(w):
            set_px(x, y, br, bg, bb, 255)

    # Card frame & header bar
    fill_rect(18, 18, w - 36, h - 36, (36, 39, 58, 255))
    fill_rect(18, 18, w - 36, 34, (49, 50, 68, 255))
    # Window traffic lights
    fill_circle(36, 35, 6, (243, 139, 168, 255))
    fill_circle(56, 35, 6, (249, 226, 175, 255))
    fill_circle(76, 35, 6, (166, 227, 161, 255))

    # Left sidebar mock
    fill_rect(26, 60, 74, 132, (24, 24, 37, 255))
    fill_rect(34, 72, 56, 10, (137, 180, 250, 255))
    fill_rect(34, 92, 46, 8, (108, 112, 134, 255))
    fill_rect(34, 108, 52, 8, (108, 112, 134, 255))
    fill_rect(34, 124, 42, 8, (108, 112, 134, 255))

    # Main content bars (left & right diff panes mock)
    fill_rect(110, 60, 100, 132, (30, 30, 46, 255))
    fill_rect(236, 60, 100, 132, (30, 30, 46, 255))
    # Bezier-like ribbon connecting them
    for x in range(210, 236):
        u = (x - 210) / 26.0
        s = u * u * (3 - 2 * u)
        yc = int(96 + s * 22)
        for dy in range(-12, 13):
            set_px(x, yc + dy, 137, 180, 250, 255)

    # Code lines in left & right panes
    for idx, yy in enumerate([74, 90, 106, 122, 138, 154, 170]):
        w_l = 66 if idx % 2 == 0 else 52
        fill_rect(118, yy, w_l, 7, (166, 173, 200, 255))
        fill_rect(244, yy, w_l, 7, (166, 173, 200, 255))

    if variant == "left":
        # v0.2 pill (blue) and old status bar
        fill_rect(260, 26, 70, 18, (137, 180, 250, 255))
        fill_rect(118, 90, 82, 14, (243, 139, 168, 255))
        fill_rect(244, 106, 82, 14, (137, 180, 250, 255))
    else:
        # v0.3 pill (green), updated highlight block, violet moved ribbon & badge!
        fill_rect(260, 26, 70, 18, (166, 227, 161, 255))
        fill_rect(118, 90, 82, 14, (203, 166, 247, 255))
        fill_rect(244, 138, 84, 18, (166, 227, 161, 255))
        # Extra violet accent circle + new notification dot
        fill_circle(316, 172, 12, (203, 166, 247, 255))
        fill_rect(34, 142, 54, 10, (166, 227, 161, 255))

    return encode_png(w, h, bytes(buf))


# ---------------------------------------------------------------------------
# Fixture builder

def git(cwd: pathlib.Path, *args: str, env_extra=None):
    env = os.environ.copy()
    env.update(
        {
            "GIT_CONFIG_GLOBAL": "/dev/null",
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_AUTHOR_NAME": "Corey Kaylor",
            "GIT_AUTHOR_EMAIL": "corey@diffbandit.dev",
            "GIT_COMMITTER_NAME": "Corey Kaylor",
            "GIT_COMMITTER_EMAIL": "corey@diffbandit.dev",
        }
    )
    if env_extra:
        env.update(env_extra)
    subprocess.run(["git", *args], cwd=cwd, env=env, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def build_fixtures():
    if WORK.exists():
        shutil.rmtree(WORK)
    WORK.mkdir(parents=True)

    # 1. Rich Git Repository for Demos 01, 02, 03, 06
    repo = WORK / "repo"
    (repo / "src").mkdir(parents=True)
    (repo / "assets").mkdir(parents=True)
    git(repo, "init", "-b", "main")

    (repo / "README.md").write_text("# diffbandit-demo\n\nInteractive terminal diff workbench.\n")
    (repo / "src" / "config.rs").write_text(
        "pub struct Settings {\n    pub fold_context: usize,\n    pub scroll_lock: bool,\n}\n"
    )
    (repo / "src" / "renderer.rs").write_text(
        """use crate::theme::Theme;

pub struct Surface {
    pub cols: usize,
    pub rows: usize,
}

pub fn render_ribbon_card(title: &str, width: usize, theme: &Theme) -> String {
    let padding = 16;
    let border = 2;
    let inner_width = width.saturating_sub(padding);
    let accent = theme.accent_hex();
    format!("[{accent}:{border}] {title} ({inner_width}px)")
}

pub fn compute_viewport_metrics(rows: usize, top: usize, total: usize) -> (usize, usize) {
    let clamped_top = top.clamp(1, total.max(1));
    let visible_end = (clamped_top + rows).min(total);
    let span = visible_end.saturating_sub(clamped_top);
    let ratio = (span * 100) / total.max(1);
    (clamped_top, ratio)
}

pub fn format_status_badge(staged: usize, unstaged: usize) -> String {
    format!("staged:{staged} unstaged:{unstaged}")
}

pub fn clear_surface(surface: &mut Surface) {
    surface.cols = 0;
    surface.rows = 0;
}
"""
    )
    (repo / "Cargo.lock").write_text(
        """# This file is automatically @generated by Cargo.
version = 3

[[package]]
name = "crossterm"
version = "0.27.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "aaaa1111"

[[package]]
name = "diffbandit-diff"
version = "0.2.0"

[[package]]
name = "rustix"
version = "0.38.30"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "bbbb2222"

[[package]]
name = "serde"
version = "1.0.197"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "cccc3333"
"""
    )
    (repo / "assets" / "badge.png").write_bytes(make_badge_png("left"))
    git(repo, "add", ".")
    git(repo, "commit", "-m", "feat: initialize diffbandit rendering engine")
    git(repo, "tag", "v0.2.0")

    # Feature branch 1 (merged) for nice DAG fork & merge
    git(repo, "checkout", "-b", "feat/kitty-ribbons")
    (repo / "src" / "curves.rs").write_text(
        "pub fn cubic_bezier(t: f64, p0: f64, p1: f64, p2: f64, p3: f64) -> f64 {\n"
        "    let u = 1.0 - t;\n"
        "    u*u*u*p0 + 3.0*u*u*t*p1 + 3.0*u*t*t*p2 + t*t*t*p3\n"
        "}\n"
    )
    git(repo, "add", ".")
    git(repo, "commit", "-m", "feat(gfx): anti-aliased cubic-bezier diff ribbons")
    (repo / "src" / "curves.rs").write_text(
        (repo / "src" / "curves.rs").read_text()
        + "\npub fn clamp_px(v: f64, max_v: f64) -> f64 { v.clamp(0.0, max_v) }\n"
    )
    git(repo, "add", ".")
    git(repo, "commit", "-m", "perf(gfx): 4x subsampled coverage rasterizer")

    git(repo, "checkout", "main")
    (repo / "src" / "config.rs").write_text(
        "pub struct Settings {\n    pub fold_context: usize,\n    pub scroll_lock: bool,\n    pub detect_moved: bool,\n}\n"
    )
    git(repo, "add", ".")
    git(repo, "commit", "-m", "feat(config): add moved-block detection toggle")
    git(repo, "merge", "--no-ff", "feat/kitty-ribbons", "-m", "Merge branch 'feat/kitty-ribbons'")

    # Active side branch for Branches workspace fork diagram
    git(repo, "checkout", "-b", "feat/image-diff")
    (repo / "src" / "image.rs").write_text(
        "pub enum ImageMode { SideBySide, Swipe, Onion, Diff, Subtract }\n"
    )
    git(repo, "add", ".")
    git(repo, "commit", "-m", "feat(image): add 5 interactive Kitty image diff modes")
    (repo / "src" / "image.rs").write_text(
        "pub enum ImageMode { SideBySide, Swipe, Onion, Diff, Subtract }\n"
        "pub const DEFAULT_THRESHOLD: f32 = 0.05;\n"
    )
    git(repo, "add", ".")
    git(repo, "commit", "-m", "feat(image): perceptual YIQ heatmap and image hunks")

    # Back on main with 3 clean commits ahead (great for Interactive Rebase Planner!)
    git(repo, "checkout", "main")
    (repo / "src" / "hex.rs").write_text("pub const BYTES_PER_ROW: usize = 16;\n")
    git(repo, "add", ".")
    git(repo, "commit", "-m", "feat(diff): binary detection and hex dump core")
    (repo / "src" / "folder.rs").write_text("pub enum FolderStatus { Same, Different, LeftOnly, RightOnly }\n")
    git(repo, "add", ".")
    git(repo, "commit", "-m", "feat(diff): recursive folder tree comparison")
    (repo / "src" / "hg.rs").write_text("pub const HG_BIN: &str = \"hg\";\n")
    git(repo, "add", ".")
    git(repo, "commit", "-m", "fixup! polish Mercurial status parser")

    # Working tree changes: moved-with-edits in renderer.rs, Cargo.lock smart diff, badge.png visual diff!
    (repo / "src" / "renderer.rs").write_text(
        """use crate::theme::Theme;

pub struct Surface {
    pub cols: usize,
    pub rows: usize,
    pub hidpi_scale: f32,
}

pub fn compute_viewport_metrics(rows: usize, top: usize, total: usize) -> (usize, usize) {
    let clamped_top = top.clamp(1, total.max(1));
    let visible_end = (clamped_top + rows).min(total);
    let span = visible_end.saturating_sub(clamped_top);
    let ratio = (span * 100) / total.max(1);
    (clamped_top, ratio)
}

pub fn format_status_badge(staged: usize, unstaged: usize, moves: usize) -> String {
    format!("staged:{staged} unstaged:{unstaged} moved:{moves}")
}

pub fn render_ribbon_card(title: &str, width: usize, theme: &Theme) -> String {
    let padding = 24;
    let border = 2;
    let inner_width = width.saturating_sub(padding);
    let accent = theme.accent_hex();
    format!("[{accent}:{border}] {title} ({inner_width}px)")
}

pub fn clear_surface(surface: &mut Surface) {
    surface.cols = 0;
    surface.rows = 0;
}
"""
    )
    (repo / "Cargo.lock").write_text(
        """# This file is automatically @generated by Cargo.
version = 3

[[package]]
name = "crossterm"
version = "0.28.1"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "aaaa9999"

[[package]]
name = "diffbandit-diff"
version = "0.3.0"

[[package]]
name = "rustix"
version = "0.38.44"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "bbbb9999"

[[package]]
name = "serde"
version = "1.0.217"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "cccc9999"

[[package]]
name = "zstd"
version = "0.13.2"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "dddd4444"
"""
    )
    (repo / "assets" / "badge.png").write_bytes(make_badge_png("right"))

    # Standalone image pair for Demo 02 (full-bleed Visual Image Diff)
    img_dir = WORK / "images"
    img_dir.mkdir(parents=True)
    (img_dir / "badge_v0.2.png").write_bytes(make_badge_png("left"))
    (img_dir / "badge_v0.3.png").write_bytes(make_badge_png("right"))

    # 2. 3-Way Merge Fixture (Demo 04)
    mdir = WORK / "merge"
    mdir.mkdir(parents=True)
    (mdir / "base.rs").write_text(
        """pub struct ClientConfig {
    pub endpoint: String,
    pub retries: u8,
}

pub fn connect(host: &str, port: u16) -> String {
    let addr = format!("{host}:{port}");
    addr
}

pub fn build_headers(agent: &str) -> Vec<String> {
    vec![
        format!("User-Agent: {agent}"),
        "Accept: application/json".to_string(),
    ]
}

pub const TIMEOUT_MS: u64 = 1_000;

pub fn health_check() -> bool {
    true
}
"""
    )
    (mdir / "local.rs").write_text(
        """pub struct ClientConfig {
    pub endpoint: String,
    pub retries: u8,
    pub keepalive_secs: u64,
}

pub fn connect(host: &str, port: u16, tls: bool) -> String {
    let addr = format!("{host}:{port}");
    addr
}

pub fn build_headers(agent: &str) -> Vec<String> {
    vec![
        format!("User-Agent: {agent}"),
        "Accept: application/json".to_string(),
        "X-Trace-Id: enabled".to_string(),
        "X-Compression: zstd".to_string(),
    ]
}

pub const TIMEOUT_MS: u64 = 2_500;

pub fn health_check() -> bool {
    true
}
"""
    )
    (mdir / "remote.rs").write_text(
        """pub struct ClientConfig {
    pub endpoint: String,
    pub retries: u8,
}

pub fn dial_server(host: &str, port: u16) -> String {
    let addr = format!("{host}:{port}");
    addr
}

pub fn build_headers(agent: &str) -> Vec<String> {
    vec![
        format!("User-Agent: {agent}"),
        "Accept: application/vnd.diffbandit+json".to_string(),
    ]
}

pub const TIMEOUT_MS: u64 = 5_000;

pub fn health_check() -> bool {
    true
}
"""
    )
    (mdir / "out.rs").write_text((mdir / "base.rs").read_text())

    # 3. Recursive Folder & Binary Hex Fixture (Demo 05)
    fleft = WORK / "folder" / "left"
    fright = WORK / "folder" / "right"
    for d in ["assets", "docs", "src"]:
        (fleft / d).mkdir(parents=True)
        (fright / d).mkdir(parents=True)

    (fleft / "assets" / "firmware.bin").write_bytes(
        b"\x7fDBN\x00\x01\x00\x00DIFFBANDIT_V1\x00\x00\x00"
        b"\x10\x20\x30\x40\x50\x60\x70\x80\x90\xa0\xb0\xc0\xd0\xe0\xf0\xff"
        b"HEADER:OK\x00\x00\x00\x00\x00\x00\x00"
        b"\xde\xad\xbe\xef\x01\x02\x03\x04PAYLOAD_ALPHA!\x00\x00"
    )
    (fright / "assets" / "firmware.bin").write_bytes(
        b"\x7fDBN\x00\x02\x00\x00DIFFBANDIT_V2\x00\x00\x00"
        b"\x10\x20\x30\x40\x50\x60\x70\x80\x90\xa0\xb0\xc0\xd0\xe0\xf0\xff"
        b"HEADER:OK\x00\x00\x00\x00\x00\x00\x00"
        b"\xca\xfe\xba\xbe\x01\x02\x03\x04PAYLOAD_BETA!!\x00\x00"
    )
    (fleft / "assets" / "same.txt").write_text("identical across both trees\n")
    (fright / "assets" / "same.txt").write_text("identical across both trees\n")
    (fleft / "docs" / "legacy.md").write_text("# Legacy Notes\nRemoved in v0.3.\n")
    (fright / "docs" / "migration.md").write_text("# Migration Guide\nAdded in v0.3.\n")
    (fleft / "src" / "app.rs").write_text("pub fn version() -> &'static str {\n    \"0.2.0\"\n}\n")
    (fright / "src" / "app.rs").write_text("pub fn version() -> &'static str {\n    \"0.3.0\"\n}\n")
    (fleft / "src" / "whitespace.rs").write_text("fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n")
    (fright / "src" / "whitespace.rs").write_text("fn add(a: i32,   b: i32) -> i32 {\n        a + b\n}\n")


# ---------------------------------------------------------------------------
# Demo definitions: each step is ("keys", bytes_str, wait_s) or ("snap", label, duration_s)

DEMOS = [
    {
        "name": "01-diff-and-moved-blocks",
        "cwd": WORK / "repo",
        "args": [],
        "steps": [
            # Boot lands on Cargo.lock (Smart Dependency Delta View) -> snap!
            ("wait", 0.9),
            ("snap", "a-smart-lockfile", 2.0),
            # Toggle x -> raw lockfile, then back to smart
            ("keys", "x", 0.45),
            ("snap", "b-raw-lockfile", 1.2),
            ("keys", "x", 0.4),
            # In Tree sidebar, src/renderer.rs is directly above Cargo.lock -> press k!
            ("keys", "k", 0.6),
            ("snap", "c-moved-ribbon", 2.2),
            # Focus diff, jump to moved block hunk, align side-by-side with gM
            ("keys", "\r", 0.4),
            ("keys", "]c", 0.4),
            ("keys", "]c", 0.45),
            ("snap", "d-moved-active", 1.8),
            ("keys", "gM", 0.5),
            ("snap", "e-moved-aligned", 2.0),
            ("keys", "gM", 0.35),
            # Fold unchanged lines (gzf)
            ("keys", "gzf", 0.45),
            ("snap", "f-folded", 1.8),
            ("keys", "q", 0.2),
        ],
    },
    {
        "name": "02-visual-image-diff",
        "cwd": WORK / "images",
        "args": [
            "diff",
            str(WORK / "images" / "badge_v0.2.png"),
            str(WORK / "images" / "badge_v0.3.png"),
        ],
        "steps": [
            ("wait", 1.0),
            ("snap", "a-side-by-side", 2.0),
            # Swipe curtain (2) and slide right/left
            ("keys", "2", 0.55),
            ("snap", "b-swipe-mid", 1.3),
            ("keys", "llll", 0.45),
            ("snap", "c-swipe-right", 1.1),
            ("keys", "hhhhhhhh", 0.45),
            ("snap", "d-swipe-left", 1.1),
            # Onion skin (3)
            ("keys", "3", 0.55),
            ("snap", "e-onion", 1.4),
            # Perceptual pixel diff + bounding boxes (4)
            ("keys", "4", 0.6),
            ("snap", "f-pixel-diff", 2.0),
            # Difference |A-B| (5)
            ("keys", "5", 0.55),
            ("snap", "g-subtract", 1.6),
            # Toggle x -> Binary Hex Diff!
            ("keys", "x", 0.55),
            ("snap", "h-hex-fallback", 2.0),
            ("keys", "q", 0.2),
        ],
    },
    {
        "name": "03-git-workbench-log-branches-rebase",
        "cwd": WORK / "repo",
        "args": ["log"],
        "steps": [
            ("wait", 0.9),
            ("snap", "a-log-dag", 2.0),
            ("keys", "jj", 0.45),
            ("snap", "b-log-detail", 1.6),
            # Switch to Branches workspace (B) showing Bezier fork diagram
            ("keys", "B", 0.65),
            ("snap", "c-branches-fork", 2.0),
            ("keys", "j", 0.5),
            ("snap", "d-branches-feature", 2.0),
            # Return to Log (L) and open Interactive Rebase Planner (i) on ancestor commit
            ("keys", "L", 0.55),
            ("keys", "jjj", 0.45),
            ("keys", "i", 0.55),
            ("snap", "e-rebase-plan", 1.8),
            # Mark commits in planner: squash/fixup
            ("keys", "j", 0.35),
            ("keys", "s", 0.4),
            ("keys", "j", 0.35),
            ("keys", "f", 0.45),
            ("snap", "f-rebase-edited", 2.4),
            ("keys", "\x1b", 0.25),
            ("keys", "q", 0.2),
        ],
    },
    {
        "name": "04-three-way-merge",
        "cwd": WORK / "merge",
        "args": [
            "merge",
            str(WORK / "merge" / "base.rs"),
            str(WORK / "merge" / "local.rs"),
            str(WORK / "merge" / "remote.rs"),
            str(WORK / "merge" / "out.rs"),
        ],
        "steps": [
            ("wait", 0.9),
            ("snap", "a-open", 2.0),
            # Simple-resolve conflict 1 with gs (`fn dial_server(host, port, tls)`)!
            ("keys", "gs", 0.5),
            ("snap", "b-simple-resolved", 2.0),
            # Next conflict (build_headers) -> accept both (gb)
            ("keys", "]c", 0.45),
            ("snap", "c-conflict-2", 1.4),
            ("keys", "gb", 0.5),
            ("snap", "d-accept-both", 1.8),
            # Next conflict (TIMEOUT_MS) -> accept local (>>)
            ("keys", "]c", 0.45),
            ("keys", ">>", 0.5),
            ("snap", "e-all-resolved", 2.2),
            ("keys", "q", 0.2),
        ],
    },
    {
        "name": "05-folder-and-hex-diff",
        "cwd": WORK / "folder",
        "args": ["edit", str(WORK / "folder" / "left"), str(WORK / "folder" / "right")],
        "steps": [
            ("wait", 0.9),
            ("snap", "a-folder-tree", 2.0),
            # Filter to Differences (s)
            ("keys", "s", 0.45),
            ("snap", "b-filter-diffs", 1.5),
            # Drill into firmware.bin -> Hex Binary Diff
            ("keys", "]c", 0.4),
            ("keys", "\r", 0.55),
            ("snap", "c-hex-diff", 2.2),
            # Return to folder (q), jump to whitespace.rs, open & toggle gzw
            ("keys", "q", 0.45),
            ("keys", "]c", 0.3),
            ("keys", "]c", 0.3),
            ("keys", "]c", 0.3),
            ("keys", "]c", 0.35),
            ("keys", "\r", 0.5),
            ("snap", "d-ws-diff", 1.5),
            ("keys", "gzw", 0.45),
            ("snap", "e-ws-ignored", 1.8),
            ("keys", "q", 0.35),
            ("keys", "q", 0.2),
        ],
    },
    {
        "name": "06-staging-commit-and-reflog",
        "cwd": WORK / "repo",
        "args": [],
        "steps": [
            ("wait", 0.9),
            # Move up from Cargo.lock to src/renderer.rs, focus diff, stage hunk #1 (Space -> green ▎ marker!)
            ("keys", "k", 0.55),
            ("keys", "\r", 0.4),
            ("keys", " ", 0.55),
            ("snap", "a-hunk-staged", 2.0),
            # Open Commit Modal (cc)
            ("keys", "cc", 0.5),
            ("snap", "b-commit-modal", 1.8),
            ("keys", "\x1b", 0.35),
            # Open Git Reflog Time Machine (O)
            ("keys", "O", 0.65),
            ("snap", "c-reflog-head", 1.8),
            ("keys", "jj", 0.5),
            ("snap", "d-reflog-delta", 2.2),
            ("keys", "q", 0.2),
        ],
    },
]


# ---------------------------------------------------------------------------
# Child PTY driver mode (invoked inside the Ghostty window)

def run_driver(spec_path: str):
    spec = json.loads(pathlib.Path(spec_path).read_text())
    out_dir = pathlib.Path(spec["out_dir"])
    winid_file = out_dir / "winid"
    geom = ""
    for _ in range(150):
        if winid_file.exists():
            geom = winid_file.read_text().strip()
            if geom:
                break
        time.sleep(0.05)
    if not geom:
        (out_dir / "error").write_text("timed out waiting for window geometry")
        (out_dir / "done").write_text("1")
        return

    # Save Ghostty tty settings and put stdin in raw mode so Kitty probe replies pass through!
    stdin_fd = sys.stdin.fileno()
    stdout_fd = sys.stdout.fileno()
    old_tty = termios.tcgetattr(stdin_fd)
    winsz = fcntl.ioctl(stdout_fd, termios.TIOCGWINSZ, b"\x00" * 8)

    pid, master_fd = pty.fork()
    if pid == 0:
        os.chdir(spec["cwd"])
        os.execv(spec["bin"], [spec["bin"], *spec["args"]])

    fcntl.ioctl(master_fd, termios.TIOCSWINSZ, winsz)

    # Put Ghostty stdin into raw mode so Kitty graphics probe answers flow directly to child!
    raw_tty = termios.tcgetattr(stdin_fd)
    raw_tty[0] &= ~(termios.ICRNL | termios.IXON)
    raw_tty[3] &= ~(termios.ECHO | termios.ICANON | termios.ISIG | termios.IEXTEN)
    raw_tty[6][termios.VMIN] = 0
    raw_tty[6][termios.VTIME] = 0
    termios.tcsetattr(stdin_fd, termios.TCSANOW, raw_tty)

    def pump(duration: float):
        deadline = time.monotonic() + duration
        while True:
            rem = deadline - time.monotonic()
            if rem <= 0:
                break
            r, _, _ = select.select([master_fd, stdin_fd], [], [], min(0.03, rem))
            if master_fd in r:
                try:
                    data = os.read(master_fd, 65536)
                    if not data:
                        break
                    os.write(stdout_fd, data)
                except OSError:
                    break
            if stdin_fd in r:
                try:
                    data = os.read(stdin_fd, 4096)
                    if data:
                        os.write(master_fd, data)
                except OSError:
                    pass

    frames = []
    frame_idx = 0
    try:
        for step in spec["steps"]:
            kind = step[0]
            if kind == "wait":
                pump(float(step[1]))
            elif kind == "keys":
                os.write(master_fd, step[1].encode("utf-8"))
                pump(float(step[2]))
            elif kind == "snap":
                label, dur = step[1], float(step[2])
                # Let terminal finish rendering any pending Kitty frames
                pump(0.18)
                frame_idx += 1
                png = out_dir / f"f{frame_idx:02d}-{label}.png"
                subprocess.run(["grim", "-g", geom, str(png)], check=True)
                STILLS_DIR.mkdir(parents=True, exist_ok=True)
                shutil.copy2(png, STILLS_DIR / f"{spec['name']}-{label}.png")
                frames.append((png, dur))

        pump(0.2)
    except Exception as exc:
        (out_dir / "error").write_text(str(exc))
    finally:
        termios.tcsetattr(stdin_fd, termios.TCSANOW, old_tty)
        try:
            os.kill(pid, signal.SIGTERM)
        except OSError:
            pass
        try:
            os.waitpid(pid, 0)
        except OSError:
            pass

    if frames:
        lines = []
        for png, dur in frames:
            lines.append(f"file '{png}'")
            lines.append(f"duration {dur:.3f}")
        lines.append(f"file '{frames[-1][0]}'")
        (out_dir / "frames.txt").write_text("\n".join(lines) + "\n")
    (out_dir / "done").write_text("1")


# ---------------------------------------------------------------------------
# Hyprland host orchestration

def hypr_active_ws() -> str:
    out = subprocess.check_output(["hyprctl", "activeworkspace", "-j"], text=True)
    return str(json.loads(out).get("id", ""))


def hypr_switch_ws(ws: str):
    if not ws:
        return
    subprocess.run(["hyprctl", "dispatch", "workspace", ws], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def hypr_find_window():
    out = subprocess.check_output(["hyprctl", "clients", "-j"], text=True)
    for c in json.loads(out):
        if c.get("class") == HYPR_CLASS and c["size"][0] > 0 and c["size"][1] > 0:
            addr = c["address"]
            x, y = c["at"]
            w, h = c["size"]
            return addr, f"{x},{y} {w}x{h}"
    return None, None


def record_demo(demo: dict):
    name = demo["name"]
    out_dir = WORK / "rec" / name
    if out_dir.exists():
        shutil.rmtree(out_dir)
    out_dir.mkdir(parents=True)
    OUT_GIF_DIR.mkdir(parents=True, exist_ok=True)

    spec_path = out_dir / "spec.json"
    spec_path.write_text(
        json.dumps(
            {
                "name": name,
                "bin": str(BIN),
                "cwd": str(demo["cwd"]),
                "args": demo["args"],
                "steps": demo["steps"],
                "out_dir": str(out_dir),
            }
        )
    )
    run_conf = out_dir / "run.conf"
    run_conf.write_text(f"command = /usr/bin/env python3 {__file__} --driver {spec_path}\n")

    hypr_switch_ws(DEMO_WS)
    # Wait until any previous demo Ghostty window has fully closed.
    for _ in range(50):
        prev_addr, _ = hypr_find_window()
        if not prev_addr:
            break
        subprocess.run(["hyprctl", "dispatch", "closewindow", f"address:{prev_addr}"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        time.sleep(0.1)

    # Register floating, centered, borderless, opaque rule (Hyprland Lua eval + keyword fallback).
    escaped = HYPR_CLASS.replace(".", "\\\\.")
    r = subprocess.run(
        [
            "hyprctl",
            "eval",
            f"hl.window_rule({{ match = {{ class = '^{escaped}$' }}, workspace = '{DEMO_WS}', float = true, center = true, border_size = 0, no_anim = true, no_shadow = true, opaque = true, rounding = 0 }})",
        ],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    if r.returncode != 0:
        subprocess.run(
            [
                "hyprctl",
                "keyword",
                "windowrule",
                f"workspace {DEMO_WS}, float on, center on, border_size 0, no_anim on, no_shadow on, opaque on, rounding 0, match:class ^{HYPR_CLASS.replace('.', '\\\\.')}$",
            ],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )

    proc = subprocess.Popen(
        [
            "ghostty",
            "--config-default-files=false",
            f"--config-file={DEMO_DIR / 'ghostty.conf'}",
            f"--config-file={run_conf}",
            f"--class={HYPR_CLASS}",
        ],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )

    addr, geom = None, None
    for _ in range(100):
        addr, geom = hypr_find_window()
        if addr:
            break
        time.sleep(0.1)
    if not addr:
        proc.terminate()
        raise RuntimeError(f"{name}: Ghostty window never appeared")

    time.sleep(0.45)
    # Guarantee floating + centered at Ghostty's natural 148x34 cell size (~1554x782).
    subprocess.run(["hyprctl", "dispatch", "focuswindow", f"address:{addr}"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    subprocess.run(["hyprctl", "dispatch", "resizewindowpixel", f"exact 1560 860,address:{addr}"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    subprocess.run(["hyprctl", "dispatch", "centerwindow"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    time.sleep(0.25)
    addr, geom = hypr_find_window()
    if not geom:
        proc.terminate()
        raise RuntimeError(f"{name}: Ghostty window vanished before capture")
    print(f"=== {name} ({geom}) ===", flush=True)
    (out_dir / "winid").write_text(geom)

    for _ in range(1200):
        if (out_dir / "done").exists():
            break
        time.sleep(0.1)
    try:
        proc.wait(timeout=4)
    except subprocess.TimeoutExpired:
        proc.terminate()
    subprocess.run(["hyprctl", "dispatch", "closewindow", f"address:{addr}"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    for _ in range(30):
        still, _ = hypr_find_window()
        if not still:
            break
        time.sleep(0.05)

    if (out_dir / "error").exists():
        raise RuntimeError(f"{name} driver error: {(out_dir / 'error').read_text()}")
    if not (out_dir / "frames.txt").exists():
        raise RuntimeError(f"{name}: no frames captured")

    gif_path = OUT_GIF_DIR / f"{name}.gif"
    palette = "split[a][b];[a]palettegen=stats_mode=full:max_colors=256[p];[b][p]paletteuse=dither=bayer:bayer_scale=5:diff_mode=rectangle"
    subprocess.run(
        [
            "ffmpeg",
            "-v",
            "error",
            "-y",
            "-f",
            "concat",
            "-safe",
            "0",
            "-i",
            str(out_dir / "frames.txt"),
            "-vf",
            palette,
            "-fps_mode",
            "vfr",
            "-loop",
            "0",
            str(gif_path),
        ],
        check=True,
    )
    size_kb = gif_path.stat().st_size / 1024.0
    print(f"  -> {gif_path} ({size_kb:.1f} KiB)", flush=True)


def main():
    if len(sys.argv) >= 3 and sys.argv[1] == "--driver":
        run_driver(sys.argv[2])
        return

    if not BIN.exists():
        raise SystemExit(f"release binary not found: {BIN} (run cargo build --release first)")

    wants = sys.argv[1:]
    selected = [d for d in DEMOS if not wants or any(d["name"].startswith(w) for w in wants)]
    if not selected:
        raise SystemExit(f"no demos matching {wants}")

    orig_ws = hypr_active_ws()
    try:
        for demo in selected:
            build_fixtures()
            record_demo(demo)
    finally:
        hypr_switch_ws(orig_ws)


if __name__ == "__main__":
    main()
