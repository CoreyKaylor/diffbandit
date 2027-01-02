//! CLI argument parsing matching `diffbandit`'s git-diff-style interface.

use std::path::PathBuf;

use diffbandit_gfx::{CellSize, ColorspacePreference, WedgeStyle};
use diffbandit_vcs::{DiffScope, ReviewExportFormat};

use crate::config::AppConfig;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RendererMode {
    #[default]
    Auto,
    Kitty,
    Cells,
}

#[derive(Debug, Clone)]
pub struct MergeFilesArg {
    pub base: PathBuf,
    pub local: PathBuf,
    pub remote: PathBuf,
    pub output: PathBuf,
}

#[derive(Debug, Clone)]
pub struct CliArgs {
    pub scope: DiffScope,
    pub merge_files: Option<MergeFilesArg>,
    pub merge_repo_path: Option<String>,
    pub open_log: bool,
    pub open_ops: bool,
    pub open_reflog: bool,
    pub open_prs: bool,
    pub open_pr_number: Option<u64>,
    pub renderer: RendererMode,
    pub wedge_style: WedgeStyle,
    pub colorspace: ColorspacePreference,
    pub cell_px: Option<CellSize>,
    pub theme: Option<String>,
    pub transparent: Option<bool>,
    pub list_themes: bool,
    pub fold_unchanged: bool,
    pub fold_context: usize,
    pub log_page_size: Option<usize>,
    pub ignore_whitespace: bool,
    pub editable_right: bool,
    pub review_stdout: bool,
    pub review_out: Option<PathBuf>,
    pub review_format: ReviewExportFormat,
    pub show_help: bool,
    pub show_version: bool,
}

impl Default for CliArgs {
    fn default() -> Self {
        Self::from_config(&AppConfig::default())
    }
}

impl CliArgs {
    /// Build baseline CLI options from `config.toml` overlaid with `DIFFBANDIT_*`
    /// environment variables (CLI flags parsed later take highest precedence).
    pub fn from_config(cfg: &AppConfig) -> Self {
        let renderer = match std::env::var("DIFFBANDIT_CONNECTOR_RENDERER")
            .ok()
            .as_deref()
            .map(str::trim)
        {
            Some("kitty") => RendererMode::Kitty,
            Some("cells") => RendererMode::Cells,
            Some("auto") => RendererMode::Auto,
            _ => cfg.renderer.unwrap_or(RendererMode::Auto),
        };
        let wedge_style = match std::env::var("DIFFBANDIT_CELL_WEDGES")
            .ok()
            .as_deref()
            .map(str::trim)
        {
            Some("1" | "true") => WedgeStyle::CellFill,
            Some("0" | "false") => WedgeStyle::Unicode,
            _ => {
                if cfg.cell_wedges.unwrap_or(false) {
                    WedgeStyle::CellFill
                } else {
                    WedgeStyle::Unicode
                }
            }
        };
        let fold_unchanged = match std::env::var("DIFFBANDIT_FOLD")
            .ok()
            .as_deref()
            .map(str::trim)
        {
            Some("1" | "true" | "on") => true,
            Some("0" | "false" | "off") => false,
            _ => cfg.fold.unwrap_or(false),
        };
        let fold_context = std::env::var("DIFFBANDIT_FOLD_CONTEXT")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .or(cfg.fold_context)
            .unwrap_or(3);
        Self {
            scope: DiffScope::WorkingTree,
            merge_files: None,
            merge_repo_path: None,
            open_log: false,
            open_ops: false,
            open_reflog: false,
            open_prs: false,
            open_pr_number: None,
            renderer,
            wedge_style,
            colorspace: ColorspacePreference::Auto,
            cell_px: None,
            theme: None,
            transparent: None,
            list_themes: false,
            fold_unchanged,
            fold_context,
            log_page_size: cfg.log_page_size,
            ignore_whitespace: cfg.ignore_whitespace.unwrap_or(false),
            editable_right: false,
            review_stdout: false,
            review_out: None,
            review_format: ReviewExportFormat::Markdown,
            show_help: false,
            show_version: false,
        }
    }
}

pub fn usage() -> &'static str {
    "\
diffbandit — Interactive terminal diff, review, and Git/Jujutsu workbench

