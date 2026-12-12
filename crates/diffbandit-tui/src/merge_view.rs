//! Interactive 3-way merge view (`LOCAL | RESULT | REMOTE`) with dual Kitty
//! Graphics anti-aliased bezier connectors (`LOCAL -> RESULT` and `RESULT -> REMOTE`).

use std::path::PathBuf;

use diffbandit_diff::merge::{
    ConflictChoice, MergeConflictSlot, MergeDocument, SimpleResolveOptions,
};
use diffbandit_diff::{DiffOptions, Hunk, HunkKind};
use diffbandit_gfx::kitty::{self, TransmitOptions};
use diffbandit_gfx::{
    build_base_paths, geometry_key, kitty_core_cols, kitty_divider_px, pressure_core_width,
    render_cell_connector_from_paths, render_ribbons, ribbons_from_hunks, zlib, BasePath,
    CellConnectorSpec, CellSize, ImageColorspace, InsertionLineSpec, RenderSpec, Rgb, Viewport,
    WedgeStyle, KITTY_DIVIDER_LINES, MIN_CONNECTOR_CORE_WIDTH,
};

use crate::cell_render::paint_cell_connector;
use diffbandit_vcs::ConflictBlobs;

use crate::screen::{Rect, Screen, Style};
use crate::scroll;
use crate::search::{LineMatchSpan, SearchMatch, SearchPane, SearchState};
use crate::syntax::{self, Lang, TokenKind};
use crate::theme::Theme;

pub const ID_MERGE_LEFT: u32 = 0x0044_4214;
pub const ID_MERGE_RIGHT: u32 = 0x0044_4215;

#[derive(Debug, Clone, Default)]
pub struct MergeLayout {
    pub header: Rect,
    pub local_code: Rect,
    pub local_nums: Rect,
    pub left_gutter: Rect,
    pub result_left_nums: Rect,
    pub result_code: Rect,
    pub result_right_nums: Rect,
    pub right_gutter: Rect,
    pub remote_nums: Rect,
    pub remote_code: Rect,
}

#[derive(Default)]
struct MergeGfxCache {
    left_key: String,
    right_key: String,
    transmitted_any: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergePane {
    Local,
    Result,
    Remote,
}

/// Interactive 3-way merge session rendered inside the main diff area.
pub struct MergeView {
    pub path: String,
    pub output_path: Option<PathBuf>,
    pub local_label: String,
    pub remote_label: String,
    pub lang: Lang,
    pub doc: MergeDocument,
    pub left_hunks: Vec<Hunk>,
    pub right_hunks: Vec<Hunk>,
    pub local_tokens: Vec<Vec<TokenKind>>,
    pub result_tokens: Vec<Vec<TokenKind>>,
    pub remote_tokens: Vec<Vec<TokenKind>>,
    pub current_slot: usize, // 0-based index into doc.slots
    pub active_pane: MergePane,
    pub local_topline: usize,
    pub result_topline: usize,
    pub remote_topline: usize,
    pub local_cursor: usize,
    pub result_cursor: usize,
    pub remote_cursor: usize,
    pub hscroll: usize,
    pub dirty: bool,
    pub confirm_save_unresolved: bool,
    pub layout: MergeLayout,
    needs_initial_align: bool,
    visible_left_ribbons: Vec<diffbandit_gfx::Ribbon>,
    visible_right_ribbons: Vec<diffbandit_gfx::Ribbon>,
    left_base_paths: Vec<BasePath>,
    right_base_paths: Vec<BasePath>,
    left_cell_core_w: usize,
    right_cell_core_w: usize,
    gfx: MergeGfxCache,
}

impl MergeView {
    pub fn from_conflict(blobs: ConflictBlobs, output_path: Option<PathBuf>) -> Self {
        let lang = Lang::from_path(&blobs.path);
        let doc = MergeDocument::new(
            &blobs.base,
            &blobs.local,
            &blobs.remote,
            DiffOptions::default(),
        );
        let left_hunks = doc.left_diff_hunks();
        let right_hunks = doc.right_diff_hunks();
        let left_base_paths = build_base_paths(&left_hunks);
        let right_base_paths = build_base_paths(&right_hunks);
        let left_cell_core_w =
            pressure_core_width(&left_base_paths, MIN_CONNECTOR_CORE_WIDTH, 9, Some(30));
        let right_cell_core_w =
            pressure_core_width(&right_base_paths, MIN_CONNECTOR_CORE_WIDTH, 9, Some(30));
        let local_tokens = syntax::highlight_document(&doc.local_lines, lang);
        let result_tokens = syntax::highlight_document(&doc.result_lines, lang);
        let remote_tokens = syntax::highlight_document(&doc.remote_lines, lang);

        let first_line = doc
            .slots
            .first()
            .map(|s| s.result_start.clamp(1, doc.result_lines.len().max(1)))
            .unwrap_or(1);
        let needs_initial_align = !doc.slots.is_empty();
        Self {
            path: blobs.path,
            output_path,
            local_label: blobs.local_label,
            remote_label: blobs.remote_label,
            lang,
            doc,
            left_hunks,
            right_hunks,
            local_tokens,
            result_tokens,
            remote_tokens,
            current_slot: 0,
            active_pane: MergePane::Result,
            local_topline: 1,
            result_topline: 1,
            remote_topline: 1,
            local_cursor: 1,
            result_cursor: first_line,
            remote_cursor: 1,
            hscroll: 0,
            dirty: false,
            confirm_save_unresolved: false,
            layout: MergeLayout::default(),
            needs_initial_align,
            visible_left_ribbons: Vec::new(),
            visible_right_ribbons: Vec::new(),
            left_base_paths,
            right_base_paths,
            left_cell_core_w,
            right_cell_core_w,
            gfx: MergeGfxCache::default(),
        }
    }

    pub fn invalidate_gfx(&mut self) {
        self.gfx.left_key.clear();
        self.gfx.right_key.clear();
    }

    pub fn kitty_cleanup_seq(&mut self, in_tmux: bool) -> String {
        if !self.gfx.transmitted_any {
            return String::new();
        }
        self.gfx.transmitted_any = false;
        self.invalidate_gfx();
        let cmds = vec![kitty::delete(ID_MERGE_LEFT), kitty::delete(ID_MERGE_RIGHT)];
        if in_tmux {
            kitty::wrap_tmux_all(&cmds)
        } else {
            cmds.concat()
        }
    }

    fn sync_derived(&mut self) {
        self.left_hunks = self.doc.left_diff_hunks();
        self.right_hunks = self.doc.right_diff_hunks();
        self.left_base_paths = build_base_paths(&self.left_hunks);
        self.right_base_paths = build_base_paths(&self.right_hunks);
        self.left_cell_core_w =
            pressure_core_width(&self.left_base_paths, MIN_CONNECTOR_CORE_WIDTH, 9, Some(30));
        self.right_cell_core_w =
            pressure_core_width(&self.right_base_paths, MIN_CONNECTOR_CORE_WIDTH, 9, Some(30));
        self.result_tokens = syntax::highlight_document(&self.doc.result_lines, self.lang);
        let lmax = self.doc.local_lines.len().max(1);
        let rmax = self.doc.result_lines.len().max(1);
        let rrmax = self.doc.remote_lines.len().max(1);
        self.local_cursor = self.local_cursor.clamp(1, lmax);
        self.result_cursor = self.result_cursor.clamp(1, rmax);
        self.remote_cursor = self.remote_cursor.clamp(1, rrmax);
        self.local_topline = self.local_topline.clamp(1, lmax);
        self.result_topline = self.result_topline.clamp(1, rmax);
        self.remote_topline = self.remote_topline.clamp(1, rrmax);
        self.invalidate_gfx();
    }

    pub fn viewport_rows(&self) -> usize {
        let h = self.layout.result_code.h as usize;
        if h == 0 {
            24
        } else {
            h
        }
    }

