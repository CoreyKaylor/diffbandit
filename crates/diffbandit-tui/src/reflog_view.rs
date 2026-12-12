//! Full-width Git Reflog Time Machine (`O` / `diffbandit reflog`).
//!
//! Shows the `git reflog` timeline on the left with color-coded action badges
//! (`[REBASE  ]`, `[RESET   ]`, `[AMEND   ]`, `[COMMIT  ]`, `[CHECKOUT]`, etc.)
//! and a live Snapshot & Delta-vs-HEAD inspector on the right so users can
//! safely inspect lost changes (`Enter`), create a rescue branch (`b`),
//! cherry-pick a lost commit (`y`), or time-travel reset (`r` / `X`).

use std::collections::HashMap;

use diffbandit_vcs::{ReflogActionKind, ReflogDetails, ReflogEntry, Repo};

use crate::fuzzy::fuzzy_matches_fields;
use crate::screen::{Rect, Screen, Style};
use crate::theme::Theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReflogFocus {
    Timeline,
    Files,
}

#[derive(Debug, Clone, Default)]
pub struct ReflogLayout {
    pub list_box: Rect,
    pub list_body: Rect,
    pub details_box: Rect,
    pub details_body: Rect,
}

pub struct ReflogView {
    pub entries: Vec<ReflogEntry>,
    pub visible_indices: Vec<usize>,
    pub filter: String,
    pub selected: usize,
    pub scroll: usize,
    pub focus: ReflogFocus,
    pub selected_file: usize,
    pub details_cache: HashMap<String, ReflogDetails>,
    pub layout: ReflogLayout,
}

impl Default for ReflogView {
    fn default() -> Self {
        Self::new()
    }
}

