//! DiffBandit interactive standalone terminal VCS & diff workbench.

mod app;
mod branches_view;
mod cell_render;
mod cli;
mod clipboard;
mod completions;
mod config;
mod detect;
mod folder_view;
mod fuzzy;
mod image_view;
mod local_review;
mod log_view;
mod merge_view;
mod ops_view;
mod pager;
mod panel_tree;
mod pr_review;
mod pr_view;
mod rebase_view;
mod reflog_view;
mod screen;
mod scroll;
mod search;
mod stashes_view;
mod syntax;
mod theme;

use std::io::{self, Write};
use std::time::Duration;

use crossterm::event::{
    self, DisableFocusChange, DisableMouseCapture, EnableFocusChange, EnableMouseCapture, Event,
    KeyEventKind, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, size, window_size, EnterAlternateScreen,
    LeaveAlternateScreen,
};
use diffbandit_gfx::CellSize;

use crate::app::{run_external, App};

fn measure_cell_px(tmux_cell: Option<CellSize>) -> CellSize {
    if let Some(c) = tmux_cell {
        return c;
    }
    if let Ok(ws) = window_size() {
        if ws.width > 0 && ws.height > 0 && ws.columns > 0 && ws.rows > 0 {
            let cw = (ws.width as u32) / (ws.columns as u32);
            let ch = (ws.height as u32) / (ws.rows as u32);
            if cw > 0 && ch > 0 {
                return CellSize::new(cw, ch);
            }
        }
    }
    CellSize::HIDPI_ESTIMATE
}

fn enter_tui() -> io::Result<()> {
    enable_raw_mode()?;
    write_enter_seq(&mut io::stdout())
}

fn write_enter_seq(out: &mut impl Write) -> io::Result<()> {
    execute!(
        out,
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableFocusChange
    )?;
    // Without this protocol, terminals cannot report keys such as Ctrl-1. Terminals that lack it
    // ignore the sequence. On Windows crossterm returns an error, which is safe to ignore.
    let _ = execute!(
        out,
        PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
    );
    out.flush()
}

fn leave_tui(cleanup_seq: &str) -> io::Result<()> {
    write_leave_seq(&mut io::stdout(), cleanup_seq)?;
    disable_raw_mode()
}

fn write_leave_seq(out: &mut impl Write, cleanup_seq: &str) -> io::Result<()> {
    if !cleanup_seq.is_empty() {
        out.write_all(cleanup_seq.as_bytes())?;
    }
    // The alternate screen has its own protocol state, so pop before leaving it.
    let _ = execute!(out, PopKeyboardEnhancementFlags);
    execute!(
        out,
        DisableFocusChange,
        DisableMouseCapture,
        LeaveAlternateScreen
    )?;
    out.write_all(b"\x1b[?25h")?; // restore cursor
    out.flush()
}