USAGE:
  diffbandit                           Working tree changes (with commit panel)
  diffbandit --staged | --cached       Staged changes only
  diffbandit review [BASE]             Review local changes & export comments for agents
  diffbandit compare [--direct] [BASE] Compare working tree against merge-base (or BASE)
  diffbandit show <REV>                Review a single commit
  diffbandit log                       Open commit/change graph browser
  diffbandit pr [NUMBER]               Open GitHub PR browser or review PR #NUMBER (via gh)
  diffbandit reflog                    Open Git reflog time machine
  diffbandit ops                       Open Jujutsu operation log (time machine)
  diffbandit <A>..<B> | <A>...<B>      Compare two revisions
  diffbandit diff <LEFT> <RIGHT>       Compare two files or folders directly (no repo needed)
  diffbandit folder <LEFT> <RIGHT>     Compare two folders recursively
  diffbandit edit <LEFT> <RIGHT>       Editable file/folder diff (right side editable; jj split)
  diffbandit merge <FILE>              Open 3-way merge for a conflicted repo file
  diffbandit merge <B> <L> <R> [OUT]   3-way merge files (git mergetool / jj merge-editor)
  diffbandit pager [OPTIONS]           ANSI + Kitty ribbon pager for Lazygit / git diff (stdin)
  diffbandit ext-diff [OPTIONS] ...    GIT_EXTERNAL_DIFF renderer for Lazygit / git diff
  diffbandit completions <TARGET>      Print shell completions (fish, bash, zsh, usage)

OPTIONS:
  --renderer MODE    Connector renderer: auto (default), kitty, or cells
  --cells            Force Unicode cell connectors, rails, wedges & half-block minimaps
  --kitty            Force Kitty Graphics protocol bezier ribbons & pixel minimaps
  --cell-wedges      Use Powerline cell-fill diagonal wedges in cell mode
  --p3 | --srgb      Force Kitty image colorspace (default: auto)
  --cell-px WxH      Override measured terminal cell pixel size (e.g. 18x36)
  --theme NAME|PATH  Color theme: built-in preset, terminal, nvim, or custom theme file
  --transparent      Use terminal's native background color (toggle live with gzt)
  --no-transparent   Force opaque theme background (overrides config/env)
  --list-themes      Print available built-in and custom themes and exit
  --fold             Start in condensed view (fold unchanged lines outside hunks)
  --fold-context N   Start folded with N context lines around each hunk (default 3)
  -b, --ignore-whitespace  Ignore whitespace-only differences (toggle live with gzw)
  --review-stdout    Print exported local review comments to stdout on exit
  --review-out PATH  Default output file for local review comment export
  --review-format F  Export format for local review comments: markdown, compact, json
  -h, --help         Show this help message
  -V, --version      Show version

KEYS (matching diffbandit.nvim):
  Panel (Files / Log):
    j / k            Move through changed files (or commits) with live diff preview
    J / K            Scroll the previewed diff half a page down / up
    Enter            Focus the diff pane for the selected file
    Space            Stage / unstage selected file
    cc               Open commit message dialog (Ctrl-A toggles amend)
    1 / 2            Switch sidebar between Files and Log

  Diff & Global (also work from the panel):
    j / k            Move cursor down / up (with scroll-lock)
    Ctrl-d / Ctrl-u  Scroll half a page down / up
    ]c / [c          Next / previous hunk
    ]f / [f          Next / previous changed file
    ]d / [d          Align both panes to bottom / top of documents
    ]s               Snap opposite pane to cursor line
    >>               Apply left hunk to right working-tree file
    Space            Stage / unstage active hunk (in diff) or file (in panel)
    C / L            Focus commit panel / focus log
    gzp / gzk / gzf / gzt  Toggle panel / Kitty vs cells / fold / transparent bg
    za/zo/zc/zR/zM   Toggle / open / close folds across panes (when folded)
    s                Toggle scroll-lock ON/OFF
    gc / gs / V      Add local review comment / suggestion / visual line range
    T / ]t / [t      Open local comment inbox / jump next / previous comment
    gy / gR          Quick-copy comments to clipboard / open Export Review modal
    gf               Open file at cursor/hunk in $EDITOR
    E                Hand off live session to diffbandit.nvim (LSP editing)
    R                Refresh repository state
    g? / ?           Show keys help overlay
    q                Quit
"
}

fn parse_renderer_mode(val: &str) -> Result<RendererMode, String> {
    match val {
        "auto" => Ok(RendererMode::Auto),
        "kitty" => Ok(RendererMode::Kitty),
        "cells" => Ok(RendererMode::Cells),
        other => Err(format!(
            "invalid --renderer value {other:?} (expected auto, kitty, or cells)"
        )),
    }
}

fn parse_cell_px(val: &str) -> Result<CellSize, String> {
    let (w, h) = val
        .split_once('x')
        .ok_or_else(|| format!("invalid --cell-px value: {val}"))?;
    let cw: u32 = w.parse().map_err(|_| format!("invalid width: {w}"))?;
    let ch: u32 = h.parse().map_err(|_| format!("invalid height: {h}"))?;
    if cw == 0 || ch == 0 {
        return Err("--cell-px dimensions must be > 0".to_string());
    }
    Ok(CellSize::new(cw, ch))
}

#[allow(dead_code)]
pub fn parse_args<I: IntoIterator<Item = String>>(iter: I) -> Result<CliArgs, String> {
    parse_args_with_config(iter, &AppConfig::default())
}