    pub fn active_slot(&self) -> Option<&MergeConflictSlot> {
        self.doc.slots.get(self.current_slot)
    }

    /// Return the conflict slot index covering 1-based `line` in `RESULT`
    /// (including pure-insertion slots anchored after `slot.result_start`).
    pub fn slot_at_line(&self, line: usize) -> Option<usize> {
        for (idx, s) in self.doc.slots.iter().enumerate() {
            if s.result_count > 0 {
                if line >= s.result_start && line < s.result_start + s.result_count {
                    return Some(idx);
                }
            } else {
                let anchor = s.result_start.max(1);
                if line == anchor {
                    return Some(idx);
                }
            }
        }
        None
    }

    fn left_hunk_at_line(&self, line: usize) -> Option<&Hunk> {
        // Exact non-empty hunk match first.
        if let Some(h) = self
            .left_hunks
            .iter()
            .find(|h| h.right.count > 0 && line >= h.right.start && line < h.right.start + h.right.count)
        {
            return Some(h);
        }
        // Pure-insertion anchor (`count == 0`): match the line above the insertion bar
        // (`start`), or the line immediately below it (`start + 1`).
        self.left_hunks.iter().find(|h| {
            h.right.count == 0
                && (line == h.right.start.max(1) || line == h.right.start + 1)
        })
    }

    fn left_hunk_at_local_line(&self, line: usize) -> Option<&Hunk> {
        if let Some(h) = self
            .left_hunks
            .iter()
            .find(|h| h.left.count > 0 && line >= h.left.start && line < h.left.start + h.left.count)
        {
            return Some(h);
        }
        self.left_hunks.iter().find(|h| {
            h.left.count == 0 && (line == h.left.start.max(1) || line == h.left.start + 1)
        })
    }

    fn right_hunk_at_line(&self, line: usize) -> Option<&Hunk> {
        if let Some(h) = self
            .right_hunks
            .iter()
            .find(|h| h.left.count > 0 && line >= h.left.start && line < h.left.start + h.left.count)
        {
            return Some(h);
        }
        self.right_hunks.iter().find(|h| {
            h.left.count == 0 && (line == h.left.start.max(1) || line == h.left.start + 1)
        })
    }

    fn right_hunk_at_remote_line(&self, line: usize) -> Option<&Hunk> {
        if let Some(h) = self
            .right_hunks
            .iter()
            .find(|h| h.right.count > 0 && line >= h.right.start && line < h.right.start + h.right.count)
        {
            return Some(h);
        }
        self.right_hunks.iter().find(|h| {
            h.right.count == 0 && (line == h.right.start.max(1) || line == h.right.start + 1)
        })
    }

    fn sync_slot_from_cursor(&mut self) {
        if let Some(idx) = self.slot_at_line(self.result_cursor) {
            self.current_slot = idx;
        }
    }

    fn ensure_cursor_visible(&mut self) {
        let rows = self.viewport_rows();
        let rmax = self.doc.result_lines.len().max(1);
        let lmax = self.doc.local_lines.len().max(1);
        let rrmax = self.doc.remote_lines.len().max(1);
        let scrolloff = 5usize.min(rows / 3);
        let old_top = self.result_topline;
        let max_top = rmax.saturating_sub(rows.saturating_sub(1)).max(1);

        let mut new_top = old_top.clamp(1, max_top);
        if self.result_cursor < new_top + scrolloff {
            new_top = self.result_cursor.saturating_sub(scrolloff).max(1);
        } else if self.result_cursor + scrolloff >= new_top + rows {
            new_top = (self.result_cursor + scrolloff + 1)
                .saturating_sub(rows)
                .clamp(1, max_top);
        }

        if new_top != old_top {
            self.result_topline = new_top;
            let dl = scroll::locked_delta(&self.left_hunks, old_top, new_top, false, lmax);
            let dr = scroll::locked_delta(&self.right_hunks, old_top, new_top, true, rrmax);
            self.local_topline = (self.local_topline as isize + dl).clamp(1, lmax as isize) as usize;
            self.remote_topline =
                (self.remote_topline as isize + dr).clamp(1, rrmax as isize) as usize;
        }
    }

    pub fn jump_to_slot(&mut self, idx: usize, rows: usize) {
        self.jump_to_slot_inner(idx, rows, false);
    }

    fn jump_to_slot_inner(&mut self, idx: usize, rows: usize, force_align: bool) {
        let Some(slot) = self.doc.slots.get(idx).cloned() else {
            return;
        };
        self.current_slot = idx;
        let ctx = 3usize.min(rows / 4);
        let rmax = self.doc.result_lines.len().max(1);
        let lmax = self.doc.local_lines.len().max(1);
        let rrmax = self.doc.remote_lines.len().max(1);

        let r_line = slot.result_start.clamp(1, rmax);
        self.result_cursor = r_line;
        let l_line = scroll::map_line(&self.left_hunks, r_line as f64, false, lmax) as usize;
        let rr_line = scroll::map_line(&self.right_hunks, r_line as f64, true, rrmax) as usize;
        self.local_cursor = l_line.clamp(1, lmax);
        self.remote_cursor = rr_line.clamp(1, rrmax);

        // If the target conflict is already comfortably inside the viewport,
        // keep all three toplines steady so navigation feels fluid instead of jumpy!
        let comfy_top = self.result_topline + 2;
        let comfy_bot = self.result_topline + rows.saturating_sub(4);
        if !force_align && r_line >= comfy_top && r_line <= comfy_bot {
            return;
        }

        let max_top = rmax.saturating_sub(rows.saturating_sub(1)).max(1);
        self.result_topline = r_line.saturating_sub(ctx).clamp(1, max_top);

        let l_max_top = lmax.saturating_sub(rows.saturating_sub(1)).max(1);
        let r_max_top = rrmax.saturating_sub(rows.saturating_sub(1)).max(1);
        self.local_topline = l_line.saturating_sub(ctx).clamp(1, l_max_top);
        self.remote_topline = rr_line.saturating_sub(ctx).clamp(1, r_max_top);
    }

    fn step_side_hunk(&mut self, is_left: bool, forward: bool) -> String {
        let hunks = if is_left {
            &self.left_hunks
        } else {
            &self.right_hunks
        };
        if hunks.is_empty() {
            return if is_left {
                "No LOCAL differences remaining".to_string()
            } else {
                "No REMOTE differences remaining".to_string()
            };
        }
        let cursor = if is_left {
            self.local_cursor
        } else {
            self.remote_cursor
        };
        let hunk_line = |h: &Hunk| -> usize {
            let side = if is_left { h.left } else { h.right };
            if side.count > 0 {
                side.start.max(1)
            } else {
                (side.start + 1).max(1)
            }
        };
        let target = if forward {
            hunks
                .iter()
                .find(|h| hunk_line(h) > cursor)
                .or_else(|| hunks.first())
                .cloned()
        } else {
            hunks
                .iter()
                .rev()
                .find(|h| hunk_line(h) < cursor)
                .or_else(|| hunks.last())
                .cloned()
        };
        let Some(h) = target else {
            return String::new();
        };
        let line = hunk_line(&h);
        if is_left {
            self.local_cursor = line.clamp(1, self.doc.local_lines.len().max(1));
            self.result_cursor = h.right.start.clamp(1, self.doc.result_lines.len().max(1));
            self.sync_slot_from_cursor();
            self.ensure_active_cursor_visible();
            format!(
                "LOCAL hunk {}/{} (line {})",
                h.index,
                self.left_hunks.len(),
                self.local_cursor
            )
        } else {
            self.remote_cursor = line.clamp(1, self.doc.remote_lines.len().max(1));
            self.result_cursor = h.left.start.clamp(1, self.doc.result_lines.len().max(1));
            self.sync_slot_from_cursor();
            self.ensure_active_cursor_visible();
            format!(
                "REMOTE hunk {}/{} (line {})",
                h.index,
                self.right_hunks.len(),
                self.remote_cursor
            )
        }
    }