impl ReflogView {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            visible_indices: Vec::new(),
            filter: String::new(),
            selected: 0,
            scroll: 0,
            focus: ReflogFocus::Timeline,
            selected_file: 0,
            details_cache: HashMap::new(),
            layout: ReflogLayout::default(),
        }
    }

    pub fn reload(&mut self, repo: &Repo) {
        let prev_sel = self.selected_entry().map(|e| e.selector.clone());
        self.details_cache.clear();
        self.entries = repo.list_reflog(250).unwrap_or_default();
        self.rebuild_filter();

        if let Some(prev) = prev_sel {
            if let Some(pos) = self
                .visible_indices
                .iter()
                .position(|&i| self.entries[i].selector == prev)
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
        self.ensure_details(repo);
    }

    pub fn set_filter(&mut self, query: &str, repo: Option<&Repo>) {
        self.filter = query.to_string();
        self.rebuild_filter();
        self.selected = 0;
        self.scroll = 0;
        self.selected_file = 0;
        if let Some(r) = repo {
            self.ensure_details(r);
        }
    }

    fn rebuild_filter(&mut self) {
        self.visible_indices.clear();
        for (i, e) in self.entries.iter().enumerate() {
            if fuzzy_matches_fields(
                &self.filter,
                &[
                    &e.selector,
                    &e.short_hash,
                    e.action_kind.pill(),
                    &e.action_text,
                    &e.subject,
                ],
            ) {
                self.visible_indices.push(i);
            }
        }
    }

    pub fn is_filtered(&self) -> bool {
        !self.filter.trim().is_empty()
    }

    pub fn selected_entry(&self) -> Option<&ReflogEntry> {
        let &idx = self.visible_indices.get(self.selected)?;
        self.entries.get(idx)
    }

    pub fn selected_details(&self) -> Option<&ReflogDetails> {
        let e = self.selected_entry()?;
        self.details_cache.get(&e.selector)
    }

    pub fn selected_delta_file_path(&self) -> Option<String> {
        self.selected_details()
            .and_then(|d| d.delta_vs_head.get(self.selected_file))
            .map(|f| f.path.clone())
    }

    pub fn ensure_details(&mut self, repo: &Repo) {
        let Some(entry) = self.selected_entry().cloned() else {
            return;
        };
        if let std::collections::hash_map::Entry::Vacant(e) =
            self.details_cache.entry(entry.selector.clone())
        {
            if let Ok(det) = repo.reflog_details(&entry) {
                e.insert(det);
            }
        }
    }

    pub fn move_selection(&mut self, delta: isize, repo: Option<&Repo>) {
        match self.focus {
            ReflogFocus::Timeline => {
                if self.visible_indices.is_empty() {
                    return;
                }
                let next = (self.selected as isize + delta)
                    .clamp(0, self.visible_indices.len() as isize - 1) as usize;
                if next != self.selected {
                    self.selected = next;
                    self.selected_file = 0;
                    if let Some(r) = repo {
                        self.ensure_details(r);
                    }
                }
            }
            ReflogFocus::Files => {
                let count = self
                    .selected_details()
                    .map(|d| d.delta_vs_head.len())
                    .unwrap_or(0);
                if count == 0 {
                    return;
                }
                self.selected_file =
                    (self.selected_file as isize + delta).clamp(0, count as isize - 1) as usize;
            }
        }
    }

    pub fn jump_top(&mut self, repo: Option<&Repo>) {
        match self.focus {
            ReflogFocus::Timeline => {
                self.selected = 0;
                self.scroll = 0;
                self.selected_file = 0;
                if let Some(r) = repo {
                    self.ensure_details(r);
                }
            }
            ReflogFocus::Files => self.selected_file = 0,
        }
    }

    pub fn jump_bottom(&mut self, repo: Option<&Repo>) {
        match self.focus {
            ReflogFocus::Timeline => {
                if !self.visible_indices.is_empty() {
                    self.selected = self.visible_indices.len() - 1;
                    self.selected_file = 0;
                    if let Some(r) = repo {
                        self.ensure_details(r);
                    }
                }
            }
            ReflogFocus::Files => {
                if let Some(det) = self.selected_details() {
                    if !det.delta_vs_head.is_empty() {
                        self.selected_file = det.delta_vs_head.len() - 1;
                    }
                }
            }
        }
    }

    pub fn compute_layout(&mut self, area: Rect) {
        if area.w >= 96 {
            let list_w = ((area.w as usize) * 56 / 100).max(52) as u16;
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
                "Reflog Time Machine ({}/{}) [/{}]",
                self.visible_indices.len(),
                self.entries.len(),
                self.filter.trim()
            )
        } else {
            format!("Reflog Time Machine ({}) — Git Safety Net", self.entries.len())
        };
        screen.draw_box(
            list_box,
            &list_title,
            Style::default()
                .fg(if self.focus == ReflogFocus::Timeline {
                    theme.border_focused
                } else {
                    theme.border
                })
                .bg(theme.bg),
            Style::default()
                .fg(if self.focus == ReflogFocus::Timeline {
                    theme.accent
                } else {
                    theme.fg_muted
                })
                .bg(theme.bg)
                .bold(),
        );

        let det_title = self
            .selected_entry()
            .map(|e| format!("Snapshot {} · {} & Delta vs HEAD", e.selector, e.short_hash))
            .unwrap_or_else(|| "Snapshot Inspector".to_string());
        screen.draw_box(
            det_box,
            &det_title,
            Style::default()
                .fg(if self.focus == ReflogFocus::Files {
                    theme.border_focused
                } else {
                    theme.border
                })
                .bg(theme.bg_alt),
            Style::default()
                .fg(if self.focus == ReflogFocus::Files {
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
                format!("No reflog entries matching '/{}' (Esc to clear)", self.filter.trim())
            } else {
                "No reflog entries found".to_string()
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

        for (r, &e_idx) in self.visible_indices[self.scroll..end].iter().enumerate() {
            let Some(e) = self.entries.get(e_idx) else {
                continue;
            };
            let y = body.y + r as u16;
            let is_sel = self.scroll + r == self.selected;
            let row_bg = if is_sel { theme.bg_selected } else { theme.bg };
            screen.fill_rect(Rect::new(body.x, y, body.w, 1), Style::default().bg(row_bg));

            let mut x = body.x;
            let marker = if e.is_current { " @ " } else { " ○ " };
            let marker_fg = if e.is_current { theme.ok } else { theme.fg_dim };
            x += screen.put_str(
                x,
                y,
                right_edge.saturating_sub(x),
                marker,
                Style::default().fg(marker_fg).bg(row_bg).bold(),
            );

            let pill_fg = match e.action_kind {
                ReflogActionKind::Reset => theme.error,
                ReflogActionKind::Rebase => theme.accent_alt,
                ReflogActionKind::Amend | ReflogActionKind::Revert => theme.warn,
                ReflogActionKind::Commit | ReflogActionKind::CherryPick => theme.ok,
                ReflogActionKind::Checkout | ReflogActionKind::Merge | ReflogActionKind::Pull => {
                    theme.accent
                }
                ReflogActionKind::Other => theme.fg_muted,
            };
            let pill_s = format!("{} ", e.action_kind.pill());
            x += screen.put_str(
                x,
                y,
                right_edge.saturating_sub(x),
                &pill_s,
                Style::default().fg(pill_fg).bg(row_bg).bold(),
            );

            let sel_s = format!("{:<9} ", e.selector);
            x += screen.put_str(
                x,
                y,
                right_edge.saturating_sub(x),
                &sel_s,
                Style::default().fg(theme.fg_muted).bg(row_bg),
            );

            let hash_s = format!("{:<8} ", e.short_hash);
            x += screen.put_str(
                x,
                y,
                right_edge.saturating_sub(x),
                &hash_s,
                Style::default().fg(theme.warn).bg(row_bg),
            );

            let age_s = format!("{:>4}  ", e.age);
            x += screen.put_str(
                x,
                y,
                right_edge.saturating_sub(x),
                &age_s,
                Style::default().fg(theme.fg_dim).bg(row_bg),
            );

            let desc_st = if is_sel {
                Style::default().fg(theme.fg).bg(row_bg).bold()
            } else {
                Style::default().fg(theme.fg).bg(row_bg)
            };
            screen.put_str(x, y, right_edge.saturating_sub(x), &e.action_text, desc_st);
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
                "Select a reflog snapshot to inspect its delta against HEAD",
                Style::default().fg(theme.fg_muted).bg(theme.bg_alt),
            );
            return;
        };

        let x0 = body.x + 1;
        let w = body.w.saturating_sub(2);
        let mut y = body.y;
        let max_y = body.y + body.h;

        if y < max_y {
            let hdr = format!("{}  ·  {}", det.selector, det.hash);
            screen.put_str(
                x0,
                y,
                w,
                &hdr,
                Style::default().fg(theme.warn).bg(theme.bg_alt).bold(),
            );
            y += 1;
        }
        if y < max_y {
            let act = format!("Event   {}", det.action_text);
            screen.put_str(
                x0,
                y,
                w,
                &act,
                Style::default().fg(theme.accent_alt).bg(theme.bg_alt),
            );
            y += 1;
        }
        if y < max_y {
            let meta = format!("Author  {}  ·  {}", det.author, det.date);
            screen.put_str(
                x0,
                y,
                w,
                &meta,
                Style::default().fg(theme.fg_muted).bg(theme.bg_alt),
            );
            y += 1;
        }
        if y < max_y {
            let subj = format!("Commit  {}", det.subject);
            screen.put_str(
                x0,
                y,
                w,
                &subj,
                Style::default().fg(theme.fg).bg(theme.bg_alt).bold(),
            );
            y += 2;
        }

        // Section 1: Live delta vs current HEAD
        if y < max_y {
            if det.is_same_as_head {
                screen.put_str(
                    x0,
                    y,
                    w,
                    "✓ Identical to current HEAD (no changes to recover)",
                    Style::default().fg(theme.ok).bg(theme.bg_alt).bold(),
                );
                y += 2;
            } else {
                let add: usize = det.delta_vs_head.iter().map(|f| f.added).sum();
                let del: usize = det.delta_vs_head.iter().map(|f| f.removed).sum();
                let n = det.delta_vs_head.len();
                let hdr = format!(
                    "▾ Delta vs current HEAD ({n} {}  +{add} -{del})  [Enter to diff]",
                    if n == 1 { "file" } else { "files" }
                );
                screen.put_str(
                    x0,
                    y,
                    w,
                    &hdr,
                    Style::default().fg(theme.accent).bg(theme.bg_alt).bold(),
                );
                y += 1;

                let max_delta = (max_y.saturating_sub(y) as usize).saturating_sub(4).max(3);
                for (i, f) in det.delta_vs_head.iter().take(max_delta).enumerate() {
                    if y >= max_y {
                        break;
                    }
                    let is_sel = self.focus == ReflogFocus::Files && i == self.selected_file;
                    let row_bg = if is_sel {
                        theme.bg_selected
                    } else {
                        theme.bg_alt
                    };
                    screen.fill_rect(Rect::new(body.x, y, body.w, 1), Style::default().bg(row_bg));
                    let st_fg = match f.status {
                        'A' => theme.ok,
                        'D' => theme.error,
                        _ => theme.accent,
                    };
                    let mut x = x0 + 1;
                    let re = x0 + w;
                    x += screen.put_str(
                        x,
                        y,
                        re.saturating_sub(x),
                        &format!("{} ", f.status),
                        Style::default().fg(st_fg).bg(row_bg).bold(),
                    );
                    if !f.is_binary {
                        x += screen.put_str(
                            x,
                            y,
                            re.saturating_sub(x),
                            &format!("+{} ", f.added),
                            Style::default().fg(theme.ok).bg(row_bg),
                        );
                        x += screen.put_str(
                            x,
                            y,
                            re.saturating_sub(x),
                            &format!("-{}  ", f.removed),
                            Style::default().fg(theme.error).bg(row_bg),
                        );
                    } else {
                        x += screen.put_str(
                            x,
                            y,
                            re.saturating_sub(x),
                            "bin  ",
                            Style::default().fg(theme.fg_dim).bg(row_bg),
                        );
                    }
                    screen.put_str(
                        x,
                        y,
                        re.saturating_sub(x),
                        &f.path,
                        Style::default().fg(theme.fg).bg(row_bg),
                    );
                    y += 1;
                }
                y += 1;
            }
        }

        // Section 2: Files changed by this commit itself
        if y < max_y && !det.commit_files.is_empty() {
            let hdr = format!(
                "▾ Snapshot commit {} touched ({} {})",
                det.short_hash,
                det.commit_files.len(),
                if det.commit_files.len() == 1 {
                    "file"
                } else {
                    "files"
                }
            );
            screen.put_str(
                x0,
                y,
                w,
                &hdr,
                Style::default().fg(theme.fg_muted).bg(theme.bg_alt).bold(),
            );
            y += 1;
            for f in &det.commit_files {
                if y >= max_y {
                    break;
                }
                let line = format!("  {} +{} -{}  {}", f.status, f.added, f.removed, f.path);
                screen.put_str(
                    x0,
                    y,
                    w,
                    &line,
                    Style::default().fg(theme.fg_dim).bg(theme.bg_alt),
                );
                y += 1;
            }
        }
    }
}