pub fn parse_args_with_config<I: IntoIterator<Item = String>>(
    iter: I,
    cfg: &AppConfig,
) -> Result<CliArgs, String> {
    let mut cli = CliArgs::from_config(cfg);
    let mut positional: Vec<String> = Vec::new();
    let mut direct_flag = false;
    let mut staged_flag = false;
    let mut it = iter.into_iter().peekable();

    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                cli.show_help = true;
                return Ok(cli);
            }
            "-V" | "--version" => {
                cli.show_version = true;
                return Ok(cli);
            }
            "--staged" | "--cached" => staged_flag = true,
            "--direct" => direct_flag = true,
            "--cells" => cli.renderer = RendererMode::Cells,
            "--kitty" => cli.renderer = RendererMode::Kitty,
            "--cell-wedges" => cli.wedge_style = WedgeStyle::CellFill,
            "--renderer" => {
                let val = it
                    .next()
                    .ok_or_else(|| "--renderer requires auto, kitty, or cells".to_string())?;
                cli.renderer = parse_renderer_mode(&val)?;
            }
            other if other.starts_with("--renderer=") => {
                let val = &other["--renderer=".len()..];
                cli.renderer = parse_renderer_mode(val)?;
            }
            "--p3" => cli.colorspace = ColorspacePreference::DisplayP3,
            "--srgb" => cli.colorspace = ColorspacePreference::Srgb,
            "--transparent" => cli.transparent = Some(true),
            "--no-transparent" => cli.transparent = Some(false),
            "--list-themes" => {
                cli.list_themes = true;
                return Ok(cli);
            }
            "--theme" => {
                let val = it
                    .next()
                    .ok_or_else(|| "--theme requires a theme name or path".to_string())?;
                if val.trim().is_empty() {
                    return Err("--theme requires a theme name or path".to_string());
                }
                cli.theme = Some(val);
            }
            other if other.starts_with("--theme=") => {
                let val = &other["--theme=".len()..];
                if val.trim().is_empty() {
                    return Err("--theme requires a theme name or path".to_string());
                }
                cli.theme = Some(val.to_string());
            }
            "--fold" | "--condensed" => cli.fold_unchanged = true,
            "-b" | "--ignore-whitespace" => cli.ignore_whitespace = true,
            "--review-stdout" | "--print-review" => cli.review_stdout = true,
            "--review-out" => {
                let val = it
                    .next()
                    .ok_or_else(|| "--review-out requires a file path".to_string())?;
                cli.review_out = Some(PathBuf::from(val));
            }
            other if other.starts_with("--review-out=") => {
                let val = &other["--review-out=".len()..];
                if val.is_empty() {
                    return Err("--review-out requires a file path".to_string());
                }
                cli.review_out = Some(PathBuf::from(val));
            }
            "--review-format" => {
                let val = it.next().ok_or_else(|| {
                    "--review-format requires markdown, compact, or json".to_string()
                })?;
                cli.review_format = ReviewExportFormat::parse(&val)?;
            }
            other if other.starts_with("--review-format=") => {
                let val = &other["--review-format=".len()..];
                cli.review_format = ReviewExportFormat::parse(val)?;
            }
            "--fold-context" | "-U" => {
                let val = it
                    .next()
                    .ok_or_else(|| "--fold-context requires a non-negative integer".to_string())?;
                let ctx: usize = val
                    .parse()
                    .map_err(|_| format!("invalid --fold-context value: {val}"))?;
                cli.fold_context = ctx;
                cli.fold_unchanged = true;
            }
            other if other.starts_with("--fold-context=") => {
                let val = &other["--fold-context=".len()..];
                let ctx: usize = val
                    .parse()
                    .map_err(|_| format!("invalid --fold-context value: {val}"))?;
                cli.fold_context = ctx;
                cli.fold_unchanged = true;
            }
            "--cell-px" => {
                let val = it
                    .next()
                    .ok_or_else(|| "--cell-px requires WxH (e.g. 18x36)".to_string())?;
                cli.cell_px = Some(parse_cell_px(&val)?);
            }
            other if other.starts_with("--cell-px=") => {
                let val = &other["--cell-px=".len()..];
                cli.cell_px = Some(parse_cell_px(val)?);
            }
            "--" => {
                positional.extend(it);
                break;
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown option: {other}"));
            }
            other => positional.push(other.to_string()),
        }
    }

    if staged_flag {
        cli.scope = DiffScope::Staged;
        return Ok(cli);
    }

    match positional.first().map(String::as_str) {
        None => cli.scope = DiffScope::WorkingTree,
        Some("log") => {
            cli.open_log = true;
            cli.scope = DiffScope::WorkingTree;
        }
        Some("ops") => {
            cli.open_ops = true;
            cli.scope = DiffScope::WorkingTree;
        }
        Some("reflog") => {
            cli.open_reflog = true;
            cli.scope = DiffScope::WorkingTree;
        }
        Some("pr") => {
            if let Some(arg) = positional.get(1) {
                let cleaned = arg.trim_start_matches('#');
                let num: u64 = cleaned
                    .parse()
                    .map_err(|_| format!("pr expects a pull request number, got {arg:?}"))?;
                cli.open_pr_number = Some(num);
            } else {
                cli.open_prs = true;
            }
            cli.scope = DiffScope::WorkingTree;
        }
        Some("show") => {
            let rev = positional
                .get(1)
                .cloned()
                .unwrap_or_else(|| "HEAD".to_string());
            cli.scope = DiffScope::Commit(rev);
        }
        Some("compare") => {
            let base = positional.get(1).cloned();
            cli.scope = DiffScope::Compare {
                base,
                direct: direct_flag,
            };
        }
        Some("review") => {
            if let Some(base) = positional.get(1).cloned() {
                cli.scope = DiffScope::Compare {
                    base: Some(base),
                    direct: direct_flag,
                };
            } else {
                cli.scope = DiffScope::WorkingTree;
            }
        }
        Some("diff") => {
            let left = PathBuf::from(
                positional
                    .get(1)
                    .ok_or_else(|| "diff requires <LEFT> <RIGHT>".to_string())?,
            );
            let right = PathBuf::from(
                positional
                    .get(2)
                    .ok_or_else(|| "diff requires <LEFT> <RIGHT>".to_string())?,
            );
            if left.is_dir() && right.is_dir() {
                cli.scope = DiffScope::Folder {
                    left,
                    right,
                    editable: false,
                };
            } else {
                cli.scope = DiffScope::Files { left, right };
            }
        }
        Some("folder") => {
            let left = PathBuf::from(
                positional
                    .get(1)
                    .ok_or_else(|| "folder requires <LEFT> <RIGHT>".to_string())?,
            );
            let right = PathBuf::from(
                positional
                    .get(2)
                    .ok_or_else(|| "folder requires <LEFT> <RIGHT>".to_string())?,
            );
            cli.scope = DiffScope::Folder {
                left,
                right,
                editable: false,
            };
        }
        Some("edit") => {
            let left = PathBuf::from(
                positional
                    .get(1)
                    .ok_or_else(|| "edit requires <LEFT> <RIGHT>".to_string())?,
            );
            let right = PathBuf::from(
                positional
                    .get(2)
                    .ok_or_else(|| "edit requires <LEFT> <RIGHT>".to_string())?,
            );
            cli.editable_right = true;
            if left.is_dir() && right.is_dir() {
                cli.scope = DiffScope::Folder {
                    left,
                    right,
                    editable: true,
                };
            } else {
                cli.scope = DiffScope::Files { left, right };
            }
        }
        Some("merge") => {
            if positional.len() >= 4 {
                let base = PathBuf::from(&positional[1]);
                let local = PathBuf::from(&positional[2]);
                let remote = PathBuf::from(&positional[3]);
                let output = positional
                    .get(4)
                    .map(PathBuf::from)
                    .unwrap_or_else(|| local.clone());
                cli.merge_files = Some(MergeFilesArg {
                    base,
                    local,
                    remote,
                    output,
                });
                cli.scope = DiffScope::Files {
                    left: PathBuf::from(&positional[2]),
                    right: PathBuf::from(&positional[3]),
                };
            } else if let Some(path) = positional.get(1) {
                cli.merge_repo_path = Some(path.clone());
                cli.scope = DiffScope::WorkingTree;
            } else {
                return Err(
                    "merge requires <FILE> or <BASE> <LOCAL> <REMOTE> [OUTPUT]".to_string(),
                );
            }
        }
        Some(first) => {
            if let Some((a, b)) = first.split_once("...") {
                cli.scope = DiffScope::Range {
                    left: if a.is_empty() { "HEAD" } else { a }.to_string(),
                    right: if b.is_empty() { "HEAD" } else { b }.to_string(),
                    merge_base: true,
                };
            } else if let Some((a, b)) = first.split_once("..") {
                cli.scope = DiffScope::Range {
                    left: if a.is_empty() { "HEAD" } else { a }.to_string(),
                    right: if b.is_empty() { "HEAD" } else { b }.to_string(),
                    merge_base: false,
                };
            } else if let Some(second) = positional.get(1) {
                cli.scope = DiffScope::Range {
                    left: first.to_string(),
                    right: second.to_string(),
                    merge_base: false,
                };
            } else {
                cli.scope = DiffScope::Compare {
                    base: Some(first.to_string()),
                    direct: true,
                };
            }
        }
    }

    Ok(cli)
}