    pub fn next_conflict(&mut self) -> String {
        match self.active_pane {
            MergePane::Local => return self.step_side_hunk(true, true),
            MergePane::Remote => return self.step_side_hunk(false, true),
            MergePane::Result => {}
        }
        if self.doc.slots.is_empty() {
            return "No conflicts in file".to_string();
        }
        let rows = self.viewport_rows();
        let next = (self.current_slot + 1) % self.doc.slots.len();
        self.jump_to_slot(next, rows);
        self.slot_status()
    }

    pub fn prev_conflict(&mut self) -> String {
        match self.active_pane {
            MergePane::Local => return self.step_side_hunk(true, false),
            MergePane::Remote => return self.step_side_hunk(false, false),
            MergePane::Result => {}
        }
        if self.doc.slots.is_empty() {
            return "No conflicts in file".to_string();
        }
        let rows = self.viewport_rows();
        let prev = if self.current_slot == 0 {
            self.doc.slots.len() - 1
        } else {
            self.current_slot - 1
        };
        self.jump_to_slot(prev, rows);
        self.slot_status()
    }

    fn slot_status(&self) -> String {
        let total = self.doc.slots.len();
        let unresolved = self.doc.unresolved_count();
        let state = self
            .active_slot()
            .map(|s| format!("{:?}", s.choice))
            .unwrap_or_else(|| "None".to_string());
        format!(
            "Conflict {}/{} [{}] ({} unresolved)",
            self.current_slot + 1,
            total,
            state,
            unresolved
        )
    }

    fn target_slot_for_action(&self) -> Option<usize> {
        if let Some(idx) = self.slot_at_line(self.result_cursor) {
            return Some(idx);
        }
        (self.current_slot < self.doc.slots.len()).then_some(self.current_slot)
    }

    fn apply_left_hunk(&mut self, hunk: &Hunk) -> String {
        if let Some(idx) = self.slot_at_line(hunk.right.start.max(1)) {
            let slot = &self.doc.slots[idx];
            if hunk.right.start == slot.result_start && hunk.right.count == slot.result_count {
                self.current_slot = idx;
                if self.doc.accept_local(idx) {
                    self.dirty = true;
                    self.sync_derived();
                    return format!(
                        "Accepted LOCAL for conflict {}/{} ({} unresolved remaining)",
                        idx + 1,
                        self.doc.slots.len(),
                        self.doc.unresolved_count()
                    );
                }
            }
        }
        let replacement = diffbandit_diff::text::copy_range(
            &self.doc.local_lines,
            hunk.left.start,
            hunk.left.count,
        );
        if self
            .doc
            .apply_result_range(hunk.right.start, hunk.right.count, &replacement)
        {
            self.dirty = true;
            self.sync_derived();
            return format!(
                "Applied LOCAL hunk ({} unresolved remaining)",
                self.doc.unresolved_count()
            );
        }
        "No LOCAL change at cursor".to_string()
    }

    fn apply_right_hunk(&mut self, hunk: &Hunk) -> String {
        if let Some(idx) = self.slot_at_line(hunk.left.start.max(1)) {
            let slot = &self.doc.slots[idx];
            if hunk.left.start == slot.result_start && hunk.left.count == slot.result_count {
                self.current_slot = idx;
                if self.doc.accept_remote(idx) {
                    self.dirty = true;
                    self.sync_derived();
                    return format!(
                        "Accepted REMOTE for conflict {}/{} ({} unresolved remaining)",
                        idx + 1,
                        self.doc.slots.len(),
                        self.doc.unresolved_count()
                    );
                }
            }
        }
        let replacement = diffbandit_diff::text::copy_range(
            &self.doc.remote_lines,
            hunk.right.start,
            hunk.right.count,
        );
        if self
            .doc
            .apply_result_range(hunk.left.start, hunk.left.count, &replacement)
        {
            self.dirty = true;
            self.sync_derived();
            return format!(
                "Applied REMOTE hunk ({} unresolved remaining)",
                self.doc.unresolved_count()
            );
        }
        "No REMOTE change at cursor".to_string()
    }

    pub fn accept_local(&mut self, from_sidebar: bool) -> String {
        self.confirm_save_unresolved = false;
        if from_sidebar {
            if let Some(idx) = self.target_slot_for_action() {
                self.current_slot = idx;
                if self.doc.accept_local(idx) {
                    self.dirty = true;
                    self.sync_derived();
                    return format!(
                        "Accepted LOCAL for conflict {}/{} ({} unresolved remaining)",
                        idx + 1,
                        self.doc.slots.len(),
                        self.doc.unresolved_count()
                    );
                }
            }
            return "No active conflict".to_string();
        }

        // Focused in LOCAL pane: apply the exact left ribbon under `local_cursor`!
        if self.active_pane == MergePane::Local {
            if let Some(hunk) = self.left_hunk_at_local_line(self.local_cursor).cloned() {
                return self.apply_left_hunk(&hunk);
            }
            return format!("No LOCAL change on line {}", self.local_cursor);
        }

        // Focused in RESULT (or REMOTE) pane: prefer the exact left ribbon under `result_cursor`,
        // then fall back ONLY to a conflict slot directly covering `result_cursor`.
        if let Some(hunk) = self.left_hunk_at_line(self.result_cursor).cloned() {
            return self.apply_left_hunk(&hunk);
        }
        if let Some(idx) = self.slot_at_line(self.result_cursor) {
            self.current_slot = idx;
            if self.doc.accept_local(idx) {
                self.dirty = true;
                self.sync_derived();
                return format!(
                    "Accepted LOCAL for conflict {}/{} ({} unresolved remaining)",
                    idx + 1,
                    self.doc.slots.len(),
                    self.doc.unresolved_count()
                );
            }
        }
        format!("No LOCAL change at cursor (line {})", self.result_cursor)
    }

    pub fn accept_remote(&mut self, from_sidebar: bool) -> String {
        self.confirm_save_unresolved = false;
        if from_sidebar {
            if let Some(idx) = self.target_slot_for_action() {
                self.current_slot = idx;
                if self.doc.accept_remote(idx) {
                    self.dirty = true;
                    self.sync_derived();
                    return format!(
                        "Accepted REMOTE for conflict {}/{} ({} unresolved remaining)",
                        idx + 1,
                        self.doc.slots.len(),
                        self.doc.unresolved_count()
                    );
                }
            }
            return "No active conflict".to_string();
        }

        // Focused in REMOTE pane: apply the exact right ribbon under `remote_cursor`!
        if self.active_pane == MergePane::Remote {
            if let Some(hunk) = self.right_hunk_at_remote_line(self.remote_cursor).cloned() {
                return self.apply_right_hunk(&hunk);
            }
            return format!("No REMOTE change on line {}", self.remote_cursor);
        }

        // Focused in RESULT (or LOCAL) pane: prefer the exact right ribbon under `result_cursor`,
        // then fall back ONLY to a conflict slot directly covering `result_cursor`.
        if let Some(hunk) = self.right_hunk_at_line(self.result_cursor).cloned() {
            return self.apply_right_hunk(&hunk);
        }
        if let Some(idx) = self.slot_at_line(self.result_cursor) {
            self.current_slot = idx;
            if self.doc.accept_remote(idx) {
                self.dirty = true;
                self.sync_derived();
                return format!(
                    "Accepted REMOTE for conflict {}/{} ({} unresolved remaining)",
                    idx + 1,
                    self.doc.slots.len(),
                    self.doc.unresolved_count()
                );
            }
        }
        format!("No REMOTE change at cursor (line {})", self.result_cursor)
    }

