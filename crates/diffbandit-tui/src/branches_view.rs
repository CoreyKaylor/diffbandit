//! Full-width Branches & Origin/Divergence Workspace with an embedded
//! Kitty Graphics Anti-Aliased Cubic-Bezier Fork/Divergence Diagram.

use std::collections::HashMap;

use diffbandit_gfx::kitty::{self, TransmitOptions};
use diffbandit_gfx::{
    compute_graph_layout, graph_geometry_key, render_graph_cells, render_graph_rgba, zlib,
    CellSize, GraphCommit, GraphLayout, GraphPalette, GraphRenderSpec, ImageColorspace,
};
use diffbandit_vcs::{BranchDetails, BranchInfo, Repo};

use crate::fuzzy::fuzzy_matches_fields;
use crate::screen::{Rect, Screen, Style};
use crate::theme::Theme;

pub const ID_BRANCH_GRAPH: u32 = 0x0044_4217;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchFocus {
    Branches,
    Files,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchRow {
    Section { title: &'static str, count: usize },
    Branch { branch_index: usize },
}

impl BranchRow {
    pub fn is_selectable(&self) -> bool {
        matches!(self, Self::Branch { .. })
    }

    pub fn branch_index(&self) -> Option<usize> {
        match *self {
            Self::Branch { branch_index } => Some(branch_index),
            Self::Section { .. } => None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct BranchesLayout {
    pub list_box: Rect,
    pub list_body: Rect,
    pub inspector_box: Rect,
    pub inspector_body: Rect,
    pub graph_rect: Rect,
    pub files_rect: Rect,
}

#[derive(Default)]
struct BranchGfxCache {
    graph_key: String,
    transmitted: bool,
}

pub struct BranchesView {
    pub branches: Vec<BranchInfo>,
    pub rows: Vec<BranchRow>,
    pub filter: String,
    pub is_jj: bool,
    pub selected_row: usize,
    pub scroll: usize,
    pub focus: BranchFocus,
    pub selected_file: usize,
    pub files_scroll: usize,
    pub details_cache: HashMap<String, (BranchDetails, GraphLayout)>,
    pub layout: BranchesLayout,
    gfx: BranchGfxCache,
}

impl Default for BranchesView {
    fn default() -> Self {
        Self::new()
    }
}

impl BranchesView {
    pub fn new() -> Self {
        Self {
            branches: Vec::new(),
            rows: Vec::new(),
            filter: String::new(),
            is_jj: false,
            selected_row: 0,
            scroll: 0,
            focus: BranchFocus::Branches,
            selected_file: 0,
            files_scroll: 0,
            details_cache: HashMap::new(),
            layout: BranchesLayout::default(),
            gfx: BranchGfxCache::default(),
        }
    }

    pub fn reload(&mut self, repo: &Repo) {
        self.is_jj = repo.is_jj();
        let prev_name = self.selected_branch().map(|b| b.name.clone());
        self.details_cache.clear();
        self.branches = repo.list_branches().unwrap_or_default();
        self.rebuild_rows();

        if let Some(prev) = prev_name {
            if let Some(r_idx) = self.rows.iter().position(|r| {
                r.branch_index()
                    .and_then(|bi| self.branches.get(bi))
                    .is_some_and(|b| b.name == prev)
            }) {
                self.selected_row = r_idx;
            } else {
                self.selected_row = self.first_selectable_row().unwrap_or(0);
            }
        } else {
            self.selected_row = self.first_selectable_row().unwrap_or(0);
        }

        self.selected_file = 0;
        self.files_scroll = 0;
        self.ensure_details(repo);
        self.invalidate_gfx();
    }

    pub fn set_filter(&mut self, query: &str, repo: Option<&Repo>) {
        self.filter = query.to_string();
        self.rebuild_rows();
        self.selected_row = self.first_selectable_row().unwrap_or(0);
        self.scroll = 0;
        self.selected_file = 0;
        self.files_scroll = 0;
        if let Some(r) = repo {
            self.ensure_details(r);
        }
        self.invalidate_gfx();
    }

    pub fn is_filtered(&self) -> bool {
        !self.filter.trim().is_empty()
    }

    pub fn matched_branch_count(&self) -> usize {
        self.rows.iter().filter(|r| r.is_selectable()).count()
    }

    fn rebuild_rows(&mut self) {
        self.rows.clear();
        let matches = |b: &BranchInfo| -> bool {
            let up = b.upstream.as_deref().unwrap_or("");
            fuzzy_matches_fields(&self.filter, &[&b.name, up, &b.short_hash, &b.subject])
        };
        let local_indices: Vec<usize> = self
            .branches
            .iter()
            .enumerate()
            .filter(|(_, b)| !b.is_remote && matches(b))
            .map(|(i, _)| i)
            .collect();
        let remote_indices: Vec<usize> = self
            .branches
            .iter()
            .enumerate()
            .filter(|(_, b)| b.is_remote && matches(b))
            .map(|(i, _)| i)
            .collect();

        if !local_indices.is_empty() {
            self.rows.push(BranchRow::Section {
                title: if self.is_jj {
                    "Local Bookmarks"
                } else {
                    "Local Branches"
                },
                count: local_indices.len(),
            });
            for idx in local_indices {
                self.rows.push(BranchRow::Branch { branch_index: idx });
            }
        }
        if !remote_indices.is_empty() {
            self.rows.push(BranchRow::Section {
                title: if self.is_jj {
                    "Remote Bookmarks"
                } else {
                    "Remote Branches"
                },
                count: remote_indices.len(),
            });
            for idx in remote_indices {
                self.rows.push(BranchRow::Branch { branch_index: idx });
            }
        }
    }

    fn first_selectable_row(&self) -> Option<usize> {
        self.rows.iter().position(BranchRow::is_selectable)
    }

    fn last_selectable_row(&self) -> Option<usize> {
        self.rows.iter().rposition(BranchRow::is_selectable)
    }

    pub fn invalidate_gfx(&mut self) {
        self.gfx.graph_key.clear();
    }

    pub fn kitty_cleanup_seq(&mut self, in_tmux: bool) -> String {
        if !self.gfx.transmitted {
            return String::new();
        }
        self.gfx.transmitted = false;
        self.gfx.graph_key.clear();
        let cmd = kitty::delete(ID_BRANCH_GRAPH);
        if in_tmux {
            kitty::wrap_tmux_all(&[cmd])
        } else {
            cmd
        }
    }

    pub fn selected_branch(&self) -> Option<&BranchInfo> {
        let bi = self.rows.get(self.selected_row)?.branch_index()?;
        self.branches.get(bi)
    }

    pub fn selected_branch_index(&self) -> Option<usize> {
        self.rows.get(self.selected_row)?.branch_index()
    }

    #[cfg(test)]
    pub fn select_branch_by_name(&mut self, name: &str, repo: Option<&Repo>) -> bool {
        if let Some(r_idx) = self.rows.iter().position(|r| {
            r.branch_index()
                .and_then(|bi| self.branches.get(bi))
                .is_some_and(|b| b.name == name)
        }) {
            self.selected_row = r_idx;
            self.selected_file = 0;
            self.files_scroll = 0;
            if let Some(r) = repo {
                self.ensure_details(r);
            }
            self.invalidate_gfx();
            true
        } else {
            false
        }
    }

    pub fn selected_details(&self) -> Option<&(BranchDetails, GraphLayout)> {
        let br = self.selected_branch()?;
        self.details_cache.get(&br.name)
    }

    pub fn selected_file_path(&self) -> Option<String> {
        self.selected_details()
            .and_then(|(det, _)| det.changed_files.get(self.selected_file))
            .map(|f| f.path.clone())
    }

    pub fn ensure_details(&mut self, repo: &Repo) {
        let Some(br) = self.selected_branch().cloned() else {
            return;
        };
        if let std::collections::hash_map::Entry::Vacant(e) =
            self.details_cache.entry(br.name.clone())
        {
            if let Ok(det) = repo.branch_details(&br) {
                let g_commits: Vec<GraphCommit> = det
                    .divergence_commits
                    .iter()
                    .map(|c| GraphCommit {
                        hash: c.hash.clone(),
                        parents: c.parents.clone(),
                        is_head: c.is_head,
                    })
                    .collect();
                let gl = compute_graph_layout(&g_commits);
                e.insert((det, gl));
            }
        }
    }

    pub fn move_selection(&mut self, delta: isize, repo: Option<&Repo>) {
        match self.focus {
            BranchFocus::Branches => {
                if self.rows.is_empty() {
                    return;
                }
                let step: isize = if delta >= 0 { 1 } else { -1 };
                let mut rem = delta.unsigned_abs();
                let mut cur = self.selected_row;
                while rem > 0 {
                    let mut probe = cur as isize + step;
                    let mut found = None;
                    while probe >= 0 && (probe as usize) < self.rows.len() {
                        if self.rows[probe as usize].is_selectable() {
                            found = Some(probe as usize);
                            break;
                        }
                        probe += step;
                    }
                    if let Some(next) = found {
                        cur = next;
                        rem -= 1;
                    } else {
                        break;
                    }
                }
                if cur != self.selected_row {
                    self.selected_row = cur;
                    self.selected_file = 0;
                    self.files_scroll = 0;
                    if let Some(r) = repo {
                        self.ensure_details(r);
                    }
                    self.invalidate_gfx();
                }
            }
            BranchFocus::Files => {
                let file_count = self
                    .selected_details()
                    .map(|(d, _)| d.changed_files.len())
                    .unwrap_or(0);
                if file_count == 0 {
                    return;
                }
                self.selected_file = (self.selected_file as isize + delta)
                    .clamp(0, file_count as isize - 1) as usize;
            }
        }
    }

    pub fn jump_top(&mut self, repo: Option<&Repo>) {
        match self.focus {
            BranchFocus::Branches => {
                if let Some(first) = self.first_selectable_row() {
                    self.selected_row = first;
                    self.scroll = 0;
                    self.selected_file = 0;
                    self.files_scroll = 0;
                    if let Some(r) = repo {
                        self.ensure_details(r);
                    }
                    self.invalidate_gfx();
                }
            }
            BranchFocus::Files => {
                self.selected_file = 0;
                self.files_scroll = 0;
            }
        }
    }

    pub fn jump_bottom(&mut self, repo: Option<&Repo>) {
        match self.focus {
            BranchFocus::Branches => {
                if let Some(last) = self.last_selectable_row() {
                    self.selected_row = last;
                    self.selected_file = 0;
                    self.files_scroll = 0;
                    if let Some(r) = repo {
                        self.ensure_details(r);
                    }
                    self.invalidate_gfx();
                }
            }
            BranchFocus::Files => {
                if let Some((det, _)) = self.selected_details() {
                    if !det.changed_files.is_empty() {
                        self.selected_file = det.changed_files.len() - 1;
                    }
                }
            }
        }
    }

    pub fn click_at(&mut self, col: u16, row: u16, repo: Option<&Repo>) {
        if self.layout.list_body.contains(col, row) {
            self.focus = BranchFocus::Branches;
            let idx = self.scroll + (row - self.layout.list_body.y) as usize;
            if let Some(r) = self.rows.get(idx) {
                if r.is_selectable() && idx != self.selected_row {
                    self.selected_row = idx;
                    self.selected_file = 0;
                    self.files_scroll = 0;
                    if let Some(rp) = repo {
                        self.ensure_details(rp);
                    }
                    self.invalidate_gfx();
                }
            }
            return;
        }
        if self.layout.files_rect.contains(col, row) {
            self.focus = BranchFocus::Files;
            let idx = self.files_scroll + (row - self.layout.files_rect.y) as usize;
            let file_count = self
                .selected_details()
                .map(|(d, _)| d.changed_files.len())
                .unwrap_or(0);
            if idx < file_count {
                self.selected_file = idx;
            }
        } else if self.layout.inspector_box.contains(col, row) {
            self.focus = BranchFocus::Files;
        }
    }

    fn compute_layout(&mut self, area: Rect) {
        let (list_box, inspector_box) = if area.w >= 96 {
            let list_w = ((area.w as usize) * 53 / 100).max(46) as u16;
            let det_w = area.w.saturating_sub(list_w);
            (
                Rect::new(area.x, area.y, list_w, area.h),
                Rect::new(area.x + list_w, area.y, det_w, area.h),
            )
        } else {
            let list_h = ((area.h as usize) * 48 / 100).max(8) as u16;
            let det_h = area.h.saturating_sub(list_h);
            (
                Rect::new(area.x, area.y, area.w, list_h),
                Rect::new(area.x, area.y + list_h, area.w, det_h),
            )
        };

        let list_body = Rect::new(
            list_box.x + 1,
            list_box.y + 1,
            list_box.w.saturating_sub(2),
            list_box.h.saturating_sub(2),
        );
        let inspector_body = Rect::new(
            inspector_box.x + 1,
            inspector_box.y + 1,
            inspector_box.w.saturating_sub(2),
            inspector_box.h.saturating_sub(2),
        );

        self.layout = BranchesLayout {
            list_box,
            list_body,
            inspector_box,
            inspector_body,
            graph_rect: Rect::default(),
            files_rect: Rect::default(),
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
        in_tmux: bool,
        modal_open: bool,
    ) {
        self.compute_layout(area);
        let list_box = self.layout.list_box;
        let det_box = self.layout.inspector_box;
        screen.fill_rect(list_box, Style::default().bg(theme.bg));
        screen.fill_rect(det_box, Style::default().bg(theme.bg_alt));

        let local_n = self.branches.iter().filter(|b| !b.is_remote).count();
        let remote_n = self.branches.iter().filter(|b| b.is_remote).count();
        let noun = if self.is_jj { "Bookmarks" } else { "Branches" };
        let list_title = if self.is_filtered() {
            format!(
                "{noun} ({}/{}) [/{}]",
                self.matched_branch_count(),
                self.branches.len(),
                self.filter.trim()
            )
        } else {
            format!("{noun} ({local_n} local, {remote_n} remote)")
        };
        screen.draw_box(
            list_box,
            &list_title,
            Style::default()
                .fg(if self.focus == BranchFocus::Branches {
                    theme.border_focused
                } else {
                    theme.border
                })
                .bg(theme.bg),
            Style::default()
                .fg(if self.focus == BranchFocus::Branches {
                    theme.accent
                } else {
                    theme.fg_muted
                })
                .bg(theme.bg)
                .bold(),
        );

        let det_title = self
            .selected_branch()
            .map(|b| {
                if self.is_jj {
                    format!("Bookmark {}", b.name)
                } else {
                    format!("Branch {}", b.name)
                }
            })
            .unwrap_or_else(|| {
                if self.is_jj {
                    "Bookmark Origin & Divergence".to_string()
                } else {
                    "Branch Origin & Divergence".to_string()
                }
            });
        screen.draw_box(
            det_box,
            &det_title,
            Style::default()
                .fg(if self.focus == BranchFocus::Files {
                    theme.border_focused
                } else {
                    theme.border
                })
                .bg(theme.bg_alt),
            Style::default()
                .fg(if self.focus == BranchFocus::Files {
                    theme.accent
                } else {
                    theme.fg_muted
                })
                .bg(theme.bg_alt)
                .bold(),
        );

        self.render_branches_list(screen, theme);
        self.render_inspector(
            screen,
            kitty_prefix,
            theme,
            cell,
            colorspace,
            use_kitty,
            in_tmux,
            modal_open,
        );
    }

    fn render_branches_list(&mut self, screen: &mut Screen, theme: &Theme) {
        let body = self.layout.list_body;
        let vis_rows = body.h as usize;
        if vis_rows == 0 || body.w == 0 {
            return;
        }
        if self.rows.is_empty() {
            let msg = if self.is_filtered() {
                format!(
                    "No branches matching '/{}' (Esc to clear)",
                    self.filter.trim()
                )
            } else {
                "No branches found".to_string()
            };
            screen.put_str(
                body.x + 1,
                body.y + 1,
                body.w.saturating_sub(2),
                &msg,
                Style::default()
                    .fg(if self.is_filtered() {
                        theme.warn
                    } else {
                        theme.fg_muted
                    })
                    .bg(theme.bg),
            );
            return;
        }

        if self.selected_row < self.scroll {
            self.scroll = self.selected_row;
        } else if self.selected_row >= self.scroll + vis_rows {
            self.scroll = self.selected_row + 1 - vis_rows;
        }
        if self.scroll == 1
            && matches!(self.rows.first(), Some(BranchRow::Section { .. }))
            && self.selected_row < vis_rows
        {
            self.scroll = 0;
        }

        let name_w = self
            .branches
            .iter()
            .map(|b| b.name.chars().count())
            .max()
            .unwrap_or(10)
            .clamp(10, (body.w as usize / 3).max(14));
        let age_w = self
            .branches
            .iter()
            .map(|b| b.age.len())
            .max()
            .unwrap_or(3)
            .clamp(3, 5);
        let right_edge = body.x + body.w;

        for r in 0..vis_rows {
            let idx = self.scroll + r;
            let Some(row_item) = self.rows.get(idx) else {
                break;
            };
            let y = body.y + r as u16;
            match *row_item {
                BranchRow::Section { title, count } => {
                    let text = format!(" ▾ {title} ({count})");
                    screen.put_str(
                        body.x,
                        y,
                        body.w,
                        &text,
                        Style::default().fg(theme.accent).bg(theme.bg).bold(),
                    );
                }
                BranchRow::Branch { branch_index } => {
                    let Some(br) = self.branches.get(branch_index) else {
                        continue;
                    };
                    let is_sel = idx == self.selected_row;
                    let row_bg = if is_sel { theme.bg_selected } else { theme.bg };
                    screen.fill_rect(Rect::new(body.x, y, body.w, 1), Style::default().bg(row_bg));

                    let mut x = body.x;
                    // Active marker
                    let marker = if br.is_current { " * " } else { "   " };
                    x += screen.put_str(
                        x,
                        y,
                        right_edge.saturating_sub(x),
                        marker,
                        Style::default().fg(theme.ok).bg(row_bg).bold(),
                    );

                    // Branch name
                    let name_fg = if br.is_current {
                        theme.ok
                    } else if br.is_remote {
                        theme.accent_alt
                    } else {
                        theme.accent
                    };
                    let mut name_st = Style::default().fg(name_fg).bg(row_bg);
                    if br.is_current || is_sel {
                        name_st = name_st.bold();
                    }
                    let disp_name = truncate_dotted(&br.name, name_w);
                    let padded_name = format!("{:<width$} ", disp_name, width = name_w);
                    x += screen.put_str(x, y, right_edge.saturating_sub(x), &padded_name, name_st);

                    // Upstream & tracking pill (when room permits)
                    if right_edge > x + 18 {
                        if let Some(ref up) = br.upstream {
                            let up_short = truncate_dotted(up, 16);
                            x += screen.put_str(
                                x,
                                y,
                                right_edge.saturating_sub(x),
                                &format!("→{up_short} "),
                                Style::default().fg(theme.accent_alt).bg(row_bg),
                            );
                        }
                        if !br.track.is_empty() {
                            let trk_fg = if br.track == "gone" {
                                theme.error
                            } else {
                                theme.warn
                            };
                            x += screen.put_str(
                                x,
                                y,
                                right_edge.saturating_sub(x),
                                &format!("{} ", br.track),
                                Style::default().fg(trk_fg).bg(row_bg).bold(),
                            );
                        }
                    }

                    // Short hash
                    if right_edge > x + 9 {
                        x += screen.put_str(
                            x,
                            y,
                            right_edge.saturating_sub(x),
                            &format!("{} ", br.short_hash),
                            Style::default().fg(theme.warn).bg(row_bg),
                        );
                    }

                    // Compact age
                    if !br.age.is_empty() && right_edge > x + 6 {
                        x += screen.put_str(
                            x,
                            y,
                            right_edge.saturating_sub(x),
                            &format!("{:>width$} ", br.age, width = age_w),
                            Style::default().fg(theme.fg_muted).bg(row_bg),
                        );
                    }

                    // Tip subject
                    if right_edge > x + 4 {
                        screen.put_str(
                            x,
                            y,
                            right_edge.saturating_sub(x),
                            &br.subject,
                            Style::default()
                                .fg(if is_sel { theme.fg } else { theme.fg_muted })
                                .bg(row_bg),
                        );
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_inspector(
        &mut self,
        screen: &mut Screen,
        kitty_prefix: &mut String,
        theme: &Theme,
        cell: CellSize,
        colorspace: ImageColorspace,
        use_kitty: bool,
        in_tmux: bool,
        modal_open: bool,
    ) {
        let body = self.layout.inspector_body;
        if body.w < 12 || body.h < 4 {
            return;
        }
        let Some((det, graph)) = self.selected_details().cloned() else {
            kitty_prefix.push_str(&self.kitty_cleanup_seq(in_tmux));
            screen.put_str(
                body.x + 1,
                body.y + 1,
                body.w.saturating_sub(2),
                "No branch selected",
                Style::default().fg(theme.fg_muted).bg(theme.bg_alt),
            );
            return;
        };

        let x0 = body.x + 1;
        let w = body.w.saturating_sub(2);
        let right_edge = x0 + w;
        let max_y = body.y + body.h;
        let mut y = body.y;

        // 1. Branch header + status pill
        if y < max_y {
            let mut hx = x0;
            let name_fg = if det.is_current {
                theme.ok
            } else if det.is_remote {
                theme.accent_alt
            } else {
                theme.accent
            };
            hx += screen.put_str(
                hx,
                y,
                right_edge.saturating_sub(hx),
                &det.name,
                Style::default().fg(name_fg).bg(theme.bg_alt).bold(),
            );
            if det.is_current {
                screen.put_str(
                    hx,
                    y,
                    right_edge.saturating_sub(hx),
                    "  [HEAD]",
                    Style::default().fg(theme.ok).bg(theme.bg_alt).bold(),
                );
            } else if det.is_merged {
                screen.put_str(
                    hx,
                    y,
                    right_edge.saturating_sub(hx),
                    &format!("  [✓ merged into {}]", det.base_ref),
                    Style::default().fg(theme.ok).bg(theme.bg_alt),
                );
            } else if det.is_remote {
                screen.put_str(
                    hx,
                    y,
                    right_edge.saturating_sub(hx),
                    "  [remote]",
                    Style::default().fg(theme.accent_alt).bg(theme.bg_alt),
                );
            }
            y += 1;
        }

        // 2. Upstream row
        if y < max_y {
            let mut ux = x0;
            ux += screen.put_str(
                ux,
                y,
                right_edge.saturating_sub(ux),
                "Upstream  ",
                Style::default().fg(theme.fg_muted).bg(theme.bg_alt),
            );
            if let Some(ref up) = det.upstream {
                ux += screen.put_str(
                    ux,
                    y,
                    right_edge.saturating_sub(ux),
                    up,
                    Style::default().fg(theme.accent_alt).bg(theme.bg_alt).bold(),
                );
                let sync_str = if det.ahead_upstream == 0 && det.behind_upstream == 0 {
                    "  (in sync)".to_string()
                } else {
                    format!("  (↑{} ahead, ↓{} behind)", det.ahead_upstream, det.behind_upstream)
                };
                let sync_fg = if det.ahead_upstream == 0 && det.behind_upstream == 0 {
                    theme.ok
                } else {
                    theme.warn
                };
                screen.put_str(
                    ux,
                    y,
                    right_edge.saturating_sub(ux),
                    &sync_str,
                    Style::default().fg(sync_fg).bg(theme.bg_alt),
                );
            } else if det.is_remote {
                screen.put_str(
                    ux,
                    y,
                    right_edge.saturating_sub(ux),
                    "remote-tracking ref (Space to checkout & track)",
                    Style::default().fg(theme.fg_dim).bg(theme.bg_alt),
                );
            } else {
                screen.put_str(
                    ux,
                    y,
                    right_edge.saturating_sub(ux),
                    "local only (press P to push & track)",
                    Style::default().fg(theme.fg_dim).bg(theme.bg_alt),
                );
            }
            y += 1;
        }

        // 3. Origin (merge-base fork point)
        if y < max_y {
            let mut ox = x0;
            ox += screen.put_str(
                ox,
                y,
                right_edge.saturating_sub(ox),
                "Origin    ",
                Style::default().fg(theme.fg_muted).bg(theme.bg_alt),
            );
            if det.name == det.base_ref {
                screen.put_str(
                    ox,
                    y,
                    right_edge.saturating_sub(ox),
                    "default trunk branch",
                    Style::default().fg(theme.fg).bg(theme.bg_alt),
                );
            } else if let Some(ref mb) = det.merge_base_short {
                ox += screen.put_str(
                    ox,
                    y,
                    right_edge.saturating_sub(ox),
                    &format!("{} @ ", det.base_ref),
                    Style::default().fg(theme.fg).bg(theme.bg_alt),
                );
                ox += screen.put_str(
                    ox,
                    y,
                    right_edge.saturating_sub(ox),
                    mb,
                    Style::default().fg(theme.warn).bg(theme.bg_alt).bold(),
                );
                let tail = if det.merge_base_age.is_empty() {
                    format!("  {}", det.merge_base_subject)
                } else {
                    format!(" ({})  {}", det.merge_base_age, det.merge_base_subject)
                };
                screen.put_str(
                    ox,
                    y,
                    right_edge.saturating_sub(ox),
                    &tail,
                    Style::default().fg(theme.fg_muted).bg(theme.bg_alt),
                );
            } else {
                screen.put_str(
                    ox,
                    y,
                    right_edge.saturating_sub(ox),
                    &format!("no common ancestor with {}", det.base_ref),
                    Style::default().fg(theme.fg_dim).bg(theme.bg_alt),
                );
            }
            y += 1;
        }

        // 4. Visual divergence meter vs base_ref
        if y < max_y && det.name != det.base_ref {
            let mut dx = x0;
            dx += screen.put_str(
                dx,
                y,
                right_edge.saturating_sub(dx),
                "Diverge   ",
                Style::default().fg(theme.fg_muted).bg(theme.bg_alt),
            );
            let beh_bar_n = det.behind_base.min(8);
            let ahd_bar_n = det.ahead_base.min(8);
            let beh_bar = "━".repeat(beh_bar_n.max(usize::from(det.behind_base > 0)));
            let ahd_bar = "━".repeat(ahd_bar_n.max(usize::from(det.ahead_base > 0)));
            if !beh_bar.is_empty() {
                dx += screen.put_str(
                    dx,
                    y,
                    right_edge.saturating_sub(dx),
                    &format!("-{} {beh_bar}", det.behind_base),
                    Style::default().fg(theme.error).bg(theme.bg_alt),
                );
            } else {
                dx += screen.put_str(
                    dx,
                    y,
                    right_edge.saturating_sub(dx),
                    "0 ",
                    Style::default().fg(theme.fg_dim).bg(theme.bg_alt),
                );
            }
            dx += screen.put_str(
                dx,
                y,
                right_edge.saturating_sub(dx),
                "●",
                Style::default().fg(theme.warn).bg(theme.bg_alt).bold(),
            );
            if !ahd_bar.is_empty() {
                dx += screen.put_str(
                    dx,
                    y,
                    right_edge.saturating_sub(dx),
                    &format!("{ahd_bar} +{}", det.ahead_base),
                    Style::default().fg(theme.ok).bg(theme.bg_alt),
                );
            } else {
                dx += screen.put_str(
                    dx,
                    y,
                    right_edge.saturating_sub(dx),
                    " 0",
                    Style::default().fg(theme.fg_dim).bg(theme.bg_alt),
                );
            }
            screen.put_str(
                dx,
                y,
                right_edge.saturating_sub(dx),
                &format!("  vs {}", det.base_ref),
                Style::default().fg(theme.fg_muted).bg(theme.bg_alt),
            );
            y += 1;
        }

        // Blank separator
        y += 1;

        // 5. Embedded Kitty Graphics Cubic-Bezier Fork & Divergence Graph!
        let remaining_h = max_y.saturating_sub(y) as usize;
        let files_reserve = if det.changed_files.is_empty() {
            2
        } else {
            (det.changed_files.len() + 2).min((remaining_h / 2).max(4))
        };
        let graph_budget = remaining_h
            .saturating_sub(files_reserve + 2)
            .min(det.divergence_commits.len())
            .min(12);

        if graph_budget > 0 && y < max_y {
            let g_hdr = if det.name == det.base_ref {
                format!("▾ Recent Commits on {}", det.name)
            } else if use_kitty {
                format!("▾ Bezier Fork Graph ({} vs {})", det.name, det.base_ref)
            } else {
                format!("▾ Fork Graph ({} vs {})", det.name, det.base_ref)
            };
            screen.put_str(
                x0,
                y,
                w,
                &g_hdr,
                Style::default().fg(theme.accent).bg(theme.bg_alt).bold(),
            );
            y += 1;

            let graph_cols = (graph.max_lanes.max(1) as u16 * 2)
                .clamp(4, 10)
                .min(w / 3);
            let g_rect = Rect::new(x0, y, graph_cols, graph_budget as u16);
            self.layout.graph_rect = g_rect;

            let vis_commits = &det.divergence_commits[..graph_budget];
            let vis_graph = &graph.rows[..graph_budget.min(graph.rows.len())];

            let graph_pal = GraphPalette {
                bg: theme.bg_alt,
                selected_bg: theme.bg_selected,
                head_core: theme.warn,
                lane_colors: GraphPalette::dark_default().lane_colors,
            };

            if use_kitty && !modal_open && g_rect.w > 0 && !vis_graph.is_empty() {
                let img_rows = vis_graph.len() as u32;
                let key = format!(
                    "br:{}:{}",
                    det.name,
                    graph_geometry_key(
                        vis_graph,
                        g_rect.w as u32,
                        img_rows,
                        cell,
                        graph.max_lanes,
                        None,
                        colorspace,
                    )
                );
                if key != self.gfx.graph_key {
                    let img = render_graph_rgba(
                        vis_graph,
                        &GraphRenderSpec {
                            cols: g_rect.w as u32,
                            rows: img_rows,
                            cell,
                            max_lanes: graph.max_lanes,
                            selected_row: None,
                            palette: graph_pal.convert(colorspace),
                        },
                    );
                    let compressed = zlib::compress_zlib(&img.pixels);
                    let chunks = kitty::transmit_virtual(&TransmitOptions::direct(
                        ID_BRANCH_GRAPH,
                        img.width,
                        img.height,
                        g_rect.w as u32,
                        img_rows,
                        &compressed,
                        true,
                    ));
                    if in_tmux {
                        kitty_prefix.push_str(&kitty::wrap_tmux_all(&chunks));
                    } else {
                        for c in chunks {
                            kitty_prefix.push_str(&c);
                        }
                    }
                    self.gfx.graph_key = key;
                    self.gfx.transmitted = true;
                }
                for r in 0..vis_graph.len() {
                    screen.put_kitty_placeholders_at_offset(
                        Rect::new(g_rect.x, g_rect.y + r as u16, g_rect.w, 1),
                        ID_BRANCH_GRAPH,
                        r,
                        theme.bg_alt,
                    );
                }
            } else {
                let mb_hash = det.merge_base_hash.as_deref();
                for (r, grow) in vis_graph.iter().enumerate() {
                    let ry = g_rect.y + r as u16;
                    let node_col = grow.lane * 2;
                    let is_fork = vis_commits
                        .get(r)
                        .is_some_and(|c| mb_hash == Some(c.hash.as_str()) && det.name != det.base_ref);
                    let cells = render_graph_cells(grow, g_rect.w as usize);
                    for (ci, (ch, col_opt)) in cells.into_iter().enumerate() {
                        let is_node = ci == node_col;
                        let fg = if is_node && (grow.is_head || is_fork) {
                            theme.warn
                        } else {
                            col_opt
                                .map(|cid| graph_pal.lane_color(cid))
                                .unwrap_or(theme.fg_dim)
                        };
                        let mut st = Style::default().fg(fg).bg(theme.bg_alt);
                        if is_node && (grow.is_head || is_fork) {
                            st = st.bold();
                        }
                        screen.set_cell(g_rect.x + ci as u16, ry, ch.to_string(), st);
                    }
                }
            }

            // Render commit hash + fork/ref pills + subject alongside the mini Bezier graph!
            let tx0 = g_rect.x + g_rect.w + 1;
            let mb_hash = det.merge_base_hash.as_deref();
            for (r, c) in vis_commits.iter().enumerate() {
                let ry = y + r as u16;
                let mut tx = tx0;
                let is_fork = mb_hash == Some(c.hash.as_str()) && det.name != det.base_ref;

                tx += screen.put_str(
                    tx,
                    ry,
                    right_edge.saturating_sub(tx),
                    &format!("{} ", c.short_hash),
                    Style::default().fg(theme.warn).bg(theme.bg_alt),
                );
                if is_fork {
                    tx += screen.put_str(
                        tx,
                        ry,
                        right_edge.saturating_sub(tx),
                        "[fork] ",
                        Style::default().fg(theme.warn).bg(theme.bg_alt).bold(),
                    );
                }
                if !c.refs.is_empty() && right_edge > tx + 10 {
                    let mut ref_labels: Vec<String> = Vec::new();
                    for raw in &c.refs {
                        ref_labels.push(raw.replace("HEAD -> ", "HEAD → "));
                    }
                    let joined = truncate_dotted(&ref_labels.join(", "), 24);
                    tx += screen.put_str(
                        tx,
                        ry,
                        right_edge.saturating_sub(tx),
                        &format!("({joined}) "),
                        Style::default().fg(theme.accent).bg(theme.bg_alt).bold(),
                    );
                }
                screen.put_str(
                    tx,
                    ry,
                    right_edge.saturating_sub(tx),
                    &c.subject,
                    Style::default()
                        .fg(if is_fork { theme.fg } else { theme.fg_muted })
                        .bg(theme.bg_alt),
                );
            }
            y += graph_budget as u16;
            if y < max_y {
                y += 1;
            }
        }

        // 6. Changed files vs base_ref (selectable when focused in Details/Files)
        if y >= max_y {
            return;
        }
        let total_add: usize = det.changed_files.iter().map(|f| f.added).sum();
        let total_del: usize = det.changed_files.iter().map(|f| f.removed).sum();
        let file_noun = if det.changed_files.len() == 1 {
            "file"
        } else {
            "files"
        };
        let mut sx = x0;
        let hdr = if det.name == det.base_ref {
            "▾ Branch Diff".to_string()
        } else {
            format!(
                "▾ {} {file_noun} changed vs {}  ",
                det.changed_files.len(),
                det.base_ref
            )
        };
        sx += screen.put_str(
            sx,
            y,
            right_edge.saturating_sub(sx),
            &hdr,
            Style::default().fg(theme.accent).bg(theme.bg_alt).bold(),
        );
        if !det.changed_files.is_empty() {
            sx += screen.put_str(
                sx,
                y,
                right_edge.saturating_sub(sx),
                &format!("+{total_add} "),
                Style::default().fg(theme.ok).bg(theme.bg_alt),
            );
            screen.put_str(
                sx,
                y,
                right_edge.saturating_sub(sx),
                &format!("-{total_del}"),
                Style::default().fg(theme.error).bg(theme.bg_alt),
            );
        }
        y += 1;

        let avail_files = max_y.saturating_sub(y) as usize;
        self.layout.files_rect = Rect::new(body.x, y, body.w, avail_files as u16);
        if avail_files == 0 {
            return;
        }
        if det.changed_files.is_empty() {
            let msg = if det.name == det.base_ref {
                "Press c on any other branch to compare against this trunk"
            } else if det.is_merged {
                "All commits on this branch are already merged into base"
            } else {
                "No file changes ahead of fork point"
            };
            screen.put_str(
                x0,
                y,
                w,
                msg,
                Style::default().fg(theme.fg_dim).bg(theme.bg_alt),
            );
            return;
        }

        if self.selected_file < self.files_scroll {
            self.files_scroll = self.selected_file;
        } else if self.selected_file >= self.files_scroll + avail_files {
            self.files_scroll = self.selected_file + 1 - avail_files;
        }

        let add_w = det
            .changed_files
            .iter()
            .filter(|f| !f.is_binary)
            .map(|f| f.added.to_string().len() + 1)
            .max()
            .unwrap_or(2);
        let del_w = det
            .changed_files
            .iter()
            .filter(|f| !f.is_binary)
            .map(|f| f.removed.to_string().len() + 1)
            .max()
            .unwrap_or(2);

        for r in 0..avail_files {
            let idx = self.files_scroll + r;
            let Some(f) = det.changed_files.get(idx) else {
                break;
            };
            let ry = y + r as u16;
            let is_sel = self.focus == BranchFocus::Files && idx == self.selected_file;
            let row_bg = if is_sel {
                theme.bg_selected
            } else {
                theme.bg_alt
            };
            screen.fill_rect(Rect::new(body.x, ry, body.w, 1), Style::default().bg(row_bg));

            let st_fg = match f.status {
                'A' => theme.ok,
                'D' => theme.error,
                _ => theme.accent,
            };
            let mut fx = x0;
            fx += screen.put_str(
                fx,
                ry,
                2,
                &format!("{} ", f.status),
                Style::default().fg(st_fg).bg(row_bg).bold(),
            );
            if f.is_binary {
                let b_s = format!("{:<width$}  ", "bin", width = add_w + 1 + del_w);
                fx += screen.put_str(
                    fx,
                    ry,
                    right_edge.saturating_sub(fx),
                    &b_s,
                    Style::default().fg(theme.fg_dim).bg(row_bg),
                );
            } else {
                let a_s = format!("{:>width$} ", format!("+{}", f.added), width = add_w);
                let d_s = format!("{:<width$}  ", format!("-{}", f.removed), width = del_w);
                fx += screen.put_str(
                    fx,
                    ry,
                    right_edge.saturating_sub(fx),
                    &a_s,
                    Style::default().fg(theme.ok).bg(row_bg),
                );
                fx += screen.put_str(
                    fx,
                    ry,
                    right_edge.saturating_sub(fx),
                    &d_s,
                    Style::default().fg(theme.error).bg(row_bg),
                );
            }
            let disp_path = match &f.old_path {
                Some(old) => format!("{old} → {}", f.path),
                None => f.path.clone(),
            };
            screen.put_str(
                fx,
                ry,
                right_edge.saturating_sub(fx),
                &disp_path,
                Style::default()
                    .fg(if is_sel { theme.fg } else { theme.fg_muted })
                    .bg(row_bg),
            );
        }
    }
}

fn truncate_dotted(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    if max_chars == 1 {
        return "…".to_string();
    }
    let mut out: String = s.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}
