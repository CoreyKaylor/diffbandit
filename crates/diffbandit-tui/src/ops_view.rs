//! Full-width Jujutsu Operation Log (`4:Ops`) workspace — atomic repo time machine.
//!
//! Displays `jj op log` on the left (with live `/` fuzzy filtering) and the
//! full `jj op show <op-id>` inspector on the right, paired with instant `u`
//! (`jj undo`) and `Enter` / `R` (`jj op restore <op-id>`).

use std::collections::HashMap;

use diffbandit_vcs::{OpLogDetails, OpLogEntry, Repo};

use crate::fuzzy::fuzzy_matches_fields;
use crate::screen::{Rect, Screen, Style};
use crate::theme::Theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpsFocus {
    Ops,
    Details,
}

#[derive(Debug, Clone, Default)]
pub struct OpsLayout {
    pub list_box: Rect,
    pub list_body: Rect,
    pub details_box: Rect,
    pub details_body: Rect,
}

pub struct OpsView {
    pub ops: Vec<OpLogEntry>,
    pub visible_indices: Vec<usize>,
    pub filter: String,
    pub selected: usize, // index into `visible_indices`
    pub scroll: usize,
    pub focus: OpsFocus,
    pub details_scroll: usize,
    pub details_cache: HashMap<String, OpLogDetails>,
    pub layout: OpsLayout,
}

impl Default for OpsView {
    fn default() -> Self {
        Self::new()
    }
}

impl OpsView {
    pub fn new() -> Self {
        Self {
            ops: Vec::new(),
            visible_indices: Vec::new(),
            filter: String::new(),
            selected: 0,
            scroll: 0,
            focus: OpsFocus::Ops,
            details_scroll: 0,
            details_cache: HashMap::new(),
            layout: OpsLayout::default(),
        }
    }