    pub fn accept_both(&mut self, local_first: bool) -> String {
        self.confirm_save_unresolved = false;
        let Some(idx) = self.target_slot_for_action() else {
            return "No active conflict".to_string();
        };
        self.current_slot = idx;
        if self.doc.accept_both(idx, local_first) {
            self.dirty = true;
            self.sync_derived();
            let order = if local_first {
                "LOCAL + REMOTE"
            } else {
                "REMOTE + LOCAL"
            };
            format!(
                "Accepted {order} for conflict {}/{} ({} unresolved remaining)",
                idx + 1,
                self.doc.slots.len(),
                self.doc.unresolved_count()
            )
        } else {
            "No active conflict".to_string()
        }
    }

    pub fn reset_active(&mut self) -> String {
        self.confirm_save_unresolved = false;
        let Some(idx) = self.target_slot_for_action() else {
            return "No active conflict".to_string();
        };
        self.current_slot = idx;
        if self.doc.reset_conflict(idx) {
            self.dirty = true;
            self.sync_derived();
            format!("Reset conflict #{} to base", idx + 1)
        } else {
            "No active conflict".to_string()
        }
    }

    pub fn resolve_all_simple(&mut self) -> String {
        self.confirm_save_unresolved = false;
        let summary = self.doc.resolve_all_simple(SimpleResolveOptions::default());
        if summary.resolved > 0 {
            self.dirty = true;
            self.sync_derived();
        }
        format!(
            "Simple resolve: {} resolved, {} remaining",
            summary.resolved, summary.remaining
        )
    }

    pub fn undo(&mut self) -> Option<String> {
        self.confirm_save_unresolved = false;
        let before: Vec<ConflictChoice> = self.doc.slots.iter().map(|s| s.choice).collect();
        if self.doc.undo() {
            self.dirty = true;
            self.sync_derived();
            if let Some(changed) = self
                .doc
                .slots
                .iter()
                .enumerate()
                .find(|(i, s)| before.get(*i).copied() != Some(s.choice))
                .map(|(i, _)| i)
            {
                self.current_slot = changed;
                let rows = self.viewport_rows();
                self.jump_to_slot(changed, rows);
            }
            Some(format!(
                "Undid merge change ({} unresolved)",
                self.doc.unresolved_count()
            ))
        } else {
            None
        }
    }

    pub fn redo(&mut self) -> String {
        self.confirm_save_unresolved = false;
        let before: Vec<ConflictChoice> = self.doc.slots.iter().map(|s| s.choice).collect();
        if self.doc.redo() {
            self.dirty = true;
            self.sync_derived();
            if let Some(changed) = self
                .doc
                .slots
                .iter()
                .enumerate()
                .find(|(i, s)| before.get(*i).copied() != Some(s.choice))
                .map(|(i, _)| i)
            {
                self.current_slot = changed;
                let rows = self.viewport_rows();
                self.jump_to_slot(changed, rows);
            }
            format!(
                "Redid merge change ({} unresolved)",
                self.doc.unresolved_count()
            )
        } else {
            "Nothing to redo in merge".to_string()
        }
    }

    fn ensure_active_cursor_visible(&mut self) {
        let rows = self.viewport_rows();
        let scrolloff = 5usize.min(rows / 3);
        let lmax = self.doc.local_lines.len().max(1);
        let rmax = self.doc.result_lines.len().max(1);
        let rrmax = self.doc.remote_lines.len().max(1);

        match self.active_pane {
            MergePane::Result => self.ensure_cursor_visible(),
            MergePane::Local => {
                let max_top = lmax.saturating_sub(rows.saturating_sub(1)).max(1);
                let old_top = self.local_topline.clamp(1, max_top);
                let mut new_top = old_top;
                if self.local_cursor < new_top + scrolloff {
                    new_top = self.local_cursor.saturating_sub(scrolloff).max(1);
                } else if self.local_cursor + scrolloff >= new_top + rows {
                    new_top = (self.local_cursor + scrolloff + 1)
                        .saturating_sub(rows)
                        .clamp(1, max_top);
                }
                if new_top != old_top {
                    self.local_topline = new_top;
                    let dr = scroll::locked_delta(&self.left_hunks, old_top, new_top, true, rmax);
                    let old_r = self.result_topline;
                    let new_r = (old_r as isize + dr).clamp(1, rmax as isize) as usize;
                    self.result_topline = new_r;
                    let drr = scroll::locked_delta(&self.right_hunks, old_r, new_r, true, rrmax);
                    self.remote_topline =
                        (self.remote_topline as isize + drr).clamp(1, rrmax as isize) as usize;
                }
            }
            MergePane::Remote => {
                let max_top = rrmax.saturating_sub(rows.saturating_sub(1)).max(1);
                let old_top = self.remote_topline.clamp(1, max_top);
                let mut new_top = old_top;
                if self.remote_cursor < new_top + scrolloff {
                    new_top = self.remote_cursor.saturating_sub(scrolloff).max(1);
                } else if self.remote_cursor + scrolloff >= new_top + rows {
                    new_top = (self.remote_cursor + scrolloff + 1)
                        .saturating_sub(rows)
                        .clamp(1, max_top);
                }
                if new_top != old_top {
                    self.remote_topline = new_top;
                    let dr = scroll::locked_delta(&self.right_hunks, old_top, new_top, false, rmax);
                    let old_r = self.result_topline;
                    let new_r = (old_r as isize + dr).clamp(1, rmax as isize) as usize;
                    self.result_topline = new_r;
                    let dl = scroll::locked_delta(&self.left_hunks, old_r, new_r, false, lmax);
                    self.local_topline =
                        (self.local_topline as isize + dl).clamp(1, lmax as isize) as usize;
                }
            }
        }
    }

    /// Move the active pane's cursor smoothly by `delta` lines with scrolloff.
    pub fn move_cursor(&mut self, delta: isize) {
        let lmax = self.doc.local_lines.len().max(1);
        let rmax = self.doc.result_lines.len().max(1);
        let rrmax = self.doc.remote_lines.len().max(1);
        match self.active_pane {
            MergePane::Local => {
                self.local_cursor =
                    (self.local_cursor as isize + delta).clamp(1, lmax as isize) as usize;
                self.ensure_active_cursor_visible();
                self.result_cursor =
                    scroll::map_line(&self.left_hunks, self.local_cursor as f64, true, rmax)
                        as usize;
                self.sync_slot_from_cursor();
            }
            MergePane::Result => {
                self.result_cursor =
                    (self.result_cursor as isize + delta).clamp(1, rmax as isize) as usize;
                self.ensure_cursor_visible();
                self.sync_slot_from_cursor();
            }
            MergePane::Remote => {
                self.remote_cursor =
                    (self.remote_cursor as isize + delta).clamp(1, rrmax as isize) as usize;
                self.ensure_active_cursor_visible();
                self.result_cursor =
                    scroll::map_line(&self.right_hunks, self.remote_cursor as f64, false, rmax)
                        as usize;
                self.sync_slot_from_cursor();
            }
        }
    }

