//! Full-width Stashes Workspace (`4` / `S`) with a stash table on the left,
//! rich stash metadata + selectable changed-files inspector on the right, and
//! live fuzzy filtering.

use std::collections::HashMap;

use diffbandit_vcs::{Repo, StashDetails, StashInfo};

use crate::fuzzy::fuzzy_matches_fields;
use crate::screen::{Rect, Screen, Style};
use crate::theme::Theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StashFocus {
    Stashes,
    Files,
}

#[derive(Debug, Clone, Default)]
pub struct StashesLayout {
    pub list_box: Rect,
    pub list_body: Rect,
    pub details_box: Rect,
    pub details_body: Rect,
    pub files_rect: Rect,
}

pub struct StashesView {
    pub stashes: Vec<StashInfo>,
    pub visible_indices: Vec<usize>,
    pub filter: String,
    pub selected: usize, // index into `visible_indices`
    pub scroll: usize,
    pub focus: StashFocus,
    pub selected_file: usize,
    pub files_scroll: usize,
    pub details_cache: HashMap<String, StashDetails>,
    pub layout: StashesLayout,
}

impl Default for StashesView {
    fn default() -> Self {
        Self::new()
    }
}

impl StashesView {
    pub fn new() -> Self {
        Self {
            stashes: Vec::new(),
            visible_indices: Vec::new(),
            filter: String::new(),
            selected: 0,
            scroll: 0,
            focus: StashFocus::Stashes,
            selected_file: 0,
            files_scroll: 0,
            details_cache: HashMap::new(),
            layout: StashesLayout::default(),
        }
    }

    pub fn reload(&mut self, repo: &Repo) {
        let prev_ref = self.selected_stash().map(|s| s.reference.clone());
        self.details_cache.clear();
        self.stashes = repo.list_stashes().unwrap_or_default();
        self.rebuild_filter();

        if let Some(prev) = prev_ref {
            if let Some(pos) = self
                .visible_indices
                .iter()
                .position(|&i| self.stashes[i].reference == prev)
            {
                self.selected = pos;
            } else {
                self.selected = self
                    .selected
                    .min(self.visible_indices.len().saturating_sub(1));
            }
        } else {
            self.selected = 0;
        }
        self.selected_file = 0;
        self.files_scroll = 0;
        self.ensure_details(repo);
    }

    pub fn set_filter(&mut self, query: &str, repo: Option<&Repo>) {
        self.filter = query.to_string();
        self.rebuild_filter();
        self.selected = 0;
        self.scroll = 0;
        self.selected_file = 0;
        self.files_scroll = 0;
        if let Some(r) = repo {
            self.ensure_details(r);
        }
    }

    fn rebuild_filter(&mut self) {
        self.visible_indices.clear();
        for (i, st) in self.stashes.iter().enumerate() {
            if fuzzy_matches_fields(
                &self.filter,
                &[&st.reference, &st.branch, &st.short_hash, &st.message],
            ) {
                self.visible_indices.push(i);
            }
        }
    }

    pub fn selected_stash(&self) -> Option<&StashInfo> {
        let &idx = self.visible_indices.get(self.selected)?;
        self.stashes.get(idx)
    }

    pub fn selected_details(&self) -> Option<&StashDetails> {
        let st = self.selected_stash()?;
        self.details_cache.get(&st.reference)
    }

    pub fn selected_file_path(&self) -> Option<String> {
        self.selected_details()
            .and_then(|d| d.files.get(self.selected_file))
            .map(|f| f.path.clone())
    }

    pub fn ensure_details(&mut self, repo: &Repo) {
        let Some(st) = self.selected_stash().cloned() else {
            return;
        };
        if let std::collections::hash_map::Entry::Vacant(e) =
            self.details_cache.entry(st.reference.clone())
        {
            if let Ok(det) = repo.stash_details(&st) {
                e.insert(det);
            }
        }
    }