    pub fn reload(&mut self, repo: &Repo) {
        let prev_id = self.selected_op().map(|o| o.id.clone());
        self.details_cache.clear();
        self.ops = repo.jj_list_ops(200).unwrap_or_default();
        self.rebuild_filter();

        if let Some(prev) = prev_id {
            if let Some(pos) = self
                .visible_indices
                .iter()
                .position(|&i| self.ops[i].id == prev)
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
        self.details_scroll = 0;
        self.ensure_details(repo);
    }

    pub fn set_filter(&mut self, query: &str, repo: Option<&Repo>) {
        self.filter = query.to_string();
        self.rebuild_filter();
        self.selected = 0;
        self.scroll = 0;
        self.details_scroll = 0;
        if let Some(r) = repo {
            self.ensure_details(r);
        }
    }

    fn rebuild_filter(&mut self) {
        self.visible_indices.clear();
        for (i, op) in self.ops.iter().enumerate() {
            if fuzzy_matches_fields(&self.filter, &[&op.short_id, &op.user, &op.description]) {
                self.visible_indices.push(i);
            }
        }
    }

    pub fn is_filtered(&self) -> bool {
        !self.filter.trim().is_empty()
    }

    pub fn selected_op(&self) -> Option<&OpLogEntry> {
        let &idx = self.visible_indices.get(self.selected)?;
        self.ops.get(idx)
    }

    pub fn selected_details(&self) -> Option<&OpLogDetails> {
        let op = self.selected_op()?;
        self.details_cache.get(&op.id)
    }

    pub fn ensure_details(&mut self, repo: &Repo) {
        let Some(id) = self.selected_op().map(|o| o.id.clone()) else {
            return;
        };
        if let std::collections::hash_map::Entry::Vacant(e) = self.details_cache.entry(id) {
            if let Ok(det) = repo.jj_op_details(e.key()) {
                e.insert(det);
            }
        }
    }

    pub fn move_selection(&mut self, delta: isize, repo: Option<&Repo>) {
        match self.focus {
            OpsFocus::Ops => {
                if self.visible_indices.is_empty() {
                    return;
                }
                let next = (self.selected as isize + delta)
                    .clamp(0, self.visible_indices.len() as isize - 1) as usize;
                if next != self.selected {
                    self.selected = next;
                    self.details_scroll = 0;
                    if let Some(r) = repo {
                        self.ensure_details(r);
                    }
                }
            }
            OpsFocus::Details => {
                let total = self.selected_details().map(|d| d.lines.len()).unwrap_or(0);
                let max_scroll = total.saturating_sub(self.layout.details_body.h.max(1) as usize);
                self.details_scroll =
                    (self.details_scroll as isize + delta).clamp(0, max_scroll as isize) as usize;
            }
        }
    }

    pub fn jump_top(&mut self, repo: Option<&Repo>) {
        match self.focus {
            OpsFocus::Ops => {
                self.selected = 0;
                self.scroll = 0;
                self.details_scroll = 0;
                if let Some(r) = repo {
                    self.ensure_details(r);
                }
            }
            OpsFocus::Details => {
                self.details_scroll = 0;
            }
        }
    }

    pub fn jump_bottom(&mut self, repo: Option<&Repo>) {
        match self.focus {
            OpsFocus::Ops => {
                if !self.visible_indices.is_empty() {
                    self.selected = self.visible_indices.len() - 1;
                    self.details_scroll = 0;
                    if let Some(r) = repo {
                        self.ensure_details(r);
                    }
                }
            }
            OpsFocus::Details => {
                let total = self.selected_details().map(|d| d.lines.len()).unwrap_or(0);
                self.details_scroll =
                    total.saturating_sub(self.layout.details_body.h.max(1) as usize);
            }
        }
    }

    pub fn compute_layout(&mut self, area: Rect) {
        if area.w >= 96 {
            let list_w = ((area.w as usize) * 52 / 100).max(46) as u16;
            let det_w = area.w.saturating_sub(list_w);
            self.layout.list_box = Rect::new(area.x, area.y, list_w, area.h);
            self.layout.details_box = Rect::new(area.x + list_w, area.y, det_w, area.h);
        } else {
            let list_h = (area.h * 55 / 100).max(8);
            let det_h = area.h.saturating_sub(list_h);
            self.layout.list_box = Rect::new(area.x, area.y, area.w, list_h);
            self.layout.details_box = Rect::new(area.x, area.y + list_h, area.w, det_h);
        }
        self.layout.list_body = Rect::new(
            self.layout.list_box.x + 1,
            self.layout.list_box.y + 1,
            self.layout.list_box.w.saturating_sub(2),
            self.layout.list_box.h.saturating_sub(2),
        );
        self.layout.details_body = Rect::new(
            self.layout.details_box.x + 1,
            self.layout.details_box.y + 1,
            self.layout.details_box.w.saturating_sub(2),
            self.layout.details_box.h.saturating_sub(2),
        );
    }

    pub fn render(&mut self, screen: &mut Screen, area: Rect, theme: &Theme) {
        self.compute_layout(area);
        let list_box = self.layout.list_box;
        let det_box = self.layout.details_box;
        screen.fill_rect(list_box, Style::default().bg(theme.bg));
        screen.fill_rect(det_box, Style::default().bg(theme.bg_alt));

        let list_title = if self.is_filtered() {
            format!(
                "Operation Log ({}/{}) [/{}]",
                self.visible_indices.len(),
                self.ops.len(),
                self.filter.trim()
            )
        } else {
            format!("Operation Log ({}) — jj Time Machine", self.ops.len())
        };
        screen.draw_box(
            list_box,
            &list_title,
            Style::default()
                .fg(if self.focus == OpsFocus::Ops {
                    theme.border_focused
                } else {
                    theme.border
                })
                .bg(theme.bg),
            Style::default()
                .fg(if self.focus == OpsFocus::Ops {
                    theme.accent
                } else {
                    theme.fg_muted
                })
                .bg(theme.bg)
                .bold(),
        );

        let det_title = self
            .selected_op()
            .map(|o| {
                if o.is_current {
                    format!("Operation {} (@ current)", o.short_id)
                } else {
                    format!("Operation {}", o.short_id)
                }
            })
            .unwrap_or_else(|| "Operation Details".to_string());
        screen.draw_box(
            det_box,
            &det_title,
            Style::default()
                .fg(if self.focus == OpsFocus::Details {
                    theme.border_focused
                } else {
                    theme.border
                })
                .bg(theme.bg_alt),
            Style::default()
                .fg(if self.focus == OpsFocus::Details {
                    theme.accent
                } else {
                    theme.fg_muted
                })
                .bg(theme.bg_alt)
                .bold(),
        );

        let body = self.layout.list_body;
        let vis_rows = body.h as usize;
        if vis_rows == 0 {
            return;
        }

        if self.visible_indices.is_empty() {
            let msg = if self.is_filtered() {
                format!("No operations matching '/{}' (Esc to clear)", self.filter.trim())
            } else {
                "No jj operations found".to_string()
            };
            screen.put_str(
                body.x + 1,
                body.y + 1,
                body.w.saturating_sub(2),
                &msg,
                Style::default().fg(theme.fg_muted).bg(theme.bg),
            );
            self.render_details(screen, theme);
            return;
        }

        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + vis_rows {
            self.scroll = self.selected + 1 - vis_rows;
        }

        let end = (self.scroll + vis_rows).min(self.visible_indices.len());
        let right_edge = body.x + body.w;

        for (r, &op_idx) in self.visible_indices[self.scroll..end].iter().enumerate() {
            let Some(op) = self.ops.get(op_idx) else {
                continue;
            };
            let y = body.y + r as u16;
            let is_sel = self.scroll + r == self.selected;
            let row_bg = if is_sel { theme.bg_selected } else { theme.bg };
            screen.fill_rect(Rect::new(body.x, y, body.w, 1), Style::default().bg(row_bg));

            let mut x = body.x;
            let marker = if op.is_current { " @ " } else { " ○ " };
            let marker_fg = if op.is_current { theme.ok } else { theme.fg_dim };
            x += screen.put_str(
                x,
                y,
                right_edge.saturating_sub(x),
                marker,
                Style::default().fg(marker_fg).bg(row_bg).bold(),
            );

            let id_s = format!("{:<12} ", op.short_id);
            x += screen.put_str(
                x,
                y,
                right_edge.saturating_sub(x),
                &id_s,
                Style::default().fg(theme.accent).bg(row_bg),
            );

            let age_s = format!("{:>4}  ", op.age);
            x += screen.put_str(
                x,
                y,
                right_edge.saturating_sub(x),
                &age_s,
                Style::default().fg(theme.fg_muted).bg(row_bg),
            );

            let desc_st = if is_sel {
                Style::default().fg(theme.fg).bg(row_bg).bold()
            } else {
                Style::default().fg(theme.fg).bg(row_bg)
            };
            screen.put_str(x, y, right_edge.saturating_sub(x), &op.description, desc_st);
        }

        self.render_details(screen, theme);
    }

    fn render_details(&mut self, screen: &mut Screen, theme: &Theme) {
        let body = self.layout.details_body;
        if body.w == 0 || body.h == 0 {
            return;
        }
        let Some(det) = self.selected_details().cloned() else {
            screen.put_str(
                body.x + 1,
                body.y + 1,
                body.w.saturating_sub(2),
                "Select an operation to inspect its exact changes",
                Style::default().fg(theme.fg_muted).bg(theme.bg_alt),
            );
            return;
        };

        let x0 = body.x + 1;
        let w = body.w.saturating_sub(2);
        let vis = body.h as usize;

        for (i, line) in det
            .lines
            .iter()
            .skip(self.details_scroll)
            .take(vis)
            .enumerate()
        {
            let y = body.y + i as u16;
            let trimmed = line.trim_start();
            let style = if i + self.details_scroll == 0 {
                Style::default().fg(theme.warn).bg(theme.bg_alt).bold()
            } else if trimmed.starts_with("+ ") {
                Style::default().fg(theme.ok).bg(theme.bg_alt)
            } else if trimmed.starts_with("- ") {
                Style::default().fg(theme.error).bg(theme.bg_alt)
            } else if trimmed.starts_with("Changed ") || trimmed.starts_with("args:") {
                Style::default().fg(theme.accent).bg(theme.bg_alt).bold()
            } else {
                Style::default().fg(theme.fg).bg(theme.bg_alt)
            };
            screen.put_str(x0, y, w, line, style);
        }
    }
}
