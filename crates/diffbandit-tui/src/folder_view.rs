//! Interactive recursive folder comparison view (`diffbandit folder`,
//! `diffbandit diff <DIR> <DIR>`, and editable `diffbandit edit <DIR> <DIR>`).
//!
//! Mirrors `diffbandit.nvim`'s `lua/diffbandit/folder/init.lua`:
//! - Aligned 3-column tree layout (`LEFT | STATUS GUTTER | RIGHT`)
//! - Expand/collapse (`Space`/`za`/`zR`/`zM`), next/prev diff (`]c`/`[c`)
//! - Status filter cycling (`s`), live fuzzy filter (`/`)
//! - Drill-down into child file diff (`Enter`/`o`) with `q` return
//! - Editable right-folder mode (`<<` take left file/dir, `u` undo take)

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use diffbandit_diff::folder::{
    compare_folders, copy_path_recursive, parent_rel, remove_path_recursive, FolderComparison,
    FolderEntryKind, FolderOptions, FolderRow, FolderSideMeta, FolderStatus,
};

use crate::screen::{Rect, Screen, Style};
use crate::theme::Theme;

static BACKUP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FolderFilter {
    #[default]
    All,
    Differences,
    Same,
    LeftOnly,
    RightOnly,
    Different,
    Errors,
}

impl FolderFilter {
    pub const fn cycle(self) -> Self {
        match self {
            Self::All => Self::Differences,
            Self::Differences => Self::Different,
            Self::Different => Self::LeftOnly,
            Self::LeftOnly => Self::RightOnly,
            Self::RightOnly => Self::Same,
            Self::Same => Self::Errors,
            Self::Errors => Self::All,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Differences => "Differences",
            Self::Same => "Same",
            Self::LeftOnly => "Left Only",
            Self::RightOnly => "Right Only",
            Self::Different => "Different Files",
            Self::Errors => "Errors",
        }
    }

    pub const fn compact(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Differences => "Diff",
            Self::Same => "Same",
            Self::LeftOnly => "Left",
            Self::RightOnly => "Right",
            Self::Different => "Files",
            Self::Errors => "Err",
        }
    }

    pub fn matches(self, row: &FolderRow) -> bool {
        match self {
            Self::All => true,
            Self::Differences => row.status.is_difference() || row.diff_count > 0,
            Self::Same => {
                row.status == FolderStatus::Same && row.diff_count == 0 && row.pending_count == 0
            }
            Self::LeftOnly => {
                row.direct_status == FolderStatus::LeftOnly
                    || (row.status == FolderStatus::LeftOnly
                        && row.kind == FolderEntryKind::Directory)
            }
            Self::RightOnly => {
                row.direct_status == FolderStatus::RightOnly
                    || (row.status == FolderStatus::RightOnly
                        && row.kind == FolderEntryKind::Directory)
            }
            Self::Different => matches!(
                row.direct_status,
                FolderStatus::Different | FolderStatus::TypeMismatch
            ),
            Self::Errors => {
                row.direct_status == FolderStatus::Error || row.status == FolderStatus::Error
            }
        }
    }
}

#[derive(Debug)]
struct FolderUndoEntry {
    rel: String,
    backup: Option<PathBuf>,
}

pub struct FolderView {
    pub left_root: PathBuf,
    pub right_root: PathBuf,
    pub editable_right: bool,
    pub comparison: FolderComparison,
    pub expanded: HashMap<String, bool>,
    pub filter: FolderFilter,
    pub fuzzy: String,
    pub visible_indices: Vec<usize>,
    pub selected: usize,
    pub scroll: usize,
    pub selected_rel: Option<String>,
    undo_stack: Vec<FolderUndoEntry>,
    index_by_rel: HashMap<String, usize>,
}

impl Drop for FolderView {
    fn drop(&mut self) {
        for item in self.undo_stack.drain(..) {
            if let Some(b) = item.backup {
                let _ = remove_path_recursive(&b);
            }
        }
    }
}