    /// Click a line in any of the 3 panes (or click a bezier ribbon in either gutter)
    /// to focus that pane and place the cursor directly on that line/hunk.
    pub fn click_at(&mut self, col: u16, row: u16) -> bool {
        let lmax = self.doc.local_lines.len().max(1);
        let rmax = self.doc.result_lines.len().max(1);
        let rrmax = self.doc.remote_lines.len().max(1);

        if self.layout.local_code.contains(col, row) || self.layout.local_nums.contains(col, row) {
            self.active_pane = MergePane::Local;
            let clicked = self.local_topline + (row - self.layout.local_code.y) as usize;
            self.local_cursor = clicked.clamp(1, lmax);
            self.result_cursor =
                scroll::map_line(&self.left_hunks, self.local_cursor as f64, true, rmax) as usize;
            self.sync_slot_from_cursor();
            return true;
        }
        if self.layout.result_code.contains(col, row)
            || self.layout.result_left_nums.contains(col, row)
            || self.layout.result_right_nums.contains(col, row)
        {
            self.active_pane = MergePane::Result;
            let clicked = self.result_topline + (row - self.layout.result_code.y) as usize;
            self.result_cursor = clicked.clamp(1, rmax);
            self.sync_slot_from_cursor();
            return true;
        }
        if self.layout.remote_code.contains(col, row) || self.layout.remote_nums.contains(col, row)
        {
            self.active_pane = MergePane::Remote;
            let clicked = self.remote_topline + (row - self.layout.remote_code.y) as usize;
            self.remote_cursor = clicked.clamp(1, rrmax);
            self.result_cursor =
                scroll::map_line(&self.right_hunks, self.remote_cursor as f64, false, rmax)
                    as usize;
            self.sync_slot_from_cursor();
            return true;
        }
        if self.layout.left_gutter.contains(col, row) {
            let ry = (row - self.layout.left_gutter.y) as f64 + 0.5;
            if let Some(rib) = self
                .visible_left_ribbons
                .iter()
                .rev()
                .find(|r| ry >= r.lt.min(r.rt) - 0.5 && ry <= r.lb.max(r.rb) + 0.5)
            {
                if let Some(h) = self.left_hunks.get(rib.chunk.saturating_sub(1)) {
                    self.active_pane = MergePane::Local;
                    self.local_cursor = h.left.start.clamp(1, lmax);
                    self.result_cursor = h.right.start.clamp(1, rmax);
                    self.sync_slot_from_cursor();
                    return true;
                }
            }
        }
        if self.layout.right_gutter.contains(col, row) {
            let ry = (row - self.layout.right_gutter.y) as f64 + 0.5;
            if let Some(rib) = self
                .visible_right_ribbons
                .iter()
                .rev()
                .find(|r| ry >= r.lt.min(r.rt) - 0.5 && ry <= r.lb.max(r.rb) + 0.5)
            {
                if let Some(h) = self.right_hunks.get(rib.chunk.saturating_sub(1)) {
                    self.active_pane = MergePane::Remote;
                    self.remote_cursor = h.right.start.clamp(1, rrmax);
                    self.result_cursor = h.left.start.clamp(1, rmax);
                    self.sync_slot_from_cursor();
                    return true;
                }
            }
        }
        false
    }

    pub fn scroll(&mut self, delta: isize) {
        let rows = self.viewport_rows();
        let rmax = self.doc.result_lines.len().max(1);
        let lmax = self.doc.local_lines.len().max(1);
        let rrmax = self.doc.remote_lines.len().max(1);
        let max_top = rmax.saturating_sub(rows.saturating_sub(1)).max(1);

        let old_top = self.result_topline;
        let new_top = (old_top as isize + delta).clamp(1, max_top as isize) as usize;
        self.result_topline = new_top;
        self.result_cursor = (self.result_cursor as isize + delta).clamp(1, rmax as isize) as usize;

        let dl = scroll::locked_delta(&self.left_hunks, old_top, new_top, false, lmax);
        let dr = scroll::locked_delta(&self.right_hunks, old_top, new_top, true, rrmax);
        self.local_topline = (self.local_topline as isize + dl).clamp(1, lmax as isize) as usize;
        self.remote_topline =
            (self.remote_topline as isize + dr).clamp(1, rrmax as isize) as usize;
        self.sync_slot_from_cursor();
    }

    pub fn align_top(&mut self) {
        self.local_topline = 1;
        self.result_topline = 1;
        self.remote_topline = 1;
        self.result_cursor = 1;
    }

    pub fn align_bottom(&mut self) {
        let rows = self.viewport_rows();
        let lmax = self.doc.local_lines.len().max(1);
        let rmax = self.doc.result_lines.len().max(1);
        let rrmax = self.doc.remote_lines.len().max(1);
        self.result_cursor = rmax;
        self.local_topline = lmax.saturating_sub(rows.saturating_sub(1)).max(1);
        self.result_topline = rmax.saturating_sub(rows.saturating_sub(1)).max(1);
        self.remote_topline = rrmax.saturating_sub(rows.saturating_sub(1)).max(1);
    }

    pub fn jump_to_match(&mut self, m: SearchMatch) {
        let lmax = self.doc.local_lines.len().max(1);
        let rmax = self.doc.result_lines.len().max(1);
        let rrmax = self.doc.remote_lines.len().max(1);
        match m.pane {
            SearchPane::MergeLocal => {
                self.active_pane = MergePane::Local;
                self.local_cursor = m.line.clamp(1, lmax);
                self.result_cursor =
                    scroll::map_line(&self.left_hunks, self.local_cursor as f64, true, rmax)
                        as usize;
                self.sync_slot_from_cursor();
                self.ensure_active_cursor_visible();
            }
            SearchPane::MergeRemote => {
                self.active_pane = MergePane::Remote;
                self.remote_cursor = m.line.clamp(1, rrmax);
                self.result_cursor =
                    scroll::map_line(&self.right_hunks, self.remote_cursor as f64, false, rmax)
                        as usize;
                self.sync_slot_from_cursor();
                self.ensure_active_cursor_visible();
            }
            _ => {
                self.active_pane = MergePane::Result;
                self.result_cursor = m.line.clamp(1, rmax);
                self.sync_slot_from_cursor();
                self.ensure_cursor_visible();
            }
        }
    }