fn main() {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(first) = raw_args.first().map(String::as_str) {
        if first == "pager" {
            std::process::exit(pager::run_cli(pager::PagerMode::Pager, &raw_args[1..]));
        } else if first == "ext-diff" {
            std::process::exit(pager::run_cli(pager::PagerMode::ExtDiff, &raw_args[1..]));
        } else if first == "completions" {
            std::process::exit(completions::run_cli(&raw_args[1..]));
        }
    }

    let cfg = match config::load_config() {
        Ok(c) => c,
        Err(err) => {
            eprintln!("diffbandit: {err}");
            std::process::exit(2);
        }
    };

    let parsed = match cli::parse_args_with_config(raw_args, &cfg) {
        Ok(a) => a,
        Err(err) => {
            eprintln!("diffbandit: {err}\nRun `diffbandit --help` for usage.");
            std::process::exit(2);
        }
    };

    if parsed.show_help {
        print!("{}", cli::usage());
        return;
    }
    if parsed.show_version {
        println!("diffbandit {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if parsed.list_themes {
        println!("Built-in themes:");
        for name in theme::BUILTIN_THEME_NAMES {
            let desc = match *name {
                "dark" => "Catppuccin Mocha-inspired dark theme (default)",
                "light" => "GitHub-inspired light theme",
                "terminal" => "Derive colors live from your terminal palette (OSC 10/11/4)",
                "nvim" => "Reuse diffbandit.nvim's cached Neovim colorscheme",
                "catppuccin-mocha" => "Catppuccin Mocha (alias for dark)",
                "catppuccin-latte" => "Catppuccin Latte (light)",
                "tokyo-night" => "Tokyo Night",
                "gruvbox-dark" => "Gruvbox Dark",
                "gruvbox-light" => "Gruvbox Light",
                "nord" => "Nord",
                "rose-pine" => "Rosé Pine",
                "kanagawa" => "Kanagawa Wave",
                "dracula" => "Dracula",
                "one-dark" => "Atom One Dark",
                _ => "",
            };
            println!("  {name:<18} {desc}");
        }
        let custom = config::list_custom_theme_names();
        if !custom.is_empty() {
            println!("\nCustom themes (~/.config/diffbandit/themes/):");
            for name in custom {
                println!("  {name}");
            }
        }
        return;
    }

    let probe_palette = config::theme_needs_terminal_probe(parsed.theme.as_deref(), &cfg);
    let caps = detect::detect_terminal_caps(parsed.renderer, probe_palette);
    let resolved_theme = match config::resolve_theme(
        parsed.theme.as_deref(),
        parsed.transparent,
        &cfg,
        &caps.palette,
    ) {
        Ok(t) => t,
        Err(err) => {
            eprintln!("diffbandit: {err}");
            std::process::exit(2);
        }
    };
    let cell = measure_cell_px(caps.tmux_cell);

    let mut app = match App::new(
        parsed,
        cell,
        caps.use_kitty,
        caps.in_tmux,
        caps.outer_term.as_deref(),
    ) {
        Ok(a) => a,
        Err(err) => {
            eprintln!("diffbandit: {err}");
            std::process::exit(1);
        }
    };
    app.set_theme(resolved_theme);

    // Ensure raw mode & alternate screen are restored even on panic.
    let orig_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = leave_tui("");
        orig_hook(info);
    }));

    if let Err(err) = run_loop(&mut app) {
        let cleanup = app.kitty_cleanup_seq();
        let _ = leave_tui(&cleanup);
        eprintln!("diffbandit: {err}");
        std::process::exit(1);
    }

    let cleanup = app.kitty_cleanup_seq();
    let _ = leave_tui(&cleanup);

    if let Some(review_text) = app.take_stdout_review() {
        let mut stdout = io::stdout();
        let _ = stdout.write_all(review_text.as_bytes());
        if !review_text.ends_with('\n') {
            let _ = stdout.write_all(b"\n");
        }
        let _ = stdout.flush();
    }
}

fn run_loop(app: &mut App) -> io::Result<()> {
    enter_tui()?;

    let mut dirty = true;
    while !app.should_quit {
        if let Some(action) = app.pending_external.take() {
            let cleanup = app.kitty_cleanup_seq();
            leave_tui(&cleanup)?;
            let outcome = run_external(&action);
            enter_tui()?;
            match outcome {
                Ok(msg) => app.status_msg = msg,
                Err(err) => app.status_msg = format!("editor error: {err}"),
            }
            app.refresh_all();
            app.invalidate_gfx();
            dirty = true;
        }

        if app.poll_background() {
            dirty = true;
        }

        if dirty {
            let (w, h) = size().unwrap_or((120, 36));
            let frame = app.render(w, h);
            let mut stdout = io::stdout().lock();
            stdout.write_all(frame.as_bytes())?;
            stdout.flush()?;
            dirty = false;
        }

        if event::poll(Duration::from_millis(50))? {
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Release => {}
                Event::Key(key) => {
                    app.status_msg.clear();
                    app.handle_key(key);
                    dirty = true;
                }
                Event::Mouse(mouse) => {
                    app.handle_mouse(mouse);
                    dirty = true;
                }
                Event::Resize(_, _) => {
                    let tmux_cell = detect::query_tmux().and_then(|i| i.cell);
                    app.cell = measure_cell_px(tmux_cell);
                    app.invalidate_gfx();
                    dirty = true;
                }
                Event::FocusGained => {
                    // Re-transmit Kitty images after tmux window/pane switch!
                    app.invalidate_gfx();
                    dirty = true;
                }
                Event::FocusLost | Event::Paste(_) => {}
            }
        }
    }

    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn keyboard_protocol_is_on_only_inside_the_alternate_screen() {
        let mut enter = Vec::new();
        write_enter_seq(&mut enter).expect("enter sequence");
        let enter = String::from_utf8(enter).expect("utf-8");
        let alt_on = enter.find("\x1b[?1049h").expect("enter alternate screen");
        let push = enter.find("\x1b[>1u").expect("push keyboard protocol");
        assert!(alt_on < push);

        let mut leave = Vec::new();
        write_leave_seq(&mut leave, "").expect("leave sequence");
        let leave = String::from_utf8(leave).expect("utf-8");
        let pop = leave.find("\x1b[<1u").expect("pop keyboard protocol");
        let alt_off = leave.find("\x1b[?1049l").expect("leave alternate screen");
        assert!(pop < alt_off);
    }
}
