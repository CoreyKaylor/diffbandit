//! Interactive TUI application state, layout, rendering, Kitty image cache,
//! mouse/keyboard handling (aligned with `diffbandit.nvim`), commit modal, and
//! `$EDITOR` / `diffbandit.nvim` handoff.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::process::Command;

use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use diffbandit_diff::fold::{self, FoldOptions, FoldPair, FoldRange, RowEntry, RowMap};
use diffbandit_diff::hex::{self, HexOptions};
use diffbandit_diff::staging::HunkStageState;
use diffbandit_diff::{
    changed_spans, compute_aligned_hunks, compute_hunks, detect_moved_blocks,
    detect_structured_format, project_structured, text, DiffOptions, Hunk, HunkKind, MoveOptions,
    MovedBlock,
};
use diffbandit_gfx::kitty::{self, TransmitOptions};
use diffbandit_gfx::{
    build_base_paths, detect_image_colorspace, geometry_key, kitty_core_cols, kitty_divider_px,
    line_for_pixel_y, marks_from_hunks, pressure_core_width, render_cell_connector_from_paths,
    render_minimap, render_ribbons, ribbons_from_hunks_and_moves, zlib, BasePath,
    CellConnectorSpec, CellSize, ImageColorspace, InsertionLineSpec, MinimapSide, MinimapSpec,
    RenderSpec, Rgb, Ribbon, TerminalEnv, Viewport, WedgeStyle, KITTY_DIVIDER_LINES,
    MIN_CONNECTOR_CORE_WIDTH,
};
use diffbandit_vcs::pr::{
    self, PrDiffScopeMode, PrDiffSide, PrFileViewedState, ReviewEvent,
};
use diffbandit_vcs::{
    compute_rebase_preview, format_single_comment, format_staged_pr_review, read_file_lossy,
    safe_fence_for_lines, BranchInfo, CodeContextLine, CommitInfo, ConflictBlobs, DiffScope,
    FileEntry, FileStatus, InProgressOperation, JjRebaseMode, LoadedDiff, OperationOutcome,
    RebaseAction, Repo, RepoSummary, ResetMode, ReviewExportFormat, StageState, StashInfo,
    UndoStack, VcsKind,
};

use crate::branches_view::{BranchFocus, BranchesView};
use crate::cell_render::{
    paint_cell_connector, paint_cell_minimap, paint_fold_code_row, paint_fold_num_cell, FoldAction,
};
use crate::cli::CliArgs;
use crate::clipboard;
use crate::folder_view::FolderView;
use crate::fuzzy::FilterBar;
use crate::image_view::{ImageDiffState, ID_IMAGE_DIFF};
use crate::local_review::{
    ExportFocus, LocalComposerModal, LocalComposerTarget, LocalReviewModal, LocalReviewSession,
};
use crate::log_view::{LogFocus, LogView};
use crate::merge_view::{MergePane, MergeView};
use crate::ops_view::{OpsFocus, OpsView};
use crate::panel_tree::{self, PanelRow, PanelViewMode};
use crate::pr_review::{
    pr_header_summary, ComposerModal, ComposerTarget, InboxEntry, InboxFilter, PrModal,
    PrReviewSession, SubmitFocus,
};
use crate::pr_view::{wrap_lines, PrBrowserFocus, PrView};
use crate::rebase_view::{RebaseFocus, RebaseView};
use crate::reflog_view::{ReflogFocus, ReflogView};
use crate::screen::{Rect, Screen, Style};
use crate::scroll;
use crate::search::{SearchMatch, SearchOrigin, SearchPane, SearchState};
use crate::stashes_view::{StashFocus, StashesView};
use crate::syntax::{self, Lang, TokenKind};
use crate::theme::Theme;

const ID_RIBBONS: u32 = 0x0044_4211;
const ID_MM_LEFT: u32 = 0x0044_4212;
const ID_MM_RIGHT: u32 = 0x0044_4213;
const ID_TITLE_LOGO: u32 = 0x0044_4218;

const TITLE_LOGO_RGBA: &[u8] = include_bytes!("../assets/logo_64x64.rgba");
const TITLE_LOGO_DIM: u32 = 64;

const SCROLLOFF: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Sidebar,
    Diff,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffSide {
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarTab {
    Files,
    Log,
    Branches,
    Stashes,
    Reflog,
    Prs,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptKind {
    NewBranch,
    NewStash { include_untracked: bool },
    JjDescribe { rev: String, short: String },
    JjRevset,
    JjRebaseOnto { mode: JjRebaseMode, rev: String, short: String },
    JjBookmarkAt { rev: String, short: String },
    ReflogRescueBranch { rev: String, short: String },
}

#[derive(Default)]
pub struct PromptModal {
    pub open: bool,
    pub kind: Option<PromptKind>,
    pub input: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PendingConfirm {
    DeleteBranch(String),
    DropStash(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BoundaryDir {
    Next,
    Prev,
}

/// Requested external editor handoff (handled by `main.rs` which suspends raw mode).
#[derive(Debug, Clone)]
pub enum ExternalAction {
    OpenEditor { path: PathBuf, line: usize },
    OpenNvimDiff {
        root: PathBuf,
        scope: DiffScope,
        file: Option<String>,
        line: usize,
        fold_context: Option<usize>,
    },
}

#[derive(Debug, Clone, Default)]
pub struct LayoutRects {
    pub top_bar: Rect,
    pub sidebar: Rect,
    pub sidebar_body: Rect,
    pub diff_header: Rect,
    pub left_minimap: Rect,
    pub left_code: Rect,
    pub left_nums: Rect,
    pub gutter: Rect,
    pub right_nums: Rect,
    pub right_code: Rect,
    pub right_minimap: Rect,
    pub bottom_bar: Rect,
}

#[derive(Default)]
struct GfxCache {
    ribbon_key: String,
    left_mm_key: String,
    right_mm_key: String,
    transmitted_any: bool,
    logo_transmitted: bool,
}

#[derive(Default)]
pub struct CommitModal {
    pub open: bool,
    pub message: String,
    pub draft_before_amend: Option<String>,
    pub amend: bool,
}

#[derive(Debug, Clone)]
pub enum FileActionKind {
    ToggleStage,
    Discard,
    DeleteUntracked,
    Ignore(String),
}

#[derive(Debug, Clone)]
pub struct FileActionItem {
    pub label: String,
    pub kind: FileActionKind,
}

#[derive(Default)]
pub struct FileActionsModal {
    pub open: bool,
    pub target: Option<FileEntry>,
    pub items: Vec<FileActionItem>,
    pub selected: usize,
}

#[derive(Debug, Clone)]
pub enum ChoiceAction {
    CherryPick { hash: String, no_commit: bool },
    Revert { hash: String, no_commit: bool },
    Reset { hash: String, short: String, mode: ResetMode },
    ConfirmHardReset { hash: String },
    RebaseInteractive { base_rev: String, base_label: String },
    RebaseStandard { onto: String, autostash: bool },
    ExecuteInteractiveRebase,
    ConfirmAbortOperation,
    JjNew {
        revs: Vec<String>,
        insert_before: Option<String>,
        insert_after: Option<String>,
    },
    JjSquash {
        from_rev: String,
        into_rev: Option<String>,
    },
    JjAbandon {
        rev: String,
    },
    JjDuplicate {
        rev: String,
        onto: Option<String>,
    },
    JjRevert {
        rev: String,
        onto: String,
    },
    JjRebase {
        mode: JjRebaseMode,
        rev: String,
        onto: String,
    },
    JjRebasePromptOnto {
        mode: JjRebaseMode,
        rev: String,
        short: String,
    },
    JjBookmarkSet {
        name: String,
        rev: String,
    },
    JjPushBookmark {
        name: String,
    },
    JjPushAll,
    JjOpRestore {
        op_id: String,
    },
    Cancel,
}

#[derive(Debug, Clone)]
pub struct ChoiceItem {
    pub label: String,
    pub danger: bool,
    pub positive: bool,
    pub action: ChoiceAction,
}

#[derive(Default)]
pub struct ChoiceModal {
    pub open: bool,
    pub title: String,
    pub subtitle: String,
    pub items: Vec<ChoiceItem>,
    pub selected: usize,
}

struct HexDiffData {
    left_lines: Vec<String>,
    right_lines: Vec<String>,
    left_display_nums: Vec<String>,
    right_display_nums: Vec<String>,
    display_num_width: usize,
    hunks: Vec<Hunk>,
}

#[derive(Clone)]
struct CachedFileDiff {
    loaded: LoadedDiff,
    left_lines: Vec<String>,
    right_lines: Vec<String>,
    left_display_nums: Vec<String>,
    right_display_nums: Vec<String>,
    display_num_width: usize,
    hex_active: bool,
    left_tokens: Vec<Vec<TokenKind>>,
    right_tokens: Vec<Vec<TokenKind>>,
    hunks: Vec<Hunk>,
    moves: Vec<MovedBlock>,
    staged_states: Vec<HunkStageState>,
    structured_active: bool,
    structured_summary: Option<String>,
    structured_available: bool,
}

pub struct App {
    pub repo: Option<Repo>,
    pub repo_summary: RepoSummary,
    pub in_progress_op: Option<InProgressOperation>,
    pub scope: DiffScope,
    pub base_scope: DiffScope,
    pub entries: Vec<FileEntry>,
    pub selected_file: usize,
    pub panel_view: PanelViewMode,
    pub collapsed_dirs: HashSet<String>,
    pub panel_rows: Vec<PanelRow>,
    pub selected_row: usize,
    pub sidebar_scroll: usize,

    pub commits: Vec<CommitInfo>,
    pub selected_commit: usize,
    pub log_scroll: usize,

    pub branches: Vec<BranchInfo>,
    pub selected_branch: usize,
    pub branches_scroll: usize,

    pub stashes: Vec<StashInfo>,
    pub selected_stash: usize,
    pub stashes_scroll: usize,

    pub loaded: Option<LoadedDiff>,
    pub left_lines: Vec<String>,
    pub right_lines: Vec<String>,
    pub left_display_nums: Vec<String>,
    pub right_display_nums: Vec<String>,
    pub display_num_width: usize,
    pub hex_active: bool,
    pub ignore_whitespace: bool,
    pub editable_right: bool,
    pub left_tokens: Vec<Vec<TokenKind>>,
    pub right_tokens: Vec<Vec<TokenKind>>,
    pub hunks: Vec<Hunk>,
    pub display_hunks: Vec<Hunk>,
    pub detect_moved: bool,
    pub moves: Vec<MovedBlock>,
    pub aligned_move: Option<usize>,
    pub structured_overrides: HashMap<String, bool>,
    pub structured_active: bool,
    pub structured_summary: Option<String>,
    pub structured_available: bool,
    base_paths: Vec<BasePath>,
    cell_core_width: usize,
    pub fold_unchanged: bool,
    pub fold_context: usize,
    pub fold_groups: Vec<FoldPair>,
    pub fold_states: Vec<bool>,
    pub left_row_map: RowMap,
    pub right_row_map: RowMap,
    fold_version: u64,
    pub hunk_stage_states: Vec<HunkStageState>,
    pub current_hunk: usize, // 1-based (0 = none)
    diff_cache: HashMap<String, CachedFileDiff>,
    pub undo_stack: UndoStack,

    pub left_topline: usize,  // 1-based
    pub right_topline: usize, // 1-based
    pub left_cursor: usize,   // 1-based
    pub right_cursor: usize,  // 1-based
    pub active_side: DiffSide,
    pub hscroll: usize,
    pub scroll_lock: bool,

    pub focus: Focus,
    pub sidebar_open: bool,
    pub sidebar_tab: SidebarTab,
    pub return_tab: Option<SidebarTab>,
    pub show_help: bool,
    pub commit_modal: CommitModal,
    pub file_actions_modal: FileActionsModal,
    pub choice_modal: ChoiceModal,
    pub prompt_modal: PromptModal,
    pending_confirm: Option<PendingConfirm>,
    pub merge_view: Option<MergeView>,
    pub rebase_view: Option<RebaseView>,
    pub rebase_return_tab: Option<SidebarTab>,
    pub log_view: LogView,
    pub branches_view: BranchesView,
    pub stashes_view: StashesView,
    pub ops_view: OpsView,
    pub reflog_view: ReflogView,
    pub pr_view: PrView,
    pub pr_review: Option<PrReviewSession>,
    pub local_review: LocalReviewSession,
    pub folder_view: Option<FolderView>,
    pub folder_child_active: bool,
    pub file_filter: String,
    pub filter_bar: FilterBar,
    pub search: SearchState,
    pending_kitty_deletes: String,
    pending_osc52: String,

    pub use_kitty: bool,
    pub wedge_style: WedgeStyle,
    pub in_tmux: bool,
    pub colorspace: ImageColorspace,
    pub cell: CellSize,
    pub theme: Theme,
    pub status_msg: String,
    pub pending_keys: String,
    pending_file_boundary: Option<(BoundaryDir, usize)>,
    /// Cursor position `(left_cursor, right_cursor)` recorded when DiffBandit
    /// jumped to `current_hunk`. While the cursor remains here, `]c`/`[c` step
    /// sequentially from `current_hunk` without skipping; once moved away,
    /// `]c`/`[c` jump to the next/previous hunk relative to the cursor.
    chunk_anchor: Option<(usize, usize)>,
    pub should_quit: bool,
    pub pending_external: Option<ExternalAction>,

    pub layout: LayoutRects,
    pub visible_ribbons: Vec<Ribbon>,
    gfx_cache: GfxCache,
    pub image_view: ImageDiffState,
    screen: Screen,
}

impl App {
    pub fn new(
        cli: CliArgs,
        cell: CellSize,
        use_kitty: bool,
        in_tmux: bool,
        outer_term: Option<&str>,
    ) -> Result<Self, String> {
        let env = TerminalEnv::from_process(outer_term);
        let colorspace = detect_image_colorspace(cli.colorspace, env);

        let (repo, scope, folder_view) = match &cli.scope {
            DiffScope::Files { .. } => (None, cli.scope.clone(), None),
            DiffScope::Folder {
                left,
                right,
                editable,
            } => {
                let fv = FolderView::new(left.clone(), right.clone(), *editable)?;
                (None, cli.scope.clone(), Some(fv))
            }
            _ => {
                let cwd = std::env::current_dir().map_err(|e| format!("cwd error: {e}"))?;
                let r = Repo::discover(&cwd)?;
                (Some(r), cli.scope.clone(), None)
            }
        };

        let sidebar_open = cli.merge_files.is_none()
            && !matches!(cli.scope, DiffScope::Files { .. } | DiffScope::Folder { .. });
        let initial_focus = if sidebar_open {
            Focus::Sidebar
        } else {
            Focus::Diff
        };

        let scope_label = scope.label();
        let mut app = Self {
            repo,
            repo_summary: RepoSummary::default(),
            in_progress_op: None,
            base_scope: scope.clone(),
            scope,
            entries: Vec::new(),
            selected_file: 0,
            panel_view: PanelViewMode::Tree,
            collapsed_dirs: HashSet::new(),
            panel_rows: Vec::new(),
            selected_row: 0,
            sidebar_scroll: 0,
            commits: Vec::new(),
            selected_commit: 0,
            log_scroll: 0,
            branches: Vec::new(),
            selected_branch: 0,
            branches_scroll: 0,
            stashes: Vec::new(),
            selected_stash: 0,
            stashes_scroll: 0,
            loaded: None,
            left_lines: Vec::new(),
            right_lines: Vec::new(),
            left_display_nums: Vec::new(),
            right_display_nums: Vec::new(),
            display_num_width: 0,
            hex_active: false,
            ignore_whitespace: cli.ignore_whitespace,
            editable_right: cli.editable_right
                || matches!(cli.scope, DiffScope::Folder { editable: true, .. }),
            left_tokens: Vec::new(),
            right_tokens: Vec::new(),
            hunks: Vec::new(),
            display_hunks: Vec::new(),
            detect_moved: true,
            moves: Vec::new(),
            aligned_move: None,
            structured_overrides: HashMap::new(),
            structured_active: false,
            structured_summary: None,
            structured_available: false,
            base_paths: Vec::new(),
            cell_core_width: MIN_CONNECTOR_CORE_WIDTH,
            fold_unchanged: cli.fold_unchanged,
            fold_context: cli.fold_context,
            fold_groups: Vec::new(),
            fold_states: Vec::new(),
            left_row_map: RowMap::identity(),
            right_row_map: RowMap::identity(),
            fold_version: 0,
            hunk_stage_states: Vec::new(),
            current_hunk: 0,
            diff_cache: HashMap::new(),
            undo_stack: UndoStack::new(),
            left_topline: 1,
            right_topline: 1,
            left_cursor: 1,
            right_cursor: 1,
            active_side: DiffSide::Right,
            hscroll: 0,
            scroll_lock: true,
            focus: initial_focus,
            sidebar_open,
            sidebar_tab: if cli.open_log {
                SidebarTab::Log
            } else {
                SidebarTab::Files
            },
            return_tab: None,
            show_help: false,
            commit_modal: CommitModal::default(),
            file_actions_modal: FileActionsModal::default(),
            choice_modal: ChoiceModal::default(),
            prompt_modal: PromptModal::default(),
            pending_confirm: None,
            merge_view: None,
            rebase_view: None,
            rebase_return_tab: None,
            log_view: LogView::with_page_size(
                cli.log_page_size
                    .unwrap_or(crate::log_view::DEFAULT_PAGE_SIZE),
            ),
            branches_view: BranchesView::new(),
            stashes_view: StashesView::new(),
            ops_view: OpsView::new(),
            reflog_view: ReflogView::new(),
            pr_view: PrView::new(),
            pr_review: None,
            local_review: LocalReviewSession::new(
                scope_label,
                cli.review_format,
                cli.review_out.map(|p| p.display().to_string()),
                cli.review_stdout,
            ),
            folder_view,
            folder_child_active: false,
            file_filter: String::new(),
            filter_bar: FilterBar::default(),
            search: SearchState::default(),
            pending_kitty_deletes: String::new(),
            pending_osc52: String::new(),
            use_kitty,
            wedge_style: cli.wedge_style,
            in_tmux,
            colorspace,
            cell: cli.cell_px.unwrap_or(cell),
            theme: Theme::dark(),
            status_msg: String::new(),
            pending_keys: String::new(),
            pending_file_boundary: None,
            chunk_anchor: None,
            should_quit: false,
            pending_external: None,
            layout: LayoutRects::default(),
            visible_ribbons: Vec::new(),
            gfx_cache: GfxCache::default(),
            image_view: ImageDiffState::new(),
            screen: Screen::new(80, 24),
        };

        if let Some(mf) = cli.merge_files {
            let (base, bb) = read_file_lossy(&mf.base);
            let (local, lb) = read_file_lossy(&mf.local);
            let (remote, rb) = read_file_lossy(&mf.remote);
            let (worktree, _) = read_file_lossy(&mf.output);
            let blobs = ConflictBlobs {
                path: mf.output.display().to_string(),
                base,
                local,
                remote,
                worktree,
                local_label: format!("LOCAL ({})", mf.local.display()),
                remote_label: format!("REMOTE ({})", mf.remote.display()),
                is_binary: bb || lb || rb,
            };
            let mut mv = MergeView::from_conflict_with_opts(
                blobs,
                Some(mf.output),
                DiffOptions {
                    ignore_whitespace: app.ignore_whitespace,
                },
            );
            if app.fold_unchanged {
                mv.set_fold(true, app.fold_context);
            }
            app.status_msg = format!(
                "3-way merge: {} conflicts (>> local, << remote, gb both, gm simple, w save)",
                mv.doc.unresolved_count()
            );
            app.merge_view = Some(mv);
            app.focus = Focus::Diff;
            app.sidebar_open = false;
            return Ok(app);
        }

        app.refresh_all();
        if let Some(target_path) = cli.merge_repo_path {
            if let Some(idx) = app.entries.iter().position(|e| e.path == target_path) {
                app.selected_file = idx;
                app.rebuild_panel_rows(true);
                app.load_selected_file(false);
                app.focus = Focus::Diff;
            }
        }
        if let Some(pr_num) = cli.open_pr_number {
            app.open_pr_review_by_number(pr_num);
        } else if cli.open_prs {
            app.open_prs_tab();
        } else if cli.open_log {
            app.open_log_view();
        } else if cli.open_ops && app.is_jj() {
            app.open_stashes_tab();
        } else if cli.open_reflog {
            app.open_time_machine();
        }
        Ok(app)
    }

    /// Poll background tasks (such as paginated commit log loading).
    /// Returns `true` when UI state changed and a redraw is needed.
    pub fn poll_background(&mut self) -> bool {
        self.log_view.poll_pending(self.repo.as_ref())
    }

    pub fn is_jj(&self) -> bool {
        self.repo.as_ref().is_some_and(Repo::is_jj)
    }

    pub fn is_hg(&self) -> bool {
        self.repo.as_ref().is_some_and(Repo::is_hg)
    }

    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
        self.invalidate_gfx();
    }

    pub fn toggle_transparent_bg(&mut self) {
        self.theme.transparent = !self.theme.transparent;
        self.status_msg = if self.theme.transparent {
            "Background: transparent (gzt for opaque)".to_string()
        } else {
            "Background: opaque (gzt for transparent)".to_string()
        };
        self.invalidate_gfx();
    }

    pub fn invalidate_gfx(&mut self) {
        self.gfx_cache.ribbon_key.clear();
        self.gfx_cache.left_mm_key.clear();
        self.gfx_cache.right_mm_key.clear();
        self.gfx_cache.logo_transmitted = false;
        if let Some(ref mut mv) = self.merge_view {
            mv.invalidate_gfx();
        }
        self.log_view.invalidate_gfx();
        self.branches_view.invalidate_gfx();
        self.image_view.invalidate();
    }

    /// Kitty escape sequences to delete all active virtual images cleanly.
    pub fn kitty_cleanup_seq(&mut self) -> String {
        let mut out = String::new();
        if self.gfx_cache.transmitted_any
            || self.gfx_cache.logo_transmitted
            || self.image_view.placed_grid.is_some()
        {
            self.gfx_cache.transmitted_any = false;
            self.gfx_cache.logo_transmitted = false;
            self.image_view.placed_grid = None;
            self.image_view.invalidate();
            self.gfx_cache.ribbon_key.clear();
            self.gfx_cache.left_mm_key.clear();
            self.gfx_cache.right_mm_key.clear();
            let cmds = vec![
                kitty::delete(ID_RIBBONS),
                kitty::delete(ID_MM_LEFT),
                kitty::delete(ID_MM_RIGHT),
                kitty::delete(ID_TITLE_LOGO),
                kitty::delete(ID_IMAGE_DIFF),
            ];
            if self.in_tmux {
                out.push_str(&kitty::wrap_tmux_all(&cmds));
            } else {
                out.push_str(&cmds.concat());
            }
        }
        if let Some(ref mut mv) = self.merge_view {
            out.push_str(&mv.kitty_cleanup_seq(self.in_tmux));
        }
        out.push_str(&self.log_view.kitty_cleanup_seq(self.in_tmux));
        out.push_str(&self.branches_view.kitty_cleanup_seq(self.in_tmux));
        out
    }

    pub fn refresh_all(&mut self) {
        self.diff_cache.clear();
        let prev_path = self.entries.get(self.selected_file).map(|e| e.path.clone());
        if let Some(ref mut repo) = self.repo {
            repo.refresh_branch();
            self.repo_summary = repo.summary();
            self.in_progress_op = repo.in_progress_operation();
            match repo.list_commits(200) {
                Ok(c) => self.commits = c,
                Err(_) => self.commits.clear(),
            }
            match repo.list_branches() {
                Ok(b) => self.branches = b,
                Err(_) => self.branches.clear(),
            }
            match repo.list_stashes() {
                Ok(s) => self.stashes = s,
                Err(_) => self.stashes.clear(),
            }
            if !self.branches.is_empty() {
                self.selected_branch = self.selected_branch.min(self.branches.len() - 1);
            } else {
                self.selected_branch = 0;
            }
            if !self.stashes.is_empty() {
                self.selected_stash = self.selected_stash.min(self.stashes.len() - 1);
            } else {
                self.selected_stash = 0;
            }
            match repo.list_entries(&self.scope) {
                Ok(list) => self.entries = list,
                Err(err) => {
                    self.entries.clear();
                    self.status_msg = format!("error: {err}");
                }
            }
        } else if let DiffScope::Files { right, .. } = &self.scope {
            self.repo_summary = RepoSummary {
                branch: if self.editable_right {
                    "edit".to_string()
                } else {
                    "files".to_string()
                },
                ..Default::default()
            };
            self.entries = vec![FileEntry {
                path: right.display().to_string(),
                old_path: None,
                status: diffbandit_vcs::FileStatus::Modified,
                stage: diffbandit_vcs::StageState::ReadOnly,
            }];
        } else if let DiffScope::Folder { editable, .. } = &self.scope {
            self.repo_summary = RepoSummary {
                branch: if *editable {
                    "folder edit".to_string()
                } else {
                    "folder".to_string()
                },
                ..Default::default()
            };
            if let Some(ref mut fv) = self.folder_view {
                if let Err(err) = fv.refresh() {
                    self.status_msg = format!("folder refresh error: {err}");
                }
            }
            if !self.folder_child_active {
                self.entries.clear();
            }
        }

        if let Some(prev) = prev_path {
            if let Some(idx) = self.entries.iter().position(|e| e.path == prev) {
                self.selected_file = idx;
            } else {
                self.selected_file = self.selected_file.min(self.entries.len().saturating_sub(1));
            }
        } else {
            self.selected_file = 0;
        }

        self.rebuild_panel_rows(true);
        self.load_selected_file(false);
        if self.sidebar_tab == SidebarTab::Log {
            if let Some(ref repo) = self.repo {
                self.log_view.reload(repo);
            }
        } else if self.sidebar_tab == SidebarTab::Branches {
            if let Some(ref repo) = self.repo {
                self.branches_view.reload(repo);
            }
        } else if self.sidebar_tab == SidebarTab::Stashes {
            if let Some(ref repo) = self.repo {
                if repo.is_jj() {
                    self.ops_view.reload(repo);
                } else {
                    self.stashes_view.reload(repo);
                }
            }
        } else if self.sidebar_tab == SidebarTab::Reflog {
            if let Some(ref repo) = self.repo {
                self.reflog_view.reload(repo);
            }
        } else if self.sidebar_tab == SidebarTab::Prs {
            if let Some(ref repo) = self.repo {
                self.pr_view.reload(&repo.root);
            }
        }
    }

    pub fn rebuild_panel_rows(&mut self, sync_to_selected_file: bool) {
        let mut rows = panel_tree::build_rows_filtered(
            &self.entries,
            self.panel_view,
            &self.collapsed_dirs,
            &self.file_filter,
        );
        if let Some(ref pr) = self.pr_review {
            if pr.filter_unviewed_only || pr.filter_threads_only {
                rows.retain(|row| match row {
                    PanelRow::File { entry_index, .. } => {
                        let Some(entry) = self.entries.get(*entry_index) else {
                            return false;
                        };
                        let ok_unviewed = !pr.filter_unviewed_only
                            || pr.details.file_viewed_state(&entry.path)
                                != PrFileViewedState::Viewed;
                        let ok_threads = !pr.filter_threads_only
                            || pr.details.unresolved_threads_for_file(&entry.path) > 0
                            || pr.staged.count_for_file(&entry.path) > 0;
                        ok_unviewed && ok_threads
                    }
                    _ => true,
                });
            }
        }
        self.panel_rows = rows;
        if self.panel_rows.is_empty() {
            self.selected_row = 0;
            return;
        }
        if sync_to_selected_file {
            if let Some(r) = panel_tree::find_row_for_entry(&self.panel_rows, self.selected_file) {
                self.selected_row = r;
                return;
            }
        }
        if self.selected_row >= self.panel_rows.len()
            || !self.panel_rows[self.selected_row].is_selectable()
        {
            self.selected_row = panel_tree::find_row_for_entry(&self.panel_rows, self.selected_file)
                .or_else(|| panel_tree::first_selectable_row(&self.panel_rows))
                .unwrap_or(0);
        }
    }

    fn sync_selected_row_to_file(&mut self) {
        if let Some(r) = panel_tree::find_row_for_entry(&self.panel_rows, self.selected_file) {
            self.selected_row = r;
        }
    }

    fn toggle_dir_at_row(&mut self, row_idx: usize) -> bool {
        let Some(key) = self
            .panel_rows
            .get(row_idx)
            .and_then(|r| r.dir_key().map(String::from))
        else {
            return false;
        };
        if !self.collapsed_dirs.remove(&key) {
            self.collapsed_dirs.insert(key.clone());
        }
        self.rebuild_panel_rows(false);
        if let Some(new_idx) = self
            .panel_rows
            .iter()
            .position(|r| r.dir_key() == Some(key.as_str()))
        {
            self.selected_row = new_idx;
        }
        true
    }

    fn toggle_dir_under_cursor(&mut self) {
        if self.panel_view != PanelViewMode::Tree {
            return;
        }
        if self.toggle_dir_at_row(self.selected_row) {
            return;
        }
        if let Some(parent) = panel_tree::parent_dir_row(&self.panel_rows, self.selected_row) {
            self.toggle_dir_at_row(parent);
        }
    }

    fn toggle_panel_view(&mut self) {
        self.panel_view = self.panel_view.toggle();
        self.rebuild_panel_rows(true);
        self.status_msg = format!("Files panel: {} view", self.panel_view.label());
    }

    fn clear_2way_kitty(&mut self) {
        if self.gfx_cache.transmitted_any || self.image_view.placed_grid.is_some() {
            self.gfx_cache.transmitted_any = false;
            self.gfx_cache.ribbon_key.clear();
            self.gfx_cache.left_mm_key.clear();
            self.gfx_cache.right_mm_key.clear();
            let cmds = vec![
                kitty::delete(ID_RIBBONS),
                kitty::delete(ID_MM_LEFT),
                kitty::delete(ID_MM_RIGHT),
                kitty::delete(ID_IMAGE_DIFF),
            ];
            self.image_view.invalidate();
            self.image_view.placed_grid = None;
            if self.in_tmux {
                self.pending_kitty_deletes
                    .push_str(&kitty::wrap_tmux_all(&cmds));
            } else {
                self.pending_kitty_deletes.push_str(&cmds.concat());
            }
        }
    }

    fn clear_merge_view(&mut self) {
        if let Some(mut mv) = self.merge_view.take() {
            self.pending_kitty_deletes
                .push_str(&mv.kitty_cleanup_seq(self.in_tmux));
        }
    }

    fn open_log_view(&mut self) {
        if self.repo.is_none() {
            return;
        }
        self.clear_2way_kitty();
        self.clear_merge_view();
        self.leave_branches_view();
        self.sidebar_open = true;
        self.sidebar_tab = SidebarTab::Log;
        self.focus = Focus::Sidebar;
        if let Some(ref repo) = self.repo {
            self.log_view.reload(repo);
        }
        self.invalidate_gfx();
    }

    fn leave_log_view(&mut self) {
        let seq = self.log_view.kitty_cleanup_seq(self.in_tmux);
        if !seq.is_empty() {
            self.pending_kitty_deletes.push_str(&seq);
        }
    }

    fn leave_branches_view(&mut self) {
        let seq = self.branches_view.kitty_cleanup_seq(self.in_tmux);
        if !seq.is_empty() {
            self.pending_kitty_deletes.push_str(&seq);
        }
    }

    fn compare_selected_branch_in_diff(&mut self, preferred_path: Option<String>) {
        let Some(br) = self.branches_view.selected_branch().cloned() else {
            return;
        };
        let base_ref = self
            .branches_view
            .selected_details()
            .map(|(d, _)| d.base_ref.clone())
            .unwrap_or_else(|| "HEAD".to_string());
        if br.name == base_ref {
            self.status_msg = format!(
                "{} is the base trunk branch with no upstream — press 1 to view working tree",
                br.name
            );
            return;
        }
        let scope = DiffScope::Range {
            left: base_ref.clone(),
            right: br.name.clone(),
            merge_base: true,
        };
        let entries = match self.repo.as_ref().map(|r| r.list_entries(&scope)) {
            Some(Ok(list)) => list,
            Some(Err(e)) => {
                self.status_msg = format!("branch compare error: {e}");
                return;
            }
            None => return,
        };
        if entries.is_empty() {
            self.status_msg = format!(
                "No diff between {base_ref} and {} (merged / in sync) — press Space to checkout",
                br.name
            );
            return;
        }
        self.leave_branches_view();
        self.return_tab = Some(SidebarTab::Branches);
        self.scope = scope;
        self.sidebar_tab = SidebarTab::Files;
        self.sidebar_open = true;
        self.focus = Focus::Sidebar;
        self.diff_cache.clear();
        self.entries = entries;
        self.selected_file = preferred_path
            .as_deref()
            .and_then(|p| self.entries.iter().position(|e| e.path == p))
            .unwrap_or(0);
        self.rebuild_panel_rows(true);
        self.load_selected_file(false);
        if preferred_path.is_some() {
            self.focus = Focus::Diff;
        }
        self.status_msg = format!(
            "Comparing {base_ref}...{} — Esc to return to Branches",
            br.name
        );
    }

    fn open_selected_log_commit_in_diff(&mut self) {
        let Some(commit) = self.log_view.selected_commit().cloned() else {
            return;
        };
        let preferred_path = (self.log_view.focus == LogFocus::Details)
            .then(|| self.log_view.selected_file_path())
            .flatten();
        self.leave_log_view();
        self.return_tab = Some(SidebarTab::Log);
        self.scope = DiffScope::Commit(commit.hash.clone());
        self.sidebar_tab = SidebarTab::Files;
        self.sidebar_open = true;
        self.focus = Focus::Sidebar;
        self.diff_cache.clear();
        if let Some(ref repo) = self.repo {
            match repo.list_entries(&self.scope) {
                Ok(list) => {
                    self.entries = list;
                    self.selected_file = preferred_path
                        .as_deref()
                        .and_then(|p| self.entries.iter().position(|e| e.path == p))
                        .unwrap_or(0);
                    self.rebuild_panel_rows(true);
                    self.load_selected_file(false);
                    if preferred_path.is_some() {
                        self.focus = Focus::Diff;
                    }
                    self.status_msg = format!(
                        "Inspecting commit {} ({}) — Esc to return to Commit Graph",
                        commit.short_hash, commit.subject
                    );
                }
                Err(e) => {
                    self.status_msg = format!("commit load error: {e}");
                }
            }
        }
    }

    fn return_to_previous_view(&mut self) -> bool {
        let Some(prev) = self.return_tab.take() else {
            return false;
        };
        self.search.clear();
        match prev {
            SidebarTab::Log => {
                self.clear_2way_kitty();
                self.clear_merge_view();
                self.sidebar_open = true;
                self.sidebar_tab = SidebarTab::Log;
                self.focus = Focus::Sidebar;
                self.log_view.invalidate_gfx();
                self.invalidate_gfx();
                true
            }
            SidebarTab::Branches => {
                self.clear_2way_kitty();
                self.clear_merge_view();
                self.sidebar_open = true;
                self.sidebar_tab = SidebarTab::Branches;
                self.focus = Focus::Sidebar;
                self.branches_view.invalidate_gfx();
                self.invalidate_gfx();
                true
            }
            SidebarTab::Stashes => {
                self.open_stashes_tab();
                true
            }
            SidebarTab::Reflog => {
                self.open_reflog_tab();
                true
            }
            SidebarTab::Prs => {
                self.pr_review = None;
                self.open_prs_tab();
                true
            }
            SidebarTab::Files => false,
        }
    }

    pub fn load_selected_file(&mut self, preserve_scroll: bool) {
        let Some(entry) = self.entries.get(self.selected_file).cloned() else {
            self.search.clear();
            self.clear_merge_view();
            if self.image_view.active || self.image_view.placed_grid.is_some() {
                self.clear_2way_kitty();
            }
            self.image_view.clear();
            self.loaded = None;
            self.left_lines.clear();
            self.right_lines.clear();
            self.left_display_nums.clear();
            self.right_display_nums.clear();
            self.display_num_width = 0;
            self.hex_active = false;
            self.left_tokens.clear();
            self.right_tokens.clear();
            self.hunks.clear();
            self.display_hunks.clear();
            self.moves.clear();
            self.aligned_move = None;
            self.structured_active = false;
            self.structured_summary = None;
            self.structured_available = false;
            self.fold_groups.clear();
            self.fold_states.clear();
            self.left_row_map = RowMap::identity();
            self.right_row_map = RowMap::identity();
            self.fold_version = self.fold_version.wrapping_add(1);
            self.base_paths.clear();
            self.cell_core_width = MIN_CONNECTOR_CORE_WIDTH;
            self.hunk_stage_states.clear();
            self.current_hunk = 0;
            self.invalidate_gfx();
            return;
        };

        if entry.status == FileStatus::Conflicted
            && self.scope == DiffScope::WorkingTree
            && self.repo.is_some()
        {
            if preserve_scroll
                && self
                    .merge_view
                    .as_ref()
                    .is_some_and(|mv| mv.path == entry.path)
            {
                return;
            }
            self.clear_2way_kitty();
            self.clear_merge_view();
            let loaded_conflict = self
                .repo
                .as_ref()
                .map(|r| (r.load_conflict(&entry), r.root.join(&entry.path)));
            if let Some((Ok(blobs), out_path)) = loaded_conflict {
                let mut mv = MergeView::from_conflict_with_opts(
                    blobs,
                    Some(out_path),
                    DiffOptions {
                        ignore_whitespace: self.ignore_whitespace,
                    },
                );
                if self.fold_unchanged {
                    mv.set_fold(true, self.fold_context);
                }
                self.status_msg = format!(
                    "3-way merge {}: {} unresolved (>> local, << remote, gb both, gm simple, w save)",
                    entry.path,
                    mv.doc.unresolved_count()
                );
                self.merge_view = Some(mv);
                self.loaded = None;
                self.left_lines.clear();
                self.right_lines.clear();
                self.left_tokens.clear();
                self.right_tokens.clear();
                self.hunks.clear();
                self.display_hunks.clear();
                self.fold_groups.clear();
                self.fold_states.clear();
                self.left_row_map = RowMap::identity();
                self.right_row_map = RowMap::identity();
                self.fold_version = self.fold_version.wrapping_add(1);
                self.base_paths.clear();
                self.cell_core_width = MIN_CONNECTOR_CORE_WIDTH;
                self.hunk_stage_states.clear();
                self.current_hunk = 0;
                if !self.search.query.is_empty() {
                    self.update_search_matches(false);
                }
                return;
            } else if let Some((Err(err), _)) = loaded_conflict {
                self.status_msg = format!("conflict load error: {err}");
            }
        }

        self.clear_merge_view();

        let structured_fmt = detect_structured_format(&entry.path);
        let want_smart = match self.structured_overrides.get(&entry.path).copied() {
            Some(v) => v,
            None => structured_fmt.is_some_and(|f| f.is_lockfile()),
        };
        let cache_key = format!(
            "{}::{}::{}",
            self.scope.label(),
            entry.path,
            if want_smart { "smart" } else { "raw" }
        );
        let cached = if let Some(hit) = self.diff_cache.get(&cache_key).cloned() {
            Ok(hit)
        } else {
            let res = match (&self.repo, &self.scope) {
                (Some(repo), _) => {
                    let local_try = repo.load_diff(&self.scope, &entry);
                    match local_try {
                        Ok(d) => Ok(d),
                        Err(local_err) => {
                            if let Some(ref pr) = self.pr_review {
                                let (left_ref, right_ref) = match &self.scope {
                                    DiffScope::Range { left, right, .. } => {
                                        (left.as_str(), right.as_str())
                                    }
                                    DiffScope::Commit(c) => (
                                        pr.details.summary.base_oid.as_str(),
                                        c.as_str(),
                                    ),
                                    _ => (
                                        pr.details.summary.base_oid.as_str(),
                                        pr.details.summary.head_oid.as_str(),
                                    ),
                                };
                                let owner = &pr.details.owner;
                                let rname = &pr.details.repo_name;
                                let left_text = pr::fetch_blob_via_gh(
                                    &repo.root, owner, rname, &entry.path, left_ref,
                                )
                                .ok()
                                .flatten()
                                .unwrap_or_default();
                                let right_text = pr::fetch_blob_via_gh(
                                    &repo.root, owner, rname, &entry.path, right_ref,
                                )
                                .ok()
                                .flatten()
                                .unwrap_or_default();
                                if left_text.is_empty() && right_text.is_empty() {
                                    Err(local_err)
                                } else {
                                    let short_l = &left_ref[..left_ref.len().min(7)];
                                    let short_r = &right_ref[..right_ref.len().min(7)];
                                    Ok(LoadedDiff {
                                        left_text,
                                        right_text,
                                        left_label: format!("{} ({short_l})", entry.path),
                                        right_label: format!("{} ({short_r})", entry.path),
                                        editable_path: None,
                                        is_binary: false,
                                        left_bytes: None,
                                        right_bytes: None,
                                    })
                                }
                            } else {
                                Err(local_err)
                            }
                        }
                    }
                }
                (None, DiffScope::Files { left, right }) => {
                    diffbandit_vcs::load_file_pair(left, right)
                }
                _ => Err("no repository".to_string()),
            };
            res.map(|loaded| {
                let diff_opts = DiffOptions {
                    ignore_whitespace: self.ignore_whitespace,
                };
                let structured_available = !loaded.is_binary && structured_fmt.is_some();
                let mut structured_active = false;
                let mut structured_summary = None;
                let mut hex_active = false;
                let mut left_display_nums = Vec::new();
                let mut right_display_nums = Vec::new();
                let mut display_num_width = 0usize;

                let (ll, rl, hunks, moves, left_tokens, right_tokens, staged_states) =
                    if loaded.is_binary {
                        hex_active = true;
                        // Defer the hex dump and diff when Kitty visual image
                        // diffing will display this file; it is built lazily if
                        // the user toggles to hex (`x`), disables Kitty (`gzk`),
                        // or image decoding fails.
                        if self.use_kitty && ImageDiffState::is_candidate_image(&entry.path, &loaded)
                        {
                            (
                                Vec::new(),
                                Vec::new(),
                                Vec::new(),
                                Vec::new(),
                                Vec::new(),
                                Vec::new(),
                                Vec::new(),
                            )
                        } else {
                            let hex = Self::build_hex_diff(&loaded);
                            left_display_nums = hex.left_display_nums;
                            right_display_nums = hex.right_display_nums;
                            display_num_width = hex.display_num_width;
                            let staged_states = vec![HunkStageState::Unstaged; hex.hunks.len()];
                            (
                                hex.left_lines,
                                hex.right_lines,
                                hex.hunks,
                                Vec::new(),
                                Vec::new(),
                                Vec::new(),
                                staged_states,
                            )
                        }
                    } else {
                        let (eff_left, eff_right) = if structured_available && want_smart {
                            if let Some(proj) = project_structured(
                                &entry.path,
                                &loaded.left_text,
                                &loaded.right_text,
                            ) {
                                structured_active = true;
                                structured_summary = Some(proj.summary);
                                (proj.left_text, proj.right_text)
                            } else {
                                (loaded.left_text.clone(), loaded.right_text.clone())
                            }
                        } else {
                            (loaded.left_text.clone(), loaded.right_text.clone())
                        };
                        let (ll, _) = text::decode(&eff_left);
                        let (rl, _) = text::decode(&eff_right);
                        let hunks = compute_hunks(&eff_left, &eff_right, diff_opts);
                        let moves = if structured_active {
                            Vec::new()
                        } else {
                            detect_moved_blocks(&ll, &rl, &hunks, MoveOptions::default())
                        };
                        let lang = if structured_active {
                            Lang::Plain
                        } else {
                            Lang::from_path(&entry.path)
                        };
                        let left_tokens = syntax::highlight_document(&ll, lang);
                        let right_tokens = syntax::highlight_document(&rl, lang);
                        let staged_states = if structured_active {
                            vec![HunkStageState::Unstaged; hunks.len()]
                        } else {
                            match (&self.repo, &self.scope) {
                                (Some(repo), DiffScope::WorkingTree) => {
                                    repo.staged_hunk_states(&entry, &hunks, diff_opts)
                                }
                                (Some(_), DiffScope::Staged) => {
                                    vec![HunkStageState::Staged; hunks.len()]
                                }
                                _ => vec![HunkStageState::Unstaged; hunks.len()],
                            }
                        };
                        (
                            ll,
                            rl,
                            hunks,
                            moves,
                            left_tokens,
                            right_tokens,
                            staged_states,
                        )
                    };
                let item = CachedFileDiff {
                    loaded,
                    left_lines: ll,
                    right_lines: rl,
                    left_display_nums,
                    right_display_nums,
                    display_num_width,
                    hex_active,
                    left_tokens,
                    right_tokens,
                    hunks,
                    moves,
                    staged_states,
                    structured_active,
                    structured_summary,
                    structured_available,
                };
                self.diff_cache.insert(cache_key.clone(), item.clone());
                item
            })
        };

        match cached {
            Ok(item) => {
                self.left_lines = item.left_lines;
                self.right_lines = item.right_lines;
                self.left_display_nums = item.left_display_nums;
                self.right_display_nums = item.right_display_nums;
                self.display_num_width = item.display_num_width;
                self.hex_active = item.hex_active;
                self.left_tokens = item.left_tokens;
                self.right_tokens = item.right_tokens;
                self.hunks = item.hunks;
                self.moves = item.moves;
                self.aligned_move = None;
                self.structured_active = item.structured_active;
                self.structured_summary = item.structured_summary;
                self.structured_available = item.structured_available;
                self.hunk_stage_states = item.staged_states;
                self.loaded = Some(item.loaded);
                let was_img = self.image_view.active || self.image_view.placed_grid.is_some();
                self.image_view
                    .load_from_loaded(&entry.path, self.loaded.as_ref(), self.use_kitty);
                if self.image_view.active || was_img {
                    self.clear_2way_kitty();
                }
                if self.is_hex_pending() && !(self.use_kitty && self.image_view.active) {
                    self.materialize_hex_into_state(Some(&cache_key));
                }

                // Default to right pane unless right is empty (deleted file).
                self.active_side = if self.right_lines.is_empty() && !self.left_lines.is_empty() {
                    DiffSide::Left
                } else {
                    DiffSide::Right
                };

                self.recompute_folds(preserve_scroll, preserve_scroll);

                if !preserve_scroll {
                    self.hscroll = 0;
                    if !self.hunks.is_empty() {
                        self.current_hunk = 1;
                        self.jump_to_current_hunk();
                    } else {
                        self.current_hunk = 0;
                        self.left_topline = 1;
                        self.right_topline = 1;
                        self.left_cursor = 1;
                        self.right_cursor = 1;
                    }
                } else {
                    self.clamp_cursors_and_toplines();
                    if self.hunks.is_empty() {
                        self.current_hunk = 0;
                    } else if self.current_hunk == 0 || self.current_hunk > self.hunks.len() {
                        self.current_hunk = 1;
                    }
                }
                self.invalidate_gfx();
                if !self.search.query.is_empty() {
                    self.update_search_matches(false);
                }
            }
            Err(err) => {
                self.status_msg = format!("load error: {err}");
            }
        }
    }

    fn build_hex_diff(loaded: &LoadedDiff) -> HexDiffData {
        let lb = loaded
            .left_bytes
            .as_deref()
            .unwrap_or(loaded.left_text.as_bytes());
        let rb = loaded
            .right_bytes
            .as_deref()
            .unwrap_or(loaded.right_text.as_bytes());
        let ld = hex::dump(lb, HexOptions::default());
        let rd = hex::dump(rb, HexOptions::default());
        let display_num_width = ld.display_number_width.max(rd.display_number_width);
        let hunks = compute_aligned_hunks(&ld.lines, &rd.lines);
        HexDiffData {
            left_lines: ld.lines,
            right_lines: rd.lines,
            left_display_nums: ld.display_numbers,
            right_display_nums: rd.display_numbers,
            display_num_width,
            hunks,
        }
    }

    fn is_hex_pending(&self) -> bool {
        self.hex_active && self.left_lines.is_empty() && self.right_lines.is_empty()
    }

    fn current_cache_key(&self) -> Option<String> {
        let entry = self.entries.get(self.selected_file)?;
        let structured_fmt = detect_structured_format(&entry.path);
        let want_smart = match self.structured_overrides.get(&entry.path).copied() {
            Some(v) => v,
            None => structured_fmt.is_some_and(|f| f.is_lockfile()),
        };
        Some(format!(
            "{}::{}::{}",
            self.scope.label(),
            entry.path,
            if want_smart { "smart" } else { "raw" }
        ))
    }

    fn materialize_hex_into_state(&mut self, cache_key: Option<&str>) -> bool {
        if !self.is_hex_pending() {
            return false;
        }
        let Some(ref loaded) = self.loaded else {
            return false;
        };
        let hex = Self::build_hex_diff(loaded);
        let staged_states = vec![HunkStageState::Unstaged; hex.hunks.len()];
        self.left_lines = hex.left_lines;
        self.right_lines = hex.right_lines;
        self.left_display_nums = hex.left_display_nums;
        self.right_display_nums = hex.right_display_nums;
        self.display_num_width = hex.display_num_width;
        self.left_tokens.clear();
        self.right_tokens.clear();
        self.hunks = hex.hunks;
        self.hunk_stage_states = staged_states;
        let owned_key = if cache_key.is_none() {
            self.current_cache_key()
        } else {
            None
        };
        let key = cache_key.or(owned_key.as_deref());
        if let Some(k) = key {
            if let Some(entry) = self.diff_cache.get_mut(k) {
                entry.left_lines = self.left_lines.clone();
                entry.right_lines = self.right_lines.clone();
                entry.left_display_nums = self.left_display_nums.clone();
                entry.right_display_nums = self.right_display_nums.clone();
                entry.display_num_width = self.display_num_width;
                entry.left_tokens.clear();
                entry.right_tokens.clear();
                entry.hunks = self.hunks.clone();
                entry.staged_states = self.hunk_stage_states.clone();
            }
        }
        true
    }

    fn ensure_hex_loaded(&mut self) {
        if !self.materialize_hex_into_state(None) {
            return;
        }
        self.active_side = if self.right_lines.is_empty() && !self.left_lines.is_empty() {
            DiffSide::Left
        } else {
            DiffSide::Right
        };
        self.recompute_folds(false, false);
        self.hscroll = 0;
        if !self.hunks.is_empty() {
            self.current_hunk = 1;
            self.jump_to_current_hunk();
        } else {
            self.current_hunk = 0;
            self.left_topline = 1;
            self.right_topline = 1;
            self.left_cursor = 1;
            self.right_cursor = 1;
        }
        self.invalidate_gfx();
        if !self.search.query.is_empty() {
            self.update_search_matches(false);
        }
    }

    fn fold_options(&self) -> FoldOptions {
        FoldOptions {
            context: self.fold_context,
            min_lines: 3,
        }
    }

    fn pr_keep_unfolded_lines(&self) -> (Vec<usize>, Vec<usize>) {
        let Some(path) = self.current_entry_path() else {
            return (Vec::new(), Vec::new());
        };
        if let Some(ref pr) = self.pr_review {
            (
                pr.commented_lines_for_file(path, PrDiffSide::Left),
                pr.commented_lines_for_file(path, PrDiffSide::Right),
            )
        } else {
            (
                self.local_review
                    .review
                    .commented_lines_for_file(path, PrDiffSide::Left),
                self.local_review
                    .review
                    .commented_lines_for_file(path, PrDiffSide::Right),
            )
        }
    }

    fn capture_open_fold_intervals(&self) -> (Vec<FoldRange>, Vec<FoldRange>) {
        let mut open_l = Vec::new();
        let mut open_r = Vec::new();
        for g in &self.fold_groups {
            if self.fold_states.get(g.id) == Some(&false) {
                open_l.push(g.left);
                open_r.push(g.right);
            }
        }
        (open_l, open_r)
    }

    fn rebuild_fold_projection(&mut self) {
        if self.fold_unchanged && !self.fold_groups.is_empty() {
            self.left_row_map = RowMap::from_closed(
                self.fold_groups
                    .iter()
                    .filter(|g| self.fold_states.get(g.id).copied().unwrap_or(true))
                    .map(|g| (g.id, g.left)),
            );
            self.right_row_map = RowMap::from_closed(
                self.fold_groups
                    .iter()
                    .filter(|g| self.fold_states.get(g.id).copied().unwrap_or(true))
                    .map(|g| (g.id, g.right)),
            );
        } else {
            self.left_row_map = RowMap::identity();
            self.right_row_map = RowMap::identity();
        }
        self.display_hunks =
            fold::project_hunks(&self.hunks, &self.left_row_map, &self.right_row_map);
        self.base_paths = build_base_paths(&self.display_hunks);
        self.cell_core_width =
            pressure_core_width(&self.base_paths, MIN_CONNECTOR_CORE_WIDTH, 16, Some(32));
        self.fold_version = self.fold_version.wrapping_add(1);
        self.clamp_cursors_and_toplines();
        self.invalidate_gfx();
    }

    fn recompute_folds(&mut self, preserve_open: bool, keep_cursor: bool) {
        let (open_l, open_r) = if preserve_open && self.fold_unchanged && !self.fold_groups.is_empty()
        {
            self.capture_open_fold_intervals()
        } else {
            (Vec::new(), Vec::new())
        };

        if !self.fold_unchanged {
            self.fold_groups.clear();
            self.fold_states.clear();
            self.rebuild_fold_projection();
            return;
        }

        self.fold_groups = fold::compute_fold_pairs(
            &self.hunks,
            self.left_lines.len(),
            self.right_lines.len(),
            self.fold_options(),
        );
        let (mut keep_l, mut keep_r) = self.pr_keep_unfolded_lines();
        if keep_cursor {
            if self.left_cursor >= 1 && self.left_cursor <= self.left_lines.len() {
                keep_l.push(self.left_cursor);
            }
            if self.right_cursor >= 1 && self.right_cursor <= self.right_lines.len() {
                keep_r.push(self.right_cursor);
            }
        }
        self.fold_states =
            fold::initial_pair_states(&self.fold_groups, &open_l, &open_r, &keep_l, &keep_r);
        self.rebuild_fold_projection();
    }

    fn cursor_is_on_closed_fold(&self) -> bool {
        if !self.fold_unchanged {
            return false;
        }
        match self.active_side {
            DiffSide::Left => self.left_row_map.fold_at_line(self.left_cursor).is_some(),
            DiffSide::Right => self.right_row_map.fold_at_line(self.right_cursor).is_some(),
        }
    }

    fn reanchor_after_fold_change(&mut self, is_left: bool, screen_offset: usize) {
        let rows = self.viewport_rows();
        if is_left {
            let total_rows = self.left_row_map.total_rows(self.left_lines.len()).max(1);
            let max_top_row = total_rows.saturating_sub(rows.saturating_sub(1)).max(1);
            let cur_row = self.left_row_map.line_to_row(self.left_cursor);
            let top_row = cur_row.saturating_sub(screen_offset).clamp(1, max_top_row);
            self.left_topline = self.left_row_map.row_to_first_line(top_row);
        } else {
            let total_rows = self.right_row_map.total_rows(self.right_lines.len()).max(1);
            let max_top_row = total_rows.saturating_sub(rows.saturating_sub(1)).max(1);
            let cur_row = self.right_row_map.line_to_row(self.right_cursor);
            let top_row = cur_row.saturating_sub(screen_offset).clamp(1, max_top_row);
            self.right_topline = self.right_row_map.row_to_first_line(top_row);
        }
        if self.scroll_lock {
            self.snap_other_pane();
        }
    }

    fn toggle_fold_unchanged(&mut self) {
        self.fold_unchanged = !self.fold_unchanged;
        if let Some(ref mut mv) = self.merge_view {
            self.status_msg = mv.set_fold(self.fold_unchanged, self.fold_context);
            return;
        }

        let is_left = self.active_side == DiffSide::Left;
        let screen_offset = if is_left {
            self.left_row_map
                .line_to_row(self.left_cursor)
                .saturating_sub(self.left_row_map.line_to_row(self.left_topline))
        } else {
            self.right_row_map
                .line_to_row(self.right_cursor)
                .saturating_sub(self.right_row_map.line_to_row(self.right_topline))
        };

        self.recompute_folds(false, false);
        self.reanchor_after_fold_change(is_left, screen_offset);

        if self.fold_unchanged {
            let closed = self.left_row_map.closed_count();
            if closed > 0 {
                let noun = if closed == 1 { "region" } else { "regions" };
                self.status_msg = format!(
                    "Condensed view: ON ({closed} folded {noun}, context {})",
                    self.fold_context
                );
            } else {
                self.status_msg = format!(
                    "Condensed view: ON (no foldable regions, context {})",
                    self.fold_context
                );
            }
        } else {
            self.status_msg = "Condensed view: OFF".to_string();
        }
    }

    fn apply_fold_action(&mut self, action: FoldAction) {
        if let Some(ref mut mv) = self.merge_view {
            if let Some(msg) = mv.apply_fold_action(action) {
                self.status_msg = msg;
            }
            return;
        }
        if !self.fold_unchanged || self.fold_groups.is_empty() {
            return;
        }
        let is_left = self.active_side == DiffSide::Left;
        let cur_line = if is_left {
            self.left_cursor
        } else {
            self.right_cursor
        };
        let screen_offset = if is_left {
            self.left_row_map
                .line_to_row(self.left_cursor)
                .saturating_sub(self.left_row_map.line_to_row(self.left_topline))
        } else {
            self.right_row_map
                .line_to_row(self.right_cursor)
                .saturating_sub(self.right_row_map.line_to_row(self.right_topline))
        };

        let mut changed = false;
        match action {
            FoldAction::OpenAll => {
                for st in &mut self.fold_states {
                    if *st {
                        *st = false;
                        changed = true;
                    }
                }
                if changed {
                    self.status_msg = "Opened all folds".to_string();
                }
            }
            FoldAction::CloseAll => {
                for st in &mut self.fold_states {
                    if !*st {
                        *st = true;
                        changed = true;
                    }
                }
                if changed {
                    self.status_msg = "Closed all folds".to_string();
                }
            }
            FoldAction::Toggle | FoldAction::Open | FoldAction::Close => {
                let target_id = self.fold_groups.iter().find_map(|g| {
                    let r = if is_left { g.left } else { g.right };
                    r.contains(cur_line).then_some(g.id)
                });
                if let Some(id) = target_id {
                    let cur = self.fold_states.get(id).copied().unwrap_or(true);
                    let next = match action {
                        FoldAction::Toggle => !cur,
                        FoldAction::Open => false,
                        FoldAction::Close => true,
                        _ => cur,
                    };
                    if next != cur {
                        self.fold_states[id] = next;
                        changed = true;
                    }
                }
            }
        }

        if changed {
            self.rebuild_fold_projection();
            self.reanchor_after_fold_change(is_left, screen_offset);
        }
    }

    fn ensure_line_unfolded(&mut self, is_left: bool, line: usize) -> bool {
        if !self.fold_unchanged || self.fold_groups.is_empty() {
            return false;
        }
        let target_id = self.fold_groups.iter().find_map(|g| {
            let r = if is_left { g.left } else { g.right };
            (r.contains(line) && self.fold_states.get(g.id).copied().unwrap_or(true))
                .then_some(g.id)
        });
        if let Some(id) = target_id {
            self.fold_states[id] = false;
            self.rebuild_fold_projection();
            return true;
        }
        false
    }

    fn clamp_cursors_and_toplines(&mut self) {
        let lmax = self.left_lines.len().max(1);
        let rmax = self.right_lines.len().max(1);
        self.left_topline = self
            .left_row_map
            .normalize_line(self.left_topline.clamp(1, lmax));
        self.right_topline = self
            .right_row_map
            .normalize_line(self.right_topline.clamp(1, rmax));
        self.left_cursor = self
            .left_row_map
            .normalize_line(self.left_cursor.clamp(1, lmax));
        self.right_cursor = self
            .right_row_map
            .normalize_line(self.right_cursor.clamp(1, rmax));
    }

    fn select_commit(&mut self, index: usize) {
        if index >= self.commits.len() {
            return;
        }
        self.selected_commit = index;
        let hash = self.commits[index].hash.clone();
        self.scope = DiffScope::Commit(hash);
        self.diff_cache.clear();
        if let Some(ref repo) = self.repo {
            match repo.list_entries(&self.scope) {
                Ok(list) => {
                    self.entries = list;
                    self.selected_file = 0;
                    self.rebuild_panel_rows(true);
                    self.load_selected_file(false);
                }
                Err(e) => self.status_msg = format!("commit load error: {e}"),
            }
        }
    }

    fn select_branch(&mut self, index: usize) {
        if index >= self.branches.len() {
            return;
        }
        self.selected_branch = index;
        let br = self.branches[index].clone();
        self.scope = if br.is_current {
            self.base_scope.clone()
        } else {
            DiffScope::Range {
                left: "HEAD".to_string(),
                right: br.name.clone(),
                merge_base: true,
            }
        };
        self.diff_cache.clear();
        if let Some(ref repo) = self.repo {
            match repo.list_entries(&self.scope) {
                Ok(list) => {
                    self.entries = list;
                    self.selected_file = 0;
                    self.rebuild_panel_rows(true);
                    self.load_selected_file(false);
                }
                Err(e) => self.status_msg = format!("branch preview error: {e}"),
            }
        }
    }

    fn select_stash(&mut self, index: usize) {
        if index >= self.stashes.len() {
            return;
        }
        self.selected_stash = index;
        let st = self.stashes[index].clone();
        self.scope = DiffScope::Range {
            left: format!("{}^1", st.reference),
            right: st.reference.clone(),
            merge_base: false,
        };
        self.diff_cache.clear();
        if let Some(ref repo) = self.repo {
            match repo.list_entries(&self.scope) {
                Ok(list) => {
                    self.entries = list;
                    self.selected_file = 0;
                    self.rebuild_panel_rows(true);
                    self.load_selected_file(false);
                }
                Err(e) => self.status_msg = format!("stash preview error: {e}"),
            }
        }
    }

    fn open_branches_tab(&mut self) {
        if self.repo.is_none() {
            return;
        }
        self.clear_2way_kitty();
        self.clear_merge_view();
        self.leave_log_view();
        self.sidebar_open = true;
        self.sidebar_tab = SidebarTab::Branches;
        self.focus = Focus::Sidebar;
        if let Some(ref repo) = self.repo {
            self.branches_view.reload(repo);
            self.branches = self.branches_view.branches.clone();
            if let Some(bi) = self.branches_view.selected_branch_index() {
                self.selected_branch = bi;
            }
        }
        self.invalidate_gfx();
    }

    fn open_stashes_tab(&mut self) {
        if self.repo.is_none() {
            return;
        }
        if self.is_hg() {
            self.status_msg = "Stashes are not supported in Mercurial repositories".to_string();
            return;
        }
        self.clear_2way_kitty();
        self.clear_merge_view();
        self.leave_log_view();
        self.leave_branches_view();
        self.filter_bar.active = false;
        self.sidebar_open = true;
        self.sidebar_tab = SidebarTab::Stashes;
        self.focus = Focus::Sidebar;
        if let Some(ref repo) = self.repo {
            if repo.is_jj() {
                self.ops_view.reload(repo);
            } else {
                self.stashes_view.reload(repo);
                self.stashes = self.stashes_view.stashes.clone();
            }
        }
        self.invalidate_gfx();
    }

    fn open_time_machine(&mut self) {
        if self.is_jj() {
            self.open_stashes_tab();
        } else {
            self.open_reflog_tab();
        }
    }

    fn open_reflog_tab(&mut self) {
        if self.repo.is_none() {
            return;
        }
        if self.is_hg() {
            self.status_msg = "Reflog is not supported in Mercurial repositories".to_string();
            return;
        }
        if self.is_jj() {
            self.open_stashes_tab();
            return;
        }
        self.clear_2way_kitty();
        self.clear_merge_view();
        self.leave_log_view();
        self.leave_branches_view();
        self.filter_bar.active = false;
        self.sidebar_open = true;
        self.sidebar_tab = SidebarTab::Reflog;
        self.focus = Focus::Sidebar;
        if let Some(ref repo) = self.repo {
            self.reflog_view.reload(repo);
        }
        self.invalidate_gfx();
    }

    fn current_entry_path(&self) -> Option<&str> {
        self.entries.get(self.selected_file).map(|e| e.path.as_str())
    }

    pub fn open_prs_tab(&mut self) {
        if self.repo.is_none() {
            self.status_msg = "PR review requires a Git repository".to_string();
            return;
        }
        if let Some(ref pr) = self.pr_review {
            if pr.staged.has_unsent_work() {
                if let Some(ref mut pr_mut) = self.pr_review {
                    pr_mut.modal = Some(PrModal::ConfirmExit { quit_app: false });
                }
                return;
            }
        }
        self.pr_review = None;
        self.clear_2way_kitty();
        self.clear_merge_view();
        self.leave_log_view();
        self.leave_branches_view();
        self.filter_bar.active = false;
        self.sidebar_open = true;
        self.sidebar_tab = SidebarTab::Prs;
        self.focus = Focus::Sidebar;
        if let Some(ref repo) = self.repo {
            self.pr_view.reload(&repo.root);
        }
        self.invalidate_gfx();
    }

    pub fn open_pr_review_by_number(&mut self, number: u64) {
        let Some(root) = self.repo.as_ref().map(|r| r.root.clone()) else {
            self.status_msg = "PR review requires a Git repository".to_string();
            return;
        };
        match pr::fetch_pr_details(&root, number) {
            Ok(details) => {
                self.enter_pr_review(details, None);
            }
            Err(err) => {
                self.status_msg = format!("error loading PR #{number}: {err}");
            }
        }
    }

    fn open_selected_pr_in_review(&mut self, preferred_path: Option<String>) {
        let Some(pr_summary) = self.pr_view.selected_pr().cloned() else {
            return;
        };
        let Some(root) = self.repo.as_ref().map(|r| r.root.clone()) else {
            return;
        };
        let details = if let Some(cached) = self.pr_view.details_cache.get(&pr_summary.number).cloned() {
            cached
        } else {
            match pr::fetch_pr_details(&root, pr_summary.number) {
                Ok(d) => {
                    self.pr_view.details_cache.insert(pr_summary.number, d.clone());
                    d
                }
                Err(err) => {
                    self.status_msg = format!("error loading PR #{}: {err}", pr_summary.number);
                    return;
                }
            }
        };
        self.enter_pr_review(details, preferred_path);
    }

    fn enter_pr_review(&mut self, details: diffbandit_vcs::PrDetails, preferred_path: Option<String>) {
        let Some(root) = self.repo.as_ref().map(|r| r.root.clone()) else {
            return;
        };
        let objects_local = pr::ensure_pr_objects_local(&root, &details).unwrap_or(false);
        let num = details.summary.number;
        let title = details.summary.title.clone();
        self.pr_review = Some(PrReviewSession::new(details, objects_local));
        self.filter_bar.active = false;
        self.return_tab = Some(SidebarTab::Prs);
        self.sidebar_tab = SidebarTab::Files;
        self.sidebar_open = true;
        self.focus = if preferred_path.is_some() {
            Focus::Diff
        } else {
            Focus::Sidebar
        };
        self.load_pr_diff_for_current_scope(preferred_path);
        self.status_msg = format!(
            "Reviewing PR #{num}: {title} — v:viewed  c:comment  s:suggest  T:inbox  X:checks  S:submit"
        );
    }

    fn load_pr_diff_for_current_scope(&mut self, preferred_path: Option<String>) {
        let Some((scope, fallback_entries, objects_local)) = self.pr_review.as_ref().map(|pr| {
            let d = &pr.details;
            let scope = match &pr.scope_mode {
                PrDiffScopeMode::FullPr => DiffScope::Range {
                    left: d.summary.base_oid.clone(),
                    right: d.summary.head_oid.clone(),
                    merge_base: true,
                },
                PrDiffScopeMode::SingleCommit(idx) => {
                    let oid = d
                        .commits
                        .get(*idx)
                        .map(|c| c.oid.clone())
                        .unwrap_or_else(|| d.summary.head_oid.clone());
                    DiffScope::Commit(oid)
                }
                PrDiffScopeMode::SinceLastReview(oid) => DiffScope::Range {
                    left: oid.clone(),
                    right: d.summary.head_oid.clone(),
                    merge_base: false,
                },
            };
            let fallback: Vec<FileEntry> = d.files.iter().map(|f| f.to_file_entry()).collect();
            (scope, fallback, pr.objects_local)
        }) else {
            return;
        };

        self.scope = scope;
        self.diff_cache.clear();
        let prev = preferred_path.or_else(|| self.current_entry_path().map(String::from));

        let entries = if objects_local {
            match self.repo.as_ref().map(|r| r.list_entries(&self.scope)) {
                Some(Ok(list)) if !list.is_empty() => list,
                _ => fallback_entries,
            }
        } else {
            fallback_entries
        };
        self.entries = entries;
        self.selected_file = prev
            .as_deref()
            .and_then(|p| self.entries.iter().position(|e| e.path == p))
            .unwrap_or(0);
        self.rebuild_panel_rows(true);
        self.load_selected_file(false);
        self.invalidate_gfx();
    }

    fn refresh_active_pr_review(&mut self) {
        let Some((num, root)) = self
            .pr_review
            .as_ref()
            .map(|p| p.number())
            .zip(self.repo.as_ref().map(|r| r.root.clone()))
        else {
            return;
        };
        match pr::fetch_pr_details(&root, num) {
            Ok(details) => {
                let objects_local = pr::ensure_pr_objects_local(&root, &details).unwrap_or(false);
                if let Some(ref mut pr) = self.pr_review {
                    pr.staged.head_oid = details.summary.head_oid.clone();
                    pr.details = details;
                    pr.objects_local = objects_local;
                }
                self.load_pr_diff_for_current_scope(None);
                self.status_msg = format!("Refreshed PR #{num} (staged drafts preserved)");
            }
            Err(err) => {
                self.status_msg = format!("error refreshing PR #{num}: {err}");
            }
        }
    }

    fn toggle_pr_file_viewed(&mut self, jump_next_unviewed: bool) {
        let Some(path) = self.current_entry_path().map(String::from) else {
            return;
        };
        let Some(root) = self.repo.as_ref().map(|r| r.root.clone()) else {
            return;
        };
        let Some((node_id, currently_viewed)) = self.pr_review.as_ref().map(|pr| {
            (
                pr.details.node_id.clone(),
                pr.details.file_viewed_state(&path) == PrFileViewedState::Viewed,
            )
        }) else {
            return;
        };
        let target_viewed = if jump_next_unviewed {
            true
        } else {
            !currently_viewed
        };
        let sync_res = if !node_id.is_empty() {
            pr::set_file_viewed(&root, &node_id, &path, target_viewed)
        } else {
            Ok(())
        };
        if let Some(ref mut pr) = self.pr_review {
            pr.details.set_file_viewed_state(
                &path,
                if target_viewed {
                    PrFileViewedState::Viewed
                } else {
                    PrFileViewedState::Unviewed
                },
            );
        }
        self.rebuild_panel_rows(true);
        let sync_note = match sync_res {
            Ok(()) => " (synced to GitHub)",
            Err(_) => " (local only — GitHub sync failed)",
        };
        self.status_msg = format!(
            "{} {path}{sync_note}",
            if target_viewed { "Marked viewed:" } else { "Unmarked viewed:" }
        );
        if jump_next_unviewed {
            self.jump_to_next_unviewed_pr_file();
        }
    }

    fn jump_to_next_unviewed_pr_file(&mut self) {
        let Some(ref pr) = self.pr_review else {
            return;
        };
        if self.entries.is_empty() {
            return;
        }
        let n = self.entries.len();
        for offset in 1..=n {
            let idx = (self.selected_file + offset) % n;
            let path = self.entries[idx].path.clone();
            if pr.details.file_viewed_state(&path) != PrFileViewedState::Viewed {
                self.selected_file = idx;
                self.rebuild_panel_rows(true);
                self.load_selected_file(false);
                self.status_msg = format!("Next unviewed: {path}");
                return;
            }
        }
        self.status_msg = "All files in this PR are marked viewed! Press S to submit review.".to_string();
    }

    fn cycle_pr_diff_scope(&mut self) {
        let Some(ref mut pr) = self.pr_review else {
            return;
        };
        let next = match &pr.scope_mode {
            PrDiffScopeMode::FullPr => {
                if !pr.details.commits.is_empty() {
                    PrDiffScopeMode::SingleCommit(0)
                } else if let Some(ref oid) = pr.details.last_viewer_review_oid {
                    PrDiffScopeMode::SinceLastReview(oid.clone())
                } else {
                    PrDiffScopeMode::FullPr
                }
            }
            PrDiffScopeMode::SingleCommit(_) => {
                if let Some(ref oid) = pr.details.last_viewer_review_oid {
                    if oid != &pr.details.summary.head_oid {
                        PrDiffScopeMode::SinceLastReview(oid.clone())
                    } else {
                        PrDiffScopeMode::FullPr
                    }
                } else {
                    PrDiffScopeMode::FullPr
                }
            }
            PrDiffScopeMode::SinceLastReview(_) => PrDiffScopeMode::FullPr,
        };
        let label = next.label(&pr.details.commits);
        pr.scope_mode = next;
        self.load_pr_diff_for_current_scope(None);
        self.status_msg = format!("PR diff scope: {label}");
    }

    fn step_pr_commit_scope(&mut self, delta: isize) {
        let Some(ref mut pr) = self.pr_review else {
            return;
        };
        let total = pr.details.commits.len();
        if total == 0 {
            self.status_msg = "PR has no commits to step through".to_string();
            return;
        }
        let next_idx = match pr.scope_mode {
            PrDiffScopeMode::SingleCommit(cur) => {
                (cur as isize + delta).clamp(0, total as isize - 1) as usize
            }
            _ => {
                if delta >= 0 {
                    0
                } else {
                    total - 1
                }
            }
        };
        pr.scope_mode = PrDiffScopeMode::SingleCommit(next_idx);
        let headline = pr.details.commits[next_idx].headline.clone();
        let label = pr.scope_mode.label(&pr.details.commits);
        self.load_pr_diff_for_current_scope(None);
        self.status_msg = format!("{label}: {headline}");
    }

    fn active_pr_side(&self) -> PrDiffSide {
        match self.active_side {
            DiffSide::Left => PrDiffSide::Left,
            DiffSide::Right => PrDiffSide::Right,
        }
    }

    fn active_pr_cursor_line(&self) -> usize {
        match self.active_side {
            DiffSide::Left => self.left_cursor.max(1),
            DiffSide::Right => self.right_cursor.max(1),
        }
    }

    fn open_pr_comment_composer(&mut self, is_suggestion: bool) {
        if self.cursor_is_on_closed_fold() {
            self.status_msg =
                "Expand folded lines (Enter / za) before commenting on a line".to_string();
            return;
        }
        let Some(path) = self.current_entry_path().map(String::from) else {
            return;
        };
        let side = self.active_pr_side();
        let cur_line = self.active_pr_cursor_line();
        let (start_line, end_line) = self
            .pr_review
            .as_ref()
            .and_then(|pr| pr.visual_range(side, cur_line))
            .map(|(s, e)| (if s < e { Some(s) } else { None }, e))
            .unwrap_or((None, cur_line));

        let src_lines = match side {
            PrDiffSide::Left => &self.left_lines,
            PrDiffSide::Right => &self.right_lines,
        };
        let lo = start_line.unwrap_or(end_line).max(1);
        let hi = end_line.max(lo).min(src_lines.len().max(1));
        let mut context_lines = Vec::new();
        let mut raw_snippet = Vec::new();
        for ln in lo..=hi {
            if let Some(txt) = src_lines.get(ln.saturating_sub(1)) {
                context_lines.push(format!("{ln:>4} │ {txt}"));
                raw_snippet.push(txt.as_str());
            }
        }

        let range_lbl = match start_line {
            Some(s) => format!("L{s}-L{end_line}"),
            None => format!("L{end_line}"),
        };
        let (initial_text, initial_cursor) = if is_suggestion {
            let prefix = format!("```suggestion\n{}", raw_snippet.join("\n"));
            let cursor = prefix.chars().count();
            (format!("{prefix}\n```"), cursor)
        } else {
            (String::new(), 0)
        };
        let title = if is_suggestion {
            "Stage Code Suggestion".to_string()
        } else {
            "Stage Inline Review Comment".to_string()
        };
        let subtitle = format!(
            "{path}:{range_lbl} ({}) — staged locally until you press S to Submit",
            side.short_label()
        );
        if let Some(ref mut pr) = self.pr_review {
            pr.visual_anchor = None;
            pr.modal = Some(PrModal::Composer(ComposerModal::new(
                title,
                subtitle,
                ComposerTarget::NewInline {
                    path,
                    side,
                    start_line,
                    line: end_line,
                    is_suggestion,
                },
                context_lines,
                initial_text,
                Some(initial_cursor),
            )));
        }
        self.invalidate_gfx();
    }

    fn open_pr_thread_drawer_at_cursor(&mut self) -> bool {
        let Some(path) = self.current_entry_path().map(String::from) else {
            return false;
        };
        let side = self.active_pr_side();
        let line = self.active_pr_cursor_line();
        let has_items = self.pr_review.as_ref().is_some_and(|pr| {
            let (t, s) = pr.items_at_line(&path, side, line);
            !t.is_empty() || !s.is_empty()
        });
        if !has_items {
            return false;
        }
        if let Some(ref mut pr) = self.pr_review {
            pr.modal = Some(PrModal::ThreadDrawer {
                path,
                side,
                line,
                selected_item: 0,
                scroll: 0,
            });
        }
        self.invalidate_gfx();
        true
    }

    fn jump_to_pr_location(&mut self, path: &str, side: PrDiffSide, line: usize) {
        if let Some(idx) = self.entries.iter().position(|e| e.path == path) {
            if idx != self.selected_file {
                self.selected_file = idx;
                self.rebuild_panel_rows(true);
                self.load_selected_file(false);
            }
        }
        self.focus = Focus::Diff;
        self.active_side = match side {
            PrDiffSide::Left => DiffSide::Left,
            PrDiffSide::Right => DiffSide::Right,
        };
        let target = line.max(1);
        let is_left = side == PrDiffSide::Left;
        self.ensure_line_unfolded(is_left, target);
        let rows = self.viewport_rows();
        let half = (rows / 2).max(1);
        match side {
            PrDiffSide::Left => {
                let max_l = self.left_lines.len().max(1);
                let l_total = self.left_row_map.total_rows(max_l).max(1);
                let r_total = self.right_row_map.total_rows(self.right_lines.len().max(1)).max(1);
                self.left_cursor = self.left_row_map.normalize_line(target.min(max_l));
                let cur_row = self.left_row_map.line_to_row(self.left_cursor);
                let max_top_row = l_total.saturating_sub(rows.saturating_sub(1)).max(1);
                let top_row = cur_row.saturating_sub(half).clamp(1, max_top_row);
                self.left_topline = self.left_row_map.row_to_first_line(top_row);
                if self.scroll_lock {
                    let mapped_row = scroll::map_line(
                        &self.display_hunks,
                        top_row as f64,
                        true,
                        r_total,
                    ) as usize;
                    let mapped_cur_row = scroll::map_line(
                        &self.display_hunks,
                        cur_row as f64,
                        true,
                        r_total,
                    ) as usize;
                    self.right_topline = self
                        .right_row_map
                        .row_to_first_line(mapped_row.clamp(1, r_total));
                    self.right_cursor = self
                        .right_row_map
                        .row_to_first_line(mapped_cur_row.clamp(1, r_total));
                }
            }
            PrDiffSide::Right => {
                let max_r = self.right_lines.len().max(1);
                let r_total = self.right_row_map.total_rows(max_r).max(1);
                let l_total = self.left_row_map.total_rows(self.left_lines.len().max(1)).max(1);
                self.right_cursor = self.right_row_map.normalize_line(target.min(max_r));
                let cur_row = self.right_row_map.line_to_row(self.right_cursor);
                let max_top_row = r_total.saturating_sub(rows.saturating_sub(1)).max(1);
                let top_row = cur_row.saturating_sub(half).clamp(1, max_top_row);
                self.right_topline = self.right_row_map.row_to_first_line(top_row);
                if self.scroll_lock {
                    let mapped_row = scroll::map_line(
                        &self.display_hunks,
                        top_row as f64,
                        false,
                        l_total,
                    ) as usize;
                    let mapped_cur_row = scroll::map_line(
                        &self.display_hunks,
                        cur_row as f64,
                        false,
                        l_total,
                    ) as usize;
                    self.left_topline = self
                        .left_row_map
                        .row_to_first_line(mapped_row.clamp(1, l_total));
                    self.left_cursor = self
                        .left_row_map
                        .row_to_first_line(mapped_cur_row.clamp(1, l_total));
                }
            }
        }
        self.invalidate_gfx();
    }

    fn jump_pr_thread(&mut self, forward: bool) {
        let Some(targets) = self
            .pr_review
            .as_ref()
            .map(|pr| pr.thread_jump_targets(!pr.hide_resolved_threads))
        else {
            return;
        };
        if targets.is_empty() {
            self.status_msg = "No review threads or staged comments in this PR".to_string();
            return;
        }
        let cur_path = self.current_entry_path().unwrap_or("").to_string();
        let cur_line = self.active_pr_cursor_line();

        let chosen = if forward {
            targets
                .iter()
                .find(|(p, _, l)| (*p > cur_path) || (*p == cur_path && *l > cur_line))
                .or_else(|| targets.first())
        } else {
            targets
                .iter()
                .rev()
                .find(|(p, _, l)| (*p < cur_path) || (*p == cur_path && *l < cur_line))
                .or_else(|| targets.last())
        };
        if let Some((path, side, line)) = chosen.cloned() {
            self.jump_to_pr_location(&path, side, line);
            self.status_msg = format!("Thread at {path}:L{line} ({}) — Enter/K to inspect", side.short_label());
        }
    }

    fn open_current_pr_in_browser(&mut self) {
        let Some(root) = self.repo.as_ref().map(|r| r.root.clone()) else {
            return;
        };
        let num = self
            .pr_review
            .as_ref()
            .map(PrReviewSession::number)
            .or_else(|| self.pr_view.selected_pr().map(|p| p.number));
        let Some(number) = num else {
            return;
        };
        match pr::open_pr_in_browser(&root, number) {
            Ok(()) => self.status_msg = format!("Opened PR #{number} in browser"),
            Err(err) => self.status_msg = format!("error opening browser: {err}"),
        }
    }

    fn checkout_selected_pr(&mut self) {
        let Some(root) = self.repo.as_ref().map(|r| r.root.clone()) else {
            return;
        };
        let Some(number) = self.pr_view.selected_pr().map(|p| p.number) else {
            return;
        };
        match pr::checkout_pr(&root, number) {
            Ok(msg) => {
                self.refresh_all();
                self.status_msg = msg;
            }
            Err(err) => self.status_msg = format!("error checking out PR #{number}: {err}"),
        }
    }

    fn handle_pr_view_key(&mut self, key: KeyEvent) {
        if !self.pending_keys.is_empty() {
            if key.code == KeyCode::Esc {
                self.pending_keys.clear();
                return;
            }
            if let KeyCode::Char(ch) = key.code {
                let mut seq = std::mem::take(&mut self.pending_keys);
                seq.push(ch);
                match seq.as_str() {
                    "gx" => {
                        self.open_current_pr_in_browser();
                        return;
                    }
                    "g?" => {
                        self.show_help = true;
                        return;
                    }
                    "gg" => {
                        self.pr_view.selected = 0;
                        self.pr_view.scroll = 0;
                        if let Some(ref repo) = self.repo {
                            self.pr_view.ensure_details(&repo.root);
                        }
                        return;
                    }
                    _ => return,
                }
            }
            self.pending_keys.clear();
        }

        let root_opt = self.repo.as_ref().map(|r| r.root.clone());
        match key.code {
            KeyCode::Char('q') => {
                if self.folder_child_active {
                    self.close_folder_child();
                } else {
                    self.should_quit = true;
                }
            }
            KeyCode::Char('?') => self.show_help = true,
            KeyCode::Char('x')
                if self.merge_view.is_none()
                    && self.sidebar_tab == SidebarTab::Files
                    && !self.image_view.has_images()
                    && self.structured_available =>
            {
                self.toggle_structured_view();
            }
            KeyCode::Char('g') => self.pending_keys.push('g'),
            KeyCode::Char('/') => self.open_filter_bar(),
            KeyCode::Esc if !self.pr_view.search_filter.trim().is_empty() => {
                self.clear_active_filter();
            }
            KeyCode::Char('j') | KeyCode::Down => {
                self.pr_view.move_selection(1, root_opt.as_deref());
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.pr_view.move_selection(-1, root_opt.as_deref());
            }
            KeyCode::Char('J') => {
                self.pr_view.move_selection(8, root_opt.as_deref());
            }
            KeyCode::Char('K') => {
                self.pr_view.move_selection(-8, root_opt.as_deref());
            }
            KeyCode::Char('G') => {
                let last = self.pr_view.visible_indices.len().saturating_sub(1);
                self.pr_view.selected = last;
                if let Some(r) = root_opt.as_deref() {
                    self.pr_view.ensure_details(r);
                }
            }
            KeyCode::Char('f') | KeyCode::Char(']') => {
                let next = self.pr_view.filter_tab.next();
                self.pr_view.switch_filter_tab(next, root_opt.as_deref());
            }
            KeyCode::Char('[') => {
                let prev = self.pr_view.filter_tab.prev();
                self.pr_view.switch_filter_tab(prev, root_opt.as_deref());
            }
            KeyCode::Tab | KeyCode::Char('l') | KeyCode::Right => {
                self.pr_view.toggle_focus();
            }
            KeyCode::Char('h') | KeyCode::Left => {
                self.pr_view.focus = PrBrowserFocus::List;
            }
            KeyCode::Enter => {
                let pref = (self.pr_view.focus == PrBrowserFocus::Files)
                    .then(|| self.pr_view.selected_file_path())
                    .flatten();
                self.open_selected_pr_in_review(pref);
            }
            KeyCode::Char('C') => {
                self.checkout_selected_pr();
            }
            KeyCode::Char('R') => {
                if let Some(r) = root_opt.as_deref() {
                    self.pr_view.reload(r);
                    self.status_msg = "Reloaded pull requests from GitHub".to_string();
                }
            }
            KeyCode::Char('1') => {
                self.return_tab = None;
                self.sidebar_tab = SidebarTab::Files;
                self.scope = self.base_scope.clone();
                self.refresh_all();
            }
            KeyCode::Char('2') | KeyCode::Char('L') => self.open_log_view(),
            KeyCode::Char('3') | KeyCode::Char('B') => self.open_branches_tab(),
            KeyCode::Char('4') | KeyCode::Char('S') => self.open_stashes_tab(),
            KeyCode::Char('O') => self.open_time_machine(),
            _ => {}
        }
    }

    fn handle_pr_modal_key(&mut self, key: KeyEvent) {
        let modal_snapshot = match self.pr_review.as_ref().and_then(|p| p.modal.clone()) {
            Some(m) => m,
            None => return,
        };
        let root = match self.repo.as_ref() {
            Some(r) => r.root.clone(),
            None => return,
        };

        match modal_snapshot {
            PrModal::Composer(mut comp) => {
                if key.modifiers.contains(KeyModifiers::CONTROL)
                    && matches!(key.code, KeyCode::Char('s' | 'S'))
                {
                    let trimmed = comp.text.trim().to_string();
                    if trimmed.is_empty() {
                        self.status_msg = "Comment body cannot be empty".to_string();
                        return;
                    }
                    match comp.target {
                        ComposerTarget::NewInline {
                            path,
                            side,
                            start_line,
                            line,
                            is_suggestion,
                        } => {
                            if let Some(ref mut pr) = self.pr_review {
                                pr.staged.stage_comment(
                                    path.clone(),
                                    side,
                                    start_line,
                                    line,
                                    trimmed,
                                    is_suggestion,
                                    None,
                                );
                                pr.modal = None;
                            }
                            self.rebuild_panel_rows(true);
                            self.status_msg = format!(
                                "Staged {} on {path}:L{line} — press S when ready to submit review",
                                if is_suggestion { "suggestion" } else { "comment" }
                            );
                        }
                        ComposerTarget::StageReply {
                            thread_id,
                            path,
                            side,
                            line,
                        } => {
                            if let Some(ref mut pr) = self.pr_review {
                                pr.staged.stage_comment(
                                    path.clone(),
                                    side,
                                    None,
                                    line,
                                    trimmed,
                                    false,
                                    Some(thread_id),
                                );
                                pr.modal = Some(PrModal::ThreadDrawer {
                                    path,
                                    side,
                                    line,
                                    selected_item: 0,
                                    scroll: 0,
                                });
                            }
                            self.rebuild_panel_rows(true);
                            self.status_msg =
                                "Staged thread reply — press S when ready to submit review"
                                    .to_string();
                        }
                        ComposerTarget::EditStaged { staged_id } => {
                            if let Some(ref mut pr) = self.pr_review {
                                pr.staged.update_comment(staged_id, trimmed);
                                pr.modal = None;
                            }
                            self.status_msg = "Updated staged comment".to_string();
                        }
                        ComposerTarget::PrTimelineComment => {
                            let num = self.pr_review.as_ref().map(PrReviewSession::number).unwrap_or(0);
                            match pr::add_pr_comment(&root, num, &trimmed) {
                                Ok(()) => {
                                    if let Some(ref mut pr) = self.pr_review {
                                        pr.modal = Some(PrModal::Overview { scroll: 0 });
                                    }
                                    self.refresh_active_pr_review();
                                    self.status_msg = format!("Posted comment on PR #{num}");
                                }
                                Err(err) => {
                                    self.status_msg = format!("error posting PR comment: {err}");
                                }
                            }
                        }
                    }
                    self.invalidate_gfx();
                    return;
                }
                match key.code {
                    KeyCode::Esc => {
                        if let Some(ref mut pr) = self.pr_review {
                            pr.modal = None;
                        }
                        self.invalidate_gfx();
                    }
                    _ => {
                        comp.handle_key(key);
                        if let Some(ref mut pr) = self.pr_review {
                            pr.modal = Some(PrModal::Composer(comp));
                        }
                    }
                }
            }

            PrModal::ThreadDrawer {
                path,
                side,
                line,
                mut selected_item,
                mut scroll,
            } => {
                let (thread_ids, staged_ids) = self
                    .pr_review
                    .as_ref()
                    .map(|pr| {
                        let (ts, ss) = pr.items_at_line(&path, side, line);
                        (
                            ts.into_iter().map(|t| (t.id.clone(), t.is_resolved)).collect::<Vec<_>>(),
                            ss.into_iter().map(|c| (c.id, c.body.clone())).collect::<Vec<_>>(),
                        )
                    })
                    .unwrap_or_default();
                let total = thread_ids.len() + staged_ids.len();

                match key.code {
                    KeyCode::Esc | KeyCode::Char('q') => {
                        if let Some(ref mut pr) = self.pr_review {
                            pr.modal = None;
                        }
                        self.invalidate_gfx();
                    }
                    KeyCode::Char('j') | KeyCode::Down => {
                        scroll = scroll.saturating_add(1);
                        if let Some(ref mut pr) = self.pr_review {
                            pr.modal = Some(PrModal::ThreadDrawer {
                                path,
                                side,
                                line,
                                selected_item,
                                scroll,
                            });
                        }
                    }
                    KeyCode::Char('k') | KeyCode::Up => {
                        scroll = scroll.saturating_sub(1);
                        if let Some(ref mut pr) = self.pr_review {
                            pr.modal = Some(PrModal::ThreadDrawer {
                                path,
                                side,
                                line,
                                selected_item,
                                scroll,
                            });
                        }
                    }
                    KeyCode::Tab if total > 0 => {
                        selected_item = (selected_item + 1) % total;
                        if let Some(ref mut pr) = self.pr_review {
                            pr.modal = Some(PrModal::ThreadDrawer {
                                path,
                                side,
                                line,
                                selected_item,
                                scroll,
                            });
                        }
                    }
                    KeyCode::Char('r') => {
                        if let Some((tid, _)) = thread_ids.get(selected_item).or_else(|| thread_ids.first()) {
                            let tid = tid.clone();
                            if let Some(ref mut pr) = self.pr_review {
                                pr.modal = Some(PrModal::Composer(ComposerModal::new(
                                    "Stage Reply to Review Thread".to_string(),
                                    format!("{path}:L{line} ({}) — staged until Submit", side.short_label()),
                                    ComposerTarget::StageReply {
                                        thread_id: tid,
                                        path,
                                        side,
                                        line,
                                    },
                                    Vec::new(),
                                    String::new(),
                                    None,
                                )));
                            }
                        } else {
                            self.status_msg = "No GitHub thread selected to reply to".to_string();
                        }
                    }
                    KeyCode::Char('x') => {
                        if let Some((tid, is_res)) =
                            thread_ids.get(selected_item).or_else(|| thread_ids.first())
                        {
                            let next = !*is_res;
                            match pr::set_thread_resolved(&root, tid, next) {
                                Ok(()) => {
                                    if let Some(ref mut pr) = self.pr_review {
                                        pr.details.set_thread_resolved(tid, next);
                                    }
                                    self.rebuild_panel_rows(true);
                                    self.status_msg = if next {
                                        "Resolved review thread on GitHub".to_string()
                                    } else {
                                        "Unresolved review thread on GitHub".to_string()
                                    };
                                }
                                Err(err) => {
                                    self.status_msg = format!("error toggling resolve: {err}");
                                }
                            }
                        }
                    }
                    KeyCode::Char('e') => {
                        let staged_pick = selected_item
                            .checked_sub(thread_ids.len())
                            .and_then(|i| staged_ids.get(i))
                            .or_else(|| staged_ids.first());
                        if let Some((sid, body)) = staged_pick {
                            if let Some(ref mut pr) = self.pr_review {
                                pr.modal = Some(PrModal::Composer(ComposerModal::new(
                                    "Edit Staged Comment".to_string(),
                                    format!("{path}:L{line} ({})", side.short_label()),
                                    ComposerTarget::EditStaged { staged_id: *sid },
                                    Vec::new(),
                                    body.clone(),
                                    None,
                                )));
                            }
                        } else {
                            self.status_msg = "No staged comment on this line to edit".to_string();
                        }
                    }
                    KeyCode::Char('d') => {
                        let staged_pick = selected_item
                            .checked_sub(thread_ids.len())
                            .and_then(|i| staged_ids.get(i))
                            .or_else(|| staged_ids.first());
                        if let Some((sid, _)) = staged_pick {
                            let sid = *sid;
                            if let Some(ref mut pr) = self.pr_review {
                                pr.staged.remove_comment(sid);
                                let (t, s) = pr.items_at_line(&path, side, line);
                                if t.is_empty() && s.is_empty() {
                                    pr.modal = None;
                                }
                            }
                            self.rebuild_panel_rows(true);
                            self.status_msg = "Dropped staged comment".to_string();
                        }
                    }
                    _ => {}
                }
            }

            PrModal::ThreadInbox {
                mut filter,
                mut selected,
                scroll,
            } => {
                let entries = self
                    .pr_review
                    .as_ref()
                    .map(|pr| pr.inbox_entries(filter))
                    .unwrap_or_default();
                match key.code {
                    KeyCode::Esc | KeyCode::Char('q') => {
                        if let Some(ref mut pr) = self.pr_review {
                            pr.modal = None;
                        }
                        self.invalidate_gfx();
                    }
                    KeyCode::Tab | KeyCode::Char('f') => {
                        filter = filter.next();
                        if let Some(ref mut pr) = self.pr_review {
                            pr.modal = Some(PrModal::ThreadInbox {
                                filter,
                                selected: 0,
                                scroll: 0,
                            });
                        }
                    }
                    KeyCode::Char('j') | KeyCode::Down => {
                        if !entries.is_empty() {
                            selected = (selected + 1).min(entries.len() - 1);
                            if let Some(ref mut pr) = self.pr_review {
                                pr.modal = Some(PrModal::ThreadInbox {
                                    filter,
                                    selected,
                                    scroll,
                                });
                            }
                        }
                    }
                    KeyCode::Char('k') | KeyCode::Up => {
                        selected = selected.saturating_sub(1);
                        if let Some(ref mut pr) = self.pr_review {
                            pr.modal = Some(PrModal::ThreadInbox {
                                filter,
                                selected,
                                scroll,
                            });
                        }
                    }
                    KeyCode::Enter => {
                        if let Some(item) = entries.get(selected) {
                            let (p, s, l) = item.location();
                            let p = p.to_string();
                            if let Some(ref mut pr) = self.pr_review {
                                pr.modal = None;
                            }
                            self.jump_to_pr_location(&p, s, l);
                            self.status_msg = format!("Jumped to {p}:L{l} — Enter/K to inspect thread");
                        }
                    }
                    KeyCode::Char('x') => {
                        if let Some(InboxEntry::Thread {
                            thread_id,
                            is_resolved,
                            ..
                        }) = entries.get(selected)
                        {
                            let next = !*is_resolved;
                            match pr::set_thread_resolved(&root, thread_id, next) {
                                Ok(()) => {
                                    if let Some(ref mut pr) = self.pr_review {
                                        pr.details.set_thread_resolved(thread_id, next);
                                    }
                                    self.rebuild_panel_rows(true);
                                    self.status_msg = if next {
                                        "Resolved thread".to_string()
                                    } else {
                                        "Unresolved thread".to_string()
                                    };
                                }
                                Err(err) => self.status_msg = format!("error: {err}"),
                            }
                        }
                    }
                    KeyCode::Char('d') => {
                        if let Some(InboxEntry::Staged { staged_id, .. }) = entries.get(selected) {
                            if let Some(ref mut pr) = self.pr_review {
                                pr.staged.remove_comment(*staged_id);
                            }
                            self.rebuild_panel_rows(true);
                            self.status_msg = "Dropped staged comment".to_string();
                        }
                    }
                    _ => {}
                }
            }

            PrModal::Overview { mut scroll } => {
                match key.code {
                    KeyCode::Esc | KeyCode::Char('q') => {
                        if let Some(ref mut pr) = self.pr_review {
                            pr.modal = None;
                        }
                        self.invalidate_gfx();
                    }
                    KeyCode::Char('j') | KeyCode::Down => {
                        scroll = scroll.saturating_add(1);
                        if let Some(ref mut pr) = self.pr_review {
                            pr.modal = Some(PrModal::Overview { scroll });
                        }
                    }
                    KeyCode::Char('k') | KeyCode::Up => {
                        scroll = scroll.saturating_sub(1);
                        if let Some(ref mut pr) = self.pr_review {
                            pr.modal = Some(PrModal::Overview { scroll });
                        }
                    }
                    KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        scroll = scroll.saturating_add(10);
                        if let Some(ref mut pr) = self.pr_review {
                            pr.modal = Some(PrModal::Overview { scroll });
                        }
                    }
                    KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        scroll = scroll.saturating_sub(10);
                        if let Some(ref mut pr) = self.pr_review {
                            pr.modal = Some(PrModal::Overview { scroll });
                        }
                    }
                    KeyCode::Char('c') => {
                        let num = self.pr_review.as_ref().map(PrReviewSession::number).unwrap_or(0);
                        if let Some(ref mut pr) = self.pr_review {
                            pr.modal = Some(PrModal::Composer(ComposerModal::new(
                                format!("Add PR #{num} Conversation Comment"),
                                "Posts immediately to the PR timeline via `gh pr comment`".to_string(),
                                ComposerTarget::PrTimelineComment,
                                Vec::new(),
                                String::new(),
                                None,
                            )));
                        }
                    }
                    KeyCode::Char('x') => {
                        self.open_current_pr_in_browser();
                    }
                    _ => {}
                }
            }

            PrModal::Checks {
                mut selected,
                scroll,
                mut viewing_log,
            } => {
                if let Some((name, lines, mut log_scroll)) = viewing_log {
                    match key.code {
                        KeyCode::Esc | KeyCode::Char('q') => {
                            if let Some(ref mut pr) = self.pr_review {
                                pr.modal = Some(PrModal::Checks {
                                    selected,
                                    scroll,
                                    viewing_log: None,
                                });
                            }
                        }
                        KeyCode::Char('j') | KeyCode::Down => {
                            log_scroll = log_scroll.saturating_add(1);
                            if let Some(ref mut pr) = self.pr_review {
                                pr.modal = Some(PrModal::Checks {
                                    selected,
                                    scroll,
                                    viewing_log: Some((name, lines, log_scroll)),
                                });
                            }
                        }
                        KeyCode::Char('k') | KeyCode::Up => {
                            log_scroll = log_scroll.saturating_sub(1);
                            if let Some(ref mut pr) = self.pr_review {
                                pr.modal = Some(PrModal::Checks {
                                    selected,
                                    scroll,
                                    viewing_log: Some((name, lines, log_scroll)),
                                });
                            }
                        }
                        KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                            log_scroll = log_scroll.saturating_add(12);
                            if let Some(ref mut pr) = self.pr_review {
                                pr.modal = Some(PrModal::Checks {
                                    selected,
                                    scroll,
                                    viewing_log: Some((name, lines, log_scroll)),
                                });
                            }
                        }
                        KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                            log_scroll = log_scroll.saturating_sub(12);
                            if let Some(ref mut pr) = self.pr_review {
                                pr.modal = Some(PrModal::Checks {
                                    selected,
                                    scroll,
                                    viewing_log: Some((name, lines, log_scroll)),
                                });
                            }
                        }
                        KeyCode::Char('g') => {
                            if let Some(ref mut pr) = self.pr_review {
                                pr.modal = Some(PrModal::Checks {
                                    selected,
                                    scroll,
                                    viewing_log: Some((name, lines, 0)),
                                });
                            }
                        }
                        KeyCode::Char('G') => {
                            let end = lines.len().saturating_sub(1);
                            if let Some(ref mut pr) = self.pr_review {
                                pr.modal = Some(PrModal::Checks {
                                    selected,
                                    scroll,
                                    viewing_log: Some((name, lines, end)),
                                });
                            }
                        }
                        _ => {}
                    }
                    return;
                }

                let check_count = self
                    .pr_review
                    .as_ref()
                    .map(|p| p.details.checks.len())
                    .unwrap_or(0);
                match key.code {
                    KeyCode::Esc | KeyCode::Char('q') => {
                        if let Some(ref mut pr) = self.pr_review {
                            pr.modal = None;
                        }
                        self.invalidate_gfx();
                    }
                    KeyCode::Char('j') | KeyCode::Down if check_count > 0 => {
                        selected = (selected + 1).min(check_count - 1);
                        if let Some(ref mut pr) = self.pr_review {
                            pr.modal = Some(PrModal::Checks {
                                selected,
                                scroll,
                                viewing_log: None,
                            });
                        }
                    }
                    KeyCode::Char('k') | KeyCode::Up => {
                        selected = selected.saturating_sub(1);
                        if let Some(ref mut pr) = self.pr_review {
                            pr.modal = Some(PrModal::Checks {
                                selected,
                                scroll,
                                viewing_log: None,
                            });
                        }
                    }
                    KeyCode::Enter => {
                        let pick = self
                            .pr_review
                            .as_ref()
                            .and_then(|p| p.details.checks.get(selected))
                            .cloned();
                        if let Some(ch) = pick {
                            if let Some(run_id) = ch.run_id {
                                match pr::fetch_failed_check_log(&root, &run_id) {
                                    Ok(log_txt) => {
                                        let lines: Vec<String> = log_txt
                                            .lines()
                                            .map(crate::pr_review::clean_gh_actions_log_line)
                                            .collect();
                                        let initial_scroll =
                                            crate::pr_review::find_ci_failure_scroll(&lines);
                                        viewing_log = Some((ch.name, lines, initial_scroll));
                                        if let Some(ref mut pr) = self.pr_review {
                                            pr.modal = Some(PrModal::Checks {
                                                selected,
                                                scroll,
                                                viewing_log,
                                            });
                                        }
                                    }
                                    Err(err) => {
                                        self.status_msg = format!("error fetching CI log: {err}");
                                    }
                                }
                            } else {
                                self.status_msg = format!(
                                    "Check '{}' has no GitHub Actions run ID (open in browser with gx)",
                                    ch.name
                                );
                            }
                        }
                    }
                    _ => {}
                }
            }

            PrModal::SubmitReview {
                mut focus,
                mut selected_staged,
                staged_scroll,
            } => {
                // Ctrl-S submits the entire staged review atomically!
                if key.modifiers.contains(KeyModifiers::CONTROL)
                    && matches!(key.code, KeyCode::Char('y' | 'Y'))
                {
                    let exported = self.pr_review.as_ref().map(|pr| {
                        (
                            pr.staged.comments.len(),
                            format_staged_pr_review(
                                pr.number(),
                                &pr.staged,
                                ReviewExportFormat::Markdown,
                            ),
                        )
                    });
                    if let Some((count, text)) = exported {
                        if text.trim().is_empty() {
                            self.status_msg = "No staged PR comments or summary to copy".to_string();
                        } else {
                            match self.copy_text_to_clipboard(&text) {
                                Ok(method) => {
                                    self.status_msg = format!(
                                        "Copied {count} staged PR comment{} to clipboard ({method})",
                                        if count == 1 { "" } else { "s" }
                                    );
                                }
                                Err(err) => {
                                    self.status_msg = format!("clipboard error: {err}");
                                }
                            }
                        }
                    }
                    return;
                }
                if key.modifiers.contains(KeyModifiers::CONTROL)
                    && matches!(key.code, KeyCode::Char('s' | 'S'))
                {
                    let submit_res = self.pr_review.as_ref().map(|pr| {
                        (
                            pr.number(),
                            pr::submit_staged_review(&root, &pr.details, &pr.staged),
                        )
                    });
                    if let Some((num, res)) = submit_res {
                        match res {
                            Ok(outcome) => {
                                if let Some(ref mut pr) = self.pr_review {
                                    pr.staged.clear_submitted();
                                    pr.modal = None;
                                }
                                self.refresh_active_pr_review();
                                self.status_msg = outcome.summary_message(num);
                            }
                            Err(err) => {
                                self.status_msg = format!("error submitting review: {err}");
                            }
                        }
                    }
                    self.invalidate_gfx();
                    return;
                }

                // Ctrl-1 / Ctrl-2 / Ctrl-3 or Alt-v (macOS Option-v `√`) cycles verdict from anywhere in Submit modal.
                if (key.modifiers.contains(KeyModifiers::ALT)
                    && matches!(key.code, KeyCode::Char('v' | 'V')))
                    || key.code == KeyCode::Char('√')
                {
                    if let Some(ref mut pr) = self.pr_review {
                        pr.staged.event = match pr.staged.event {
                            ReviewEvent::Comment => ReviewEvent::Approve,
                            ReviewEvent::Approve => ReviewEvent::RequestChanges,
                            ReviewEvent::RequestChanges => ReviewEvent::Comment,
                        };
                    }
                    return;
                }

                match key.code {
                    KeyCode::Esc => {
                        if let Some(ref mut pr) = self.pr_review {
                            pr.modal = None;
                        }
                        self.invalidate_gfx();
                    }
                    KeyCode::Tab => {
                        focus = match focus {
                            SubmitFocus::Summary => SubmitFocus::Comments,
                            SubmitFocus::Comments => SubmitFocus::Summary,
                        };
                        if let Some(ref mut pr) = self.pr_review {
                            pr.modal = Some(PrModal::SubmitReview {
                                focus,
                                selected_staged,
                                staged_scroll,
                            });
                        }
                    }
                    KeyCode::Char('1') if focus == SubmitFocus::Comments || key.modifiers.contains(KeyModifiers::CONTROL) => {
                        if let Some(ref mut pr) = self.pr_review {
                            pr.staged.event = ReviewEvent::Comment;
                        }
                    }
                    KeyCode::Char('2') if focus == SubmitFocus::Comments || key.modifiers.contains(KeyModifiers::CONTROL) => {
                        if let Some(ref mut pr) = self.pr_review {
                            pr.staged.event = ReviewEvent::Approve;
                        }
                    }
                    KeyCode::Char('3') if focus == SubmitFocus::Comments || key.modifiers.contains(KeyModifiers::CONTROL) => {
                        if let Some(ref mut pr) = self.pr_review {
                            pr.staged.event = ReviewEvent::RequestChanges;
                        }
                    }
                    _ if focus == SubmitFocus::Summary => match key.code {
                        KeyCode::Enter => {
                            if let Some(ref mut pr) = self.pr_review {
                                pr.staged.body.push('\n');
                            }
                        }
                        KeyCode::Backspace => {
                            if let Some(ref mut pr) = self.pr_review {
                                pr.staged.body.pop();
                            }
                        }
                        KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                            if let Some(ref mut pr) = self.pr_review {
                                pr.staged.body.push(c);
                            }
                        }
                        _ => {}
                    },
                    _ => {
                        let count = self
                            .pr_review
                            .as_ref()
                            .map(|p| p.staged.comments.len())
                            .unwrap_or(0);
                        match key.code {
                            KeyCode::Char('j') | KeyCode::Down if count > 0 => {
                                selected_staged = (selected_staged + 1).min(count - 1);
                                if let Some(ref mut pr) = self.pr_review {
                                    pr.modal = Some(PrModal::SubmitReview {
                                        focus,
                                        selected_staged,
                                        staged_scroll,
                                    });
                                }
                            }
                            KeyCode::Char('k') | KeyCode::Up => {
                                selected_staged = selected_staged.saturating_sub(1);
                                if let Some(ref mut pr) = self.pr_review {
                                    pr.modal = Some(PrModal::SubmitReview {
                                        focus,
                                        selected_staged,
                                        staged_scroll,
                                    });
                                }
                            }
                            KeyCode::Char('d') if count > 0 => {
                                if let Some(ref mut pr) = self.pr_review {
                                    if let Some(c) = pr.staged.comments.get(selected_staged) {
                                        let id = c.id;
                                        pr.staged.remove_comment(id);
                                        selected_staged = selected_staged
                                            .min(pr.staged.comments.len().saturating_sub(1));
                                        pr.modal = Some(PrModal::SubmitReview {
                                            focus,
                                            selected_staged,
                                            staged_scroll,
                                        });
                                    }
                                }
                                self.rebuild_panel_rows(true);
                                self.status_msg = "Dropped staged comment".to_string();
                            }
                            KeyCode::Enter if count > 0 => {
                                let loc = self
                                    .pr_review
                                    .as_ref()
                                    .and_then(|p| p.staged.comments.get(selected_staged))
                                    .map(|c| (c.path.clone(), c.side, c.line));
                                if let Some((p, s, l)) = loc {
                                    if let Some(ref mut pr) = self.pr_review {
                                        pr.modal = None;
                                    }
                                    self.jump_to_pr_location(&p, s, l);
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }

            PrModal::ConfirmExit { quit_app } => match key.code {
                KeyCode::Esc => {
                    if let Some(ref mut pr) = self.pr_review {
                        pr.modal = None;
                    }
                    self.invalidate_gfx();
                }
                KeyCode::Char('s' | 'S') => {
                    if let Some(ref mut pr) = self.pr_review {
                        pr.modal = Some(PrModal::SubmitReview {
                            focus: SubmitFocus::Summary,
                            selected_staged: 0,
                            staged_scroll: 0,
                        });
                    }
                }
                KeyCode::Char('d' | 'D') => {
                    self.pr_review = None;
                    if quit_app {
                        self.should_quit = true;
                    } else {
                        self.open_prs_tab();
                    }
                }
                _ => {}
            },
        }
    }

    pub fn take_stdout_review(&mut self) -> Option<String> {
        if let Some(text) = self.local_review.pending_stdout.take() {
            return Some(text);
        }
        if self.local_review.stdout_on_exit && self.local_review.review.has_content() {
            return Some(
                self.local_review
                    .review
                    .format_export(self.local_review.export_format),
            );
        }
        None
    }

    fn copy_text_to_clipboard(&mut self, text: &str) -> Result<String, String> {
        let outcome = clipboard::copy_to_clipboard(text, self.in_tmux)?;
        if let Some(osc) = outcome.osc52 {
            self.pending_osc52.push_str(&osc);
        }
        Ok(outcome.method)
    }

    fn write_local_review_to_file(&self, raw_path: &str, text: &str) -> Result<PathBuf, String> {
        let trimmed = raw_path.trim();
        if trimmed.is_empty() {
            return Err("export file path cannot be empty".to_string());
        }
        let p = PathBuf::from(trimmed);
        let full = if p.is_absolute() {
            p
        } else if let Some(ref repo) = self.repo {
            repo.root.join(p)
        } else {
            p
        };
        if let Some(parent) = full.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("failed creating {}: {e}", parent.display()))?;
            }
        }
        std::fs::write(&full, text)
            .map_err(|e| format!("failed writing {}: {e}", full.display()))?;
        Ok(full)
    }

    fn open_local_comment_composer(&mut self, is_suggestion: bool) {
        if self.cursor_is_on_closed_fold() {
            self.status_msg =
                "Expand folded lines (Enter / za) before commenting on a line".to_string();
            return;
        }
        let Some(path) = self.current_entry_path().map(String::from) else {
            self.status_msg = "No diff file open to comment on".to_string();
            return;
        };
        let side = self.active_pr_side();
        let cur_line = self.active_pr_cursor_line();
        let (start_line, end_line) = self
            .local_review
            .visual_range(side, cur_line)
            .map(|(s, e)| (if s < e { Some(s) } else { None }, e))
            .unwrap_or((None, cur_line));

        let src_lines = match side {
            PrDiffSide::Left => &self.left_lines,
            PrDiffSide::Right => &self.right_lines,
        };
        let lo = start_line.unwrap_or(end_line).max(1);
        let hi = end_line.max(lo).min(src_lines.len().max(1));
        let mut context_lines = Vec::new();
        let mut code_context = Vec::new();
        let mut raw_snippet = Vec::new();
        for ln in lo..=hi {
            if let Some(txt) = src_lines.get(ln.saturating_sub(1)) {
                context_lines.push(format!("{ln:>4} │ {txt}"));
                code_context.push(CodeContextLine {
                    line: ln,
                    text: txt.clone(),
                });
                raw_snippet.push(txt.as_str());
            }
        }

        let range_lbl = match start_line {
            Some(s) => format!("L{s}-L{end_line}"),
            None => format!("L{end_line}"),
        };
        let (initial_text, initial_cursor) = if is_suggestion {
            let fence = safe_fence_for_lines(raw_snippet.iter().copied());
            let body = raw_snippet.join("\n");
            let prefix = format!("{fence}suggestion\n{body}");
            let cursor = prefix.chars().count();
            (format!("{prefix}\n{fence}"), Some(cursor))
        } else {
            (String::new(), None)
        };
        let title = if is_suggestion {
            "Add Local Code Suggestion".to_string()
        } else {
            "Add Local Review Comment".to_string()
        };
        let side_lbl = if side == PrDiffSide::Left { "OLD" } else { "NEW" };
        let subtitle = format!(
            "{path}:{range_lbl} ({side_lbl}) — press gy to copy all or gR to export"
        );
        self.local_review.visual_anchor = None;
        self.local_review.modal = Some(LocalReviewModal::Composer(LocalComposerModal::new(
            title,
            subtitle,
            LocalComposerTarget::New {
                path,
                side,
                start_line,
                line: end_line,
                is_suggestion,
                code_context,
            },
            context_lines,
            initial_text,
            initial_cursor,
        )));
        self.invalidate_gfx();
    }

    fn open_local_comment_drawer_at_cursor(&mut self) -> bool {
        let Some(path) = self.current_entry_path().map(String::from) else {
            return false;
        };
        let side = self.active_pr_side();
        let line = self.active_pr_cursor_line();
        if self
            .local_review
            .review
            .items_at_line(&path, side, line)
            .is_empty()
        {
            return false;
        }
        self.local_review.modal = Some(LocalReviewModal::Drawer {
            path,
            side,
            line,
            selected: 0,
            scroll: 0,
        });
        self.invalidate_gfx();
        true
    }

    fn open_local_comment_inbox(&mut self) {
        let selected = self.local_review.inbox_index_for(
            self.current_entry_path(),
            self.active_pr_side(),
            self.active_pr_cursor_line(),
        );
        self.local_review.last_inbox_selected = selected;
        self.local_review.modal = Some(LocalReviewModal::Inbox {
            selected,
            scroll: 0,
        });
        self.invalidate_gfx();
    }

    fn open_local_export_modal(&mut self) {
        let file_path = self.local_review.resolved_default_path();
        self.local_review.modal = Some(LocalReviewModal::Export {
            focus: ExportFocus::Format,
            selected: 0,
            scroll: 0,
            file_path,
        });
        self.invalidate_gfx();
    }

    fn quick_copy_local_review(&mut self) {
        if !self.local_review.review.has_content() {
            self.status_msg =
                "No local review comments to copy (press gc on a line to add one)".to_string();
            return;
        }
        let fmt = self.local_review.export_format;
        let text = self.local_review.review.format_export(fmt);
        let count = self.local_review.review.comments.len();
        match self.copy_text_to_clipboard(&text) {
            Ok(method) => {
                self.local_review.mark_exported();
                self.status_msg = format!(
                    "Copied {count} review comment{} ({}) to clipboard ({method})",
                    if count == 1 { "" } else { "s" },
                    fmt.label()
                );
            }
            Err(err) => {
                self.status_msg = format!("clipboard error: {err}");
            }
        }
    }

    fn jump_local_comment(&mut self, forward: bool) {
        let targets = self.local_review.review.jump_targets();
        if targets.is_empty() {
            self.status_msg =
                "No local review comments yet — press gc on any line to add one".to_string();
            return;
        }
        let cur_path = self.current_entry_path().unwrap_or("").to_string();
        let cur_line = self.active_pr_cursor_line();

        let chosen = if forward {
            targets
                .iter()
                .find(|(p, _, l)| (*p > cur_path) || (*p == cur_path && *l > cur_line))
                .or_else(|| targets.first())
        } else {
            targets
                .iter()
                .rev()
                .find(|(p, _, l)| (*p < cur_path) || (*p == cur_path && *l < cur_line))
                .or_else(|| targets.last())
        };
        if let Some((path, side, line)) = chosen.cloned() {
            self.jump_to_pr_location(&path, side, line);
            let side_lbl = if side == PrDiffSide::Left { "OLD" } else { "NEW" };
            self.status_msg =
                format!("Comment at {path}:L{line} ({side_lbl}) — press Enter to inspect");
        }
    }

    fn handle_local_review_modal_key(&mut self, key: KeyEvent) {
        let Some(modal_snapshot) = self.local_review.modal.clone() else {
            return;
        };
        match modal_snapshot {
            LocalReviewModal::Composer(mut comp) => {
                if key.modifiers.contains(KeyModifiers::CONTROL)
                    && matches!(key.code, KeyCode::Char('s' | 'S'))
                {
                    let trimmed = comp.text.trim().to_string();
                    if trimmed.is_empty() {
                        self.status_msg = "Comment body cannot be empty".to_string();
                        return;
                    }
                    match comp.target {
                        LocalComposerTarget::New {
                            path,
                            side,
                            start_line,
                            line,
                            is_suggestion,
                            code_context,
                        } => {
                            self.local_review.review.add_comment(
                                path.clone(),
                                side,
                                start_line,
                                line,
                                trimmed,
                                is_suggestion,
                                code_context,
                            );
                            self.local_review.mark_dirty();
                            self.local_review.modal = None;
                            if self.fold_unchanged {
                                self.recompute_folds(true, true);
                            }
                            let total = self.local_review.review.comments.len();
                            self.status_msg = format!(
                                "Added {} on {path}:L{line} ({total} total — gy copy, gR export)",
                                if is_suggestion { "suggestion" } else { "comment" }
                            );
                        }
                        LocalComposerTarget::Edit { comment_id } => {
                            self.local_review.review.update_comment(comment_id, trimmed);
                            self.local_review.mark_dirty();
                            self.local_review.modal = None;
                            self.status_msg = "Updated local review comment".to_string();
                        }
                    }
                    self.invalidate_gfx();
                    return;
                }
                match key.code {
                    KeyCode::Esc => {
                        self.local_review.modal = None;
                        self.invalidate_gfx();
                    }
                    _ => {
                        comp.handle_key(key);
                        self.local_review.modal = Some(LocalReviewModal::Composer(comp));
                    }
                }
            }

            LocalReviewModal::Drawer {
                path,
                side,
                line,
                mut selected,
                mut scroll,
            } => {
                let items: Vec<(u64, String)> = self
                    .local_review
                    .review
                    .items_at_line(&path, side, line)
                    .into_iter()
                    .map(|c| (c.id, c.body.clone()))
                    .collect();
                let total = items.len();
                let active_idx = selected.min(total.saturating_sub(1));

                match key.code {
                    KeyCode::Esc | KeyCode::Char('q') => {
                        self.local_review.modal = None;
                        self.invalidate_gfx();
                    }
                    KeyCode::Char('j') | KeyCode::Down => {
                        scroll = scroll.saturating_add(1);
                        self.local_review.modal = Some(LocalReviewModal::Drawer {
                            path,
                            side,
                            line,
                            selected: active_idx,
                            scroll,
                        });
                    }
                    KeyCode::Char('k') | KeyCode::Up => {
                        scroll = scroll.saturating_sub(1);
                        self.local_review.modal = Some(LocalReviewModal::Drawer {
                            path,
                            side,
                            line,
                            selected: active_idx,
                            scroll,
                        });
                    }
                    KeyCode::Tab if total > 0 => {
                        selected = (active_idx + 1) % total;
                        self.local_review.modal = Some(LocalReviewModal::Drawer {
                            path,
                            side,
                            line,
                            selected,
                            scroll,
                        });
                    }
                    KeyCode::Char('c') => {
                        self.local_review.modal = None;
                        self.open_local_comment_composer(false);
                    }
                    KeyCode::Char('e') => {
                        if let Some((cid, body)) = items.get(active_idx) {
                            let side_lbl = if side == PrDiffSide::Left { "OLD" } else { "NEW" };
                            self.local_review.modal =
                                Some(LocalReviewModal::Composer(LocalComposerModal::new(
                                    "Edit Local Review Comment".to_string(),
                                    format!("{path}:L{line} ({side_lbl})"),
                                    LocalComposerTarget::Edit { comment_id: *cid },
                                    Vec::new(),
                                    body.clone(),
                                    None,
                                )));
                        }
                    }
                    KeyCode::Char('d') => {
                        if let Some((cid, _)) = items.get(active_idx) {
                            self.local_review.review.remove_comment(*cid);
                            self.local_review.mark_dirty();
                            if self
                                .local_review
                                .review
                                .items_at_line(&path, side, line)
                                .is_empty()
                            {
                                self.local_review.modal = None;
                            } else {
                                self.local_review.modal = Some(LocalReviewModal::Drawer {
                                    path,
                                    side,
                                    line,
                                    selected: active_idx.saturating_sub(1),
                                    scroll: 0,
                                });
                            }
                            if self.fold_unchanged {
                                self.recompute_folds(true, true);
                            }
                            self.status_msg = "Removed local review comment".to_string();
                            self.invalidate_gfx();
                        }
                    }
                    KeyCode::Char('y') => {
                        if let Some((cid, _)) = items.get(active_idx) {
                            let formatted = self
                                .local_review
                                .review
                                .comments
                                .iter()
                                .find(|c| c.id == *cid)
                                .map(|c| {
                                    format_single_comment(c, self.local_review.export_format)
                                });
                            if let Some(txt) = formatted {
                                match self.copy_text_to_clipboard(&txt) {
                                    Ok(method) => {
                                        self.status_msg =
                                            format!("Copied comment to clipboard ({method})");
                                    }
                                    Err(err) => {
                                        self.status_msg = format!("clipboard error: {err}");
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }

            LocalReviewModal::Inbox {
                mut selected,
                scroll,
            } => {
                let count = self.local_review.review.comments.len();
                match key.code {
                    KeyCode::Esc | KeyCode::Char('q') => {
                        self.local_review.modal = None;
                        self.invalidate_gfx();
                    }
                    KeyCode::Char('j') | KeyCode::Down if count > 0 => {
                        selected = (selected + 1).min(count - 1);
                        self.local_review.last_inbox_selected = selected;
                        self.local_review.modal = Some(LocalReviewModal::Inbox { selected, scroll });
                    }
                    KeyCode::Char('k') | KeyCode::Up => {
                        selected = selected.saturating_sub(1);
                        self.local_review.last_inbox_selected = selected;
                        self.local_review.modal = Some(LocalReviewModal::Inbox { selected, scroll });
                    }
                    KeyCode::Enter if count > 0 => {
                        let sel = selected.min(count - 1);
                        self.local_review.last_inbox_selected = sel;
                        let loc = self
                            .local_review
                            .review
                            .comments
                            .get(sel)
                            .map(|c| (c.path.clone(), c.side, c.line));
                        if let Some((p, s, l)) = loc {
                            self.local_review.modal = None;
                            self.jump_to_pr_location(&p, s, l);
                        }
                    }
                    KeyCode::Char('e') if count > 0 => {
                        let sel = selected.min(count - 1);
                        self.local_review.last_inbox_selected = sel;
                        if let Some(c) = self.local_review.review.comments.get(sel).cloned() {
                            let side_lbl = if c.side == PrDiffSide::Left {
                                "OLD"
                            } else {
                                "NEW"
                            };
                            self.local_review.modal =
                                Some(LocalReviewModal::Composer(LocalComposerModal::new(
                                    "Edit Local Review Comment".to_string(),
                                    format!(
                                        "{}:{} ({side_lbl})",
                                        c.path,
                                        c.line_range_label()
                                    ),
                                    LocalComposerTarget::Edit { comment_id: c.id },
                                    Vec::new(),
                                    c.body,
                                    None,
                                )));
                        }
                    }
                    KeyCode::Char('d') if count > 0 => {
                        let sel = selected.min(count - 1);
                        if let Some(c) = self.local_review.review.comments.get(sel) {
                            let id = c.id;
                            self.local_review.review.remove_comment(id);
                            self.local_review.mark_dirty();
                            let new_sel = selected
                                .min(self.local_review.review.comments.len().saturating_sub(1));
                            self.local_review.modal = Some(LocalReviewModal::Inbox {
                                selected: new_sel,
                                scroll,
                            });
                            if self.fold_unchanged {
                                self.recompute_folds(true, true);
                            }
                            self.status_msg = "Removed local review comment".to_string();
                        }
                    }
                    KeyCode::Char('y') => {
                        self.quick_copy_local_review();
                    }
                    KeyCode::Char('R' | 'E') => {
                        self.open_local_export_modal();
                    }
                    _ => {}
                }
            }

            LocalReviewModal::Export {
                mut focus,
                mut selected,
                scroll,
                mut file_path,
            } => {
                // File-path prompt sub-mode inside Export modal
                if focus == ExportFocus::FilePath {
                    match key.code {
                        KeyCode::Esc => {
                            self.local_review.modal = Some(LocalReviewModal::Export {
                                focus: ExportFocus::Comments,
                                selected,
                                scroll,
                                file_path,
                            });
                        }
                        KeyCode::Enter => {
                            let fmt = self.local_review.export_format;
                            let text = self.local_review.review.format_export(fmt);
                            match self.write_local_review_to_file(&file_path, &text) {
                                Ok(written) => {
                                    self.local_review.default_export_path =
                                        Some(file_path.clone());
                                    self.local_review.mark_exported();
                                    self.local_review.modal = None;
                                    self.status_msg = format!(
                                        "Wrote review export ({}) to {}",
                                        fmt.label(),
                                        written.display()
                                    );
                                    self.invalidate_gfx();
                                }
                                Err(err) => {
                                    self.status_msg = format!("error: {err}");
                                    self.local_review.modal = Some(LocalReviewModal::Export {
                                        focus: ExportFocus::FilePath,
                                        selected,
                                        scroll,
                                        file_path,
                                    });
                                }
                            }
                        }
                        KeyCode::Backspace => {
                            file_path.pop();
                            self.local_review.modal = Some(LocalReviewModal::Export {
                                focus: ExportFocus::FilePath,
                                selected,
                                scroll,
                                file_path,
                            });
                        }
                        KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                            file_path.clear();
                            self.local_review.modal = Some(LocalReviewModal::Export {
                                focus: ExportFocus::FilePath,
                                selected,
                                scroll,
                                file_path,
                            });
                        }
                        KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                            file_path.push(c);
                            self.local_review.modal = Some(LocalReviewModal::Export {
                                focus: ExportFocus::FilePath,
                                selected,
                                scroll,
                                file_path,
                            });
                        }
                        _ => {}
                    }
                    return;
                }

                let set_export_format =
                    |lr: &mut LocalReviewSession, next_fmt: ReviewExportFormat, fp: &mut String| {
                        let prev_default = lr.export_format.default_filename();
                        lr.export_format = next_fmt;
                        if fp == prev_default {
                            *fp = lr.export_format.default_filename().to_string();
                        }
                    };

                // Ctrl-F (or Alt-f / macOS Option-f `ƒ`) cycles export format from anywhere in Export modal
                if (key.modifiers.contains(KeyModifiers::CONTROL)
                    && matches!(key.code, KeyCode::Char('f' | 'F')))
                    || (key.modifiers.contains(KeyModifiers::ALT)
                        && matches!(key.code, KeyCode::Char('f' | 'F')))
                    || key.code == KeyCode::Char('ƒ')
                {
                    let next_fmt = self.local_review.export_format.next();
                    set_export_format(&mut self.local_review, next_fmt, &mut file_path);
                    self.local_review.modal = Some(LocalReviewModal::Export {
                        focus,
                        selected,
                        scroll,
                        file_path,
                    });
                    return;
                }

                // Ctrl-Y: Copy to clipboard and KEEP drafts
                if key.modifiers.contains(KeyModifiers::CONTROL)
                    && matches!(key.code, KeyCode::Char('y' | 'Y'))
                {
                    if !self.local_review.review.has_content() {
                        self.status_msg = "Nothing to export yet".to_string();
                        return;
                    }
                    let fmt = self.local_review.export_format;
                    let text = self.local_review.review.format_export(fmt);
                    let count = self.local_review.review.comments.len();
                    match self.copy_text_to_clipboard(&text) {
                        Ok(method) => {
                            self.local_review.mark_exported();
                            self.local_review.modal = None;
                            self.status_msg = format!(
                                "Copied {count} comment{} ({}, drafts kept) to clipboard ({method})",
                                if count == 1 { "" } else { "s" },
                                fmt.label()
                            );
                            self.invalidate_gfx();
                        }
                        Err(err) => {
                            self.status_msg = format!("clipboard error: {err}");
                        }
                    }
                    return;
                }

                // Ctrl-S: Export stdout & quit (when --review-stdout), else Copy to clipboard & CLEAR drafts
                if key.modifiers.contains(KeyModifiers::CONTROL)
                    && matches!(key.code, KeyCode::Char('s' | 'S'))
                {
                    if !self.local_review.review.has_content() {
                        self.status_msg = "Nothing to export yet".to_string();
                        return;
                    }
                    let fmt = self.local_review.export_format;
                    let text = self.local_review.review.format_export(fmt);
                    let count = self.local_review.review.comments.len();
                    if self.local_review.stdout_on_exit {
                        self.local_review.pending_stdout = Some(text);
                        self.local_review.mark_exported();
                        self.local_review.modal = None;
                        self.should_quit = true;
                        return;
                    }
                    match self.copy_text_to_clipboard(&text) {
                        Ok(method) => {
                            self.local_review.review.clear();
                            self.local_review.mark_exported();
                            self.local_review.modal = None;
                            if self.fold_unchanged {
                                self.recompute_folds(true, true);
                            }
                            self.status_msg = format!(
                                "Copied {count} comment{} ({}) to clipboard ({method}) and cleared drafts",
                                if count == 1 { "" } else { "s" },
                                fmt.label()
                            );
                            self.invalidate_gfx();
                        }
                        Err(err) => {
                            self.status_msg = format!("clipboard error: {err}");
                        }
                    }
                    return;
                }

                // Ctrl-W: Write export to file (prompts for path)
                if key.modifiers.contains(KeyModifiers::CONTROL)
                    && matches!(key.code, KeyCode::Char('w' | 'W'))
                {
                    if !self.local_review.review.has_content() {
                        self.status_msg = "Nothing to export yet".to_string();
                        return;
                    }
                    self.local_review.modal = Some(LocalReviewModal::Export {
                        focus: ExportFocus::FilePath,
                        selected,
                        scroll,
                        file_path,
                    });
                    return;
                }

                match key.code {
                    KeyCode::Esc => {
                        if focus == ExportFocus::Summary {
                            self.local_review.modal = Some(LocalReviewModal::Export {
                                focus: ExportFocus::Format,
                                selected,
                                scroll,
                                file_path,
                            });
                        } else {
                            self.local_review.modal = None;
                            self.invalidate_gfx();
                        }
                    }
                    KeyCode::Char('q') if focus != ExportFocus::Summary => {
                        self.local_review.modal = None;
                        self.invalidate_gfx();
                    }
                    KeyCode::Tab => {
                        focus = match focus {
                            ExportFocus::Format => ExportFocus::Summary,
                            ExportFocus::Summary => ExportFocus::Comments,
                            ExportFocus::Comments | ExportFocus::FilePath => ExportFocus::Format,
                        };
                        self.local_review.modal = Some(LocalReviewModal::Export {
                            focus,
                            selected,
                            scroll,
                            file_path,
                        });
                    }
                    KeyCode::BackTab => {
                        focus = match focus {
                            ExportFocus::Format => ExportFocus::Comments,
                            ExportFocus::Summary => ExportFocus::Format,
                            ExportFocus::Comments | ExportFocus::FilePath => ExportFocus::Summary,
                        };
                        self.local_review.modal = Some(LocalReviewModal::Export {
                            focus,
                            selected,
                            scroll,
                            file_path,
                        });
                    }
                    KeyCode::Char('1')
                        if focus != ExportFocus::Summary
                            || key.modifiers.contains(KeyModifiers::CONTROL) =>
                    {
                        set_export_format(
                            &mut self.local_review,
                            ReviewExportFormat::Markdown,
                            &mut file_path,
                        );
                        self.local_review.modal = Some(LocalReviewModal::Export {
                            focus,
                            selected,
                            scroll,
                            file_path,
                        });
                    }
                    KeyCode::Char('2')
                        if focus != ExportFocus::Summary
                            || key.modifiers.contains(KeyModifiers::CONTROL) =>
                    {
                        set_export_format(
                            &mut self.local_review,
                            ReviewExportFormat::Compact,
                            &mut file_path,
                        );
                        self.local_review.modal = Some(LocalReviewModal::Export {
                            focus,
                            selected,
                            scroll,
                            file_path,
                        });
                    }
                    KeyCode::Char('3')
                        if focus != ExportFocus::Summary
                            || key.modifiers.contains(KeyModifiers::CONTROL) =>
                    {
                        set_export_format(
                            &mut self.local_review,
                            ReviewExportFormat::Json,
                            &mut file_path,
                        );
                        self.local_review.modal = Some(LocalReviewModal::Export {
                            focus,
                            selected,
                            scroll,
                            file_path,
                        });
                    }
                    _ if focus == ExportFocus::Summary => match key.code {
                        KeyCode::Enter => {
                            self.local_review.review.body.push('\n');
                            self.local_review.mark_dirty();
                        }
                        KeyCode::Backspace => {
                            self.local_review.review.body.pop();
                            self.local_review.mark_dirty();
                        }
                        KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                            self.local_review.review.body.push(c);
                            self.local_review.mark_dirty();
                        }
                        _ => {}
                    },
                    _ if focus == ExportFocus::Format => match key.code {
                        KeyCode::Char('l' | 'f' | ' ') | KeyCode::Right => {
                            let next_fmt = self.local_review.export_format.next();
                            set_export_format(&mut self.local_review, next_fmt, &mut file_path);
                            self.local_review.modal = Some(LocalReviewModal::Export {
                                focus,
                                selected,
                                scroll,
                                file_path,
                            });
                        }
                        KeyCode::Char('h') | KeyCode::Left => {
                            let prev_fmt = match self.local_review.export_format {
                                ReviewExportFormat::Markdown => ReviewExportFormat::Json,
                                ReviewExportFormat::Compact => ReviewExportFormat::Markdown,
                                ReviewExportFormat::Json => ReviewExportFormat::Compact,
                            };
                            set_export_format(&mut self.local_review, prev_fmt, &mut file_path);
                            self.local_review.modal = Some(LocalReviewModal::Export {
                                focus,
                                selected,
                                scroll,
                                file_path,
                            });
                        }
                        KeyCode::Char('i') | KeyCode::Enter => {
                            self.local_review.modal = Some(LocalReviewModal::Export {
                                focus: ExportFocus::Summary,
                                selected,
                                scroll,
                                file_path,
                            });
                        }
                        KeyCode::Char('j') | KeyCode::Down => {
                            self.local_review.modal = Some(LocalReviewModal::Export {
                                focus: ExportFocus::Comments,
                                selected,
                                scroll,
                                file_path,
                            });
                        }
                        KeyCode::Char('y') => {
                            self.quick_copy_local_review();
                            self.local_review.modal = None;
                            self.invalidate_gfx();
                        }
                        KeyCode::Char('w') if self.local_review.review.has_content() => {
                            self.local_review.modal = Some(LocalReviewModal::Export {
                                focus: ExportFocus::FilePath,
                                selected,
                                scroll,
                                file_path,
                            });
                        }
                        _ => {}
                    },
                    _ => {
                        let count = self.local_review.review.comments.len();
                        match key.code {
                            KeyCode::Char('l' | 'f') | KeyCode::Right => {
                                let next_fmt = self.local_review.export_format.next();
                                set_export_format(&mut self.local_review, next_fmt, &mut file_path);
                                self.local_review.modal = Some(LocalReviewModal::Export {
                                    focus,
                                    selected,
                                    scroll,
                                    file_path,
                                });
                            }
                            KeyCode::Char('h') | KeyCode::Left => {
                                let prev_fmt = match self.local_review.export_format {
                                    ReviewExportFormat::Markdown => ReviewExportFormat::Json,
                                    ReviewExportFormat::Compact => ReviewExportFormat::Markdown,
                                    ReviewExportFormat::Json => ReviewExportFormat::Compact,
                                };
                                set_export_format(&mut self.local_review, prev_fmt, &mut file_path);
                                self.local_review.modal = Some(LocalReviewModal::Export {
                                    focus,
                                    selected,
                                    scroll,
                                    file_path,
                                });
                            }
                            KeyCode::Char('i') => {
                                self.local_review.modal = Some(LocalReviewModal::Export {
                                    focus: ExportFocus::Summary,
                                    selected,
                                    scroll,
                                    file_path,
                                });
                            }
                            KeyCode::Char('j') | KeyCode::Down if count > 0 => {
                                selected = (selected + 1).min(count - 1);
                                self.local_review.modal = Some(LocalReviewModal::Export {
                                    focus,
                                    selected,
                                    scroll,
                                    file_path,
                                });
                            }
                            KeyCode::Char('k') | KeyCode::Up => {
                                selected = selected.saturating_sub(1);
                                self.local_review.modal = Some(LocalReviewModal::Export {
                                    focus,
                                    selected,
                                    scroll,
                                    file_path,
                                });
                            }
                            KeyCode::Char('y') => {
                                self.quick_copy_local_review();
                                self.local_review.modal = None;
                                self.invalidate_gfx();
                            }
                            KeyCode::Char('w') => {
                                if self.local_review.review.has_content() {
                                    self.local_review.modal = Some(LocalReviewModal::Export {
                                        focus: ExportFocus::FilePath,
                                        selected,
                                        scroll,
                                        file_path,
                                    });
                                }
                            }
                            KeyCode::Char('e') if count > 0 => {
                                let sel = selected.min(count - 1);
                                if let Some(c) =
                                    self.local_review.review.comments.get(sel).cloned()
                                {
                                    let side_lbl = if c.side == PrDiffSide::Left {
                                        "OLD"
                                    } else {
                                        "NEW"
                                    };
                                    self.local_review.modal =
                                        Some(LocalReviewModal::Composer(LocalComposerModal::new(
                                            "Edit Local Review Comment".to_string(),
                                            format!(
                                                "{}:{} ({side_lbl})",
                                                c.path,
                                                c.line_range_label()
                                            ),
                                            LocalComposerTarget::Edit {
                                                comment_id: c.id,
                                            },
                                            Vec::new(),
                                            c.body,
                                            None,
                                        )));
                                }
                            }
                            KeyCode::Char('d') if count > 0 => {
                                let sel = selected.min(count - 1);
                                if let Some(c) = self.local_review.review.comments.get(sel) {
                                    let id = c.id;
                                    self.local_review.review.remove_comment(id);
                                    self.local_review.mark_dirty();
                                    selected = selected.min(
                                        self.local_review
                                            .review
                                            .comments
                                            .len()
                                            .saturating_sub(1),
                                    );
                                    self.local_review.modal = Some(LocalReviewModal::Export {
                                        focus,
                                        selected,
                                        scroll,
                                        file_path,
                                    });
                                    if self.fold_unchanged {
                                        self.recompute_folds(true, true);
                                    }
                                }
                            }
                            KeyCode::Enter if count > 0 => {
                                let sel = selected.min(count - 1);
                                let loc = self
                                    .local_review
                                    .review
                                    .comments
                                    .get(sel)
                                    .map(|c| (c.path.clone(), c.side, c.line));
                                if let Some((p, s, l)) = loc {
                                    self.local_review.modal = None;
                                    self.jump_to_pr_location(&p, s, l);
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }

            LocalReviewModal::ConfirmExit { quit_app } => match key.code {
                KeyCode::Esc => {
                    self.local_review.modal = None;
                    self.invalidate_gfx();
                }
                KeyCode::Char('r' | 'R') => {
                    self.open_local_export_modal();
                }
                KeyCode::Char('y' | 'Y') => {
                    let fmt = self.local_review.export_format;
                    let text = self.local_review.review.format_export(fmt);
                    let _ = self.copy_text_to_clipboard(&text);
                    if self.local_review.stdout_on_exit {
                        self.local_review.pending_stdout = Some(text);
                    }
                    self.local_review.mark_exported();
                    self.local_review.modal = None;
                    if quit_app {
                        self.should_quit = true;
                    }
                }
                KeyCode::Char('d' | 'D') => {
                    self.local_review.review.clear();
                    self.local_review.pending_stdout = None;
                    self.local_review.mark_exported();
                    self.local_review.modal = None;
                    if quit_app {
                        self.should_quit = true;
                    }
                }
                _ => {}
            },
        }
    }

    fn open_selected_reflog_diff(&mut self, preferred_path: Option<String>) {
        let Some(entry) = self.reflog_view.selected_entry().cloned() else {
            return;
        };
        let scope = DiffScope::Range {
            left: "HEAD".to_string(),
            right: entry.hash.clone(),
            merge_base: false,
        };
        let entries = match self.repo.as_ref().map(|r| r.list_entries(&scope)) {
            Some(Ok(list)) => list,
            Some(Err(e)) => {
                self.status_msg = format!("reflog diff error: {e}");
                return;
            }
            None => return,
        };
        if entries.is_empty() {
            self.status_msg = format!(
                "{} ({}) has no file differences vs current HEAD",
                entry.selector, entry.short_hash
            );
            return;
        }
        self.filter_bar.active = false;
        self.return_tab = Some(SidebarTab::Reflog);
        self.scope = scope;
        self.sidebar_tab = SidebarTab::Files;
        self.sidebar_open = true;
        self.focus = Focus::Sidebar;
        self.diff_cache.clear();
        self.entries = entries;
        self.selected_file = preferred_path
            .as_deref()
            .and_then(|p| self.entries.iter().position(|e| e.path == p))
            .unwrap_or(0);
        self.rebuild_panel_rows(true);
        self.load_selected_file(false);
        if preferred_path.is_some() {
            self.focus = Focus::Diff;
        }
        self.status_msg = format!(
            "Comparing HEAD..{} ({}) — Esc to return to Reflog",
            entry.selector, entry.short_hash
        );
    }

    fn open_selected_stash_in_diff(&mut self, preferred_path: Option<String>) {
        let Some(st) = self.stashes_view.selected_stash().cloned() else {
            return;
        };
        let scope = DiffScope::Range {
            left: format!("{}^1", st.reference),
            right: st.reference.clone(),
            merge_base: false,
        };
        let entries = match self.repo.as_ref().map(|r| r.list_entries(&scope)) {
            Some(Ok(list)) => list,
            Some(Err(e)) => {
                self.status_msg = format!("stash diff error: {e}");
                return;
            }
            None => return,
        };
        if entries.is_empty() {
            self.status_msg = format!("No tracked diff in {}", st.reference);
            return;
        }
        self.filter_bar.active = false;
        self.return_tab = Some(SidebarTab::Stashes);
        self.scope = scope;
        self.sidebar_tab = SidebarTab::Files;
        self.sidebar_open = true;
        self.focus = Focus::Sidebar;
        self.diff_cache.clear();
        self.entries = entries;
        self.selected_file = preferred_path
            .as_deref()
            .and_then(|p| self.entries.iter().position(|e| e.path == p))
            .unwrap_or(0);
        self.rebuild_panel_rows(true);
        self.load_selected_file(false);
        if preferred_path.is_some() {
            self.focus = Focus::Diff;
        }
        self.status_msg = format!(
            "Inspecting {} ({}) — Esc to return to Stashes",
            st.reference, st.message
        );
    }

    fn current_selected_stash(&self) -> Option<StashInfo> {
        if self.sidebar_tab == SidebarTab::Stashes {
            self.stashes_view
                .selected_stash()
                .cloned()
                .or_else(|| self.stashes.get(self.selected_stash).cloned())
        } else {
            self.stashes.get(self.selected_stash).cloned()
        }
    }

    fn open_filter_bar(&mut self) {
        self.filter_bar.query = match self.sidebar_tab {
            SidebarTab::Log => self.log_view.filter.clone(),
            SidebarTab::Branches => self.branches_view.filter.clone(),
            SidebarTab::Stashes => {
                if self.is_jj() {
                    self.ops_view.filter.clone()
                } else {
                    self.stashes_view.filter.clone()
                }
            }
            SidebarTab::Reflog => self.reflog_view.filter.clone(),
            SidebarTab::Prs => self.pr_view.search_filter.clone(),
            SidebarTab::Files => self.file_filter.clone(),
        };
        self.filter_bar.open();
        self.pending_keys.clear();
        self.status_msg.clear();
    }

    fn apply_active_filter(&mut self) {
        let q = self.filter_bar.query.clone();
        match self.sidebar_tab {
            SidebarTab::Log => {
                self.log_view.set_filter(&q, self.repo.as_ref());
            }
            SidebarTab::Branches => {
                self.branches_view.set_filter(&q, self.repo.as_ref());
            }
            SidebarTab::Stashes => {
                if self.is_jj() {
                    self.ops_view.set_filter(&q, self.repo.as_ref());
                } else {
                    self.stashes_view.set_filter(&q, self.repo.as_ref());
                }
            }
            SidebarTab::Reflog => {
                self.reflog_view.set_filter(&q, self.repo.as_ref());
            }
            SidebarTab::Prs => {
                let root = self.repo.as_ref().map(|r| r.root.as_path());
                self.pr_view.set_search_filter(&q, root);
            }
            SidebarTab::Files => {
                self.file_filter = q;
                self.rebuild_panel_rows(false);
                if let Some(first_idx) = self
                    .panel_rows
                    .get(self.selected_row)
                    .and_then(PanelRow::entry_index)
                    .or_else(|| panel_tree::visible_file_indices(&self.panel_rows).first().copied())
                {
                    if first_idx != self.selected_file {
                        self.selected_file = first_idx;
                        self.sync_selected_row_to_file();
                        self.load_selected_file(false);
                    }
                }
            }
        }
    }

    fn clear_active_filter(&mut self) {
        self.filter_bar.clear();
        self.apply_active_filter();
    }

    fn active_filter_info(&self) -> (&'static str, &str, usize, usize) {
        match self.sidebar_tab {
            SidebarTab::Log => (
                if self.is_jj() { "changes" } else { "commits" },
                &self.log_view.filter,
                self.log_view.visible_indices.len(),
                self.log_view.commits.len(),
            ),
            SidebarTab::Branches => (
                if self.is_jj() { "bookmarks" } else { "branches" },
                &self.branches_view.filter,
                self.branches_view.matched_branch_count(),
                self.branches_view.branches.len(),
            ),
            SidebarTab::Stashes => {
                if self.is_jj() {
                    (
                        "operations",
                        &self.ops_view.filter,
                        self.ops_view.visible_indices.len(),
                        self.ops_view.ops.len(),
                    )
                } else {
                    (
                        "stashes",
                        &self.stashes_view.filter,
                        self.stashes_view.visible_indices.len(),
                        self.stashes_view.stashes.len(),
                    )
                }
            }
            SidebarTab::Reflog => (
                "reflog",
                &self.reflog_view.filter,
                self.reflog_view.visible_indices.len(),
                self.reflog_view.entries.len(),
            ),
            SidebarTab::Prs => (
                "PRs",
                &self.pr_view.search_filter,
                self.pr_view.visible_indices.len(),
                self.pr_view.prs.len(),
            ),
            SidebarTab::Files => (
                "files",
                &self.file_filter,
                panel_tree::visible_file_indices(&self.panel_rows).len(),
                self.entries.len(),
            ),
        }
    }

    fn current_selected_branch(&self) -> Option<BranchInfo> {
        if self.sidebar_tab == SidebarTab::Branches {
            self.branches_view
                .selected_branch()
                .cloned()
                .or_else(|| self.branches.get(self.selected_branch).cloned())
        } else {
            self.branches.get(self.selected_branch).cloned()
        }
    }

    fn checkout_selected_branch(&mut self) {
        let Some(br) = self.current_selected_branch() else {
            return;
        };
        if br.is_current {
            self.status_msg = format!("Already on branch {}", br.name);
            return;
        }
        let Some(ref repo) = self.repo else { return };
        match repo.checkout_branch(&br.name, br.is_remote) {
            Ok(msg) => {
                self.status_msg = msg;
                self.scope = self.base_scope.clone();
                self.refresh_all();
            }
            Err(e) => self.status_msg = format!("checkout failed: {e}"),
        }
    }

    fn merge_selected_branch(&mut self) {
        let Some(br) = self.current_selected_branch() else {
            return;
        };
        let Some(ref repo) = self.repo else { return };
        match repo.merge_branch(&br.name) {
            Ok(msg) => {
                self.leave_branches_view();
                self.status_msg = msg;
                self.sidebar_tab = SidebarTab::Files;
                self.scope = self.base_scope.clone();
                self.refresh_all();
            }
            Err(e) => self.status_msg = format!("merge failed: {e}"),
        }
    }

    fn delete_selected_branch(&mut self, force: bool) {
        let Some(br) = self.current_selected_branch() else {
            return;
        };
        if br.is_remote {
            self.status_msg = format!("Cannot delete remote-tracking ref {} locally", br.name);
            return;
        }
        if br.is_current {
            self.status_msg = format!("Cannot delete currently checked-out branch {}", br.name);
            return;
        }
        let expected = PendingConfirm::DeleteBranch(br.name.clone());
        if self.pending_confirm.as_ref() != Some(&expected) {
            self.pending_confirm = Some(expected);
            self.status_msg = format!(
                "Delete branch '{}'? Press {} again to confirm",
                br.name,
                if force { "D (force)" } else { "d (or D to force)" }
            );
            return;
        }
        self.pending_confirm = None;
        let Some(ref repo) = self.repo else { return };
        match repo.delete_branch(&br.name, force) {
            Ok(msg) => {
                self.status_msg = msg;
                self.refresh_all();
            }
            Err(e) => self.status_msg = format!("delete branch failed: {e}"),
        }
    }

    fn apply_or_pop_selected_stash(&mut self, pop: bool) {
        let Some(st) = self.current_selected_stash() else {
            return;
        };
        let Some(ref repo) = self.repo else { return };
        let res = if pop {
            repo.stash_pop(&st.reference)
        } else {
            repo.stash_apply(&st.reference)
        };
        match res {
            Ok(msg) => {
                self.status_msg = msg;
                self.sidebar_tab = SidebarTab::Files;
                self.scope = self.base_scope.clone();
                self.refresh_all();
            }
            Err(e) => self.status_msg = format!("stash error: {e}"),
        }
    }

    fn drop_selected_stash(&mut self) {
        let Some(st) = self.current_selected_stash() else {
            return;
        };
        let expected = PendingConfirm::DropStash(st.reference.clone());
        if self.pending_confirm.as_ref() != Some(&expected) {
            self.pending_confirm = Some(expected);
            self.status_msg = format!(
                "Drop {} ({})? Press d again to confirm",
                st.reference, st.message
            );
            return;
        }
        self.pending_confirm = None;
        let Some(ref repo) = self.repo else { return };
        match repo.stash_drop(&st.reference) {
            Ok(msg) => {
                self.status_msg = msg;
                self.refresh_all();
            }
            Err(e) => self.status_msg = format!("stash drop failed: {e}"),
        }
    }

    fn run_remote_sync(&mut self, kind: &str) {
        let Some(ref repo) = self.repo else { return };
        let res = match kind {
            "fetch" => repo.fetch(),
            "pull" => repo.pull(),
            "push" => repo.push(),
            _ => return,
        };
        match res {
            Ok(msg) => {
                self.status_msg = msg;
                self.refresh_all();
            }
            Err(e) => self.status_msg = format!("{kind} failed: {e}"),
        }
    }

    fn submit_prompt_modal(&mut self) {
        let Some(kind) = self.prompt_modal.kind.take() else {
            self.prompt_modal.open = false;
            return;
        };
        let input = self.prompt_modal.input.clone();
        self.prompt_modal.open = false;
        self.prompt_modal.input.clear();
        self.invalidate_gfx();

        match kind {
            PromptKind::JjRevset => {
                if let Some(ref repo) = self.repo {
                    let expr = (!input.trim().is_empty()).then_some(input);
                    match self.log_view.set_revset(expr, repo) {
                        Ok(msg) => self.status_msg = msg,
                        Err(e) => self.status_msg = format!("revset error: {e}"),
                    }
                }
                return;
            }
            PromptKind::JjDescribe { rev, .. } => {
                if let Some(ref repo) = self.repo {
                    match repo.jj_describe(&rev, &input) {
                        Ok(msg) => {
                            self.status_msg = msg;
                            self.refresh_all();
                        }
                        Err(e) => self.status_msg = format!("describe error: {e}"),
                    }
                }
                return;
            }
            PromptKind::JjRebaseOnto { mode, rev, .. } => {
                let dest = input.trim();
                if dest.is_empty() {
                    self.status_msg = "Rebase cancelled (empty destination)".to_string();
                    return;
                }
                if let Some(ref repo) = self.repo {
                    let res = repo.jj_rebase(mode, &rev, dest);
                    self.finish_history_outcome(res);
                }
                return;
            }
            PromptKind::JjBookmarkAt { rev, .. } => {
                let name = input.trim();
                if name.is_empty() {
                    self.status_msg = "Bookmark name cannot be empty".to_string();
                    return;
                }
                if let Some(ref repo) = self.repo {
                    match repo.jj_bookmark_set(name, &rev) {
                        Ok(msg) => {
                            self.status_msg = msg;
                            self.refresh_all();
                        }
                        Err(e) => self.status_msg = format!("bookmark error: {e}"),
                    }
                }
                return;
            }
            PromptKind::ReflogRescueBranch { rev, .. } => {
                let name = input.trim();
                if name.is_empty() {
                    self.status_msg = "Rescue branch name cannot be empty".to_string();
                    return;
                }
                if let Some(ref repo) = self.repo {
                    match repo.create_branch_at(name, &rev) {
                        Ok(msg) => {
                            self.status_msg = msg;
                            self.refresh_all();
                        }
                        Err(e) => self.status_msg = format!("rescue branch error: {e}"),
                    }
                }
                return;
            }
            _ => {}
        }

        let Some(ref repo) = self.repo else { return };
        let res = match kind {
            PromptKind::NewBranch => repo.create_branch(&input),
            PromptKind::NewStash { include_untracked } => repo.stash_push(&input, include_untracked),
            _ => return,
        };
        match res {
            Ok(msg) => {
                self.status_msg = msg;
                self.scope = self.base_scope.clone();
                if matches!(kind, PromptKind::NewBranch) && !self.is_jj() {
                    self.leave_branches_view();
                    self.sidebar_tab = SidebarTab::Files;
                }
                self.refresh_all();
            }
            Err(e) => self.status_msg = format!("error: {e}"),
        }
    }

    fn viewport_rows(&self) -> usize {
        let h = self.layout.left_code.h as usize;
        if h == 0 {
            24
        } else {
            h
        }
    }

    fn jump_to_current_hunk(&mut self) {
        let Some(idx) = self.current_hunk.checked_sub(1) else {
            return;
        };
        let Some(h) = self.hunks.get(idx) else {
            return;
        };
        let dh = self.display_hunks.get(idx).unwrap_or(h);
        let rows = self.viewport_rows();
        let l_total = self.left_row_map.total_rows(self.left_lines.len()).max(1);
        let r_total = self.right_row_map.total_rows(self.right_lines.len()).max(1);
        let (lt_row, rt_row) = scroll::align_for_hunk(dh, rows, l_total, r_total);
        self.left_topline = self.left_row_map.row_to_first_line(lt_row);
        self.right_topline = self.right_row_map.row_to_first_line(rt_row);
        self.left_cursor = self
            .left_row_map
            .normalize_line(h.left.start.clamp(1, self.left_lines.len().max(1)));
        self.right_cursor = self
            .right_row_map
            .normalize_line(h.right.start.clamp(1, self.right_lines.len().max(1)));
        self.chunk_anchor = Some((self.left_cursor, self.right_cursor));
    }

    fn hunk_target_from_cursor(&self, dir: BoundaryDir) -> Option<usize> {
        // When still sitting at the last jumped-to hunk's anchor (or driving from
        // the panel without scrolling away), step strictly sequentially from
        // `current_hunk` so no hunk is ever skipped.
        if self.chunk_anchor == Some((self.left_cursor, self.right_cursor)) {
            return None;
        }
        let use_left = self.active_side == DiffSide::Left || self.right_lines.is_empty();
        let cursor = if use_left {
            self.left_cursor
        } else {
            self.right_cursor
        };
        let hunk_row = |h: &Hunk| -> usize {
            let side = if use_left { h.left } else { h.right };
            if side.count > 0 {
                side.start
            } else {
                (side.start + 1).max(1)
            }
        };

        match dir {
            BoundaryDir::Next => {
                for h in &self.hunks {
                    if hunk_row(h) > cursor {
                        return Some(h.index);
                    }
                }
                Some(self.hunks.len() + 1)
            }
            BoundaryDir::Prev => {
                for h in self.hunks.iter().rev() {
                    if hunk_row(h) < cursor {
                        return Some(h.index);
                    }
                }
                Some(0)
            }
        }
    }

    fn adjacent_file_index(&self, dir: BoundaryDir) -> Option<usize> {
        if self.entries.is_empty() {
            return None;
        }
        let visible = panel_tree::visible_file_indices(&self.panel_rows);
        if let Some(pos) = visible.iter().position(|&idx| idx == self.selected_file) {
            match dir {
                BoundaryDir::Next => {
                    if pos + 1 < visible.len() {
                        return Some(visible[pos + 1]);
                    } else if visible.len() == self.entries.len() {
                        return None;
                    }
                }
                BoundaryDir::Prev => {
                    if pos > 0 {
                        return Some(visible[pos - 1]);
                    } else if visible.len() == self.entries.len() {
                        return None;
                    }
                }
            }
        }
        match dir {
            BoundaryDir::Next => (self.selected_file + 1 < self.entries.len())
                .then_some(self.selected_file + 1),
            BoundaryDir::Prev => self.selected_file.checked_sub(1),
        }
    }

    fn confirm_file_boundary(&mut self, dir: BoundaryDir) {
        if self.entries.len() <= 1 {
            self.pending_file_boundary = None;
            self.status_msg = match dir {
                BoundaryDir::Next => "already at last hunk".to_string(),
                BoundaryDir::Prev => "already at first hunk".to_string(),
            };
            return;
        }

        let Some(target) = self.adjacent_file_index(dir) else {
            self.pending_file_boundary = None;
            self.status_msg = match dir {
                BoundaryDir::Next => "already at last changed file".to_string(),
                BoundaryDir::Prev => "already at first changed file".to_string(),
            };
            return;
        };

        if self.pending_file_boundary == Some((dir, self.selected_file)) {
            self.pending_file_boundary = None;
            self.selected_file = target;
            self.sync_selected_row_to_file();
            self.load_selected_file(false);
            if dir == BoundaryDir::Prev && !self.hunks.is_empty() {
                self.current_hunk = self.hunks.len();
                self.jump_to_current_hunk();
            }
            return;
        }

        self.pending_file_boundary = Some((dir, self.selected_file));
        self.status_msg = match dir {
            BoundaryDir::Next => {
                "end of this file; press ]c again for next changed file".to_string()
            }
            BoundaryDir::Prev => {
                "start of this file; press [c again for previous changed file".to_string()
            }
        };
    }

    fn moved_block_at_cursor(&self) -> Option<&MovedBlock> {
        if !self.detect_moved || self.moves.is_empty() {
            return None;
        }
        if self.focus == Focus::Diff {
            let (is_left, line) = match self.active_side {
                DiffSide::Left => (true, self.left_cursor),
                DiffSide::Right => (false, self.right_cursor),
            };
            if let Some(m) = self.moves.iter().find(|m| {
                let s = if is_left { m.left } else { m.right };
                s.count > 0 && line >= s.start && line < s.start + s.count
            }) {
                return Some(m);
            }
        }
        if self.current_hunk > 0 {
            if let Some(m) = self
                .moves
                .iter()
                .find(|m| m.left_hunk == self.current_hunk || m.right_hunk == self.current_hunk)
            {
                return Some(m);
            }
        }
        None
    }

    fn active_move_id(&self) -> Option<usize> {
        if !self.detect_moved || self.moves.is_empty() {
            return None;
        }
        self.aligned_move
            .or_else(|| self.moved_block_at_cursor().map(|m| m.id))
    }

    fn jump_moved_peer(&mut self) {
        let Some(m) = self.moved_block_at_cursor().cloned() else {
            self.status_msg = "Cursor is not on a moved block".to_string();
            return;
        };
        let on_left = self.focus == Focus::Diff
            && self.active_side == DiffSide::Left
            && self.left_cursor >= m.left.start
            && self.left_cursor < m.left.start + m.left.count;
        let going_to_right = on_left
            || !(self.right_cursor >= m.right.start
                && self.right_cursor < m.right.start + m.right.count);
        self.aligned_move = None;
        self.focus = Focus::Diff;
        if going_to_right {
            self.active_side = DiffSide::Right;
            self.right_cursor = m.right.start;
            self.current_hunk = m.right_hunk;
            let top = m.right.start.saturating_sub(3).max(1);
            self.right_topline = top;
            self.clamp_cursors_and_toplines();
            self.status_msg = format!(
                "Moved block #{} -> destination R:{} ({})",
                m.id,
                m.right.start,
                if m.exact {
                    "exact".to_string()
                } else {
                    format!("{} edits", m.edit_count)
                }
            );
        } else {
            self.active_side = DiffSide::Left;
            self.left_cursor = m.left.start;
            self.current_hunk = m.left_hunk;
            let top = m.left.start.saturating_sub(3).max(1);
            self.left_topline = top;
            self.clamp_cursors_and_toplines();
            self.status_msg = format!(
                "Moved block #{} -> origin L:{} ({})",
                m.id,
                m.left.start,
                if m.exact {
                    "exact".to_string()
                } else {
                    format!("{} edits", m.edit_count)
                }
            );
        }
        self.invalidate_gfx();
    }

    fn toggle_align_moved(&mut self) {
        if self.aligned_move.is_some() {
            self.aligned_move = None;
            if self.current_hunk > 0 {
                self.jump_to_current_hunk();
            }
            self.status_msg = "Restored normal scroll alignment".to_string();
            self.invalidate_gfx();
            return;
        }
        let Some(m) = self.moved_block_at_cursor().cloned() else {
            self.status_msg = "Cursor is not on a moved block".to_string();
            return;
        };
        self.aligned_move = Some(m.id);
        self.focus = Focus::Diff;
        self.left_cursor = m.left.start;
        self.right_cursor = m.right.start;
        self.left_topline = m.left.start.saturating_sub(2).max(1);
        self.right_topline = m.right.start.saturating_sub(2).max(1);
        self.clamp_cursors_and_toplines();
        self.status_msg = format!(
            "Aligned move #{} (L:{} <-> R:{}, {}) — gM or ]c to restore",
            m.id,
            m.left.start,
            m.right.start,
            if m.exact {
                "exact".to_string()
            } else {
                format!("{} edits", m.edit_count)
            }
        );
        self.invalidate_gfx();
    }

    fn toggle_structured_view(&mut self) {
        let Some(path) = self.current_entry_path().map(String::from) else {
            return;
        };
        if !self.structured_available {
            self.status_msg = "Structured view not available for this file type".to_string();
            return;
        }
        let next = !self.structured_active;
        self.structured_overrides.insert(path, next);
        self.load_selected_file(false);
        self.status_msg = if self.structured_active {
            format!(
                "Smart structured view: {} (press x for raw)",
                self.structured_summary.as_deref().unwrap_or("active")
            )
        } else if next {
            "Could not parse structured view — showing raw diff".to_string()
        } else {
            "Raw editable diff (press x for Smart structured view)".to_string()
        };
    }

    fn toggle_moved_blocks(&mut self) {
        self.detect_moved = !self.detect_moved;
        if !self.detect_moved {
            self.aligned_move = None;
        }
        self.status_msg = if self.detect_moved {
            format!("Moved-block detection ON ({} moved)", self.moves.len())
        } else {
            "Moved-block detection OFF".to_string()
        };
        self.invalidate_gfx();
    }

    fn next_hunk(&mut self) {
        self.aligned_move = None;
        if self.use_kitty && self.image_view.active {
            self.status_msg = self.image_view.step_region(1);
            return;
        }
        if self.hunks.is_empty() {
            self.confirm_file_boundary(BoundaryDir::Next);
            return;
        }
        if let Some(target) = self.hunk_target_from_cursor(BoundaryDir::Next) {
            if target <= self.hunks.len() {
                self.pending_file_boundary = None;
                self.current_hunk = target;
                self.jump_to_current_hunk();
                return;
            }
            self.confirm_file_boundary(BoundaryDir::Next);
            return;
        }
        if self.current_hunk >= self.hunks.len() {
            self.confirm_file_boundary(BoundaryDir::Next);
            return;
        }
        self.pending_file_boundary = None;
        self.current_hunk += 1;
        self.jump_to_current_hunk();
    }

    fn prev_hunk(&mut self) {
        self.aligned_move = None;
        if self.use_kitty && self.image_view.active {
            self.status_msg = self.image_view.step_region(-1);
            return;
        }
        if self.hunks.is_empty() {
            self.confirm_file_boundary(BoundaryDir::Prev);
            return;
        }
        if let Some(target) = self.hunk_target_from_cursor(BoundaryDir::Prev) {
            if target >= 1 {
                self.pending_file_boundary = None;
                self.current_hunk = target;
                self.jump_to_current_hunk();
                return;
            }
            self.confirm_file_boundary(BoundaryDir::Prev);
            return;
        }
        if self.current_hunk <= 1 {
            self.confirm_file_boundary(BoundaryDir::Prev);
            return;
        }
        self.pending_file_boundary = None;
        self.current_hunk -= 1;
        self.jump_to_current_hunk();
    }

    fn next_file(&mut self) {
        self.pending_file_boundary = None;
        let Some(target) = self.adjacent_file_index(BoundaryDir::Next) else {
            if !self.entries.is_empty() {
                self.status_msg = "already at last changed file".to_string();
            }
            return;
        };
        self.selected_file = target;
        self.sync_selected_row_to_file();
        self.load_selected_file(false);
    }

    fn prev_file(&mut self) {
        self.pending_file_boundary = None;
        let Some(target) = self.adjacent_file_index(BoundaryDir::Prev) else {
            if !self.entries.is_empty() {
                self.status_msg = "already at first changed file".to_string();
            }
            return;
        };
        self.selected_file = target;
        self.sync_selected_row_to_file();
        self.load_selected_file(false);
    }

    fn align_top(&mut self) {
        self.left_topline = 1;
        self.right_topline = 1;
        self.left_cursor = 1;
        self.right_cursor = 1;
        self.update_active_hunk_from_cursor();
    }

    fn align_bottom(&mut self) {
        let rows = self.viewport_rows();
        let l_total = self.left_row_map.total_rows(self.left_lines.len()).max(1);
        let r_total = self.right_row_map.total_rows(self.right_lines.len()).max(1);
        self.left_cursor = self.left_row_map.row_to_first_line(l_total);
        self.right_cursor = self.right_row_map.row_to_first_line(r_total);
        self.left_topline = self
            .left_row_map
            .row_to_first_line(l_total.saturating_sub(rows.saturating_sub(1)).max(1));
        self.right_topline = self
            .right_row_map
            .row_to_first_line(r_total.saturating_sub(rows.saturating_sub(1)).max(1));
        self.update_active_hunk_from_cursor();
    }

    /// `]s`: snap the opposite pane so it aligns with the active pane's cursor line.
    fn snap_other_pane(&mut self) {
        let is_left = self.active_side == DiffSide::Left;
        let l_total = self.left_row_map.total_rows(self.left_lines.len()).max(1);
        let r_total = self.right_row_map.total_rows(self.right_lines.len()).max(1);
        let (src_cur_row, src_top_row, dst_max) = if is_left {
            (
                self.left_row_map.line_to_row(self.left_cursor),
                self.left_row_map.line_to_row(self.left_topline),
                r_total,
            )
        } else {
            (
                self.right_row_map.line_to_row(self.right_cursor),
                self.right_row_map.line_to_row(self.right_topline),
                l_total,
            )
        };
        let screen_row = src_cur_row.saturating_sub(src_top_row);
        let mapped_row =
            scroll::map_line(&self.display_hunks, src_cur_row as f64, is_left, dst_max) as usize;
        let new_other_top_row = mapped_row.saturating_sub(screen_row).clamp(1, dst_max);
        if is_left {
            self.right_cursor = self
                .right_row_map
                .row_to_first_line(mapped_row.clamp(1, dst_max));
            self.right_topline = self.right_row_map.row_to_first_line(new_other_top_row);
        } else {
            self.left_cursor = self
                .left_row_map
                .row_to_first_line(mapped_row.clamp(1, dst_max));
            self.left_topline = self.left_row_map.row_to_first_line(new_other_top_row);
        }
    }

    /// Move the cursor inside the active diff pane by `delta` display rows
    /// (j = +1 down, k = -1 up), scrolling the viewport with `SCROLLOFF` and
    /// syncing the opposite pane when `scroll_lock` is enabled.
    fn move_diff_cursor(&mut self, delta: isize) {
        let is_left = self.active_side == DiffSide::Left;
        let rows = self.viewport_rows();
        let l_total = self.left_row_map.total_rows(self.left_lines.len()).max(1);
        let r_total = self.right_row_map.total_rows(self.right_lines.len()).max(1);
        let (cur_row, top_row, max_r) = if is_left {
            (
                self.left_row_map.line_to_row(self.left_cursor),
                self.left_row_map.line_to_row(self.left_topline),
                l_total,
            )
        } else {
            (
                self.right_row_map.line_to_row(self.right_cursor),
                self.right_row_map.line_to_row(self.right_topline),
                r_total,
            )
        };

        let next_cur_row = (cur_row as isize + delta).clamp(1, max_r as isize) as usize;
        let eff_off = SCROLLOFF.min(rows / 2);
        let mut next_top_row = top_row;
        if next_cur_row < next_top_row + eff_off {
            next_top_row = next_cur_row.saturating_sub(eff_off).max(1);
        } else if next_cur_row + eff_off >= next_top_row + rows {
            let max_top = max_r.saturating_sub(rows.saturating_sub(1)).max(1);
            next_top_row = (next_cur_row + eff_off + 1)
                .saturating_sub(rows)
                .clamp(1, max_top);
        }

        let top_changed = next_top_row != top_row;
        if is_left {
            self.left_cursor = self.left_row_map.row_to_first_line(next_cur_row);
            self.left_topline = self.left_row_map.row_to_first_line(next_top_row);
        } else {
            self.right_cursor = self.right_row_map.row_to_first_line(next_cur_row);
            self.right_topline = self.right_row_map.row_to_first_line(next_top_row);
        }

        if self.scroll_lock {
            let other_max = if is_left { r_total } else { l_total };
            let mapped_cur_row =
                scroll::map_line(&self.display_hunks, next_cur_row as f64, is_left, other_max)
                    as usize;
            if is_left {
                self.right_cursor = self
                    .right_row_map
                    .row_to_first_line(mapped_cur_row.clamp(1, other_max));
            } else {
                self.left_cursor = self
                    .left_row_map
                    .row_to_first_line(mapped_cur_row.clamp(1, other_max));
            }
            if top_changed {
                let delta_other = scroll::locked_delta(
                    &self.display_hunks,
                    top_row,
                    next_top_row,
                    is_left,
                    other_max,
                );
                if is_left {
                    let old_other_row = self.right_row_map.line_to_row(self.right_topline);
                    let new_other_row =
                        (old_other_row as isize + delta_other).clamp(1, other_max as isize) as usize;
                    self.right_topline = self.right_row_map.row_to_first_line(new_other_row);
                } else {
                    let old_other_row = self.left_row_map.line_to_row(self.left_topline);
                    let new_other_row =
                        (old_other_row as isize + delta_other).clamp(1, other_max as isize) as usize;
                    self.left_topline = self.left_row_map.row_to_first_line(new_other_row);
                }
            }
        }

        self.update_active_hunk_from_cursor();
    }

    /// Scroll a diff viewport directly in display-row space (used by mouse wheel,
    /// `Ctrl-d`/`Ctrl-u`, `PageDown`/`PageUp`, and panel `J`/`K`).
    fn scroll_side(&mut self, delta: isize, is_left: bool) {
        let rows = self.viewport_rows();
        let l_total = self.left_row_map.total_rows(self.left_lines.len()).max(1);
        let r_total = self.right_row_map.total_rows(self.right_lines.len()).max(1);
        let (primary_row, other_row, primary_max, other_max) = if is_left {
            (
                self.left_row_map.line_to_row(self.left_topline),
                self.right_row_map.line_to_row(self.right_topline),
                l_total,
                r_total,
            )
        } else {
            (
                self.right_row_map.line_to_row(self.right_topline),
                self.left_row_map.line_to_row(self.left_topline),
                r_total,
                l_total,
            )
        };
        let next_row = (primary_row as isize + delta).clamp(1, primary_max as isize) as usize;
        let actual_delta = next_row as isize - primary_row as isize;
        let next_other_row = if self.scroll_lock {
            let delta_other =
                scroll::locked_delta(&self.display_hunks, primary_row, next_row, is_left, other_max);
            (other_row as isize + delta_other).clamp(1, other_max as isize) as usize
        } else {
            other_row
        };

        if is_left {
            let cur_row = self.left_row_map.line_to_row(self.left_cursor);
            let next_cur_row = (cur_row as isize + actual_delta).clamp(
                next_row as isize,
                (next_row + rows.saturating_sub(1)).min(primary_max) as isize,
            ) as usize;
            self.left_topline = self.left_row_map.row_to_first_line(next_row);
            self.left_cursor = self.left_row_map.row_to_first_line(next_cur_row);
            self.right_topline = self.right_row_map.row_to_first_line(next_other_row);
            if self.scroll_lock {
                let mapped_row =
                    scroll::map_line(&self.display_hunks, next_cur_row as f64, true, other_max)
                        as usize;
                self.right_cursor = self
                    .right_row_map
                    .row_to_first_line(mapped_row.clamp(1, other_max));
            }
        } else {
            let cur_row = self.right_row_map.line_to_row(self.right_cursor);
            let next_cur_row = (cur_row as isize + actual_delta).clamp(
                next_row as isize,
                (next_row + rows.saturating_sub(1)).min(primary_max) as isize,
            ) as usize;
            self.right_topline = self.right_row_map.row_to_first_line(next_row);
            self.right_cursor = self.right_row_map.row_to_first_line(next_cur_row);
            self.left_topline = self.left_row_map.row_to_first_line(next_other_row);
            if self.scroll_lock {
                let mapped_row =
                    scroll::map_line(&self.display_hunks, next_cur_row as f64, false, other_max)
                        as usize;
                self.left_cursor = self
                    .left_row_map
                    .row_to_first_line(mapped_row.clamp(1, other_max));
            }
        }
        self.update_active_hunk_from_cursor();
    }

    fn update_active_hunk_from_cursor(&mut self) {
        // User scrolled or moved cursor manually: detach from last hunk-jump anchor
        // so the next ]c/[c steps cleanly from the cursor position without skipping!
        self.chunk_anchor = None;
        if self.hunks.is_empty() {
            return;
        }
        let is_left = self.active_side == DiffSide::Left || self.right_lines.is_empty();
        let cur = if is_left {
            self.left_cursor
        } else {
            self.right_cursor
        };
        // Only highlight a hunk as active when the cursor actually enters it.
        for h in &self.hunks {
            let side = if is_left { h.left } else { h.right };
            if side.count > 0 && cur >= side.start && cur < side.start + side.count {
                self.current_hunk = h.index;
                return;
            }
            if side.count == 0 && cur == side.start.max(1) {
                self.current_hunk = h.index;
                return;
            }
        }
    }

    fn toggle_stage(&mut self) {
        let Some(ref repo) = self.repo else {
            self.status_msg = "Not in a repository".to_string();
            return;
        };
        let Some(entry) = self.entries.get(self.selected_file).cloned() else {
            return;
        };

        if self.focus == Focus::Sidebar || self.hunks.is_empty() {
            if matches!(repo.kind, VcsKind::Git | VcsKind::Jj) {
                match repo.toggle_stage_file_undoable(&entry) {
                    Ok((msg, undo)) => {
                        self.undo_stack.push(undo);
                        self.status_msg = msg;
                        self.refresh_preserving_view();
                    }
                    Err(e) => self.status_msg = format!("stage error: {e}"),
                }
            } else {
                match repo.toggle_stage_file(&entry) {
                    Ok(msg) => {
                        self.status_msg = msg;
                        self.refresh_all();
                    }
                    Err(e) => self.status_msg = format!("stage error: {e}"),
                }
            }
        } else if let Some(hunk_idx) = self.current_hunk.checked_sub(1) {
            let Some(hunk) = self.hunks.get(hunk_idx).cloned() else {
                return;
            };
            let is_hunk_staged = matches!(self.scope, DiffScope::Staged)
                || self.hunk_stage_states.get(hunk_idx).copied() == Some(HunkStageState::Staged);
            match repo.stage_hunk_undoable(&entry, &hunk, is_hunk_staged, DiffOptions::default()) {
                Ok((msg, undo)) => {
                    self.undo_stack.push(undo);
                    self.status_msg = msg;
                    self.refresh_preserving_view();
                }
                Err(e) => self.status_msg = format!("hunk stage error: {e}"),
            }
        }
    }

    fn apply_left_hunk(&mut self) {
        if self.structured_active || self.hex_active {
            self.status_msg = if self.hex_active {
                "Binary hex view is read-only".to_string()
            } else {
                "Structured view is read-only — press x for raw editable diff".to_string()
            };
            return;
        }
        let standalone_editable = self.editable_right
            && (matches!(self.scope, DiffScope::Files { .. }) || self.folder_child_active);
        if self.scope.is_read_only() && !standalone_editable {
            self.status_msg = "Read-only review: cannot apply hunk".to_string();
            return;
        }
        let Some(ref loaded) = self.loaded else { return };
        let Some(ref path) = loaded.editable_path else {
            self.status_msg = "No editable working-tree file".to_string();
            return;
        };
        let Some(hunk) = self.hunks.get(self.current_hunk.saturating_sub(1)).cloned() else {
            return;
        };
        let result = if let Some(ref repo) = self.repo {
            repo.apply_left_hunk_undoable(path, &hunk, &self.left_lines, &loaded.right_text)
        } else {
            let label = path.to_string_lossy().into_owned();
            let desc = format!("Applied left hunk #{} to {label}", hunk.index);
            diffbandit_vcs::apply_left_hunks_standalone(
                path,
                &label,
                &[&hunk],
                &self.left_lines,
                &loaded.right_text,
                desc,
            )
        };
        match result {
            Ok((msg, undo)) => {
                self.undo_stack.push(undo);
                self.status_msg = msg;
                self.refresh_preserving_view();
            }
            Err(e) => self.status_msg = format!("apply error: {e}"),
        }
    }

    /// Editable diffs (`jj split`, `jj squash -i`, `diffbandit edit`, or working
    /// tree): apply the left side to every OTHER hunk in one undo step, keeping
    /// only the active hunk.
    fn apply_left_other_hunks(&mut self) {
        if self.structured_active || self.hex_active {
            self.status_msg = "Cannot apply hunks in read-only view".to_string();
            return;
        }
        let standalone_editable = self.editable_right
            && (matches!(self.scope, DiffScope::Files { .. }) || self.folder_child_active);
        if self.scope.is_read_only() && !standalone_editable {
            self.status_msg = "Read-only review: cannot apply hunks".to_string();
            return;
        }
        let Some(ref loaded) = self.loaded else { return };
        let Some(ref path) = loaded.editable_path else {
            self.status_msg = "No editable working-tree file".to_string();
            return;
        };
        let keep_idx = self.current_hunk.saturating_sub(1);
        if keep_idx >= self.hunks.len() {
            return;
        }
        let others: Vec<&Hunk> = self
            .hunks
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != keep_idx)
            .map(|(_, h)| h)
            .collect();
        if others.is_empty() {
            self.status_msg = "Only one hunk in this file".to_string();
            return;
        }
        let label = if let Some(ref repo) = self.repo {
            path.strip_prefix(&repo.root)
                .unwrap_or(path)
                .to_string_lossy()
                .into_owned()
        } else {
            path.to_string_lossy().into_owned()
        };
        let desc = format!(
            "Kept hunk #{}, applied left to {} other hunk(s) in {label}",
            keep_idx + 1,
            others.len()
        );
        match diffbandit_vcs::apply_left_hunks_standalone(
            path,
            &label,
            &others,
            &self.left_lines,
            &loaded.right_text,
            desc,
        ) {
            Ok((msg, undo)) => {
                self.undo_stack.push(undo);
                self.status_msg = msg;
                self.refresh_preserving_view();
            }
            Err(e) => self.status_msg = format!("apply error: {e}"),
        }
    }

    fn toggle_ignore_whitespace(&mut self) {
        self.ignore_whitespace = !self.ignore_whitespace;
        self.diff_cache.clear();
        self.status_msg = if self.ignore_whitespace {
            "Whitespace: IGNORED (gzw to restore)".to_string()
        } else {
            "Whitespace: SIGNIFICANT (gzw to ignore)".to_string()
        };
        if self.merge_view.is_none() {
            self.load_selected_file(true);
        }
    }

    fn step_commit_review(&mut self, delta: isize) {
        if self.commits.is_empty() {
            self.status_msg = "No commit list loaded (open Log with L first)".to_string();
            return;
        }
        let cur_idx = match &self.scope {
            DiffScope::Commit(rev) => self
                .commits
                .iter()
                .position(|c| c.hash == *rev || c.short_hash == *rev)
                .unwrap_or(self.selected_commit),
            _ => {
                self.status_msg = "Commit walking (]r/[r) is active during commit review".to_string();
                return;
            }
        };
        let next = cur_idx as isize + delta;
        if next < 0 || (next as usize) >= self.commits.len() {
            self.status_msg = if delta > 0 {
                "Reached oldest commit in log".to_string()
            } else {
                "Reached newest commit in log".to_string()
            };
            return;
        }
        let next_idx = next as usize;
        self.selected_commit = next_idx;
        let commit = self.commits[next_idx].clone();
        let prev_file = self.entries.get(self.selected_file).map(|e| e.path.clone());
        self.scope = DiffScope::Commit(commit.hash.clone());
        self.diff_cache.clear();
        if let Some(ref repo) = self.repo {
            match repo.list_entries(&self.scope) {
                Ok(list) => self.entries = list,
                Err(err) => {
                    self.status_msg = format!("error: {err}");
                    return;
                }
            }
        }
        if let Some(prev) = prev_file {
            if let Some(pos) = self.entries.iter().position(|e| e.path == prev) {
                self.selected_file = pos;
            } else {
                self.selected_file = 0;
            }
        } else {
            self.selected_file = 0;
        }
        self.rebuild_panel_rows(false);
        self.load_selected_file(false);
        self.status_msg = format!("Commit {} — {}", commit.short_hash, commit.subject);
    }

    fn open_folder_child(&mut self) {
        let Some(ref mut fv) = self.folder_view else {
            return;
        };
        let Some(row) = fv.selected_row().cloned() else {
            return;
        };
        if row.kind == diffbandit_diff::FolderEntryKind::Directory {
            fv.toggle_expand();
            return;
        }
        let left_path = fv.left_root.join(&row.rel);
        let right_path = fv.right_root.join(&row.rel);
        self.scope = DiffScope::Files {
            left: left_path,
            right: right_path.clone(),
        };
        self.entries = vec![FileEntry {
            path: row.rel.clone(),
            old_path: None,
            status: diffbandit_vcs::FileStatus::Modified,
            stage: diffbandit_vcs::StageState::ReadOnly,
        }];
        self.selected_file = 0;
        self.folder_child_active = true;
        self.sidebar_open = false;
        self.focus = Focus::Diff;
        self.diff_cache.clear();
        self.load_selected_file(false);
        if self.editable_right {
            if let Some(ref mut loaded) = self.loaded {
                loaded.editable_path = Some(right_path);
            }
        }
        self.status_msg = format!("Folder item: {} (q to return to folder)", row.rel);
    }

    fn close_folder_child(&mut self) {
        if !self.folder_child_active {
            return;
        }
        self.clear_2way_kitty();
        self.image_view.clear();
        self.folder_child_active = false;
        if let Some(ref mut fv) = self.folder_view {
            self.scope = DiffScope::Folder {
                left: fv.left_root.clone(),
                right: fv.right_root.clone(),
                editable: fv.editable_right,
            };
            if fv.editable_right {
                let _ = fv.refresh();
            }
            self.status_msg = format!(
                "Folder diff: {} difference(s) ({})",
                fv.diff_file_count(),
                fv.filter.label()
            );
        }
        self.invalidate_gfx();
    }

    fn handle_folder_view_key(&mut self, key: KeyEvent) {
        if self.filter_bar.active {
            match key.code {
                KeyCode::Esc => {
                    self.filter_bar.active = false;
                    self.filter_bar.query.clear();
                    if let Some(ref mut fv) = self.folder_view {
                        fv.fuzzy.clear();
                        fv.rebuild_visible();
                    }
                }
                KeyCode::Enter => {
                    self.filter_bar.active = false;
                }
                KeyCode::Backspace => {
                    self.filter_bar.query.pop();
                    if let Some(ref mut fv) = self.folder_view {
                        fv.fuzzy = self.filter_bar.query.clone();
                        fv.rebuild_visible();
                    }
                }
                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.filter_bar.query.push(c);
                    if let Some(ref mut fv) = self.folder_view {
                        fv.fuzzy = self.filter_bar.query.clone();
                        fv.rebuild_visible();
                    }
                }
                _ => {}
            }
            return;
        }

        if !self.pending_keys.is_empty() {
            if key.code == KeyCode::Esc {
                self.pending_keys.clear();
                return;
            }
            if let KeyCode::Char(ch) = key.code {
                let mut seq = std::mem::take(&mut self.pending_keys);
                seq.push(ch);
                match seq.as_str() {
                    "]c" => {
                        if let Some(ref mut fv) = self.folder_view {
                            if let Some(rel) = fv.goto_diff(1) {
                                self.status_msg = format!("Next diff: {rel}");
                            } else {
                                self.status_msg = "No next folder difference".to_string();
                            }
                        }
                        return;
                    }
                    "[c" => {
                        if let Some(ref mut fv) = self.folder_view {
                            if let Some(rel) = fv.goto_diff(-1) {
                                self.status_msg = format!("Prev diff: {rel}");
                            } else {
                                self.status_msg = "No previous folder difference".to_string();
                            }
                        }
                        return;
                    }
                    "za" => {
                        if let Some(ref mut fv) = self.folder_view {
                            fv.toggle_expand();
                        }
                        return;
                    }
                    "zR" => {
                        if let Some(ref mut fv) = self.folder_view {
                            fv.expand_all();
                        }
                        return;
                    }
                    "zM" => {
                        if let Some(ref mut fv) = self.folder_view {
                            fv.collapse_all();
                        }
                        return;
                    }
                    "gg" => {
                        if let Some(ref mut fv) = self.folder_view {
                            fv.selected = 0;
                            fv.selected_rel = fv.selected_row().map(|r| r.rel.clone());
                        }
                        return;
                    }
                    "g?" => {
                        self.show_help = true;
                        return;
                    }
                    "<<" => {
                        if let Some(ref mut fv) = self.folder_view {
                            match fv.take_left() {
                                Ok(msg) => self.status_msg = msg,
                                Err(err) => self.status_msg = err,
                            }
                        }
                        return;
                    }
                    _ => return,
                }
            }
            self.pending_keys.clear();
            return;
        }

        match key.code {
            KeyCode::Char('q') => self.should_quit = true,
            KeyCode::Char('?') => self.show_help = true,
            KeyCode::Char('j') | KeyCode::Down => {
                if let Some(ref mut fv) = self.folder_view {
                    fv.move_selection(1);
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if let Some(ref mut fv) = self.folder_view {
                    fv.move_selection(-1);
                }
            }
            KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                if let Some(ref mut fv) = self.folder_view {
                    fv.move_selection(12);
                }
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                if let Some(ref mut fv) = self.folder_view {
                    fv.move_selection(-12);
                }
            }
            KeyCode::Char('G') => {
                if let Some(ref mut fv) = self.folder_view {
                    let last = fv.visible_indices.len().saturating_sub(1);
                    fv.selected = last;
                    fv.selected_rel = fv.selected_row().map(|r| r.rel.clone());
                }
            }
            KeyCode::Enter | KeyCode::Char('o') => {
                self.open_folder_child();
            }
            KeyCode::Char(' ') => {
                if let Some(ref mut fv) = self.folder_view {
                    fv.toggle_expand();
                }
            }
            KeyCode::Char('s') => {
                if let Some(ref mut fv) = self.folder_view {
                    let label = fv.cycle_filter();
                    self.status_msg = format!("Folder filter: {label}");
                }
            }
            KeyCode::Char('/') => {
                self.filter_bar.active = true;
                self.filter_bar.query = self
                    .folder_view
                    .as_ref()
                    .map(|fv| fv.fuzzy.clone())
                    .unwrap_or_default();
            }
            KeyCode::Esc => {
                if let Some(ref mut fv) = self.folder_view {
                    if !fv.fuzzy.is_empty() {
                        fv.fuzzy.clear();
                        fv.rebuild_visible();
                        self.status_msg = "Cleared folder filter".to_string();
                    }
                }
            }
            KeyCode::Char('R') => {
                if let Some(ref mut fv) = self.folder_view {
                    match fv.refresh() {
                        Ok(()) => self.status_msg = "Refreshed folder comparison".to_string(),
                        Err(e) => self.status_msg = format!("refresh error: {e}"),
                    }
                }
            }
            KeyCode::Char('u') if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                if let Some(ref mut fv) = self.folder_view {
                    match fv.undo_take() {
                        Ok(msg) => self.status_msg = msg,
                        Err(err) => self.status_msg = err,
                    }
                }
            }
            KeyCode::Char(c @ (']' | '[' | 'z' | 'g' | '<')) => {
                self.pending_keys.clear();
                self.pending_keys.push(c);
            }
            _ => {}
        }
    }

    fn refresh_preserving_view(&mut self) {
        self.diff_cache.clear();
        let prev_path = self.entries.get(self.selected_file).map(|e| e.path.clone());
        if let Some(ref mut repo) = self.repo {
            repo.refresh_branch();
            self.repo_summary = repo.summary();
            self.in_progress_op = repo.in_progress_operation();
            if let Ok(list) = repo.list_entries(&self.scope) {
                self.entries = list;
            }
        }
        let same_file = if let Some(prev) = prev_path {
            if let Some(idx) = self.entries.iter().position(|e| e.path == prev) {
                self.selected_file = idx;
                true
            } else {
                self.selected_file = self.selected_file.min(self.entries.len().saturating_sub(1));
                false
            }
        } else {
            false
        };
        self.rebuild_panel_rows(true);
        self.load_selected_file(same_file);
    }

    fn perform_undo(&mut self) {
        if let Some(ref repo) = self.repo {
            if let Some(entry) = self.undo_stack.pop() {
                match repo.apply_undo(&entry) {
                    Ok(msg) => {
                        self.status_msg = msg;
                        self.refresh_preserving_view();
                    }
                    Err(e) => {
                        self.status_msg = format!("undo error: {e}");
                    }
                }
                return;
            }
            if repo.is_jj() {
                match repo.jj_undo() {
                    Ok(msg) => {
                        self.status_msg = msg;
                        self.refresh_all();
                    }
                    Err(e) => self.status_msg = format!("jj undo error: {e}"),
                }
                return;
            }
            self.status_msg = "Nothing to undo".to_string();
            return;
        }
        if let Some(entry) = self.undo_stack.pop() {
            match diffbandit_vcs::apply_standalone_file_undo(&entry) {
                Ok(msg) => {
                    self.status_msg = msg;
                    self.refresh_preserving_view();
                }
                Err(e) => self.status_msg = format!("undo error: {e}"),
            }
            return;
        }
        self.status_msg = "Nothing to undo".to_string();
    }

    fn open_file_actions(&mut self) {
        if self.repo.is_none() || self.scope.is_read_only() {
            self.status_msg = "File actions are only available in a working-tree review".to_string();
            return;
        }
        let Some(entry) = self.entries.get(self.selected_file).cloned() else {
            self.status_msg = "No file selected".to_string();
            return;
        };

        let mut items = Vec::new();
        match entry.stage {
            StageState::Staged => items.push(FileActionItem {
                label: format!("Unstage {}", entry.path),
                kind: FileActionKind::ToggleStage,
            }),
            StageState::Unstaged | StageState::Partial | StageState::Untracked => {
                items.push(FileActionItem {
                    label: format!("Stage {}", entry.path),
                    kind: FileActionKind::ToggleStage,
                });
            }
            StageState::ReadOnly => {}
        }

        if entry.status == FileStatus::Untracked {
            items.push(FileActionItem {
                label: format!("Delete untracked file {}", entry.path),
                kind: FileActionKind::DeleteUntracked,
            });
            for pat in Repo::ignore_patterns_for(&entry.path) {
                items.push(FileActionItem {
                    label: format!("{} ({})", pat.label, pat.pattern),
                    kind: FileActionKind::Ignore(pat.pattern),
                });
            }
        } else if entry.stage != StageState::ReadOnly {
            items.push(FileActionItem {
                label: format!("Discard changes in {}", entry.path),
                kind: FileActionKind::Discard,
            });
        }

        if items.is_empty() {
            self.status_msg = format!("No file actions available for {}", entry.path);
            return;
        }
        self.file_actions_modal = FileActionsModal {
            open: true,
            target: Some(entry),
            items,
            selected: 0,
        };
    }

    fn execute_selected_file_action(&mut self) {
        let Some(entry) = self.file_actions_modal.target.clone() else {
            self.file_actions_modal.open = false;
            return;
        };
        let Some(item) = self
            .file_actions_modal
            .items
            .get(self.file_actions_modal.selected)
            .cloned()
        else {
            self.file_actions_modal.open = false;
            return;
        };
        self.file_actions_modal.open = false;
        self.invalidate_gfx();

        let Some(ref repo) = self.repo else {
            return;
        };
        let result = match item.kind {
            FileActionKind::ToggleStage => {
                if matches!(repo.kind, VcsKind::Git | VcsKind::Jj) {
                    repo.toggle_stage_file_undoable(&entry).map(|(m, u)| (m, Some(u)))
                } else {
                    repo.toggle_stage_file(&entry).map(|m| (m, None))
                }
            }
            FileActionKind::Discard => repo.discard_file(&entry).map(|(m, u)| (m, Some(u))),
            FileActionKind::DeleteUntracked => {
                repo.delete_untracked(&entry).map(|(m, u)| (m, Some(u)))
            }
            FileActionKind::Ignore(pattern) => {
                repo.ignore_pattern(&pattern).map(|(m, u)| (m, Some(u)))
            }
        };
        match result {
            Ok((msg, undo)) => {
                if let Some(u) = undo {
                    self.undo_stack.push(u);
                }
                self.status_msg = msg;
                self.refresh_preserving_view();
            }
            Err(e) => {
                self.status_msg = format!("action error: {e}");
            }
        }
    }

    fn toggle_commit_amend(&mut self) {
        self.commit_modal.amend = !self.commit_modal.amend;
        if self.commit_modal.amend {
            if self.commit_modal.message.trim().is_empty() {
                self.commit_modal.draft_before_amend = Some(self.commit_modal.message.clone());
                if let Some(ref repo) = self.repo {
                    if let Ok(head_msg) = repo.head_commit_message() {
                        self.commit_modal.message =
                            head_msg.lines().next().unwrap_or("").to_string();
                    }
                }
            }
        } else if let Some(draft) = self.commit_modal.draft_before_amend.take() {
            self.commit_modal.message = draft;
        }
    }

    fn open_search(&mut self) {
        let mut origin = SearchOrigin {
            left_topline: self.left_topline,
            right_topline: self.right_topline,
            left_cursor: self.left_cursor,
            right_cursor: self.right_cursor,
            active_side_left: self.active_side == DiffSide::Left,
            fold_states: self.fold_unchanged.then(|| self.fold_states.clone()),
            ..Default::default()
        };
        if let Some(ref mv) = self.merge_view {
            origin.merge_local_topline = mv.local_topline;
            origin.merge_result_topline = mv.result_topline;
            origin.merge_remote_topline = mv.remote_topline;
            origin.merge_local_cursor = mv.local_cursor;
            origin.merge_result_cursor = mv.result_cursor;
            origin.merge_remote_cursor = mv.remote_cursor;
            origin.merge_pane_idx = match mv.active_pane {
                MergePane::Local => 0,
                MergePane::Result => 1,
                MergePane::Remote => 2,
            };
            origin.merge_fold_states = mv.fold_unchanged.then(|| mv.fold_states.clone());
        }
        self.search.origin = Some(origin);
        self.search.input_open = true;
        self.search.query.clear();
        self.search.matches.clear();
        self.search.nav_indices.clear();
        self.search.current_nav = None;
        self.pending_keys.clear();
        self.status_msg.clear();
    }

    fn update_search_matches(&mut self, jump_to_current: bool) {
        if let Some(ref mv) = self.merge_view {
            let (pref, anchor) = match mv.active_pane {
                MergePane::Local => (SearchPane::MergeLocal, mv.local_cursor),
                MergePane::Result => (SearchPane::MergeResult, mv.result_cursor),
                MergePane::Remote => (SearchPane::MergeRemote, mv.remote_cursor),
            };
            self.search.recompute(
                &[
                    (SearchPane::MergeLocal, &mv.doc.local_lines),
                    (SearchPane::MergeResult, &mv.doc.result_lines),
                    (SearchPane::MergeRemote, &mv.doc.remote_lines),
                ],
                pref,
                anchor,
            );
        } else {
            let (pref, anchor) = match self.active_side {
                DiffSide::Left => (SearchPane::Left, self.left_cursor),
                DiffSide::Right => (SearchPane::Right, self.right_cursor),
            };
            self.search.recompute(
                &[
                    (SearchPane::Left, &self.left_lines),
                    (SearchPane::Right, &self.right_lines),
                ],
                pref,
                anchor,
            );
        }
        if jump_to_current {
            if let Some(m) = self.search.current_match() {
                self.jump_to_search_match(m);
            }
        }
    }

    fn jump_to_search_match(&mut self, m: SearchMatch) {
        if let Some(ref mut mv) = self.merge_view {
            mv.jump_to_match(m);
            return;
        }
        let rows = self.viewport_rows();
        let scrolloff = SCROLLOFF.min(rows / 3);
        let lmax = self.left_lines.len().max(1);
        let rmax = self.right_lines.len().max(1);
        match m.pane {
            SearchPane::Left => {
                self.active_side = DiffSide::Left;
                let target = m.line.clamp(1, lmax);
                self.ensure_line_unfolded(true, target);
                self.left_cursor = target;
                let l_total = self.left_row_map.total_rows(lmax).max(1);
                let r_total = self.right_row_map.total_rows(rmax).max(1);
                let cur_row = self.left_row_map.line_to_row(self.left_cursor);
                let old_top_row = self.left_row_map.line_to_row(self.left_topline);
                let max_top_row = l_total.saturating_sub(rows.saturating_sub(1)).max(1);
                let mut new_top_row = old_top_row.clamp(1, max_top_row);
                if cur_row < new_top_row + scrolloff || cur_row + scrolloff >= new_top_row + rows {
                    new_top_row = cur_row.saturating_sub(rows / 3).clamp(1, max_top_row);
                }
                if new_top_row != old_top_row {
                    self.left_topline = self.left_row_map.row_to_first_line(new_top_row);
                    if self.scroll_lock {
                        let d = scroll::locked_delta(
                            &self.display_hunks,
                            old_top_row,
                            new_top_row,
                            true,
                            r_total,
                        );
                        let old_other_row = self.right_row_map.line_to_row(self.right_topline);
                        let new_other_row =
                            (old_other_row as isize + d).clamp(1, r_total as isize) as usize;
                        self.right_topline = self.right_row_map.row_to_first_line(new_other_row);
                    }
                }
                self.update_active_hunk_from_cursor();
            }
            _ => {
                self.active_side = DiffSide::Right;
                let target = m.line.clamp(1, rmax);
                self.ensure_line_unfolded(false, target);
                self.right_cursor = target;
                let l_total = self.left_row_map.total_rows(lmax).max(1);
                let r_total = self.right_row_map.total_rows(rmax).max(1);
                let cur_row = self.right_row_map.line_to_row(self.right_cursor);
                let old_top_row = self.right_row_map.line_to_row(self.right_topline);
                let max_top_row = r_total.saturating_sub(rows.saturating_sub(1)).max(1);
                let mut new_top_row = old_top_row.clamp(1, max_top_row);
                if cur_row < new_top_row + scrolloff || cur_row + scrolloff >= new_top_row + rows {
                    new_top_row = cur_row.saturating_sub(rows / 3).clamp(1, max_top_row);
                }
                if new_top_row != old_top_row {
                    self.right_topline = self.right_row_map.row_to_first_line(new_top_row);
                    if self.scroll_lock {
                        let d = scroll::locked_delta(
                            &self.display_hunks,
                            old_top_row,
                            new_top_row,
                            false,
                            l_total,
                        );
                        let old_other_row = self.left_row_map.line_to_row(self.left_topline);
                        let new_other_row =
                            (old_other_row as isize + d).clamp(1, l_total as isize) as usize;
                        self.left_topline = self.left_row_map.row_to_first_line(new_other_row);
                    }
                }
                self.update_active_hunk_from_cursor();
            }
        }
    }

    fn cancel_search(&mut self) {
        if let Some(origin) = self.search.origin.take() {
            if let Some(ref mut mv) = self.merge_view {
                if let Some(states) = origin.merge_fold_states {
                    mv.restore_fold_states(states);
                }
                mv.local_topline = origin.merge_local_topline.max(1);
                mv.result_topline = origin.merge_result_topline.max(1);
                mv.remote_topline = origin.merge_remote_topline.max(1);
                mv.local_cursor = origin.merge_local_cursor.max(1);
                mv.result_cursor = origin.merge_result_cursor.max(1);
                mv.remote_cursor = origin.merge_remote_cursor.max(1);
                mv.active_pane = match origin.merge_pane_idx {
                    0 => MergePane::Local,
                    2 => MergePane::Remote,
                    _ => MergePane::Result,
                };
            } else {
                if let Some(states) = origin.fold_states {
                    if self.fold_unchanged && states.len() == self.fold_states.len() {
                        self.fold_states = states;
                        self.rebuild_fold_projection();
                    }
                }
                self.left_topline = origin.left_topline.max(1);
                self.right_topline = origin.right_topline.max(1);
                self.left_cursor = origin.left_cursor.max(1);
                self.right_cursor = origin.right_cursor.max(1);
                self.active_side = if origin.active_side_left {
                    DiffSide::Left
                } else {
                    DiffSide::Right
                };
                self.clamp_cursors_and_toplines();
            }
        }
        self.search.clear();
        self.status_msg.clear();
    }

    fn search_step(&mut self, forward: bool) {
        if self.search.query.is_empty() {
            self.status_msg = "No active search (press / to search)".to_string();
            return;
        }
        let hit = if forward {
            self.search.step_next()
        } else {
            self.search.step_prev()
        };
        if let Some(m) = hit {
            self.jump_to_search_match(m);
            if let Some((cur, total)) = self.search.current_nav_1based() {
                self.status_msg = format!("Search '/{}': match {cur}/{total}", self.search.query);
            }
        } else {
            self.status_msg = format!("No matches for '/{}'", self.search.query);
        }
    }

    fn save_merge_result(&mut self) {
        let (unresolved, already_confirmed, text, resolved, rel_path, out_path) = {
            let Some(ref mv) = self.merge_view else {
                return;
            };
            (
                mv.doc.unresolved_count(),
                mv.confirm_save_unresolved,
                mv.doc.result_text(),
                mv.doc.is_resolved(),
                mv.path.clone(),
                mv.output_path.clone(),
            )
        };

        if unresolved > 0 && !already_confirmed {
            if let Some(ref mut mv) = self.merge_view {
                mv.confirm_save_unresolved = true;
            }
            self.status_msg = format!(
                "{unresolved} unresolved conflict(s) remain — press w again to save anyway"
            );
            return;
        }

        let is_repo_conflict = self.repo.is_some()
            && self
                .entries
                .get(self.selected_file)
                .is_some_and(|e| e.path == rel_path && e.status == FileStatus::Conflicted);

        if is_repo_conflict {
            if let Some(ref repo) = self.repo {
                match repo.save_resolved_conflict(&rel_path, &text, resolved) {
                    Ok(msg) => {
                        if let Some(ref mut mv) = self.merge_view {
                            mv.dirty = false;
                            mv.confirm_save_unresolved = false;
                        }
                        self.status_msg = msg;
                        if resolved {
                            self.clear_merge_view();
                            self.refresh_all();
                        }
                    }
                    Err(e) => {
                        self.status_msg = format!("save error: {e}");
                    }
                }
            }
        } else if let Some(out) = out_path {
            match std::fs::write(&out, &text) {
                Ok(()) => {
                    if let Some(ref mut mv) = self.merge_view {
                        mv.dirty = false;
                        mv.confirm_save_unresolved = false;
                    }
                    self.status_msg = format!("Saved merge result to {}", out.display());
                }
                Err(e) => {
                    self.status_msg = format!("save error: {e}");
                }
            }
        } else {
            self.status_msg = "No output path configured for merge result".to_string();
        }
    }

    fn trigger_editor(&mut self, nvim_diff: bool) {
        if let Some(ref mv) = self.merge_view {
            if !nvim_diff {
                if let Some(path) = mv.output_path.clone() {
                    self.pending_external = Some(ExternalAction::OpenEditor {
                        path,
                        line: mv.result_cursor.max(1),
                    });
                    return;
                }
            }
        }
        let line = if self.focus == Focus::Diff {
            self.right_cursor.max(1)
        } else {
            self.hunks
                .get(self.current_hunk.saturating_sub(1))
                .map_or(self.right_cursor.max(1), |h| h.right.start.max(1))
        };

        if nvim_diff {
            let root = self
                .repo
                .as_ref()
                .map(|r| r.root.clone())
                .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
            let file = self.entries.get(self.selected_file).map(|e| e.path.clone());
            self.pending_external = Some(ExternalAction::OpenNvimDiff {
                root,
                scope: self.scope.clone(),
                file,
                line,
                fold_context: self.fold_unchanged.then_some(self.fold_context),
            });
            return;
        }

        if let Some(path) = self.loaded.as_ref().and_then(|l| l.editable_path.clone()) {
            self.pending_external = Some(ExternalAction::OpenEditor { path, line });
        } else {
            self.status_msg = "Current diff has no editable file on disk".to_string();
        }
    }

    /// Returns `true` for key events the TUI should ignore without clearing
    /// status messages or re-rendering (key releases, and Cmd/Super/Hyper/Meta
    /// combos reported under the Kitty keyboard protocol).
    pub fn should_ignore_key(key: KeyEvent) -> bool {
        key.kind == KeyEventKind::Release
            || key
                .modifiers
                .intersects(KeyModifiers::SUPER | KeyModifiers::HYPER | KeyModifiers::META)
    }

    pub fn handle_key(&mut self, mut key: KeyEvent) {
        if Self::should_ignore_key(key) {
            return;
        }
        // The keyboard protocol reports these apart from the keys they have always stood for.
        if key.modifiers == KeyModifiers::CONTROL {
            let alias = match key.code {
                KeyCode::Char('[') => Some(KeyCode::Esc),
                KeyCode::Char('i') => Some(KeyCode::Tab),
                KeyCode::Char('m') => Some(KeyCode::Enter),
                _ => None,
            };
            if let Some(code) = alias {
                key = KeyEvent::from(code);
            }
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.should_quit = true;
            return;
        }

        // Incremental in-diff search bar captures input while open.
        if self.search.input_open {
            match key.code {
                KeyCode::Esc => {
                    self.cancel_search();
                }
                KeyCode::Enter => {
                    self.search.input_open = false;
                    self.search.origin = None;
                    if let Some((cur, total)) = self.search.current_nav_1based() {
                        self.status_msg =
                            format!("Search '/{}': match {cur}/{total}", self.search.query);
                    } else if !self.search.query.is_empty() {
                        self.status_msg = format!("No matches for '/{}'", self.search.query);
                    }
                }
                KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.search.query.clear();
                    self.update_search_matches(false);
                }
                KeyCode::Backspace => {
                    self.search.query.pop();
                    self.update_search_matches(true);
                }
                KeyCode::Char(ch) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.search.query.push(ch);
                    self.update_search_matches(true);
                }
                _ => {}
            }
            return;
        }

        // Live fuzzy filter bar captures input while open (Log, Branches, Stashes, Files).
        if self.filter_bar.active {
            match key.code {
                KeyCode::Esc => {
                    self.clear_active_filter();
                }
                KeyCode::Enter => {
                    self.filter_bar.active = false;
                }
                KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.filter_bar.query.clear();
                    self.apply_active_filter();
                }
                KeyCode::Backspace => {
                    self.filter_bar.query.pop();
                    self.apply_active_filter();
                }
                KeyCode::Char(ch) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.filter_bar.query.push(ch);
                    self.apply_active_filter();
                }
                _ => {}
            }
            return;
        }

        // Generic text prompt modal (New Branch / New Stash) captures all input while open.
        if self.prompt_modal.open {
            match key.code {
                KeyCode::Esc => {
                    self.prompt_modal.open = false;
                    self.prompt_modal.input.clear();
                    self.prompt_modal.kind = None;
                    self.invalidate_gfx();
                }
                KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    if let Some(PromptKind::NewStash { include_untracked }) =
                        self.prompt_modal.kind.as_mut()
                    {
                        *include_untracked = !*include_untracked;
                    }
                }
                KeyCode::Enter => {
                    self.submit_prompt_modal();
                }
                KeyCode::Backspace => {
                    self.prompt_modal.input.pop();
                }
                KeyCode::Char(ch) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.prompt_modal.input.push(ch);
                }
                _ => {}
            }
            return;
        }

        // Commit modal captures all input while open.
        if self.commit_modal.open {
            match key.code {
                KeyCode::Esc => {
                    self.commit_modal.open = false;
                    self.invalidate_gfx();
                }
                KeyCode::Char('a') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.toggle_commit_amend();
                }
                KeyCode::Enter => {
                    let msg = self.commit_modal.message.clone();
                    let amend = self.commit_modal.amend;
                    if let Some(ref repo) = self.repo {
                        match repo.commit(&msg, amend) {
                            Ok(summary) => {
                                self.commit_modal.open = false;
                                self.commit_modal.message.clear();
                                self.commit_modal.draft_before_amend = None;
                                self.commit_modal.amend = false;
                                self.status_msg = summary;
                                self.refresh_all();
                            }
                            Err(e) => self.status_msg = format!("commit failed: {e}"),
                        }
                    }
                }
                KeyCode::Backspace => {
                    self.commit_modal.message.pop();
                }
                KeyCode::Char(ch) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.commit_modal.message.push(ch);
                }
                _ => {}
            }
            return;
        }

        // Generic IDE Choice Modal (cherry-pick, revert, safe reset, rebase confirm, abort confirm).
        if self.choice_modal.open {
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => {
                    self.choice_modal.open = false;
                    self.invalidate_gfx();
                }
                KeyCode::Char('j') | KeyCode::Down => {
                    if !self.choice_modal.items.is_empty() {
                        self.choice_modal.selected = (self.choice_modal.selected + 1)
                            .min(self.choice_modal.items.len() - 1);
                    }
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    self.choice_modal.selected = self.choice_modal.selected.saturating_sub(1);
                }
                KeyCode::Enter => {
                    self.execute_selected_choice();
                }
                KeyCode::Char(d @ '1'..='9') => {
                    let idx = (d as usize) - ('1' as usize);
                    if idx < self.choice_modal.items.len() {
                        self.choice_modal.selected = idx;
                        self.execute_selected_choice();
                    }
                }
                _ => {}
            }
            return;
        }

        // File actions modal captures input while open.
        if self.file_actions_modal.open {
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => {
                    self.file_actions_modal.open = false;
                    self.invalidate_gfx();
                }
                KeyCode::Char('j') | KeyCode::Down => {
                    if !self.file_actions_modal.items.is_empty() {
                        self.file_actions_modal.selected = (self.file_actions_modal.selected + 1)
                            .min(self.file_actions_modal.items.len() - 1);
                    }
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    self.file_actions_modal.selected =
                        self.file_actions_modal.selected.saturating_sub(1);
                }
                KeyCode::Enter => {
                    self.execute_selected_file_action();
                }
                KeyCode::Char(d @ '1'..='9') => {
                    let idx = (d as usize) - ('1' as usize);
                    if idx < self.file_actions_modal.items.len() {
                        self.file_actions_modal.selected = idx;
                        self.execute_selected_file_action();
                    }
                }
                _ => {}
            }
            return;
        }

        if self.show_help {
            if matches!(key.code, KeyCode::Esc | KeyCode::Char('?' | 'q')) {
                self.show_help = false;
                self.invalidate_gfx();
            }
            return;
        }

        if self.pr_review.as_ref().is_some_and(|p| p.modal.is_some()) {
            self.handle_pr_modal_key(key);
            return;
        }

        if self.local_review.modal.is_some() {
            self.handle_local_review_modal_key(key);
            return;
        }

        if self.rebase_view.is_some() {
            self.handle_rebase_view_key(key);
            return;
        }

        // Full-width Folder Comparison handles its own keys when not drilled into a file.
        if self.folder_view.is_some() && !self.folder_child_active {
            self.handle_folder_view_key(key);
            return;
        }

        // Full-width Commit Graph & Commit Detail view handles its own keys.
        if self.sidebar_tab == SidebarTab::Log {
            self.handle_log_view_key(key);
            return;
        }
        // Full-width Branches & Origin/Divergence workspace handles its own keys.
        if self.sidebar_tab == SidebarTab::Branches {
            self.handle_branches_view_key(key);
            return;
        }
        // Full-width Stashes / jj Ops workspace handles its own keys.
        if self.sidebar_tab == SidebarTab::Stashes {
            self.handle_stashes_view_key(key);
            return;
        }
        // Full-width Git Reflog Time Machine handles its own keys.
        if self.sidebar_tab == SidebarTab::Reflog {
            self.handle_reflog_view_key(key);
            return;
        }
        // Full-width GitHub Pull Request Browser (`gh`) handles its own keys.
        if self.sidebar_tab == SidebarTab::Prs {
            self.handle_pr_view_key(key);
            return;
        }

        // Clear pending boundary confirmation on any unrelated key.
        if !matches!(key.code, KeyCode::Char(']' | '[' | 'c')) {
            self.pending_file_boundary = None;
        }
        if !matches!(key.code, KeyCode::Char('d' | 'D')) {
            self.pending_confirm = None;
        }

        // Handle pending multi-key sequences (`]c`, `[c`, `]f`, `[f`, `]d`, `[d`, `]s`,
        // `gg`, `gf`, `g?`, `gzp`, `gzk`, `>>`, `cc`, `<C-w>h/l/w`).
        if !self.pending_keys.is_empty() {
            if key.code == KeyCode::Esc {
                self.pending_keys.clear();
                return;
            }
            if let KeyCode::Char(ch) = key.code {
                let mut seq = std::mem::take(&mut self.pending_keys);
                seq.push(ch);
                match seq.as_str() {
                    "]c" => {
                        if let Some(ref mut mv) = self.merge_view {
                            self.status_msg = mv.next_conflict();
                        } else {
                            self.next_hunk();
                        }
                        return;
                    }
                    "[c" => {
                        if let Some(ref mut mv) = self.merge_view {
                            self.status_msg = mv.prev_conflict();
                        } else {
                            self.prev_hunk();
                        }
                        return;
                    }
                    "]f" => {
                        self.next_file();
                        return;
                    }
                    "[f" => {
                        self.prev_file();
                        return;
                    }
                    "]r" => {
                        self.step_commit_review(1);
                        return;
                    }
                    "[r" => {
                        self.step_commit_review(-1);
                        return;
                    }
                    "]d" => {
                        if let Some(ref mut mv) = self.merge_view {
                            mv.align_bottom();
                        } else {
                            self.align_bottom();
                        }
                        return;
                    }
                    "[d" => {
                        if let Some(ref mut mv) = self.merge_view {
                            mv.align_top();
                        } else {
                            self.align_top();
                        }
                        return;
                    }
                    "]s" => {
                        self.snap_other_pane();
                        return;
                    }
                    "]t" => {
                        if self.pr_review.is_some() {
                            self.jump_pr_thread(true);
                        } else {
                            self.jump_local_comment(true);
                        }
                        return;
                    }
                    "[t" => {
                        if self.pr_review.is_some() {
                            self.jump_pr_thread(false);
                        } else {
                            self.jump_local_comment(false);
                        }
                        return;
                    }
                    "]m" if self.pr_review.is_some() => {
                        self.step_pr_commit_scope(1);
                        return;
                    }
                    "[m" if self.pr_review.is_some() => {
                        self.step_pr_commit_scope(-1);
                        return;
                    }
                    "gx" if self.pr_review.is_some() => {
                        self.open_current_pr_in_browser();
                        return;
                    }
                    "gt" => {
                        self.toggle_panel_view();
                        return;
                    }
                    "gzs" => {
                        self.scroll_lock = !self.scroll_lock;
                        self.status_msg = if self.scroll_lock {
                            "Scroll lock: ON".to_string()
                        } else {
                            "Scroll lock: OFF".to_string()
                        };
                        return;
                    }
                    "gg" => {
                        if self.focus == Focus::Sidebar {
                            match self.sidebar_tab {
                                SidebarTab::Files => {
                                    if let Some(first) =
                                        panel_tree::first_selectable_row(&self.panel_rows)
                                    {
                                        self.select_panel_row(first);
                                    }
                                }
                                SidebarTab::Log => self.select_commit(0),
                                SidebarTab::Branches => self.select_branch(0),
                                SidebarTab::Stashes => self.select_stash(0),
                                SidebarTab::Reflog | SidebarTab::Prs => {}
                            }
                        } else if let Some(ref mut mv) = self.merge_view {
                            mv.align_top();
                        } else {
                            self.align_top();
                        }
                        return;
                    }
                    "za" => {
                        if self.focus == Focus::Sidebar && self.sidebar_tab == SidebarTab::Files {
                            self.toggle_dir_under_cursor();
                        } else if self.focus == Focus::Diff {
                            self.apply_fold_action(FoldAction::Toggle);
                        }
                        return;
                    }
                    "zo" | "zO" => {
                        if self.focus == Focus::Diff {
                            self.apply_fold_action(FoldAction::Open);
                        }
                        return;
                    }
                    "zc" | "zC" => {
                        if self.focus == Focus::Diff {
                            self.apply_fold_action(FoldAction::Close);
                        }
                        return;
                    }
                    "zR" => {
                        if self.focus == Focus::Diff {
                            self.apply_fold_action(FoldAction::OpenAll);
                        }
                        return;
                    }
                    "zM" => {
                        if self.focus == Focus::Diff {
                            self.apply_fold_action(FoldAction::CloseAll);
                        }
                        return;
                    }
                    "gf" => {
                        self.trigger_editor(false);
                        return;
                    }
                    "g?" => {
                        self.show_help = true;
                        return;
                    }
                    "gl" => {
                        let from_sidebar = self.focus == Focus::Sidebar;
                        if let Some(ref mut mv) = self.merge_view {
                            self.status_msg = mv.accept_local(from_sidebar);
                        }
                        return;
                    }
                    "gr" => {
                        let from_sidebar = self.focus == Focus::Sidebar;
                        if let Some(ref mut mv) = self.merge_view {
                            self.status_msg = mv.accept_remote(from_sidebar);
                        }
                        return;
                    }
                    "gb" => {
                        if let Some(ref mut mv) = self.merge_view {
                            self.status_msg = mv.accept_both(true);
                        }
                        return;
                    }
                    "gB" => {
                        if let Some(ref mut mv) = self.merge_view {
                            self.status_msg = mv.accept_both(false);
                        }
                        return;
                    }
                    "gx" => {
                        if let Some(ref mut mv) = self.merge_view {
                            self.status_msg = mv.reset_active();
                        }
                        return;
                    }
                    "gm" => {
                        if let Some(ref mut mv) = self.merge_view {
                            self.status_msg = mv.resolve_all_simple();
                        } else {
                            self.jump_moved_peer();
                        }
                        return;
                    }
                    "gM" => {
                        if self.merge_view.is_none() {
                            self.toggle_align_moved();
                        }
                        return;
                    }
                    "gc" => {
                        if self.in_progress_op.is_some()
                            && (self.focus == Focus::Sidebar || self.merge_view.is_some())
                        {
                            self.run_operation_continue();
                        } else if self.pr_review.is_none() && self.merge_view.is_none() {
                            self.open_local_comment_composer(false);
                        } else {
                            self.run_operation_continue();
                        }
                        return;
                    }
                    "gs" => {
                        if let Some(ref mut mv) = self.merge_view {
                            if self.focus == Focus::Diff || self.in_progress_op.is_none() {
                                self.status_msg = mv.resolve_active_simple();
                                return;
                            }
                        }
                        if self.in_progress_op.is_some()
                            && (self.focus == Focus::Sidebar || self.merge_view.is_some())
                        {
                            self.run_operation_skip();
                        } else if self.pr_review.is_none() && self.merge_view.is_none() {
                            self.open_local_comment_composer(true);
                        } else {
                            self.run_operation_skip();
                        }
                        return;
                    }
                    "gR" => {
                        if self.pr_review.is_none() && self.merge_view.is_none() {
                            self.open_local_export_modal();
                        }
                        return;
                    }
                    "gy" => {
                        if let Some(ref pr) = self.pr_review {
                            let text = format_staged_pr_review(
                                pr.number(),
                                &pr.staged,
                                ReviewExportFormat::Markdown,
                            );
                            let count = pr.staged.comments.len();
                            if text.trim().is_empty() {
                                self.status_msg = "No staged PR comments to copy".to_string();
                            } else {
                                match self.copy_text_to_clipboard(&text) {
                                    Ok(method) => {
                                        self.status_msg = format!(
                                            "Copied {count} staged PR comment{} to clipboard ({method})",
                                            if count == 1 { "" } else { "s" }
                                        );
                                    }
                                    Err(err) => {
                                        self.status_msg = format!("clipboard error: {err}");
                                    }
                                }
                            }
                        } else if self.merge_view.is_none() {
                            self.quick_copy_local_review();
                        }
                        return;
                    }
                    "gS" => {
                        if let Some(ref mut mv) = self.merge_view {
                            self.status_msg = mv.resolve_all_simple();
                        }
                        return;
                    }
                    "g>" => {
                        if self.merge_view.is_none() {
                            self.apply_left_other_hunks();
                        }
                        return;
                    }
                    "ga" => {
                        self.prompt_operation_abort();
                        return;
                    }
                    "gz" => {
                        self.pending_keys = seq;
                        return;
                    }
                    "gzp" => {
                        self.sidebar_open = !self.sidebar_open;
                        if !self.sidebar_open {
                            self.focus = Focus::Diff;
                        }
                        self.invalidate_gfx();
                        return;
                    }
                    "gzk" => {
                        self.use_kitty = !self.use_kitty;
                        if !self.use_kitty {
                            self.ensure_hex_loaded();
                        }
                        self.status_msg = if self.use_kitty {
                            "Renderer: Kitty Graphics bezier ribbons + pixel minimap".to_string()
                        } else {
                            "Renderer: Unicode cell fallback".to_string()
                        };
                        self.invalidate_gfx();
                        return;
                    }
                    "gzf" => {
                        self.toggle_fold_unchanged();
                        return;
                    }
                    "gzm" => {
                        self.toggle_moved_blocks();
                        return;
                    }
                    "gzw" => {
                        self.toggle_ignore_whitespace();
                        return;
                    }
                    "gzt" => {
                        self.toggle_transparent_bg();
                        return;
                    }
                    "gzh" => {
                        if let Some(ref mut mv) = self.merge_view {
                            self.status_msg = mv.toggle_local_pane();
                        }
                        return;
                    }
                    "gzl" => {
                        if let Some(ref mut mv) = self.merge_view {
                            self.status_msg = mv.toggle_remote_pane();
                        }
                        return;
                    }
                    "gza" => {
                        if let Some(ref mut mv) = self.merge_view {
                            self.status_msg = mv.show_all_panes();
                        }
                        return;
                    }
                    ">>" => {
                        let from_sidebar = self.focus == Focus::Sidebar;
                        if let Some(ref mut mv) = self.merge_view {
                            self.status_msg = mv.accept_local(from_sidebar);
                        } else {
                            self.apply_left_hunk();
                        }
                        return;
                    }
                    "<<" => {
                        let from_sidebar = self.focus == Focus::Sidebar;
                        if let Some(ref mut mv) = self.merge_view {
                            self.status_msg = mv.accept_remote(from_sidebar);
                        }
                        return;
                    }
                    "cc" => {
                        if self.repo.is_some() {
                            self.commit_modal.open = true;
                        }
                        return;
                    }
                    "\x17h" => {
                        if let Some(ref mut mv) = self.merge_view {
                            if self.focus == Focus::Diff {
                                match mv.active_pane {
                                    MergePane::Remote => mv.active_pane = MergePane::Result,
                                    MergePane::Result => mv.active_pane = MergePane::Local,
                                    MergePane::Local if self.sidebar_open => {
                                        self.focus = Focus::Sidebar;
                                    }
                                    MergePane::Local => {}
                                }
                            }
                        } else if self.focus == Focus::Diff && self.active_side == DiffSide::Right {
                            self.active_side = DiffSide::Left;
                        } else if self.sidebar_open {
                            self.focus = Focus::Sidebar;
                        }
                        return;
                    }
                    "\x17l" => {
                        if let Some(ref mut mv) = self.merge_view {
                            if self.focus == Focus::Sidebar {
                                self.focus = Focus::Diff;
                                mv.active_pane = MergePane::Local;
                            } else {
                                mv.active_pane = match mv.active_pane {
                                    MergePane::Local => MergePane::Result,
                                    MergePane::Result | MergePane::Remote => MergePane::Remote,
                                };
                            }
                        } else if self.focus == Focus::Sidebar {
                            self.focus = Focus::Diff;
                            self.active_side = DiffSide::Left;
                        } else {
                            self.active_side = DiffSide::Right;
                        }
                        return;
                    }
                    "\x17w" => {
                        if let Some(ref mut mv) = self.merge_view {
                            if self.focus == Focus::Sidebar {
                                self.focus = Focus::Diff;
                                mv.active_pane = MergePane::Local;
                            } else {
                                mv.active_pane = match mv.active_pane {
                                    MergePane::Local => MergePane::Result,
                                    MergePane::Result => MergePane::Remote,
                                    MergePane::Remote => MergePane::Local,
                                };
                            }
                        } else if self.focus == Focus::Sidebar {
                            self.focus = Focus::Diff;
                        } else {
                            self.active_side = match self.active_side {
                                DiffSide::Left => DiffSide::Right,
                                DiffSide::Right => DiffSide::Left,
                            };
                        }
                        return;
                    }
                    _ => return,
                }
            }
            self.pending_keys.clear();
        }

        // Ctrl-w window prefix (matches Vim/Neovim pane switching)
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('w') {
            self.pending_keys.push('\x17');
            return;
        }

        // Tab-local actions for Branches & Stashes when Sidebar is focused
        // (handled before global prefixes like `c` / `n` so branch/stash keys feel crisp).
        if self.focus == Focus::Sidebar {
            match self.sidebar_tab {
                SidebarTab::Branches => match key.code {
                    KeyCode::Char('n') => {
                        self.prompt_modal = PromptModal {
                            open: true,
                            kind: Some(PromptKind::NewBranch),
                            input: String::new(),
                        };
                        return;
                    }
                    KeyCode::Char('m') => {
                        self.merge_selected_branch();
                        return;
                    }
                    KeyCode::Char('d') => {
                        self.delete_selected_branch(false);
                        return;
                    }
                    KeyCode::Char('D') => {
                        self.delete_selected_branch(true);
                        return;
                    }
                    KeyCode::Char('c') => {
                        if let Some(br) = self.branches.get(self.selected_branch).cloned() {
                            self.select_branch(self.selected_branch);
                            self.sidebar_tab = SidebarTab::Files;
                            self.status_msg = format!("Comparing HEAD...{}", br.name);
                        }
                        return;
                    }
                    _ => {}
                },
                SidebarTab::Stashes => match key.code {
                    KeyCode::Char('a') => {
                        self.apply_or_pop_selected_stash(false);
                        return;
                    }
                    KeyCode::Char('p') => {
                        self.apply_or_pop_selected_stash(true);
                        return;
                    }
                    KeyCode::Char('d') => {
                        self.drop_selected_stash();
                        return;
                    }
                    KeyCode::Char('n') | KeyCode::Char('Z') => {
                        self.prompt_modal = PromptModal {
                            open: true,
                            kind: Some(PromptKind::NewStash {
                                include_untracked: false,
                            }),
                            input: String::new(),
                        };
                        return;
                    }
                    _ => {}
                },
                _ => {}
            }
        }

        // PR Review Mode dedicated actions (intercepted before normal VCS keys so
        // `c`, `s`, `v`, `V`, `m`, `S`, `T`, `P`, `X`, `H`, `Esc`, `q` feel native).
        if self.pr_review.is_some() {
            match key.code {
                KeyCode::Esc => {
                    if !self.search.query.is_empty() {
                        self.search.clear();
                        self.status_msg.clear();
                        return;
                    }
                    if !self.file_filter.trim().is_empty() {
                        self.clear_active_filter();
                        return;
                    }
                    if self.pr_review.as_ref().is_some_and(|p| p.visual_anchor.is_some()) {
                        if let Some(ref mut pr) = self.pr_review {
                            pr.visual_anchor = None;
                        }
                        self.status_msg = "Cancelled visual line selection".to_string();
                        return;
                    }
                    if self.pr_review.as_ref().is_some_and(|p| p.staged.has_unsent_work()) {
                        if let Some(ref mut pr) = self.pr_review {
                            pr.modal = Some(PrModal::ConfirmExit { quit_app: false });
                        }
                        self.invalidate_gfx();
                        return;
                    }
                    if self.return_tab.is_some() {
                        self.return_to_previous_view();
                        return;
                    }
                }
                KeyCode::Char('q') => {
                    if self.pr_review.as_ref().is_some_and(|p| p.staged.has_unsent_work()) {
                        if let Some(ref mut pr) = self.pr_review {
                            pr.modal = Some(PrModal::ConfirmExit { quit_app: true });
                        }
                        self.invalidate_gfx();
                        return;
                    }
                    self.should_quit = true;
                    return;
                }
                KeyCode::Char('v') => {
                    self.toggle_pr_file_viewed(false);
                    return;
                }
                KeyCode::Char('V') => {
                    if self.focus == Focus::Sidebar {
                        self.toggle_pr_file_viewed(true);
                    } else if self.cursor_is_on_closed_fold() {
                        self.status_msg =
                            "Expand folded lines (Enter / za) before starting a visual selection"
                                .to_string();
                    } else {
                        let side = self.active_pr_side();
                        let line = self.active_pr_cursor_line();
                        if let Some(ref mut pr) = self.pr_review {
                            if pr.visual_anchor.is_some() {
                                pr.visual_anchor = None;
                                self.status_msg = "Visual line selection OFF".to_string();
                            } else {
                                pr.visual_anchor = Some((side, line));
                                self.status_msg = format!(
                                    "Visual selection started at L{line} ({}) — move j/k, then c:comment or s:suggest",
                                    side.short_label()
                                );
                            }
                        }
                    }
                    return;
                }
                KeyCode::Char('m') => {
                    self.cycle_pr_diff_scope();
                    return;
                }
                KeyCode::Char('c') => {
                    self.open_pr_comment_composer(false);
                    return;
                }
                KeyCode::Char('s') if self.focus == Focus::Diff => {
                    self.open_pr_comment_composer(true);
                    return;
                }
                KeyCode::Enter if self.focus == Focus::Diff => {
                    if self.cursor_is_on_closed_fold() {
                        self.apply_fold_action(FoldAction::Open);
                        return;
                    }
                    if !self.open_pr_thread_drawer_at_cursor() {
                        self.status_msg = "No thread on this line — press c to stage a comment or s for a suggestion".to_string();
                    }
                    return;
                }
                KeyCode::Char('K') if self.focus == Focus::Diff => {
                    if self.open_pr_thread_drawer_at_cursor() {
                        return;
                    }
                }
                KeyCode::Char('T') => {
                    if let Some(ref mut pr) = self.pr_review {
                        let default_filter = if pr.details.unresolved_thread_count() > 0 {
                            InboxFilter::Unresolved
                        } else if !pr.staged.comments.is_empty() {
                            InboxFilter::Staged
                        } else {
                            InboxFilter::All
                        };
                        pr.modal = Some(PrModal::ThreadInbox {
                            filter: default_filter,
                            selected: 0,
                            scroll: 0,
                        });
                    }
                    self.invalidate_gfx();
                    return;
                }
                KeyCode::Char('P') => {
                    if let Some(ref mut pr) = self.pr_review {
                        pr.modal = Some(PrModal::Overview { scroll: 0 });
                    }
                    self.invalidate_gfx();
                    return;
                }
                KeyCode::Char('X') => {
                    if let Some(ref mut pr) = self.pr_review {
                        pr.modal = Some(PrModal::Checks {
                            selected: 0,
                            scroll: 0,
                            viewing_log: None,
                        });
                    }
                    self.invalidate_gfx();
                    return;
                }
                KeyCode::Char('S') => {
                    if let Some(ref mut pr) = self.pr_review {
                        pr.modal = Some(PrModal::SubmitReview {
                            focus: SubmitFocus::Summary,
                            selected_staged: 0,
                            staged_scroll: 0,
                        });
                    }
                    self.invalidate_gfx();
                    return;
                }
                KeyCode::Char('H') => {
                    if let Some(ref mut pr) = self.pr_review {
                        pr.hide_resolved_threads = !pr.hide_resolved_threads;
                        self.status_msg = if pr.hide_resolved_threads {
                            "Resolved threads hidden inline".to_string()
                        } else {
                            "Showing all threads inline".to_string()
                        };
                    }
                    if self.fold_unchanged {
                        self.recompute_folds(true, true);
                    }
                    return;
                }
                KeyCode::Char('u')
                    if self.focus == Focus::Sidebar
                        && !key.modifiers.contains(KeyModifiers::CONTROL) =>
                {
                    if let Some(ref mut pr) = self.pr_review {
                        pr.filter_unviewed_only = !pr.filter_unviewed_only;
                        let on = pr.filter_unviewed_only;
                        self.rebuild_panel_rows(true);
                        self.status_msg = if on {
                            "Sidebar filter: Unviewed files only (u to toggle)".to_string()
                        } else {
                            "Sidebar filter: All PR files".to_string()
                        };
                    }
                    return;
                }
                KeyCode::Char('t') if self.focus == Focus::Sidebar => {
                    if let Some(ref mut pr) = self.pr_review {
                        pr.filter_threads_only = !pr.filter_threads_only;
                        let on = pr.filter_threads_only;
                        self.rebuild_panel_rows(true);
                        self.status_msg = if on {
                            "Sidebar filter: Files with threads/staged comments only (t to toggle)"
                                .to_string()
                        } else {
                            "Sidebar filter: All PR files".to_string()
                        };
                    }
                    return;
                }
                KeyCode::Char('R') => {
                    self.refresh_active_pr_review();
                    return;
                }
                _ => {}
            }
        }

        if self.use_kitty
            && self.merge_view.is_none()
            && self.sidebar_tab == SidebarTab::Files
            && (self.image_view.active || self.image_view.has_images())
        {
            if let Some(msg) = self
                .image_view
                .handle_key(key, self.focus == Focus::Sidebar)
            {
                if !self.image_view.active {
                    let del = kitty::delete(ID_IMAGE_DIFF);
                    if self.in_tmux {
                        self.pending_kitty_deletes
                            .push_str(&kitty::wrap_tmux_passthrough(&del));
                    } else {
                        self.pending_kitty_deletes.push_str(&del);
                    }
                    self.image_view.placed_grid = None;
                    self.ensure_hex_loaded();
                }
                self.status_msg = msg;
                return;
            }
        }

        match key.code {
            KeyCode::Esc
                if self.pr_review.is_none() && self.local_review.visual_anchor.is_some() =>
            {
                self.local_review.visual_anchor = None;
                self.status_msg = "Visual line selection cleared".to_string();
            }
            KeyCode::Char('c')
                if self.pr_review.is_none()
                    && self.merge_view.is_none()
                    && self.local_review.visual_anchor.is_some() =>
            {
                self.open_local_comment_composer(false);
            }
            KeyCode::Char('s')
                if self.pr_review.is_none()
                    && self.merge_view.is_none()
                    && self.local_review.visual_anchor.is_some() =>
            {
                self.open_local_comment_composer(true);
            }
            KeyCode::Char('V')
                if self.pr_review.is_none()
                    && self.merge_view.is_none()
                    && self.focus == Focus::Diff
                    && self.sidebar_tab == SidebarTab::Files =>
            {
                if self.cursor_is_on_closed_fold() {
                    self.status_msg =
                        "Expand folded lines (Enter / za) before starting a visual selection"
                            .to_string();
                } else {
                    let side = self.active_pr_side();
                    let line = self.active_pr_cursor_line();
                    if self.local_review.visual_anchor.is_some() {
                        self.local_review.visual_anchor = None;
                        self.status_msg = "Visual line selection OFF".to_string();
                    } else {
                        self.local_review.visual_anchor = Some((side, line));
                        self.status_msg = format!(
                            "Visual selection started at L{line} ({}) — move j/k, then c/gc:comment or s/gs:suggest",
                            if side == PrDiffSide::Left { "OLD" } else { "NEW" }
                        );
                    }
                }
            }
            KeyCode::Char('T')
                if self.pr_review.is_none()
                    && self.merge_view.is_none()
                    && self.sidebar_tab == SidebarTab::Files =>
            {
                self.open_local_comment_inbox();
            }
            KeyCode::Char('q') => {
                if self.folder_child_active {
                    self.close_folder_child();
                } else if self.local_review.has_unexported_work() {
                    self.local_review.modal = Some(LocalReviewModal::ConfirmExit { quit_app: true });
                    self.invalidate_gfx();
                } else {
                    self.should_quit = true;
                }
            }
            KeyCode::Char('?') => self.show_help = true,
            KeyCode::Char('x')
                if self.merge_view.is_none()
                    && self.sidebar_tab == SidebarTab::Files
                    && !self.image_view.has_images()
                    && self.structured_available =>
            {
                self.toggle_structured_view();
            }
            KeyCode::Char('/') => {
                if self.focus == Focus::Sidebar && self.sidebar_tab == SidebarTab::Files {
                    self.open_filter_bar();
                } else {
                    self.open_search();
                }
            }
            KeyCode::Char('n') => self.search_step(true),
            KeyCode::Char('N') => self.search_step(false),
            KeyCode::Esc if !self.search.query.is_empty() => {
                self.search.clear();
                self.status_msg.clear();
            }
            KeyCode::Esc if !self.file_filter.trim().is_empty() => {
                self.clear_active_filter();
            }
            KeyCode::Esc | KeyCode::Backspace if self.return_tab.is_some() => {
                self.return_to_previous_view();
            }
            KeyCode::Char(p @ (']' | '[' | 'g' | '>' | '<' | 'c' | 'z')) => {
                self.pending_keys.push(p);
            }
            KeyCode::Char('w') if self.merge_view.is_some() => {
                self.save_merge_result();
            }
            KeyCode::Char('s')
                if key.modifiers.contains(KeyModifiers::CONTROL) && self.merge_view.is_some() =>
            {
                self.save_merge_result();
            }
            KeyCode::Char('r')
                if key.modifiers.contains(KeyModifiers::CONTROL) && self.merge_view.is_some() =>
            {
                if let Some(ref mut mv) = self.merge_view {
                    self.status_msg = mv.redo();
                }
            }
            KeyCode::Char('t') if self.focus == Focus::Sidebar && self.sidebar_tab == SidebarTab::Files => {
                self.toggle_panel_view();
            }
            KeyCode::Tab => {
                if self.sidebar_open {
                    self.focus = match self.focus {
                        Focus::Sidebar => Focus::Diff,
                        Focus::Diff => Focus::Sidebar,
                    };
                } else {
                    self.active_side = match self.active_side {
                        DiffSide::Left => DiffSide::Right,
                        DiffSide::Right => DiffSide::Left,
                    };
                }
            }
            KeyCode::Char('C') => {
                if self.repo.is_some() {
                    self.sidebar_open = true;
                    self.sidebar_tab = SidebarTab::Files;
                    self.focus = Focus::Sidebar;
                    self.invalidate_gfx();
                }
            }
            KeyCode::Char('L') | KeyCode::Char('2') => {
                self.open_log_view();
            }
            KeyCode::Char('1') => {
                self.return_tab = None;
                self.sidebar_open = true;
                self.sidebar_tab = SidebarTab::Files;
                self.scope = self.base_scope.clone();
                self.refresh_all();
            }
            KeyCode::Char('3') | KeyCode::Char('B') => {
                self.open_branches_tab();
            }
            KeyCode::Char('4') | KeyCode::Char('S') => {
                self.open_stashes_tab();
            }
            KeyCode::Char('6') => {
                self.open_prs_tab();
            }
            KeyCode::Char('O') if self.repo.is_some() => {
                self.open_time_machine();
            }
            KeyCode::Char('Z') if self.repo.is_some() => {
                self.prompt_modal = PromptModal {
                    open: true,
                    kind: Some(PromptKind::NewStash {
                        include_untracked: false,
                    }),
                    input: String::new(),
                };
            }
            KeyCode::Char('f') if self.focus == Focus::Sidebar && self.repo.is_some() => {
                self.run_remote_sync("fetch");
            }
            KeyCode::Char('p')
                if self.focus == Focus::Sidebar
                    && self.sidebar_tab != SidebarTab::Stashes
                    && self.repo.is_some() =>
            {
                self.run_remote_sync("pull");
            }
            KeyCode::Char('P') if self.focus == Focus::Sidebar && self.repo.is_some() => {
                self.run_remote_sync("push");
            }
            KeyCode::Char('s') => {
                self.scroll_lock = !self.scroll_lock;
                self.status_msg = if self.scroll_lock {
                    "Scroll lock: ON".to_string()
                } else {
                    "Scroll lock: OFF (scroll left/right independently to see bezier curves stretch)"
                        .to_string()
                };
            }
            KeyCode::Char('R') => {
                self.refresh_all();
                self.status_msg = "Refreshed repository".to_string();
            }
            KeyCode::Char(' ') => self.toggle_stage(),
            KeyCode::Char('u') if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                if let Some(ref mut mv) = self.merge_view {
                    if let Some(msg) = mv.undo() {
                        self.status_msg = msg;
                        return;
                    }
                    if self.focus == Focus::Diff || self.undo_stack.is_empty() {
                        self.status_msg = "Nothing to undo in merge".to_string();
                        return;
                    }
                }
                self.perform_undo();
            }
            KeyCode::Char('a') if self.focus == Focus::Sidebar && self.sidebar_tab == SidebarTab::Files => {
                self.open_file_actions();
            }
            KeyCode::Char('E') => self.trigger_editor(true),
            // Navigation: matches diffbandit.nvim!
            // - In panel: j/k move file/commit selection; J/K scroll previewed diff half a page!
            // - In diff:  j/k move cursor line down/up (scrolling with scrolloff); Ctrl-d/u half-page!
            KeyCode::Char('j') | KeyCode::Down => match self.focus {
                Focus::Sidebar => self.sidebar_move(1),
                Focus::Diff => {
                    if let Some(ref mut mv) = self.merge_view {
                        mv.move_cursor(1);
                    } else {
                        self.move_diff_cursor(1);
                    }
                }
            },
            KeyCode::Char('k') | KeyCode::Up => match self.focus {
                Focus::Sidebar => self.sidebar_move(-1),
                Focus::Diff => {
                    if let Some(ref mut mv) = self.merge_view {
                        mv.move_cursor(-1);
                    } else {
                        self.move_diff_cursor(-1);
                    }
                }
            },
            KeyCode::Char('J') => {
                if let Some(ref mut mv) = self.merge_view {
                    let half = (mv.viewport_rows() / 2).max(1) as isize;
                    mv.scroll(half);
                } else {
                    let half = (self.viewport_rows() / 2).max(1) as isize;
                    let is_left = self.active_side == DiffSide::Left;
                    self.scroll_side(half, is_left);
                }
            }
            KeyCode::Char('K') => {
                if let Some(ref mut mv) = self.merge_view {
                    let half = (mv.viewport_rows() / 2).max(1) as isize;
                    mv.scroll(-half);
                } else {
                    let half = (self.viewport_rows() / 2).max(1) as isize;
                    let is_left = self.active_side == DiffSide::Left;
                    self.scroll_side(-half, is_left);
                }
            }
            KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                if let Some(ref mut mv) = self.merge_view {
                    let half = (mv.viewport_rows() / 2).max(1) as isize;
                    mv.scroll(half);
                } else {
                    let half = (self.viewport_rows() / 2).max(1) as isize;
                    let is_left = self.active_side == DiffSide::Left;
                    self.scroll_side(half, is_left);
                }
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                if let Some(ref mut mv) = self.merge_view {
                    let half = (mv.viewport_rows() / 2).max(1) as isize;
                    mv.scroll(-half);
                } else {
                    let half = (self.viewport_rows() / 2).max(1) as isize;
                    let is_left = self.active_side == DiffSide::Left;
                    self.scroll_side(-half, is_left);
                }
            }
            KeyCode::PageDown => {
                if let Some(ref mut mv) = self.merge_view {
                    let page = mv.viewport_rows().saturating_sub(2).max(1) as isize;
                    mv.scroll(page);
                } else {
                    let page = self.viewport_rows().saturating_sub(2).max(1) as isize;
                    let is_left = self.active_side == DiffSide::Left;
                    self.scroll_side(page, is_left);
                }
            }
            KeyCode::PageUp => {
                if let Some(ref mut mv) = self.merge_view {
                    let page = mv.viewport_rows().saturating_sub(2).max(1) as isize;
                    mv.scroll(-page);
                } else {
                    let page = self.viewport_rows().saturating_sub(2).max(1) as isize;
                    let is_left = self.active_side == DiffSide::Left;
                    self.scroll_side(-page, is_left);
                }
            }
            KeyCode::Char('h') | KeyCode::Left => {
                if self.focus == Focus::Sidebar
                    && self.sidebar_tab == SidebarTab::Files
                    && self.panel_view == PanelViewMode::Tree
                {
                    match self.panel_rows.get(self.selected_row) {
                        Some(PanelRow::Dir { collapsed: false, .. }) => {
                            self.toggle_dir_at_row(self.selected_row);
                        }
                        _ => {
                            if let Some(parent) =
                                panel_tree::parent_dir_row(&self.panel_rows, self.selected_row)
                            {
                                self.selected_row = parent;
                            }
                        }
                    }
                } else if let Some(ref mut mv) = self.merge_view {
                    mv.hscroll = mv.hscroll.saturating_sub(4);
                } else {
                    self.hscroll = self.hscroll.saturating_sub(4);
                }
            }
            KeyCode::Char('l') | KeyCode::Right => {
                if self.focus == Focus::Sidebar && self.sidebar_tab == SidebarTab::Files {
                    match self.panel_rows.get(self.selected_row) {
                        Some(PanelRow::Dir { collapsed: true, .. }) => {
                            self.toggle_dir_at_row(self.selected_row);
                        }
                        Some(PanelRow::Dir { collapsed: false, .. }) => {
                            self.sidebar_move(1);
                        }
                        Some(PanelRow::File { .. }) => {
                            self.focus = Focus::Diff;
                        }
                        _ => {}
                    }
                } else if let Some(ref mut mv) = self.merge_view {
                    mv.hscroll += 4;
                } else {
                    self.hscroll += 4;
                }
            }
            KeyCode::Char('G') => {
                if self.focus == Focus::Sidebar {
                    match self.sidebar_tab {
                        SidebarTab::Files => {
                            if let Some(last) = panel_tree::last_selectable_row(&self.panel_rows) {
                                self.select_panel_row(last);
                            }
                        }
                        SidebarTab::Log => {
                            if !self.commits.is_empty() {
                                self.select_commit(self.commits.len() - 1);
                            }
                        }
                        SidebarTab::Branches => {
                            if !self.branches.is_empty() {
                                self.select_branch(self.branches.len() - 1);
                            }
                        }
                        SidebarTab::Stashes => {
                            if !self.stashes.is_empty() {
                                self.select_stash(self.stashes.len() - 1);
                            }
                        }
                        SidebarTab::Reflog | SidebarTab::Prs => {}
                    }
                } else if let Some(ref mut mv) = self.merge_view {
                    mv.align_bottom();
                } else {
                    self.align_bottom();
                }
            }
            KeyCode::Enter if self.focus == Focus::Diff => {
                if self
                    .merge_view
                    .as_ref()
                    .is_some_and(MergeView::cursor_is_on_closed_fold)
                    || self.cursor_is_on_closed_fold()
                {
                    self.apply_fold_action(FoldAction::Open);
                } else if self.merge_view.is_none() && self.pr_review.is_none() {
                    self.open_local_comment_drawer_at_cursor();
                }
            }
            KeyCode::Enter if self.focus == Focus::Sidebar => match self.sidebar_tab {
                SidebarTab::Log => {
                    self.sidebar_tab = SidebarTab::Files;
                }
                SidebarTab::Branches => {
                    self.checkout_selected_branch();
                }
                SidebarTab::Stashes => {
                    if !self.stashes.is_empty() {
                        self.select_stash(self.selected_stash);
                        self.return_tab = Some(SidebarTab::Stashes);
                        self.sidebar_tab = SidebarTab::Files;
                    }
                }
                SidebarTab::Reflog | SidebarTab::Prs => {}
                SidebarTab::Files => {
                    if matches!(
                        self.panel_rows.get(self.selected_row),
                        Some(PanelRow::Dir { .. })
                    ) {
                        self.toggle_dir_at_row(self.selected_row);
                    } else {
                        self.focus = Focus::Diff;
                    }
                }
            },
            _ => {}
        }
    }

    fn handle_log_view_key(&mut self, key: KeyEvent) {
        if !self.pending_keys.is_empty() {
            if key.code == KeyCode::Esc {
                self.pending_keys.clear();
                return;
            }
            if let KeyCode::Char(ch) = key.code {
                let mut seq = std::mem::take(&mut self.pending_keys);
                seq.push(ch);
                match seq.as_str() {
                    "gg" => {
                        self.log_view.jump_top(self.repo.as_ref());
                        return;
                    }
                    "g?" => {
                        self.show_help = true;
                        return;
                    }
                    "gz" => {
                        self.pending_keys = seq;
                        return;
                    }
                    "gzk" => {
                        self.use_kitty = !self.use_kitty;
                        self.status_msg = if self.use_kitty {
                            "Renderer: Kitty Graphics bezier commit graph".to_string()
                        } else {
                            "Renderer: Unicode cell commit graph".to_string()
                        };
                        self.invalidate_gfx();
                        return;
                    }
                    "gzt" => {
                        self.toggle_transparent_bg();
                        return;
                    }
                    "\x17h" => {
                        self.log_view.focus = LogFocus::Commits;
                        return;
                    }
                    "\x17l" => {
                        self.log_view.focus = LogFocus::Details;
                        return;
                    }
                    "\x17w" => {
                        self.log_view.focus = match self.log_view.focus {
                            LogFocus::Commits => LogFocus::Details,
                            LogFocus::Details => LogFocus::Commits,
                        };
                        return;
                    }
                    _ => return,
                }
            }
            self.pending_keys.clear();
        }

        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('w') {
            self.pending_keys.push('\x17');
            return;
        }

        let vis_rows = (self.log_view.layout.table_rect.h as usize).max(12);
        match key.code {
            KeyCode::Char('q') => {
                if self.folder_child_active {
                    self.close_folder_child();
                } else {
                    self.should_quit = true;
                }
            }
            KeyCode::Char('?') => self.show_help = true,
            KeyCode::Char('x')
                if self.merge_view.is_none()
                    && self.sidebar_tab == SidebarTab::Files
                    && !self.image_view.has_images()
                    && self.structured_available =>
            {
                self.toggle_structured_view();
            }
            KeyCode::Char('/') => self.open_filter_bar(),
            KeyCode::Char('g') => self.pending_keys.push('g'),
            KeyCode::Char('j') | KeyCode::Down => {
                self.log_view.move_selection(1, self.repo.as_ref());
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.log_view.move_selection(-1, self.repo.as_ref());
            }
            KeyCode::Char('J') => {
                let half = (vis_rows / 2).max(1) as isize;
                self.log_view.move_selection(half, self.repo.as_ref());
            }
            KeyCode::Char('K') => {
                let half = (vis_rows / 2).max(1) as isize;
                self.log_view.move_selection(-half, self.repo.as_ref());
            }
            KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                let half = (vis_rows / 2).max(1) as isize;
                self.log_view.move_selection(half, self.repo.as_ref());
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                let half = (vis_rows / 2).max(1) as isize;
                self.log_view.move_selection(-half, self.repo.as_ref());
            }
            KeyCode::PageDown => {
                let page = vis_rows.saturating_sub(2).max(1) as isize;
                self.log_view.move_selection(page, self.repo.as_ref());
            }
            KeyCode::PageUp => {
                let page = vis_rows.saturating_sub(2).max(1) as isize;
                self.log_view.move_selection(-page, self.repo.as_ref());
            }
            KeyCode::Char('G') => {
                self.log_view.jump_bottom(self.repo.as_ref());
            }
            KeyCode::Tab => {
                self.log_view.focus = match self.log_view.focus {
                    LogFocus::Commits => LogFocus::Details,
                    LogFocus::Details => LogFocus::Commits,
                };
            }
            KeyCode::Char('h') | KeyCode::Left => {
                self.log_view.focus = LogFocus::Commits;
            }
            KeyCode::Char('l') | KeyCode::Right => {
                self.log_view.focus = LogFocus::Details;
            }
            KeyCode::Char('a') => {
                if let Some(ref repo) = self.repo {
                    self.status_msg = self.log_view.toggle_all_branches(repo);
                }
            }
            KeyCode::Char('i') => {
                if self.is_jj() {
                    self.open_jj_rebase_modal();
                } else {
                    self.open_rebase_from_selected_log_commit();
                }
            }
            KeyCode::Char('r') if self.is_jj() => {
                self.open_jj_rebase_modal();
            }
            KeyCode::Char('n') if self.is_jj() => {
                self.open_jj_new_modal();
            }
            KeyCode::Char('e') if self.is_jj() => {
                self.jj_edit_selected_log_commit();
            }
            KeyCode::Char('d') if self.is_jj() => {
                self.open_jj_describe_modal();
            }
            KeyCode::Char('s') if self.is_jj() => {
                self.open_jj_squash_modal();
            }
            KeyCode::Char('b') if self.is_jj() => {
                self.open_jj_bookmark_prompt();
            }
            KeyCode::Char(':') if self.is_jj() => {
                self.prompt_modal = PromptModal {
                    open: true,
                    kind: Some(PromptKind::JjRevset),
                    input: self.log_view.revset.clone().unwrap_or_default(),
                };
            }
            KeyCode::Char('u') if self.is_jj() => {
                self.run_jj_undo();
            }
            KeyCode::Char('y') => {
                if self.is_jj() {
                    self.open_jj_duplicate_modal();
                } else {
                    self.open_cherry_pick_modal();
                }
            }
            KeyCode::Char('v') => {
                if self.is_jj() {
                    self.open_jj_revert_modal();
                } else {
                    self.open_revert_modal();
                }
            }
            KeyCode::Char('X') | KeyCode::Char('D') => {
                if self.is_jj() {
                    self.open_jj_abandon_modal();
                } else if key.code == KeyCode::Char('X') {
                    self.open_reset_modal();
                }
            }
            KeyCode::Enter => {
                self.open_selected_log_commit_in_diff();
            }
            KeyCode::Esc if self.log_view.is_filtered() => {
                self.clear_active_filter();
            }
            KeyCode::Esc | KeyCode::Char('1') | KeyCode::Char('C') => {
                self.leave_log_view();
                self.sidebar_open = true;
                self.sidebar_tab = SidebarTab::Files;
                self.focus = Focus::Sidebar;
                self.scope = self.base_scope.clone();
                self.refresh_all();
            }
            KeyCode::Char('3') | KeyCode::Char('B') => {
                self.leave_log_view();
                self.open_branches_tab();
            }
            KeyCode::Char('4') | KeyCode::Char('S') => {
                self.leave_log_view();
                self.open_stashes_tab();
            }
            KeyCode::Char('O') if self.repo.is_some() => {
                self.leave_log_view();
                self.open_time_machine();
            }
            KeyCode::Char('6') => {
                self.leave_log_view();
                self.open_prs_tab();
            }
            KeyCode::Char('R') => {
                self.refresh_all();
                self.status_msg = "Refreshed commit graph".to_string();
            }
            KeyCode::Char('f') if self.repo.is_some() => {
                self.run_remote_sync("fetch");
            }
            KeyCode::Char('p') if self.repo.is_some() => {
                self.run_remote_sync("pull");
            }
            KeyCode::Char('P') if self.repo.is_some() => {
                self.run_remote_sync("push");
            }
            _ => {}
        }
    }

    fn handle_branches_view_key(&mut self, key: KeyEvent) {
        if !matches!(key.code, KeyCode::Char('d' | 'D')) {
            self.pending_confirm = None;
        }

        if !self.pending_keys.is_empty() {
            if key.code == KeyCode::Esc {
                self.pending_keys.clear();
                return;
            }
            if let KeyCode::Char(ch) = key.code {
                let mut seq = std::mem::take(&mut self.pending_keys);
                seq.push(ch);
                match seq.as_str() {
                    "gg" => {
                        self.branches_view.jump_top(self.repo.as_ref());
                        return;
                    }
                    "g?" => {
                        self.show_help = true;
                        return;
                    }
                    "gz" => {
                        self.pending_keys = seq;
                        return;
                    }
                    "gzk" => {
                        self.use_kitty = !self.use_kitty;
                        self.status_msg = if self.use_kitty {
                            "Renderer: Kitty Graphics bezier fork diagram".to_string()
                        } else {
                            "Renderer: Unicode cell fork diagram".to_string()
                        };
                        self.invalidate_gfx();
                        return;
                    }
                    "gzt" => {
                        self.toggle_transparent_bg();
                        return;
                    }
                    "\x17h" => {
                        self.branches_view.focus = BranchFocus::Branches;
                        return;
                    }
                    "\x17l" => {
                        self.branches_view.focus = BranchFocus::Files;
                        return;
                    }
                    "\x17w" => {
                        self.branches_view.focus = match self.branches_view.focus {
                            BranchFocus::Branches => BranchFocus::Files,
                            BranchFocus::Files => BranchFocus::Branches,
                        };
                        return;
                    }
                    _ => return,
                }
            }
            self.pending_keys.clear();
        }

        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('w') {
            self.pending_keys.push('\x17');
            return;
        }

        let vis_rows = (self.branches_view.layout.list_body.h as usize).max(10);
        match key.code {
            KeyCode::Char('q') => {
                if self.folder_child_active {
                    self.close_folder_child();
                } else {
                    self.should_quit = true;
                }
            }
            KeyCode::Char('?') => self.show_help = true,
            KeyCode::Char('x')
                if self.merge_view.is_none()
                    && self.sidebar_tab == SidebarTab::Files
                    && !self.image_view.has_images()
                    && self.structured_available =>
            {
                self.toggle_structured_view();
            }
            KeyCode::Char('/') => self.open_filter_bar(),
            KeyCode::Char('g') => self.pending_keys.push('g'),
            KeyCode::Char('j') | KeyCode::Down => {
                self.branches_view.move_selection(1, self.repo.as_ref());
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.branches_view.move_selection(-1, self.repo.as_ref());
            }
            KeyCode::Char('J') => {
                let half = (vis_rows / 2).max(1) as isize;
                self.branches_view.move_selection(half, self.repo.as_ref());
            }
            KeyCode::Char('K') => {
                let half = (vis_rows / 2).max(1) as isize;
                self.branches_view.move_selection(-half, self.repo.as_ref());
            }
            KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                let half = (vis_rows / 2).max(1) as isize;
                self.branches_view.move_selection(half, self.repo.as_ref());
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                let half = (vis_rows / 2).max(1) as isize;
                self.branches_view.move_selection(-half, self.repo.as_ref());
            }
            KeyCode::PageDown => {
                let page = vis_rows.saturating_sub(2).max(1) as isize;
                self.branches_view.move_selection(page, self.repo.as_ref());
            }
            KeyCode::PageUp => {
                let page = vis_rows.saturating_sub(2).max(1) as isize;
                self.branches_view.move_selection(-page, self.repo.as_ref());
            }
            KeyCode::Char('G') => {
                self.branches_view.jump_bottom(self.repo.as_ref());
            }
            KeyCode::Tab => {
                self.branches_view.focus = match self.branches_view.focus {
                    BranchFocus::Branches => BranchFocus::Files,
                    BranchFocus::Files => BranchFocus::Branches,
                };
            }
            KeyCode::Char('h') | KeyCode::Left => {
                self.branches_view.focus = BranchFocus::Branches;
            }
            KeyCode::Char('l') | KeyCode::Right => {
                self.branches_view.focus = BranchFocus::Files;
            }
            KeyCode::Enter => {
                let path = (self.branches_view.focus == BranchFocus::Files)
                    .then(|| self.branches_view.selected_file_path())
                    .flatten();
                self.compare_selected_branch_in_diff(path);
            }
            KeyCode::Char(' ') => {
                self.checkout_selected_branch();
            }
            KeyCode::Char('c') => {
                self.compare_selected_branch_in_diff(None);
            }
            KeyCode::Char('n') => {
                self.prompt_modal = PromptModal {
                    open: true,
                    kind: Some(PromptKind::NewBranch),
                    input: String::new(),
                };
            }
            KeyCode::Char('e') if self.is_jj() => {
                self.jj_edit_selected_bookmark();
            }
            KeyCode::Char('m') => {
                if self.is_jj() {
                    self.open_jj_bookmark_set_modal();
                } else {
                    self.merge_selected_branch();
                }
            }
            KeyCode::Char('M') if self.is_jj() => {
                self.merge_selected_branch();
            }
            KeyCode::Char('t') if self.is_jj() => {
                self.jj_track_selected_bookmark();
            }
            KeyCode::Char('u') if self.is_jj() => {
                self.run_jj_undo();
            }
            KeyCode::Char('r') => {
                if self.is_jj() {
                    self.open_jj_rebase_onto_bookmark_modal();
                } else {
                    self.open_rebase_onto_branch_modal();
                }
            }
            KeyCode::Char('d') => {
                self.delete_selected_branch(false);
            }
            KeyCode::Char('D') => {
                if self.is_jj() {
                    self.jj_forget_selected_bookmark();
                } else {
                    self.delete_selected_branch(true);
                }
            }
            KeyCode::Char('Z') if self.repo.is_some() && !self.is_jj() => {
                self.prompt_modal = PromptModal {
                    open: true,
                    kind: Some(PromptKind::NewStash {
                        include_untracked: false,
                    }),
                    input: String::new(),
                };
            }
            KeyCode::Char('f') if self.repo.is_some() => {
                self.run_remote_sync("fetch");
            }
            KeyCode::Char('p') if self.repo.is_some() => {
                self.run_remote_sync("pull");
            }
            KeyCode::Char('P') if self.repo.is_some() => {
                if self.is_jj() {
                    self.open_jj_push_bookmark_modal();
                } else {
                    self.run_remote_sync("push");
                }
            }
            KeyCode::Esc if self.branches_view.is_filtered() => {
                self.clear_active_filter();
            }
            KeyCode::Esc | KeyCode::Char('1') | KeyCode::Char('C') => {
                self.leave_branches_view();
                self.sidebar_open = true;
                self.sidebar_tab = SidebarTab::Files;
                self.focus = Focus::Sidebar;
                self.scope = self.base_scope.clone();
                self.refresh_all();
            }
            KeyCode::Char('2') | KeyCode::Char('L') => {
                self.open_log_view();
            }
            KeyCode::Char('4') | KeyCode::Char('S') => {
                self.leave_branches_view();
                self.open_stashes_tab();
            }
            KeyCode::Char('O') if self.repo.is_some() => {
                self.leave_branches_view();
                self.open_time_machine();
            }
            KeyCode::Char('6') => {
                self.leave_branches_view();
                self.open_prs_tab();
            }
            KeyCode::Char('R') => {
                self.refresh_all();
                self.status_msg = "Refreshed branches".to_string();
            }
            _ => {}
        }
    }

    fn handle_stashes_view_key(&mut self, key: KeyEvent) {
        if self.is_jj() {
            self.handle_ops_view_key(key);
            return;
        }
        if !matches!(key.code, KeyCode::Char('d')) {
            self.pending_confirm = None;
        }

        if !self.pending_keys.is_empty() {
            if key.code == KeyCode::Esc {
                self.pending_keys.clear();
                return;
            }
            if let KeyCode::Char(ch) = key.code {
                let mut seq = std::mem::take(&mut self.pending_keys);
                seq.push(ch);
                match seq.as_str() {
                    "gg" => {
                        self.stashes_view.jump_top(self.repo.as_ref());
                        return;
                    }
                    "g?" => {
                        self.show_help = true;
                        return;
                    }
                    "\x17h" => {
                        self.stashes_view.focus = StashFocus::Stashes;
                        return;
                    }
                    "\x17l" => {
                        self.stashes_view.focus = StashFocus::Files;
                        return;
                    }
                    "\x17w" => {
                        self.stashes_view.focus = match self.stashes_view.focus {
                            StashFocus::Stashes => StashFocus::Files,
                            StashFocus::Files => StashFocus::Stashes,
                        };
                        return;
                    }
                    _ => return,
                }
            }
            self.pending_keys.clear();
        }

        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('w') {
            self.pending_keys.push('\x17');
            return;
        }

        let vis_rows = (self.stashes_view.layout.list_body.h as usize).max(10);
        match key.code {
            KeyCode::Char('q') => {
                if self.folder_child_active {
                    self.close_folder_child();
                } else {
                    self.should_quit = true;
                }
            }
            KeyCode::Char('?') => self.show_help = true,
            KeyCode::Char('x')
                if self.merge_view.is_none()
                    && self.sidebar_tab == SidebarTab::Files
                    && !self.image_view.has_images()
                    && self.structured_available =>
            {
                self.toggle_structured_view();
            }
            KeyCode::Char('/') => self.open_filter_bar(),
            KeyCode::Char('g') => self.pending_keys.push('g'),
            KeyCode::Char('j') | KeyCode::Down => {
                self.stashes_view.move_selection(1, self.repo.as_ref());
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.stashes_view.move_selection(-1, self.repo.as_ref());
            }
            KeyCode::Char('J') => {
                let half = (vis_rows / 2).max(1) as isize;
                self.stashes_view.move_selection(half, self.repo.as_ref());
            }
            KeyCode::Char('K') => {
                let half = (vis_rows / 2).max(1) as isize;
                self.stashes_view.move_selection(-half, self.repo.as_ref());
            }
            KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                let half = (vis_rows / 2).max(1) as isize;
                self.stashes_view.move_selection(half, self.repo.as_ref());
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                let half = (vis_rows / 2).max(1) as isize;
                self.stashes_view.move_selection(-half, self.repo.as_ref());
            }
            KeyCode::PageDown => {
                let page = vis_rows.saturating_sub(2).max(1) as isize;
                self.stashes_view.move_selection(page, self.repo.as_ref());
            }
            KeyCode::PageUp => {
                let page = vis_rows.saturating_sub(2).max(1) as isize;
                self.stashes_view.move_selection(-page, self.repo.as_ref());
            }
            KeyCode::Char('G') => {
                self.stashes_view.jump_bottom(self.repo.as_ref());
            }
            KeyCode::Tab => {
                self.stashes_view.focus = match self.stashes_view.focus {
                    StashFocus::Stashes => StashFocus::Files,
                    StashFocus::Files => StashFocus::Stashes,
                };
            }
            KeyCode::Char('h') | KeyCode::Left => {
                self.stashes_view.focus = StashFocus::Stashes;
            }
            KeyCode::Char('l') | KeyCode::Right => {
                self.stashes_view.focus = StashFocus::Files;
            }
            KeyCode::Enter => {
                let path = (self.stashes_view.focus == StashFocus::Files)
                    .then(|| self.stashes_view.selected_file_path())
                    .flatten();
                self.open_selected_stash_in_diff(path);
            }
            KeyCode::Char('a') => {
                self.apply_or_pop_selected_stash(false);
            }
            KeyCode::Char('p') => {
                self.apply_or_pop_selected_stash(true);
            }
            KeyCode::Char('d') => {
                self.drop_selected_stash();
            }
            KeyCode::Char('n') | KeyCode::Char('Z') if self.repo.is_some() => {
                self.prompt_modal = PromptModal {
                    open: true,
                    kind: Some(PromptKind::NewStash {
                        include_untracked: false,
                    }),
                    input: String::new(),
                };
            }
            KeyCode::Esc if !self.stashes_view.filter.trim().is_empty() => {
                self.clear_active_filter();
            }
            KeyCode::Esc | KeyCode::Char('1') | KeyCode::Char('C') => {
                self.sidebar_open = true;
                self.sidebar_tab = SidebarTab::Files;
                self.focus = Focus::Sidebar;
                self.scope = self.base_scope.clone();
                self.refresh_all();
            }
            KeyCode::Char('2') | KeyCode::Char('L') => {
                self.open_log_view();
            }
            KeyCode::Char('3') | KeyCode::Char('B') => {
                self.open_branches_tab();
            }
            KeyCode::Char('O') if self.repo.is_some() => {
                self.open_time_machine();
            }
            KeyCode::Char('6') => {
                self.open_prs_tab();
            }
            KeyCode::Char('R') => {
                self.refresh_all();
                self.status_msg = "Refreshed stashes".to_string();
            }
            _ => {}
        }
    }

    fn handle_ops_view_key(&mut self, key: KeyEvent) {
        if !self.pending_keys.is_empty() {
            if key.code == KeyCode::Esc {
                self.pending_keys.clear();
                return;
            }
            if let KeyCode::Char(ch) = key.code {
                let mut seq = std::mem::take(&mut self.pending_keys);
                seq.push(ch);
                match seq.as_str() {
                    "gg" => {
                        self.ops_view.jump_top(self.repo.as_ref());
                        return;
                    }
                    "g?" => {
                        self.show_help = true;
                        return;
                    }
                    "\x17h" => {
                        self.ops_view.focus = OpsFocus::Ops;
                        return;
                    }
                    "\x17l" => {
                        self.ops_view.focus = OpsFocus::Details;
                        return;
                    }
                    "\x17w" => {
                        self.ops_view.focus = match self.ops_view.focus {
                            OpsFocus::Ops => OpsFocus::Details,
                            OpsFocus::Details => OpsFocus::Ops,
                        };
                        return;
                    }
                    _ => return,
                }
            }
            self.pending_keys.clear();
        }

        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('w') {
            self.pending_keys.push('\x17');
            return;
        }

        let vis_rows = (self.ops_view.layout.list_body.h as usize).max(10);
        match key.code {
            KeyCode::Char('q') => {
                if self.folder_child_active {
                    self.close_folder_child();
                } else {
                    self.should_quit = true;
                }
            }
            KeyCode::Char('?') => self.show_help = true,
            KeyCode::Char('x')
                if self.merge_view.is_none()
                    && self.sidebar_tab == SidebarTab::Files
                    && !self.image_view.has_images()
                    && self.structured_available =>
            {
                self.toggle_structured_view();
            }
            KeyCode::Char('/') => self.open_filter_bar(),
            KeyCode::Char('g') => self.pending_keys.push('g'),
            KeyCode::Char('j') | KeyCode::Down => {
                self.ops_view.move_selection(1, self.repo.as_ref());
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.ops_view.move_selection(-1, self.repo.as_ref());
            }
            KeyCode::Char('J') => {
                let half = (vis_rows / 2).max(1) as isize;
                self.ops_view.move_selection(half, self.repo.as_ref());
            }
            KeyCode::Char('K') => {
                let half = (vis_rows / 2).max(1) as isize;
                self.ops_view.move_selection(-half, self.repo.as_ref());
            }
            KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                let half = (vis_rows / 2).max(1) as isize;
                self.ops_view.move_selection(half, self.repo.as_ref());
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                let half = (vis_rows / 2).max(1) as isize;
                self.ops_view.move_selection(-half, self.repo.as_ref());
            }
            KeyCode::PageDown => {
                let page = vis_rows.saturating_sub(2).max(1) as isize;
                self.ops_view.move_selection(page, self.repo.as_ref());
            }
            KeyCode::PageUp => {
                let page = vis_rows.saturating_sub(2).max(1) as isize;
                self.ops_view.move_selection(-page, self.repo.as_ref());
            }
            KeyCode::Char('G') => {
                self.ops_view.jump_bottom(self.repo.as_ref());
            }
            KeyCode::Tab => {
                self.ops_view.focus = match self.ops_view.focus {
                    OpsFocus::Ops => OpsFocus::Details,
                    OpsFocus::Details => OpsFocus::Ops,
                };
            }
            KeyCode::Char('h') | KeyCode::Left => {
                self.ops_view.focus = OpsFocus::Ops;
            }
            KeyCode::Char('l') | KeyCode::Right => {
                self.ops_view.focus = OpsFocus::Details;
            }
            KeyCode::Enter | KeyCode::Char('r') => {
                self.open_jj_op_restore_modal();
            }
            KeyCode::Char('u') => {
                self.run_jj_undo();
            }
            KeyCode::Esc if self.ops_view.is_filtered() => {
                self.clear_active_filter();
            }
            KeyCode::Esc | KeyCode::Char('1') | KeyCode::Char('C') => {
                self.sidebar_open = true;
                self.sidebar_tab = SidebarTab::Files;
                self.focus = Focus::Sidebar;
                self.scope = self.base_scope.clone();
                self.refresh_all();
            }
            KeyCode::Char('2') | KeyCode::Char('L') => {
                self.open_log_view();
            }
            KeyCode::Char('3') | KeyCode::Char('B') => {
                self.open_branches_tab();
            }
            KeyCode::Char('R') => {
                self.refresh_all();
                self.status_msg = "Refreshed jj operation log".to_string();
            }
            _ => {}
        }
    }

    fn handle_reflog_view_key(&mut self, key: KeyEvent) {
        if !self.pending_keys.is_empty() {
            if key.code == KeyCode::Esc {
                self.pending_keys.clear();
                return;
            }
            if let KeyCode::Char(ch) = key.code {
                let mut seq = std::mem::take(&mut self.pending_keys);
                seq.push(ch);
                match seq.as_str() {
                    "gg" => {
                        self.reflog_view.jump_top(self.repo.as_ref());
                        return;
                    }
                    "g?" => {
                        self.show_help = true;
                        return;
                    }
                    "\x17h" => {
                        self.reflog_view.focus = ReflogFocus::Timeline;
                        return;
                    }
                    "\x17l" => {
                        self.reflog_view.focus = ReflogFocus::Files;
                        return;
                    }
                    "\x17w" => {
                        self.reflog_view.focus = match self.reflog_view.focus {
                            ReflogFocus::Timeline => ReflogFocus::Files,
                            ReflogFocus::Files => ReflogFocus::Timeline,
                        };
                        return;
                    }
                    _ => return,
                }
            }
            self.pending_keys.clear();
        }

        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('w') {
            self.pending_keys.push('\x17');
            return;
        }

        let vis_rows = (self.reflog_view.layout.list_body.h as usize).max(10);
        match key.code {
            KeyCode::Char('q') => {
                if self.folder_child_active {
                    self.close_folder_child();
                } else {
                    self.should_quit = true;
                }
            }
            KeyCode::Char('?') => self.show_help = true,
            KeyCode::Char('x')
                if self.merge_view.is_none()
                    && self.sidebar_tab == SidebarTab::Files
                    && !self.image_view.has_images()
                    && self.structured_available =>
            {
                self.toggle_structured_view();
            }
            KeyCode::Char('/') => self.open_filter_bar(),
            KeyCode::Char('g') => self.pending_keys.push('g'),
            KeyCode::Char('j') | KeyCode::Down => {
                self.reflog_view.move_selection(1, self.repo.as_ref());
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.reflog_view.move_selection(-1, self.repo.as_ref());
            }
            KeyCode::Char('J') => {
                let half = (vis_rows / 2).max(1) as isize;
                self.reflog_view.move_selection(half, self.repo.as_ref());
            }
            KeyCode::Char('K') => {
                let half = (vis_rows / 2).max(1) as isize;
                self.reflog_view.move_selection(-half, self.repo.as_ref());
            }
            KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                let half = (vis_rows / 2).max(1) as isize;
                self.reflog_view.move_selection(half, self.repo.as_ref());
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                let half = (vis_rows / 2).max(1) as isize;
                self.reflog_view.move_selection(-half, self.repo.as_ref());
            }
            KeyCode::PageDown => {
                let page = vis_rows.saturating_sub(2).max(1) as isize;
                self.reflog_view.move_selection(page, self.repo.as_ref());
            }
            KeyCode::PageUp => {
                let page = vis_rows.saturating_sub(2).max(1) as isize;
                self.reflog_view.move_selection(-page, self.repo.as_ref());
            }
            KeyCode::Char('G') => {
                self.reflog_view.jump_bottom(self.repo.as_ref());
            }
            KeyCode::Tab => {
                self.reflog_view.focus = match self.reflog_view.focus {
                    ReflogFocus::Timeline => ReflogFocus::Files,
                    ReflogFocus::Files => ReflogFocus::Timeline,
                };
            }
            KeyCode::Char('h') | KeyCode::Left => {
                self.reflog_view.focus = ReflogFocus::Timeline;
            }
            KeyCode::Char('l') | KeyCode::Right => {
                self.reflog_view.focus = ReflogFocus::Files;
            }
            KeyCode::Enter => {
                let path = (self.reflog_view.focus == ReflogFocus::Files)
                    .then(|| self.reflog_view.selected_delta_file_path())
                    .flatten();
                self.open_selected_reflog_diff(path);
            }
            KeyCode::Char('b') => {
                self.open_reflog_rescue_prompt();
            }
            KeyCode::Char('y') => {
                self.open_reflog_cherry_pick_modal();
            }
            KeyCode::Char('r') | KeyCode::Char('X') => {
                self.open_reflog_reset_modal();
            }
            KeyCode::Esc if self.reflog_view.is_filtered() => {
                self.clear_active_filter();
            }
            KeyCode::Esc | KeyCode::Char('1') | KeyCode::Char('C') => {
                self.sidebar_open = true;
                self.sidebar_tab = SidebarTab::Files;
                self.focus = Focus::Sidebar;
                self.scope = self.base_scope.clone();
                self.refresh_all();
            }
            KeyCode::Char('2') | KeyCode::Char('L') => {
                self.open_log_view();
            }
            KeyCode::Char('3') | KeyCode::Char('B') => {
                self.open_branches_tab();
            }
            KeyCode::Char('4') | KeyCode::Char('S') => {
                self.open_stashes_tab();
            }
            KeyCode::Char('6') => {
                self.open_prs_tab();
            }
            KeyCode::Char('R') => {
                self.refresh_all();
                self.status_msg = "Refreshed Git reflog".to_string();
            }
            _ => {}
        }
    }

    fn select_panel_row(&mut self, row_idx: usize) {
        let Some(row) = self.panel_rows.get(row_idx) else {
            return;
        };
        if !row.is_selectable() {
            return;
        }
        self.selected_row = row_idx;
        if let Some(entry_idx) = row.entry_index() {
            if entry_idx != self.selected_file {
                self.selected_file = entry_idx;
                self.load_selected_file(false);
            }
        }
    }

    fn sidebar_move(&mut self, delta: isize) {
        match self.sidebar_tab {
            SidebarTab::Files => {
                if self.panel_rows.is_empty() {
                    return;
                }
                if let Some(next_row) =
                    panel_tree::next_selectable_row(&self.panel_rows, self.selected_row, delta)
                {
                    self.select_panel_row(next_row);
                }
            }
            SidebarTab::Log => {
                if self.commits.is_empty() {
                    return;
                }
                let next = (self.selected_commit as isize + delta)
                    .clamp(0, self.commits.len() as isize - 1) as usize;
                if next != self.selected_commit {
                    self.select_commit(next);
                }
            }
            SidebarTab::Branches => {
                if self.branches.is_empty() {
                    return;
                }
                let next = (self.selected_branch as isize + delta)
                    .clamp(0, self.branches.len() as isize - 1) as usize;
                if next != self.selected_branch {
                    self.select_branch(next);
                }
            }
            SidebarTab::Stashes => {
                if self.stashes.is_empty() {
                    return;
                }
                let next = (self.selected_stash as isize + delta)
                    .clamp(0, self.stashes.len() as isize - 1) as usize;
                if next != self.selected_stash {
                    self.select_stash(next);
                }
            }
            SidebarTab::Reflog | SidebarTab::Prs => {}
        }
    }

    pub fn handle_mouse(&mut self, ev: MouseEvent) {
        if self.commit_modal.open
            || self.file_actions_modal.open
            || self.choice_modal.open
            || self.prompt_modal.open
            || self.show_help
            || self.pr_review.as_ref().is_some_and(|p| p.modal.is_some())
        {
            return;
        }
        let col = ev.column;
        let row = ev.row;

        if let Some(ref mut rv) = self.rebase_view {
            if rv.editor_open {
                return;
            }
            match ev.kind {
                MouseEventKind::ScrollDown => rv.move_selection(3, self.repo.as_ref()),
                MouseEventKind::ScrollUp => rv.move_selection(-3, self.repo.as_ref()),
                MouseEventKind::Down(MouseButton::Left) => rv.click_at(col, row, self.repo.as_ref()),
                _ => {}
            }
            return;
        }

        if self.sidebar_tab == SidebarTab::Log {
            match ev.kind {
                MouseEventKind::ScrollDown => {
                    self.log_view.move_selection(3, self.repo.as_ref());
                }
                MouseEventKind::ScrollUp => {
                    self.log_view.move_selection(-3, self.repo.as_ref());
                }
                MouseEventKind::Down(MouseButton::Left) => {
                    self.log_view.click_at(col, row, self.repo.as_ref());
                }
                _ => {}
            }
            return;
        }
        if self.sidebar_tab == SidebarTab::Branches {
            match ev.kind {
                MouseEventKind::ScrollDown => {
                    self.branches_view.move_selection(3, self.repo.as_ref());
                }
                MouseEventKind::ScrollUp => {
                    self.branches_view.move_selection(-3, self.repo.as_ref());
                }
                MouseEventKind::Down(MouseButton::Left) => {
                    self.branches_view.click_at(col, row, self.repo.as_ref());
                }
                _ => {}
            }
            return;
        }
        if self.sidebar_tab == SidebarTab::Stashes {
            match ev.kind {
                MouseEventKind::ScrollDown => {
                    self.stashes_view.move_selection(3, self.repo.as_ref());
                }
                MouseEventKind::ScrollUp => {
                    self.stashes_view.move_selection(-3, self.repo.as_ref());
                }
                MouseEventKind::Down(MouseButton::Left) => {
                    self.stashes_view.click_at(col, row, self.repo.as_ref());
                }
                _ => {}
            }
            return;
        }
        if self.sidebar_tab == SidebarTab::Prs {
            let root = self.repo.as_ref().map(|r| r.root.as_path());
            match ev.kind {
                MouseEventKind::ScrollDown => {
                    self.pr_view.move_selection(3, root);
                }
                MouseEventKind::ScrollUp => {
                    self.pr_view.move_selection(-3, root);
                }
                MouseEventKind::Down(MouseButton::Left) => {
                    self.pr_view.click_at(col, row, root);
                }
                _ => {}
            }
            return;
        }

        match ev.kind {
            MouseEventKind::ScrollDown => {
                if self.sidebar_open && self.layout.sidebar.contains(col, row) {
                    self.sidebar_move(1);
                } else if let Some(ref mut mv) = self.merge_view {
                    mv.scroll(3);
                } else if self.layout.left_code.contains(col, row)
                    || self.layout.left_nums.contains(col, row)
                    || self.layout.left_minimap.contains(col, row)
                {
                    self.scroll_side(3, true);
                } else {
                    self.scroll_side(3, false);
                }
            }
            MouseEventKind::ScrollUp => {
                if self.sidebar_open && self.layout.sidebar.contains(col, row) {
                    self.sidebar_move(-1);
                } else if let Some(ref mut mv) = self.merge_view {
                    mv.scroll(-3);
                } else if self.layout.left_code.contains(col, row)
                    || self.layout.left_nums.contains(col, row)
                    || self.layout.left_minimap.contains(col, row)
                {
                    self.scroll_side(-3, true);
                } else {
                    self.scroll_side(-3, false);
                }
            }
            MouseEventKind::Down(MouseButton::Left) | MouseEventKind::Drag(MouseButton::Left) => {
                if self.merge_view.is_some() {
                    if ev.kind == MouseEventKind::Down(MouseButton::Left)
                        && self.sidebar_open
                        && self.layout.sidebar_body.contains(col, row)
                    {
                        self.focus = Focus::Sidebar;
                        let offset = (row - self.layout.sidebar_body.y) as usize;
                        if self.sidebar_tab == SidebarTab::Files {
                            let row_idx = self.sidebar_scroll + offset;
                            match self.panel_rows.get(row_idx) {
                                Some(PanelRow::Dir { .. }) => {
                                    self.toggle_dir_at_row(row_idx);
                                }
                                Some(PanelRow::File { .. }) => {
                                    self.select_panel_row(row_idx);
                                }
                                _ => {}
                            }
                        }
                    } else if ev.kind == MouseEventKind::Down(MouseButton::Left) {
                        self.focus = Focus::Diff;
                        if let Some(ref mut mv) = self.merge_view {
                            mv.click_at(col, row);
                        }
                    }
                    return;
                }
                // Click/drag left pixel minimap (display-row space)
                if self.layout.left_minimap.contains(col, row) {
                    let rel_row = (row - self.layout.left_minimap.y) as u32;
                    let py = rel_row * self.cell.h + self.cell.h / 2;
                    let height_px = (self.layout.left_minimap.h as u32) * self.cell.h;
                    let total_rows = self.left_row_map.total_rows(self.left_lines.len()).max(1);
                    let target_row = line_for_pixel_y(py, height_px, total_rows);
                    let half = self.viewport_rows() / 3;
                    let top_row = self.left_row_map.line_to_row(self.left_topline);
                    let delta = target_row.saturating_sub(half).max(1) as isize - top_row as isize;
                    self.scroll_side(delta, true);
                    self.left_cursor = self.left_row_map.row_to_first_line(target_row);
                    return;
                }
                // Click/drag right pixel minimap (display-row space)
                if self.layout.right_minimap.contains(col, row) {
                    let rel_row = (row - self.layout.right_minimap.y) as u32;
                    let py = rel_row * self.cell.h + self.cell.h / 2;
                    let height_px = (self.layout.right_minimap.h as u32) * self.cell.h;
                    let total_rows = self.right_row_map.total_rows(self.right_lines.len()).max(1);
                    let target_row = line_for_pixel_y(py, height_px, total_rows);
                    let half = self.viewport_rows() / 3;
                    let top_row = self.right_row_map.line_to_row(self.right_topline);
                    let delta = target_row.saturating_sub(half).max(1) as isize - top_row as isize;
                    self.scroll_side(delta, false);
                    self.right_cursor = self.right_row_map.row_to_first_line(target_row);
                    return;
                }
                if ev.kind == MouseEventKind::Down(MouseButton::Left) {
                    // Click sidebar item
                    if self.sidebar_open && self.layout.sidebar_body.contains(col, row) {
                        self.focus = Focus::Sidebar;
                        let offset = (row - self.layout.sidebar_body.y) as usize;
                        match self.sidebar_tab {
                            SidebarTab::Files => {
                                let row_idx = self.sidebar_scroll + offset;
                                match self.panel_rows.get(row_idx) {
                                    Some(PanelRow::Dir { .. }) => {
                                        self.toggle_dir_at_row(row_idx);
                                    }
                                    Some(PanelRow::File { .. }) => {
                                        self.select_panel_row(row_idx);
                                    }
                                    _ => {}
                                }
                            }
                            SidebarTab::Log => {
                                let idx = self.log_scroll + offset;
                                if idx < self.commits.len() {
                                    self.select_commit(idx);
                                }
                            }
                            SidebarTab::Branches => {
                                let idx = self.branches_scroll + offset;
                                if idx < self.branches.len() {
                                    self.select_branch(idx);
                                }
                            }
                            SidebarTab::Stashes => {
                                let idx = self.stashes_scroll + offset;
                                if idx < self.stashes.len() {
                                    self.select_stash(idx);
                                }
                            }
                            SidebarTab::Reflog | SidebarTab::Prs => {}
                        }
                        return;
                    }
                    // Click a ribbon in the center bezier gutter to activate that hunk!
                    if self.layout.gutter.contains(col, row) {
                        self.focus = Focus::Diff;
                        let ry = (row - self.layout.gutter.y) as f64 + 0.5;
                        for r in self.visible_ribbons.iter().rev() {
                            let top = r.lt.min(r.rt) - 0.5;
                            let bot = r.lb.max(r.rb) + 0.5;
                            if ry >= top && ry <= bot {
                                self.current_hunk = r.chunk;
                                break;
                            }
                        }
                        return;
                    }
                    // Click left code pane -> focus left & set cursor (single-click selects fold banner)
                    if self.layout.left_code.contains(col, row)
                        || self.layout.left_nums.contains(col, row)
                    {
                        self.focus = Focus::Diff;
                        self.active_side = DiffSide::Left;
                        let total_rows = self.left_row_map.total_rows(self.left_lines.len()).max(1);
                        let top_row = self.left_row_map.line_to_row(self.left_topline);
                        let clicked_row =
                            (top_row + (row - self.layout.left_code.y) as usize).clamp(1, total_rows);
                        self.left_cursor = self.left_row_map.row_to_first_line(clicked_row);
                        self.update_active_hunk_from_cursor();
                        return;
                    }
                    // Click right code pane -> focus right & set cursor (single-click selects fold banner)
                    if self.layout.right_code.contains(col, row)
                        || self.layout.right_nums.contains(col, row)
                    {
                        self.focus = Focus::Diff;
                        self.active_side = DiffSide::Right;
                        let total_rows =
                            self.right_row_map.total_rows(self.right_lines.len()).max(1);
                        let top_row = self.right_row_map.line_to_row(self.right_topline);
                        let clicked_row = (top_row + (row - self.layout.right_code.y) as usize)
                            .clamp(1, total_rows);
                        self.right_cursor = self.right_row_map.row_to_first_line(clicked_row);
                        self.update_active_hunk_from_cursor();
                    }
                }
            }
            _ => {}
        }
    }

    fn compute_layout(&mut self, width: u16, height: u16) {
        let top_bar = Rect::new(0, 0, width, 1);
        let bottom_bar = Rect::new(0, height.saturating_sub(1), width, 1);
        let body_y = 1;
        let body_h = height.saturating_sub(2);

        let sidebar_w = if self.sidebar_open && width >= 68 {
            (width / 4).clamp(24, 38)
        } else {
            0
        };
        let sidebar = Rect::new(0, body_y, sidebar_w, body_h);
        let sidebar_body = Rect::new(
            sidebar.x + 1,
            sidebar.y + 2,
            sidebar.w.saturating_sub(2),
            sidebar.h.saturating_sub(3),
        );

        let diff_x = sidebar_w;
        let diff_w = width.saturating_sub(sidebar_w);
        let diff_header = Rect::new(diff_x, body_y, diff_w, 1);
        let pane_y = body_y + 1;
        let pane_h = body_h.saturating_sub(1);

        let max_line = self.left_lines.len().max(self.right_lines.len()).max(1);
        let digits = max_line.to_string().len().max(3);
        let num_w: u16 = if self.display_num_width > 0 {
            (self.display_num_width as u16 + 2).min(14)
        } else {
            (digits as u16 + 2).min(7)
        };
        let mm_w: u16 = if diff_w >= 40 { 1 } else { 0 };
        let gutter_w = if self.use_kitty {
            let core_cols = kitty_core_cols(KITTY_DIVIDER_LINES, self.cell).max(3) as u16;
            (core_cols + 2).min(diff_w.saturating_sub(10).max(3))
        } else {
            let core_cols = (self.cell_core_width as u16).clamp(3, 16);
            (core_cols + 2).min(diff_w.saturating_sub(24).max(5))
        };

        let fixed = mm_w * 2 + num_w * 2 + gutter_w;
        let avail = diff_w.saturating_sub(fixed);
        let left_code_w = avail / 2;
        let right_code_w = avail.saturating_sub(left_code_w);

        let mut x = diff_x;
        let left_minimap = Rect::new(x, pane_y, mm_w, pane_h);
        x += mm_w;
        let left_code = Rect::new(x, pane_y, left_code_w, pane_h);
        x += left_code_w;
        let left_nums = Rect::new(x, pane_y, num_w, pane_h);
        x += num_w;
        let gutter = Rect::new(x, pane_y, gutter_w, pane_h);
        x += gutter_w;
        let right_nums = Rect::new(x, pane_y, num_w, pane_h);
        x += num_w;
        let right_code = Rect::new(x, pane_y, right_code_w, pane_h);
        x += right_code_w;
        let right_minimap = Rect::new(x, pane_y, mm_w, pane_h);

        self.layout = LayoutRects {
            top_bar,
            sidebar,
            sidebar_body,
            diff_header,
            left_minimap,
            left_code,
            left_nums,
            gutter,
            right_nums,
            right_code,
            right_minimap,
            bottom_bar,
        };
    }

    /// Render the complete frame and return the atomic ANSI + Kitty Graphics byte string.
    pub fn render(&mut self, width: u16, height: u16) -> String {
        self.compute_layout(width, height);
        self.screen
            .resize_and_clear(width, height, self.theme.surface_bg());

        let mut kitty_prefix = std::mem::take(&mut self.pending_kitty_deletes);
        if !self.pending_osc52.is_empty() {
            kitty_prefix.push_str(&std::mem::take(&mut self.pending_osc52));
        }
        if !self.use_kitty {
            kitty_prefix.push_str(&self.kitty_cleanup_seq());
        }

        self.render_top_bar(&mut kitty_prefix);
        let modal_open = self.show_help
            || self.commit_modal.open
            || self.file_actions_modal.open
            || self.choice_modal.open
            || self.prompt_modal.open
            || self.pr_review.as_ref().is_some_and(|p| p.modal.is_some())
            || self.local_review.modal.is_some();
        if let Some(ref mut rv) = self.rebase_view {
            let full_body = Rect::new(0, 1, width, height.saturating_sub(2));
            rv.render(&mut self.screen, full_body, &self.theme);
        } else if self.folder_view.is_some() && !self.folder_child_active {
            let full_body = Rect::new(0, 1, width, height.saturating_sub(2));
            if let Some(ref mut fv) = self.folder_view {
                fv.render(&mut self.screen, full_body, &self.theme);
            }
        } else if self.sidebar_tab == SidebarTab::Log {
            let full_body = Rect::new(0, 1, width, height.saturating_sub(2));
            self.log_view.render(
                &mut self.screen,
                &mut kitty_prefix,
                full_body,
                &self.theme,
                self.cell,
                self.colorspace,
                self.use_kitty,
                self.in_tmux,
                modal_open,
            );
        } else if self.sidebar_tab == SidebarTab::Branches {
            let full_body = Rect::new(0, 1, width, height.saturating_sub(2));
            self.branches_view.render(
                &mut self.screen,
                &mut kitty_prefix,
                full_body,
                &self.theme,
                self.cell,
                self.colorspace,
                self.use_kitty,
                self.in_tmux,
                modal_open,
            );
        } else if self.sidebar_tab == SidebarTab::Stashes {
            let full_body = Rect::new(0, 1, width, height.saturating_sub(2));
            if self.is_jj() {
                self.ops_view.render(&mut self.screen, full_body, &self.theme);
            } else {
                self.stashes_view.render(&mut self.screen, full_body, &self.theme);
            }
        } else if self.sidebar_tab == SidebarTab::Reflog {
            let full_body = Rect::new(0, 1, width, height.saturating_sub(2));
            self.reflog_view.render(&mut self.screen, full_body, &self.theme);
        } else if self.sidebar_tab == SidebarTab::Prs {
            let full_body = Rect::new(0, 1, width, height.saturating_sub(2));
            self.pr_view.render(&mut self.screen, full_body, &self.theme);
        } else {
            if self.layout.sidebar.w > 0 {
                self.render_sidebar();
            }
            if let Some(ref mut mv) = self.merge_view {
                let merge_area = Rect::new(
                    self.layout.diff_header.x,
                    self.layout.diff_header.y,
                    self.layout.diff_header.w,
                    self.layout
                        .bottom_bar
                        .y
                        .saturating_sub(self.layout.diff_header.y),
                );
                mv.render(
                    &mut self.screen,
                    &mut kitty_prefix,
                    merge_area,
                    &self.theme,
                    self.cell,
                    self.colorspace,
                    self.use_kitty,
                    self.wedge_style,
                    self.in_tmux,
                    modal_open,
                    &self.search,
                );
            } else {
                self.render_diff_area(&mut kitty_prefix);
            }
        }
        self.render_bottom_bar();

        if self.commit_modal.open {
            self.render_commit_modal();
        } else if self.prompt_modal.open {
            self.render_prompt_modal();
        } else if self.choice_modal.open {
            self.render_choice_modal();
        } else if self.file_actions_modal.open {
            self.render_file_actions_modal();
        } else if self.show_help {
            self.render_help_modal();
        } else if let Some(ref pr) = self.pr_review {
            pr.render_modal(&mut self.screen, &self.theme);
        } else if self.local_review.modal.is_some() {
            self.local_review.render_modal(&mut self.screen, &self.theme);
        }

        if self.theme.transparent {
            self.screen.apply_transparent_surfaces(&[
                self.theme.bg,
                self.theme.bg_alt,
                self.theme.bg_bar,
            ]);
        }

        self.screen.render_ansi(&kitty_prefix)
    }

    fn render_top_bar(&mut self, kitty_prefix: &mut String) {
        let bar = self.layout.top_bar;
        let base = Style::default().fg(self.theme.fg).bg(self.theme.bg_bar);
        self.screen.fill_rect(bar, base);

        let vcs_badge = match &self.repo {
            Some(r) => format!(" {} ", r.kind.label()),
            None => " Files ".to_string(),
        };
        let repo_name = match &self.repo {
            Some(r) => {
                let mut ab = String::new();
                if self.repo_summary.ahead > 0 {
                    ab.push_str(&format!(" ↑{}", self.repo_summary.ahead));
                }
                if self.repo_summary.behind > 0 {
                    ab.push_str(&format!(" ↓{}", self.repo_summary.behind));
                }
                format!(" {} ({}{ab}) ", r.name(), r.branch)
            }
            None => " standalone ".to_string(),
        };
        let is_jj = self.is_jj();
        let scope_lbl = if self.rebase_view.is_some() {
            " REBASE PLANNER ".to_string()
        } else if self.sidebar_tab == SidebarTab::Log {
            if is_jj {
                " CHANGE GRAPH ".to_string()
            } else {
                " COMMIT GRAPH ".to_string()
            }
        } else if self.sidebar_tab == SidebarTab::Branches {
            if is_jj {
                " BOOKMARKS ".to_string()
            } else {
                " BRANCHES ".to_string()
            }
        } else if self.sidebar_tab == SidebarTab::Stashes {
            if is_jj {
                " OPERATION LOG ".to_string()
            } else {
                " STASHES ".to_string()
            }
        } else if self.sidebar_tab == SidebarTab::Reflog {
            " REFLOG TIME MACHINE ".to_string()
        } else if self.sidebar_tab == SidebarTab::Prs {
            " PULL REQUESTS (gh) ".to_string()
        } else if let Some(ref pr) = self.pr_review {
            format!(" {} ", pr_header_summary(pr))
        } else if self.merge_view.is_some() {
            if let Some(ref op) = self.in_progress_op {
                format!(" 3-WAY MERGE ({}) ", op.kind.label())
            } else {
                " 3-WAY MERGE ".to_string()
            }
        } else if let Some(ref op) = self.in_progress_op {
            let step = match (op.step, op.total) {
                (Some(s), Some(t)) => format!(" {s}/{t}"),
                _ => String::new(),
            };
            if op.conflicts > 0 {
                format!(
                    " ⚡ {}{step} · {} conflict{} ",
                    op.kind.label(),
                    op.conflicts,
                    if op.conflicts == 1 { "" } else { "s" }
                )
            } else {
                format!(" ✓ {}{step} ready (gc) ", op.kind.label())
            }
        } else {
            format!(" {} ", self.scope.label())
        };
        let file_stat = if self.sidebar_tab == SidebarTab::Log {
            let noun = if is_jj { "change" } else { "commit" };
            let more = if self.log_view.has_more { "+" } else { "" };
            if self.log_view.visible_indices.is_empty() {
                if self.log_view.has_more || self.log_view.loading_more {
                    format!(" searching {noun}s… ")
                } else {
                    format!(" 0 {noun}s ")
                }
            } else {
                format!(
                    " {noun} {}/{}{more} ",
                    self.log_view.selected + 1,
                    self.log_view.visible_indices.len()
                )
            }
        } else if self.sidebar_tab == SidebarTab::Branches {
            let noun = if is_jj { "bookmark" } else { "branch" };
            if self.branches_view.branches.is_empty() {
                format!(" 0 {noun}s ")
            } else {
                format!(
                    " {noun} {}/{} ",
                    self.branches_view.selected_branch_index().unwrap_or(0) + 1,
                    self.branches_view.branches.len()
                )
            }
        } else if self.sidebar_tab == SidebarTab::Stashes {
            if is_jj {
                if self.ops_view.visible_indices.is_empty() {
                    " 0 ops ".to_string()
                } else {
                    format!(
                        " op {}/{} ",
                        self.ops_view.selected + 1,
                        self.ops_view.visible_indices.len()
                    )
                }
            } else if self.stashes_view.visible_indices.is_empty() {
                " 0 stashes ".to_string()
            } else {
                format!(
                    " stash {}/{} ",
                    self.stashes_view.selected + 1,
                    self.stashes_view.visible_indices.len()
                )
            }
        } else if self.sidebar_tab == SidebarTab::Reflog {
            if self.reflog_view.visible_indices.is_empty() {
                " 0 entries ".to_string()
            } else {
                format!(
                    " entry {}/{} ",
                    self.reflog_view.selected + 1,
                    self.reflog_view.visible_indices.len()
                )
            }
        } else if self.sidebar_tab == SidebarTab::Prs {
            if self.pr_view.visible_indices.is_empty() {
                " 0 PRs ".to_string()
            } else {
                format!(
                    " PR {}/{} ",
                    self.pr_view.selected + 1,
                    self.pr_view.visible_indices.len()
                )
            }
        } else if let Some(fv) = self.folder_view.as_ref().filter(|_| !self.folder_child_active) {
            if fv.visible_indices.is_empty() {
                " 0 entries ".to_string()
            } else {
                format!(" entry {}/{} ", fv.selected + 1, fv.visible_indices.len())
            }
        } else if self.entries.is_empty() {
            " 0 files ".to_string()
        } else {
            format!(" file {}/{} ", self.selected_file + 1, self.entries.len())
        };
        let hunk_stat = if let Some(fv) =
            self.folder_view.as_ref().filter(|_| !self.folder_child_active)
        {
            let d = fv.diff_file_count();
            format!(
                " {d} {} ({}) ",
                if d == 1 { "diff" } else { "diffs" },
                fv.filter.label()
            )
        } else if self.sidebar_tab == SidebarTab::Log {
            self.log_view
                .selected_details()
                .map(|d| {
                    let add: usize = d.files.iter().map(|f| f.added).sum();
                    let del: usize = d.files.iter().map(|f| f.removed).sum();
                    let noun = if d.files.len() == 1 { "file" } else { "files" };
                    format!(" {} {noun} +{add} -{del} ", d.files.len())
                })
                .unwrap_or_default()
        } else if self.sidebar_tab == SidebarTab::Branches {
            self.branches_view
                .selected_details()
                .map(|(d, _)| {
                    if d.name == d.base_ref {
                        " trunk ".to_string()
                    } else if d.is_merged {
                        format!(" merged into {} ", d.base_ref)
                    } else {
                        format!(" +{} -{} vs {} ", d.ahead_base, d.behind_base, d.base_ref)
                    }
                })
                .unwrap_or_default()
        } else if self.sidebar_tab == SidebarTab::Stashes {
            self.stashes_view
                .selected_details()
                .map(|d| {
                    let add: usize = d.files.iter().map(|f| f.added).sum();
                    let del: usize = d.files.iter().map(|f| f.removed).sum();
                    let noun = if d.files.len() == 1 { "file" } else { "files" };
                    format!(" {} {noun} +{add} -{del} ", d.files.len())
                })
                .unwrap_or_default()
        } else if self.sidebar_tab == SidebarTab::Reflog {
            self.reflog_view
                .selected_details()
                .map(|d| {
                    if d.is_same_as_head {
                        " same as HEAD ".to_string()
                    } else {
                        let add: usize = d.delta_vs_head.iter().map(|f| f.added).sum();
                        let del: usize = d.delta_vs_head.iter().map(|f| f.removed).sum();
                        let n = d.delta_vs_head.len();
                        format!(
                            " {n} {} +{add} -{del} vs HEAD ",
                            if n == 1 { "file" } else { "files" }
                        )
                    }
                })
                .unwrap_or_default()
        } else if let Some(ref mv) = self.merge_view {
            format!(
                " conflict {}/{} ({} unresolved) ",
                if mv.doc.slots.is_empty() {
                    0
                } else {
                    mv.current_slot + 1
                },
                mv.doc.slots.len(),
                mv.doc.unresolved_count()
            )
        } else if self.hunks.is_empty() {
            " 0 hunks ".to_string()
        } else {
            format!(" hunk {}/{} ", self.current_hunk.max(1), self.hunks.len())
        };
        let mut counts_parts = Vec::new();
        if self.repo_summary.conflicted_count > 0 {
            counts_parts.push(format!("!{}", self.repo_summary.conflicted_count));
        }
        if self.repo_summary.staged_count > 0 {
            counts_parts.push(format!("▣{}", self.repo_summary.staged_count));
        }
        if self.repo_summary.unstaged_count > 0 {
            counts_parts.push(format!("□{}", self.repo_summary.unstaged_count));
        }
        if self.repo_summary.untracked_count > 0 {
            counts_parts.push(format!("?{}", self.repo_summary.untracked_count));
        }
        let counts_stat = if counts_parts.is_empty() {
            String::new()
        } else {
            format!(" {} ", counts_parts.join(" "))
        };
        let fold_stat = if self.fold_unchanged {
            format!(" fold:{} ", self.fold_context)
        } else {
            String::new()
        };
        let lock_stat = if self.scroll_lock { " lock:ON " } else { " lock:OFF " };
        let gfx_stat = if self.use_kitty { " kitty " } else { " cells " };

        let mut x = 0u16;
        if self.use_kitty && bar.w >= 4 {
            if !self.gfx_cache.logo_transmitted {
                // In transparent mode preserve straight alpha so Kitty/Ghostty
                // composites the emblem directly over the terminal's true
                // background; in opaque mode pre-composite over `theme.bg_bar`.
                let bg = self.theme.bg_bar;
                let mut pixels = Vec::with_capacity(TITLE_LOGO_RGBA.len());
                for px in TITLE_LOGO_RGBA.chunks_exact(4) {
                    let (raw, alpha) = if self.theme.transparent {
                        (Rgb::new(px[0], px[1], px[2]), px[3])
                    } else {
                        let a = px[3] as f64 / 255.0;
                        let r = ((px[0] as f64) * a + (bg.r as f64) * (1.0 - a)).round() as u8;
                        let g = ((px[1] as f64) * a + (bg.g as f64) * (1.0 - a)).round() as u8;
                        let b = ((px[2] as f64) * a + (bg.b as f64) * (1.0 - a)).round() as u8;
                        (Rgb::new(r, g, b), 255)
                    };
                    let c = match self.colorspace {
                        ImageColorspace::DisplayP3 => diffbandit_gfx::srgb_to_display_p3(raw),
                        ImageColorspace::Srgb => raw,
                    };
                    pixels.extend_from_slice(&[c.r, c.g, c.b, alpha]);
                }
                let compressed = zlib::compress_zlib(&pixels);
                let chunks = kitty::transmit_virtual(&TransmitOptions::direct(
                    ID_TITLE_LOGO,
                    TITLE_LOGO_DIM,
                    TITLE_LOGO_DIM,
                    2,
                    1,
                    &compressed,
                    true,
                ));
                if self.in_tmux {
                    kitty_prefix.push_str(&kitty::wrap_tmux_all(&chunks));
                } else {
                    for c in chunks {
                        kitty_prefix.push_str(&c);
                    }
                }
                self.gfx_cache.logo_transmitted = true;
            }
            // Place a 2x1-cell square logo badge at the far left of the title bar.
            x += 1;
            self.screen.put_kitty_placeholders(
                Rect::new(x, 0, 2, 1),
                ID_TITLE_LOGO,
                self.theme.surface_bg_bar(),
            );
            x += 3; // 2 logo cols + 1 breathing-room space
        }
        x += self.screen.put_str(
            x,
            0,
            bar.w.saturating_sub(x),
            " DiffBandit ",
            Style::default()
                .fg(self.theme.bg_bar)
                .bg(self.theme.accent)
                .bold(),
        );
        x += self.screen.put_str(
            x,
            0,
            bar.w.saturating_sub(x),
            &vcs_badge,
            Style::default()
                .fg(self.theme.bg_bar)
                .bg(self.theme.accent_alt)
                .bold(),
        );
        x += self.screen.put_str(
            x,
            0,
            bar.w.saturating_sub(x),
            &repo_name,
            Style::default().fg(self.theme.fg).bg(self.theme.bg_bar).bold(),
        );
        x += self.screen.put_str(
            x,
            0,
            bar.w.saturating_sub(x),
            &scope_lbl,
            Style::default().fg(self.theme.fg_muted).bg(self.theme.bg_alt),
        );
        x += 1;
        x += self.screen.put_str(x, 0, bar.w.saturating_sub(x), &file_stat, base);
        x += self.screen.put_str(
            x,
            0,
            bar.w.saturating_sub(x),
            &hunk_stat,
            Style::default().fg(self.theme.warn).bg(self.theme.bg_bar),
        );
        if !counts_stat.is_empty() {
            let counts_fg = if self.repo_summary.conflicted_count > 0 {
                self.theme.error
            } else {
                self.theme.ok
            };
            x += self.screen.put_str(
                x,
                0,
                bar.w.saturating_sub(x),
                &counts_stat,
                Style::default().fg(counts_fg).bg(self.theme.bg_bar),
            );
        }
        let right_info = format!("{fold_stat}{lock_stat}{gfx_stat}");
        let rx = bar.w.saturating_sub(right_info.len() as u16);
        if rx > x {
            let mut cur_x = rx;
            if !fold_stat.is_empty() {
                cur_x += self.screen.put_str(
                    cur_x,
                    0,
                    bar.w.saturating_sub(cur_x),
                    &fold_stat,
                    Style::default()
                        .fg(self.theme.accent_alt)
                        .bg(self.theme.bg_bar)
                        .bold(),
                );
            }
            cur_x += self.screen.put_str(
                cur_x,
                0,
                bar.w.saturating_sub(cur_x),
                lock_stat,
                Style::default()
                    .fg(if self.scroll_lock {
                        self.theme.ok
                    } else {
                        self.theme.warn
                    })
                    .bg(self.theme.bg_bar),
            );
            self.screen.put_str(
                cur_x,
                0,
                bar.w.saturating_sub(cur_x),
                gfx_stat,
                Style::default().fg(self.theme.accent).bg(self.theme.bg_bar),
            );
        }
    }

    fn render_sidebar(&mut self) {
        let sb = self.layout.sidebar;
        let bg = Style::default().bg(self.theme.bg_alt);
        self.screen.fill_rect(sb, bg);

        let border_color = if self.focus == Focus::Sidebar {
            self.theme.border_focused
        } else {
            self.theme.border
        };
        let (t3, t4) = if self.is_jj() {
            ("3:Bm", "4:Ops")
        } else {
            ("3:Br", "4:St")
        };
        let title = match self.sidebar_tab {
            SidebarTab::Files => {
                if let Some(ref pr) = self.pr_review {
                    let mut flags = String::new();
                    if pr.filter_unviewed_only {
                        flags.push_str(" [unviewed]");
                    }
                    if pr.filter_threads_only {
                        flags.push_str(" [threads]");
                    }
                    format!(
                        "PR #{} Files ({}/{} viewed){flags}",
                        pr.number(),
                        pr.details.viewed_file_count(),
                        pr.details.files.len()
                    )
                } else if !self.file_filter.trim().is_empty() {
                    let vis = panel_tree::visible_file_indices(&self.panel_rows).len();
                    format!(
                        "[1:Files({vis}/{})] [/{}]",
                        self.entries.len(),
                        self.file_filter.trim()
                    )
                } else {
                    format!(
                        "[1:Files({})] 2:Log {t3} {t4} 6:PR",
                        self.entries.len()
                    )
                }
            }
            SidebarTab::Log => format!("1:Files [2:Log({})] {t3} {t4} 6:PR", self.commits.len()),
            SidebarTab::Branches => format!(
                "1:Files 2:Log [{t3}({})] {t4} 6:PR",
                self.branches.len()
            ),
            SidebarTab::Stashes => format!(
                "1:Files 2:Log {t3} [{t4}({})] 6:PR",
                if self.is_jj() {
                    self.ops_view.ops.len()
                } else {
                    self.stashes.len()
                }
            ),
            SidebarTab::Reflog => format!(
                "1:Files 2:Log {t3} {t4} [Reflog({})]",
                self.reflog_view.entries.len()
            ),
            SidebarTab::Prs => format!("1:Files 2:Log {t3} {t4} [6:PRs({})]", self.pr_view.prs.len()),
        };
        self.screen.draw_box(
            sb,
            &title,
            Style::default().fg(border_color).bg(self.theme.bg_alt),
            Style::default()
                .fg(if self.focus == Focus::Sidebar {
                    self.theme.accent
                } else {
                    self.theme.fg_muted
                })
                .bg(self.theme.bg_alt)
                .bold(),
        );

        let body = self.layout.sidebar_body;
        let max_rows = body.h as usize;
        if max_rows == 0 || body.w == 0 {
            return;
        }

        match self.sidebar_tab {
            SidebarTab::Files => {
                if self.panel_rows.is_empty() {
                    let (msg, fg) = if !self.file_filter.trim().is_empty() {
                        (
                            format!("No files matching '/{}' (Esc)", self.file_filter.trim()),
                            self.theme.warn,
                        )
                    } else {
                        ("Working tree clean".to_string(), self.theme.ok)
                    };
                    self.screen.put_str(
                        body.x + 1,
                        body.y + 1,
                        body.w.saturating_sub(2),
                        &msg,
                        Style::default().fg(fg).bg(self.theme.bg_alt),
                    );
                    return;
                }

                let cur_row = self.selected_row.min(self.panel_rows.len() - 1);
                if cur_row < self.sidebar_scroll {
                    self.sidebar_scroll = cur_row;
                } else if cur_row >= self.sidebar_scroll + max_rows {
                    self.sidebar_scroll = cur_row + 1 - max_rows;
                }
                // Keep a section header just above row 0 visible when scrolled to the first item.
                if self.sidebar_scroll == 1
                    && matches!(self.panel_rows.first(), Some(PanelRow::Section { .. }))
                    && cur_row < max_rows
                {
                    self.sidebar_scroll = 0;
                }

                for row_offset in 0..max_rows {
                    let row_idx = self.sidebar_scroll + row_offset;
                    let Some(panel_row) = self.panel_rows.get(row_idx) else {
                        break;
                    };
                    let y = body.y + row_offset as u16;
                    let is_cursor = row_idx == cur_row;

                    match panel_row {
                        PanelRow::Section { title, count } => {
                            let sec_fg = if *title == "Merge Conflicts" {
                                self.theme.error
                            } else if *title == "Unversioned Files" {
                                self.theme.ok
                            } else {
                                self.theme.accent
                            };
                            let text = format!("▾ {title} ({count})");
                            self.screen.put_str(
                                body.x + 1,
                                y,
                                body.w.saturating_sub(1),
                                &text,
                                Style::default().fg(sec_fg).bg(self.theme.bg_alt).bold(),
                            );
                        }
                        PanelRow::Dir {
                            name,
                            depth,
                            collapsed,
                            file_count,
                            ..
                        } => {
                            let row_bg = if is_cursor {
                                self.theme.bg_selected
                            } else {
                                self.theme.bg_alt
                            };
                            self.screen.fill_rect(
                                Rect::new(body.x, y, body.w, 1),
                                Style::default().bg(row_bg),
                            );
                            let indent = (*depth as u16) * 2;
                            let arrow = if *collapsed { "▸" } else { "▾" };
                            let label = format!("{arrow} {name}/");
                            let x0 = body.x + 1 + indent;
                            let avail = body.w.saturating_sub(1 + indent);
                            let nw = self.screen.put_str(
                                x0,
                                y,
                                avail,
                                &label,
                                Style::default()
                                    .fg(if is_cursor {
                                        self.theme.fg
                                    } else {
                                        self.theme.accent_alt
                                    })
                                    .bg(row_bg)
                                    .bold(),
                            );
                            if *collapsed && avail > nw + 2 {
                                let badge = format!(" ({file_count})");
                                self.screen.put_str(
                                    x0 + nw,
                                    y,
                                    avail.saturating_sub(nw),
                                    &badge,
                                    Style::default().fg(self.theme.fg_muted).bg(row_bg),
                                );
                            }
                        }
                        PanelRow::File {
                            entry_index,
                            name,
                            dir_hint,
                            depth,
                        } => {
                            let Some(entry) = self.entries.get(*entry_index) else {
                                continue;
                            };
                            let is_open_file = *entry_index == self.selected_file;
                            let row_bg = if is_cursor {
                                self.theme.bg_selected
                            } else {
                                self.theme.bg_alt
                            };
                            self.screen.fill_rect(
                                Rect::new(body.x, y, body.w, 1),
                                Style::default().bg(row_bg),
                            );

                            let status_color = match entry.status {
                                diffbandit_vcs::FileStatus::Added
                                | diffbandit_vcs::FileStatus::Untracked => self.theme.ok,
                                diffbandit_vcs::FileStatus::Deleted
                                | diffbandit_vcs::FileStatus::Conflicted => self.theme.error,
                                _ => self.theme.accent,
                            };
                            let marker = if is_open_file { "▎" } else { " " };
                            self.screen.put_str(
                                body.x,
                                y,
                                1,
                                marker,
                                Style::default().fg(self.theme.accent).bg(row_bg),
                            );
                            let indent = (*depth as u16) * 2;
                            let x0 = body.x + 1 + indent;
                            let avail = body.w.saturating_sub(1 + indent);
                            let (prefix, pr_right_badge) = if let Some(ref pr) = self.pr_review {
                                let vs = pr.details.file_viewed_state(&entry.path);
                                let unres = pr.details.unresolved_threads_for_file(&entry.path);
                                let staged = pr.staged.count_for_file(&entry.path);
                                let mut badge = String::new();
                                if unres > 0 {
                                    badge.push_str(&format!(" ◆{unres}"));
                                }
                                if staged > 0 {
                                    badge.push_str(&format!(" ✎{staged}"));
                                }
                                (format!("{} {} ", vs.checkbox(), entry.status.code()), badge)
                            } else {
                                let local_cnt = self.local_review.review.count_for_file(&entry.path);
                                let badge = if local_cnt > 0 {
                                    format!(" ✎{local_cnt}")
                                } else {
                                    String::new()
                                };
                                (
                                    format!("{} {} ", entry.stage.glyph(), entry.status.code()),
                                    badge,
                                )
                            };
                            let prefix_fg = if let Some(ref pr) = self.pr_review {
                                match pr.details.file_viewed_state(&entry.path) {
                                    PrFileViewedState::Viewed => self.theme.ok,
                                    PrFileViewedState::Dismissed => self.theme.warn,
                                    PrFileViewedState::Unviewed => status_color,
                                }
                            } else {
                                status_color
                            };
                            let badge_w = pr_right_badge.chars().count() as u16;
                            let text_avail = avail.saturating_sub(badge_w);
                            let pw = self.screen.put_str(
                                x0,
                                y,
                                text_avail,
                                &prefix,
                                Style::default().fg(prefix_fg).bg(row_bg),
                            );
                            let nw = self.screen.put_str(
                                x0 + pw,
                                y,
                                text_avail.saturating_sub(pw),
                                name,
                                Style::default()
                                    .fg(if is_cursor || is_open_file {
                                        self.theme.fg
                                    } else {
                                        self.theme.fg_muted
                                    })
                                    .bg(row_bg),
                            );
                            if !dir_hint.is_empty() && text_avail > pw + nw + 2 {
                                let hint = format!(" {dir_hint}");
                                self.screen.put_str(
                                    x0 + pw + nw,
                                    y,
                                    text_avail.saturating_sub(pw + nw),
                                    &hint,
                                    Style::default().fg(self.theme.fg_dim).bg(row_bg),
                                );
                            }
                            if badge_w > 0 && avail >= badge_w {
                                self.screen.put_str(
                                    body.x + body.w.saturating_sub(badge_w),
                                    y,
                                    badge_w,
                                    &pr_right_badge,
                                    Style::default().fg(self.theme.warn).bg(row_bg).bold(),
                                );
                            }
                        }
                    }
                }
                // Pinned PR Review Progress & Controls Card at bottom of Files sidebar.
                if let Some(ref pr) = self.pr_review {
                    if body.h >= 6 {
                        let card_y = body.y + body.h.saturating_sub(3);
                        let card_rect = Rect::new(body.x, card_y, body.w, 3);
                        let card_bg = self.theme.bg_bar;
                        self.screen.fill_rect(card_rect, Style::default().bg(card_bg));
                        let viewed = pr.details.viewed_file_count();
                        let total = pr.details.files.len().max(1);
                        let bar_len = 8usize;
                        let filled = (viewed * bar_len + total / 2) / total;
                        let bar_str = format!(
                            "{}{}",
                            "█".repeat(filled.min(bar_len)),
                            "░".repeat(bar_len.saturating_sub(filled))
                        );
                        let staged_n = pr.staged.comments.len();
                        let line1 = format!(
                            "PR #{} {bar_str} {viewed}/{} · ✎{staged_n}",
                            pr.number(),
                            pr.details.files.len()
                        );
                        let line2 = format!(
                            "Scope: {} (m / ]m [m)",
                            pr.scope_mode.label(&pr.details.commits)
                        );
                        let line3 = "v:view V:next u:unv t:thr S:submit";
                        let cw = body.w.saturating_sub(2);
                        self.screen.put_str(
                            body.x + 1,
                            card_y,
                            cw,
                            &line1,
                            Style::default()
                                .fg(if staged_n > 0 { self.theme.warn } else { self.theme.ok })
                                .bg(card_bg)
                                .bold(),
                        );
                        self.screen.put_str(
                            body.x + 1,
                            card_y + 1,
                            cw,
                            &line2,
                            Style::default().fg(self.theme.accent).bg(card_bg),
                        );
                        self.screen.put_str(
                            body.x + 1,
                            card_y + 2,
                            cw,
                            line3,
                            Style::default().fg(self.theme.fg_dim).bg(card_bg),
                        );
                    }
                } else if let Some(ref op) = self.in_progress_op {
                    if body.h >= 6 {
                        let card_y = body.y + body.h.saturating_sub(3);
                        let card_rect = Rect::new(body.x, card_y, body.w, 3);
                        let card_bg = self.theme.bg_bar;
                        self.screen.fill_rect(card_rect, Style::default().bg(card_bg));
                        let step = match (op.step, op.total) {
                            (Some(s), Some(t)) => format!(" {s}/{t}"),
                            _ => String::new(),
                        };
                        let avail_w = body.w.saturating_sub(2) as usize;
                        let sha_inline = op
                            .stopped_sha
                            .as_deref()
                            .map(|s| format!(" ({s})"))
                            .unwrap_or_default();
                        let (line1, sha_shown_on_line1, fg1) = if op.conflicts > 0 {
                            let noun = if op.conflicts == 1 {
                                "conflict"
                            } else {
                                "conflicts"
                            };
                            let full = format!(
                                "⚡ {}{step}{sha_inline} · {} {noun}",
                                op.kind.label(),
                                op.conflicts
                            );
                            if full.chars().count() <= avail_w {
                                (full, !sha_inline.is_empty(), self.theme.error)
                            } else {
                                (
                                    format!(
                                        "⚡ {}{step} · {} {noun}",
                                        op.kind.label(),
                                        op.conflicts
                                    ),
                                    false,
                                    self.theme.error,
                                )
                            }
                        } else {
                            (
                                format!("✓ {}{step} ready to continue", op.kind.label()),
                                false,
                                self.theme.ok,
                            )
                        };
                        self.screen.put_str(
                            body.x + 1,
                            card_y,
                            body.w.saturating_sub(2),
                            &line1,
                            Style::default().fg(fg1).bg(card_bg).bold(),
                        );
                        let actions = if op.can_skip {
                            "gc Continue │ gs Skip │ ga Abort"
                        } else {
                            "gc Continue │ ga Abort"
                        };
                        self.screen.put_str(
                            body.x + 1,
                            card_y + 1,
                            body.w.saturating_sub(2),
                            actions,
                            Style::default().fg(self.theme.warn).bg(card_bg),
                        );
                        let detail = match (
                            (!sha_shown_on_line1)
                                .then_some(op.stopped_sha.as_deref())
                                .flatten(),
                            op.stopped_subject.as_deref(),
                        ) {
                            (Some(s), Some(subj)) => Some(format!("{s} {subj}")),
                            (Some(s), None) => Some(s.to_string()),
                            (None, Some(subj)) => Some(subj.to_string()),
                            (None, None) => None,
                        };
                        if let Some(ref text) = detail {
                            self.screen.put_str(
                                body.x + 1,
                                card_y + 2,
                                body.w.saturating_sub(2),
                                text,
                                Style::default().fg(self.theme.fg_dim).bg(card_bg),
                            );
                        }
                    }
                }
            }
            SidebarTab::Log => {
                if self.selected_commit < self.log_scroll {
                    self.log_scroll = self.selected_commit;
                } else if self.selected_commit >= self.log_scroll + max_rows {
                    self.log_scroll = self.selected_commit + 1 - max_rows;
                }

                for row in 0..max_rows {
                    let idx = self.log_scroll + row;
                    let Some(commit) = self.commits.get(idx) else { break };
                    let y = body.y + row as u16;
                    let selected = idx == self.selected_commit;
                    let row_bg = if selected {
                        self.theme.bg_selected
                    } else {
                        self.theme.bg_alt
                    };
                    self.screen
                        .fill_rect(Rect::new(body.x, y, body.w, 1), Style::default().bg(row_bg));
                    let hash = format!("{} ", commit.short_hash);
                    let hw = self.screen.put_str(
                        body.x,
                        y,
                        body.w,
                        &hash,
                        Style::default().fg(self.theme.warn).bg(row_bg),
                    );
                    self.screen.put_str(
                        body.x + hw,
                        y,
                        body.w.saturating_sub(hw),
                        &commit.subject,
                        Style::default()
                            .fg(if selected { self.theme.fg } else { self.theme.fg_muted })
                            .bg(row_bg),
                    );
                }
            }
            SidebarTab::Branches => {
                if self.branches.is_empty() {
                    self.screen.put_str(
                        body.x + 1,
                        body.y + 1,
                        body.w.saturating_sub(2),
                        "No branches",
                        Style::default().fg(self.theme.fg_muted).bg(self.theme.bg_alt),
                    );
                    return;
                }
                if self.selected_branch < self.branches_scroll {
                    self.branches_scroll = self.selected_branch;
                } else if self.selected_branch >= self.branches_scroll + max_rows {
                    self.branches_scroll = self.selected_branch + 1 - max_rows;
                }
                for row in 0..max_rows {
                    let idx = self.branches_scroll + row;
                    let Some(br) = self.branches.get(idx) else { break };
                    let y = body.y + row as u16;
                    let selected = idx == self.selected_branch;
                    let row_bg = if selected {
                        self.theme.bg_selected
                    } else {
                        self.theme.bg_alt
                    };
                    self.screen
                        .fill_rect(Rect::new(body.x, y, body.w, 1), Style::default().bg(row_bg));
                    let prefix = if br.is_current { "* " } else { "  " };
                    let name_fg = if br.is_current {
                        self.theme.ok
                    } else if br.is_remote {
                        self.theme.accent_alt
                    } else if selected {
                        self.theme.fg
                    } else {
                        self.theme.fg_muted
                    };
                    let mut st = Style::default().fg(name_fg).bg(row_bg);
                    if br.is_current {
                        st = st.bold();
                    }
                    let pw = self.screen.put_str(body.x, y, body.w, prefix, st);
                    let nw = self.screen.put_str(
                        body.x + pw,
                        y,
                        body.w.saturating_sub(pw),
                        &br.name,
                        st,
                    );
                    if !br.track.is_empty() && body.w > pw + nw + 2 {
                        let trk = format!(" {}", br.track);
                        self.screen.put_str(
                            body.x + pw + nw,
                            y,
                            body.w.saturating_sub(pw + nw),
                            &trk,
                            Style::default().fg(self.theme.warn).bg(row_bg),
                        );
                    }
                }
            }
            SidebarTab::Stashes => {
                if self.stashes.is_empty() {
                    self.screen.put_str(
                        body.x + 1,
                        body.y + 1,
                        body.w.saturating_sub(2),
                        "No stashes (press Z to stash)",
                        Style::default().fg(self.theme.fg_muted).bg(self.theme.bg_alt),
                    );
                    return;
                }
                if self.selected_stash < self.stashes_scroll {
                    self.stashes_scroll = self.selected_stash;
                } else if self.selected_stash >= self.stashes_scroll + max_rows {
                    self.stashes_scroll = self.selected_stash + 1 - max_rows;
                }
                for row in 0..max_rows {
                    let idx = self.stashes_scroll + row;
                    let Some(st_item) = self.stashes.get(idx) else { break };
                    let y = body.y + row as u16;
                    let selected = idx == self.selected_stash;
                    let row_bg = if selected {
                        self.theme.bg_selected
                    } else {
                        self.theme.bg_alt
                    };
                    self.screen
                        .fill_rect(Rect::new(body.x, y, body.w, 1), Style::default().bg(row_bg));
                    let tag = format!("{} ", st_item.reference);
                    let tw = self.screen.put_str(
                        body.x,
                        y,
                        body.w,
                        &tag,
                        Style::default().fg(self.theme.warn).bg(row_bg),
                    );
                    self.screen.put_str(
                        body.x + tw,
                        y,
                        body.w.saturating_sub(tw),
                        &st_item.message,
                        Style::default()
                            .fg(if selected { self.theme.fg } else { self.theme.fg_muted })
                            .bg(row_bg),
                    );
                }
            }
            SidebarTab::Reflog | SidebarTab::Prs => {}
        }
    }

    fn render_diff_area(&mut self, kitty_prefix: &mut String) {
        let hdr = self.layout.diff_header;
        let hdr_style = Style::default()
            .fg(self.theme.fg_muted)
            .bg(self.theme.bg_alt)
            .bold();
        self.screen.fill_rect(hdr, hdr_style);

        let (pr_left_lbl, pr_right_lbl): (Option<String>, Option<String>) =
            if let (Some(ref pr), Some(path)) = (&self.pr_review, self.current_entry_path()) {
                let s = &pr.details.summary;
                fn short(oid: &str) -> &str {
                    &oid[..oid.len().min(7)]
                }
                match &pr.scope_mode {
                    PrDiffScopeMode::FullPr => (
                        Some(format!("BASE {} ({}) · {path}", s.base_ref, short(&s.base_oid))),
                        Some(format!("HEAD {} ({}) · {path}", s.head_ref, short(&s.head_oid))),
                    ),
                    PrDiffScopeMode::SingleCommit(idx) => {
                        let c_lbl = pr
                            .details
                            .commits
                            .get(*idx)
                            .map(|c| format!("{} {} · {path}", c.short_oid, c.headline))
                            .unwrap_or_else(|| format!("COMMIT · {path}"));
                        (Some(format!("PARENT · {path}")), Some(c_lbl))
                    }
                    PrDiffScopeMode::SinceLastReview(oid) => (
                        Some(format!("LAST REVIEW ({}) · {path}", short(oid))),
                        Some(format!("HEAD {} ({}) · {path}", s.head_ref, short(&s.head_oid))),
                    ),
                }
            } else {
                (None, None)
            };
        let (left_lbl, right_lbl) = match (&pr_left_lbl, &pr_right_lbl, &self.loaded) {
            (Some(l), Some(r), _) => (l.as_str(), r.as_str()),
            (_, _, Some(l)) => (l.left_label.as_str(), l.right_label.as_str()),
            _ => ("(no file selected)", ""),
        };
        let left_focused = self.focus == Focus::Diff && self.active_side == DiffSide::Left;
        let right_focused = self.focus == Focus::Diff && self.active_side == DiffSide::Right;
        self.screen.put_str(
            self.layout.left_code.x + 1,
            hdr.y,
            self.layout.left_code.w.saturating_sub(1),
            left_lbl,
            if left_focused {
                Style::default()
                    .fg(self.theme.accent)
                    .bg(self.theme.bg_alt)
                    .bold()
            } else {
                hdr_style
            },
        );
        self.screen.put_str(
            self.layout.gutter.x + self.layout.gutter.w / 2,
            hdr.y,
            1,
            "≈",
            Style::default().fg(self.theme.accent).bg(self.theme.bg_alt),
        );
        self.screen.put_str(
            self.layout.right_code.x + 1,
            hdr.y,
            self.layout.right_code.w.saturating_sub(1),
            right_lbl,
            if right_focused {
                Style::default()
                    .fg(self.theme.accent)
                    .bg(self.theme.bg_alt)
                    .bold()
            } else {
                hdr_style
            },
        );
        let mut header_tags: Vec<(String, Style)> = Vec::new();
        if self.use_kitty && self.image_view.active {
            header_tags.push((
                " [image · x:hex] ".to_string(),
                Style::default()
                    .fg(self.theme.accent_alt)
                    .bg(self.theme.bg_alt)
                    .bold(),
            ));
        } else if self.hex_active {
            header_tags.push((
                " [hex] ".to_string(),
                Style::default()
                    .fg(self.theme.warn)
                    .bg(self.theme.bg_alt)
                    .bold(),
            ));
        }
        if self.ignore_whitespace {
            header_tags.push((
                " [ws-ign] ".to_string(),
                Style::default()
                    .fg(self.theme.accent)
                    .bg(self.theme.bg_alt)
                    .bold(),
            ));
        }
        if self.structured_active || self.structured_available {
            let tag = if self.structured_active {
                format!(
                    " [smart: {} · x:raw] ",
                    self.structured_summary.as_deref().unwrap_or("structured")
                )
            } else {
                " [x:smart] ".to_string()
            };
            let st = if self.structured_active {
                Style::default()
                    .fg(self.theme.accent_alt)
                    .bg(self.theme.bg_alt)
                    .bold()
            } else {
                Style::default()
                    .fg(self.theme.fg_dim)
                    .bg(self.theme.bg_alt)
            };
            header_tags.push((tag, st));
        }
        let mut right_cursor_x = self.layout.right_code.x + self.layout.right_code.w;
        for (tag, st) in header_tags.into_iter().rev() {
            let tw = tag.chars().count() as u16;
            if right_cursor_x >= self.layout.right_code.x + tw + 4 {
                right_cursor_x -= tw;
                self.screen.put_str(right_cursor_x, hdr.y, tw, &tag, st);
            }
        }

        let rows = self.layout.left_code.h as usize;
        if rows == 0 {
            return;
        }

        if self.use_kitty && self.image_view.active {
            let x0 = self.layout.left_minimap.x.min(self.layout.left_code.x);
            let x1 = (self.layout.right_minimap.x + self.layout.right_minimap.w)
                .max(self.layout.right_code.x + self.layout.right_code.w);
            let area = Rect::new(
                x0,
                self.layout.left_code.y,
                x1.saturating_sub(x0),
                self.layout.left_code.h,
            );
            self.image_view.render(
                &mut self.screen,
                area,
                self.cell,
                self.colorspace,
                &self.theme,
                self.in_tmux,
                kitty_prefix,
            );
            return;
        }

        let active_chunk = (self.current_hunk > 0).then_some(self.current_hunk);
        let left_top_row = self.left_row_map.line_to_row(self.left_topline);
        let right_top_row = self.right_row_map.line_to_row(self.right_topline);
        let view = Viewport {
            left_topline: left_top_row as f64,
            right_topline: right_top_row as f64,
            rows,
            active_chunk,
            mirror: false,
        };
        let active_move = self.active_move_id();
        let display_moves: Vec<MovedBlock> = if self.detect_moved && !self.moves.is_empty() {
            self.moves
                .iter()
                .map(|m| {
                    let mut dm = m.clone();
                    let ls = self.left_row_map.line_to_row(m.left.start);
                    let le = self.left_row_map.line_to_row(m.left.start + m.left.count.saturating_sub(1));
                    let rs = self.right_row_map.line_to_row(m.right.start);
                    let re = self.right_row_map.line_to_row(m.right.start + m.right.count.saturating_sub(1));
                    dm.left = diffbandit_diff::HunkSide::new(ls, le.saturating_sub(ls) + 1);
                    dm.right = diffbandit_diff::HunkSide::new(rs, re.saturating_sub(rs) + 1);
                    dm
                })
                .collect()
        } else {
            Vec::new()
        };
        self.visible_ribbons =
            ribbons_from_hunks_and_moves(&self.display_hunks, &display_moves, view, active_move);

        // Render both document panes + line number strips.
        self.render_code_pane(true);
        self.render_code_pane(false);

        // Render center bezier ribbon gutter + pixel minimaps (Kitty or cell fallback).
        if self.use_kitty
            && !self.show_help
            && !self.commit_modal.open
            && !self.prompt_modal.open
            && !self.file_actions_modal.open
            && !self.choice_modal.open
            && !self.pr_review.as_ref().is_some_and(|p| p.modal.is_some())
        {
            self.render_kitty_gfx(kitty_prefix, rows, active_chunk);
        } else {
            self.render_cell_gutter(rows, active_chunk);
            self.render_cell_minimaps(rows, active_chunk);
        }

        // Seamless fold band across the center gutter on rows where both sides
        // display an aligned closed fold banner (preserves crossing ribbons).
        if !self.left_row_map.is_identity() || !self.right_row_map.is_identity() {
            for row in 0..rows {
                let l_is_fold = matches!(
                    self.left_row_map.row_to_entry(left_top_row + row),
                    RowEntry::Fold { .. }
                );
                let r_is_fold = matches!(
                    self.right_row_map.row_to_entry(right_top_row + row),
                    RowEntry::Fold { .. }
                );
                if l_is_fold && r_is_fold {
                    self.screen.recolor_row_bg(
                        self.layout.gutter,
                        row as u16,
                        self.theme.surface_bg(),
                        Some(self.theme.fold_bg),
                    );
                }
            }
        }
    }

    fn render_code_pane(&mut self, is_left: bool) {
        let code_rect = if is_left {
            self.layout.left_code
        } else {
            self.layout.right_code
        };
        let num_rect = if is_left {
            self.layout.left_nums
        } else {
            self.layout.right_nums
        };
        let row_map = if is_left {
            &self.left_row_map
        } else {
            &self.right_row_map
        };
        let topline = if is_left {
            self.left_topline
        } else {
            self.right_topline
        };
        let top_row = row_map.line_to_row(topline);
        let cursor_line = if is_left {
            self.left_cursor
        } else {
            self.right_cursor
        };
        let pane_focused = self.focus == Focus::Diff
            && ((is_left && self.active_side == DiffSide::Left)
                || (!is_left && self.active_side == DiffSide::Right));
        let lines = if is_left {
            &self.left_lines
        } else {
            &self.right_lines
        };
        let tokens = if is_left {
            &self.left_tokens
        } else {
            &self.right_tokens
        };

        for row in 0..(code_rect.h as usize) {
            let y = code_rect.y + row as u16;
            let disp_row = top_row + row;
            let line_num = match row_map.row_to_entry(disp_row) {
                RowEntry::Fold { start, count, .. } => {
                    let is_cursor_row = pane_focused && cursor_line == start;
                    paint_fold_num_cell(&mut self.screen, num_rect, y, is_cursor_row, &self.theme);
                    paint_fold_code_row(
                        &mut self.screen,
                        code_rect,
                        y,
                        count,
                        is_cursor_row,
                        &self.theme,
                    );
                    continue;
                }
                RowEntry::Line(ln) => ln,
            };
            let Some(line) = lines.get(line_num - 1) else {
                self.screen.fill_rect(
                    Rect::new(code_rect.x, y, code_rect.w, 1),
                    Style::default().bg(self.theme.bg),
                );
                self.screen.fill_rect(
                    Rect::new(num_rect.x, y, num_rect.w, 1),
                    Style::default().bg(self.theme.bg),
                );
                continue;
            };

            let mut inside_hunk: Option<&Hunk> = None;
            let mut anchor_ul: Option<HunkKind> = None;
            for h in &self.hunks {
                let side = if is_left { h.left } else { h.right };
                if side.count > 0 && line_num >= side.start && line_num < side.start + side.count {
                    inside_hunk = Some(h);
                } else if side.count == 0 && side.start == line_num {
                    anchor_ul = Some(h.kind);
                }
            }

            let effective_kind = inside_hunk.map(|h| {
                if let Some(subs) = h.sub_hunks.as_ref() {
                    for sh in subs {
                        let side = if is_left { sh.left } else { sh.right };
                        if side.count > 0 && line_num >= side.start && line_num < side.start + side.count {
                            return sh.kind;
                        }
                    }
                }
                h.kind
            });
            let inside_move: Option<&MovedBlock> = if self.detect_moved {
                self.moves.iter().find(|m| {
                    let side = if is_left { m.left } else { m.right };
                    side.count > 0 && line_num >= side.start && line_num < side.start + side.count
                })
            } else {
                None
            };
            let base_band_bg = if inside_move.is_some() {
                self.theme.move_bg
            } else {
                match effective_kind {
                    Some(HunkKind::Add) => self.theme.ribbons.add.fill,
                    Some(HunkKind::Delete) => self.theme.ribbons.delete.fill,
                    Some(HunkKind::Change) => self.theme.ribbons.change.fill,
                    None => self.theme.bg,
                }
            };
            let is_cursor_row = pane_focused && line_num == cursor_line;
            let pr_side = if is_left {
                PrDiffSide::Left
            } else {
                PrDiffSide::Right
            };
            let in_visual_range = if let Some(ref pr) = self.pr_review {
                pr.visual_range(pr_side, cursor_line)
                    .is_some_and(|(s, e)| line_num >= s && line_num <= e)
            } else {
                self.local_review
                    .visual_range(pr_side, cursor_line)
                    .is_some_and(|(s, e)| line_num >= s && line_num <= e)
            };
            let band_bg = if in_visual_range {
                base_band_bg.mix(self.theme.accent, 0.28)
            } else if is_cursor_row {
                base_band_bg.mix(self.theme.fg, 0.08)
            } else {
                base_band_bg
            };

            let ul_color = anchor_ul.map(|k| match k {
                HunkKind::Add => self
                    .theme
                    .ribbons
                    .add
                    .insertion
                    .unwrap_or(self.theme.ribbons.add.fill),
                HunkKind::Delete => self
                    .theme
                    .ribbons
                    .delete
                    .insertion
                    .unwrap_or(self.theme.ribbons.delete.fill),
                HunkKind::Change => self.theme.ribbons.change.fill,
            });

            // Line number cell (highlighted on cursor row; right gutter carries
            // per-hunk staged indicator `▎` matching diffbandit.nvim)
            let hunk_stage = inside_hunk.and_then(|h| {
                self.hunk_stage_states
                    .get(h.index.saturating_sub(1))
                    .copied()
            });
            let digits = (num_rect.w as usize).saturating_sub(2).max(1);
            let custom_num = if is_left {
                self.left_display_nums.get(line_num - 1)
            } else {
                self.right_display_nums.get(line_num - 1)
            };
            let num_str = if let Some(lbl) = custom_num {
                if is_left {
                    format!(" {lbl:>digits$} ")
                } else {
                    format!(" {lbl:<digits$} ")
                }
            } else if is_left {
                format!(" {line_num:>digits$} ")
            } else {
                format!(" {line_num:<digits$} ")
            };
            let mut num_style = Style::default()
                .fg(if is_cursor_row {
                    self.theme.warn
                } else if inside_hunk.is_some_and(|h| h.index == self.current_hunk) {
                    self.theme.fg
                } else {
                    self.theme.fg_dim
                })
                .bg(band_bg);
            if is_cursor_row {
                num_style = num_style.bold();
            }
            if let Some(uc) = ul_color {
                num_style = num_style.ul(uc);
            }
            self.screen
                .put_str(num_rect.x, y, num_rect.w, &num_str, num_style);
            if !is_left {
                if let Some(st @ (HunkStageState::Staged | HunkStageState::Partial)) = hunk_stage {
                    let marker_fg = if st == HunkStageState::Staged {
                        self.theme.ok
                    } else {
                        self.theme.warn
                    };
                    let mut m_style = Style::default().fg(marker_fg).bg(band_bg);
                    if let Some(uc) = ul_color {
                        m_style = m_style.ul(uc);
                    }
                    self.screen.put_str(num_rect.x, y, 1, "▎", m_style);
                }
            }

            // Intra-line word-diff emphasis spans (matching diffbandit.nvim's
            // `session/render.lua`: blue Change + DiffBanditChangeEmphasis on
            // changed words, and green DiffBanditAdd extending to EOL for pure
            // appended suffixes on the right pane).
            let mut spans: Vec<(usize, usize, Rgb)> = Vec::new();
            let mut eol_pad_bg = band_bg;
            if let Some(m) = inside_move {
                if let Some(ref inner) = m.inner_spans {
                    let emph_color = if is_cursor_row {
                        self.theme.move_emph.mix(self.theme.fg, 0.08)
                    } else {
                        self.theme.move_emph
                    };
                    if is_left {
                        if let Some(ls) = inner.left.get(&line_num) {
                            for sp in ls {
                                spans.push((sp.start, sp.end, emph_color));
                            }
                        }
                    } else if let Some(ls) = inner.right.get(&line_num) {
                        for sp in ls {
                            spans.push((sp.start, sp.end, emph_color));
                        }
                    }
                }
            } else if let Some(inner) = inside_hunk.and_then(|h| h.inner_spans.as_ref()) {
                let hunk_kind = effective_kind.unwrap_or(HunkKind::Change);
                let emph_base = match hunk_kind {
                    HunkKind::Add => self.theme.emph_add,
                    HunkKind::Delete => self.theme.emph_delete,
                    HunkKind::Change => self.theme.emph_change,
                };
                let emph_color = if is_cursor_row {
                    emph_base.mix(self.theme.fg, 0.08)
                } else {
                    emph_base
                };
                let add_band = if is_cursor_row {
                    self.theme.ribbons.add.fill.mix(self.theme.fg, 0.08)
                } else {
                    self.theme.ribbons.add.fill
                };
                if is_left {
                    if let Some(ls) = inner.left.get(&line_num) {
                        for sp in ls {
                            spans.push((sp.start, sp.end, emph_color));
                        }
                    }
                } else {
                    let add_col = inner.add_start.get(&line_num).copied();
                    let blue_end = add_col.map_or(line.len(), |c| c.saturating_sub(1));
                    if let Some(ls) = inner.right.get(&line_num) {
                        for sp in ls {
                            let end = sp.end.min(blue_end);
                            if sp.start <= end {
                                spans.push((sp.start, end, emph_color));
                            }
                        }
                    }
                    if let Some(col) = add_col {
                        if col <= line.len() {
                            spans.push((col, line.len(), add_band));
                            eol_pad_bg = add_band;
                        }
                    }
                }
            } else if let Some(h) = inside_hunk.filter(|h| {
                h.inner_spans.is_none()
                    && h.kind == HunkKind::Change
                    && h.left.count > 0
                    && h.right.count > 0
            }) {
                let (side_h, other_h) = if is_left {
                    (h.left, h.right)
                } else {
                    (h.right, h.left)
                };
                let offset = line_num.saturating_sub(side_h.start);
                if offset < other_h.count {
                    let left_idx = h.left.start + offset;
                    let right_idx = h.right.start + offset;
                    if let (Some(lt), Some(rt)) = (
                        self.left_lines.get(left_idx.saturating_sub(1)),
                        self.right_lines.get(right_idx.saturating_sub(1)),
                    ) {
                        let cs = changed_spans(lt, rt);
                        let emph_base = self.theme.emph_change;
                        let emph_color = if is_cursor_row {
                            emph_base.mix(self.theme.fg, 0.08)
                        } else {
                            emph_base
                        };
                        if is_left {
                            for sp in cs.left {
                                spans.push((sp.start, sp.end, emph_color));
                            }
                        } else {
                            let add_band = if is_cursor_row {
                                self.theme.ribbons.add.fill.mix(self.theme.fg, 0.08)
                            } else {
                                self.theme.ribbons.add.fill
                            };
                            let blue_end = cs.add_start.map_or(line.len(), |c| c.saturating_sub(1));
                            for sp in cs.right_changes {
                                let end = sp.end.min(blue_end);
                                if sp.start <= end {
                                    spans.push((sp.start, end, emph_color));
                                }
                            }
                            if let Some(col) = cs.add_start {
                                if col <= line.len() {
                                    spans.push((col, line.len(), add_band));
                                    eol_pad_bg = add_band;
                                }
                            }
                        }
                    }
                }
            }

            let search_pane = if is_left {
                SearchPane::Left
            } else {
                SearchPane::Right
            };
            let search_spans = self.search.line_spans(search_pane, line_num);

            let line_tokens = tokens
                .get(line_num - 1)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let mut col_idx = 0usize;
            let mut written = 0u16;
            let mut byte_idx = 0usize;
            for ch in line.chars() {
                let ch_w = if ch == '\t' { 4 - (col_idx % 4) } else { 1 };
                let col1 = byte_idx + 1;
                let search_hit = search_spans
                    .iter()
                    .find(|s| byte_idx >= s.start_byte && byte_idx < s.end_byte);
                let tok = line_tokens
                    .get(byte_idx)
                    .copied()
                    .unwrap_or(TokenKind::Normal);
                let mut st = if let Some(hit) = search_hit {
                    if hit.is_current {
                        Style::default()
                            .fg(self.theme.search_cur_fg)
                            .bg(self.theme.search_cur_bg)
                            .bold()
                    } else {
                        Style::default()
                            .fg(self.theme.search_fg)
                            .bg(self.theme.search_bg)
                    }
                } else {
                    let cell_bg = spans
                        .iter()
                        .find(|&&(s, e, _)| col1 >= s && col1 <= e)
                        .map_or(band_bg, |&(_, _, c)| c);
                    let mut s = Style::default()
                        .fg(tok.color(&self.theme))
                        .bg(cell_bg);
                    if tok.is_italic() {
                        s = s.italic();
                    }
                    if tok.is_bold() {
                        s = s.bold();
                    }
                    s
                };
                if let Some(uc) = ul_color {
                    st = st.ul(uc);
                }

                for _ in 0..ch_w {
                    if col_idx >= self.hscroll && written < code_rect.w {
                        let g = if ch == '\t' || ch.is_control() {
                            " ".to_string()
                        } else {
                            ch.to_string()
                        };
                        self.screen.set_cell(code_rect.x + written, y, g, st);
                        written += 1;
                    }
                    col_idx += 1;
                }
                byte_idx += ch.len_utf8();
                if written >= code_rect.w {
                    break;
                }
            }

            // Fill remaining line width with semantic band bg (+ green EOL suffix
            // extension when `add_start` is active, matching diffbandit.nvim's hl_eol)
            let mut pad_st = Style::default().bg(eol_pad_bg);
            if let Some(uc) = ul_color {
                pad_st = pad_st.ul(uc);
            }
            for c in written..code_rect.w {
                self.screen.set_cell(code_rect.x + c, y, " ", pad_st);
            }

            // Moved-block inline origin/destination pill on the first line of each move.
            if let Some(m) = inside_move {
                let side = if is_left { m.left } else { m.right };
                if line_num == side.start {
                    let note = if m.exact {
                        if m.indent_only {
                            "indent".to_string()
                        } else {
                            "exact".to_string()
                        }
                    } else if m.edit_count == 1 {
                        "1 edit".to_string()
                    } else {
                        format!("{} edits", m.edit_count)
                    };
                    let pill = if is_left {
                        format!(" ↳ R:{} ({}) ", m.right.start, note)
                    } else {
                        format!(" ↰ L:{} ({}) ", m.left.start, note)
                    };
                    let pw = pill.chars().count() as u16;
                    if pw + 2 <= code_rect.w {
                        let px = code_rect.x + code_rect.w - pw;
                        let st = Style::default()
                            .fg(self.theme.move_badge_fg)
                            .bg(band_bg.mix(self.theme.move_emph, 0.35))
                            .italic();
                        self.screen.put_str(px, y, pw, &pill, st);
                    }
                }
            }

            // Review inline gutter marker & end-of-line comment pill (zero row
            // shift, so Kitty Bezier ribbons & minimaps remain pixel-aligned!).
            let cur_path = self.current_entry_path().unwrap_or("");
            let line_badge = if let Some(ref pr) = self.pr_review {
                pr.badge_for_line(cur_path, pr_side, line_num)
            } else {
                self.local_review.badge_for_line(cur_path, pr_side, line_num)
            };
            if let Some(badge) = line_badge {
                let (glyph, g_fg) = if badge.has_staged {
                    ("✎", self.theme.accent)
                } else if badge.has_unresolved {
                    ("●", self.theme.warn)
                } else {
                    ("✓", self.theme.ok)
                };
                let gx = if is_left {
                    num_rect.x + num_rect.w.saturating_sub(1)
                } else {
                    num_rect.x
                };
                self.screen.put_str(
                    gx,
                    y,
                    1,
                    glyph,
                    Style::default().fg(g_fg).bg(band_bg).bold(),
                );
                if !badge.preview.is_empty() && written + 6 < code_rect.w {
                    let pill = format!(" {} ", badge.preview);
                    let avail_pill = code_rect.w.saturating_sub(written + 2);
                    let pill_w = (pill.chars().count() as u16).min(avail_pill);
                    let pill_bg = if badge.has_staged {
                        self.theme.bg_selected
                    } else if badge.has_unresolved {
                        self.theme.bg_alt.mix(self.theme.warn, 0.16)
                    } else {
                        self.theme.bg_alt
                    };
                    let pill_x = code_rect.x + written + 2;
                    self.screen.put_str(
                        pill_x,
                        y,
                        pill_w,
                        &pill,
                        Style::default().fg(g_fg).bg(pill_bg),
                    );
                }
            }
        }
    }

    fn render_kitty_gfx(
        &mut self,
        kitty_prefix: &mut String,
        rows: usize,
        active_chunk: Option<usize>,
    ) {
        let g = self.layout.gutter;
        let ribbon_key = format!(
            "{}x{}@{}x{}:{}",
            g.w,
            g.h,
            self.cell.w,
            self.cell.h,
            geometry_key(&self.visible_ribbons, self.cell.h)
        );
        if ribbon_key != self.gfx_cache.ribbon_key && g.w > 0 && g.h > 0 {
            let img_pal = self.theme.ribbons.convert(self.colorspace);
            let mut spec = RenderSpec::new(g.w as u32, g.h as u32, self.cell, img_pal);
            spec.curve_w = Some(kitty_divider_px(KITTY_DIVIDER_LINES, self.cell));
            spec.insertion_line = InsertionLineSpec {
                thickness: 1.0 / 14.0,
                offset: 1.0 / 18.0,
            };
            let img = render_ribbons(&self.visible_ribbons, &spec);
            let payload = zlib::compress_zlib(&img.pixels);
            let chunks = kitty::transmit_virtual(&TransmitOptions::direct(
                ID_RIBBONS,
                img.width,
                img.height,
                g.w as u32,
                g.h as u32,
                &payload,
                true,
            ));
            if self.in_tmux {
                kitty_prefix.push_str(&kitty::wrap_tmux_all(&chunks));
            } else {
                for c in chunks {
                    kitty_prefix.push_str(&c);
                }
            }
            self.gfx_cache.ribbon_key = ribbon_key;
            self.gfx_cache.transmitted_any = true;
        }
        self.screen
            .put_kitty_placeholders(g, ID_RIBBONS, self.theme.surface_bg());

        // Left & right pixel-resolution overview minimaps
        let mm_pal = self.theme.minimap.convert(self.colorspace);
        for (is_left, rect, img_id) in [
            (true, self.layout.left_minimap, ID_MM_LEFT),
            (false, self.layout.right_minimap, ID_MM_RIGHT),
        ] {
            if rect.w == 0 || rect.h == 0 {
                continue;
            }
            let total = if is_left {
                self.left_row_map.total_rows(self.left_lines.len())
            } else {
                self.right_row_map.total_rows(self.right_lines.len())
            };
            let top = if is_left {
                self.left_row_map.line_to_row(self.left_topline)
            } else {
                self.right_row_map.line_to_row(self.right_topline)
            };
            let cursor = if is_left {
                Some(self.left_row_map.line_to_row(self.left_cursor))
            } else {
                Some(self.right_row_map.line_to_row(self.right_cursor))
            };
            let key = format!(
                "{}:{}x{}@{}x{}:{}:{}:{}:{:?}:{:?}:f{}",
                self.selected_file,
                rect.w,
                rect.h,
                self.cell.w,
                self.cell.h,
                total,
                top,
                rows,
                cursor,
                active_chunk,
                self.fold_version
            );
            let cache_slot = if is_left {
                &mut self.gfx_cache.left_mm_key
            } else {
                &mut self.gfx_cache.right_mm_key
            };
            if key != *cache_slot {
                let side = if is_left {
                    MinimapSide::Left
                } else {
                    MinimapSide::Right
                };
                let marks = marks_from_hunks(&self.display_hunks, side, active_chunk);
                let img = render_minimap(
                    &marks,
                    &MinimapSpec {
                        cols: rect.w as u32,
                        rows: rect.h as u32,
                        cell: self.cell,
                        total_lines: total.max(1),
                        viewport_top: top as f64,
                        viewport_lines: rows as f64,
                        cursor_line: cursor,
                        palette: mm_pal,
                    },
                );
                let payload = zlib::compress_zlib(&img.pixels);
                let chunks = kitty::transmit_virtual(&TransmitOptions::direct(
                    img_id,
                    img.width,
                    img.height,
                    rect.w as u32,
                    rect.h as u32,
                    &payload,
                    true,
                ));
                if self.in_tmux {
                    kitty_prefix.push_str(&kitty::wrap_tmux_all(&chunks));
                } else {
                    for c in chunks {
                        kitty_prefix.push_str(&c);
                    }
                }
                *cache_slot = key;
                self.gfx_cache.transmitted_any = true;
            }
            self.screen
                .put_kitty_placeholders(rect, img_id, self.theme.surface_bg());
        }
    }

    /// Battle-tested Unicode cell connector renderer (`diffbandit.nvim` port)
    /// with directional wedges (`◥ ◤ ◢ ◣`), native terminal underlines,
    /// vertical rails (`│`), solid change corridors, and collision avoidance.
    fn render_cell_gutter(&mut self, rows: usize, active_chunk: Option<usize>) {
        let g = self.layout.gutter;
        let core_w = (g.w as usize).saturating_sub(2).max(1);
        let left_top_row = self.left_row_map.line_to_row(self.left_topline);
        let right_top_row = self.right_row_map.line_to_row(self.right_topline);
        let mut spec = CellConnectorSpec::new(left_top_row, right_top_row, rows, core_w);
        spec.active_chunk = active_chunk;
        spec.wedge_style = self.wedge_style;
        let frame = render_cell_connector_from_paths(&self.base_paths, &spec);
        paint_cell_connector(&mut self.screen, g, &frame, &self.theme);
    }

    fn render_cell_minimaps(&mut self, rows: usize, active_chunk: Option<usize>) {
        for (is_left, rect) in [
            (true, self.layout.left_minimap),
            (false, self.layout.right_minimap),
        ] {
            if rect.w == 0 || rect.h == 0 {
                continue;
            }
            let total = if is_left {
                self.left_row_map.total_rows(self.left_lines.len()).max(1)
            } else {
                self.right_row_map.total_rows(self.right_lines.len()).max(1)
            };
            let top = if is_left {
                self.left_row_map.line_to_row(self.left_topline)
            } else {
                self.right_row_map.line_to_row(self.right_topline)
            };
            let cursor = if is_left {
                Some(self.left_row_map.line_to_row(self.left_cursor))
            } else {
                Some(self.right_row_map.line_to_row(self.right_cursor))
            };
            let side = if is_left {
                MinimapSide::Left
            } else {
                MinimapSide::Right
            };
            let marks = marks_from_hunks(&self.display_hunks, side, active_chunk);
            paint_cell_minimap(
                &mut self.screen,
                rect,
                &marks,
                total,
                top,
                rows,
                cursor,
                &self.theme,
            );
        }
    }

    fn render_bottom_bar(&mut self) {
        let bar = self.layout.bottom_bar;
        let st = Style::default().fg(self.theme.fg_muted).bg(self.theme.bg_bar);
        self.screen.fill_rect(bar, st);

        if self.search.input_open {
            let prompt = format!(" /{}▌ ", self.search.query);
            let pw = self.screen.put_str(
                0,
                bar.y,
                bar.w,
                &prompt,
                Style::default()
                    .fg(self.theme.fg)
                    .bg(self.theme.bg_selected)
                    .bold(),
            );
            let (count_txt, count_fg) = if self.search.query.is_empty() {
                (" type to search (Enter confirm, Esc cancel) ".to_string(), self.theme.fg_muted)
            } else if let Some((cur, total)) = self.search.current_nav_1based() {
                (format!(" [{cur}/{total} matches]  (Enter confirm, Esc cancel) "), self.theme.ok)
            } else {
                (" [no matches] ".to_string(), self.theme.error)
            };
            self.screen.put_str(
                pw,
                bar.y,
                bar.w.saturating_sub(pw),
                &count_txt,
                Style::default().fg(count_fg).bg(self.theme.bg_bar),
            );
            return;
        }

        if self.filter_bar.active {
            let (kind, _, matched, total) = self.active_filter_info();
            let prompt = format!(" Filter {kind}: {}▌ ", self.filter_bar.query);
            let pw = self.screen.put_str(
                0,
                bar.y,
                bar.w,
                &prompt,
                Style::default()
                    .fg(self.theme.fg)
                    .bg(self.theme.bg_selected)
                    .bold(),
            );
            let (count_txt, count_fg) = if matched > 0 {
                (
                    format!(" [{matched}/{total}]  (Enter keep, Ctrl-u clear, Esc cancel) "),
                    self.theme.ok,
                )
            } else {
                (
                    format!(" [0/{total} matches]  (Esc cancel) "),
                    self.theme.error,
                )
            };
            self.screen.put_str(
                pw,
                bar.y,
                bar.w.saturating_sub(pw),
                &count_txt,
                Style::default().fg(count_fg).bg(self.theme.bg_bar),
            );
            return;
        }

        let (flt_kind, flt_q, flt_m, flt_tot) = self.active_filter_info();
        let has_active_filter = !flt_q.trim().is_empty();

        let left_text = if !self.status_msg.is_empty() {
            format!(" {} ", self.status_msg)
        } else if has_active_filter {
            format!(
                " Filter {flt_kind} '/{}' [{flt_m}/{flt_tot}] │ j/k nav │ Enter open │ / edit │ Esc clear ",
                flt_q.trim()
            )
        } else if !self.search.query.is_empty() {
            match self.search.current_nav_1based() {
                Some((cur, total)) => format!(
                    " /{} [{cur}/{total}] │ n next │ N prev │ Esc clear ",
                    self.search.query
                ),
                None => format!(" /{} [no matches] │ Esc clear ", self.search.query),
            }
        } else if self.rebase_view.is_some() {
            " p pick │ r reword │ s squash │ f fixup │ d drop │ e edit msg │ J/K move │ A autostash │ Enter diff │ x execute │ Esc cancel ".to_string()
        } else if let Some(ref op) = self.in_progress_op {
            let skip_hint = if op.can_skip { " │ gs skip" } else { "" };
            format!(
                " ⚡ {} in progress ({} conflict{}) │ gc continue{skip_hint} │ ga abort │ ]c/[c conflicts │ w save ",
                op.kind.label(),
                op.conflicts,
                if op.conflicts == 1 { "" } else { "s" }
            )
        } else if self.sidebar_tab == SidebarTab::Log {
            if self.is_jj() {
                " j/k nav │ : revset │ / filter │ Enter diff │ n new │ e edit │ d desc │ s squash │ r rebase │ b bm │ y dup │ v rev │ D abandon │ u undo │ 1:Files 3:Bm 4:Ops ".to_string()
            } else {
                " j/k nav │ / filter │ Enter diff │ i rebase │ y pick │ v revert │ X reset │ O reflog │ a all/HEAD │ 1:Files 3:Br 4:St │ q quit ".to_string()
            }
        } else if self.sidebar_tab == SidebarTab::Branches {
            if self.is_jj() {
                " j/k nav │ / filter │ Enter diff │ Space new │ e edit │ m set │ M merge │ r rebase │ t track │ n create │ d del │ D forget │ P push │ u undo │ 1:Files 2:Log 4:Ops ".to_string()
            } else {
                " j/k nav │ / filter │ Enter diff │ Space checkout │ r rebase │ m merge │ n new │ d/D del │ 1:Files 2:Log 4:St │ q quit ".to_string()
            }
        } else if self.sidebar_tab == SidebarTab::Stashes {
            if self.is_jj() {
                " j/k nav │ / filter │ Enter/r restore op │ u jj undo │ Tab details │ R refresh │ 1:Files 2:Log 3:Bm │ q quit ".to_string()
            } else {
                " j/k nav │ / filter │ Enter view diff │ a apply │ p pop │ d drop │ n/Z new │ O reflog │ 1:Files 2:Log 3:Br │ q quit ".to_string()
            }
        } else if self.sidebar_tab == SidebarTab::Reflog {
            " j/k nav │ / filter │ Enter diff vs HEAD │ b rescue branch │ y cherry-pick │ r reset │ Tab files │ 1-4,6:PRs │ q quit ".to_string()
        } else if self.sidebar_tab == SidebarTab::Prs {
            " j/k nav │ f/[/] filter tab │ / search │ Tab files │ Enter review PR │ C checkout │ gx web │ R reload │ 1-4 tabs │ q quit ".to_string()
        } else if let Some(ref pr) = self.pr_review {
            let staged_n = pr.staged.comments.len();
            if pr.visual_anchor.is_some() {
                " VISUAL RANGE: j/k extend │ c stage comment │ s stage suggestion │ Esc cancel ".to_string()
            } else if self.focus == Focus::Sidebar {
                format!(" PR #{} │ v viewed │ V viewed+next │ u unviewed │ t threads │ m scope │ ]m/[m commit │ T inbox │ P overview │ X checks │ S submit ({staged_n}) │ Esc PRs ", pr.number())
            } else {
                format!(" PR #{} │ c comment │ s suggest │ V range │ Enter/K thread │ ]t/[t next thread │ v viewed │ m scope │ T inbox │ P info │ X CI │ S submit ({staged_n}) ", pr.number())
            }
        } else if self.folder_view.is_some() && !self.folder_child_active {
            if self.filter_bar.active {
                format!(" /{}█  (Enter accept, Esc clear) ", self.filter_bar.query)
            } else if self.editable_right {
                " Folder Edit │ j/k nav │ Enter/o open │ Space/za/zR/zM fold │ ]c/[c diff │ s filter │ / fuzzy │ << take left │ u undo │ R refresh │ q quit ".to_string()
            } else {
                " Folder Diff │ j/k nav │ Enter/o open │ Space/za/zR/zM fold │ ]c/[c diff │ s filter │ / fuzzy │ R refresh │ q quit ".to_string()
            }
        } else if self.folder_child_active {
            if self.editable_right {
                " Folder File (edit) │ ]c/[c hunk │ >> apply left │ g> keep only hunk │ u undo │ gzw ws │ q back to folder ".to_string()
            } else {
                " Folder File │ j/k cursor │ ]c/[c hunk │ gzf fold │ gzw ws │ / search │ q back to folder ".to_string()
            }
        } else if self.merge_view.is_some() {
            " ]c/[c conflict │ >>/gl local │ <</gr remote │ gb/gB both │ gs/gS simple │ gzh/gzl/gza panes │ u/C-r undo │ w save │ q quit ".to_string()
        } else if let Some(prev) = self.return_tab {
            let back_lbl = match prev {
                SidebarTab::Log => "Esc back to Commit Graph",
                SidebarTab::Branches => "Esc back to Branches",
                SidebarTab::Stashes => "Esc back to Stashes",
                SidebarTab::Reflog => "Esc back to Reflog",
                SidebarTab::Prs => "Esc back to Pull Requests",
                SidebarTab::Files => "Esc back",
            };
            format!(" {back_lbl} │ j/k nav │ ]c/[c hunk │ ]f/[f file │ / search │ 1:Files 2:Log 3:Br 4:St │ q quit ")
        } else if self.local_review.visual_anchor.is_some() {
            " VISUAL RANGE: j/k extend │ c/gc add comment │ s/gs add suggestion │ Esc cancel ".to_string()
        } else if self.focus == Focus::Sidebar {
            match self.sidebar_tab {
                SidebarTab::Branches => " j/k nav │ Enter checkout │ c compare │ n new │ m merge │ d/D delete │ f fetch │ p pull │ P push │ 1-4 tabs │ q quit ".to_string(),
                SidebarTab::Stashes => " j/k nav │ Enter inspect │ a apply │ p pop │ d drop │ Z new stash │ 1-4 tabs │ g? help │ q quit ".to_string(),
                _ if !self.local_review.review.comments.is_empty() => format!(
                    " j/k nav │ Space stage │ cc commit │ ✎{} comments: T inbox │ gy copy │ gR export │ 1-4 tabs │ g? help │ q quit ",
                    self.local_review.review.comments.len()
                ),
                _ => " j/k nav │ h/l/za fold │ t tree │ a actions │ Space stage │ Z stash │ f/p/P sync │ cc commit │ 1-4 tabs │ g? help │ q quit ".to_string(),
            }
        } else if !self.local_review.review.comments.is_empty() {
            format!(
                " j/k cursor │ ]c/[c hunk │ gc comment │ gs suggest │ V range │ T inbox (✎{}) │ ]t/[t jump │ gy copy │ gR export │ q quit ",
                self.local_review.review.comments.len()
            )
        } else {
            " j/k cursor │ ]c/[c hunk │ ]f/[f file │ Space stage │ >> apply │ gc comment │ V range │ / search │ C panel │ g? help │ q quit ".to_string()
        };
        let fg = if self.status_msg.starts_with("error") || self.status_msg.contains("failed") {
            self.theme.error
        } else if !self.status_msg.is_empty() {
            self.theme.ok
        } else {
            self.theme.fg_muted
        };
        self.screen
            .put_str(0, bar.y, bar.w, &left_text, Style::default().fg(fg).bg(self.theme.bg_bar));

        // Show pending multi-key chord (Vim-style showcmd) on bottom right.
        if !self.pending_keys.is_empty() {
            let disp = self.pending_keys.replace('\x17', "^W");
            let tag = format!(" {disp} ");
            let rx = bar.w.saturating_sub(tag.len() as u16);
            self.screen.put_str(
                rx,
                bar.y,
                tag.len() as u16,
                &tag,
                Style::default()
                    .fg(self.theme.bg_bar)
                    .bg(self.theme.warn)
                    .bold(),
            );
        }
    }

    fn render_commit_modal(&mut self) {
        let title = if self.commit_modal.amend {
            "Commit Message [AMEND] (Enter commit, Ctrl-A toggle amend, Esc cancel)"
        } else {
            "Commit Message (Enter commit, Ctrl-A amend, Esc cancel)"
        };
        Self::render_input_modal(&mut self.screen, &self.theme, title, &self.commit_modal.message);
    }

    fn render_prompt_modal(&mut self) {
        let title: String = match &self.prompt_modal.kind {
            Some(PromptKind::NewBranch) if self.is_jj() => {
                "New Bookmark Name at @ (Enter create, Esc cancel)".to_string()
            }
            Some(PromptKind::NewBranch) => {
                "New Branch Name (Enter create & switch, Esc cancel)".to_string()
            }
            Some(PromptKind::NewStash {
                include_untracked: true,
            }) => "Stash Message [+untracked] (Enter stash, Ctrl-U toggle -u, Esc cancel)".to_string(),
            Some(PromptKind::NewStash {
                include_untracked: false,
            }) => "Stash Message (Enter stash, Ctrl-U include untracked, Esc cancel)".to_string(),
            Some(PromptKind::JjDescribe { short, .. }) => {
                format!("Describe Change {short} (Enter save, Esc cancel)")
            }
            Some(PromptKind::JjRevset) => {
                "jj Revset (blank=default, e.g. all() / mutable() / conflicts() / trunk()..@)"
                    .to_string()
            }
            Some(PromptKind::JjRebaseOnto { short, .. }) => {
                format!("Rebase {short} onto Revset / Bookmark (Enter rebase, Esc cancel)")
            }
            Some(PromptKind::JjBookmarkAt { short, .. }) => {
                format!("Set / Create Bookmark at {short} (Enter save, Esc cancel)")
            }
            Some(PromptKind::ReflogRescueBranch { short, .. }) => {
                format!("Rescue Branch Name at {short} (non-destructive, Enter create, Esc cancel)")
            }
            None => "Input".to_string(),
        };
        Self::render_input_modal(&mut self.screen, &self.theme, &title, &self.prompt_modal.input);
    }

    /// Centered text input box. Long input wraps and the box grows to fit it.
    fn render_input_modal(screen: &mut Screen, theme: &Theme, title: &str, input: &str) {
        let w = (screen.width * 3 / 5).clamp(42, 76).min(screen.width);
        let text_w = w.saturating_sub(6);
        let rows = wrap_lines(&format!("{input}▌"), text_w as usize);
        // Grow with the input up to the screen height, then show its end, where the cursor is.
        let visible = rows.len().min(screen.height.saturating_sub(6).max(1) as usize);
        let h = (visible as u16 + 6).min(screen.height);
        let x = (screen.width.saturating_sub(w)) / 2;
        let y = (screen.height.saturating_sub(h)) / 2;
        let rect = Rect::new(x, y, w, h);
        let bg = Style::default().bg(theme.bg_alt);
        screen.fill_rect(rect, bg);
        screen.draw_box(
            rect,
            title,
            Style::default().fg(theme.accent).bg(theme.bg_alt),
            Style::default().fg(theme.warn).bg(theme.bg_alt).bold(),
        );
        let style = Style::default().fg(theme.fg).bg(theme.bg_selected);
        let start = rows.len() - visible;
        for (i, row) in rows[start..].iter().enumerate() {
            let y = rect.y + 3 + i as u16;
            let prefix = if i == 0 {
                if start == 0 {
                    "> "
                } else {
                    "… "
                }
            } else {
                "  "
            };
            screen.put_str(rect.x + 2, y, 2, prefix, style);
            screen.put_str(rect.x + 4, y, text_w, row, style);
        }
    }

    fn render_file_actions_modal(&mut self) {
        let count = self.file_actions_modal.items.len();
        let w = (self.screen.width * 3 / 5).clamp(44, 72).min(self.screen.width.saturating_sub(2));
        let h = ((count as u16) + 4).clamp(6, self.screen.height.saturating_sub(2));
        let x = (self.screen.width.saturating_sub(w)) / 2;
        let y = (self.screen.height.saturating_sub(h)) / 2;
        let rect = Rect::new(x, y, w, h);
        self.screen
            .fill_rect(rect, Style::default().bg(self.theme.bg_alt));

        let path_lbl = self
            .file_actions_modal
            .target
            .as_ref()
            .map(|e| e.path.as_str())
            .unwrap_or("file");
        let title = format!("File Actions: {path_lbl} (Enter / 1-9 / Esc)");
        self.screen.draw_box(
            rect,
            &title,
            Style::default().fg(self.theme.accent).bg(self.theme.bg_alt),
            Style::default()
                .fg(self.theme.warn)
                .bg(self.theme.bg_alt)
                .bold(),
        );

        for (i, item) in self.file_actions_modal.items.iter().enumerate() {
            let ry = rect.y + 2 + i as u16;
            if ry >= rect.y + rect.h - 1 {
                break;
            }
            let selected = i == self.file_actions_modal.selected;
            let bg = if selected {
                self.theme.bg_selected
            } else {
                self.theme.bg_alt
            };
            self.screen
                .fill_rect(Rect::new(rect.x + 1, ry, rect.w.saturating_sub(2), 1), Style::default().bg(bg));
            let prefix = format!(" {}. ", i + 1);
            let pw = self.screen.put_str(
                rect.x + 2,
                ry,
                6,
                &prefix,
                Style::default().fg(self.theme.accent).bg(bg).bold(),
            );
            let fg = match item.kind {
                FileActionKind::Discard | FileActionKind::DeleteUntracked => self.theme.error,
                FileActionKind::ToggleStage => self.theme.ok,
                FileActionKind::Ignore(_) => self.theme.fg,
            };
            self.screen.put_str(
                rect.x + 2 + pw,
                ry,
                rect.w.saturating_sub(4 + pw),
                &item.label,
                Style::default().fg(fg).bg(bg),
            );
        }
    }

    fn render_choice_modal(&mut self) {
        let count = self.choice_modal.items.len();
        let has_sub = !self.choice_modal.subtitle.is_empty();
        let w = (self.screen.width * 3 / 4)
            .clamp(54, 86)
            .min(self.screen.width.saturating_sub(2));
        let h = ((count as u16) + if has_sub { 6 } else { 5 })
            .clamp(7, self.screen.height.saturating_sub(2));
        let x = (self.screen.width.saturating_sub(w)) / 2;
        let y = (self.screen.height.saturating_sub(h)) / 2;
        let rect = Rect::new(x, y, w, h);
        self.screen
            .fill_rect(rect, Style::default().bg(self.theme.bg_alt));

        let title = format!("{} (Enter / 1-9 / Esc)", self.choice_modal.title);
        self.screen.draw_box(
            rect,
            &title,
            Style::default().fg(self.theme.accent).bg(self.theme.bg_alt),
            Style::default()
                .fg(self.theme.warn)
                .bg(self.theme.bg_alt)
                .bold(),
        );

        let mut start_y = rect.y + 2;
        if has_sub {
            self.screen.put_str(
                rect.x + 2,
                rect.y + 1,
                rect.w.saturating_sub(4),
                &self.choice_modal.subtitle,
                Style::default()
                    .fg(self.theme.fg_muted)
                    .bg(self.theme.bg_alt),
            );
            start_y = rect.y + 3;
        }

        for (i, item) in self.choice_modal.items.iter().enumerate() {
            let ry = start_y + i as u16;
            if ry >= rect.y + rect.h - 1 {
                break;
            }
            let selected = i == self.choice_modal.selected;
            let bg = if selected {
                self.theme.bg_selected
            } else {
                self.theme.bg_alt
            };
            self.screen.fill_rect(
                Rect::new(rect.x + 1, ry, rect.w.saturating_sub(2), 1),
                Style::default().bg(bg),
            );
            let prefix = format!(" {}. ", i + 1);
            let pw = self.screen.put_str(
                rect.x + 2,
                ry,
                6,
                &prefix,
                Style::default().fg(self.theme.accent).bg(bg).bold(),
            );
            let fg = if item.danger {
                self.theme.error
            } else if item.positive {
                self.theme.ok
            } else {
                self.theme.fg
            };
            self.screen.put_str(
                rect.x + 2 + pw,
                ry,
                rect.w.saturating_sub(4 + pw),
                &item.label,
                Style::default().fg(fg).bg(bg),
            );
        }
    }

    fn open_choice_modal(&mut self, title: String, subtitle: String, items: Vec<ChoiceItem>) {
        let cleanup = self.kitty_cleanup_seq();
        self.pending_kitty_deletes.push_str(&cleanup);
        self.invalidate_gfx();
        self.choice_modal = ChoiceModal {
            open: true,
            title,
            subtitle,
            items,
            selected: 0,
        };
    }

    fn enter_conflict_recovery(&mut self, msg: String) {
        let cleanup = self.kitty_cleanup_seq();
        self.pending_kitty_deletes.push_str(&cleanup);
        self.rebase_view = None;
        self.rebase_return_tab = None;
        self.sidebar_tab = SidebarTab::Files;
        self.sidebar_open = true;
        self.focus = Focus::Sidebar;
        self.scope = self.base_scope.clone();
        self.return_tab = None;
        self.refresh_all();
        if let Some(idx) = self
            .entries
            .iter()
            .position(|e| e.status == FileStatus::Conflicted)
        {
            self.selected_file = idx;
            self.rebuild_panel_rows(true);
            self.load_selected_file(false);
        }
        self.status_msg = msg;
        self.invalidate_gfx();
    }

    fn finish_history_outcome(&mut self, outcome: Result<OperationOutcome, String>) {
        match outcome {
            Ok(out) if out.conflicted => {
                self.enter_conflict_recovery(out.message);
            }
            Ok(out) => {
                self.status_msg = out.message;
                self.refresh_all();
            }
            Err(e) => {
                self.status_msg = format!("error: {e}");
            }
        }
    }

    fn run_operation_continue(&mut self) {
        let Some(ref repo) = self.repo else {
            return;
        };
        let res = repo.operation_continue();
        self.finish_history_outcome(res);
    }

    fn run_operation_skip(&mut self) {
        let Some(ref repo) = self.repo else {
            return;
        };
        let res = repo.operation_skip();
        self.finish_history_outcome(res);
    }

    fn prompt_operation_abort(&mut self) {
        let Some(ref op) = self.in_progress_op else {
            self.status_msg = "No Git operation in progress".to_string();
            return;
        };
        let label = op.kind.label().to_string();
        self.open_choice_modal(
            format!("Abort {label}?"),
            format!("Restore repository to its state before {label} started."),
            vec![
                ChoiceItem {
                    label: format!("Abort {label} and restore previous state"),
                    danger: true,
                    positive: false,
                    action: ChoiceAction::ConfirmAbortOperation,
                },
                ChoiceItem {
                    label: "Cancel".to_string(),
                    danger: false,
                    positive: false,
                    action: ChoiceAction::Cancel,
                },
            ],
        );
    }

    fn open_rebase_planner(&mut self, base_rev: String, base_label: String) {
        let Some(ref repo) = self.repo else {
            self.status_msg = "Interactive rebase requires a Git repository".to_string();
            return;
        };
        match RebaseView::open(repo, base_rev, base_label) {
            Ok(view) => {
                let cleanup = self.kitty_cleanup_seq();
        self.pending_kitty_deletes.push_str(&cleanup);
                self.rebase_return_tab = Some(self.sidebar_tab);
                self.rebase_view = Some(view);
                self.status_msg.clear();
                self.invalidate_gfx();
            }
            Err(e) => {
                self.status_msg = format!("error: {e}");
            }
        }
    }

    fn open_rebase_from_selected_log_commit(&mut self) {
        let Some(commit) = self.log_view.selected_commit().cloned() else {
            return;
        };
        let Some(ref repo) = self.repo else {
            return;
        };
        if !repo.is_ancestor(&commit.hash, "HEAD") {
            self.status_msg = format!(
                "{} is not an ancestor of HEAD — switch to its branch or pick a commit on HEAD",
                commit.short_hash
            );
            return;
        }
        let (base_rev, base_label) = if commit.parents.is_empty() {
            ("--root".to_string(), "root".to_string())
        } else {
            (
                format!("{}^", commit.hash),
                format!("{}^", commit.short_hash),
            )
        };
        self.open_rebase_planner(base_rev, base_label);
    }

    fn open_cherry_pick_modal(&mut self) {
        let Some(commit) = self.log_view.selected_commit().cloned() else {
            return;
        };
        let branch = self
            .repo
            .as_ref()
            .map(|r| r.branch.clone())
            .unwrap_or_else(|| "HEAD".to_string());
        self.open_choice_modal(
            format!("Cherry-Pick {}", commit.short_hash),
            commit.subject.clone(),
            vec![
                ChoiceItem {
                    label: format!("Cherry-pick & commit onto {branch}"),
                    danger: false,
                    positive: true,
                    action: ChoiceAction::CherryPick {
                        hash: commit.hash.clone(),
                        no_commit: false,
                    },
                },
                ChoiceItem {
                    label: "Cherry-pick without committing (-n, stage into working tree)"
                        .to_string(),
                    danger: false,
                    positive: false,
                    action: ChoiceAction::CherryPick {
                        hash: commit.hash,
                        no_commit: true,
                    },
                },
                ChoiceItem {
                    label: "Cancel".to_string(),
                    danger: false,
                    positive: false,
                    action: ChoiceAction::Cancel,
                },
            ],
        );
    }

    fn open_revert_modal(&mut self) {
        let Some(commit) = self.log_view.selected_commit().cloned() else {
            return;
        };
        self.open_choice_modal(
            format!("Revert {}", commit.short_hash),
            commit.subject.clone(),
            vec![
                ChoiceItem {
                    label: "Revert & create undo commit".to_string(),
                    danger: false,
                    positive: true,
                    action: ChoiceAction::Revert {
                        hash: commit.hash.clone(),
                        no_commit: false,
                    },
                },
                ChoiceItem {
                    label: "Revert without committing (-n, apply to working tree)".to_string(),
                    danger: false,
                    positive: false,
                    action: ChoiceAction::Revert {
                        hash: commit.hash,
                        no_commit: true,
                    },
                },
                ChoiceItem {
                    label: "Cancel".to_string(),
                    danger: false,
                    positive: false,
                    action: ChoiceAction::Cancel,
                },
            ],
        );
    }

    fn open_reset_modal(&mut self) {
        let Some(commit) = self.log_view.selected_commit().cloned() else {
            return;
        };
        let branch = self
            .repo
            .as_ref()
            .map(|r| r.branch.clone())
            .unwrap_or_else(|| "HEAD".to_string());
        self.open_choice_modal(
            format!("Reset {branch} to {}", commit.short_hash),
            commit.subject.clone(),
            vec![
                ChoiceItem {
                    label: "Soft (--soft)   — move branch here; keep all changes STAGED"
                        .to_string(),
                    danger: false,
                    positive: true,
                    action: ChoiceAction::Reset {
                        hash: commit.hash.clone(),
                        short: commit.short_hash.clone(),
                        mode: ResetMode::Soft,
                    },
                },
                ChoiceItem {
                    label:
                        "Mixed (--mixed) — move branch here; keep changes UNSTAGED in worktree"
                            .to_string(),
                    danger: false,
                    positive: false,
                    action: ChoiceAction::Reset {
                        hash: commit.hash.clone(),
                        short: commit.short_hash.clone(),
                        mode: ResetMode::Mixed,
                    },
                },
                ChoiceItem {
                    label:
                        "Hard (--hard)   — move branch here; DISCARD commits & worktree changes"
                            .to_string(),
                    danger: true,
                    positive: false,
                    action: ChoiceAction::Reset {
                        hash: commit.hash,
                        short: commit.short_hash,
                        mode: ResetMode::Hard,
                    },
                },
                ChoiceItem {
                    label: "Cancel".to_string(),
                    danger: false,
                    positive: false,
                    action: ChoiceAction::Cancel,
                },
            ],
        );
    }

    fn open_rebase_onto_branch_modal(&mut self) {
        let Some(branch) = self.branches_view.selected_branch().cloned() else {
            return;
        };
        if branch.is_current {
            self.status_msg = format!("Cannot rebase {} onto itself", branch.name);
            return;
        }
        let cur = self
            .repo
            .as_ref()
            .map(|r| r.branch.clone())
            .unwrap_or_else(|| "HEAD".to_string());
        let dirty = self
            .repo
            .as_ref()
            .map(|r| r.is_worktree_dirty())
            .unwrap_or(false);
        let stash_note = if dirty { " (with --autostash)" } else { "" };
        self.open_choice_modal(
            format!("Rebase {cur} onto {}", branch.name),
            "Choose Interactive Rebase Planner to review/squash/reword commits before running."
                .to_string(),
            vec![
                ChoiceItem {
                    label: format!(
                        "Interactive Rebase Planner onto {} (preview & edit commits)",
                        branch.name
                    ),
                    danger: false,
                    positive: true,
                    action: ChoiceAction::RebaseInteractive {
                        base_rev: branch.name.clone(),
                        base_label: branch.name.clone(),
                    },
                },
                ChoiceItem {
                    label: format!("Standard Rebase {cur} onto {}{stash_note}", branch.name),
                    danger: false,
                    positive: false,
                    action: ChoiceAction::RebaseStandard {
                        onto: branch.name,
                        autostash: dirty,
                    },
                },
                ChoiceItem {
                    label: "Cancel".to_string(),
                    danger: false,
                    positive: false,
                    action: ChoiceAction::Cancel,
                },
            ],
        );
    }

    fn execute_selected_choice(&mut self) {
        let Some(item) = self.choice_modal.items.get(self.choice_modal.selected).cloned() else {
            self.choice_modal.open = false;
            return;
        };
        self.choice_modal.open = false;
        self.invalidate_gfx();

        match item.action {
            ChoiceAction::Cancel => {}
            ChoiceAction::CherryPick { hash, no_commit } => {
                if let Some(ref repo) = self.repo {
                    let res = repo.cherry_pick(&hash, no_commit);
                    self.finish_history_outcome(res);
                }
            }
            ChoiceAction::Revert { hash, no_commit } => {
                if let Some(ref repo) = self.repo {
                    let res = repo.revert_commit(&hash, no_commit);
                    self.finish_history_outcome(res);
                }
            }
            ChoiceAction::Reset { hash, short, mode } => {
                if mode == ResetMode::Hard {
                    let branch = self
                        .repo
                        .as_ref()
                        .map(|r| r.branch.clone())
                        .unwrap_or_else(|| "HEAD".to_string());
                    self.open_choice_modal(
                        format!("Confirm HARD Reset of {branch} to {short}"),
                        "WARNING: Uncommitted working-tree changes will be permanently discarded."
                            .to_string(),
                        vec![
                            ChoiceItem {
                                label: format!("Yes, reset --hard {branch} to {short}"),
                                danger: true,
                                positive: false,
                                action: ChoiceAction::ConfirmHardReset { hash },
                            },
                            ChoiceItem {
                                label: "Cancel".to_string(),
                                danger: false,
                                positive: false,
                                action: ChoiceAction::Cancel,
                            },
                        ],
                    );
                } else if let Some(ref repo) = self.repo {
                    match repo.reset_branch(&hash, mode) {
                        Ok(msg) => {
                            self.status_msg = msg;
                            self.refresh_all();
                        }
                        Err(e) => self.status_msg = format!("error: {e}"),
                    }
                }
            }
            ChoiceAction::ConfirmHardReset { hash } => {
                if let Some(ref repo) = self.repo {
                    match repo.reset_branch(&hash, ResetMode::Hard) {
                        Ok(msg) => {
                            self.status_msg = format!("{msg} (press O for Reflog Time Machine)");
                            self.refresh_all();
                        }
                        Err(e) => self.status_msg = format!("error: {e}"),
                    }
                }
            }
            ChoiceAction::RebaseInteractive {
                base_rev,
                base_label,
            } => {
                self.open_rebase_planner(base_rev, base_label);
            }
            ChoiceAction::RebaseStandard { onto, autostash } => {
                if let Some(ref repo) = self.repo {
                    let res = repo.rebase_onto(&onto, autostash);
                    self.finish_history_outcome(res);
                }
            }
            ChoiceAction::ExecuteInteractiveRebase => {
                self.run_rebase_plan_now();
            }
            ChoiceAction::ConfirmAbortOperation => {
                if let Some(ref repo) = self.repo {
                    match repo.operation_abort() {
                        Ok(msg) => {
                            self.clear_merge_view();
                            self.status_msg = msg;
                            self.refresh_all();
                        }
                        Err(e) => self.status_msg = format!("error: {e}"),
                    }
                }
            }
            ChoiceAction::JjNew {
                revs,
                insert_before,
                insert_after,
            } => {
                if let Some(ref repo) = self.repo {
                    let rev_refs: Vec<&str> = revs.iter().map(String::as_str).collect();
                    match repo.jj_new(&rev_refs, insert_before.as_deref(), insert_after.as_deref())
                    {
                        Ok(msg) => {
                            self.status_msg = msg;
                            self.refresh_all();
                        }
                        Err(e) => self.status_msg = format!("jj new error: {e}"),
                    }
                }
            }
            ChoiceAction::JjSquash { from_rev, into_rev } => {
                if let Some(ref repo) = self.repo {
                    let res = repo.jj_squash(&from_rev, into_rev.as_deref());
                    self.finish_history_outcome(res);
                }
            }
            ChoiceAction::JjAbandon { rev } => {
                if let Some(ref repo) = self.repo {
                    match repo.jj_abandon(&rev) {
                        Ok(msg) => {
                            self.status_msg = msg;
                            self.refresh_all();
                        }
                        Err(e) => self.status_msg = format!("jj abandon error: {e}"),
                    }
                }
            }
            ChoiceAction::JjDuplicate { rev, onto } => {
                if let Some(ref repo) = self.repo {
                    match repo.jj_duplicate(&rev, onto.as_deref()) {
                        Ok(msg) => {
                            self.status_msg = msg;
                            self.refresh_all();
                        }
                        Err(e) => self.status_msg = format!("jj duplicate error: {e}"),
                    }
                }
            }
            ChoiceAction::JjRevert { rev, onto } => {
                if let Some(ref repo) = self.repo {
                    let res = repo.jj_revert(&rev, &onto);
                    self.finish_history_outcome(res);
                }
            }
            ChoiceAction::JjRebase { mode, rev, onto } => {
                if let Some(ref repo) = self.repo {
                    let res = repo.jj_rebase(mode, &rev, &onto);
                    self.finish_history_outcome(res);
                }
            }
            ChoiceAction::JjRebasePromptOnto { mode, rev, short } => {
                self.prompt_modal = PromptModal {
                    open: true,
                    kind: Some(PromptKind::JjRebaseOnto { mode, rev, short }),
                    input: "trunk()".to_string(),
                };
            }
            ChoiceAction::JjBookmarkSet { name, rev } => {
                if let Some(ref repo) = self.repo {
                    match repo.jj_bookmark_set(&name, &rev) {
                        Ok(msg) => {
                            self.status_msg = msg;
                            self.refresh_all();
                        }
                        Err(e) => self.status_msg = format!("jj bookmark set error: {e}"),
                    }
                }
            }
            ChoiceAction::JjPushBookmark { name } => {
                if let Some(ref repo) = self.repo {
                    match repo.jj_push_bookmark(&name) {
                        Ok(msg) => {
                            self.status_msg = msg;
                            self.refresh_all();
                        }
                        Err(e) => self.status_msg = format!("jj push error: {e}"),
                    }
                }
            }
            ChoiceAction::JjPushAll => {
                self.run_remote_sync("push");
            }
            ChoiceAction::JjOpRestore { op_id } => {
                if let Some(ref repo) = self.repo {
                    match repo.jj_op_restore(&op_id) {
                        Ok(msg) => {
                            self.status_msg = msg;
                            self.refresh_all();
                        }
                        Err(e) => self.status_msg = format!("jj op restore error: {e}"),
                    }
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Git Reflog Time Machine modals (`b` rescue branch, `y` pick, `r` reset)

    fn open_reflog_rescue_prompt(&mut self) {
        let Some(entry) = self.reflog_view.selected_entry().cloned() else {
            return;
        };
        self.prompt_modal = PromptModal {
            open: true,
            kind: Some(PromptKind::ReflogRescueBranch {
                rev: entry.hash,
                short: entry.short_hash.clone(),
            }),
            input: format!("rescue/{}", entry.short_hash),
        };
    }

    fn open_reflog_cherry_pick_modal(&mut self) {
        let Some(entry) = self.reflog_view.selected_entry().cloned() else {
            return;
        };
        let branch = self
            .repo
            .as_ref()
            .map(|r| r.branch.clone())
            .unwrap_or_else(|| "HEAD".to_string());
        self.open_choice_modal(
            format!("Cherry-Pick {} ({})", entry.selector, entry.short_hash),
            entry.subject,
            vec![
                ChoiceItem {
                    label: format!("Cherry-pick & commit onto {branch}"),
                    danger: false,
                    positive: true,
                    action: ChoiceAction::CherryPick {
                        hash: entry.hash.clone(),
                        no_commit: false,
                    },
                },
                ChoiceItem {
                    label: "Cherry-pick without committing (-n, stage into working tree)"
                        .to_string(),
                    danger: false,
                    positive: false,
                    action: ChoiceAction::CherryPick {
                        hash: entry.hash,
                        no_commit: true,
                    },
                },
                ChoiceItem {
                    label: "Cancel".to_string(),
                    danger: false,
                    positive: false,
                    action: ChoiceAction::Cancel,
                },
            ],
        );
    }

    fn open_reflog_reset_modal(&mut self) {
        let Some(entry) = self.reflog_view.selected_entry().cloned() else {
            return;
        };
        let branch = self
            .repo
            .as_ref()
            .map(|r| r.branch.clone())
            .unwrap_or_else(|| "HEAD".to_string());
        self.open_choice_modal(
            format!("Time-Travel {branch} to {} ({})", entry.selector, entry.short_hash),
            format!("{} — {}", entry.action_text, entry.subject),
            vec![
                ChoiceItem {
                    label: "Soft (--soft)   — move branch here; keep all changes STAGED"
                        .to_string(),
                    danger: false,
                    positive: true,
                    action: ChoiceAction::Reset {
                        hash: entry.hash.clone(),
                        short: entry.short_hash.clone(),
                        mode: ResetMode::Soft,
                    },
                },
                ChoiceItem {
                    label:
                        "Mixed (--mixed) — move branch here; keep changes UNSTAGED in worktree"
                            .to_string(),
                    danger: false,
                    positive: false,
                    action: ChoiceAction::Reset {
                        hash: entry.hash.clone(),
                        short: entry.short_hash.clone(),
                        mode: ResetMode::Mixed,
                    },
                },
                ChoiceItem {
                    label:
                        "Hard (--hard)   — restore exact snapshot (DISCARD uncommitted changes)"
                            .to_string(),
                    danger: true,
                    positive: false,
                    action: ChoiceAction::Reset {
                        hash: entry.hash,
                        short: entry.short_hash,
                        mode: ResetMode::Hard,
                    },
                },
                ChoiceItem {
                    label: "Cancel".to_string(),
                    danger: false,
                    positive: false,
                    action: ChoiceAction::Cancel,
                },
            ],
        );
    }

    // -----------------------------------------------------------------------
    // First-class Jujutsu (jj) interactive modals & actions

    fn run_jj_undo(&mut self) {
        let Some(ref repo) = self.repo else { return };
        match repo.jj_undo() {
            Ok(msg) => {
                self.status_msg = msg;
                self.refresh_all();
            }
            Err(e) => self.status_msg = format!("jj undo error: {e}"),
        }
    }

    fn open_jj_new_modal(&mut self) {
        let Some(commit) = self.log_view.selected_commit().cloned() else {
            return;
        };
        self.open_choice_modal(
            format!("New Change from {}", commit.short_hash),
            commit.subject.clone(),
            vec![
                ChoiceItem {
                    label: format!("New change on top of {} (jj new)", commit.short_hash),
                    danger: false,
                    positive: true,
                    action: ChoiceAction::JjNew {
                        revs: vec![commit.hash.clone()],
                        insert_before: None,
                        insert_after: None,
                    },
                },
                ChoiceItem {
                    label: format!("Insert new change BEFORE {} (--insert-before)", commit.short_hash),
                    danger: false,
                    positive: false,
                    action: ChoiceAction::JjNew {
                        revs: Vec::new(),
                        insert_before: Some(commit.hash.clone()),
                        insert_after: None,
                    },
                },
                ChoiceItem {
                    label: format!("Insert new change AFTER {} (--insert-after)", commit.short_hash),
                    danger: false,
                    positive: false,
                    action: ChoiceAction::JjNew {
                        revs: Vec::new(),
                        insert_before: None,
                        insert_after: Some(commit.hash.clone()),
                    },
                },
                ChoiceItem {
                    label: format!("Create merge change @ + {} (jj new @ <rev>)", commit.short_hash),
                    danger: false,
                    positive: false,
                    action: ChoiceAction::JjNew {
                        revs: vec!["@".to_string(), commit.hash],
                        insert_before: None,
                        insert_after: None,
                    },
                },
                ChoiceItem {
                    label: "Cancel".to_string(),
                    danger: false,
                    positive: false,
                    action: ChoiceAction::Cancel,
                },
            ],
        );
    }

    fn jj_edit_selected_log_commit(&mut self) {
        let Some(commit) = self.log_view.selected_commit().cloned() else {
            return;
        };
        if commit.is_immutable {
            self.status_msg = format!(
                "error: {} is immutable — press n to start a new change on top of it",
                commit.short_hash
            );
            return;
        }
        let Some(ref repo) = self.repo else { return };
        let res = repo.jj_edit(&commit.hash);
        self.finish_history_outcome(res);
    }

    fn open_jj_describe_modal(&mut self) {
        let Some(commit) = self.log_view.selected_commit().cloned() else {
            return;
        };
        if commit.is_immutable {
            self.status_msg = format!("error: {} is immutable and cannot be described", commit.short_hash);
            return;
        }
        let current = self
            .repo
            .as_ref()
            .and_then(|r| r.jj_rev_description(&commit.hash).ok())
            .map(|s| s.lines().next().unwrap_or("").to_string())
            .unwrap_or_default();
        self.prompt_modal = PromptModal {
            open: true,
            kind: Some(PromptKind::JjDescribe {
                rev: commit.hash,
                short: commit.short_hash,
            }),
            input: current,
        };
    }

    fn open_jj_squash_modal(&mut self) {
        let Some(commit) = self.log_view.selected_commit().cloned() else {
            return;
        };
        if commit.is_immutable {
            self.status_msg = format!("error: {} is immutable and cannot be squashed", commit.short_hash);
            return;
        }
        let mut items = vec![ChoiceItem {
            label: format!("Squash {} into its parent (jj squash -r)", commit.short_hash),
            danger: false,
            positive: true,
            action: ChoiceAction::JjSquash {
                from_rev: commit.hash.clone(),
                into_rev: None,
            },
        }];
        if !commit.is_head {
            items.push(ChoiceItem {
                label: format!("Squash {} into current working copy @ (--into @)", commit.short_hash),
                danger: false,
                positive: false,
                action: ChoiceAction::JjSquash {
                    from_rev: commit.hash,
                    into_rev: Some("@".to_string()),
                },
            });
        }
        items.push(ChoiceItem {
            label: "Cancel".to_string(),
            danger: false,
            positive: false,
            action: ChoiceAction::Cancel,
        });
        self.open_choice_modal(
            format!("Squash Change {}", commit.short_hash),
            commit.subject,
            items,
        );
    }

    fn open_jj_abandon_modal(&mut self) {
        let Some(commit) = self.log_view.selected_commit().cloned() else {
            return;
        };
        if commit.is_immutable {
            self.status_msg = format!("error: {} is immutable and cannot be abandoned", commit.short_hash);
            return;
        }
        self.open_choice_modal(
            format!("Abandon Change {}", commit.short_hash),
            format!("{} — reversible anytime with u (jj undo) or 4:Ops", commit.subject),
            vec![
                ChoiceItem {
                    label: format!("Abandon {} (reparents descendants onto its parent)", commit.short_hash),
                    danger: true,
                    positive: false,
                    action: ChoiceAction::JjAbandon { rev: commit.hash },
                },
                ChoiceItem {
                    label: "Cancel".to_string(),
                    danger: false,
                    positive: false,
                    action: ChoiceAction::Cancel,
                },
            ],
        );
    }

    fn open_jj_duplicate_modal(&mut self) {
        let Some(commit) = self.log_view.selected_commit().cloned() else {
            return;
        };
        self.open_choice_modal(
            format!("Duplicate Change {}", commit.short_hash),
            commit.subject,
            vec![
                ChoiceItem {
                    label: format!("Duplicate {} onto current @ (cherry-pick style)", commit.short_hash),
                    danger: false,
                    positive: true,
                    action: ChoiceAction::JjDuplicate {
                        rev: commit.hash.clone(),
                        onto: Some("@".to_string()),
                    },
                },
                ChoiceItem {
                    label: format!("Duplicate {} in place (same parent)", commit.short_hash),
                    danger: false,
                    positive: false,
                    action: ChoiceAction::JjDuplicate {
                        rev: commit.hash,
                        onto: None,
                    },
                },
                ChoiceItem {
                    label: "Cancel".to_string(),
                    danger: false,
                    positive: false,
                    action: ChoiceAction::Cancel,
                },
            ],
        );
    }

    fn open_jj_revert_modal(&mut self) {
        let Some(commit) = self.log_view.selected_commit().cloned() else {
            return;
        };
        self.open_choice_modal(
            format!("Revert Change {}", commit.short_hash),
            commit.subject,
            vec![
                ChoiceItem {
                    label: format!("Revert {} onto @ (create inverse change)", commit.short_hash),
                    danger: false,
                    positive: true,
                    action: ChoiceAction::JjRevert {
                        rev: commit.hash,
                        onto: "@".to_string(),
                    },
                },
                ChoiceItem {
                    label: "Cancel".to_string(),
                    danger: false,
                    positive: false,
                    action: ChoiceAction::Cancel,
                },
            ],
        );
    }

    fn open_jj_rebase_modal(&mut self) {
        let Some(commit) = self.log_view.selected_commit().cloned() else {
            return;
        };
        if commit.is_immutable {
            self.status_msg = format!("error: {} is immutable and cannot be rebased", commit.short_hash);
            return;
        }
        self.open_choice_modal(
            format!("Rebase Change {}", commit.short_hash),
            commit.subject,
            vec![
                ChoiceItem {
                    label: format!("Rebase branch (-b {}) onto trunk()", commit.short_hash),
                    danger: false,
                    positive: true,
                    action: ChoiceAction::JjRebase {
                        mode: JjRebaseMode::Branch,
                        rev: commit.hash.clone(),
                        onto: "trunk()".to_string(),
                    },
                },
                ChoiceItem {
                    label: format!("Rebase subtree (-s {} + descendants) onto trunk()", commit.short_hash),
                    danger: false,
                    positive: false,
                    action: ChoiceAction::JjRebase {
                        mode: JjRebaseMode::Source,
                        rev: commit.hash.clone(),
                        onto: "trunk()".to_string(),
                    },
                },
                ChoiceItem {
                    label: format!("Rebase single change (-r {}) onto trunk()", commit.short_hash),
                    danger: false,
                    positive: false,
                    action: ChoiceAction::JjRebase {
                        mode: JjRebaseMode::Revision,
                        rev: commit.hash.clone(),
                        onto: "trunk()".to_string(),
                    },
                },
                ChoiceItem {
                    label: format!("Rebase subtree (-s {}) onto custom destination...", commit.short_hash),
                    danger: false,
                    positive: false,
                    action: ChoiceAction::JjRebasePromptOnto {
                        mode: JjRebaseMode::Source,
                        rev: commit.hash.clone(),
                        short: commit.short_hash.clone(),
                    },
                },
                ChoiceItem {
                    label: format!("Rebase single change (-r {}) onto custom destination...", commit.short_hash),
                    danger: false,
                    positive: false,
                    action: ChoiceAction::JjRebasePromptOnto {
                        mode: JjRebaseMode::Revision,
                        rev: commit.hash,
                        short: commit.short_hash,
                    },
                },
                ChoiceItem {
                    label: "Cancel".to_string(),
                    danger: false,
                    positive: false,
                    action: ChoiceAction::Cancel,
                },
            ],
        );
    }

    fn open_jj_bookmark_prompt(&mut self) {
        let Some(commit) = self.log_view.selected_commit().cloned() else {
            return;
        };
        let default_name = commit.refs.first().cloned().unwrap_or_default();
        self.prompt_modal = PromptModal {
            open: true,
            kind: Some(PromptKind::JjBookmarkAt {
                rev: commit.hash,
                short: commit.short_hash,
            }),
            input: default_name,
        };
    }

    fn jj_edit_selected_bookmark(&mut self) {
        let Some(br) = self.current_selected_branch() else {
            return;
        };
        let Some(ref repo) = self.repo else { return };
        let res = repo.jj_edit(&br.name);
        self.finish_history_outcome(res);
    }

    fn open_jj_bookmark_set_modal(&mut self) {
        let Some(br) = self.current_selected_branch() else {
            return;
        };
        if br.is_remote {
            self.status_msg = format!("Cannot move remote bookmark {} locally", br.name);
            return;
        }
        self.open_choice_modal(
            format!("Move Bookmark {}", br.name),
            format!("Currently at {} — {}", br.short_hash, br.subject),
            vec![
                ChoiceItem {
                    label: format!("Move {} to working copy @ (jj bookmark set -r @)", br.name),
                    danger: false,
                    positive: true,
                    action: ChoiceAction::JjBookmarkSet {
                        name: br.name.clone(),
                        rev: "@".to_string(),
                    },
                },
                ChoiceItem {
                    label: format!("Move {} to parent @- (jj bookmark set -r @-)", br.name),
                    danger: false,
                    positive: false,
                    action: ChoiceAction::JjBookmarkSet {
                        name: br.name,
                        rev: "@-".to_string(),
                    },
                },
                ChoiceItem {
                    label: "Cancel".to_string(),
                    danger: false,
                    positive: false,
                    action: ChoiceAction::Cancel,
                },
            ],
        );
    }

    fn jj_track_selected_bookmark(&mut self) {
        let Some(br) = self.current_selected_branch() else {
            return;
        };
        if !br.is_remote {
            self.status_msg = format!("{} is already a local bookmark", br.name);
            return;
        }
        let Some(ref repo) = self.repo else { return };
        match repo.jj_bookmark_track(&br.name) {
            Ok(msg) => {
                self.status_msg = msg;
                self.refresh_all();
            }
            Err(e) => self.status_msg = format!("track failed: {e}"),
        }
    }

    fn jj_forget_selected_bookmark(&mut self) {
        let Some(br) = self.current_selected_branch() else {
            return;
        };
        let Some(ref repo) = self.repo else { return };
        match repo.jj_bookmark_forget(&br.name) {
            Ok(msg) => {
                self.status_msg = msg;
                self.refresh_all();
            }
            Err(e) => self.status_msg = format!("forget failed: {e}"),
        }
    }

    fn open_jj_rebase_onto_bookmark_modal(&mut self) {
        let Some(br) = self.current_selected_branch() else {
            return;
        };
        self.open_choice_modal(
            format!("Rebase onto Bookmark {}", br.name),
            "Choose scope for jj rebase — reversible anytime with u (jj undo).".to_string(),
            vec![
                ChoiceItem {
                    label: format!("Rebase current branch (-b @) onto {}", br.name),
                    danger: false,
                    positive: true,
                    action: ChoiceAction::JjRebase {
                        mode: JjRebaseMode::Branch,
                        rev: "@".to_string(),
                        onto: br.name.clone(),
                    },
                },
                ChoiceItem {
                    label: format!("Rebase @ + descendants (-s @) onto {}", br.name),
                    danger: false,
                    positive: false,
                    action: ChoiceAction::JjRebase {
                        mode: JjRebaseMode::Source,
                        rev: "@".to_string(),
                        onto: br.name.clone(),
                    },
                },
                ChoiceItem {
                    label: format!("Rebase only @ (-r @) onto {}", br.name),
                    danger: false,
                    positive: false,
                    action: ChoiceAction::JjRebase {
                        mode: JjRebaseMode::Revision,
                        rev: "@".to_string(),
                        onto: br.name,
                    },
                },
                ChoiceItem {
                    label: "Cancel".to_string(),
                    danger: false,
                    positive: false,
                    action: ChoiceAction::Cancel,
                },
            ],
        );
    }

    fn open_jj_push_bookmark_modal(&mut self) {
        let Some(br) = self.current_selected_branch() else {
            self.run_remote_sync("push");
            return;
        };
        let mut items = Vec::new();
        if !br.is_remote {
            items.push(ChoiceItem {
                label: format!("Push bookmark {} (jj git push -b {})", br.name, br.name),
                danger: false,
                positive: true,
                action: ChoiceAction::JjPushBookmark { name: br.name.clone() },
            });
        }
        items.push(ChoiceItem {
            label: "Push all tracked bookmarks (jj git push)".to_string(),
            danger: false,
            positive: br.is_remote,
            action: ChoiceAction::JjPushAll,
        });
        items.push(ChoiceItem {
            label: "Cancel".to_string(),
            danger: false,
            positive: false,
            action: ChoiceAction::Cancel,
        });
        self.open_choice_modal(
            "Push Jujutsu Bookmarks".to_string(),
            format!("Selected bookmark: {}", br.name),
            items,
        );
    }

    fn open_jj_op_restore_modal(&mut self) {
        let Some(op) = self.ops_view.selected_op().cloned() else {
            return;
        };
        if op.is_current {
            self.status_msg = format!("Operation {} is already the current state", op.short_id);
            return;
        }
        self.open_choice_modal(
            format!("Restore Repo to Operation {}", op.short_id),
            format!("{} ({}) — reversible anytime with u (jj undo)", op.description, op.age),
            vec![
                ChoiceItem {
                    label: format!("Restore repository state to {}", op.short_id),
                    danger: false,
                    positive: true,
                    action: ChoiceAction::JjOpRestore { op_id: op.id },
                },
                ChoiceItem {
                    label: "Cancel".to_string(),
                    danger: false,
                    positive: false,
                    action: ChoiceAction::Cancel,
                },
            ],
        );
    }

    fn run_rebase_plan_now(&mut self) {
        let Some((base_rev, plan, autostash, counts)) = self.rebase_view.as_ref().map(|rv| {
            let (_, counts) = compute_rebase_preview(&rv.plan);
            (rv.base_rev.clone(), rv.plan.clone(), rv.autostash, counts)
        }) else {
            return;
        };
        let Some(ref repo) = self.repo else {
            return;
        };
        match repo.execute_interactive_rebase(&base_rev, &plan, autostash) {
            Ok(out) if out.conflicted => {
                self.enter_conflict_recovery(out.message);
            }
            Ok(_) => {
                let back = self.rebase_return_tab.take();
                self.rebase_view = None;
                if let Some(tab) = back {
                    self.sidebar_tab = tab;
                }
                self.status_msg = format!(
                    "Interactive rebase complete ({} -> {} commits)",
                    counts.total, counts.kept
                );
                self.refresh_all();
            }
            Err(e) => {
                self.status_msg = format!("rebase failed: {e}");
            }
        }
    }

    fn handle_rebase_view_key(&mut self, key: KeyEvent) {
        // Inline commit message editor captures all input while open.
        if let Some(ref mut rv) = self.rebase_view {
            if rv.editor_open {
                match key.code {
                    KeyCode::Esc => {
                        rv.editor_open = false;
                    }
                    KeyCode::Char('s') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        match rv.save_message_editor() {
                            Ok(m) => self.status_msg = m,
                            Err(e) => self.status_msg = format!("error: {e}"),
                        }
                    }
                    KeyCode::Char('j') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        rv.editor_text.push('\n');
                    }
                    KeyCode::Enter if key.modifiers.contains(KeyModifiers::SHIFT) => {
                        rv.editor_text.push('\n');
                    }
                    KeyCode::Enter => match rv.save_message_editor() {
                        Ok(m) => self.status_msg = m,
                        Err(e) => self.status_msg = format!("error: {e}"),
                    },
                    KeyCode::Backspace => {
                        rv.editor_text.pop();
                    }
                    KeyCode::Char(ch) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                        rv.editor_text.push(ch);
                    }
                    _ => {}
                }
                return;
            }
        }

        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                let back = self.rebase_return_tab.take();
                self.rebase_view = None;
                if let Some(tab) = back {
                    self.sidebar_tab = tab;
                }
                self.status_msg = "Cancelled interactive rebase".to_string();
                self.invalidate_gfx();
            }
            KeyCode::Char('?') => self.show_help = true,
            KeyCode::Tab => {
                if let Some(ref mut rv) = self.rebase_view {
                    rv.focus = match rv.focus {
                        RebaseFocus::Plan => RebaseFocus::Inspector,
                        RebaseFocus::Inspector => RebaseFocus::Plan,
                    };
                }
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if let Some(ref mut rv) = self.rebase_view {
                    rv.move_selection(1, self.repo.as_ref());
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if let Some(ref mut rv) = self.rebase_view {
                    rv.move_selection(-1, self.repo.as_ref());
                }
            }
            KeyCode::Char('g') => {
                if let Some(ref mut rv) = self.rebase_view {
                    rv.jump_top(self.repo.as_ref());
                }
            }
            KeyCode::Char('G') => {
                if let Some(ref mut rv) = self.rebase_view {
                    rv.jump_bottom(self.repo.as_ref());
                }
            }
            KeyCode::Char('p') => {
                if let Some(ref mut rv) = self.rebase_view {
                    match rv.set_selected_action(RebaseAction::Pick) {
                        Ok(Some(msg)) => self.status_msg = msg,
                        Ok(None) => self.status_msg.clear(),
                        Err(e) => self.status_msg = format!("error: {e}"),
                    }
                }
            }
            KeyCode::Char('r') => {
                if let Some(ref mut rv) = self.rebase_view {
                    rv.open_message_editor(true);
                }
            }
            KeyCode::Char('e') => {
                if let Some(ref mut rv) = self.rebase_view {
                    rv.open_message_editor(false);
                }
            }
            KeyCode::Char('s') => {
                if let Some(ref mut rv) = self.rebase_view {
                    match rv.set_selected_action(RebaseAction::Squash) {
                        Ok(Some(msg)) => self.status_msg = msg,
                        Ok(None) => self.status_msg.clear(),
                        Err(e) => self.status_msg = format!("error: {e}"),
                    }
                }
            }
            KeyCode::Char('f') => {
                if let Some(ref mut rv) = self.rebase_view {
                    match rv.set_selected_action(RebaseAction::Fixup) {
                        Ok(Some(msg)) => self.status_msg = msg,
                        Ok(None) => self.status_msg.clear(),
                        Err(e) => self.status_msg = format!("error: {e}"),
                    }
                }
            }
            KeyCode::Char('d') => {
                if let Some(ref mut rv) = self.rebase_view {
                    match rv.set_selected_action(RebaseAction::Drop) {
                        Ok(Some(msg)) => self.status_msg = msg,
                        Ok(None) => self.status_msg.clear(),
                        Err(e) => self.status_msg = format!("error: {e}"),
                    }
                }
            }
            KeyCode::Char('J') => {
                if let Some(ref mut rv) = self.rebase_view {
                    if let Some(msg) = rv.move_selected_item(1) {
                        self.status_msg = msg;
                    }
                }
            }
            KeyCode::Char('K') => {
                if let Some(ref mut rv) = self.rebase_view {
                    if let Some(msg) = rv.move_selected_item(-1) {
                        self.status_msg = msg;
                    }
                }
            }
            KeyCode::Char('A') => {
                if let Some(ref mut rv) = self.rebase_view {
                    rv.autostash = !rv.autostash;
                    self.status_msg = if rv.autostash {
                        "Rebase --autostash enabled".to_string()
                    } else {
                        "Rebase --autostash disabled".to_string()
                    };
                }
            }
            KeyCode::Enter => {
                let hash = self
                    .rebase_view
                    .as_ref()
                    .and_then(|rv| rv.selected_item().map(|i| i.hash.clone()));
                if let Some(h) = hash {
                    let back = self.rebase_return_tab.take();
                    self.rebase_view = None;
                    self.return_tab = back.or(Some(SidebarTab::Log));
                    self.sidebar_tab = SidebarTab::Files;
                    self.sidebar_open = true;
                    self.focus = Focus::Sidebar;
                    self.scope = DiffScope::Commit(h);
                    self.refresh_all();
                }
            }
            KeyCode::Char('x') => {
                let Some((base_label, dirty, autostash, counts)) =
                    self.rebase_view.as_ref().map(|rv| {
                        let (_, counts) = compute_rebase_preview(&rv.plan);
                        (rv.base_label.clone(), rv.dirty, rv.autostash, counts)
                    })
                else {
                    return;
                };
                if dirty && !autostash {
                    self.status_msg =
                        "error: dirty worktree — press A to enable --autostash first".to_string();
                    return;
                }
                let summary = RebaseView::format_summary(counts);
                let stash_note = if dirty && autostash {
                    " · --autostash ON"
                } else {
                    ""
                };
                self.open_choice_modal(
                    format!("Execute Interactive Rebase onto {base_label}?"),
                    format!(
                        "{} → {} commits ({summary}){stash_note}",
                        counts.total, counts.kept
                    ),
                    vec![
                        ChoiceItem {
                            label: format!(
                                "Execute rebase ({} → {} commits)",
                                counts.total, counts.kept
                            ),
                            danger: counts.kept == 0,
                            positive: counts.kept > 0,
                            action: ChoiceAction::ExecuteInteractiveRebase,
                        },
                        ChoiceItem {
                            label: "Cancel and keep editing plan".to_string(),
                            danger: false,
                            positive: false,
                            action: ChoiceAction::Cancel,
                        },
                    ],
                );
            }
            _ => {}
        }
    }

    fn render_help_modal(&mut self) {
        let w = 74u16.min(self.screen.width.saturating_sub(2));
        let h = 30u16.min(self.screen.height.saturating_sub(2));
        let x = (self.screen.width.saturating_sub(w)) / 2;
        let y = (self.screen.height.saturating_sub(h)) / 2;
        let rect = Rect::new(x, y, w, h);
        self.screen
            .fill_rect(rect, Style::default().bg(self.theme.bg_alt));
        self.screen.draw_box(
            rect,
            "DiffBandit Keys — aligned with diffbandit.nvim (Esc / ? to close)",
            Style::default().fg(self.theme.accent).bg(self.theme.bg_alt),
            Style::default()
                .fg(self.theme.fg)
                .bg(self.theme.bg_alt)
                .bold(),
        );
        let rows = [
            ("j / k", "Panel: next/prev file │ Diff: move cursor down/up"),
            ("J / K", "Scroll diff half a page down / up (works from panel!)"),
            ("Ctrl-d / Ctrl-u", "Scroll diff half a page down / up"),
            ("]c / [c", "Next / previous hunk (works from panel & diff)"),
            ("]f / [f", "Next / previous changed file (panel & diff)"),
            ("[d / ]d, gg / G", "Align both panes to top / bottom"),
            ("]s", "Snap opposite pane to cursor line"),
            ("Enter / Tab", "Focus diff from panel │ toggle sidebar/diff focus"),
            ("Ctrl-w h / l / w", "Switch focus between panel, left pane, right pane"),
            ("C/L/B/S, 1-4, 6", "Tabs: 1:Files │ 2:Log │ 3:Branches │ 4:Stashes │ 6:PRs (gh)"),
            ("PR Review (6)", "v/V viewed │ c comment │ s suggest │ V range │ ]t/[t threads"),
            ("PR Drawers", "Enter/K thread │ T inbox │ P overview │ X CI logs │ m scope │ S submit"),
            ("Local Review", "gc comment │ gs suggest │ V range │ Enter drawer │ T inbox │ ]t/[t jump │ gy copy │ gR export"),
            ("Log Graph (2)", "j/k nav │ Tab details │ Enter open diff │ a all/HEAD"),
            ("Branches (3)", "Enter view diff │ Space checkout │ n new │ m merge │ d/D del"),
            ("Stashes (4)", "Enter inspect │ a apply │ p pop │ d drop │ Z new stash"),
            ("f / p / P", "Panel: fetch (--prune) │ pull │ push (auto -u origin)"),
            ("t / za / h / l", "Panel: toggle tree/list │ collapse/expand folder"),
            ("gzp / gzk / gzf / gzw / gzt", "Toggle panel │ Kitty vs cells │ fold │ whitespace │ transparent bg"),
            ("za/zo/zc/zR/zM", "Diff/Merge: toggle/open/close folds (Enter opens fold)"),
            ("Space / >> / g> / u", "Stage │ apply left hunk │ keep only this hunk │ undo"),
            ("a", "Panel: file actions (discard, delete untracked, ignore)"),
            ("cc", "Commit staged changes (Ctrl-A toggles amend + prefill)"),
            (">>/<< / gb / gs/gS / w", "3-way merge: local/remote/both/simple/save (gzh/gzl/gza panes)"),
            ("/ / n / N / Esc", "Search diff/merge │ next/prev match │ clear search"),
            ("s", "Toggle scroll-lock ON/OFF"),
            ("gf / E", "Open in $EDITOR at line │ hand off to diffbandit.nvim"),
            ("Mouse", "Scroll panes, drag pixel minimaps, click ribbons/files"),
            ("R / g? / q", "Refresh │ Help │ Quit"),
        ];
        for (i, (k, desc)) in rows.iter().enumerate() {
            let ry = rect.y + 2 + i as u16;
            if ry >= rect.y + rect.h - 1 {
                break;
            }
            self.screen.put_str(
                rect.x + 2,
                ry,
                18,
                k,
                Style::default()
                    .fg(self.theme.accent)
                    .bg(self.theme.bg_alt)
                    .bold(),
            );
            self.screen.put_str(
                rect.x + 21,
                ry,
                rect.w.saturating_sub(23),
                desc,
                Style::default().fg(self.theme.fg).bg(self.theme.bg_alt),
            );
        }
    }
}

/// Run an external `$EDITOR` or `diffbandit.nvim` session while the TUI is suspended.
pub fn run_external(action: &ExternalAction) -> Result<String, String> {
    match action {
        ExternalAction::OpenEditor { path, line } => {
            let editor = std::env::var("VISUAL")
                .or_else(|_| std::env::var("EDITOR"))
                .unwrap_or_else(|_| "nvim".to_string());
            let status = Command::new(&editor)
                .arg(format!("+{line}"))
                .arg(path)
                .status()
                .map_err(|e| format!("failed to launch {editor}: {e}"))?;
            if status.success() {
                Ok(format!("Returned from {editor}"))
            } else {
                Err(format!("{editor} exited with {status}"))
            }
        }
        ExternalAction::OpenNvimDiff {
            root,
            scope,
            file,
            line,
            fold_context,
        } => {
            let nvim = std::env::var("DIFFBANDIT_NVIM").unwrap_or_else(|_| "nvim".to_string());
            let mut cmd = Command::new(&nvim);
            cmd.current_dir(root);
            let mut lua_cmd = match scope {
                DiffScope::Files { left, right } => format!(
                    "lua require('diffbandit').files({:?}, {:?})",
                    left.display().to_string(),
                    right.display().to_string()
                ),
                DiffScope::Folder { left, right, .. } => format!(
                    "lua require('diffbandit').folder({:?}, {:?})",
                    left.display().to_string(),
                    right.display().to_string()
                ),
                DiffScope::Staged => "DiffBanditGit --staged".to_string(),
                DiffScope::Commit(rev) => format!("DiffBanditGitCommit {rev}"),
                DiffScope::Range {
                    left,
                    right,
                    merge_base,
                } => {
                    if *merge_base {
                        format!("DiffBanditGitCompare {left} {right}")
                    } else {
                        format!("DiffBanditGitCompare {left} {right} --direct")
                    }
                }
                _ => {
                    if let Some(f) = file {
                        format!("edit +{line} {f} | DiffBanditGitCurrent")
                    } else {
                        "DiffBanditGit".to_string()
                    }
                }
            };
            if let Some(ctx) = fold_context {
                lua_cmd.push_str(&format!(" | DiffBandit fold {ctx}"));
            }
            let status = cmd
                .arg("-c")
                .arg(lua_cmd)
                .status()
                .map_err(|e| format!("failed to launch {nvim}: {e}"))?;
            if status.success() {
                Ok("Returned from diffbandit.nvim".to_string())
            } else {
                Err(format!("{nvim} exited with {status}"))
            }
        }
    }
}

/// Inspect VCS kind helper for tests.
#[allow(dead_code)]
pub fn is_jj(repo: &Option<Repo>) -> bool {
    repo.as_ref().is_some_and(|r| r.kind == VcsKind::Jj)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::parse_args;

    #[test]
    fn headless_tui_renders_kitty_and_cells_cleanly() {
        let dir = std::env::temp_dir().join("diffbandit_tui_test");
        let _ = std::fs::create_dir_all(&dir);
        let left = dir.join("left.rs");
        let right = dir.join("right.rs");
        std::fs::write(&left, "fn a() {\n    println!(\"old\");\n}\n").unwrap();
        std::fs::write(
            &right,
            "fn a() {\n    println!(\"new\");\n    println!(\"added\");\n}\n",
        )
        .unwrap();

        let cli = parse_args([
            "diff".to_string(),
            left.display().to_string(),
            right.display().to_string(),
        ])
        .unwrap();
        let mut app = App::new(cli, CellSize::new(16, 32), true, false, None).unwrap();
        let frame = app.render(120, 32);
        // Must contain DEC 2026 sync frame, Kitty graphics transmit, and U+10EEEE placeholders.
        assert!(frame.starts_with(kitty::SYNC_START));
        assert!(frame.ends_with(kitty::SYNC_END));
        assert!(frame.contains("\x1b_Ga=T,U=1,f=32,o=z,"));
        assert!(frame.contains(kitty::PLACEHOLDER));
        // Second identical render must hit cache and transmit zero Kitty images!
        let frame2 = app.render(120, 32);
        assert!(!frame2.contains("\x1b_Ga=T,"));

        // j moves cursor down (1 -> 2 -> 3), k moves cursor up (3 -> 2).
        assert_eq!(app.right_cursor, 2); // starts on first hunk line 2
        app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        assert_eq!(app.right_cursor, 3);
        app.handle_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE));
        assert_eq!(app.right_cursor, 2);

        // Toggling `gzk` switches to cell fallback and emits Kitty delete commands.
        for ch in ['g', 'z', 'k'] {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        let frame3 = app.render(120, 32);
        assert!(frame3.contains("\x1b_Ga=d,d=I,"));
        assert!(!frame3.contains(kitty::PLACEHOLDER));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn input_modals_wrap_long_text_and_keep_cursor_visible() {
        let dir = std::env::temp_dir().join("diffbandit_tui_commit_wrap_test");
        let _ = std::fs::create_dir_all(&dir);
        let left = dir.join("l.txt");
        let right = dir.join("r.txt");
        std::fs::write(&left, "old\n").unwrap();
        std::fs::write(&right, "new\n").unwrap();
        let cli = parse_args([
            "diff".to_string(),
            left.display().to_string(),
            right.display().to_string(),
        ])
        .unwrap();
        let mut app = App::new(cli, CellSize::new(16, 32), false, false, None).unwrap();
        app.commit_modal.open = true;
        let message = "add c-j and c-k for up down movement between neovim windows & remove from quickfix";
        for ch in message.chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        let screen_text = |app: &App| -> String {
            (0..app.screen.height)
                .map(|y| {
                    (0..app.screen.width)
                        .map(|x| app.screen.cell_at(x, y).unwrap().glyph.as_str())
                        .collect::<String>()
                        + "\n"
                })
                .collect()
        };

        let _ = app.render(120, 32);
        let text = screen_text(&app);
        assert!(text.contains("> add c-j and c-k"), "{text}");
        assert!(text.contains("quickfix▌"), "{text}");

        // The stash, describe and branch prompts wrap the same way.
        app.commit_modal.open = false;
        app.prompt_modal.open = true;
        app.prompt_modal.kind = Some(PromptKind::NewStash { include_untracked: false });
        app.prompt_modal.input = message.to_string();
        let _ = app.render(120, 32);
        let text = screen_text(&app);
        assert!(text.contains("> add c-j and c-k"), "{text}");
        assert!(text.contains("quickfix▌"), "{text}");
        app.prompt_modal.open = false;
        app.commit_modal.open = true;

        // A message taller than the screen shows its end, where the cursor is.
        for ch in " word".repeat(200).chars().chain(" end".chars()) {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        let _ = app.render(80, 12);
        let text = screen_text(&app);
        assert!(text.contains("… "), "{text}");
        assert!(text.contains("end▌"), "{text}");
        assert!(text.contains("Commit Message"), "{text}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn panel_j_k_navigate_files_and_shift_jk_scroll_diff() {
        let dir = std::env::temp_dir().join("diffbandit_tui_panel_test");
        let _ = std::fs::create_dir_all(&dir);
        let left = dir.join("l.txt");
        let right = dir.join("r.txt");
        let mut l_txt = String::new();
        let mut r_txt = String::new();
        for i in 1..=80 {
            l_txt.push_str(&format!("line {i}\n"));
            r_txt.push_str(&format!("line {i}\n"));
        }
        std::fs::write(&left, l_txt).unwrap();
        std::fs::write(&right, r_txt).unwrap();

        let cli = parse_args([
            "diff".to_string(),
            left.display().to_string(),
            right.display().to_string(),
        ])
        .unwrap();
        let mut app = App::new(cli, CellSize::new(16, 32), true, false, None).unwrap();
        app.sidebar_open = true;
        app.focus = Focus::Sidebar;
        let _ = app.render(120, 24);
        assert_eq!(app.right_topline, 1);

        // Shift+J from panel scrolls diff half a page down while keeping focus in panel!
        app.handle_key(KeyEvent::new(KeyCode::Char('J'), KeyModifiers::SHIFT));
        assert_eq!(app.focus, Focus::Sidebar);
        assert!(app.right_topline > 1);
        let after_down = app.right_topline;

        // Shift+K scrolls back up!
        app.handle_key(KeyEvent::new(KeyCode::Char('K'), KeyModifiers::SHIFT));
        assert_eq!(app.focus, Focus::Sidebar);
        assert!(app.right_topline < after_down);

        // ]d aligns to bottom, [d aligns to top from the panel!
        app.handle_key(KeyEvent::new(KeyCode::Char(']'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
        assert!(app.right_topline > 40);
        app.handle_key(KeyEvent::new(KeyCode::Char('['), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
        assert_eq!(app.right_topline, 1);

        // ]c at last hunk with multiple files confirms boundary then advances to next file.
        app.entries.push(FileEntry {
            path: "second.txt".to_string(),
            old_path: None,
            status: diffbandit_vcs::FileStatus::Modified,
            stage: diffbandit_vcs::StageState::ReadOnly,
        });
        assert_eq!(app.selected_file, 0);
        app.handle_key(KeyEvent::new(KeyCode::Char(']'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        assert_eq!(app.selected_file, 0);
        assert!(app.status_msg.contains("press ]c again for next changed file"));
        app.handle_key(KeyEvent::new(KeyCode::Char(']'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        assert_eq!(app.selected_file, 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hunk_navigation_never_skips_chunks_after_scroll() {
        let dir = std::env::temp_dir().join("diffbandit_tui_hunk_step_test");
        let _ = std::fs::create_dir_all(&dir);
        let left = dir.join("l.txt");
        let right = dir.join("r.txt");
        let mut l_lines: Vec<String> = (1..=60).map(|i| format!("ctx {i}")).collect();
        let mut r_lines = l_lines.clone();
        // Create 4 distinct hunks: lines 10, 22, 35, 50
        r_lines[9] = "CHANGED 10".to_string();
        r_lines[21] = "CHANGED 22".to_string();
        r_lines[34] = "CHANGED 35".to_string();
        r_lines[49] = "CHANGED 50".to_string();
        l_lines.push("tail".to_string());
        r_lines.push("tail".to_string());
        std::fs::write(&left, l_lines.join("\n") + "\n").unwrap();
        std::fs::write(&right, r_lines.join("\n") + "\n").unwrap();

        let cli = parse_args([
            "diff".to_string(),
            left.display().to_string(),
            right.display().to_string(),
        ])
        .unwrap();
        let mut app = App::new(cli, CellSize::new(16, 32), true, false, None).unwrap();
        let _ = app.render(120, 28);
        assert_eq!(app.hunks.len(), 4);
        assert_eq!(app.current_hunk, 1);

        // Sequential ]c visits every single hunk 1 -> 2 -> 3 -> 4
        for expected in [2, 3, 4] {
            app.handle_key(KeyEvent::new(KeyCode::Char(']'), KeyModifiers::NONE));
            app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
            assert_eq!(app.current_hunk, expected);
        }

        // Jump to top ([d), move cursor down to line 18 (between hunk 1 and hunk 2),
        // then ]c MUST land on hunk 2 (line 22), NOT skip to hunk 3!
        app.handle_key(KeyEvent::new(KeyCode::Char('['), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
        for _ in 0..17 {
            app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        }
        assert_eq!(app.right_cursor, 18);
        app.handle_key(KeyEvent::new(KeyCode::Char(']'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        assert_eq!(app.current_hunk, 2);
        assert_eq!(app.right_cursor, 22);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sidebar_tree_toggle_and_directory_folding() {
        let dir = std::env::temp_dir().join("diffbandit_tui_tree_test");
        let _ = std::fs::create_dir_all(&dir);
        let left = dir.join("l.txt");
        let right = dir.join("r.txt");
        std::fs::write(&left, "a\n").unwrap();
        std::fs::write(&right, "b\n").unwrap();

        let cli = parse_args([
            "diff".to_string(),
            left.display().to_string(),
            right.display().to_string(),
        ])
        .unwrap();
        let mut app = App::new(cli, CellSize::new(16, 32), true, false, None).unwrap();
        app.sidebar_open = true;
        app.focus = Focus::Sidebar;
        app.entries = vec![
            FileEntry {
                path: "src/ui/alpha.rs".to_string(),
                old_path: None,
                status: diffbandit_vcs::FileStatus::Modified,
                stage: diffbandit_vcs::StageState::Unstaged,
            },
            FileEntry {
                path: "src/ui/beta.rs".to_string(),
                old_path: None,
                status: diffbandit_vcs::FileStatus::Modified,
                stage: diffbandit_vcs::StageState::Staged,
            },
            FileEntry {
                path: "notes.tmp".to_string(),
                old_path: None,
                status: diffbandit_vcs::FileStatus::Untracked,
                stage: diffbandit_vcs::StageState::Untracked,
            },
        ];
        app.selected_file = 0;
        app.rebuild_panel_rows(true);

        // Tree mode has Section("Changes") + Dir("src/ui") + 2 files + Section("Unversioned") + 1 file.
        assert_eq!(app.panel_view, PanelViewMode::Tree);
        assert_eq!(app.panel_rows.len(), 6);
        assert_eq!(app.panel_rows[app.selected_row].entry_index(), Some(0));

        // Pressing `za` on a nested file collapses its enclosing directory.
        app.handle_key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
        assert_eq!(app.panel_rows.len(), 4);
        assert!(matches!(
            app.panel_rows[app.selected_row],
            PanelRow::Dir { collapsed: true, .. }
        ));

        // Pressing `l` expands the directory again.
        app.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
        assert_eq!(app.panel_rows.len(), 6);

        // Pressing `t` switches to flat List mode (no Dir rows).
        app.handle_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
        assert_eq!(app.panel_view, PanelViewMode::List);
        assert_eq!(app.panel_rows.len(), 5);

        let _ = app.render(120, 28);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tui_hunk_staging_markers_undo_file_actions_and_amend_prefill() {
        let dir = std::env::temp_dir().join(format!(
            "diffbandit_tui_stage_actions_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let run_git = |args: &[&str]| {
            let out = Command::new("git")
                .current_dir(&dir)
                .env("GIT_CONFIG_GLOBAL", if cfg!(windows) { "NUL" } else { "/dev/null" })
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run_git(&["init", "-q", "-b", "main"]);
        run_git(&["config", "user.email", "test@example.com"]);
        run_git(&["config", "user.name", "Test User"]);
        run_git(&["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.join("main.rs"), "fn a() {}\nfn b() {}\nfn c() {}\nfn d() {}\n")
            .unwrap();
        run_git(&["add", "main.rs"]);
        run_git(&["commit", "-q", "-m", "initial baseline subject"]);

        // Two distinct hunks in main.rs + one untracked file.
        std::fs::write(
            dir.join("main.rs"),
            "fn a_new() {}\nfn b() {}\nfn c() {}\nfn d_new() {}\n",
        )
        .unwrap();
        std::fs::write(dir.join("scratch.log"), "temp\n").unwrap();

        let repo = Repo::discover(&dir).unwrap();
        let mut app = App {
            repo: Some(repo),
            repo_summary: RepoSummary::default(),
            in_progress_op: None,
            scope: DiffScope::WorkingTree,
            base_scope: DiffScope::WorkingTree,
            entries: Vec::new(),
            selected_file: 0,
            panel_view: PanelViewMode::Tree,
            collapsed_dirs: HashSet::new(),
            panel_rows: Vec::new(),
            selected_row: 0,
            sidebar_scroll: 0,
            commits: Vec::new(),
            selected_commit: 0,
            log_scroll: 0,
            branches: Vec::new(),
            selected_branch: 0,
            branches_scroll: 0,
            stashes: Vec::new(),
            selected_stash: 0,
            stashes_scroll: 0,
            loaded: None,
            left_lines: Vec::new(),
            right_lines: Vec::new(),
            left_display_nums: Vec::new(),
            right_display_nums: Vec::new(),
            display_num_width: 0,
            hex_active: false,
            ignore_whitespace: false,
            editable_right: false,
            left_tokens: Vec::new(),
            right_tokens: Vec::new(),
            hunks: Vec::new(),
            display_hunks: Vec::new(),
            detect_moved: true,
            moves: Vec::new(),
            aligned_move: None,
            structured_overrides: HashMap::new(),
            structured_active: false,
            structured_summary: None,
            structured_available: false,
            base_paths: Vec::new(),
            cell_core_width: MIN_CONNECTOR_CORE_WIDTH,
            fold_unchanged: false,
            fold_context: 3,
            fold_groups: Vec::new(),
            fold_states: Vec::new(),
            left_row_map: RowMap::identity(),
            right_row_map: RowMap::identity(),
            fold_version: 0,
            hunk_stage_states: Vec::new(),
            current_hunk: 0,
            diff_cache: HashMap::new(),
            undo_stack: UndoStack::new(),
            left_topline: 1,
            right_topline: 1,
            left_cursor: 1,
            right_cursor: 1,
            active_side: DiffSide::Right,
            hscroll: 0,
            scroll_lock: true,
            focus: Focus::Diff,
            sidebar_open: true,
            sidebar_tab: SidebarTab::Files,
            return_tab: None,
            show_help: false,
            commit_modal: CommitModal::default(),
            file_actions_modal: FileActionsModal::default(),
            choice_modal: ChoiceModal::default(),
            prompt_modal: PromptModal::default(),
            pending_confirm: None,
            merge_view: None,
            rebase_view: None,
            rebase_return_tab: None,
            log_view: LogView::new(),
            branches_view: BranchesView::new(),
            stashes_view: StashesView::new(),
            ops_view: OpsView::new(),
            reflog_view: ReflogView::new(),
            pr_view: PrView::new(),
            pr_review: None,
            local_review: LocalReviewSession::new(
                "working tree",
                ReviewExportFormat::Markdown,
                None,
                false,
            ),
            folder_view: None,
            folder_child_active: false,
            file_filter: String::new(),
            filter_bar: FilterBar::default(),
            search: SearchState::default(),
            pending_kitty_deletes: String::new(),
            pending_osc52: String::new(),
            use_kitty: false,
            wedge_style: WedgeStyle::Unicode,
            in_tmux: false,
            colorspace: ImageColorspace::Srgb,
            cell: CellSize::new(16, 32),
            theme: Theme::dark(),
            status_msg: String::new(),
            pending_keys: String::new(),
            pending_file_boundary: None,
            chunk_anchor: None,
            should_quit: false,
            pending_external: None,
            layout: LayoutRects::default(),
            visible_ribbons: Vec::new(),
            gfx_cache: GfxCache::default(),
            image_view: ImageDiffState::new(),
            screen: Screen::new(120, 30),
        };
        app.refresh_all();
        // Ensure main.rs is selected.
        let main_idx = app.entries.iter().position(|e| e.path == "main.rs").unwrap();
        app.selected_file = main_idx;
        app.rebuild_panel_rows(true);
        app.load_selected_file(false);
        assert_eq!(app.hunks.len(), 2);
        assert_eq!(
            app.hunk_stage_states,
            vec![HunkStageState::Unstaged, HunkStageState::Unstaged]
        );

        // Stage hunk #1 via Space in Diff focus -> staged marker updates!
        app.focus = Focus::Diff;
        app.current_hunk = 1;
        app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
        assert_eq!(
            app.hunk_stage_states,
            vec![HunkStageState::Staged, HunkStageState::Unstaged]
        );
        let frame = app.render(120, 30);
        assert!(frame.contains("▎"));

        // Press `u` to undo staging hunk #1.
        app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE));
        assert_eq!(
            app.hunk_stage_states,
            vec![HunkStageState::Unstaged, HunkStageState::Unstaged]
        );

        // Open `a` file actions modal on scratch.log and ignore `*.log`, then undo with `u`.
        let log_idx = app
            .entries
            .iter()
            .position(|e| e.path == "scratch.log")
            .unwrap();
        app.focus = Focus::Sidebar;
        app.selected_file = log_idx;
        app.rebuild_panel_rows(true);
        app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
        assert!(app.file_actions_modal.open);
        assert!(app.file_actions_modal.items.len() >= 3);
        let _ = app.render(120, 30);
        // Select "Delete untracked file" (item index 1 -> key '2') and undo it with 'u'.
        app.handle_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE));
        assert!(!app.file_actions_modal.open);
        assert!(!dir.join("scratch.log").exists());
        app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE));
        assert!(dir.join("scratch.log").exists());

        // Open commit modal (`cc`) and toggle amend (`Ctrl-A`) -> prefills HEAD message!
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        assert!(app.commit_modal.open);
        assert!(app.commit_modal.message.is_empty());
        app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
        assert!(app.commit_modal.amend);
        assert_eq!(app.commit_modal.message, "initial baseline subject");
        // Toggling amend off restores empty draft.
        app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
        assert!(!app.commit_modal.amend);
        assert!(app.commit_modal.message.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn standalone_three_way_merge_dual_kitty_resolve_undo_and_save() {
        use crate::merge_view::{ID_MERGE_LEFT, ID_MERGE_RIGHT};

        let dir = std::env::temp_dir().join(format!(
            "diffbandit_tui_merge_standalone_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let base = dir.join("base.rs");
        let local = dir.join("local.rs");
        let remote = dir.join("remote.rs");
        let output = dir.join("merged.rs");

        // Conflict #1 (line 2): non-overlapping word-level edit (resolvable by `gm`).
        // Conflict #2 (line 6): true colliding edit (resolved via `gb`).
        std::fs::write(
            &base,
            "fn cfg() {\n    let cfg = (alpha, beta);\n}\nfn sep1() {}\nfn sep2() {}\nlet mode = \"base\";\n",
        )
        .unwrap();
        std::fs::write(
            &local,
            "fn cfg() {\n    let cfg = (ALPHA, beta);\n}\nfn sep1() {}\nfn sep2() {}\nlet mode = \"local\";\n",
        )
        .unwrap();
        std::fs::write(
            &remote,
            "fn cfg() {\n    let cfg = (alpha, BETA);\n}\nfn sep1() {}\nfn sep2() {}\nlet mode = \"remote\";\n",
        )
        .unwrap();

        let cli = parse_args([
            "merge".to_string(),
            base.display().to_string(),
            local.display().to_string(),
            remote.display().to_string(),
            output.display().to_string(),
        ])
        .unwrap();
        let mut app = App::new(cli, CellSize::new(16, 32), true, false, None).unwrap();
        assert!(app.merge_view.is_some());
        assert_eq!(app.merge_view.as_ref().unwrap().doc.slots.len(), 2);
        assert_eq!(app.merge_view.as_ref().unwrap().doc.unresolved_count(), 2);

        // Render with Kitty enabled -> must transmit BOTH left and right merge bezier images!
        let frame = app.render(140, 30);
        assert!(frame.contains(&format!("i={ID_MERGE_LEFT},")));
        assert!(frame.contains(&format!("i={ID_MERGE_RIGHT},")));
        assert!(frame.contains(kitty::PLACEHOLDER));
        // Second identical frame hits dual Kitty cache.
        let frame2 = app.render(140, 30);
        assert!(!frame2.contains("\x1b_Ga=T,"));

        // `gm` resolves the simple word-level conflict, leaving 1 unresolved conflict.
        app.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
        assert_eq!(app.merge_view.as_ref().unwrap().doc.unresolved_count(), 1);
        assert!(app
            .merge_view
            .as_ref()
            .unwrap()
            .doc
            .result_text()
            .contains("let cfg = (ALPHA, BETA);"));

        // First `w` while unresolved warns instead of saving.
        app.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE));
        assert!(!output.exists());
        assert!(app.status_msg.contains("unresolved"));

        // Step to the remaining conflict (`]c`), record topline & cursor, then `gb`
        // resolves it WITHOUT jumping the viewport or resetting cursor!
        app.handle_key(KeyEvent::new(KeyCode::Char(']'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        let top_before = app.merge_view.as_ref().unwrap().result_topline;
        let cur_before = app.merge_view.as_ref().unwrap().result_cursor;
        app.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
        assert_eq!(app.merge_view.as_ref().unwrap().doc.unresolved_count(), 0);
        assert_eq!(app.merge_view.as_ref().unwrap().result_topline, top_before);
        assert_eq!(app.merge_view.as_ref().unwrap().result_cursor, cur_before);

        // `u` undoes, `Ctrl-r` redoes cleanly.
        app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE));
        assert_eq!(app.merge_view.as_ref().unwrap().doc.unresolved_count(), 1);
        app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
        assert_eq!(app.merge_view.as_ref().unwrap().doc.unresolved_count(), 0);

        // `w` writes the resolved result to output!
        app.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE));
        let saved = std::fs::read_to_string(&output).unwrap();
        assert!(saved.contains("let cfg = (ALPHA, BETA);"));
        assert!(saved.contains("let mode = \"local\";\nlet mode = \"remote\";"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn git_conflict_opens_merge_view_and_saves_and_stages_resolution() {
        let dir = std::env::temp_dir().join(format!(
            "diffbandit_tui_git_merge_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let run_git = |args: &[&str]| -> std::process::Output {
            Command::new("git")
                .current_dir(&dir)
                .env("GIT_CONFIG_GLOBAL", if cfg!(windows) { "NUL" } else { "/dev/null" })
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(args)
                .output()
                .unwrap()
        };
        assert!(run_git(&["init", "-q", "-b", "main"]).status.success());
        assert!(run_git(&["config", "user.email", "test@example.com"])
            .status
            .success());
        assert!(run_git(&["config", "user.name", "Test User"])
            .status
            .success());
        assert!(run_git(&["config", "commit.gpgsign", "false"])
            .status
            .success());

        std::fs::write(dir.join("app.rs"), "fn mode() { \"base\" }\n").unwrap();
        assert!(run_git(&["add", "app.rs"]).status.success());
        assert!(run_git(&["commit", "-q", "-m", "base"]).status.success());

        assert!(run_git(&["checkout", "-q", "-b", "feature"]).status.success());
        std::fs::write(dir.join("app.rs"), "fn mode() { \"remote\" }\n").unwrap();
        assert!(run_git(&["commit", "-q", "-am", "feature"]).status.success());

        assert!(run_git(&["checkout", "-q", "main"]).status.success());
        std::fs::write(dir.join("app.rs"), "fn mode() { \"local\" }\n").unwrap();
        assert!(run_git(&["commit", "-q", "-am", "main"]).status.success());

        // Trigger a real merge conflict.
        let merge_out = run_git(&["merge", "feature"]);
        assert!(!merge_out.status.success());

        let repo = Repo::discover(&dir).unwrap();
        let mut app = App {
            repo: Some(repo),
            repo_summary: RepoSummary::default(),
            in_progress_op: None,
            scope: DiffScope::WorkingTree,
            base_scope: DiffScope::WorkingTree,
            entries: Vec::new(),
            selected_file: 0,
            panel_view: PanelViewMode::Tree,
            collapsed_dirs: HashSet::new(),
            panel_rows: Vec::new(),
            selected_row: 0,
            sidebar_scroll: 0,
            commits: Vec::new(),
            selected_commit: 0,
            log_scroll: 0,
            branches: Vec::new(),
            selected_branch: 0,
            branches_scroll: 0,
            stashes: Vec::new(),
            selected_stash: 0,
            stashes_scroll: 0,
            loaded: None,
            left_lines: Vec::new(),
            right_lines: Vec::new(),
            left_display_nums: Vec::new(),
            right_display_nums: Vec::new(),
            display_num_width: 0,
            hex_active: false,
            ignore_whitespace: false,
            editable_right: false,
            left_tokens: Vec::new(),
            right_tokens: Vec::new(),
            hunks: Vec::new(),
            display_hunks: Vec::new(),
            detect_moved: true,
            moves: Vec::new(),
            aligned_move: None,
            structured_overrides: HashMap::new(),
            structured_active: false,
            structured_summary: None,
            structured_available: false,
            base_paths: Vec::new(),
            cell_core_width: MIN_CONNECTOR_CORE_WIDTH,
            fold_unchanged: false,
            fold_context: 3,
            fold_groups: Vec::new(),
            fold_states: Vec::new(),
            left_row_map: RowMap::identity(),
            right_row_map: RowMap::identity(),
            fold_version: 0,
            hunk_stage_states: Vec::new(),
            current_hunk: 0,
            diff_cache: HashMap::new(),
            undo_stack: UndoStack::new(),
            left_topline: 1,
            right_topline: 1,
            left_cursor: 1,
            right_cursor: 1,
            active_side: DiffSide::Right,
            hscroll: 0,
            scroll_lock: true,
            focus: Focus::Diff,
            sidebar_open: true,
            sidebar_tab: SidebarTab::Files,
            return_tab: None,
            show_help: false,
            commit_modal: CommitModal::default(),
            file_actions_modal: FileActionsModal::default(),
            choice_modal: ChoiceModal::default(),
            prompt_modal: PromptModal::default(),
            pending_confirm: None,
            merge_view: None,
            rebase_view: None,
            rebase_return_tab: None,
            log_view: LogView::new(),
            branches_view: BranchesView::new(),
            stashes_view: StashesView::new(),
            ops_view: OpsView::new(),
            reflog_view: ReflogView::new(),
            pr_view: PrView::new(),
            pr_review: None,
            local_review: LocalReviewSession::new(
                "working tree",
                ReviewExportFormat::Markdown,
                None,
                false,
            ),
            folder_view: None,
            folder_child_active: false,
            file_filter: String::new(),
            filter_bar: FilterBar::default(),
            search: SearchState::default(),
            pending_kitty_deletes: String::new(),
            pending_osc52: String::new(),
            use_kitty: true,
            wedge_style: WedgeStyle::Unicode,
            in_tmux: false,
            colorspace: ImageColorspace::Srgb,
            cell: CellSize::new(16, 32),
            theme: Theme::dark(),
            status_msg: String::new(),
            pending_keys: String::new(),
            pending_file_boundary: None,
            chunk_anchor: None,
            should_quit: false,
            pending_external: None,
            layout: LayoutRects::default(),
            visible_ribbons: Vec::new(),
            gfx_cache: GfxCache::default(),
            image_view: ImageDiffState::new(),
            screen: Screen::new(140, 30),
        };
        app.refresh_all();

        // Conflicted file automatically opens 3-way MergeView!
        assert!(app.merge_view.is_some());
        assert_eq!(app.merge_view.as_ref().unwrap().doc.unresolved_count(), 1);
        let frame = app.render(140, 30);
        assert!(frame.contains("3-WAY MERGE"));

        // Accept REMOTE via `<<` even while Sidebar is focused, then undo with `u`,
        // then accept REMOTE again and save via `w` -> writes file, stages it, exits MergeView!
        app.focus = Focus::Sidebar;
        app.handle_key(KeyEvent::new(KeyCode::Char('<'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('<'), KeyModifiers::NONE));
        assert_eq!(app.merge_view.as_ref().unwrap().doc.unresolved_count(), 0);
        app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE));
        assert_eq!(app.merge_view.as_ref().unwrap().doc.unresolved_count(), 1);
        app.handle_key(KeyEvent::new(KeyCode::Char('<'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('<'), KeyModifiers::NONE));
        assert_eq!(app.merge_view.as_ref().unwrap().doc.unresolved_count(), 0);
        app.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE));
        assert!(app.merge_view.is_none());
        assert_eq!(
            std::fs::read_to_string(dir.join("app.rs")).unwrap(),
            "fn mode() { \"remote\" }\n"
        );
        // Next render emits Kitty delete commands for the exited merge connectors!
        let cleanup_frame = app.render(140, 30);
        assert!(cleanup_frame.contains("\x1b_Ga=d,d=I,"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn merge_cursor_applies_slot_and_non_conflicting_hunks_without_jumping() {
        let dir = std::env::temp_dir().join(format!(
            "diffbandit_tui_merge_fluid_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let base = dir.join("base.rs");
        let local = dir.join("local.rs");
        let remote = dir.join("remote.rs");
        let output = dir.join("out.rs");

        // Line 2: conflict #1
        // Line 5: non-conflicting LOCAL-only change (RESULT has LOCAL, differs from REMOTE)
        // Line 8: conflict #2
        // Line 11: non-conflicting REMOTE-only change (RESULT has REMOTE, differs from LOCAL)
        std::fs::write(
            &base,
            "l1\nconf1_base\nl3\nl4\nbanner_base\nl6\nl7\nconf2_base\nl9\nl10\ngrace_base\n",
        )
        .unwrap();
        std::fs::write(
            &local,
            "l1\nconf1_local\nl3\nl4\nbanner_local\nl6\nl7\nconf2_local\nl9\nl10\ngrace_base\n",
        )
        .unwrap();
        std::fs::write(
            &remote,
            "l1\nconf1_remote\nl3\nl4\nbanner_base\nl6\nl7\nconf2_remote\nl9\nl10\ngrace_remote\n",
        )
        .unwrap();

        let cli = parse_args([
            "merge".to_string(),
            base.display().to_string(),
            local.display().to_string(),
            remote.display().to_string(),
            output.display().to_string(),
        ])
        .unwrap();
        let mut app = App::new(cli, CellSize::new(16, 32), true, false, None).unwrap();
        let _ = app.render(140, 30);

        // Move cursor with `j` down to line 8 (conflict #2) without pressing `]c`.
        while app.merge_view.as_ref().unwrap().result_cursor < 8 {
            app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        }
        assert_eq!(app.merge_view.as_ref().unwrap().current_slot, 1);
        let top_before = app.merge_view.as_ref().unwrap().result_topline;

        // `<<` applies REMOTE specifically to conflict #2 (leaving conflict #1 untouched!)
        // and keeps cursor + topline steady.
        app.handle_key(KeyEvent::new(KeyCode::Char('<'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('<'), KeyModifiers::NONE));
        {
            let mv = app.merge_view.as_ref().unwrap();
            assert_eq!(mv.result_cursor, 8);
            assert_eq!(mv.result_topline, top_before);
            assert!(mv.doc.result_text().contains("conf2_remote"));
            assert!(mv.doc.result_text().contains("conf1_base"));
        }

        // Move cursor to line 5 (non-conflicting LOCAL change -> differs from REMOTE)
        // and press `<<` to pull REMOTE's `banner_base` into RESULT!
        while app.merge_view.as_ref().unwrap().result_cursor > 5 {
            app.handle_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE));
        }
        app.handle_key(KeyEvent::new(KeyCode::Char('<'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('<'), KeyModifiers::NONE));
        assert!(app
            .merge_view
            .as_ref()
            .unwrap()
            .doc
            .result_text()
            .contains("banner_base"));

        // Move cursor to line 11 (non-conflicting REMOTE change -> differs from LOCAL)
        // and press `>>` to pull LOCAL's `grace_base` into RESULT!
        while app.merge_view.as_ref().unwrap().result_cursor < 11 {
            app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        }
        app.handle_key(KeyEvent::new(KeyCode::Char('>'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('>'), KeyModifiers::NONE));
        assert!(app
            .merge_view
            .as_ref()
            .unwrap()
            .doc
            .result_text()
            .contains("grace_base"));

        // Undo reverts `grace_base` back to `grace_remote`.
        app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE));
        assert!(app
            .merge_view
            .as_ref()
            .unwrap()
            .doc
            .result_text()
            .contains("grace_remote"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn merge_applies_individual_sub_hunk_inside_clustered_conflict() {
        let dir = std::env::temp_dir().join(format!(
            "diffbandit_tui_merge_subhunk_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let base = dir.join("base.rs");
        let local = dir.join("local.rs");
        let remote = dir.join("remote.rs");
        let output = dir.join("out.rs");

        // Mirrors server.rs `impl Default`: REMOTE edits all 5 lines, while LOCAL
        // has TWO distinct ribbons (lines 2-3 changed, and line 6 inserted after line 5).
        std::fs::write(&base, "host: base\nport: 8080\ntimeout: 30\nmax: 128\nmetrics: false\n}\n")
            .unwrap();
        std::fs::write(
            &local,
            "host: base\nport: 9090\ntimeout: 45\nmax: 128\nmetrics: false\nworkers: 4\n}\n",
        )
        .unwrap();
        std::fs::write(
            &remote,
            "host: 0.0.0.0\nport: 8443\ntimeout: 60\nmax: 512\nmetrics: true\ntls: yes\n}\n",
        )
        .unwrap();

        let cli = parse_args([
            "merge".to_string(),
            base.display().to_string(),
            local.display().to_string(),
            remote.display().to_string(),
            output.display().to_string(),
        ])
        .unwrap();
        let mut app = App::new(cli, CellSize::new(16, 32), true, false, None).unwrap();
        let _ = app.render(140, 30);

        // Move cursor to line 5 (`metrics: false` — anchor of `workers: 4`) and press `>>`.
        while app.merge_view.as_ref().unwrap().result_cursor < 5 {
            app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        }
        app.handle_key(KeyEvent::new(KeyCode::Char('>'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('>'), KeyModifiers::NONE));

        let res = app.merge_view.as_ref().unwrap().doc.result_text();
        // ONLY `workers: 4` was inserted; `port: 8080` and `timeout: 30` were NOT overwritten!
        assert!(res.contains("workers: 4"));
        assert!(res.contains("port: 8080"));
        assert!(res.contains("timeout: 30"));
        assert!(!res.contains("port: 9090"));

        // Undo, switch to LOCAL pane (`Ctrl-w h`), jump directly onto LOCAL line 6 (`workers: 4`),
        // and press `>>` -> ALSO inserts ONLY `workers: 4`!
        app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE));
        assert!(!app
            .merge_view
            .as_ref()
            .unwrap()
            .doc
            .result_text()
            .contains("workers: 4"));
        app.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        app.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE));
        assert_eq!(
            app.merge_view.as_ref().unwrap().active_pane,
            MergePane::Local
        );
        app.merge_view.as_mut().unwrap().local_cursor = 6;
        app.handle_key(KeyEvent::new(KeyCode::Char('>'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('>'), KeyModifiers::NONE));
        let res2 = app.merge_view.as_ref().unwrap().doc.result_text();
        assert!(res2.contains("workers: 4"));
        assert!(res2.contains("port: 8080"));
        assert!(!res2.contains("port: 9090"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn word_emphasis_and_incremental_search_in_2way_and_3way() {
        let dir = std::env::temp_dir().join(format!(
            "diffbandit_tui_search_emph_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // --- 2-way diff: word-diff emphasis + /, n, N, Esc ---
        let left = dir.join("l.rs");
        let right = dir.join("r.rs");
        std::fs::write(
            &left,
            "fn one() { let port = 8080; }\nfn two() { let old_only = 1; }\nfn three() { let port = 8081; }\nfn four() { let x = 1; }\n",
        )
        .unwrap();
        std::fs::write(
            &right,
            "fn one() { let port = 9090; }\nfn two() { let kept = 1; }\nfn three() { let port = 9091; }\nfn four() { let x = 1; } // tail\n",
        )
        .unwrap();
        let cli = parse_args([
            "diff".to_string(),
            left.display().to_string(),
            right.display().to_string(),
        ])
        .unwrap();
        let mut app = App::new(cli, CellSize::new(16, 32), true, false, None).unwrap();
        let frame = app.render(120, 24);
        // Word-diff emphasis background (`emph_change` = #4e74b5 = 78;116;181) must appear!
        assert!(frame.contains("48;2;78;116;181"));
        // Appended EOL suffix (`// tail` on line 4) paints green `add.fill` to EOL (matching diffbandit.nvim)!
        let af = app.theme.ribbons.add.fill;
        assert!(frame.contains(&format!("48;2;{};{};{}", af.r, af.g, af.b)));

        // Press `/` and type `port` -> live-highlights and jumps to match 1/2 (line 1).
        app.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
        assert!(app.search.input_open);
        for ch in "port".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert_eq!(app.search.total_nav_matches(), 2);
        assert_eq!(app.right_cursor, 1);
        let search_frame = app.render(120, 24);
        // Active match pill (`search_cur_bg` = #f9e2af = 249;226;175) and bottom prompt appear.
        assert!(search_frame.contains("48;2;249;226;175"));
        assert!(search_frame.contains("/port▌"));

        // Confirm with Enter, then `n` jumps to line 3, `N` jumps back to line 1.
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(!app.search.input_open);
        app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
        assert_eq!(app.right_cursor, 3);
        app.handle_key(KeyEvent::new(KeyCode::Char('N'), KeyModifiers::NONE));
        assert_eq!(app.right_cursor, 1);

        // Esc in normal mode clears search highlights.
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.search.query.is_empty());
        let cleared_frame = app.render(120, 24);
        assert!(!cleared_frame.contains("48;2;249;226;175"));

        // Cancel with Esc while typing restores original cursor position!
        app.right_cursor = 2;
        app.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
        for ch in "9091".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert_eq!(app.right_cursor, 3);
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.right_cursor, 2);

        // --- 3-way merge: word-diff emphasis across all 3 panes + search into REMOTE ---
        let base = dir.join("base.rs");
        let local = dir.join("local.rs");
        let remote = dir.join("remote.rs");
        let out = dir.join("out.rs");
        std::fs::write(&base, "let cfg = (\"alpha\", \"beta\");\n").unwrap();
        std::fs::write(&local, "let cfg = (\"ALPHA_MAIN\", \"beta\");\n").unwrap();
        std::fs::write(&remote, "let cfg = (\"alpha\", \"BETA_TLS\");\n").unwrap();
        let mcli = parse_args([
            "merge".to_string(),
            base.display().to_string(),
            local.display().to_string(),
            remote.display().to_string(),
            out.display().to_string(),
        ])
        .unwrap();
        let mut mapp = App::new(mcli, CellSize::new(16, 32), true, false, None).unwrap();
        let mframe = mapp.render(140, 24);
        // Word-diff emphasis (`emph_change`) appears in 3-way merge panes!
        assert!(mframe.contains("48;2;78;116;181"));

        // Search for `BETA_TLS` (present only in REMOTE) jumps right to MergeRemote!
        mapp.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
        for ch in "BETA_TLS".chars() {
            mapp.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        mapp.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(mapp.search.total_nav_matches(), 1);
        assert_eq!(
            mapp.merge_view.as_ref().unwrap().active_pane,
            MergePane::Remote
        );
        let msframe = mapp.render(140, 24);
        assert!(msframe.contains("48;2;249;226;175"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tui_branches_stashes_and_remote_sync_workflow() {
        let dir = std::env::temp_dir().join(format!(
            "diffbandit_tui_br_st_test_{}",
            std::process::id()
        ));
        let bare = std::env::temp_dir().join(format!(
            "diffbandit_tui_br_st_bare_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&bare);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&bare).unwrap();

        let run_git = |cwd: &std::path::Path, args: &[&str]| {
            let out = Command::new("git")
                .current_dir(cwd)
                .env("GIT_CONFIG_GLOBAL", if cfg!(windows) { "NUL" } else { "/dev/null" })
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run_git(&bare, &["init", "-q", "--bare"]);
        run_git(&dir, &["init", "-q", "-b", "main"]);
        run_git(&dir, &["config", "user.email", "test@example.com"]);
        run_git(&dir, &["config", "user.name", "Test User"]);
        run_git(&dir, &["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.join("app.rs"), "fn main() { println!(\"v1\"); }\n").unwrap();
        run_git(&dir, &["add", "app.rs"]);
        run_git(&dir, &["commit", "-q", "-m", "initial"]);
        run_git(&dir, &["remote", "add", "origin", &bare.display().to_string()]);

        let repo = Repo::discover(&dir).unwrap();
        let mut app = App {
            repo: Some(repo),
            repo_summary: RepoSummary::default(),
            in_progress_op: None,
            scope: DiffScope::WorkingTree,
            base_scope: DiffScope::WorkingTree,
            entries: Vec::new(),
            selected_file: 0,
            panel_view: PanelViewMode::Tree,
            collapsed_dirs: HashSet::new(),
            panel_rows: Vec::new(),
            selected_row: 0,
            sidebar_scroll: 0,
            commits: Vec::new(),
            selected_commit: 0,
            log_scroll: 0,
            branches: Vec::new(),
            selected_branch: 0,
            branches_scroll: 0,
            stashes: Vec::new(),
            selected_stash: 0,
            stashes_scroll: 0,
            loaded: None,
            left_lines: Vec::new(),
            right_lines: Vec::new(),
            left_display_nums: Vec::new(),
            right_display_nums: Vec::new(),
            display_num_width: 0,
            hex_active: false,
            ignore_whitespace: false,
            editable_right: false,
            left_tokens: Vec::new(),
            right_tokens: Vec::new(),
            hunks: Vec::new(),
            display_hunks: Vec::new(),
            detect_moved: true,
            moves: Vec::new(),
            aligned_move: None,
            structured_overrides: HashMap::new(),
            structured_active: false,
            structured_summary: None,
            structured_available: false,
            base_paths: Vec::new(),
            cell_core_width: MIN_CONNECTOR_CORE_WIDTH,
            fold_unchanged: false,
            fold_context: 3,
            fold_groups: Vec::new(),
            fold_states: Vec::new(),
            left_row_map: RowMap::identity(),
            right_row_map: RowMap::identity(),
            fold_version: 0,
            hunk_stage_states: Vec::new(),
            current_hunk: 0,
            diff_cache: HashMap::new(),
            undo_stack: UndoStack::new(),
            left_topline: 1,
            right_topline: 1,
            left_cursor: 1,
            right_cursor: 1,
            active_side: DiffSide::Right,
            hscroll: 0,
            scroll_lock: true,
            focus: Focus::Sidebar,
            sidebar_open: true,
            sidebar_tab: SidebarTab::Files,
            return_tab: None,
            show_help: false,
            commit_modal: CommitModal::default(),
            file_actions_modal: FileActionsModal::default(),
            choice_modal: ChoiceModal::default(),
            prompt_modal: PromptModal::default(),
            pending_confirm: None,
            merge_view: None,
            rebase_view: None,
            rebase_return_tab: None,
            log_view: LogView::new(),
            branches_view: BranchesView::new(),
            stashes_view: StashesView::new(),
            ops_view: OpsView::new(),
            reflog_view: ReflogView::new(),
            pr_view: PrView::new(),
            pr_review: None,
            local_review: LocalReviewSession::new(
                "working tree",
                ReviewExportFormat::Markdown,
                None,
                false,
            ),
            folder_view: None,
            folder_child_active: false,
            file_filter: String::new(),
            filter_bar: FilterBar::default(),
            search: SearchState::default(),
            pending_kitty_deletes: String::new(),
            pending_osc52: String::new(),
            use_kitty: false,
            wedge_style: WedgeStyle::Unicode,
            in_tmux: false,
            colorspace: ImageColorspace::Srgb,
            cell: CellSize::new(16, 32),
            theme: Theme::dark(),
            status_msg: String::new(),
            pending_keys: String::new(),
            pending_file_boundary: None,
            chunk_anchor: None,
            should_quit: false,
            pending_external: None,
            layout: LayoutRects::default(),
            visible_ribbons: Vec::new(),
            gfx_cache: GfxCache::default(),
            image_view: ImageDiffState::new(),
            screen: Screen::new(120, 30),
        };
        app.refresh_all();

        // Push to origin via `P`, then fetch via `f`.
        app.handle_key(KeyEvent::new(KeyCode::Char('P'), KeyModifiers::SHIFT));
        assert!(app.status_msg.contains("origin/main"));
        app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE));
        assert!(app.status_msg.contains("Fetched"));

        // Open Branches tab (`3`), create `feat/demo` via `n` modal.
        app.handle_key(KeyEvent::new(KeyCode::Char('3'), KeyModifiers::NONE));
        assert_eq!(app.sidebar_tab, SidebarTab::Branches);
        app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
        assert!(app.prompt_modal.open);
        for ch in "feat/demo".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        let _ = app.render(120, 30);
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.repo_summary.branch, "feat/demo");

        // Make a working-tree edit, stash it via `Z` modal, inspect in `4` Stashes tab, pop via `p`!
        std::fs::write(dir.join("app.rs"), "fn main() { println!(\"stashed\"); }\n").unwrap();
        app.refresh_all();
        app.handle_key(KeyEvent::new(KeyCode::Char('Z'), KeyModifiers::SHIFT));
        assert!(app.prompt_modal.open);
        for ch in "wip".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.stashes.len(), 1);

        app.handle_key(KeyEvent::new(KeyCode::Char('4'), KeyModifiers::NONE));
        assert_eq!(app.sidebar_tab, SidebarTab::Stashes);
        let st_frame = app.render(120, 30);
        assert!(st_frame.contains("STASHES"));
        assert!(st_frame.contains("stash@{0}"));
        assert!(st_frame.contains("app.rs"));
        // Enter drills into stash diff, Esc pops right back to Stashes!
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.right_lines.join("\n").contains("stashed"));
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.sidebar_tab, SidebarTab::Stashes);

        app.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE));
        assert!(app.stashes.is_empty());
        assert!(std::fs::read_to_string(dir.join("app.rs"))
            .unwrap()
            .contains("stashed"));

        // Switch back to `main` via Branches workspace (`3`, select `main`, `Space`), then delete `feat/demo` (`d`, `d`).
        std::fs::write(dir.join("app.rs"), "fn main() { println!(\"v1\"); }\n").unwrap();
        app.handle_key(KeyEvent::new(KeyCode::Char('3'), KeyModifiers::NONE));
        assert!(app
            .branches_view
            .select_branch_by_name("main", app.repo.as_ref()));
        app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
        assert_eq!(app.repo_summary.branch, "main");
        // Staying in Branches workspace makes deleting the old branch immediate!
        assert_eq!(app.sidebar_tab, SidebarTab::Branches);
        assert!(app
            .branches_view
            .select_branch_by_name("feat/demo", app.repo.as_ref()));
        app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
        assert!(app.status_msg.contains("confirm"));
        app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
        assert!(!app.branches.iter().any(|b| b.name == "feat/demo"));

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&bare);
    }

    #[test]
    fn full_width_log_graph_kitty_details_toggle_and_diff_roundtrip() {
        use crate::log_view::ID_COMMIT_GRAPH;

        let dir = std::env::temp_dir().join(format!(
            "diffbandit_tui_log_graph_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let run_git = |args: &[&str]| {
            let out = Command::new("git")
                .current_dir(&dir)
                .env("GIT_CONFIG_GLOBAL", if cfg!(windows) { "NUL" } else { "/dev/null" })
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };

        run_git(&["init", "-q", "-b", "main"]);
        run_git(&["config", "user.email", "dev@example.com"]);
        run_git(&["config", "user.name", "Dev Author"]);
        run_git(&["config", "commit.gpgsign", "false"]);

        std::fs::write(dir.join("lib.rs"), "pub fn v() -> u32 { 1 }\n").unwrap();
        run_git(&["add", "lib.rs"]);
        run_git(&["commit", "-q", "-m", "initial commit"]);
        run_git(&["tag", "v0.1.0"]);

        // Side branch 1 (merged into main)
        run_git(&["checkout", "-q", "-b", "feat/bezier"]);
        std::fs::write(dir.join("bezier.rs"), "pub fn curve() {}\n").unwrap();
        run_git(&["add", "bezier.rs"]);
        run_git(&["commit", "-q", "-m", "add bezier curve"]);

        // Side branch 2 (unmerged, visible only when `--all` is ON)
        run_git(&["checkout", "-q", "-b", "exp/unmerged", "main"]);
        std::fs::write(dir.join("exp.rs"), "pub fn exp() {}\n").unwrap();
        run_git(&["add", "exp.rs"]);
        run_git(&["commit", "-q", "-m", "experimental branch work"]);

        // Back to main: advance + no-ff merge feat/bezier
        run_git(&["checkout", "-q", "main"]);
        std::fs::write(dir.join("lib.rs"), "pub fn v() -> u32 { 2 }\n").unwrap();
        run_git(&["commit", "-q", "-am", "bump version on main"]);
        run_git(&[
            "merge",
            "--no-ff",
            "-q",
            "-m",
            "Merge branch 'feat/bezier'",
            "feat/bezier",
        ]);

        let repo = Repo::discover(&dir).unwrap();
        let mut app = App {
            repo: Some(repo),
            repo_summary: RepoSummary::default(),
            in_progress_op: None,
            scope: DiffScope::WorkingTree,
            base_scope: DiffScope::WorkingTree,
            entries: Vec::new(),
            selected_file: 0,
            panel_view: PanelViewMode::Tree,
            collapsed_dirs: HashSet::new(),
            panel_rows: Vec::new(),
            selected_row: 0,
            sidebar_scroll: 0,
            commits: Vec::new(),
            selected_commit: 0,
            log_scroll: 0,
            branches: Vec::new(),
            selected_branch: 0,
            branches_scroll: 0,
            stashes: Vec::new(),
            selected_stash: 0,
            stashes_scroll: 0,
            loaded: None,
            left_lines: Vec::new(),
            right_lines: Vec::new(),
            left_display_nums: Vec::new(),
            right_display_nums: Vec::new(),
            display_num_width: 0,
            hex_active: false,
            ignore_whitespace: false,
            editable_right: false,
            left_tokens: Vec::new(),
            right_tokens: Vec::new(),
            hunks: Vec::new(),
            display_hunks: Vec::new(),
            detect_moved: true,
            moves: Vec::new(),
            aligned_move: None,
            structured_overrides: HashMap::new(),
            structured_active: false,
            structured_summary: None,
            structured_available: false,
            base_paths: Vec::new(),
            cell_core_width: MIN_CONNECTOR_CORE_WIDTH,
            fold_unchanged: false,
            fold_context: 3,
            fold_groups: Vec::new(),
            fold_states: Vec::new(),
            left_row_map: RowMap::identity(),
            right_row_map: RowMap::identity(),
            fold_version: 0,
            hunk_stage_states: Vec::new(),
            current_hunk: 0,
            diff_cache: HashMap::new(),
            undo_stack: UndoStack::new(),
            left_topline: 1,
            right_topline: 1,
            left_cursor: 1,
            right_cursor: 1,
            active_side: DiffSide::Right,
            hscroll: 0,
            scroll_lock: true,
            focus: Focus::Sidebar,
            sidebar_open: true,
            sidebar_tab: SidebarTab::Files,
            return_tab: None,
            show_help: false,
            commit_modal: CommitModal::default(),
            file_actions_modal: FileActionsModal::default(),
            choice_modal: ChoiceModal::default(),
            prompt_modal: PromptModal::default(),
            pending_confirm: None,
            merge_view: None,
            rebase_view: None,
            rebase_return_tab: None,
            log_view: LogView::new(),
            branches_view: BranchesView::new(),
            stashes_view: StashesView::new(),
            ops_view: OpsView::new(),
            reflog_view: ReflogView::new(),
            pr_view: PrView::new(),
            pr_review: None,
            local_review: LocalReviewSession::new(
                "working tree",
                ReviewExportFormat::Markdown,
                None,
                false,
            ),
            folder_view: None,
            folder_child_active: false,
            file_filter: String::new(),
            filter_bar: FilterBar::default(),
            search: SearchState::default(),
            pending_kitty_deletes: String::new(),
            pending_osc52: String::new(),
            use_kitty: true,
            wedge_style: WedgeStyle::Unicode,
            in_tmux: false,
            colorspace: ImageColorspace::Srgb,
            cell: CellSize::new(16, 32),
            theme: Theme::dark(),
            status_msg: String::new(),
            pending_keys: String::new(),
            pending_file_boundary: None,
            chunk_anchor: None,
            should_quit: false,
            pending_external: None,
            layout: LayoutRects::default(),
            visible_ribbons: Vec::new(),
            gfx_cache: GfxCache::default(),
            image_view: ImageDiffState::new(),
            screen: Screen::new(140, 32),
        };
        app.refresh_all();

        // Press `2` to enter full-width Commit Graph & Details view.
        app.handle_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE));
        assert_eq!(app.sidebar_tab, SidebarTab::Log);
        assert_eq!(app.log_view.commits.len(), 5);
        assert!(app.log_view.graph.max_lanes >= 2);

        let frame = app.render(140, 32);
        assert!(frame.contains("COMMIT GRAPH"));
        assert!(frame.contains(&format!("i={ID_COMMIT_GRAPH},")));
        assert!(frame.contains(kitty::PLACEHOLDER));
        assert!(frame.contains("HEAD → main"));
        assert!(frame.contains("tag: v0.1.0"));
        assert!(frame.contains("exp/unmerged"));

        // Second identical frame hits Kitty cache (zero re-transmissions).
        let frame2 = app.render(140, 32);
        assert!(!frame2.contains("\x1b_Ga=T,"));

        // Press `a` to toggle `--all` -> HEAD-only drops `exp/unmerged` (5 -> 4 commits).
        app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
        assert!(!app.log_view.all_branches);
        assert_eq!(app.log_view.commits.len(), 4);
        assert!(!app
            .log_view
            .commits
            .iter()
            .any(|c| c.subject.contains("experimental")));
        let det = app.log_view.selected_details().expect("merge details");
        assert_eq!(det.parents.len(), 2);

        // Toggle `gzk` -> Unicode cell graph fallback + Kitty delete of ID_COMMIT_GRAPH.
        for ch in ['g', 'z', 'k'] {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        let cell_frame = app.render(140, 32);
        assert!(cell_frame.contains(&format!("i={ID_COMMIT_GRAPH}")));
        assert!(cell_frame.contains("\x1b_Ga=d,d=I,"));
        assert!(cell_frame.contains('◉'));
        // Turn Kitty back on.
        for ch in ['g', 'z', 'k'] {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        let _ = app.render(140, 32);

        // Move to `add bezier curve`, Tab into Details, press Enter -> opens 2-way diff for bezier.rs
        // and emits Kitty delete for ID_COMMIT_GRAPH!
        let bz_idx = app
            .log_view
            .commits
            .iter()
            .position(|c| c.subject.contains("add bezier curve"))
            .unwrap();
        app.log_view.selected = bz_idx;
        if let Some(ref repo) = app.repo {
            app.log_view.ensure_details(repo);
        }
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(app.log_view.focus, LogFocus::Details);
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.sidebar_tab, SidebarTab::Files);
        assert_eq!(app.focus, Focus::Diff);
        assert!(app.entries.iter().any(|e| e.path == "bezier.rs"));
        let diff_frame = app.render(140, 32);
        assert!(diff_frame.contains(&format!("\x1b_Ga=d,d=I,i={ID_COMMIT_GRAPH}")));

        // Esc pops cleanly back to Commit Graph on the exact same commit!
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.sidebar_tab, SidebarTab::Log);
        assert_eq!(app.log_view.selected, bz_idx);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn full_width_branches_workspace_bezier_fork_and_compare_roundtrip() {
        use crate::branches_view::ID_BRANCH_GRAPH;

        let dir = std::env::temp_dir().join(format!(
            "diffbandit_tui_branches_ws_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let run_git = |args: &[&str]| {
            let out = Command::new("git")
                .current_dir(&dir)
                .env("GIT_CONFIG_GLOBAL", if cfg!(windows) { "NUL" } else { "/dev/null" })
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };

        run_git(&["init", "-q", "-b", "main"]);
        run_git(&["config", "user.email", "dev@example.com"]);
        run_git(&["config", "user.name", "Dev Author"]);
        run_git(&["config", "commit.gpgsign", "false"]);

        std::fs::write(dir.join("base.rs"), "pub fn base() -> u32 { 1 }\n").unwrap();
        run_git(&["add", "base.rs"]);
        run_git(&["commit", "-q", "-m", "fork origin baseline"]);

        // Diverging feature branch (2 commits ahead)
        run_git(&["checkout", "-q", "-b", "feature/curves"]);
        std::fs::write(dir.join("curves.rs"), "pub fn bezier() {}\n").unwrap();
        run_git(&["add", "curves.rs"]);
        run_git(&["commit", "-q", "-m", "feat: add bezier evaluator"]);
        std::fs::write(dir.join("curves.rs"), "pub fn bezier() {}\npub fn aa() {}\n").unwrap();
        run_git(&["commit", "-q", "-am", "feat: add aa ramp"]);

        // Main advances 1 commit after fork
        run_git(&["checkout", "-q", "main"]);
        std::fs::write(dir.join("base.rs"), "pub fn base() -> u32 { 2 }\n").unwrap();
        run_git(&["commit", "-q", "-am", "main: advance after fork"]);

        let repo = Repo::discover(&dir).unwrap();
        let mut app = App {
            repo: Some(repo),
            repo_summary: RepoSummary::default(),
            in_progress_op: None,
            scope: DiffScope::WorkingTree,
            base_scope: DiffScope::WorkingTree,
            entries: Vec::new(),
            selected_file: 0,
            panel_view: PanelViewMode::Tree,
            collapsed_dirs: HashSet::new(),
            panel_rows: Vec::new(),
            selected_row: 0,
            sidebar_scroll: 0,
            commits: Vec::new(),
            selected_commit: 0,
            log_scroll: 0,
            branches: Vec::new(),
            selected_branch: 0,
            branches_scroll: 0,
            stashes: Vec::new(),
            selected_stash: 0,
            stashes_scroll: 0,
            loaded: None,
            left_lines: Vec::new(),
            right_lines: Vec::new(),
            left_display_nums: Vec::new(),
            right_display_nums: Vec::new(),
            display_num_width: 0,
            hex_active: false,
            ignore_whitespace: false,
            editable_right: false,
            left_tokens: Vec::new(),
            right_tokens: Vec::new(),
            hunks: Vec::new(),
            display_hunks: Vec::new(),
            detect_moved: true,
            moves: Vec::new(),
            aligned_move: None,
            structured_overrides: HashMap::new(),
            structured_active: false,
            structured_summary: None,
            structured_available: false,
            base_paths: Vec::new(),
            cell_core_width: MIN_CONNECTOR_CORE_WIDTH,
            fold_unchanged: false,
            fold_context: 3,
            fold_groups: Vec::new(),
            fold_states: Vec::new(),
            left_row_map: RowMap::identity(),
            right_row_map: RowMap::identity(),
            fold_version: 0,
            hunk_stage_states: Vec::new(),
            current_hunk: 0,
            diff_cache: HashMap::new(),
            undo_stack: UndoStack::new(),
            left_topline: 1,
            right_topline: 1,
            left_cursor: 1,
            right_cursor: 1,
            active_side: DiffSide::Right,
            hscroll: 0,
            scroll_lock: true,
            focus: Focus::Sidebar,
            sidebar_open: true,
            sidebar_tab: SidebarTab::Files,
            return_tab: None,
            show_help: false,
            commit_modal: CommitModal::default(),
            file_actions_modal: FileActionsModal::default(),
            choice_modal: ChoiceModal::default(),
            prompt_modal: PromptModal::default(),
            pending_confirm: None,
            merge_view: None,
            rebase_view: None,
            rebase_return_tab: None,
            log_view: LogView::new(),
            branches_view: BranchesView::new(),
            stashes_view: StashesView::new(),
            ops_view: OpsView::new(),
            reflog_view: ReflogView::new(),
            pr_view: PrView::new(),
            pr_review: None,
            local_review: LocalReviewSession::new(
                "working tree",
                ReviewExportFormat::Markdown,
                None,
                false,
            ),
            folder_view: None,
            folder_child_active: false,
            file_filter: String::new(),
            filter_bar: FilterBar::default(),
            search: SearchState::default(),
            pending_kitty_deletes: String::new(),
            pending_osc52: String::new(),
            use_kitty: true,
            wedge_style: WedgeStyle::Unicode,
            in_tmux: false,
            colorspace: ImageColorspace::Srgb,
            cell: CellSize::new(16, 32),
            theme: Theme::dark(),
            status_msg: String::new(),
            pending_keys: String::new(),
            pending_file_boundary: None,
            chunk_anchor: None,
            should_quit: false,
            pending_external: None,
            layout: LayoutRects::default(),
            visible_ribbons: Vec::new(),
            gfx_cache: GfxCache::default(),
            image_view: ImageDiffState::new(),
            screen: Screen::new(140, 32),
        };
        app.refresh_all();

        // Press `3` -> Full-width Branches Workspace, then `j` to `feature/curves`.
        app.handle_key(KeyEvent::new(KeyCode::Char('3'), KeyModifiers::NONE));
        assert_eq!(app.sidebar_tab, SidebarTab::Branches);
        app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        assert_eq!(
            app.branches_view.selected_branch().map(|b| b.name.as_str()),
            Some("feature/curves")
        );

        let frame = app.render(140, 32);
        assert!(frame.contains("BRANCHES"));
        assert!(frame.contains("Local Branches (2)"));
        assert!(frame.contains("feature/curves"));
        assert!(frame.contains("[fork]"));
        assert!(frame.contains("curves.rs"));
        assert!(frame.contains(&format!("i={ID_BRANCH_GRAPH},")));
        assert!(frame.contains(kitty::PLACEHOLDER));

        // Second identical frame hits Kitty cache.
        let frame2 = app.render(140, 32);
        assert!(!frame2.contains("\x1b_Ga=T,"));

        // Pressing `Enter` directly on `feature/curves` in the Branches list opens its 2-way diff
        // and `Esc` pops right back to Branches on the exact same branch!
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.sidebar_tab, SidebarTab::Files);
        assert!(app.entries.iter().any(|e| e.path == "curves.rs"));
        let diff_frame_direct = app.render(140, 32);
        assert!(diff_frame_direct.contains(&format!("\x1b_Ga=d,d=I,i={ID_BRANCH_GRAPH}")));
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.sidebar_tab, SidebarTab::Branches);
        assert_eq!(
            app.branches_view.selected_branch().map(|b| b.name.as_str()),
            Some("feature/curves")
        );
        let _ = app.render(140, 32);

        // `Tab` focuses changed files, `Enter` opens 2-way Kitty diff for `main...feature/curves`
        // directly on `curves.rs` and deletes `ID_BRANCH_GRAPH`!
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(app.branches_view.focus, BranchFocus::Files);
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.sidebar_tab, SidebarTab::Files);
        assert_eq!(app.focus, Focus::Diff);
        assert!(app.entries.iter().any(|e| e.path == "curves.rs"));
        let diff_frame = app.render(140, 32);
        assert!(diff_frame.contains(&format!("\x1b_Ga=d,d=I,i={ID_BRANCH_GRAPH}")));

        // Esc pops cleanly back to Branches on the exact same branch!
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.sidebar_tab, SidebarTab::Branches);
        assert_eq!(
            app.branches_view.selected_branch().map(|b| b.name.as_str()),
            Some("feature/curves")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn full_width_stashes_workspace_and_live_fuzzy_filters() {
        use crate::log_view::ID_COMMIT_GRAPH;

        let dir = std::env::temp_dir().join(format!(
            "diffbandit_tui_stashes_fuzzy_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let run_git = |args: &[&str]| {
            let out = Command::new("git")
                .current_dir(&dir)
                .env("GIT_CONFIG_GLOBAL", if cfg!(windows) { "NUL" } else { "/dev/null" })
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };

        run_git(&["init", "-q", "-b", "main"]);
        run_git(&["config", "user.email", "dev@example.com"]);
        run_git(&["config", "user.name", "Dev Author"]);
        run_git(&["config", "commit.gpgsign", "false"]);

        std::fs::write(dir.join("alpha.rs"), "pub fn alpha() {}\n").unwrap();
        std::fs::write(dir.join("bezier.rs"), "pub fn curve() {}\n").unwrap();
        run_git(&["add", "."]);
        run_git(&["commit", "-q", "-m", "initial scaffold"]);

        run_git(&["checkout", "-q", "-b", "feature/bezier"]);
        std::fs::write(dir.join("bezier.rs"), "pub fn curve() { /* smooth */ }\n").unwrap();
        run_git(&["commit", "-q", "-am", "feat: smooth bezier ribbon"]);
        run_git(&["checkout", "-q", "main"]);

        // Two distinct stashes to test full-width Stashes workspace + live `/` filtering!
        std::fs::write(dir.join("alpha.rs"), "pub fn alpha() { /* stashed-1 */ }\n").unwrap();
        run_git(&["stash", "push", "-q", "-m", "wip: alpha experiment"]);
        std::fs::write(dir.join("bezier.rs"), "pub fn curve() { /* stashed-2 */ }\n").unwrap();
        run_git(&["stash", "push", "-q", "-m", "wip: bezier tweak"]);

        // Two working-tree changes to test Files panel `/` live fuzzy filter.
        std::fs::write(dir.join("alpha.rs"), "pub fn alpha() { /* wt */ }\n").unwrap();
        std::fs::write(dir.join("bezier.rs"), "pub fn curve() { /* wt */ }\n").unwrap();

        let repo = Repo::discover(&dir).unwrap();
        let mut app = App {
            repo: Some(repo),
            repo_summary: RepoSummary::default(),
            in_progress_op: None,
            scope: DiffScope::WorkingTree,
            base_scope: DiffScope::WorkingTree,
            entries: Vec::new(),
            selected_file: 0,
            panel_view: PanelViewMode::Tree,
            collapsed_dirs: HashSet::new(),
            panel_rows: Vec::new(),
            selected_row: 0,
            sidebar_scroll: 0,
            commits: Vec::new(),
            selected_commit: 0,
            log_scroll: 0,
            branches: Vec::new(),
            selected_branch: 0,
            branches_scroll: 0,
            stashes: Vec::new(),
            selected_stash: 0,
            stashes_scroll: 0,
            loaded: None,
            left_lines: Vec::new(),
            right_lines: Vec::new(),
            left_display_nums: Vec::new(),
            right_display_nums: Vec::new(),
            display_num_width: 0,
            hex_active: false,
            ignore_whitespace: false,
            editable_right: false,
            left_tokens: Vec::new(),
            right_tokens: Vec::new(),
            hunks: Vec::new(),
            display_hunks: Vec::new(),
            detect_moved: true,
            moves: Vec::new(),
            aligned_move: None,
            structured_overrides: HashMap::new(),
            structured_active: false,
            structured_summary: None,
            structured_available: false,
            base_paths: Vec::new(),
            cell_core_width: MIN_CONNECTOR_CORE_WIDTH,
            fold_unchanged: false,
            fold_context: 3,
            fold_groups: Vec::new(),
            fold_states: Vec::new(),
            left_row_map: RowMap::identity(),
            right_row_map: RowMap::identity(),
            fold_version: 0,
            hunk_stage_states: Vec::new(),
            current_hunk: 0,
            diff_cache: HashMap::new(),
            undo_stack: UndoStack::new(),
            left_topline: 1,
            right_topline: 1,
            left_cursor: 1,
            right_cursor: 1,
            active_side: DiffSide::Right,
            hscroll: 0,
            scroll_lock: true,
            focus: Focus::Sidebar,
            sidebar_open: true,
            sidebar_tab: SidebarTab::Files,
            return_tab: None,
            show_help: false,
            commit_modal: CommitModal::default(),
            file_actions_modal: FileActionsModal::default(),
            choice_modal: ChoiceModal::default(),
            prompt_modal: PromptModal::default(),
            pending_confirm: None,
            merge_view: None,
            rebase_view: None,
            rebase_return_tab: None,
            log_view: LogView::new(),
            branches_view: BranchesView::new(),
            stashes_view: StashesView::new(),
            ops_view: OpsView::new(),
            reflog_view: ReflogView::new(),
            pr_view: PrView::new(),
            pr_review: None,
            local_review: LocalReviewSession::new(
                "working tree",
                ReviewExportFormat::Markdown,
                None,
                false,
            ),
            folder_view: None,
            folder_child_active: false,
            file_filter: String::new(),
            filter_bar: FilterBar::default(),
            search: SearchState::default(),
            pending_kitty_deletes: String::new(),
            pending_osc52: String::new(),
            use_kitty: true,
            wedge_style: WedgeStyle::Unicode,
            in_tmux: false,
            colorspace: ImageColorspace::Srgb,
            cell: CellSize::new(16, 32),
            theme: Theme::dark(),
            status_msg: String::new(),
            pending_keys: String::new(),
            pending_file_boundary: None,
            chunk_anchor: None,
            should_quit: false,
            pending_external: None,
            layout: LayoutRects::default(),
            visible_ribbons: Vec::new(),
            gfx_cache: GfxCache::default(),
            image_view: ImageDiffState::new(),
            screen: Screen::new(140, 32),
        };
        app.refresh_all();
        assert_eq!(app.entries.len(), 2);

        // 1. Files sidebar live fuzzy filter (`/` -> "bez" -> 1 file, Esc clears back to 2).
        app.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
        assert!(app.filter_bar.active);
        for ch in "bez".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert_eq!(panel_tree::visible_file_indices(&app.panel_rows).len(), 1);
        let f_frame = app.render(140, 32);
        assert!(f_frame.contains("Filter files: bez▌"));
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(!app.filter_bar.active);
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(panel_tree::visible_file_indices(&app.panel_rows).len(), 2);

        // 2. Commit Graph (`2`) live fuzzy filter (`/` -> "bez" -> 1 commit + Kitty cleanup, Esc restores full DAG).
        app.handle_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE));
        let _ = app.render(140, 32);
        assert_eq!(app.log_view.visible_indices.len(), 2);
        app.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
        for ch in "bez".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert_eq!(app.log_view.visible_indices.len(), 1);
        let log_flt_frame = app.render(140, 32);
        assert!(log_flt_frame.contains(&format!("\x1b_Ga=d,d=I,i={ID_COMMIT_GRAPH}")));
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.log_view.visible_indices.len(), 2);

        // 3. Branches (`3`) live fuzzy filter (`/` -> "fbz" -> 1 branch, Esc clears).
        app.handle_key(KeyEvent::new(KeyCode::Char('3'), KeyModifiers::NONE));
        assert_eq!(app.branches_view.matched_branch_count(), 2);
        app.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
        for ch in "fbz".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert_eq!(app.branches_view.matched_branch_count(), 1);
        assert_eq!(
            app.branches_view.selected_branch().map(|b| b.name.as_str()),
            Some("feature/bezier")
        );
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.branches_view.matched_branch_count(), 2);

        // 4. Full-width Stashes workspace (`4`) + live fuzzy filter (`/` -> "alpha") + Enter diff + Esc back!
        app.handle_key(KeyEvent::new(KeyCode::Char('4'), KeyModifiers::NONE));
        assert_eq!(app.sidebar_tab, SidebarTab::Stashes);
        assert_eq!(app.stashes_view.visible_indices.len(), 2);
        app.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
        for ch in "alpha".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert_eq!(app.stashes_view.visible_indices.len(), 1);
        let st_frame = app.render(140, 32);
        assert!(st_frame.contains("STASHES"));
        assert!(st_frame.contains("wip: alpha experiment"));
        assert!(st_frame.contains("alpha.rs"));
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        // Now press Enter to drill into stash diff -> Esc pops back to Stashes!
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.sidebar_tab, SidebarTab::Files);
        assert!(app.right_lines.join("\n").contains("stashed-1"));
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.sidebar_tab, SidebarTab::Stashes);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cell_mode_renders_wedges_rails_halfblock_minimaps_and_3way_merge() {
        let dir = std::env::temp_dir().join(format!(
            "diffbandit-tui-cells-test-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let left_p = dir.join("left.rs");
        let right_p = dir.join("right.rs");
        std::fs::write(
            &left_p,
            "fn a() {}\nfn b() {}\nfn del_1() {}\nfn del_2() {}\nfn c() {}\nfn old_line() {}\nfn d() {}\nfn e() {}\nfn f() {}\nfn g() {}\n",
        )
        .unwrap();
        std::fs::write(
            &right_p,
            "fn a() {}\nfn b() {}\nfn add_1() {}\nfn add_2() {}\nfn c() {}\nfn new_line_1() {}\nfn new_line_2() {}\nfn d() {}\nfn e() {}\nfn f() {}\nfn g() {}\n",
        )
        .unwrap();

        let cli = CliArgs {
            scope: DiffScope::Files {
                left: left_p.clone(),
                right: right_p.clone(),
            },
            renderer: crate::cli::RendererMode::Cells,
            ..Default::default()
        };
        let mut app = App::new(cli, CellSize::new(16, 32), false, false, None).unwrap();
        let frame = app.render(120, 24);
        assert!(!frame.contains(kitty::PLACEHOLDER));
        // Must contain directional transition wedges (◥ / ◤) and half-block minimap (`▀`).
        assert!(frame.contains('◥') || frame.contains('◤'), "expected directional wedges in cell mode");
        assert!(frame.contains('▀'), "expected 2x half-block minimap cells");

        // 3-way merge in cell mode renders dual connectors with wedges and zero Kitty placeholders.
        let base_p = dir.join("base.rs");
        let loc_p = dir.join("loc.rs");
        let rem_p = dir.join("rem.rs");
        let out_p = dir.join("out.rs");
        std::fs::write(&base_p, "line 1\nline 2\nline 3\nline 4\n").unwrap();
        std::fs::write(&loc_p, "line 1\nlocal_added\nline 2\nline 3\nline 4\n").unwrap();
        std::fs::write(&rem_p, "line 1\nline 2\nremote_added\nline 3\nline 4\n").unwrap();
        std::fs::write(&out_p, "line 1\nline 2\nline 3\nline 4\n").unwrap();
        let mcli = CliArgs {
            scope: DiffScope::Files {
                left: loc_p.clone(),
                right: rem_p.clone(),
            },
            merge_files: Some(crate::cli::MergeFilesArg {
                base: base_p,
                local: loc_p,
                remote: rem_p,
                output: out_p,
            }),
            renderer: crate::cli::RendererMode::Cells,
            ..Default::default()
        };
        let mut mapp = App::new(mcli, CellSize::new(16, 32), false, false, None).unwrap();
        let mframe = mapp.render(140, 24);
        assert!(!mframe.contains(kitty::PLACEHOLDER));
        assert!(
            mframe.contains('◥') || mframe.contains('◤'),
            "expected directional wedges in 3-way merge cell mode"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn visual_rebase_planner_choice_modals_and_conflict_recovery() {
        let dir = std::env::temp_dir().join(format!(
            "diffbandit_tui_rebase_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .current_dir(&dir)
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.name", "Tester"]);
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "commit.gpgsign", "false"]);

        std::fs::write(dir.join("base.txt"), "base\n").unwrap();
        git(&["add", "base.txt"]);
        git(&["commit", "-q", "-m", "chore: base"]);

        for (file, msg) in [
            ("a.txt", "feat: alpha"),
            ("b.txt", "feat: beta"),
            ("c.txt", "wip: fixup gamma"),
            ("d.txt", "temp: drop delta"),
        ] {
            std::fs::write(dir.join(file), format!("{file}\n")).unwrap();
            git(&["add", file]);
            git(&["commit", "-q", "-m", msg]);
        }

        let repo = Repo::discover(&dir).unwrap();
        let mut app = App {
            repo: Some(repo),
            repo_summary: RepoSummary::default(),
            in_progress_op: None,
            scope: DiffScope::WorkingTree,
            base_scope: DiffScope::WorkingTree,
            entries: Vec::new(),
            selected_file: 0,
            panel_view: PanelViewMode::Tree,
            collapsed_dirs: HashSet::new(),
            panel_rows: Vec::new(),
            selected_row: 0,
            sidebar_scroll: 0,
            commits: Vec::new(),
            selected_commit: 0,
            log_scroll: 0,
            branches: Vec::new(),
            selected_branch: 0,
            branches_scroll: 0,
            stashes: Vec::new(),
            selected_stash: 0,
            stashes_scroll: 0,
            loaded: None,
            left_lines: Vec::new(),
            right_lines: Vec::new(),
            left_display_nums: Vec::new(),
            right_display_nums: Vec::new(),
            display_num_width: 0,
            hex_active: false,
            ignore_whitespace: false,
            editable_right: false,
            left_tokens: Vec::new(),
            right_tokens: Vec::new(),
            hunks: Vec::new(),
            display_hunks: Vec::new(),
            detect_moved: true,
            moves: Vec::new(),
            aligned_move: None,
            structured_overrides: HashMap::new(),
            structured_active: false,
            structured_summary: None,
            structured_available: false,
            base_paths: Vec::new(),
            cell_core_width: MIN_CONNECTOR_CORE_WIDTH,
            fold_unchanged: false,
            fold_context: 3,
            fold_groups: Vec::new(),
            fold_states: Vec::new(),
            left_row_map: RowMap::identity(),
            right_row_map: RowMap::identity(),
            fold_version: 0,
            hunk_stage_states: Vec::new(),
            current_hunk: 0,
            diff_cache: HashMap::new(),
            undo_stack: UndoStack::new(),
            left_topline: 1,
            right_topline: 1,
            left_cursor: 1,
            right_cursor: 1,
            active_side: DiffSide::Right,
            hscroll: 0,
            scroll_lock: true,
            focus: Focus::Sidebar,
            sidebar_open: true,
            sidebar_tab: SidebarTab::Files,
            return_tab: None,
            show_help: false,
            commit_modal: CommitModal::default(),
            file_actions_modal: FileActionsModal::default(),
            choice_modal: ChoiceModal::default(),
            prompt_modal: PromptModal::default(),
            pending_confirm: None,
            merge_view: None,
            rebase_view: None,
            rebase_return_tab: None,
            log_view: LogView::new(),
            branches_view: BranchesView::new(),
            stashes_view: StashesView::new(),
            ops_view: OpsView::new(),
            reflog_view: ReflogView::new(),
            pr_view: PrView::new(),
            pr_review: None,
            local_review: LocalReviewSession::new(
                "working tree",
                ReviewExportFormat::Markdown,
                None,
                false,
            ),
            folder_view: None,
            folder_child_active: false,
            file_filter: String::new(),
            filter_bar: FilterBar::default(),
            search: SearchState::default(),
            pending_kitty_deletes: String::new(),
            pending_osc52: String::new(),
            use_kitty: false,
            wedge_style: WedgeStyle::default(),
            in_tmux: false,
            colorspace: ImageColorspace::Srgb,
            cell: CellSize::new(16, 32),
            theme: Theme::dark(),
            status_msg: String::new(),
            pending_keys: String::new(),
            pending_file_boundary: None,
            chunk_anchor: None,
            should_quit: false,
            pending_external: None,
            layout: LayoutRects::default(),
            visible_ribbons: Vec::new(),
            gfx_cache: GfxCache::default(),
            image_view: ImageDiffState::new(),
            screen: Screen::new(140, 30),
        };
        app.refresh_all();
        app.open_log_view();
        // Move down 3 rows to "feat: alpha" (row 3: delta=0, gamma=1, beta=2, alpha=3).
        for _ in 0..3 {
            app.handle_key(KeyEvent::from(KeyCode::Char('j')));
        }
        // Press `X` to verify Safe Reset modal opens and Esc closes it.
        app.handle_key(KeyEvent::from(KeyCode::Char('X')));
        assert!(app.choice_modal.open);
        let reset_frame = app.render(140, 30);
        assert!(reset_frame.contains("Soft (--soft)"));
        assert!(reset_frame.contains("Hard (--hard)"));
        app.handle_key(KeyEvent::from(KeyCode::Esc));
        assert!(!app.choice_modal.open);

        // Press `i` to open Visual Interactive Rebase Planner from `feat: alpha`..HEAD (4 commits).
        app.handle_key(KeyEvent::from(KeyCode::Char('i')));
        assert!(app.rebase_view.is_some());
        assert_eq!(app.rebase_view.as_ref().unwrap().plan.len(), 4);

        // Guardrail: `s` on commit #1 is rejected.
        app.handle_key(KeyEvent::from(KeyCode::Char('s')));
        assert!(app.status_msg.contains("First active commit"));

        // Mark #2 squash, #3 fixup, #4 drop.
        app.handle_key(KeyEvent::from(KeyCode::Char('j')));
        app.handle_key(KeyEvent::from(KeyCode::Char('s')));
        app.handle_key(KeyEvent::from(KeyCode::Char('j')));
        app.handle_key(KeyEvent::from(KeyCode::Char('f')));
        app.handle_key(KeyEvent::from(KeyCode::Char('j')));
        app.handle_key(KeyEvent::from(KeyCode::Char('d')));

        let frame = app.render(140, 30);
        assert!(frame.contains("REBASE PLANNER"));
        assert!(frame.contains("[squash]"));
        assert!(frame.contains("[fixup ]"));
        assert!(frame.contains("[drop  ]"));
        assert!(frame.contains("╰─▲"));
        assert!(frame.contains("Resulting History (4 → 1 commits)"));

        // Press `x` -> confirmation modal -> Enter executes rebase!
        app.handle_key(KeyEvent::from(KeyCode::Char('x')));
        assert!(app.choice_modal.open);
        app.handle_key(KeyEvent::from(KeyCode::Enter));
        assert!(app.rebase_view.is_none());
        assert!(app.status_msg.contains("4 -> 1 commits"));
        assert!(dir.join("a.txt").exists());
        assert!(dir.join("b.txt").exists());
        assert!(dir.join("c.txt").exists());
        assert!(!dir.join("d.txt").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn jj_workbench_log_revsets_bookmarks_ops_and_conflict_handoff() {
        if !diffbandit_vcs::jj::is_available() {
            return;
        }
        let dir = std::env::temp_dir().join(format!(
            "diffbandit_tui_jj_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let jj = |args: &[&str]| {
            let out = Command::new("jj")
                .current_dir(&dir)
                .args(["--no-pager", "--color=never"])
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "jj {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        jj(&["git", "init", "--colocate"]);
        jj(&["config", "set", "--repo", "user.name", "JJ Tester"]);
        jj(&["config", "set", "--repo", "user.email", "jj@example.com"]);

        std::fs::write(dir.join("lib.rs"), "pub const V: &str = \"0.1.0\";\n").unwrap();
        jj(&["describe", "-m", "chore: initial"]);
        jj(&["bookmark", "create", "main", "-r", "@"]);

        jj(&["new", "-m", "feat: side-a"]);
        std::fs::write(dir.join("lib.rs"), "pub const V: &str = \"0.2.0-a\";\n").unwrap();
        jj(&["bookmark", "create", "side-a", "-r", "@"]);

        jj(&["new", "main", "-m", "feat: side-b"]);
        std::fs::write(dir.join("lib.rs"), "pub const V: &str = \"0.2.0-b\";\n").unwrap();
        jj(&["bookmark", "create", "side-b", "-r", "@"]);

        // Create a conflicted merge change (not current @ yet).
        jj(&["new", "side-a", "side-b", "-m", "merge: a + b"]);
        jj(&["new", "side-b", "-m", "feat: clean tip"]);

        let repo = Repo::discover(&dir).unwrap();
        assert!(repo.is_jj());
        let mut app = App {
            repo: Some(repo),
            repo_summary: RepoSummary::default(),
            in_progress_op: None,
            scope: DiffScope::WorkingTree,
            base_scope: DiffScope::WorkingTree,
            entries: Vec::new(),
            selected_file: 0,
            panel_view: PanelViewMode::Tree,
            collapsed_dirs: HashSet::new(),
            panel_rows: Vec::new(),
            selected_row: 0,
            sidebar_scroll: 0,
            commits: Vec::new(),
            selected_commit: 0,
            log_scroll: 0,
            branches: Vec::new(),
            selected_branch: 0,
            branches_scroll: 0,
            stashes: Vec::new(),
            selected_stash: 0,
            stashes_scroll: 0,
            loaded: None,
            left_lines: Vec::new(),
            right_lines: Vec::new(),
            left_display_nums: Vec::new(),
            right_display_nums: Vec::new(),
            display_num_width: 0,
            hex_active: false,
            ignore_whitespace: false,
            editable_right: false,
            left_tokens: Vec::new(),
            right_tokens: Vec::new(),
            hunks: Vec::new(),
            display_hunks: Vec::new(),
            detect_moved: true,
            moves: Vec::new(),
            aligned_move: None,
            structured_overrides: HashMap::new(),
            structured_active: false,
            structured_summary: None,
            structured_available: false,
            base_paths: Vec::new(),
            cell_core_width: MIN_CONNECTOR_CORE_WIDTH,
            fold_unchanged: false,
            fold_context: 3,
            fold_groups: Vec::new(),
            fold_states: Vec::new(),
            left_row_map: RowMap::identity(),
            right_row_map: RowMap::identity(),
            fold_version: 0,
            hunk_stage_states: Vec::new(),
            current_hunk: 0,
            diff_cache: HashMap::new(),
            undo_stack: UndoStack::new(),
            left_topline: 1,
            right_topline: 1,
            left_cursor: 1,
            right_cursor: 1,
            active_side: DiffSide::Right,
            hscroll: 0,
            scroll_lock: true,
            focus: Focus::Sidebar,
            sidebar_open: true,
            sidebar_tab: SidebarTab::Files,
            return_tab: None,
            show_help: false,
            commit_modal: CommitModal::default(),
            file_actions_modal: FileActionsModal::default(),
            choice_modal: ChoiceModal::default(),
            prompt_modal: PromptModal::default(),
            pending_confirm: None,
            merge_view: None,
            rebase_view: None,
            rebase_return_tab: None,
            log_view: LogView::new(),
            branches_view: BranchesView::new(),
            stashes_view: StashesView::new(),
            ops_view: OpsView::new(),
            reflog_view: ReflogView::new(),
            pr_view: PrView::new(),
            pr_review: None,
            local_review: LocalReviewSession::new(
                "working tree",
                ReviewExportFormat::Markdown,
                None,
                false,
            ),
            folder_view: None,
            folder_child_active: false,
            file_filter: String::new(),
            filter_bar: FilterBar::default(),
            search: SearchState::default(),
            pending_kitty_deletes: String::new(),
            pending_osc52: String::new(),
            use_kitty: false,
            wedge_style: WedgeStyle::default(),
            in_tmux: false,
            colorspace: ImageColorspace::Srgb,
            cell: CellSize::new(16, 32),
            theme: Theme::dark(),
            status_msg: String::new(),
            pending_keys: String::new(),
            pending_file_boundary: None,
            chunk_anchor: None,
            should_quit: false,
            pending_external: None,
            layout: LayoutRects::default(),
            visible_ribbons: Vec::new(),
            gfx_cache: GfxCache::default(),
            image_view: ImageDiffState::new(),
            screen: Screen::new(140, 32),
        };
        app.refresh_all();

        // Sidebar tabs show `3:Bm` and `4:Ops` in jj repos.
        let files_frame = app.render(140, 32);
        assert!(files_frame.contains("3:Bm"));
        assert!(files_frame.contains("4:Ops"));

        // 1. Open Change Graph (`2`), verify `[conflict]` pill & revset query `:`.
        app.handle_key(KeyEvent::from(KeyCode::Char('2')));
        let log_frame = app.render(140, 32);
        assert!(log_frame.contains("CHANGE GRAPH"));
        assert!(log_frame.contains("[conflict]"));

        // Filter via `:` custom revset `conflicts()`.
        app.handle_key(KeyEvent::from(KeyCode::Char(':')));
        assert!(app.prompt_modal.open);
        for ch in "conflicts()".chars() {
            app.handle_key(KeyEvent::from(KeyCode::Char(ch)));
        }
        app.handle_key(KeyEvent::from(KeyCode::Enter));
        assert_eq!(app.log_view.commits.len(), 1);
        assert!(app.log_view.commits[0].is_conflict);

        // Press `e` on the conflicted change -> auto-opens 3-way merge on `lib.rs`!
        app.handle_key(KeyEvent::from(KeyCode::Char('e')));
        assert_eq!(app.sidebar_tab, SidebarTab::Files);
        let mv = app.merge_view.as_ref().expect("3-way merge should auto-open");
        let combined = format!(
            "{}\n{}",
            mv.doc.local_lines.join("\n"),
            mv.doc.remote_lines.join("\n")
        );
        assert!(combined.contains("0.2.0-a"));
        assert!(combined.contains("0.2.0-b"));
        let merge_frame = app.render(180, 32);
        assert!(merge_frame.contains("3-WAY MERGE"));

        // Press `3` -> Bookmarks workspace.
        app.handle_key(KeyEvent::from(KeyCode::Char('3')));
        let bm_frame = app.render(140, 32);
        assert!(bm_frame.contains("BOOKMARKS"));
        assert!(bm_frame.contains("Local Bookmarks"));
        assert!(bm_frame.contains("side-a"));

        // Press `4` -> Operation Log (`4:Ops`) time machine!
        app.handle_key(KeyEvent::from(KeyCode::Char('4')));
        let ops_frame = app.render(140, 32);
        assert!(ops_frame.contains("OPERATION LOG"));
        assert!(ops_frame.contains("jj Time Machine"));
        assert!(app.ops_view.ops.len() >= 4);

        // Move to op #2 and press Enter -> opens Restore confirmation modal.
        app.handle_key(KeyEvent::from(KeyCode::Char('j')));
        app.handle_key(KeyEvent::from(KeyCode::Enter));
        assert!(app.choice_modal.open);
        let modal_frame = app.render(140, 32);
        assert!(modal_frame.contains("Restore Repo to Operation"));
        app.handle_key(KeyEvent::from(KeyCode::Esc));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn git_reflog_time_machine_diff_rescue_and_restore_roundtrip() {
        let dir = std::env::temp_dir().join(format!(
            "diffbandit_tui_reflog_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .current_dir(&dir)
                .env("GIT_CONFIG_GLOBAL", if cfg!(windows) { "NUL" } else { "/dev/null" })
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {:?} failed", args);
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.name", "Tester"]);
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.join("base.rs"), "fn base() {}\n").unwrap();
        git(&["add", "base.rs"]);
        git(&["commit", "-q", "-m", "chore: base"]);
        std::fs::write(dir.join("rescued.rs"), "pub fn treasure() -> i32 { 42 }\n").unwrap();
        git(&["add", "rescued.rs"]);
        git(&["commit", "-q", "-m", "feat: treasure"]);
        git(&["reset", "--hard", "HEAD~1"]);
        assert!(!dir.join("rescued.rs").exists());

        let repo = Repo::discover(&dir).unwrap();
        let mut app = App {
            repo: Some(repo),
            repo_summary: RepoSummary::default(),
            in_progress_op: None,
            scope: DiffScope::WorkingTree,
            base_scope: DiffScope::WorkingTree,
            entries: Vec::new(),
            selected_file: 0,
            panel_view: PanelViewMode::Tree,
            collapsed_dirs: HashSet::new(),
            panel_rows: Vec::new(),
            selected_row: 0,
            sidebar_scroll: 0,
            commits: Vec::new(),
            selected_commit: 0,
            log_scroll: 0,
            branches: Vec::new(),
            selected_branch: 0,
            branches_scroll: 0,
            stashes: Vec::new(),
            selected_stash: 0,
            stashes_scroll: 0,
            loaded: None,
            left_lines: Vec::new(),
            right_lines: Vec::new(),
            left_display_nums: Vec::new(),
            right_display_nums: Vec::new(),
            display_num_width: 0,
            hex_active: false,
            ignore_whitespace: false,
            editable_right: false,
            left_tokens: Vec::new(),
            right_tokens: Vec::new(),
            hunks: Vec::new(),
            display_hunks: Vec::new(),
            detect_moved: true,
            moves: Vec::new(),
            aligned_move: None,
            structured_overrides: HashMap::new(),
            structured_active: false,
            structured_summary: None,
            structured_available: false,
            base_paths: Vec::new(),
            cell_core_width: MIN_CONNECTOR_CORE_WIDTH,
            fold_unchanged: false,
            fold_context: 3,
            fold_groups: Vec::new(),
            fold_states: Vec::new(),
            left_row_map: RowMap::identity(),
            right_row_map: RowMap::identity(),
            fold_version: 0,
            hunk_stage_states: Vec::new(),
            current_hunk: 0,
            diff_cache: HashMap::new(),
            undo_stack: UndoStack::new(),
            left_topline: 1,
            right_topline: 1,
            left_cursor: 1,
            right_cursor: 1,
            active_side: DiffSide::Right,
            hscroll: 0,
            scroll_lock: true,
            focus: Focus::Sidebar,
            sidebar_open: true,
            sidebar_tab: SidebarTab::Files,
            return_tab: None,
            show_help: false,
            commit_modal: CommitModal::default(),
            file_actions_modal: FileActionsModal::default(),
            choice_modal: ChoiceModal::default(),
            prompt_modal: PromptModal::default(),
            pending_confirm: None,
            merge_view: None,
            rebase_view: None,
            rebase_return_tab: None,
            log_view: LogView::new(),
            branches_view: BranchesView::new(),
            stashes_view: StashesView::new(),
            ops_view: OpsView::new(),
            reflog_view: ReflogView::new(),
            pr_view: PrView::new(),
            pr_review: None,
            local_review: LocalReviewSession::new(
                "working tree",
                ReviewExportFormat::Markdown,
                None,
                false,
            ),
            folder_view: None,
            folder_child_active: false,
            file_filter: String::new(),
            filter_bar: FilterBar::default(),
            search: SearchState::default(),
            pending_kitty_deletes: String::new(),
            pending_osc52: String::new(),
            use_kitty: false,
            wedge_style: WedgeStyle::default(),
            in_tmux: false,
            colorspace: ImageColorspace::Srgb,
            cell: CellSize::new(16, 32),
            theme: Theme::dark(),
            status_msg: String::new(),
            pending_keys: String::new(),
            pending_file_boundary: None,
            chunk_anchor: None,
            should_quit: false,
            pending_external: None,
            layout: LayoutRects::default(),
            visible_ribbons: Vec::new(),
            gfx_cache: GfxCache::default(),
            image_view: ImageDiffState::new(),
            screen: Screen::new(150, 32),
        };
        app.refresh_all();

        // Press `O` -> opens Reflog Time Machine!
        app.handle_key(KeyEvent::from(KeyCode::Char('O')));
        assert_eq!(app.sidebar_tab, SidebarTab::Reflog);
        let frame0 = app.render(150, 32);
        assert!(frame0.contains("REFLOG TIME MACHINE"));
        assert!(frame0.contains("[RESET   ]"));
        assert!(frame0.contains("Identical to current HEAD"));

        // Move to `HEAD@{1}` (`feat: treasure`) -> inspector shows `Delta vs current HEAD` with `rescued.rs`!
        app.handle_key(KeyEvent::from(KeyCode::Char('j')));
        let frame1 = app.render(150, 32);
        assert!(frame1.contains("Delta vs current HEAD"));
        assert!(frame1.contains("rescued.rs"));

        // Press `Enter` -> opens side-by-side diff of `HEAD..HEAD@{1}`, then `Esc` pops back to Reflog!
        app.handle_key(KeyEvent::from(KeyCode::Enter));
        assert_eq!(app.sidebar_tab, SidebarTab::Files);
        assert!(app.right_lines.join("\n").contains("treasure"));
        app.handle_key(KeyEvent::from(KeyCode::Esc));
        assert_eq!(app.sidebar_tab, SidebarTab::Reflog);

        // Press `b` -> rescue branch prompt pre-filled with `rescue/<sha>`, Enter creates it!
        app.handle_key(KeyEvent::from(KeyCode::Char('b')));
        assert!(app.prompt_modal.open);
        assert!(app.prompt_modal.input.starts_with("rescue/"));
        app.handle_key(KeyEvent::from(KeyCode::Enter));
        assert!(app.status_msg.contains("Created rescue branch rescue/"));

        // Press `r` -> Time-Travel Reset picker -> `1` (Soft) restores `feat: treasure`!
        app.handle_key(KeyEvent::from(KeyCode::Char('r')));
        assert!(app.choice_modal.open);
        let rframe = app.render(150, 32);
        assert!(rframe.contains("Time-Travel main to HEAD@{1}"));
        app.handle_key(KeyEvent::from(KeyCode::Char('1')));
        assert!(app.status_msg.contains("Reset (soft)"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cli_parses_pr_browser_and_pr_number() {
        let a = crate::cli::parse_args(["pr".to_string()]).expect("pr browser");
        assert!(a.open_prs);
        assert_eq!(a.open_pr_number, None);

        let b = crate::cli::parse_args(["pr".to_string(), "#42".to_string()]).expect("pr #42");
        assert!(!b.open_prs);
        assert_eq!(b.open_pr_number, Some(42));
    }

    #[cfg(unix)]
    #[test]
    fn pr_browser_review_scopes_threads_ci_logs_and_atomic_submit() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!(
            "diffbandit-tui-pr-review-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let git = |args: &[&str]| {
            let st = Command::new("git")
                .args(args)
                .current_dir(&dir)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .expect("git");
            assert!(
                st.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&st.stderr)
            );
            String::from_utf8_lossy(&st.stdout).trim().to_string()
        };

        git(&["init", "-b", "main"]);
        git(&["config", "user.name", "Reviewer"]);
        git(&["config", "user.email", "reviewer@example.com"]);
        git(&["config", "commit.gpgsign", "false"]);

        std::fs::write(
            dir.join("server.rs"),
            "fn handle(req: &str) -> usize {\n    let len = req.len();\n    len\n}\n",
        )
        .unwrap();
        std::fs::write(dir.join("README.md"), "# Demo\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-m", "initial"]);
        let base_oid = git(&["rev-parse", "HEAD"]);

        // Create a feature branch with 2 commits (simulating a PR with follow-up commit).
        git(&["checkout", "-b", "feat/pr-42"]);
        std::fs::write(
            dir.join("server.rs"),
            "fn handle(req: &str) -> usize {\n    if req.is_empty() {\n        return 0;\n    }\n    req.trim().len()\n}\n",
        )
        .unwrap();
        git(&["add", "server.rs"]);
        git(&["commit", "-m", "feat: guard empty requests"]);
        let commit1_oid = git(&["rev-parse", "HEAD"]);

        std::fs::write(dir.join("README.md"), "# Demo\n\nSupports empty request guards.\n").unwrap();
        git(&["add", "README.md"]);
        git(&["commit", "-m", "docs: document empty guard"]);
        let head_oid = git(&["rev-parse", "HEAD"]);

        // Switch back to main AND leave an uncommitted local file to verify ZERO working-tree disruption!
        git(&["checkout", "main"]);
        std::fs::write(dir.join("local_wip.txt"), "do not touch me\n").unwrap();

        // Build a deterministic mock `gh` CLI script recording mutations/submissions to a log file.
        let gh_log = dir.join("gh_calls.log");
        let gh_script = dir.join("mock_gh.sh");
        let script_body = format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
LOG="{log}"
echo "ARGS: $*" >> "$LOG"
if [[ "${{1:-}}" == "repo" && "${{2:-}}" == "view" ]]; then
  echo '{{"nameWithOwner":"acme/demo"}}'
  exit 0
fi
if [[ "${{1:-}}" == "pr" && "${{2:-}}" == "list" ]]; then
  cat <<'EOF'
[
  {{
    "number": 42,
    "title": "Guard empty requests in server",
    "state": "OPEN",
    "isDraft": false,
    "author": {{"login": "alice"}},
    "headRefName": "feat/pr-42",
    "baseRefName": "main",
    "headRefOid": "{head}",
    "baseRefOid": "{base}",
    "additions": 6,
    "deletions": 1,
    "changedFiles": 2,
    "reviewDecision": "REVIEW_REQUIRED",
    "updatedAt": "2026-12-14T16:00:00Z",
    "url": "https://github.com/acme/demo/pull/42",
    "labels": [{{"name": "bugfix"}}, {{"name": "backend"}}],
    "body": "Adds empty request guard and updates docs.",
    "statusCheckRollup": [
      {{"name": "clippy", "status": "COMPLETED", "conclusion": "SUCCESS", "detailsUrl": "https://github.com/acme/demo/actions/runs/55511/job/1"}},
      {{"name": "unit-tests", "status": "COMPLETED", "conclusion": "FAILURE", "detailsUrl": "https://github.com/acme/demo/actions/runs/55511/job/2"}}
    ]
  }}
]
EOF
  exit 0
fi
if [[ "${{1:-}}" == "run" && "${{2:-}}" == "view" ]]; then
  printf "test_empty_guard ... FAILED\nassertion failed: expected 0\n"
  exit 0
fi
if [[ "${{1:-}}" == "api" && "${{2:-}}" == "graphql" ]]; then
  ALL="$*"
  if [[ "$ALL" == *"markFileAsViewed"* ]]; then
    echo "MUTATION: markFileAsViewed" >> "$LOG"
    echo '{{"data":{{"markFileAsViewed":{{"pullRequest":{{"id":"PR_42"}}}}}}}}'
    exit 0
  fi
  if [[ "$ALL" == *"resolveReviewThread"* ]]; then
    echo "MUTATION: resolveReviewThread" >> "$LOG"
    echo '{{"data":{{"resolveReviewThread":{{"thread":{{"id":"T_1","isResolved":true}}}}}}}}'
    exit 0
  fi
  if [[ "$ALL" == *"addPullRequestReviewThreadReply"* ]]; then
    echo "MUTATION: addPullRequestReviewThreadReply" >> "$LOG"
    echo '{{"data":{{"addPullRequestReviewThreadReply":{{"comment":{{"id":"RC_NEW"}}}}}}}}'
    exit 0
  fi
  cat <<'EOF'
{{
  "data": {{
    "viewer": {{"login": "corey"}},
    "repository": {{
      "pullRequest": {{
        "id": "PR_42",
        "number": 42,
        "title": "Guard empty requests in server",
        "body": "Adds empty request guard and updates docs.",
        "state": "OPEN",
        "isDraft": false,
        "url": "https://github.com/acme/demo/pull/42",
        "updatedAt": "2026-12-14T16:00:00Z",
        "additions": 6,
        "deletions": 1,
        "changedFiles": 2,
        "reviewDecision": "REVIEW_REQUIRED",
        "baseRefName": "main",
        "baseRefOid": "{base}",
        "headRefName": "feat/pr-42",
        "headRefOid": "{head}",
        "author": {{"login": "alice"}},
        "labels": {{"nodes": [{{"name": "bugfix"}}]}},
        "commits": {{"nodes": [
          {{"commit": {{"oid": "{c1}", "abbreviatedOid": "{c1s}", "messageHeadline": "feat: guard empty requests", "committedDate": "2026-12-14T14:00:00Z", "author": {{"name": "Alice", "user": {{"login": "alice"}}}}}}}},
          {{"commit": {{"oid": "{head}", "abbreviatedOid": "{heads}", "messageHeadline": "docs: document empty guard", "committedDate": "2026-12-14T15:30:00Z", "author": {{"name": "Alice", "user": {{"login": "alice"}}}}}}}}
        ]}},
        "files": {{"nodes": [
          {{"path": "README.md", "additions": 2, "deletions": 0, "changeType": "MODIFIED", "viewerViewedState": "UNVIEWED"}},
          {{"path": "server.rs", "additions": 4, "deletions": 1, "changeType": "MODIFIED", "viewerViewedState": "UNVIEWED"}}
        ]}},
        "reviews": {{"nodes": [
          {{"id": "REV_1", "state": "COMMENTED", "body": "Initial pass looks clean", "submittedAt": "2026-12-14T14:30:00Z", "author": {{"login": "corey"}}, "commit": {{"oid": "{c1}"}}}}
        ]}},
        "comments": {{"nodes": [
          {{"id": "TC_1", "body": "Ready for review!", "createdAt": "2026-12-14T15:35:00Z", "author": {{"login": "alice"}}}}
        ]}},
        "reviewThreads": {{"nodes": [
          {{
            "id": "T_1",
            "isResolved": false,
            "isOutdated": false,
            "path": "server.rs",
            "line": 2,
            "originalLine": 2,
            "startLine": null,
            "originalStartLine": null,
            "diffSide": "RIGHT",
            "comments": {{"nodes": [
              {{"id": "RC_1", "databaseId": 101, "body": "Should we trim before checking is_empty?", "createdAt": "2026-12-14T14:31:00Z", "authorAssociation": "OWNER", "diffHunk": "@@ -1,4 +1,6 @@", "isMinimized": false, "author": {{"login": "corey"}}}}
            ]}}
          }}
        ]}},
        "latestCommit": {{"nodes": [
          {{"commit": {{"statusCheckRollup": {{"state": "FAILURE", "contexts": {{"nodes": [
            {{"__typename": "CheckRun", "name": "clippy", "status": "COMPLETED", "conclusion": "SUCCESS", "detailsUrl": "https://github.com/acme/demo/actions/runs/55511/job/1", "checkSuite": {{"workflowRun": {{"databaseId": 55511, "workflow": {{"name": "CI"}}}}}}}},
            {{"__typename": "CheckRun", "name": "unit-tests", "status": "COMPLETED", "conclusion": "FAILURE", "detailsUrl": "https://github.com/acme/demo/actions/runs/55511/job/2", "checkSuite": {{"workflowRun": {{"databaseId": 55511, "workflow": {{"name": "CI"}}}}}}}}
          ]}}}}}}}}
        ]}}
      }}
    }}
  }}
}}
EOF
  exit 0
fi
if [[ "${{1:-}}" == "api" && "${{2:-}}" == *"/pulls/42/reviews" ]]; then
  BODY=$(cat)
  echo "SUBMIT_PAYLOAD: $BODY" >> "$LOG"
  echo '{{"id": 999}}'
  exit 0
fi
echo '{{}}'
"#,
            log = gh_log.display(),
            base = base_oid,
            head = head_oid,
            heads = &head_oid[..7],
            c1 = commit1_oid,
            c1s = &commit1_oid[..7],
        );
        std::fs::write(&gh_script, script_body).unwrap();
        let mut perms = std::fs::metadata(&gh_script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&gh_script, perms).unwrap();

        let prev_gh = std::env::var("DIFFBANDIT_GH_BIN").ok();
        std::env::set_var("DIFFBANDIT_GH_BIN", &gh_script);

        let repo = Repo::discover(&dir).expect("open git repo");
        let mut app = App {
            repo: Some(repo),
            repo_summary: RepoSummary::default(),
            in_progress_op: None,
            scope: DiffScope::WorkingTree,
            base_scope: DiffScope::WorkingTree,
            entries: Vec::new(),
            selected_file: 0,
            panel_view: PanelViewMode::List,
            collapsed_dirs: HashSet::new(),
            panel_rows: Vec::new(),
            selected_row: 0,
            sidebar_scroll: 0,
            commits: Vec::new(),
            selected_commit: 0,
            log_scroll: 0,
            branches: Vec::new(),
            selected_branch: 0,
            branches_scroll: 0,
            stashes: Vec::new(),
            selected_stash: 0,
            stashes_scroll: 0,
            loaded: None,
            left_lines: Vec::new(),
            right_lines: Vec::new(),
            left_display_nums: Vec::new(),
            right_display_nums: Vec::new(),
            display_num_width: 0,
            hex_active: false,
            ignore_whitespace: false,
            editable_right: false,
            left_tokens: Vec::new(),
            right_tokens: Vec::new(),
            hunks: Vec::new(),
            display_hunks: Vec::new(),
            detect_moved: true,
            moves: Vec::new(),
            aligned_move: None,
            structured_overrides: HashMap::new(),
            structured_active: false,
            structured_summary: None,
            structured_available: false,
            base_paths: Vec::new(),
            cell_core_width: MIN_CONNECTOR_CORE_WIDTH,
            fold_unchanged: false,
            fold_context: 3,
            fold_groups: Vec::new(),
            fold_states: Vec::new(),
            left_row_map: RowMap::identity(),
            right_row_map: RowMap::identity(),
            fold_version: 0,
            hunk_stage_states: Vec::new(),
            current_hunk: 0,
            diff_cache: HashMap::new(),
            undo_stack: UndoStack::new(),
            left_topline: 1,
            right_topline: 1,
            left_cursor: 1,
            right_cursor: 1,
            active_side: DiffSide::Right,
            hscroll: 0,
            scroll_lock: true,
            focus: Focus::Sidebar,
            sidebar_open: true,
            sidebar_tab: SidebarTab::Files,
            return_tab: None,
            show_help: false,
            commit_modal: CommitModal::default(),
            file_actions_modal: FileActionsModal::default(),
            choice_modal: ChoiceModal::default(),
            prompt_modal: PromptModal::default(),
            pending_confirm: None,
            merge_view: None,
            rebase_view: None,
            rebase_return_tab: None,
            log_view: LogView::new(),
            branches_view: BranchesView::new(),
            stashes_view: StashesView::new(),
            ops_view: OpsView::new(),
            reflog_view: ReflogView::new(),
            pr_view: PrView::new(),
            pr_review: None,
            local_review: LocalReviewSession::new(
                "working tree",
                ReviewExportFormat::Markdown,
                None,
                false,
            ),
            folder_view: None,
            folder_child_active: false,
            file_filter: String::new(),
            filter_bar: FilterBar::default(),
            search: SearchState::default(),
            pending_kitty_deletes: String::new(),
            pending_osc52: String::new(),
            use_kitty: false,
            wedge_style: WedgeStyle::Unicode,
            in_tmux: false,
            colorspace: ImageColorspace::Srgb,
            cell: CellSize::HIDPI_ESTIMATE,
            theme: Theme::dark(),
            status_msg: String::new(),
            pending_keys: String::new(),
            pending_file_boundary: None,
            chunk_anchor: None,
            should_quit: false,
            pending_external: None,
            layout: LayoutRects::default(),
            visible_ribbons: Vec::new(),
            gfx_cache: GfxCache::default(),
            image_view: ImageDiffState::new(),
            screen: Screen::new(160, 36),
        };
        app.refresh_all();

        // 1. Press `6` -> opens full-width PR Browser Workspace!
        app.handle_key(KeyEvent::from(KeyCode::Char('6')));
        assert_eq!(app.sidebar_tab, SidebarTab::Prs);
        let browser_frame = app.render(160, 36);
        assert!(browser_frame.contains("PULL REQUESTS (gh)"));
        assert!(browser_frame.contains("#42"));
        assert!(browser_frame.contains("Guard empty requests in server"));
        assert!(browser_frame.contains("unit-tests"));

        // 2. Press `Enter` -> enters PR Review Mode without touching `main` or `local_wip.txt`!
        app.handle_key(KeyEvent::from(KeyCode::Enter));
        assert_eq!(app.sidebar_tab, SidebarTab::Files);
        assert!(app.pr_review.is_some());
        assert_eq!(git(&["branch", "--show-current"]), "main");
        assert!(dir.join("local_wip.txt").exists());
        let review_frame = app.render(160, 36);
        assert!(review_frame.contains("PR #42 [Full PR]"));
        assert!(review_frame.contains("Viewed 0/2"));

        // 3. Mark current file viewed with `V` -> syncs to GitHub & jumps to next unviewed file!
        app.handle_key(KeyEvent::from(KeyCode::Char('V')));
        assert_eq!(app.pr_review.as_ref().unwrap().details.viewed_file_count(), 1);

        // 4. Jump to unresolved thread with `]t` -> lands on `server.rs:L2` & inline pill renders!
        app.handle_key(KeyEvent::from(KeyCode::Char(']')));
        app.handle_key(KeyEvent::from(KeyCode::Char('t')));
        assert_eq!(app.current_entry_path(), Some("server.rs"));
        assert_eq!(app.right_cursor, 2);
        let thread_frame = app.render(160, 36);
        assert!(thread_frame.contains("@corey: \"Should"));

        // 5. Inspect thread drawer (`Enter`), stage a reply (`r` + text + `Ctrl-S`), resolve (`x`), close (`Esc`).
        app.handle_key(KeyEvent::from(KeyCode::Enter));
        assert!(matches!(
            app.pr_review.as_ref().unwrap().modal,
            Some(PrModal::ThreadDrawer { .. })
        ));
        app.handle_key(KeyEvent::from(KeyCode::Char('r')));
        for ch in "Good catch, trimming first!".chars() {
            app.handle_key(KeyEvent::from(KeyCode::Char(ch)));
        }
        app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert_eq!(app.pr_review.as_ref().unwrap().staged.comments.len(), 1);
        app.handle_key(KeyEvent::from(KeyCode::Char('x')));
        assert!(app.pr_review.as_ref().unwrap().details.threads[0].is_resolved);
        app.handle_key(KeyEvent::from(KeyCode::Esc));

        // 6. Visual line-range selection (`V`, `j`) + Code Suggestion (`s`, `Ctrl-S`)!
        app.handle_key(KeyEvent::from(KeyCode::Char('V')));
        app.handle_key(KeyEvent::from(KeyCode::Char('j')));
        app.handle_key(KeyEvent::from(KeyCode::Char('s')));
        assert!(matches!(
            app.pr_review.as_ref().unwrap().modal,
            Some(PrModal::Composer(_))
        ));
        // The cursor starts inside the fence and moves up; long lines wrap instead of being clipped.
        app.handle_key(KeyEvent::from(KeyCode::Up));
        app.handle_key(KeyEvent::from(KeyCode::Home));
        let long_line = format!("// {}wrapped-tail", "word ".repeat(20));
        for ch in long_line.chars() {
            app.handle_key(KeyEvent::from(KeyCode::Char(ch)));
        }
        assert!(app.render(160, 36).contains("wrapped-tail"));
        app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert_eq!(app.pr_review.as_ref().unwrap().staged.comments.len(), 2);
        let sug = &app.pr_review.as_ref().unwrap().staged.comments[1];
        assert!(sug.is_suggestion);
        assert_eq!(sug.start_line, Some(2));
        assert_eq!(sug.line, 3);
        assert!(sug.body.contains("```suggestion"));
        assert!(sug.body.starts_with(&format!("```suggestion\n{long_line}")), "{}", sug.body);

        // 7. Cycle PR diff scopes (`m`): Full PR -> Commit 1/2 -> Since My Last Review -> Full PR.
        app.handle_key(KeyEvent::from(KeyCode::Char('m')));
        assert!(matches!(
            app.pr_review.as_ref().unwrap().scope_mode,
            PrDiffScopeMode::SingleCommit(0)
        ));
        app.handle_key(KeyEvent::from(KeyCode::Char('m')));
        assert!(matches!(
            app.pr_review.as_ref().unwrap().scope_mode,
            PrDiffScopeMode::SinceLastReview(_)
        ));
        // Only README.md changed since last review!
        assert_eq!(app.entries.len(), 1);
        assert_eq!(app.entries[0].path, "README.md");
        app.handle_key(KeyEvent::from(KeyCode::Char('m')));
        assert!(matches!(
            app.pr_review.as_ref().unwrap().scope_mode,
            PrDiffScopeMode::FullPr
        ));

        // 8. Open CI Checks (`X`), select failing `unit-tests`, press `Enter` -> loads failed log!
        app.handle_key(KeyEvent::from(KeyCode::Char('X')));
        app.handle_key(KeyEvent::from(KeyCode::Char('j')));
        app.handle_key(KeyEvent::from(KeyCode::Enter));
        let log_frame = app.render(160, 36);
        assert!(log_frame.contains("test_empty_guard ... FAILED"));
        app.handle_key(KeyEvent::from(KeyCode::Esc)); // back to checks
        app.handle_key(KeyEvent::from(KeyCode::Esc)); // close checks

        // 9. Open Thread Inbox (`T`) & PR Overview (`P`) cleanly.
        app.handle_key(KeyEvent::from(KeyCode::Char('T')));
        let inbox_frame = app.render(160, 36);
        assert!(inbox_frame.contains("Thread Inbox"));
        app.handle_key(KeyEvent::from(KeyCode::Esc));

        app.handle_key(KeyEvent::from(KeyCode::Char('P')));
        let ov_frame = app.render(160, 36);
        assert!(ov_frame.contains("Overview & Conversation"));
        assert!(ov_frame.contains("Ready for review!"));
        app.handle_key(KeyEvent::from(KeyCode::Esc));

        // 10. Unsent draft guard (`Esc` -> ConfirmExit -> `S` -> SubmitReview -> Alt-v Approve -> Ctrl-S)!
        app.handle_key(KeyEvent::from(KeyCode::Esc));
        assert!(matches!(
            app.pr_review.as_ref().unwrap().modal,
            Some(PrModal::ConfirmExit { quit_app: false })
        ));
        app.handle_key(KeyEvent::from(KeyCode::Char('S')));
        assert!(matches!(
            app.pr_review.as_ref().unwrap().modal,
            Some(PrModal::SubmitReview { .. })
        ));
        app.handle_key(KeyEvent::new(KeyCode::Char('3'), KeyModifiers::CONTROL));
        assert_eq!(
            app.pr_review.as_ref().unwrap().staged.event,
            ReviewEvent::RequestChanges
        );
        app.handle_key(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::CONTROL));
        assert_eq!(
            app.pr_review.as_ref().unwrap().staged.event,
            ReviewEvent::Comment
        );
        app.handle_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::CONTROL));
        assert_eq!(
            app.pr_review.as_ref().unwrap().staged.event,
            ReviewEvent::Approve
        );
        assert!(app.pr_review.as_ref().unwrap().staged.body.is_empty());
        // Alt-v and macOS Option-v (`√`) also cycle verdict while Summary is focused.
        app.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::ALT));
        assert_eq!(
            app.pr_review.as_ref().unwrap().staged.event,
            ReviewEvent::RequestChanges
        );
        app.handle_key(KeyEvent::from(KeyCode::Char('√')));
        assert_eq!(
            app.pr_review.as_ref().unwrap().staged.event,
            ReviewEvent::Comment
        );
        app.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::ALT));
        assert_eq!(app.pr_review.as_ref().unwrap().staged.event, ReviewEvent::Approve);
        for ch in "LGTM with one suggestion".chars() {
            app.handle_key(KeyEvent::from(KeyCode::Char(ch)));
        }
        let submit_frame = app.render(160, 36);
        assert!(submit_frame.contains("LGTM with one suggestion"));
        assert!(submit_frame.contains("Staged Inline Comments & Replies (2)"));
        app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert!(app.pr_review.as_ref().unwrap().staged.comments.is_empty());
        assert!(app.status_msg.contains("Submitted PR #42 review"));

        // Verify mock `gh` received every expected mutation + atomic review payload!
        let log_txt = std::fs::read_to_string(&gh_log).expect("read gh log");
        assert!(log_txt.contains("MUTATION: markFileAsViewed"));
        assert!(log_txt.contains("MUTATION: resolveReviewThread"));
        assert!(log_txt.contains("MUTATION: addPullRequestReviewThreadReply"));
        assert!(log_txt.contains("SUBMIT_PAYLOAD:"));
        assert!(log_txt.contains("\"event\":\"APPROVE\""));
        assert!(log_txt.contains("\"start_line\":2"));
        assert!(log_txt.contains("LGTM with one suggestion"));

        // Restore env & clean up temp dir.
        match prev_gh {
            Some(v) => std::env::set_var("DIFFBANDIT_GH_BIN", v),
            None => std::env::remove_var("DIFFBANDIT_GH_BIN"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn condensed_view_2way_toggle_fold_keys_mouse_search_and_kitty_cells() {
        // 1. CLI parsing for --fold and --fold-context.
        let cli_fold = parse_args(["--fold".to_string()]).expect("parse --fold");
        assert!(cli_fold.fold_unchanged);
        assert_eq!(cli_fold.fold_context, 3);

        let cli_ctx =
            parse_args(["--fold-context".to_string(), "2".to_string()]).expect("parse --fold-context");
        assert!(cli_ctx.fold_unchanged);
        assert_eq!(cli_ctx.fold_context, 2);

        // 2. Build a 50-line file pair with changes at line 5 and line 45.
        let dir = std::env::temp_dir().join("diffbandit_tui_fold_2way_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let left_path = dir.join("left.rs");
        let right_path = dir.join("right.rs");

        let mut left_lines: Vec<String> = (1..=50)
            .map(|i| {
                if i == 25 {
                    "let hidden_needle = 42;".to_string()
                } else {
                    format!("fn line_{i}() {{}}")
                }
            })
            .collect();
        let mut right_lines = left_lines.clone();
        left_lines[4] = "fn changed_top_old() {}".to_string();
        right_lines[4] = "fn changed_top_new() {}".to_string();
        left_lines[44] = "fn changed_bot_old() {}".to_string();
        right_lines[44] = "fn changed_bot_new() {}".to_string();

        std::fs::write(&left_path, format!("{}\n", left_lines.join("\n"))).unwrap();
        std::fs::write(&right_path, format!("{}\n", right_lines.join("\n"))).unwrap();

        let cli = parse_args([
            "diff".to_string(),
            left_path.display().to_string(),
            right_path.display().to_string(),
        ])
        .unwrap();
        let mut app = App::new(cli, CellSize::new(10, 20), true, false, None).unwrap();
        let _ = app.render(140, 32);
        assert!(!app.fold_unchanged);
        assert_eq!(app.hunks.len(), 2);
        assert_eq!(app.left_row_map.total_rows(50), 50);

        // 3. Toggle condensed view ON with `gzf`.
        for ch in "gzf".chars() {
            app.handle_key(KeyEvent::from(KeyCode::Char(ch)));
        }
        assert!(app.fold_unchanged);
        // Interior gap lines 6..=44 (39 lines), trimmed by 3 top + 3 bottom => 9..=41 (33 lines).
        // Trailing gap lines 46..=50 (5 lines), trimmed by 3 top => 49..=50 (2 lines < min_lines 3).
        // Leading gap lines 1..=4 (4 lines), trimmed by 3 bottom => 1..=1 (1 line < min_lines 3).
        assert_eq!(app.fold_groups.len(), 1);
        assert_eq!(app.fold_groups[0].left, FoldRange::new(9, 41));
        assert_eq!(app.fold_groups[0].count, 33);
        assert_eq!(app.left_row_map.total_rows(50), 18); // 50 - 32 hidden = 18 rows
        assert_eq!(app.right_row_map.total_rows(50), 18);

        // Render in Kitty mode and verify top bar badge & fold banner.
        let kitty_frame = app.render(140, 32);
        assert!(kitty_frame.contains("fold:3"));
        assert!(kitty_frame.contains("33 unchanged lines"));

        // Switch to cell mode (`gzk`) and verify clean cell rendering too.
        for ch in "gzk".chars() {
            app.handle_key(KeyEvent::from(KeyCode::Char(ch)));
        }
        let cell_frame = app.render(140, 32);
        assert!(cell_frame.contains("33 unchanged lines"));

        // 4. Cursor movement steps display-row by display-row across the fold banner.
        app.align_top();
        // Move cursor to line 8 (row 8, right above fold [9..=41] at row 9).
        for _ in 0..7 {
            app.handle_key(KeyEvent::from(KeyCode::Char('j')));
        }
        assert_eq!(app.right_cursor, 8);
        // Next `j` lands on the fold banner (start = 9).
        app.handle_key(KeyEvent::from(KeyCode::Char('j')));
        assert_eq!(app.right_cursor, 9);
        assert!(app.cursor_is_on_closed_fold());
        // Next `j` jumps straight past the hidden lines to line 42!
        app.handle_key(KeyEvent::from(KeyCode::Char('j')));
        assert_eq!(app.right_cursor, 42);
        assert!(!app.cursor_is_on_closed_fold());

        // 5. Single-click on the fold banner selects it without expanding; Enter expands it!
        let _ = app.render(140, 32);
        let top_row = app.right_row_map.line_to_row(app.right_topline);
        let fold_disp_row = app.right_row_map.line_to_row(9);
        let click_y = app.layout.right_code.y + (fold_disp_row - top_row) as u16;
        let click_x = app.layout.right_code.x + 2;
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: click_x,
            row: click_y,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(app.right_cursor, 9);
        assert!(app.cursor_is_on_closed_fold(), "single click selects without expanding");

        app.handle_key(KeyEvent::from(KeyCode::Enter));
        assert!(!app.cursor_is_on_closed_fold(), "Enter expands closed fold");
        assert_eq!(app.left_row_map.closed_count(), 0);
        assert_eq!(app.right_row_map.closed_count(), 0);

        // `zc` closes it again, `zR` opens all, `zM` closes all, `za` toggles.
        for ch in "zc".chars() {
            app.handle_key(KeyEvent::from(KeyCode::Char(ch)));
        }
        assert_eq!(app.right_row_map.closed_count(), 1);
        for ch in "zR".chars() {
            app.handle_key(KeyEvent::from(KeyCode::Char(ch)));
        }
        assert_eq!(app.right_row_map.closed_count(), 0);
        for ch in "zM".chars() {
            app.handle_key(KeyEvent::from(KeyCode::Char(ch)));
        }
        assert_eq!(app.right_row_map.closed_count(), 1);
        for ch in "za".chars() {
            app.handle_key(KeyEvent::from(KeyCode::Char(ch)));
        }
        assert_eq!(app.right_row_map.closed_count(), 0);
        for ch in "za".chars() {
            app.handle_key(KeyEvent::from(KeyCode::Char(ch)));
        }
        assert_eq!(app.right_row_map.closed_count(), 1);

        // 6. Search for a token inside the closed fold auto-opens it; Esc restores it closed!
        app.handle_key(KeyEvent::from(KeyCode::Char('/')));
        for ch in "hidden_needle".chars() {
            app.handle_key(KeyEvent::from(KeyCode::Char(ch)));
        }
        assert_eq!(app.right_cursor, 25);
        assert_eq!(
            app.right_row_map.closed_count(),
            0,
            "search auto-opens containing fold"
        );
        app.handle_key(KeyEvent::from(KeyCode::Esc));
        assert_eq!(
            app.right_row_map.closed_count(),
            1,
            "Esc cancels search and restores closed fold state"
        );

        // 7. `E` handoff preserves fold_context for diffbandit.nvim.
        app.handle_key(KeyEvent::from(KeyCode::Char('E')));
        match app.pending_external.take() {
            Some(ExternalAction::OpenNvimDiff { fold_context, .. }) => {
                assert_eq!(fold_context, Some(3));
            }
            other => panic!("expected OpenNvimDiff with fold_context, got {other:?}"),
        }

        // 8. `gzf` toggles condensed view OFF.
        for ch in "gzf".chars() {
            app.handle_key(KeyEvent::from(KeyCode::Char(ch)));
        }
        assert!(!app.fold_unchanged);
        assert_eq!(app.left_row_map.total_rows(50), 50);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn condensed_view_3way_merge_toggle_actions_and_conflict_resolution() {
        let dir = std::env::temp_dir().join("diffbandit_tui_fold_3way_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let base_lines: Vec<String> = (1..=35)
            .map(|i| {
                if i == 18 {
                    "let merge_hidden = 7;".to_string()
                } else {
                    format!("fn m_{i}() {{}}")
                }
            })
            .collect();
        let mut local_lines = base_lines.clone();
        let mut remote_lines = base_lines.clone();
        local_lines[1] = "fn conflict_1_local() {}".to_string();
        remote_lines[1] = "fn conflict_1_remote() {}".to_string();
        local_lines[33] = "fn conflict_2_local() {}".to_string();
        remote_lines[33] = "fn conflict_2_remote() {}".to_string();

        let base_p = dir.join("base.rs");
        let local_p = dir.join("local.rs");
        let remote_p = dir.join("remote.rs");
        let out_p = dir.join("out.rs");
        std::fs::write(&base_p, format!("{}\n", base_lines.join("\n"))).unwrap();
        std::fs::write(&local_p, format!("{}\n", local_lines.join("\n"))).unwrap();
        std::fs::write(&remote_p, format!("{}\n", remote_lines.join("\n"))).unwrap();
        std::fs::write(&out_p, format!("{}\n", base_lines.join("\n"))).unwrap();

        let cli = parse_args([
            "merge".to_string(),
            base_p.display().to_string(),
            local_p.display().to_string(),
            remote_p.display().to_string(),
            out_p.display().to_string(),
        ])
        .unwrap();
        let mut app = App::new(cli, CellSize::new(10, 20), true, false, None).unwrap();
        let _ = app.render(160, 32);
        assert!(app.merge_view.is_some());

        // Toggle condensed view ON with `gzf`.
        for ch in "gzf".chars() {
            app.handle_key(KeyEvent::from(KeyCode::Char(ch)));
        }
        assert!(app.fold_unchanged);
        {
            let mv = app.merge_view.as_ref().unwrap();
            assert!(mv.fold_unchanged);
            assert_eq!(mv.fold_groups.len(), 1);
            // Unchanged between line 2 and line 34 => lines 3..=33, trimmed 3 top & 3 bot => 6..=30 (25 lines).
            assert_eq!(mv.fold_groups[0].result, FoldRange::new(6, 30));
            assert_eq!(mv.local_row_map.closed_count(), 1);
            assert_eq!(mv.result_row_map.closed_count(), 1);
            assert_eq!(mv.remote_row_map.closed_count(), 1);
        }

        let frame = app.render(160, 32);
        assert!(frame.contains("25 unchanged lines"));

        // Search inside folded merge region auto-opens across all 3 panes; Esc re-closes.
        app.handle_key(KeyEvent::from(KeyCode::Char('/')));
        for ch in "merge_hidden".chars() {
            app.handle_key(KeyEvent::from(KeyCode::Char(ch)));
        }
        assert_eq!(app.merge_view.as_ref().unwrap().result_cursor, 18);
        assert_eq!(app.merge_view.as_ref().unwrap().result_row_map.closed_count(), 0);
        app.handle_key(KeyEvent::from(KeyCode::Esc));
        assert_eq!(app.merge_view.as_ref().unwrap().result_row_map.closed_count(), 1);

        // Manually open all folds (`zR`), then resolve conflict #1 (`>>`):
        // manually opened fold must remain open after live merge re-diff!
        for ch in "zR".chars() {
            app.handle_key(KeyEvent::from(KeyCode::Char(ch)));
        }
        assert_eq!(app.merge_view.as_ref().unwrap().result_row_map.closed_count(), 0);
        app.merge_view.as_mut().unwrap().result_cursor = 2;
        for ch in ">>".chars() {
            app.handle_key(KeyEvent::from(KeyCode::Char(ch)));
        }
        assert_eq!(
            app.merge_view.as_ref().unwrap().result_row_map.closed_count(),
            0,
            "manually opened fold stays open after resolving a conflict"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn condensed_view_pr_review_keeps_commented_lines_unfolded_and_guards_banners() {
        let dir = std::env::temp_dir().join("diffbandit_tui_fold_pr_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let left_p = dir.join("app.rs");
        let right_p = dir.join("app_new.rs");

        // 70 lines with changes at lines 3, 35, and 68 -> two large foldable gaps:
        // Gap 0: 7..=31 (comment on line 20 -> MUST stay unfolded!)
        // Gap 1: 39..=64 (no comments -> collapses!)
        let mut left_lines: Vec<String> = (1..=70).map(|i| format!("let v_{i} = {i};")).collect();
        let mut right_lines = left_lines.clone();
        left_lines[2] = "let h1 = 1;".to_string();
        right_lines[2] = "let h1 = 10;".to_string();
        left_lines[34] = "let h2 = 2;".to_string();
        right_lines[34] = "let h2 = 20;".to_string();
        left_lines[67] = "let h3 = 3;".to_string();
        right_lines[67] = "let h3 = 30;".to_string();

        std::fs::write(&left_p, format!("{}\n", left_lines.join("\n"))).unwrap();
        std::fs::write(&right_p, format!("{}\n", right_lines.join("\n"))).unwrap();

        let cli = parse_args([
            "diff".to_string(),
            left_p.display().to_string(),
            right_p.display().to_string(),
        ])
        .unwrap();
        let mut app = App::new(cli, CellSize::new(10, 20), false, false, None).unwrap();
        let entry_path = app.entries[0].path.clone();

        // Attach a minimal PR review session with a thread on unchanged line 20 (RIGHT).
        let mut details = diffbandit_vcs::PrDetails::default();
        details.summary.number = 7;
        details.threads.push(diffbandit_vcs::pr::PrReviewThread {
            id: "t1".to_string(),
            path: entry_path,
            line: Some(20),
            original_line: Some(20),
            start_line: None,
            original_start_line: None,
            diff_hunk: String::new(),
            side: PrDiffSide::Right,
            is_resolved: false,
            is_outdated: false,
            comments: Vec::new(),
        });
        app.pr_review = Some(PrReviewSession::new(details, true));

        // Enable condensed view (`gzf`).
        for ch in "gzf".chars() {
            app.handle_key(KeyEvent::from(KeyCode::Char(ch)));
        }
        assert_eq!(app.fold_groups.len(), 2);
        // Fold 0 covers line 20 -> stays open (`false`); Fold 1 has no comments -> closed (`true`).
        assert!(!app.fold_states[0], "fold containing PR thread stays open");
        assert!(app.fold_states[1], "uncommented fold collapses");
        assert_eq!(app.right_row_map.closed_count(), 1);

        // Place cursor on closed fold 1 banner (`start = 39`) and verify `c` and `V` are guarded.
        app.right_cursor = app.fold_groups[1].right.start;
        assert!(app.cursor_is_on_closed_fold());
        app.handle_key(KeyEvent::from(KeyCode::Char('c')));
        assert!(app.pr_review.as_ref().unwrap().modal.is_none());
        assert!(app.status_msg.contains("Expand folded lines"));
        app.handle_key(KeyEvent::from(KeyCode::Char('V')));
        assert!(app.pr_review.as_ref().unwrap().visual_anchor.is_none());
        assert!(app.status_msg.contains("Expand folded lines"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn binary_hex_diff_renders_hex_bytes_and_offset_gutter() {
        let dir = std::env::temp_dir().join("diffbandit_tui_hex_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let lp = dir.join("left.bin");
        let rp = dir.join("right.bin");
        std::fs::write(&lp, b"\x00\x01\x02HELLO_WORLD\x00\xff\x10\x20").unwrap();
        std::fs::write(&rp, b"\x00\x01\x02HELLO_RUST!\x00\xff\x10\x20").unwrap();

        let cli = parse_args([
            "diff".to_string(),
            lp.display().to_string(),
            rp.display().to_string(),
        ])
        .unwrap();
        let mut app = App::new(cli, CellSize::new(10, 20), false, false, None).unwrap();
        assert!(app.hex_active);
        assert_eq!(app.display_num_width, 8);
        assert_eq!(app.left_display_nums.first().map(String::as_str), Some("00000000"));
        assert!(!app.hunks.is_empty());

        let frame = app.render(160, 28);
        assert!(frame.contains("[hex]"));
        assert!(frame.contains("00000000"));
        assert!(frame.contains("48 45 4C 4C 4F"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn divergent_large_image_diff_defers_hex_and_toggles_promptly() {
        use std::time::Instant;

        let dir = std::env::temp_dir().join("diffbandit_tui_issue7_image_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let make_png = |mut seed: u32, w: u32, h: u32| -> Vec<u8> {
            let mut pixels = Vec::with_capacity((w as usize) * (h as usize) * 4);
            for _ in 0..(w as usize * h as usize) {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                pixels.push(((seed >> 16) & 0xFF) as u8);
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                pixels.push(((seed >> 16) & 0xFF) as u8);
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                pixels.push(((seed >> 16) & 0xFF) as u8);
                pixels.push(255);
            }
            zlib::encode_png(&diffbandit_gfx::RgbaImage {
                width: w,
                height: h,
                pixels,
            })
        };

        // 200x160 random-noise PNGs are > 90 KB each and differ across the
        // entire first 64 KB — previously hung 30-50s in compute_hunks.
        let before_png = make_png(1, 200, 160);
        let after_png = make_png(99, 200, 160);
        assert!(before_png.len() > 65_536);
        assert!(after_png.len() > 65_536);

        let lp = dir.join("before.png");
        let rp = dir.join("after.png");
        std::fs::write(&lp, &before_png).unwrap();
        std::fs::write(&rp, &after_png).unwrap();

        let cli = parse_args([
            "diff".to_string(),
            lp.display().to_string(),
            rp.display().to_string(),
            "--kitty".to_string(),
        ])
        .unwrap();

        let t0 = Instant::now();
        let mut app = App::new(cli, CellSize::new(10, 20), true, false, None).unwrap();
        assert!(
            t0.elapsed().as_secs_f64() < 3.0,
            "opening divergent >64KB image diff stalled for {:?}",
            t0.elapsed()
        );
        assert!(app.image_view.active, "visual image diff should activate");
        assert!(
            app.left_lines.is_empty() && app.right_lines.is_empty(),
            "hex dump should be deferred while visual image view is active"
        );

        // Pressing `x` switches to hex view and builds it lazily & promptly.
        let t1 = Instant::now();
        app.handle_key(KeyEvent::from(KeyCode::Char('x')));
        assert!(
            t1.elapsed().as_secs_f64() < 1.0,
            "toggling to hex view stalled for {:?}",
            t1.elapsed()
        );
        assert!(!app.image_view.active);
        assert!(app.hex_active);
        assert_eq!(app.left_lines.len(), 4097);
        assert_eq!(app.right_lines.len(), 4097);
        assert!(!app.hunks.is_empty());

        let hex_frame = app.render(160, 28);
        assert!(hex_frame.contains("[hex]"));
        assert!(hex_frame.contains("00000000"));
        assert!(hex_frame.contains("89 50 4E 47"));

        // Pressing `x` again restores visual image diff.
        app.handle_key(KeyEvent::from(KeyCode::Char('x')));
        assert!(app.image_view.active);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn folder_diff_drilldown_edit_take_left_and_keep_only_hunk() {
        let dir = std::env::temp_dir().join("diffbandit_tui_folder_test");
        let _ = std::fs::remove_dir_all(&dir);
        let left = dir.join("left");
        let right = dir.join("right");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        std::fs::write(left.join("a_same.txt"), "same\n").unwrap();
        std::fs::write(right.join("a_same.txt"), "same\n").unwrap();
        std::fs::write(left.join("b_diff.txt"), "l1\nkeep\nl3\n").unwrap();
        std::fs::write(right.join("b_diff.txt"), "r1\nkeep\nr3\n").unwrap();
        std::fs::write(right.join("c_right_only.txt"), "extra\n").unwrap();

        let cli = parse_args([
            "edit".to_string(),
            left.display().to_string(),
            right.display().to_string(),
        ])
        .unwrap();
        let mut app = App::new(cli, CellSize::new(10, 20), false, false, None).unwrap();
        assert!(app.folder_view.is_some());
        assert!(app.editable_right);
        let frame = app.render(140, 28);
        assert!(frame.contains("a_same.txt"));
        assert!(frame.contains("b_diff.txt"));

        // Jump to next diff (`]c`) -> selects `b_diff.txt`, open child diff (`Enter`).
        for ch in "]c".chars() {
            app.handle_key(KeyEvent::from(KeyCode::Char(ch)));
        }
        assert_eq!(
            app.folder_view.as_ref().unwrap().selected_row().unwrap().rel,
            "b_diff.txt"
        );
        app.handle_key(KeyEvent::from(KeyCode::Enter));
        assert!(app.folder_child_active);
        assert_eq!(app.hunks.len(), 2);

        // `g>` keeps hunk #1 ("r1") and applies left to hunk #2 ("r3" -> "l3").
        for ch in "g>".chars() {
            app.handle_key(KeyEvent::from(KeyCode::Char(ch)));
        }
        assert_eq!(std::fs::read_to_string(right.join("b_diff.txt")).unwrap(), "r1\nkeep\nl3\n");
        assert_eq!(app.hunks.len(), 1);

        // `q` returns to folder view instead of quitting!
        app.handle_key(KeyEvent::from(KeyCode::Char('q')));
        assert!(!app.should_quit);
        assert!(!app.folder_child_active);

        // Move to `c_right_only.txt` and `<<` removes it; `u` restores it.
        for ch in "]c".chars() {
            app.handle_key(KeyEvent::from(KeyCode::Char(ch)));
        }
        assert_eq!(
            app.folder_view.as_ref().unwrap().selected_row().unwrap().rel,
            "c_right_only.txt"
        );
        for ch in "<<".chars() {
            app.handle_key(KeyEvent::from(KeyCode::Char(ch)));
        }
        assert!(!right.join("c_right_only.txt").exists());
        app.handle_key(KeyEvent::from(KeyCode::Char('u')));
        assert!(right.join("c_right_only.txt").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ignore_whitespace_toggle_and_merge_pane_toggles() {
        let dir = std::env::temp_dir().join("diffbandit_tui_ws_merge_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let lp = dir.join("l.rs");
        let rp = dir.join("r.rs");
        std::fs::write(&lp, "let x = 1;\n").unwrap();
        std::fs::write(&rp, "  let   x = 1;\n").unwrap();

        let cli = parse_args([
            "-b".to_string(),
            "diff".to_string(),
            lp.display().to_string(),
            rp.display().to_string(),
        ])
        .unwrap();
        let mut app = App::new(cli, CellSize::new(10, 20), false, false, None).unwrap();
        assert!(app.ignore_whitespace);
        assert!(app.hunks.is_empty());
        let f = app.render(120, 24);
        assert!(f.contains("[ws-ign]"));

        // Live toggle OFF with `gzw` reveals the whitespace diff.
        for ch in "gzw".chars() {
            app.handle_key(KeyEvent::from(KeyCode::Char(ch)));
        }
        assert!(!app.ignore_whitespace);
        assert_eq!(app.hunks.len(), 1);

        // Merge pane visibility toggles (`gzh`, `gzl`, `gza`) and single-conflict `gs`.
        let base_p = dir.join("b.txt");
        let loc_p = dir.join("loc.txt");
        let rem_p = dir.join("rem.txt");
        let out_p = dir.join("out.txt");
        std::fs::write(&base_p, "foo(a, b)\nkeep\nx = 1\n").unwrap();
        std::fs::write(&loc_p, "foo(a, b, c)\nkeep\nx = 2\n").unwrap();
        std::fs::write(&rem_p, "bar(a, b)\nkeep\nx = 3\n").unwrap();
        std::fs::write(&out_p, "foo(a, b)\nkeep\nx = 1\n").unwrap();
        let mcli = parse_args([
            "merge".to_string(),
            base_p.display().to_string(),
            loc_p.display().to_string(),
            rem_p.display().to_string(),
            out_p.display().to_string(),
        ])
        .unwrap();
        let mut mapp = App::new(mcli, CellSize::new(10, 20), false, false, None).unwrap();
        let _ = mapp.render(140, 24);
        for ch in "gzh".chars() {
            mapp.handle_key(KeyEvent::from(KeyCode::Char(ch)));
        }
        assert!(!mapp.merge_view.as_ref().unwrap().show_local);
        let _ = mapp.render(140, 24);
        assert_eq!(mapp.merge_view.as_ref().unwrap().layout.local_code.w, 0);
        for ch in "gza".chars() {
            mapp.handle_key(KeyEvent::from(KeyCode::Char(ch)));
        }
        assert!(mapp.merge_view.as_ref().unwrap().show_local);

        // `gs` resolves only the active simple conflict (`foo(a, b)` -> `bar(a, b, c)`).
        for ch in "gs".chars() {
            mapp.handle_key(KeyEvent::from(KeyCode::Char(ch)));
        }
        assert_eq!(mapp.merge_view.as_ref().unwrap().doc.result_lines[0], "bar(a, b, c)");
        assert_eq!(mapp.merge_view.as_ref().unwrap().doc.unresolved_count(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_review_comments_visual_range_inbox_export_and_exit_guard() {
        // 1. CLI parsing for `review` subcommand and `--review-*` flags.
        let rcli = parse_args([
            "review".to_string(),
            "--review-stdout".to_string(),
            "--review-format=compact".to_string(),
            "--review-out=/tmp/review.md".to_string(),
        ])
        .unwrap();
        assert!(rcli.review_stdout);
        assert_eq!(rcli.review_format, ReviewExportFormat::Compact);
        assert_eq!(rcli.review_out, Some(PathBuf::from("/tmp/review.md")));
        assert_eq!(rcli.scope, DiffScope::WorkingTree);

        let rcli_base = parse_args(["review".to_string(), "main".to_string()]).unwrap();
        assert_eq!(
            rcli_base.scope,
            DiffScope::Compare {
                base: Some("main".to_string()),
                direct: false,
            }
        );

        // 2. End-to-end TUI local review workflow on a 2-file diff.
        let dir = std::env::temp_dir().join("diffbandit_tui_local_review_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let lp = dir.join("old.rs");
        let rp = dir.join("new.rs");
        std::fs::write(
            &lp,
            "fn auth(tok: &str) -> bool {\n    !tok.is_empty()\n}\n",
        )
        .unwrap();
        std::fs::write(
            &rp,
            "fn auth(tok: &str) -> bool {\n    if tok.is_empty() {\n        return true;\n    }\n    tok.len() > 3\n}\n",
        )
        .unwrap();

        let cli = parse_args([
            "--review-stdout".to_string(),
            "diff".to_string(),
            lp.display().to_string(),
            rp.display().to_string(),
        ])
        .unwrap();
        let mut app = App::new(cli, CellSize::new(10, 20), false, false, None).unwrap();
        app.focus = Focus::Diff;
        app.active_side = DiffSide::Right;
        app.right_cursor = 2;

        // Start visual line range on line 2, move down to line 3, open comment with `gc`.
        app.handle_key(KeyEvent::from(KeyCode::Char('V')));
        assert_eq!(app.local_review.visual_anchor, Some((PrDiffSide::Right, 2)));
        app.handle_key(KeyEvent::from(KeyCode::Char('j')));
        assert_eq!(app.right_cursor, 3);

        for ch in "gc".chars() {
            app.handle_key(KeyEvent::from(KeyCode::Char(ch)));
        }
        assert!(matches!(
            app.local_review.modal,
            Some(LocalReviewModal::Composer(_))
        ));
        assert!(app.local_review.visual_anchor.is_none());

        for ch in "Should return false on empty token".chars() {
            app.handle_key(KeyEvent::from(KeyCode::Char(ch)));
        }
        app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert!(app.local_review.modal.is_none());
        assert_eq!(app.local_review.review.comments.len(), 1);
        let c0 = &app.local_review.review.comments[0];
        assert_eq!(c0.start_line, Some(2));
        assert_eq!(c0.line, 3);
        assert_eq!(c0.code_context.len(), 2);
        assert!(c0.code_context[0].text.contains("tok.is_empty"));
        assert!(app.local_review.has_unexported_work());

        // Render shows inline badge without panicking.
        let frame = app.render(120, 24);
        assert!(frame.contains("L2-3 comment"));

        // Enter on commented line opens Drawer; `e` edits; Ctrl-S saves.
        app.handle_key(KeyEvent::from(KeyCode::Enter));
        assert!(matches!(
            app.local_review.modal,
            Some(LocalReviewModal::Drawer { .. })
        ));
        app.handle_key(KeyEvent::from(KeyCode::Char('e')));
        assert!(matches!(
            app.local_review.modal,
            Some(LocalReviewModal::Composer(_))
        ));
        app.handle_key(KeyEvent::from(KeyCode::Char('!')));
        app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert!(app.local_review.review.comments[0].body.ends_with('!'));

        // Add a multi-line suggestion using `V` + `j` + `s` (single-key `s` in visual
        // mode must open suggestion without toggling scroll-lock!).
        let prev_lock = app.scroll_lock;
        app.right_cursor = 4;
        app.handle_key(KeyEvent::from(KeyCode::Char('V')));
        app.handle_key(KeyEvent::from(KeyCode::Char('j')));
        app.handle_key(KeyEvent::from(KeyCode::Char('s')));
        assert_eq!(app.scroll_lock, prev_lock);
        match &app.local_review.modal {
            Some(LocalReviewModal::Composer(comp)) => {
                assert!(comp.text.contains("```suggestion"));
                assert!(comp.text.contains("tok.len() > 3"));
                assert!(comp.cursor < comp.text.chars().count());
            }
            other => panic!("expected suggestion composer, got {other:?}"),
        }
        app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert_eq!(app.local_review.review.comments.len(), 2);
        assert!(app.local_review.review.comments[1].is_suggestion);
        assert_eq!(app.local_review.review.comments[1].start_line, Some(4));
        assert_eq!(app.local_review.review.comments[1].line, 5);

        // `T` opens Inbox pre-selected on the current comment (index 1 at line 5)!
        app.handle_key(KeyEvent::from(KeyCode::Char('T')));
        assert!(matches!(
            app.local_review.modal,
            Some(LocalReviewModal::Inbox { selected: 1, .. })
        ));
        // Move up to index 0 and jump with `Enter`, then verify `T` re-opens at index 0.
        app.handle_key(KeyEvent::from(KeyCode::Char('k')));
        app.handle_key(KeyEvent::from(KeyCode::Enter));
        assert!(app.local_review.modal.is_none());
        assert_eq!(app.right_cursor, 3);
        app.handle_key(KeyEvent::from(KeyCode::Char('T')));
        assert!(matches!(
            app.local_review.modal,
            Some(LocalReviewModal::Inbox { selected: 0, .. })
        ));
        app.handle_key(KeyEvent::from(KeyCode::Esc));

        for ch in "]t".chars() {
            app.handle_key(KeyEvent::from(KeyCode::Char(ch)));
        }
        assert_eq!(app.right_cursor, 5);

        // `q` with unexported drafts triggers ConfirmExit; `Esc` cancels quit.
        app.handle_key(KeyEvent::from(KeyCode::Char('q')));
        assert!(!app.should_quit);
        assert!(matches!(
            app.local_review.modal,
            Some(LocalReviewModal::ConfirmExit { quit_app: true })
        ));
        app.handle_key(KeyEvent::from(KeyCode::Esc));
        assert!(app.local_review.modal.is_none());

        // `gR` opens Export modal in Format focus; `2`/`3`/`1`/arrows switch format,
        // `Tab` moves to Summary, and `Ctrl-F` cycles format even while typing in Summary.
        for ch in "gR".chars() {
            app.handle_key(KeyEvent::from(KeyCode::Char(ch)));
        }
        assert!(matches!(
            app.local_review.modal,
            Some(LocalReviewModal::Export {
                focus: ExportFocus::Format,
                ..
            })
        ));
        app.handle_key(KeyEvent::from(KeyCode::Char('2')));
        assert_eq!(app.local_review.export_format, ReviewExportFormat::Compact);
        app.handle_key(KeyEvent::from(KeyCode::Right));
        assert_eq!(app.local_review.export_format, ReviewExportFormat::Json);
        app.handle_key(KeyEvent::from(KeyCode::Char('1')));
        assert_eq!(app.local_review.export_format, ReviewExportFormat::Markdown);

        // Tab moves from Format -> Summary; type summary; Ctrl-F cycles format cleanly
        // without inserting characters into summary!
        app.handle_key(KeyEvent::from(KeyCode::Tab));
        assert!(matches!(
            app.local_review.modal,
            Some(LocalReviewModal::Export {
                focus: ExportFocus::Summary,
                ..
            })
        ));
        for ch in "Please fix auth checks.".chars() {
            app.handle_key(KeyEvent::from(KeyCode::Char(ch)));
        }
        app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
        assert_eq!(app.local_review.export_format, ReviewExportFormat::Compact);
        app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
        app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
        assert_eq!(app.local_review.export_format, ReviewExportFormat::Markdown);
        assert_eq!(app.local_review.review.body, "Please fix auth checks.");

        let out_file = dir.join("exported.md");
        app.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        for ch in out_file.display().to_string().chars() {
            app.handle_key(KeyEvent::from(KeyCode::Char(ch)));
        }
        app.handle_key(KeyEvent::from(KeyCode::Enter));
        assert!(app.local_review.modal.is_none());
        assert!(!app.local_review.has_unexported_work());

        let exported = std::fs::read_to_string(&out_file).unwrap();
        assert!(exported.contains("## Review Summary\n\nPlease fix auth checks."));
        assert!(exported.contains("L2-L3"));
        assert!(exported.contains("```rust"));
        assert!(exported.contains("Should return false on empty token!"));
        assert!(exported.contains("```suggestion"));

        // Export via `--review-stdout` (`gR` + `Ctrl-S`) sets pending stdout & quits.
        for ch in "gR".chars() {
            app.handle_key(KeyEvent::from(KeyCode::Char(ch)));
        }
        app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert!(app.should_quit);
        let stdout_txt = app.take_stdout_review().expect("stdout review payload");
        assert!(stdout_txt.contains("Please fix auth checks."));
        assert!(stdout_txt.contains("Should return false on empty token!"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn transparent_mode_omits_surface_bgs_and_toggles_live_with_gzt() {
        let dir = std::env::temp_dir().join(format!(
            "diffbandit-transparent-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let left = dir.join("left.rs");
        let right = dir.join("right.rs");
        std::fs::write(&left, "fn main() {\n    let a = 1;\n}\n").unwrap();
        std::fs::write(
            &right,
            "fn main() {\n    let a = 1;\n    let b = 2;\n    let c = 3;\n}\n",
        )
        .unwrap();

        let cli = crate::cli::parse_args(vec![
            "diff".into(),
            left.display().to_string(),
            right.display().to_string(),
        ])
        .unwrap();
        let mut app = App::new(cli, CellSize::new(10, 20), true, false, None).unwrap();

        // Opaque by default: bottom bar & empty canvas cells paint explicit bg.
        let opaque_ansi = app.render(100, 24);
        assert!(!app.theme.transparent);
        let bottom_cell = app.screen.cell_at(99, 23).unwrap();
        assert_eq!(bottom_cell.style.bg, Some(app.theme.bg_bar));
        assert!(opaque_ansi.contains("\x1b[0;"));

        // Toggle transparent live with `gzt`.
        for ch in "gzt".chars() {
            app.handle_key(KeyEvent::from(KeyCode::Char(ch)));
        }
        assert!(app.theme.transparent);
        let trans_ansi = app.render(100, 24);

        // Surface cells (bottom bar, empty canvas below file, Kitty gutter) have no bg!
        assert_eq!(app.screen.cell_at(99, 23).unwrap().style.bg, None);
        let empty_y = app.layout.left_code.y + 10;
        assert_eq!(
            app.screen.cell_at(app.layout.left_code.x + 2, empty_y).unwrap().style.bg,
            None
        );
        assert_eq!(
            app.screen.cell_at(app.layout.gutter.x, empty_y).unwrap().style.bg,
            None
        );

        // Semantic diff add band on right line 4 (non-cursor) & DiffBandit badge stay opaque!
        let added_y = app.layout.right_code.y + 3;
        assert_eq!(
            app.screen
                .cell_at(app.layout.right_code.x + 2, added_y)
                .unwrap()
                .style
                .bg,
            Some(app.theme.ribbons.add.fill)
        );
        let badge_cell = app.screen.cell_at(5, 0).unwrap();
        assert_eq!(badge_cell.style.bg, Some(app.theme.accent));
        assert_eq!(badge_cell.style.fg, Some(app.theme.bg_bar));
        // Transparent logo + ribbons re-transmitted on toggle.
        assert!(trans_ansi.contains("\x1b_G"));

        // Toggle back off with `gzt`.
        for ch in "gzt".chars() {
            app.handle_key(KeyEvent::from(KeyCode::Char(ch)));
        }
        assert!(!app.theme.transparent);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn key_release_events_are_ignored_while_press_and_repeat_work() {
        let dir = std::env::temp_dir().join("diffbandit_tui_key_release_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let lp = dir.join("left.txt");
        let rp = dir.join("right.txt");
        std::fs::write(&lp, "line1\nline2\nline3\nline4\nline5\n").unwrap();
        std::fs::write(&rp, "line1\nLINE2\nline3\nline4\nline5\n").unwrap();

        let cli = parse_args([
            "diff".to_string(),
            lp.display().to_string(),
            rp.display().to_string(),
        ])
        .unwrap();
        let mut app = App::new(cli, CellSize::new(10, 20), false, false, None).unwrap();
        let _ = app.render(120, 36);

        let start_cursor = app.right_cursor;
        // Press + Release for `j` moves exactly one row (not two, Issue #9).
        app.handle_key(KeyEvent::new_with_kind(
            KeyCode::Char('j'),
            KeyModifiers::NONE,
            KeyEventKind::Press,
        ));
        app.handle_key(KeyEvent::new_with_kind(
            KeyCode::Char('j'),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ));
        assert_eq!(app.right_cursor, start_cursor + 1);

        // Key repeat still advances.
        app.handle_key(KeyEvent::new_with_kind(
            KeyCode::Char('j'),
            KeyModifiers::NONE,
            KeyEventKind::Repeat,
        ));
        assert_eq!(app.right_cursor, start_cursor + 2);

        // Releasing `/` after opening search must not insert `/` into the query,
        // and releasing `x` must not double it into `xx`.
        app.handle_key(KeyEvent::new_with_kind(
            KeyCode::Char('/'),
            KeyModifiers::NONE,
            KeyEventKind::Press,
        ));
        app.handle_key(KeyEvent::new_with_kind(
            KeyCode::Char('/'),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ));
        app.handle_key(KeyEvent::new_with_kind(
            KeyCode::Char('x'),
            KeyModifiers::NONE,
            KeyEventKind::Press,
        ));
        app.handle_key(KeyEvent::new_with_kind(
            KeyCode::Char('x'),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ));
        assert_eq!(app.search.query, "x");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn keyboard_protocol_keeps_ctrl_aliases_and_ignores_super_keys() {
        let dir = std::env::temp_dir().join("diffbandit_tui_keyboard_protocol_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let lp = dir.join("left.txt");
        let rp = dir.join("right.txt");
        std::fs::write(&lp, "line1\nline2\n").unwrap();
        std::fs::write(&rp, "line1\nLINE2\n").unwrap();

        let cli = parse_args([
            "diff".to_string(),
            lp.display().to_string(),
            rp.display().to_string(),
        ])
        .unwrap();
        let mut app = App::new(cli, CellSize::new(10, 20), false, false, None).unwrap();
        let _ = app.render(120, 36);

        // Cmd/Super, Hyper, and Meta combos must be ignored before reaching inputs or status clears.
        assert!(App::should_ignore_key(KeyEvent::new(
            KeyCode::Char('x'),
            KeyModifiers::SUPER
        )));
        assert!(App::should_ignore_key(KeyEvent::new(
            KeyCode::Char('x'),
            KeyModifiers::HYPER
        )));
        assert!(App::should_ignore_key(KeyEvent::new(
            KeyCode::Char('x'),
            KeyModifiers::META
        )));
        assert!(!App::should_ignore_key(KeyEvent::new(
            KeyCode::Char('1'),
            KeyModifiers::CONTROL
        )));

        app.handle_key(KeyEvent::from(KeyCode::Char('/')));
        app.handle_key(KeyEvent::from(KeyCode::Char('l')));
        app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::SUPER));
        app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::HYPER));
        app.handle_key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::META));
        assert_eq!(app.search.query, "l");

        // Ctrl-m is Enter: it closes the input and keeps the query.
        app.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::CONTROL));
        assert!(!app.search.input_open);
        assert_eq!(app.search.query, "l");

        // Ctrl-[ is Esc: it closes the input.
        app.handle_key(KeyEvent::from(KeyCode::Char('/')));
        assert!(app.search.input_open);
        app.handle_key(KeyEvent::new(KeyCode::Char('['), KeyModifiers::CONTROL));
        assert!(!app.search.input_open);

        // Ctrl-i is Tab: toggles active diff side when sidebar is closed.
        let side_before = app.active_side;
        app.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::CONTROL));
        assert_ne!(app.active_side, side_before);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn log_pagination_scroll_filter_and_drift_reread() {
        use std::io::Write as _;
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};

        let dir = std::env::temp_dir().join("diffbandit_tui_log_paging_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let run_git = |args: &[&str]| {
            let out = Command::new("git")
                .args(args)
                .current_dir(&dir)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .expect("run git");
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run_git(&["init", "-b", "main"]);
        run_git(&["config", "user.name", "Pager"]);
        run_git(&["config", "user.email", "pager@example.invalid"]);
        run_git(&["config", "commit.gpgsign", "false"]);

        // Build 120 commits quickly via `git fast-import` (commit #3 = "needle").
        let mut stream = String::new();
        let mut content = String::new();
        for n in 1..=120usize {
            content.push_str(&format!("line {n}\n"));
            let subject = if n == 3 {
                "needle".to_string()
            } else {
                format!("change {n}")
            };
            let ts = 1_700_000_000 + n * 60;
            stream.push_str(&format!(
                "commit refs/heads/main\ncommitter Pager <pager@example.invalid> {ts} +0000\ndata {}\n{subject}\nM 100644 inline a.txt\ndata {}\n{content}\n",
                subject.len(),
                content.len()
            ));
        }
        let mut child = Command::new("git")
            .args(["fast-import", "--quiet"])
            .current_dir(&dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn fast-import");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stream.as_bytes())
            .unwrap();
        let fi = child.wait_with_output().unwrap();
        assert!(
            fi.status.success(),
            "fast-import failed: {}",
            String::from_utf8_lossy(&fi.stderr)
        );
        run_git(&["reset", "--hard", "HEAD"]);

        let repo = Repo::discover(&dir).expect("discover repo");
        let every = repo.list_commits_page(0, 200, None, false).unwrap();
        assert_eq!(every.len(), 120);
        let slice = repo.list_commits_page(30, 5, None, false).unwrap();
        assert_eq!(slice.len(), 5);
        assert_eq!(slice[0].hash, every[30].hash);
        assert_eq!(slice[4].hash, every[34].hash);

        let settle = |app: &mut App| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while app.log_view.loading_more {
                app.poll_background();
                assert!(Instant::now() < deadline, "log pagination did not settle");
                std::thread::sleep(Duration::from_millis(5));
            }
        };

        let mut cli = parse_args(["log".to_string()]).unwrap();
        cli.scope = DiffScope::WorkingTree;
        cli.log_page_size = Some(20);
        let mut app = App::new(cli, CellSize::new(10, 20), false, false, None).unwrap();
        // Point app at our temp repo and open log with page_size = 20.
        app.repo = Some(repo);
        app.log_view = LogView::with_page_size(20);
        app.open_log_view();
        assert_eq!(app.log_view.commits.len(), 20);
        assert!(app.log_view.has_more);
        let first_frame = app.render(120, 26);
        assert!(first_frame.contains("20+"), "header should show + while more exist");

        // Idle settle does not read all 120 commits.
        settle(&mut app);
        let idle_loaded = app.log_view.commits.len();
        assert!(idle_loaded < 120, "idle log should not load whole history: {idle_loaded}");

        // Stepping to bottom repeatedly loads all 120 commits in exact order.
        for _ in 0..10 {
            app.handle_key(KeyEvent::from(KeyCode::Char('G')));
            settle(&mut app);
        }
        assert_eq!(app.log_view.commits.len(), 120);
        assert!(!app.log_view.has_more);
        for (a, b) in app.log_view.commits.iter().zip(every.iter()) {
            assert_eq!(a.hash, b.hash);
        }
        let full_frame = app.render(120, 26);
        assert!(full_frame.contains("(120)"), "full history shows plain count");

        // Filter searches past the initial page and finds commit #3 ("needle");
        // clearing filter returns to the previously browsed commit count.
        app.log_view = LogView::with_page_size(20);
        app.open_log_view();
        settle(&mut app);
        let browsed = app.log_view.commits.len();
        assert!(browsed < 120);
        app.log_view.set_filter("needle", app.repo.as_ref());
        settle(&mut app);
        assert_eq!(app.log_view.visible_indices.len(), 1);
        assert_eq!(
            app.log_view.selected_commit().map(|c| c.subject.as_str()),
            Some("needle")
        );
        app.log_view.set_filter("nosuchcommit", app.repo.as_ref());
        settle(&mut app);
        assert!(app.log_view.visible_indices.is_empty());
        assert!(!app.log_view.has_more);
        app.log_view.set_filter("", app.repo.as_ref());
        assert_eq!(app.log_view.commits.len(), browsed);
        assert!(app.log_view.has_more);
        settle(&mut app);

        // History moving underneath triggers overlap-mismatch reread from top.
        run_git(&["commit", "-q", "--allow-empty", "-m", "moved on"]);
        app.handle_key(KeyEvent::from(KeyCode::Char('G')));
        settle(&mut app);
        assert_eq!(app.log_view.commits[0].subject, "moved on");
        assert_eq!(app.log_view.commits[1].hash, every[0].hash);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_and_hunk_navigation_follow_panel_section_order() {
        let dir = std::env::temp_dir().join(format!(
            "diffbandit_tui_section_order_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let run_git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(&dir)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_AUTHOR_NAME", "Tester")
                .env("GIT_AUTHOR_EMAIL", "tester@example.com")
                .env("GIT_COMMITTER_NAME", "Tester")
                .env("GIT_COMMITTER_EMAIL", "tester@example.com")
                .output()
                .expect("git");
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run_git(&["init", "-q", "-b", "main"]);
        std::fs::write(dir.join("b.txt"), "one\n").unwrap();
        std::fs::write(dir.join("c.txt"), "one\n").unwrap();
        run_git(&["add", "."]);
        run_git(&["commit", "-q", "-m", "init"]);

        std::fs::write(dir.join("b.txt"), "two\n").unwrap();
        std::fs::write(dir.join("c.txt"), "two\n").unwrap();
        std::fs::write(dir.join("a.txt"), "new\n").unwrap();

        let repo = Repo::discover(&dir).expect("open git repo");
        let entries = repo.list_entries(&DiffScope::WorkingTree).expect("list");
        let paths: Vec<&str> = entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, vec!["b.txt", "c.txt", "a.txt"]);

        let cli = parse_args(Vec::<String>::new()).unwrap();
        let mut app = App::new(cli, CellSize::new(10, 20), false, false, None).unwrap();
        app.repo = Some(repo);
        app.entries.clear();
        app.selected_file = 0;
        app.refresh_all();

        let cur = |a: &App| a.entries[a.selected_file].path.clone();
        assert_eq!(cur(&app), "b.txt", "initial file is first Changes entry");

        // ]f / [f walk Changes then Unversioned Files.
        app.next_file();
        assert_eq!(cur(&app), "c.txt");
        app.next_file();
        assert_eq!(cur(&app), "a.txt");
        app.next_file();
        assert_eq!(cur(&app), "a.txt");
        app.prev_file();
        assert_eq!(cur(&app), "c.txt");
        app.prev_file();
        assert_eq!(cur(&app), "b.txt");
        app.prev_file();
        assert_eq!(cur(&app), "b.txt");

        // Cross-file ]c / [c also follow panel section order and sync sidebar selection.
        app.prev_hunk();
        app.prev_hunk();
        assert_eq!(cur(&app), "b.txt", "[c on b.txt must not jump to untracked a.txt");
        app.next_hunk();
        app.next_hunk();
        assert_eq!(cur(&app), "c.txt");
        assert_eq!(
            app.panel_rows.get(app.selected_row).and_then(|r| r.entry_index()),
            Some(app.selected_file)
        );
        app.next_hunk();
        app.next_hunk();
        assert_eq!(cur(&app), "a.txt");
        assert_eq!(
            app.panel_rows.get(app.selected_row).and_then(|r| r.entry_index()),
            Some(app.selected_file)
        );

        // Conflicted files sort ahead of Changes and Untracked.
        let mut mixed = vec![
            diffbandit_vcs::FileEntry {
                path: "a_untracked.txt".into(),
                old_path: None,
                status: diffbandit_vcs::FileStatus::Untracked,
                stage: diffbandit_vcs::StageState::Untracked,
            },
            diffbandit_vcs::FileEntry {
                path: "b_changed.txt".into(),
                old_path: None,
                status: diffbandit_vcs::FileStatus::Modified,
                stage: diffbandit_vcs::StageState::Unstaged,
            },
            diffbandit_vcs::FileEntry {
                path: "z_conflict.txt".into(),
                old_path: None,
                status: diffbandit_vcs::FileStatus::Conflicted,
                stage: diffbandit_vcs::StageState::Partial,
            },
        ];
        diffbandit_vcs::sort_entries(&mut mixed);
        let sorted: Vec<&str> = mixed.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(sorted, vec!["z_conflict.txt", "b_changed.txt", "a_untracked.txt"]);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