    pub fn compute_layout(&mut self, area: Rect, cell: CellSize, use_kitty: bool) {
        let header = Rect::new(area.x, area.y, area.w, 1);
        let pane_y = area.y + 1;
        let pane_h = area.h.saturating_sub(1);

        let num_w: u16 = 5;
        let (left_gutter_w, right_gutter_w) = if use_kitty {
            let core_cols = kitty_core_cols(KITTY_DIVIDER_LINES, cell).clamp(3, 5) as u16;
            let gw = core_cols + 2;
            (gw, gw)
        } else {
            let max_each = area.w.saturating_sub(num_w * 4 + 30) / 2;
            let cap = max_each.clamp(5, 11);
            let lg = ((self.left_cell_core_w as u16).clamp(3, 9) + 2).min(cap);
            let rg = ((self.right_cell_core_w as u16).clamp(3, 9) + 2).min(cap);
            (lg, rg)
        };
        let fixed = num_w * 4 + left_gutter_w + right_gutter_w;
        let avail = area.w.saturating_sub(fixed);
        let pane_w = avail / 3;
        let result_w = avail.saturating_sub(pane_w * 2);

        let mut x = area.x;
        let local_code = Rect::new(x, pane_y, pane_w, pane_h);
        x += pane_w;
        let local_nums = Rect::new(x, pane_y, num_w, pane_h);
        x += num_w;
        let left_gutter = Rect::new(x, pane_y, left_gutter_w, pane_h);
        x += left_gutter_w;
        let result_left_nums = Rect::new(x, pane_y, num_w, pane_h);
        x += num_w;
        let result_code = Rect::new(x, pane_y, result_w, pane_h);
        x += result_w;
        let result_right_nums = Rect::new(x, pane_y, num_w, pane_h);
        x += num_w;
        let right_gutter = Rect::new(x, pane_y, right_gutter_w, pane_h);
        x += right_gutter_w;
        let remote_nums = Rect::new(x, pane_y, num_w, pane_h);
        x += num_w;
        let remote_code = Rect::new(x, pane_y, pane_w, pane_h);

        self.layout = MergeLayout {
            header,
            local_code,
            local_nums,
            left_gutter,
            result_left_nums,
            result_code,
            result_right_nums,
            right_gutter,
            remote_nums,
            remote_code,
        };
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        screen: &mut Screen,
        kitty_prefix: &mut String,
        area: Rect,
        theme: &Theme,
        cell: CellSize,
        colorspace: ImageColorspace,
        use_kitty: bool,
        wedge_style: WedgeStyle,
        in_tmux: bool,
        modal_open: bool,
        search: &SearchState,
    ) {
        self.compute_layout(area, cell, use_kitty);
        let hdr = self.layout.header;
        let hdr_st = Style::default().fg(theme.fg_muted).bg(theme.bg_alt).bold();
        screen.fill_rect(hdr, hdr_st);

        let local_hdr = if self.active_pane == MergePane::Local {
            format!("▸ {}", self.local_label)
        } else {
            self.local_label.clone()
        };
        screen.put_str(
            self.layout.local_code.x + 1,
            hdr.y,
            self.layout.local_code.w.saturating_sub(1),
            &local_hdr,
            Style::default()
                .fg(if self.active_pane == MergePane::Local {
                    theme.warn
                } else {
                    theme.ok
                })
                .bg(theme.bg_alt)
                .bold(),
        );
        let unresolved = self.doc.unresolved_count();
        let res_prefix = if self.active_pane == MergePane::Result {
            "▸ "
        } else {
            ""
        };
        let res_hdr = format!(
            "{res_prefix}RESULT {} ({} unresolved{})",
            self.path,
            unresolved,
            if self.dirty { ", modified" } else { "" }
        );
        screen.put_str(
            self.layout.result_code.x + 1,
            hdr.y,
            self.layout.result_code.w.saturating_sub(1),
            &res_hdr,
            Style::default()
                .fg(if self.active_pane == MergePane::Result {
                    theme.warn
                } else if unresolved == 0 {
                    theme.ok
                } else {
                    theme.fg_muted
                })
                .bg(theme.bg_alt)
                .bold(),
        );
        let remote_hdr = if self.active_pane == MergePane::Remote {
            format!("▸ {}", self.remote_label)
        } else {
            self.remote_label.clone()
        };
        screen.put_str(
            self.layout.remote_code.x + 1,
            hdr.y,
            self.layout.remote_code.w.saturating_sub(1),
            &remote_hdr,
            Style::default()
                .fg(if self.active_pane == MergePane::Remote {
                    theme.warn
                } else {
                    theme.accent
                })
                .bg(theme.bg_alt)
                .bold(),
        );

        let rows = self.layout.result_code.h as usize;
        if rows == 0 {
            return;
        }
        if self.needs_initial_align {
            self.needs_initial_align = false;
            self.jump_to_slot_inner(self.current_slot, rows, true);
        }

        // Render all 3 code panes + number gutters.
        self.render_pane(
            screen,
            self.layout.local_code,
            Some(self.layout.local_nums),
            None,
            &self.doc.local_lines,
            &self.local_tokens,
            self.local_topline,
            &self.left_hunks,
            true,
            (self.active_pane == MergePane::Local).then_some(self.local_cursor),
            SearchPane::MergeLocal,
            search,
            theme,
        );
        self.render_result_pane(screen, search, theme);
        self.render_pane(
            screen,
            self.layout.remote_code,
            None,
            Some(self.layout.remote_nums),
            &self.doc.remote_lines,
            &self.remote_tokens,
            self.remote_topline,
            &self.right_hunks,
            false,
            (self.active_pane == MergePane::Remote).then_some(self.remote_cursor),
            SearchPane::MergeRemote,
            search,
            theme,
        );

        // Highlight the bezier connectors attached to the active pane's cursor hunk.
        let active_left_chunk = match self.active_pane {
            MergePane::Local => self.left_hunk_at_local_line(self.local_cursor).map(|h| h.index),
            _ => self.left_hunk_at_line(self.result_cursor).map(|h| h.index),
        }
        .or_else(|| {
            self.active_slot().and_then(|slot| {
                let s0 = slot.result_start;
                let s1 = slot.result_start + slot.result_count.saturating_sub(1);
                self.left_hunks.iter().find_map(|h| {
                    let h0 = h.right.start;
                    let h1 = h.right.start + h.right.count.saturating_sub(1);
                    (h0 <= s1 && s0 <= h1).then_some(h.index)
                })
            })
        });
        let active_right_chunk = match self.active_pane {
            MergePane::Remote => self
                .right_hunk_at_remote_line(self.remote_cursor)
                .map(|h| h.index),
            _ => self.right_hunk_at_line(self.result_cursor).map(|h| h.index),
        }
        .or_else(|| {
            self.active_slot().and_then(|slot| {
                let s0 = slot.result_start;
                let s1 = slot.result_start + slot.result_count.saturating_sub(1);
                self.right_hunks.iter().find_map(|h| {
                    let h0 = h.left.start;
                    let h1 = h.left.start + h.left.count.saturating_sub(1);
                    (h0 <= s1 && s0 <= h1).then_some(h.index)
                })
            })
        });

        // Render dual bezier connectors (`LOCAL -> RESULT` and `RESULT -> REMOTE`).
        let left_vp = Viewport {
            left_topline: self.local_topline as f64,
            right_topline: self.result_topline as f64,
            rows,
            active_chunk: active_left_chunk,
            mirror: false,
        };
        let right_vp = Viewport {
            left_topline: self.result_topline as f64,
            right_topline: self.remote_topline as f64,
            rows,
            active_chunk: active_right_chunk,
            mirror: false,
        };
        let left_ribbons = ribbons_from_hunks(&self.left_hunks, left_vp);
        let mut right_ribbons = ribbons_from_hunks(&self.right_hunks, right_vp);
        // Mirror Add <-> Delete on the right connector so LOCAL -> RESULT and
        // RESULT <- REMOTE use identical symmetrical colors (matching diffbandit.nvim).
        for r in &mut right_ribbons {
            r.kind = mirror_hunk_kind(r.kind);
        }
        self.visible_left_ribbons = left_ribbons.clone();
        self.visible_right_ribbons = right_ribbons.clone();

        if use_kitty && !modal_open {
            self.render_kitty_gutter(
                screen,
                kitty_prefix,
                self.layout.left_gutter,
                ID_MERGE_LEFT,
                &left_ribbons,
                theme,
                cell,
                colorspace,
                in_tmux,
                true,
            );
            self.render_kitty_gutter(
                screen,
                kitty_prefix,
                self.layout.right_gutter,
                ID_MERGE_RIGHT,
                &right_ribbons,
                theme,
                cell,
                colorspace,
                in_tmux,
                false,
            );
        } else {
            let left_core = (self.layout.left_gutter.w as usize).saturating_sub(2).max(1);
            let mut left_spec =
                CellConnectorSpec::new(self.local_topline, self.result_topline, rows, left_core);
            left_spec.active_chunk = active_left_chunk;
            left_spec.wedge_style = wedge_style;
            let left_frame = render_cell_connector_from_paths(&self.left_base_paths, &left_spec);
            paint_cell_connector(screen, self.layout.left_gutter, &left_frame, theme);

            let right_core = (self.layout.right_gutter.w as usize)
                .saturating_sub(2)
                .max(1);
            let mut right_spec =
                CellConnectorSpec::new(self.result_topline, self.remote_topline, rows, right_core);
            right_spec.active_chunk = active_right_chunk;
            right_spec.mirror_colors = true;
            right_spec.wedge_style = wedge_style;
            let right_frame =
                render_cell_connector_from_paths(&self.right_base_paths, &right_spec);
            paint_cell_connector(screen, self.layout.right_gutter, &right_frame, theme);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_pane(
        &self,
        screen: &mut Screen,
        code_rect: Rect,
        right_num_rect: Option<Rect>,
        left_num_rect: Option<Rect>,
        lines: &[String],
        tokens: &[Vec<TokenKind>],
        topline: usize,
        hunks: &[Hunk],
        use_left_side: bool,
        cursor_line: Option<usize>,
        search_pane: SearchPane,
        search: &SearchState,
        theme: &Theme,
    ) {
        for row in 0..(code_rect.h as usize) {
            let line_num = topline + row;
            let y = code_rect.y + row as u16;
            let Some(line) = lines.get(line_num - 1) else {
                screen.fill_rect(
                    Rect::new(code_rect.x, y, code_rect.w, 1),
                    Style::default().bg(theme.bg),
                );
                if let Some(nr) = right_num_rect {
                    screen.fill_rect(Rect::new(nr.x, y, nr.w, 1), Style::default().bg(theme.bg));
                }
                if let Some(nr) = left_num_rect {
                    screen.fill_rect(Rect::new(nr.x, y, nr.w, 1), Style::default().bg(theme.bg));
                }
                continue;
            };

            let mut inside_hunk: Option<&Hunk> = None;
            let mut anchor_ul: Option<HunkKind> = None;
            for h in hunks {
                let side = if use_left_side { h.left } else { h.right };
                if side.count > 0 && line_num >= side.start && line_num < side.start + side.count {
                    inside_hunk = Some(h);
                } else if side.count == 0 && side.start == line_num {
                    anchor_ul = Some(h.kind);
                }
            }

            let base_bg = match inside_hunk {
                Some(h) => {
                    let kind = if use_left_side {
                        h.kind
                    } else {
                        mirror_hunk_kind(h.kind)
                    };
                    match kind {
                        HunkKind::Add => theme.ribbons.add.fill,
                        HunkKind::Delete => theme.ribbons.delete.fill,
                        HunkKind::Change => theme.ribbons.change.fill,
                    }
                }
                None => theme.bg,
            };
            let is_cursor = cursor_line == Some(line_num);
            let bg = if is_cursor {
                base_bg.mix(theme.fg, 0.10)
            } else {
                base_bg
            };
            let ul_color = anchor_ul.map(|k| {
                let kind = if use_left_side { k } else { mirror_hunk_kind(k) };
                match kind {
                    HunkKind::Add => theme
                        .ribbons
                        .add
                        .insertion
                        .unwrap_or(theme.ribbons.add.fill),
                    HunkKind::Delete => theme
                        .ribbons
                        .delete
                        .insertion
                        .unwrap_or(theme.ribbons.delete.fill),
                    HunkKind::Change => theme.ribbons.change.fill,
                }
            });

            let mut num_st = Style::default()
                .fg(if is_cursor { theme.warn } else { theme.fg_dim })
                .bg(bg);
            if is_cursor {
                num_st = num_st.bold();
            }
            if let Some(uc) = ul_color {
                num_st = num_st.ul(uc);
            }
            let num_s = format!(" {line_num:>3} ");
            if let Some(nr) = right_num_rect {
                screen.put_str(nr.x, y, nr.w, &num_s, num_st);
            }
            if let Some(nr) = left_num_rect {
                let s = format!(" {line_num:<3} ");
                screen.put_str(nr.x, y, nr.w, &s, num_st);
            }

            let mut emph_spans: Vec<(usize, usize, Rgb)> = Vec::new();
            let emph_change = if is_cursor {
                theme.emph_change.mix(theme.fg, 0.08)
            } else {
                theme.emph_change
            };
            if let Some(inner) = inside_hunk.and_then(|h| h.inner_spans.as_ref()) {
                let list = if use_left_side {
                    inner.left.get(&line_num)
                } else {
                    inner.right.get(&line_num)
                };
                if let Some(ls) = list {
                    for sp in ls {
                        emph_spans.push((sp.start, sp.end, emph_change));
                    }
                }
                if !use_left_side {
                    if let Some(&col) = inner.add_start.get(&line_num) {
                        emph_spans.push((col, line.len().max(col), emph_change));
                    }
                }
            }
            let search_spans = search.line_spans(search_pane, line_num);

            let line_tokens = tokens.get(line_num - 1).map(Vec::as_slice).unwrap_or(&[]);
            render_styled_line(
                screen,
                code_rect,
                y,
                line,
                line_tokens,
                &emph_spans,
                &search_spans,
                self.hscroll,
                bg,
                ul_color,
                theme,
            );
        }
    }

    fn render_result_pane(&self, screen: &mut Screen, search: &SearchState, theme: &Theme) {
        let code_rect = self.layout.result_code;
        let lnum = self.layout.result_left_nums;
        let rnum = self.layout.result_right_nums;

        for row in 0..(code_rect.h as usize) {
            let line_num = self.result_topline + row;
            let y = code_rect.y + row as u16;
            let Some(line) = self.doc.result_lines.get(line_num - 1) else {
                screen.fill_rect(
                    Rect::new(code_rect.x, y, code_rect.w, 1),
                    Style::default().bg(theme.bg),
                );
                screen.fill_rect(Rect::new(lnum.x, y, lnum.w, 1), Style::default().bg(theme.bg));
                screen.fill_rect(Rect::new(rnum.x, y, rnum.w, 1), Style::default().bg(theme.bg));
                continue;
            };

            // Determine whether this result line sits inside or anchors a conflict slot.
            let mut slot_hit: Option<(usize, ConflictChoice, bool)> = None; // (idx, choice, is_insertion_anchor)
            for (idx, s) in self.doc.slots.iter().enumerate() {
                if s.result_count > 0
                    && line_num >= s.result_start
                    && line_num < s.result_start + s.result_count
                {
                    slot_hit = Some((idx, s.choice, false));
                    break;
                } else if s.result_count == 0 && line_num == s.result_start.max(1) {
                    slot_hit = Some((idx, s.choice, true));
                    break;
                }
            }

            // Match RESULT's background color directly to the Kitty ribbons
            // flowing into this line from LOCAL and/or REMOTE so the transition
            // across LOCAL -> ribbon -> RESULT -> ribbon -> REMOTE is seamless.
            let left_kind = self
                .left_hunks
                .iter()
                .find(|h| {
                    h.right.count > 0
                        && line_num >= h.right.start
                        && line_num < h.right.start + h.right.count
                })
                .map(|h| h.kind);
            let right_kind = self
                .right_hunks
                .iter()
                .find(|h| {
                    h.left.count > 0
                        && line_num >= h.left.start
                        && line_num < h.left.start + h.left.count
                })
                .map(|h| mirror_hunk_kind(h.kind));

            let base_bg = match (left_kind, right_kind) {
                (Some(HunkKind::Change), _) | (_, Some(HunkKind::Change)) => {
                    theme.ribbons.change.fill
                }
                (Some(HunkKind::Add), _) | (_, Some(HunkKind::Add)) => theme.ribbons.add.fill,
                (Some(HunkKind::Delete), _) | (_, Some(HunkKind::Delete)) => {
                    theme.ribbons.delete.fill
                }
                (None, None) => theme.bg,
            };

            let left_ins = self
                .left_hunks
                .iter()
                .find(|h| h.right.count == 0 && h.right.start == line_num)
                .map(|h| h.kind);
            let right_ins = self
                .right_hunks
                .iter()
                .find(|h| h.left.count == 0 && h.left.start == line_num)
                .map(|h| mirror_hunk_kind(h.kind));
            let ul_color = left_ins.or(right_ins).map(|k| match k {
                HunkKind::Add => theme
                    .ribbons
                    .add
                    .insertion
                    .unwrap_or(theme.ribbons.add.fill),
                HunkKind::Delete => theme
                    .ribbons
                    .delete
                    .insertion
                    .unwrap_or(theme.ribbons.delete.fill),
                HunkKind::Change => theme.ribbons.change.fill,
            });
            let is_active_slot = slot_hit.is_some_and(|(idx, _, _)| idx == self.current_slot);
            let is_cursor =
                self.active_pane == MergePane::Result && line_num == self.result_cursor;
            let bg = if is_cursor {
                base_bg.mix(theme.fg, 0.10)
            } else {
                base_bg
            };

            let num_fg = if is_cursor {
                theme.warn
            } else if is_active_slot {
                theme.fg
            } else {
                theme.fg_dim
            };
            let kind_bg = |k: Option<HunkKind>| match k {
                Some(HunkKind::Add) => theme.ribbons.add.fill,
                Some(HunkKind::Delete) => theme.ribbons.delete.fill,
                Some(HunkKind::Change) => theme.ribbons.change.fill,
                None => theme.bg,
            };
            let kind_ul = |k: Option<HunkKind>| {
                k.map(|kind| match kind {
                    HunkKind::Add => theme
                        .ribbons
                        .add
                        .insertion
                        .unwrap_or(theme.ribbons.add.fill),
                    HunkKind::Delete => theme
                        .ribbons
                        .delete
                        .insertion
                        .unwrap_or(theme.ribbons.delete.fill),
                    HunkKind::Change => theme.ribbons.change.fill,
                })
            };
            let lnum_base_bg = kind_bg(left_kind);
            let rnum_base_bg = kind_bg(right_kind);
            let lnum_bg = if is_cursor {
                lnum_base_bg.mix(theme.fg, 0.10)
            } else {
                lnum_base_bg
            };
            let rnum_bg = if is_cursor {
                rnum_base_bg.mix(theme.fg, 0.10)
            } else {
                rnum_base_bg
            };
            let mut lnum_st = Style::default().fg(num_fg).bg(lnum_bg);
            if is_cursor {
                lnum_st = lnum_st.bold();
            }
            if let Some(uc) = kind_ul(left_ins) {
                lnum_st = lnum_st.ul(uc);
            }
            screen.put_str(lnum.x, y, lnum.w, &format!(" {line_num:<3} "), lnum_st);
            let mut rnum_st = Style::default().fg(num_fg).bg(rnum_bg);
            if is_cursor {
                rnum_st = rnum_st.bold();
            }
            if let Some(uc) = kind_ul(right_ins) {
                rnum_st = rnum_st.ul(uc);
            }
            screen.put_str(rnum.x, y, rnum.w, &format!(" {line_num:>3} "), rnum_st);

            // Merge intra-line word-diff emphasis spans from both LOCAL->RESULT
            // and RESULT->REMOTE so changed tokens in RESULT pop clearly.
            // Matches diffbandit.nvim's `shared_result_right` rule: appended
            // suffixes on the shared result pane also use `emph_change` so
            // green never fights the opposite pair's blue change band.
            let mut emph_spans: Vec<(usize, usize, Rgb)> = Vec::new();
            let emph_change = if is_cursor {
                theme.emph_change.mix(theme.fg, 0.08)
            } else {
                theme.emph_change
            };
            for h in &self.left_hunks {
                if h.right.count > 0
                    && line_num >= h.right.start
                    && line_num < h.right.start + h.right.count
                {
                    if let Some(inner) = h.inner_spans.as_ref() {
                        if let Some(ls) = inner.right.get(&line_num) {
                            for sp in ls {
                                emph_spans.push((sp.start, sp.end, emph_change));
                            }
                        }
                        if let Some(&col) = inner.add_start.get(&line_num) {
                            emph_spans.push((col, line.len().max(col), emph_change));
                        }
                    }
                }
            }
            for h in &self.right_hunks {
                if h.left.count > 0
                    && line_num >= h.left.start
                    && line_num < h.left.start + h.left.count
                {
                    if let Some(inner) = h.inner_spans.as_ref() {
                        if let Some(ls) = inner.left.get(&line_num) {
                            for sp in ls {
                                emph_spans.push((sp.start, sp.end, emph_change));
                            }
                        }
                    }
                }
            }
            let search_spans = search.line_spans(SearchPane::MergeResult, line_num);

            let line_tokens = self
                .result_tokens
                .get(line_num - 1)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            render_styled_line(
                screen,
                code_rect,
                y,
                line,
                line_tokens,
                &emph_spans,
                &search_spans,
                self.hscroll,
                bg,
                ul_color,
                theme,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_kitty_gutter(
        &mut self,
        screen: &mut Screen,
        kitty_prefix: &mut String,
        gutter: Rect,
        image_id: u32,
        ribbons: &[diffbandit_gfx::Ribbon],
        theme: &Theme,
        cell: CellSize,
        colorspace: ImageColorspace,
        in_tmux: bool,
        is_left: bool,
    ) {
        if gutter.w == 0 || gutter.h == 0 {
            return;
        }
        let key = format!(
            "{}x{}|{}x{}|{:?}|{}",
            gutter.w,
            gutter.h,
            cell.w,
            cell.h,
            colorspace,
            geometry_key(ribbons, cell.h)
        );
        let cache_key = if is_left {
            &mut self.gfx.left_key
        } else {
            &mut self.gfx.right_key
        };
        if key != *cache_key {
            let mut spec = RenderSpec::new(
                gutter.w as u32,
                gutter.h as u32,
                cell,
                theme.ribbons.convert(colorspace),
            );
            spec.curve_w = Some(kitty_divider_px(KITTY_DIVIDER_LINES, cell));
            spec.insertion_line = InsertionLineSpec {
                thickness: 1.0 / 14.0,
                offset: 1.0 / 18.0,
            };
            let img = render_ribbons(ribbons, &spec);
            let compressed = zlib::compress_zlib(&img.pixels);
            let chunks = kitty::transmit_virtual(&TransmitOptions::direct(
                image_id,
                img.width,
                img.height,
                gutter.w as u32,
                gutter.h as u32,
                &compressed,
                true,
            ));
            let payload = if in_tmux {
                kitty::wrap_tmux_all(&chunks)
            } else {
                chunks.concat()
            };
            kitty_prefix.push_str(&payload);
            *cache_key = key;
            self.gfx.transmitted_any = true;
        }
        screen.put_kitty_placeholders(gutter, image_id, theme.bg);
    }
}

#[allow(clippy::too_many_arguments)]
fn render_styled_line(
    screen: &mut Screen,
    code_rect: Rect,
    y: u16,
    line: &str,
    line_tokens: &[TokenKind],
    emph_spans: &[(usize, usize, Rgb)],
    search_spans: &[LineMatchSpan],
    hscroll: usize,
    bg: Rgb,
    ul_color: Option<Rgb>,
    theme: &Theme,
) {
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
                    .fg(theme.search_cur_fg)
                    .bg(theme.search_cur_bg)
                    .bold()
            } else {
                Style::default()
                    .fg(theme.search_fg)
                    .bg(theme.search_bg)
            }
        } else {
            let cell_bg = emph_spans
                .iter()
                .find(|&&(s, e, _)| col1 >= s && col1 <= e)
                .map_or(bg, |&(_, _, c)| c);
            let mut s = Style::default().fg(tok.color(theme)).bg(cell_bg);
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
            if col_idx >= hscroll && written < code_rect.w {
                let g = if ch == '\t' || ch.is_control() {
                    " ".to_string()
                } else {
                    ch.to_string()
                };
                screen.set_cell(code_rect.x + written, y, g, st);
                written += 1;
            }
            col_idx += 1;
        }
        byte_idx += ch.len_utf8();
        if written >= code_rect.w {
            break;
        }
    }
    let mut pad_st = Style::default().bg(bg);
    if let Some(uc) = ul_color {
        pad_st = pad_st.ul(uc);
    }
    for c in written..code_rect.w {
        screen.set_cell(code_rect.x + c, y, " ", pad_st);
    }
}

#[inline]
fn mirror_hunk_kind(kind: HunkKind) -> HunkKind {
    match kind {
        HunkKind::Add => HunkKind::Delete,
        HunkKind::Delete => HunkKind::Add,
        HunkKind::Change => HunkKind::Change,
    }
}