    pub fn move_selection(&mut self, delta: isize, repo: Option<&Repo>) {
        match self.focus {
            StashFocus::Stashes => {
                if self.visible_indices.is_empty() {
                    return;
                }
                let next = (self.selected as isize + delta)
                    .clamp(0, self.visible_indices.len() as isize - 1) as usize;
                if next != self.selected {
                    self.selected = next;
                    self.selected_file = 0;
                    self.files_scroll = 0;
                    if let Some(r) = repo {
                        self.ensure_details(r);
                    }
                }
            }
            StashFocus::Files => {
                let count = self
                    .selected_details()
                    .map(|d| d.files.len())
                    .unwrap_or(0);
                if count == 0 {
                    return;
                }
                self.selected_file = (self.selected_file as isize + delta)
                    .clamp(0, count as isize - 1) as usize;
            }
        }
    }

    pub fn jump_top(&mut self, repo: Option<&Repo>) {
        match self.focus {
            StashFocus::Stashes => {
                self.selected = 0;
                self.scroll = 0;
                self.selected_file = 0;
                self.files_scroll = 0;
                if let Some(r) = repo {
                    self.ensure_details(r);
                }
            }
            StashFocus::Files => {
                self.selected_file = 0;
                self.files_scroll = 0;
            }
        }
    }

    pub fn jump_bottom(&mut self, repo: Option<&Repo>) {
        match self.focus {
            StashFocus::Stashes => {
                if !self.visible_indices.is_empty() {
                    self.selected = self.visible_indices.len() - 1;
                    self.selected_file = 0;
                    self.files_scroll = 0;
                    if let Some(r) = repo {
                        self.ensure_details(r);
                    }
                }
            }
            StashFocus::Files => {
                if let Some(det) = self.selected_details() {
                    if !det.files.is_empty() {
                        self.selected_file = det.files.len() - 1;
                    }
                }
            }
        }
    }

    pub fn click_at(&mut self, col: u16, row: u16, repo: Option<&Repo>) {
        if self.layout.list_body.contains(col, row) {
            self.focus = StashFocus::Stashes;
            let idx = self.scroll + (row - self.layout.list_body.y) as usize;
            if idx < self.visible_indices.len() && idx != self.selected {
                self.selected = idx;
                self.selected_file = 0;
                self.files_scroll = 0;
                if let Some(r) = repo {
                    self.ensure_details(r);
                }
            }
            return;
        }
        if self.layout.files_rect.contains(col, row) {
            self.focus = StashFocus::Files;
            let idx = self.files_scroll + (row - self.layout.files_rect.y) as usize;
            let count = self
                .selected_details()
                .map(|d| d.files.len())
                .unwrap_or(0);
            if idx < count {
                self.selected_file = idx;
            }
        } else if self.layout.details_box.contains(col, row) {
            self.focus = StashFocus::Files;
        }
    }