impl FolderView {
    pub fn new(left_root: PathBuf, right_root: PathBuf, editable_right: bool) -> Result<Self, String> {
        let left_canon = std::fs::canonicalize(&left_root).unwrap_or(left_root);
        let right_canon = std::fs::canonicalize(&right_root).unwrap_or(right_root);
        let comparison = compare_folders(&left_canon, &right_canon, &FolderOptions::default())?;
        let mut view = Self {
            left_root: left_canon,
            right_root: right_canon,
            editable_right,
            comparison,
            expanded: HashMap::new(),
            filter: FolderFilter::All,
            fuzzy: String::new(),
            visible_indices: Vec::new(),
            selected: 0,
            scroll: 0,
            selected_rel: None,
            undo_stack: Vec::new(),
            index_by_rel: HashMap::new(),
        };
        view.init_after_scan();
        Ok(view)
    }

    fn init_after_scan(&mut self) {
        self.index_by_rel.clear();
        for (i, row) in self.comparison.rows.iter().enumerate() {
            self.index_by_rel.insert(row.rel.clone(), i);
            if row.kind == FolderEntryKind::Directory {
                self.expanded.entry(row.rel.clone()).or_insert(true);
            }
        }
        self.rebuild_visible();
    }

    pub fn refresh(&mut self) -> Result<(), String> {
        self.comparison =
            compare_folders(&self.left_root, &self.right_root, &FolderOptions::default())?;
        self.init_after_scan();
        Ok(())
    }

    pub fn rebuild_visible(&mut self) {
        let needle = self.fuzzy.trim().to_ascii_lowercase();
        let mut matching_ancestors: HashSet<String> = HashSet::new();
        if !needle.is_empty() {
            for row in &self.comparison.rows {
                if self.filter.matches(row) && row.rel.to_ascii_lowercase().contains(&needle) {
                    let mut p = parent_rel(&row.rel);
                    while let Some(anc) = p {
                        matching_ancestors.insert(anc.clone());
                        p = parent_rel(&anc);
                    }
                }
            }
        }

        self.visible_indices.clear();
        for (idx, row) in self.comparison.rows.iter().enumerate() {
            let mut hidden = false;
            if needle.is_empty() {
                let mut p = parent_rel(&row.rel);
                while let Some(anc) = p {
                    if self.expanded.get(&anc).copied() == Some(false) {
                        hidden = true;
                        break;
                    }
                    p = parent_rel(&anc);
                }
            }
            if hidden {
                continue;
            }
            if !self.filter.matches(row) {
                continue;
            }
            if !needle.is_empty()
                && !row.rel.to_ascii_lowercase().contains(&needle)
                && !matching_ancestors.contains(&row.rel)
            {
                continue;
            }
            self.visible_indices.push(idx);
        }

        if let Some(ref rel) = self.selected_rel {
            if let Some(pos) = self
                .visible_indices
                .iter()
                .position(|&i| self.comparison.rows[i].rel == *rel)
            {
                self.selected = pos;
            } else {
                self.selected = self
                    .selected
                    .min(self.visible_indices.len().saturating_sub(1));
                self.selected_rel = self.selected_row().map(|r| r.rel.clone());
            }
        } else {
            self.selected = self
                .selected
                .min(self.visible_indices.len().saturating_sub(1));
            self.selected_rel = self.selected_row().map(|r| r.rel.clone());
        }
    }

    pub fn selected_row(&self) -> Option<&FolderRow> {
        let idx = *self.visible_indices.get(self.selected)?;
        self.comparison.rows.get(idx)
    }

    pub fn move_selection(&mut self, delta: isize) {
        let len = self.visible_indices.len();
        if len == 0 {
            self.selected = 0;
            self.selected_rel = None;
            return;
        }
        let next = (self.selected as isize + delta).clamp(0, len as isize - 1) as usize;
        self.selected = next;
        self.selected_rel = self.selected_row().map(|r| r.rel.clone());
    }

    pub fn goto_diff(&mut self, step: isize) -> Option<String> {
        let len = self.visible_indices.len();
        if len == 0 {
            return None;
        }
        let mut cur = self.selected as isize + step;
        while cur >= 0 && (cur as usize) < len {
            let row = &self.comparison.rows[self.visible_indices[cur as usize]];
            if row.status.is_difference() && row.kind != FolderEntryKind::Directory {
                self.selected = cur as usize;
                self.selected_rel = Some(row.rel.clone());
                return Some(row.rel.clone());
            }
            cur += step;
        }
        None
    }