    fn compute_layout(&mut self, area: Rect) {
        let (list_box, details_box) = if area.w >= 96 {
            let list_w = ((area.w as usize) * 54 / 100).max(46) as u16;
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
        let details_body = Rect::new(
            details_box.x + 1,
            details_box.y + 1,
            details_box.w.saturating_sub(2),
            details_box.h.saturating_sub(2),
        );

        self.layout = StashesLayout {
            list_box,
            list_body,
            details_box,
            details_body,
            files_rect: Rect::default(),
        };
    }

    pub fn render(&mut self, screen: &mut Screen, area: Rect, theme: &Theme) {
        self.compute_layout(area);
        let list_box = self.layout.list_box;
        let det_box = self.layout.details_box;
        screen.fill_rect(list_box, Style::default().bg(theme.bg));
        screen.fill_rect(det_box, Style::default().bg(theme.bg_alt));

        let list_title = if self.filter.trim().is_empty() {
            format!("Stashes ({})", self.stashes.len())
        } else {
            format!(
                "Stashes ({}/{}) [/{}]",
                self.visible_indices.len(),
                self.stashes.len(),
                self.filter.trim()
            )
        };
        screen.draw_box(
            list_box,
            &list_title,
            Style::default()
                .fg(if self.focus == StashFocus::Stashes {
                    theme.border_focused
                } else {
                    theme.border
                })
                .bg(theme.bg),
            Style::default()
                .fg(if self.focus == StashFocus::Stashes {
                    theme.accent
                } else {
                    theme.fg_muted
                })
                .bg(theme.bg)
                .bold(),
        );

        let det_title = self
            .selected_stash()
            .map(|s| format!("Stash {}", s.reference))
            .unwrap_or_else(|| "Stash Details".to_string());
        screen.draw_box(
            det_box,
            &det_title,
            Style::default()
                .fg(if self.focus == StashFocus::Files {
                    theme.border_focused
                } else {
                    theme.border
                })
                .bg(theme.bg_alt),
            Style::default()
                .fg(if self.focus == StashFocus::Files {
                    theme.accent
                } else {
                    theme.fg_muted
                })
                .bg(theme.bg_alt)
                .bold(),
        );

        self.render_list(screen, theme);
        self.render_details(screen, theme);
    }

    fn render_list(&mut self, screen: &mut Screen, theme: &Theme) {
        let body = self.layout.list_body;
        let vis_rows = body.h as usize;
        if vis_rows == 0 || body.w == 0 {
            return;
        }
        if self.stashes.is_empty() {
            screen.put_str(
                body.x + 1,
                body.y + 1,
                body.w.saturating_sub(2),
                "No stashes — press n or Z to stash working-tree changes",
                Style::default().fg(theme.fg_muted).bg(theme.bg),
            );
            return;
        }
        if self.visible_indices.is_empty() {
            screen.put_str(
                body.x + 1,
                body.y + 1,
                body.w.saturating_sub(2),
                &format!("No stashes matching '/{}' (Esc to clear)", self.filter.trim()),
                Style::default().fg(theme.warn).bg(theme.bg),
            );
            return;
        }

        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + vis_rows {
            self.scroll = self.selected + 1 - vis_rows;
        }

        let ref_w = self
            .visible_indices
            .iter()
            .map(|&i| self.stashes[i].reference.len())
            .max()
            .unwrap_or(9)
            .clamp(9, 12);
        let age_w = self
            .visible_indices
            .iter()
            .map(|&i| self.stashes[i].age.len())
            .max()
            .unwrap_or(3)
            .clamp(3, 5);
        let right_edge = body.x + body.w;

        for r in 0..vis_rows {
            let idx = self.scroll + r;
            let Some(&st_idx) = self.visible_indices.get(idx) else {
                break;
            };
            let st = &self.stashes[st_idx];
            let y = body.y + r as u16;
            let is_sel = idx == self.selected;
            let row_bg = if is_sel { theme.bg_selected } else { theme.bg };
            screen.fill_rect(Rect::new(body.x, y, body.w, 1), Style::default().bg(row_bg));

            let mut x = body.x + 1;
            // Reference (stash@{0})
            x += screen.put_str(
                x,
                y,
                right_edge.saturating_sub(x),
                &format!("{:<width$}  ", st.reference, width = ref_w),
                Style::default().fg(theme.warn).bg(row_bg).bold(),
            );
            // Compact age
            if !st.age.is_empty() && right_edge > x + 6 {
                x += screen.put_str(
                    x,
                    y,
                    right_edge.saturating_sub(x),
                    &format!("{:>width$}  ", st.age, width = age_w),
                    Style::default().fg(theme.fg_muted).bg(row_bg),
                );
            }
            // Branch pill
            if !st.branch.is_empty() && right_edge > x + 12 {
                let br_disp = truncate_dotted(&st.branch, 18);
                x += screen.put_str(
                    x,
                    y,
                    right_edge.saturating_sub(x),
                    &format!("({br_disp}) "),
                    Style::default().fg(theme.accent).bg(row_bg).bold(),
                );
            }
            // Short hash
            if right_edge > x + 10 {
                x += screen.put_str(
                    x,
                    y,
                    right_edge.saturating_sub(x),
                    &format!("{}  ", st.short_hash),
                    Style::default().fg(theme.fg_dim).bg(row_bg),
                );
            }
            // Message
            screen.put_str(
                x,
                y,
                right_edge.saturating_sub(x),
                &st.message,
                Style::default()
                    .fg(if is_sel { theme.fg } else { theme.fg_muted })
                    .bg(row_bg),
            );
        }
    }

    fn render_details(&mut self, screen: &mut Screen, theme: &Theme) {
        let body = self.layout.details_body;
        if body.w < 10 || body.h < 4 {
            return;
        }
        let Some(det) = self.selected_details().cloned() else {
            screen.put_str(
                body.x + 1,
                body.y + 1,
                body.w.saturating_sub(2),
                "No stash selected",
                Style::default().fg(theme.fg_muted).bg(theme.bg_alt),
            );
            return;
        };

        let x0 = body.x + 1;
        let w = body.w.saturating_sub(2);
        let right_edge = x0 + w;
        let max_y = body.y + body.h;
        let mut y = body.y;

        // Reference + hash
        if y < max_y {
            let mut hx = x0;
            hx += screen.put_str(
                hx,
                y,
                right_edge.saturating_sub(hx),
                &det.reference,
                Style::default().fg(theme.warn).bg(theme.bg_alt).bold(),
            );
            screen.put_str(
                hx,
                y,
                right_edge.saturating_sub(hx),
                &format!("  {}", det.short_hash),
                Style::default().fg(theme.fg_dim).bg(theme.bg_alt),
            );
            y += 1;
        }

        let mut draw_field = |label: &str, value: &str, val_fg: diffbandit_gfx::Rgb, y: &mut u16| {
            if *y >= max_y || value.is_empty() {
                return;
            }
            let lbl = format!("{label:<8}");
            let lw = screen.put_str(
                x0,
                *y,
                w,
                &lbl,
                Style::default().fg(theme.fg_muted).bg(theme.bg_alt),
            );
            screen.put_str(
                x0 + lw,
                *y,
                w.saturating_sub(lw),
                value,
                Style::default().fg(val_fg).bg(theme.bg_alt),
            );
            *y += 1;
        };

        draw_field("Branch", &det.branch, theme.accent, &mut y);
        if !det.parent_short.is_empty() {
            let base = format!("{}  {}", det.parent_short, det.parent_subject);
            draw_field("Base", &base, theme.fg, &mut y);
        }
        draw_field("Author", &det.author, theme.fg, &mut y);
        draw_field("Date", &det.date, theme.fg_muted, &mut y);

        // Blank + message
        y += 1;
        if y < max_y {
            screen.put_str(
                x0,
                y,
                w,
                &det.message,
                Style::default().fg(theme.accent).bg(theme.bg_alt).bold(),
            );
            y += 2;
        }

        if y >= max_y {
            return;
        }

        let total_add: usize = det.files.iter().map(|f| f.added).sum();
        let total_del: usize = det.files.iter().map(|f| f.removed).sum();
        let noun = if det.files.len() == 1 { "file" } else { "files" };
        let mut sx = x0;
        sx += screen.put_str(
            sx,
            y,
            right_edge.saturating_sub(sx),
            &format!("▾ {} {noun} stashed  ", det.files.len()),
            Style::default().fg(theme.accent).bg(theme.bg_alt).bold(),
        );
        if !det.files.is_empty() {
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

        let avail = max_y.saturating_sub(y) as usize;
        self.layout.files_rect = Rect::new(body.x, y, body.w, avail as u16);
        if avail == 0 || det.files.is_empty() {
            return;
        }
        if self.selected_file < self.files_scroll {
            self.files_scroll = self.selected_file;
        } else if self.selected_file >= self.files_scroll + avail {
            self.files_scroll = self.selected_file + 1 - avail;
        }

        let add_w = det
            .files
            .iter()
            .filter(|f| !f.is_binary)
            .map(|f| f.added.to_string().len() + 1)
            .max()
            .unwrap_or(2);
        let del_w = det
            .files
            .iter()
            .filter(|f| !f.is_binary)
            .map(|f| f.removed.to_string().len() + 1)
            .max()
            .unwrap_or(2);

        for r in 0..avail {
            let idx = self.files_scroll + r;
            let Some(f) = det.files.get(idx) else { break };
            let ry = y + r as u16;
            let is_sel = self.focus == StashFocus::Files && idx == self.selected_file;
            let row_bg = if is_sel {
                theme.bg_selected
            } else {
                theme.bg_alt
            };
            screen.fill_rect(Rect::new(body.x, ry, body.w, 1), Style::default().bg(row_bg));

            let st_fg = match f.status {
                'A' | '?' => theme.ok,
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