    pub fn toggle_expand(&mut self) -> bool {
        let Some(row) = self.selected_row().cloned() else {
            return false;
        };
        if row.kind != FolderEntryKind::Directory {
            return false;
        }
        let cur = self.expanded.get(&row.rel).copied().unwrap_or(true);
        self.expanded.insert(row.rel, !cur);
        self.rebuild_visible();
        true
    }

    pub fn expand_all(&mut self) {
        for row in &self.comparison.rows {
            if row.kind == FolderEntryKind::Directory {
                self.expanded.insert(row.rel.clone(), true);
            }
        }
        self.rebuild_visible();
    }

    pub fn collapse_all(&mut self) {
        for row in &self.comparison.rows {
            if row.kind == FolderEntryKind::Directory {
                self.expanded.insert(row.rel.clone(), false);
            }
        }
        self.rebuild_visible();
    }

    pub fn cycle_filter(&mut self) -> &'static str {
        self.filter = self.filter.cycle();
        self.rebuild_visible();
        self.filter.label()
    }

    pub fn diff_file_count(&self) -> usize {
        self.comparison
            .rows
            .iter()
            .filter(|r| r.kind != FolderEntryKind::Directory && r.status.is_difference())
            .count()
    }

    /// Editable folder mode (`diffbandit edit`): make the right entry match the
    /// left entry, saving a backup so `u` can restore it.
    pub fn take_left(&mut self) -> Result<String, String> {
        if !self.editable_right {
            return Err("Right folder is read-only (launch with `diffbandit edit`)".to_string());
        }
        let Some(row) = self.selected_row().cloned() else {
            return Err("No folder entry selected".to_string());
        };
        if row.status == FolderStatus::Same && row.diff_count == 0 {
            return Err(format!("No difference to take: {}", row.rel));
        }

        let left_path = self.left_root.join(&row.rel);
        let right_path = self.right_root.join(&row.rel);
        let had_right = std::fs::symlink_metadata(&right_path).is_ok();
        let backup = if had_right {
            let id = BACKUP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let bpath = std::env::temp_dir().join(format!(
                "diffbandit-folder-undo-{}-{id}",
                std::process::id()
            ));
            copy_path_recursive(&right_path, &bpath)
                .map_err(|e| format!("failed to back up {}: {e}", row.rel))?;
            Some(bpath)
        } else {
            None
        };

        remove_path_recursive(&right_path)
            .map_err(|e| format!("failed to remove {}: {e}", row.rel))?;
        if std::fs::symlink_metadata(&left_path).is_ok() {
            copy_path_recursive(&left_path, &right_path)
                .map_err(|e| format!("failed to copy {}: {e}", row.rel))?;
        }
        self.undo_stack.push(FolderUndoEntry {
            rel: row.rel.clone(),
            backup,
        });
        self.refresh()?;
        Ok(format!("Took left side for {}", row.rel))
    }

    pub fn undo_take(&mut self) -> Result<String, String> {
        let Some(entry) = self.undo_stack.pop() else {
            return Err("Nothing to undo".to_string());
        };
        let right_path = self.right_root.join(&entry.rel);
        remove_path_recursive(&right_path)
            .map_err(|e| format!("failed to remove {}: {e}", entry.rel))?;
        if let Some(backup) = entry.backup {
            copy_path_recursive(&backup, &right_path)
                .map_err(|e| format!("failed to restore {}: {e}", entry.rel))?;
            let _ = remove_path_recursive(&backup);
        }
        self.selected_rel = Some(entry.rel.clone());
        self.refresh()?;
        Ok(format!("Restored {}", entry.rel))
    }

    fn tree_prefix(&self, row: &FolderRow) -> String {
        if row.depth == 0 {
            return String::new();
        }
        let mut ancestors = Vec::new();
        let mut p = row.parent.clone();
        while let Some(anc) = p {
            ancestors.push(anc.clone());
            p = self
                .index_by_rel
                .get(&anc)
                .and_then(|&i| self.comparison.rows[i].parent.clone());
        }
        let mut out = String::new();
        for anc in ancestors.iter().rev() {
            let last = self
                .index_by_rel
                .get(anc)
                .is_some_and(|&i| self.comparison.rows[i].sibling_last);
            out.push_str(if last { "  " } else { "│ " });
        }
        out.push_str(if row.sibling_last { "└ " } else { "├ " });
        out
    }

    fn detail_text(row: &FolderRow, meta: &FolderSideMeta) -> String {
        if row.kind == FolderEntryKind::Directory {
            if row.diff_count > 0 {
                format!("{} diffs", row.diff_count)
            } else if row.pending_count > 0 {
                format!("{} pending", row.pending_count)
            } else {
                String::new()
            }
        } else if meta.kind == FolderEntryKind::File {
            format_size(meta.size)
        } else if let Some(ref target) = meta.link_target {
            format!("-> {target}")
        } else {
            String::new()
        }
    }

    pub fn render(&mut self, screen: &mut Screen, area: Rect, theme: &Theme) {
        if area.w < 16 || area.h < 3 {
            return;
        }
        screen.fill_rect(area, Style::default().bg(theme.bg));

        let gutter_w: u16 = 7;
        let content_w = area.w.saturating_sub(gutter_w);
        let left_w = content_w / 2;
        let right_w = content_w - left_w;
        let left_x = area.x;
        let gutter_x = area.x + left_w;
        let right_x = gutter_x + gutter_w;

        // Header row
        let hdr_style = Style::default().fg(theme.fg).bg(theme.bg_bar).bold();
        screen.fill_rect(Rect::new(area.x, area.y, area.w, 1), hdr_style);
        let left_hdr = format!(
            " LEFT  {} files  {}",
            self.comparison.left_file_count,
            self.left_root.display()
        );
        let right_hdr = format!(
            " RIGHT  {} files  {}{}",
            self.comparison.right_file_count,
            self.right_root.display(),
            if self.editable_right { " [edit]" } else { "" }
        );
        screen.put_str(left_x, area.y, left_w, &left_hdr, hdr_style);
        let filter_pill = center_text(self.filter.compact(), gutter_w as usize);
        screen.put_str(
            gutter_x,
            area.y,
            gutter_w,
            &filter_pill,
            Style::default().fg(theme.accent).bg(theme.bg_bar).bold(),
        );
        screen.put_str(right_x, area.y, right_w, &right_hdr, hdr_style);

        let body_y = area.y + 1;
        let body_h = area.h.saturating_sub(1) as usize;
        if body_h == 0 {
            return;
        }

        if self.visible_indices.is_empty() {
            screen.put_str(
                left_x + 2,
                body_y,
                left_w.saturating_sub(2),
                "No folder entries match the current filter",
                Style::default().fg(theme.fg_muted).bg(theme.bg),
            );
            return;
        }

        // Keep selected row inside viewport.
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + body_h {
            self.scroll = self.selected + 1 - body_h;
        }

        for vis_row in 0..body_h {
            let idx_pos = self.scroll + vis_row;
            if idx_pos >= self.visible_indices.len() {
                break;
            }
            let row_idx = self.visible_indices[idx_pos];
            let row = &self.comparison.rows[row_idx];
            let y = body_y + vis_row as u16;
            let is_sel = idx_pos == self.selected;

            let (left_bg, gutter_bg, right_bg, marker_fg) = row_colors(row.status, is_sel, theme);
            screen.fill_rect(
                Rect::new(left_x, y, left_w, 1),
                Style::default().bg(left_bg),
            );
            screen.fill_rect(
                Rect::new(gutter_x, y, gutter_w, 1),
                Style::default().bg(gutter_bg),
            );
            screen.fill_rect(
                Rect::new(right_x, y, right_w, 1),
                Style::default().bg(right_bg),
            );

            let prefix = self.tree_prefix(row);
            let icon = match row.kind {
                FolderEntryKind::Directory => {
                    if self.expanded.get(&row.rel).copied().unwrap_or(true) {
                        "▾ "
                    } else {
                        "▸ "
                    }
                }
                FolderEntryKind::Link => "@ ",
                _ => {
                    if prefix.is_empty() {
                        "  "
                    } else {
                        ""
                    }
                }
            };

            let paint_side = |screen: &mut Screen,
                              sx: u16,
                              sw: u16,
                              meta: Option<&FolderSideMeta>,
                              bg| {
                let Some(meta) = meta else {
                    return;
                };
                let detail = Self::detail_text(row, meta);
                let name_fg = if row.kind == FolderEntryKind::Directory {
                    theme.accent
                } else {
                    theme.fg
                };
                let mut cx = sx + 1;
                let max_x = sx + sw;
                if !prefix.is_empty() && cx < max_x {
                    screen.put_str(
                        cx,
                        y,
                        max_x - cx,
                        &prefix,
                        Style::default().fg(theme.fg_dim).bg(bg),
                    );
                    cx = cx.saturating_add(prefix.chars().count() as u16);
                }
                if !icon.is_empty() && cx < max_x {
                    screen.put_str(
                        cx,
                        y,
                        max_x - cx,
                        icon,
                        Style::default().fg(name_fg).bg(bg),
                    );
                    cx = cx.saturating_add(icon.chars().count() as u16);
                }
                let detail_chars = detail.chars().count() as u16;
                let avail = max_x.saturating_sub(cx);
                let name_budget = if !detail.is_empty() && avail > detail_chars + 3 {
                    avail - detail_chars - 2
                } else {
                    avail
                };
                if name_budget > 0 {
                    let st = if is_sel {
                        Style::default().fg(name_fg).bg(bg).bold()
                    } else {
                        Style::default().fg(name_fg).bg(bg)
                    };
                    screen.put_str(cx, y, name_budget, &row.name, st);
                }
                if !detail.is_empty() && avail > detail_chars + 3 {
                    let dx = max_x.saturating_sub(detail_chars + 1);
                    screen.put_str(
                        dx,
                        y,
                        detail_chars + 1,
                        &detail,
                        Style::default().fg(theme.fg_muted).bg(bg),
                    );
                }
            };

            paint_side(screen, left_x, left_w, row.left.as_ref(), left_bg);
            let marker = center_text(row.status.marker(), gutter_w as usize);
            screen.put_str(
                gutter_x,
                y,
                gutter_w,
                &marker,
                Style::default().fg(marker_fg).bg(gutter_bg).bold(),
            );
            paint_side(screen, right_x, right_w, row.right.as_ref(), right_bg);
        }
    }
}

fn row_colors(
    status: FolderStatus,
    selected: bool,
    theme: &Theme,
) -> (
    diffbandit_gfx::Rgb,
    diffbandit_gfx::Rgb,
    diffbandit_gfx::Rgb,
    diffbandit_gfx::Rgb,
) {
    if selected {
        let sel = theme.bg_selected;
        let fg = match status {
            FolderStatus::LeftOnly | FolderStatus::Error => theme.error,
            FolderStatus::RightOnly => theme.ok,
            FolderStatus::Different | FolderStatus::TypeMismatch | FolderStatus::Pending => {
                theme.accent
            }
            FolderStatus::Same => theme.fg_muted,
        };
        return (sel, sel, sel, fg);
    }
    match status {
        FolderStatus::LeftOnly => (theme.ribbons.delete.fill, theme.bg_alt, theme.bg, theme.error),
        FolderStatus::RightOnly => (theme.bg, theme.bg_alt, theme.ribbons.add.fill, theme.ok),
        FolderStatus::Different | FolderStatus::TypeMismatch | FolderStatus::Pending => (
            theme.ribbons.change.fill,
            theme.bg_alt,
            theme.ribbons.change.fill,
            theme.accent,
        ),
        FolderStatus::Error => (
            theme.ribbons.delete.fill,
            theme.bg_alt,
            theme.ribbons.delete.fill,
            theme.error,
        ),
        FolderStatus::Same => (theme.bg, theme.bg_alt, theme.bg, theme.fg_dim),
    }
}

fn format_size(size: u64) -> String {
    if size < 1024 {
        format!("{size} B")
    } else if size < 1024 * 1024 {
        format!("{:.1} KB", size as f64 / 1024.0)
    } else if size < 1024 * 1024 * 1024 {
        format!("{:.1} MB", size as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.1} GB", size as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}

fn center_text(s: &str, width: usize) -> String {
    let len = s.chars().count();
    if len >= width {
        return s.chars().take(width).collect();
    }
    let left = (width - len) / 2;
    let right = width - len - left;
    format!("{}{}{}", " ".repeat(left), s, " ".repeat(right))
}
