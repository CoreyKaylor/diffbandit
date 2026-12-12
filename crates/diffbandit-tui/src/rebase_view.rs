//! Full-width Visual Interactive Rebase Planner: an IDE-style two-pane
//! workbench for planning `git rebase -i` safely before mutating Git history.
//!
//! Left pane: editable commit plan (oldest -> newest) with color-coded action
//! pills (`[pick  ]`, `[reword]`, `[squash]`, `[fixup ]`, `[drop  ]`), visual
//! `╰─▲` fold connectors for squash/fixup, live guardrails, and autostash /
//! reflog safety bar.
//!
//! Right pane: live "Resulting History" (`Before -> After`) preview plus full
//! metadata and changed-files inspector for the selected commit.

use std::collections::HashMap;

use diffbandit_vcs::{
    compute_rebase_preview, CommitDetails, RebaseAction, RebasePlanItem, RebasePreviewCounts, Repo,
};

use crate::screen::{Rect, Screen, Style};
use crate::theme::Theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RebaseFocus {
    Plan,
    Inspector,
}

#[derive(Debug, Clone, Default)]
pub struct RebaseLayout {
    pub plan_box: Rect,
    pub plan_body: Rect,
    pub plan_rows_rect: Rect,
    pub inspector_box: Rect,
    pub inspector_body: Rect,
}

pub struct RebaseView {
    pub base_rev: String,
    pub base_label: String,
    pub head_short: String,
    pub dirty: bool,
    pub autostash: bool,
    pub plan: Vec<RebasePlanItem>,
    pub selected: usize,
    pub scroll: usize,
    pub focus: RebaseFocus,
    pub details_cache: HashMap<String, CommitDetails>,
    pub layout: RebaseLayout,
    /// Inline commit message editor modal (for `r` reword / `e` edit squash message).
    pub editor_open: bool,
    pub editor_index: usize,
    pub editor_set_reword: bool,
    pub editor_text: String,
}

impl RebaseView {
    pub fn open(repo: &Repo, base_rev: String, base_label: String) -> Result<Self, String> {
        if let Some(op) = repo.in_progress_operation() {
            return Err(format!(
                "{} is already in progress — Continue or Abort first",
                op.kind.label()
            ));
        }
        let plan = repo.rebase_commits(&base_rev)?;
        if plan.is_empty() {
            return Err(format!(
                "no commits between {base_label} and HEAD to rebase"
            ));
        }
        let head_short = repo
            .short_commit("HEAD")
            .unwrap_or_else(|| "HEAD".to_string());
        let dirty = repo.is_worktree_dirty();
        let mut view = Self {
            base_rev,
            base_label,
            head_short,
            dirty,
            autostash: dirty,
            plan,
            selected: 0,
            scroll: 0,
            focus: RebaseFocus::Plan,
            details_cache: HashMap::new(),
            layout: RebaseLayout::default(),
            editor_open: false,
            editor_index: 0,
            editor_set_reword: false,
            editor_text: String::new(),
        };
        view.ensure_details(repo);
        Ok(view)
    }

    pub fn selected_item(&self) -> Option<&RebasePlanItem> {
        self.plan.get(self.selected)
    }

    pub fn selected_details(&self) -> Option<&CommitDetails> {
        let item = self.selected_item()?;
        self.details_cache.get(&item.hash)
    }

    pub fn ensure_details(&mut self, repo: &Repo) {
        let Some(hash) = self.selected_item().map(|i| i.hash.clone()) else {
            return;
        };
        if let std::collections::hash_map::Entry::Vacant(e) = self.details_cache.entry(hash.clone())
        {
            if let Ok(det) = repo.commit_details(&hash) {
                e.insert(det);
            }
        }
    }

    pub fn move_selection(&mut self, delta: isize, repo: Option<&Repo>) {
        if self.plan.is_empty() {
            return;
        }
        let next = (self.selected as isize + delta).clamp(0, self.plan.len() as isize - 1) as usize;
        if next != self.selected {
            self.selected = next;
            if let Some(r) = repo {
                self.ensure_details(r);
            }
        }
    }

    pub fn jump_top(&mut self, repo: Option<&Repo>) {
        self.selected = 0;
        self.scroll = 0;
        if let Some(r) = repo {
            self.ensure_details(r);
        }
    }

    pub fn jump_bottom(&mut self, repo: Option<&Repo>) {
        if !self.plan.is_empty() {
            self.selected = self.plan.len() - 1;
            if let Some(r) = repo {
                self.ensure_details(r);
            }
        }
    }

    fn first_active_index(&self) -> Option<usize> {
        self.plan
            .iter()
            .position(|item| item.action != RebaseAction::Drop)
    }

    fn repair_leading_squash(&mut self) -> bool {
        for item in &mut self.plan {
            if item.action != RebaseAction::Drop {
                if matches!(item.action, RebaseAction::Squash | RebaseAction::Fixup) {
                    item.action = RebaseAction::Pick;
                    return true;
                }
                break;
            }
        }
        false
    }

    /// Set action on the currently selected commit with IDE guardrails.
    pub fn set_selected_action(&mut self, action: RebaseAction) -> Result<Option<String>, String> {
        let idx = self.selected;
        if idx >= self.plan.len() {
            return Err("no commit selected".to_string());
        }
        if matches!(action, RebaseAction::Squash | RebaseAction::Fixup) {
            let first = self.first_active_index();
            if first.map_or(true, |f| idx <= f) {
                return Err(
                    "First active commit cannot be squashed or fixup'd (nothing above it to fold into)"
                        .to_string(),
                );
            }
        }
        self.plan[idx].action = action;
        if matches!(
            action,
            RebaseAction::Pick | RebaseAction::Fixup | RebaseAction::Drop
        ) {
            self.plan[idx].new_message = None;
        }
        if self.repair_leading_squash() {
            Ok(Some(
                "Promoted next active commit to pick (cannot start rebase with squash/fixup)"
                    .to_string(),
            ))
        } else {
            Ok(None)
        }
    }

    /// Reorder the currently selected commit up (`-1`) or down (`+1`).
    pub fn move_selected_item(&mut self, delta: isize) -> Option<String> {
        if self.plan.is_empty() {
            return None;
        }
        let target = self.selected as isize + delta;
        if target < 0 || target >= self.plan.len() as isize {
            return None;
        }
        let target = target as usize;
        self.plan.swap(self.selected, target);
        self.selected = target;
        if self.repair_leading_squash() {
            Some(
                "Promoted leading commit to pick (cannot start rebase with squash/fixup)"
                    .to_string(),
            )
        } else {
            None
        }
    }

    pub fn open_message_editor(&mut self, set_reword: bool) {
        let Some(item) = self.plan.get(self.selected) else {
            return;
        };
        let initial = item
            .new_message
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(String::from)
            .unwrap_or_else(|| {
                if item.message.is_empty() {
                    item.subject.clone()
                } else {
                    item.message.clone()
                }
            });
        self.editor_open = true;
        self.editor_index = self.selected;
        self.editor_set_reword = set_reword;
        self.editor_text = initial;
    }

    pub fn save_message_editor(&mut self) -> Result<String, String> {
        let trimmed = self.editor_text.trim();
        if trimmed.is_empty() {
            return Err("commit message cannot be empty".to_string());
        }
        if let Some(item) = self.plan.get_mut(self.editor_index) {
            item.new_message = Some(trimmed.to_string());
            if self.editor_set_reword && item.action != RebaseAction::Squash {
                item.action = RebaseAction::Reword;
            }
            let sh = item.short_hash.clone();
            self.editor_open = false;
            return Ok(format!("Updated message for {sh}"));
        }
        self.editor_open = false;
        Err("commit no longer in plan".to_string())
    }

    pub fn format_summary(counts: RebasePreviewCounts) -> String {
        let mut parts = Vec::new();
        if counts.reworded > 0 {
            parts.push(format!("{} reworded", counts.reworded));
        }
        if counts.squashed > 0 {
            parts.push(format!("{} squashed", counts.squashed));
        }
        if counts.fixups > 0 {
            parts.push(format!("{} fixup", counts.fixups));
        }
        if counts.dropped > 0 {
            parts.push(format!("{} dropped", counts.dropped));
        }
        if parts.is_empty() {
            "no changes yet".to_string()
        } else {
            parts.join(", ")
        }
    }

    pub fn click_at(&mut self, col: u16, row: u16, repo: Option<&Repo>) {
        if self.layout.plan_rows_rect.contains(col, row) {
            self.focus = RebaseFocus::Plan;
            let idx = self.scroll + (row - self.layout.plan_rows_rect.y) as usize;
            if idx < self.plan.len() && idx != self.selected {
                self.selected = idx;
                if let Some(r) = repo {
                    self.ensure_details(r);
                }
            }
        } else if self.layout.inspector_box.contains(col, row) {
            self.focus = RebaseFocus::Inspector;
        }
    }

    fn compute_layout(&mut self, area: Rect) {
        let (plan_box, inspector_box) = if area.w >= 96 {
            let plan_w = ((area.w as usize) * 54 / 100).max(48) as u16;
            let insp_w = area.w.saturating_sub(plan_w);
            (
                Rect::new(area.x, area.y, plan_w, area.h),
                Rect::new(area.x + plan_w, area.y, insp_w, area.h),
            )
        } else {
            let plan_h = ((area.h as usize) * 52 / 100).max(10) as u16;
            let insp_h = area.h.saturating_sub(plan_h);
            (
                Rect::new(area.x, area.y, area.w, plan_h),
                Rect::new(area.x, area.y + plan_h, area.w, insp_h),
            )
        };
        let plan_body = Rect::new(
            plan_box.x + 1,
            plan_box.y + 1,
            plan_box.w.saturating_sub(2),
            plan_box.h.saturating_sub(2),
        );
        let inspector_body = Rect::new(
            inspector_box.x + 1,
            inspector_box.y + 1,
            inspector_box.w.saturating_sub(2),
            inspector_box.h.saturating_sub(2),
        );
        let plan_rows_rect = Rect::new(
            plan_body.x,
            plan_body.y + 3,
            plan_body.w,
            plan_body.h.saturating_sub(3),
        );
        self.layout = RebaseLayout {
            plan_box,
            plan_body,
            plan_rows_rect,
            inspector_box,
            inspector_body,
        };
    }

    pub fn render(&mut self, screen: &mut Screen, area: Rect, theme: &Theme) {
        self.compute_layout(area);
        let plan_box = self.layout.plan_box;
        let insp_box = self.layout.inspector_box;
        screen.fill_rect(plan_box, Style::default().bg(theme.bg));
        screen.fill_rect(insp_box, Style::default().bg(theme.bg_alt));

        let (preview, counts) = compute_rebase_preview(&self.plan);
        let summary = Self::format_summary(counts);

        let plan_title = format!(
            "Interactive Rebase onto {} · {} -> {} commits ({})",
            self.base_label, counts.total, counts.kept, summary
        );
        screen.draw_box(
            plan_box,
            &plan_title,
            Style::default()
                .fg(if self.focus == RebaseFocus::Plan {
                    theme.border_focused
                } else {
                    theme.border
                })
                .bg(theme.bg),
            Style::default()
                .fg(if self.focus == RebaseFocus::Plan {
                    theme.accent
                } else {
                    theme.fg_muted
                })
                .bg(theme.bg)
                .bold(),
        );

        let insp_title = format!(
            "Resulting History ({} -> {}) & Inspector",
            counts.total, counts.kept
        );
        screen.draw_box(
            insp_box,
            &insp_title,
            Style::default()
                .fg(if self.focus == RebaseFocus::Inspector {
                    theme.border_focused
                } else {
                    theme.border
                })
                .bg(theme.bg_alt),
            Style::default()
                .fg(if self.focus == RebaseFocus::Inspector {
                    theme.accent
                } else {
                    theme.fg_muted
                })
                .bg(theme.bg_alt)
                .bold(),
        );

        self.render_plan_pane(screen, theme);
        self.render_inspector_pane(screen, &preview, counts, theme);

        if self.editor_open {
            self.render_message_editor(screen, area, theme);
        }
    }

    fn action_color(action: RebaseAction, theme: &Theme) -> diffbandit_gfx::Rgb {
        match action {
            RebaseAction::Pick => theme.ok,
            RebaseAction::Reword => theme.warn,
            RebaseAction::Squash => theme.accent_alt,
            RebaseAction::Fixup => theme.syn_macro,
            RebaseAction::Drop => theme.error,
        }
    }

    fn render_plan_pane(&mut self, screen: &mut Screen, theme: &Theme) {
        let body = self.layout.plan_body;
        if body.w < 10 || body.h < 4 {
            return;
        }
        let bg = theme.bg;

        // Row 0: Friendly action legend
        let mut x = body.x;
        let max_x = body.x + body.w;
        for (k, desc) in [
            ("p", " pick  "),
            ("r", " reword  "),
            ("s", " squash  "),
            ("f", " fixup  "),
            ("d", " drop  "),
            ("J/K", " move  "),
            ("x", " execute  "),
            ("Esc", " cancel"),
        ] {
            if x >= max_x {
                break;
            }
            x += screen.put_str(
                x,
                body.y,
                max_x - x,
                k,
                Style::default().fg(theme.warn).bg(bg).bold(),
            );
            if x >= max_x {
                break;
            }
            x += screen.put_str(
                x,
                body.y,
                max_x - x,
                desc,
                Style::default().fg(theme.fg_muted).bg(bg),
            );
        }

        // Row 1: Safety & worktree status bar
        let mut sx = body.x;
        if self.dirty {
            sx += screen.put_str(
                sx,
                body.y + 1,
                max_x.saturating_sub(sx),
                "⚠ Dirty worktree",
                Style::default().fg(theme.warn).bg(bg).bold(),
            );
            sx += screen.put_str(
                sx,
                body.y + 1,
                max_x.saturating_sub(sx),
                " · --autostash: ",
                Style::default().fg(theme.fg_muted).bg(bg),
            );
            let (st_label, st_col) = if self.autostash {
                ("ON", theme.ok)
            } else {
                ("OFF", theme.error)
            };
            sx += screen.put_str(
                sx,
                body.y + 1,
                max_x.saturating_sub(sx),
                st_label,
                Style::default().fg(st_col).bg(bg).bold(),
            );
            screen.put_str(
                sx,
                body.y + 1,
                max_x.saturating_sub(sx),
                &format!(" (A) · HEAD: {}", self.head_short),
                Style::default().fg(theme.fg_muted).bg(bg),
            );
        } else {
            sx += screen.put_str(
                sx,
                body.y + 1,
                max_x.saturating_sub(sx),
                "✓ Clean worktree",
                Style::default().fg(theme.ok).bg(bg).bold(),
            );
            screen.put_str(
                sx,
                body.y + 1,
                max_x.saturating_sub(sx),
                &format!(" · HEAD before rebase: {} (safe in reflog)", self.head_short),
                Style::default().fg(theme.fg_muted).bg(bg),
            );
        }

        // Row 2: Direction header
        screen.put_str(
            body.x,
            body.y + 2,
            body.w,
            "▾ Rebase Plan (applied oldest → newest)",
            Style::default().fg(theme.accent).bg(bg).bold(),
        );

        let rows_rect = self.layout.plan_rows_rect;
        if rows_rect.h == 0 {
            return;
        }
        let vis_h = rows_rect.h as usize;
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + vis_h {
            self.scroll = self.selected + 1 - vis_h;
        }

        let num_w = self.plan.len().max(1).to_string().len();
        for r in 0..vis_h {
            let idx = self.scroll + r;
            let Some(item) = self.plan.get(idx) else {
                break;
            };
            let y = rows_rect.y + r as u16;
            let is_sel = idx == self.selected;
            let row_bg = if is_sel { theme.bg_selected } else { bg };
            if is_sel {
                screen.fill_rect(
                    Rect::new(rows_rect.x, y, rows_rect.w, 1),
                    Style::default().bg(row_bg),
                );
            }

            let act_col = Self::action_color(item.action, theme);
            let is_fold = matches!(item.action, RebaseAction::Squash | RebaseAction::Fixup);
            let is_drop = item.action == RebaseAction::Drop;

            let mut cx = rows_rect.x;
            let end_x = rows_rect.x + rows_rect.w;

            let num_str = format!("{:>width$} ", idx + 1, width = num_w);
            cx += screen.put_str(
                cx,
                y,
                end_x.saturating_sub(cx),
                &num_str,
                Style::default().fg(theme.fg_dim).bg(row_bg),
            );

            let fold_str = if is_fold { "╰─▲ " } else { "    " };
            cx += screen.put_str(
                cx,
                y,
                end_x.saturating_sub(cx),
                fold_str,
                Style::default().fg(act_col).bg(row_bg),
            );

            cx += screen.put_str(
                cx,
                y,
                end_x.saturating_sub(cx),
                item.action.pill(),
                Style::default().fg(act_col).bg(row_bg).bold(),
            );
            cx += screen.put_str(
                cx,
                y,
                end_x.saturating_sub(cx),
                "  ",
                Style::default().bg(row_bg),
            );
            cx += screen.put_str(
                cx,
                y,
                end_x.saturating_sub(cx),
                &item.short_hash,
                Style::default()
                    .fg(if is_drop { theme.fg_dim } else { theme.warn })
                    .bg(row_bg),
            );
            let age_str = format!(" {:>3}  ", item.age);
            cx += screen.put_str(
                cx,
                y,
                end_x.saturating_sub(cx),
                &age_str,
                Style::default().fg(theme.fg_dim).bg(row_bg),
            );

            let custom_subj = item
                .new_message
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .and_then(|s| s.lines().next());
            if let Some(ed) = custom_subj {
                cx += screen.put_str(
                    cx,
                    y,
                    end_x.saturating_sub(cx),
                    "✎ ",
                    Style::default().fg(theme.warn).bg(row_bg).bold(),
                );
                screen.put_str(
                    cx,
                    y,
                    end_x.saturating_sub(cx),
                    ed,
                    Style::default().fg(theme.warn).bg(row_bg),
                );
            } else {
                screen.put_str(
                    cx,
                    y,
                    end_x.saturating_sub(cx),
                    &item.subject,
                    Style::default()
                        .fg(if is_drop { theme.fg_dim } else { theme.fg })
                        .bg(row_bg),
                );
            }
        }
    }

    fn render_inspector_pane(
        &self,
        screen: &mut Screen,
        preview: &[diffbandit_vcs::RebasePreviewEntry],
        counts: RebasePreviewCounts,
        theme: &Theme,
    ) {
        let body = self.layout.inspector_body;
        if body.w < 12 || body.h < 4 {
            return;
        }
        let bg = theme.bg_alt;
        let max_y = body.y + body.h;
        let end_x = body.x + body.w;
        let mut y = body.y;

        // Section 1: Live Resulting History Preview
        let mut hx = body.x;
        hx += screen.put_str(
            hx,
            y,
            end_x.saturating_sub(hx),
            &format!("▾ Resulting History ({} → {} commits)", counts.total, counts.kept),
            Style::default().fg(theme.accent).bg(bg).bold(),
        );
        if counts.dropped > 0 {
            screen.put_str(
                hx,
                y,
                end_x.saturating_sub(hx),
                &format!(" · {} dropped", counts.dropped),
                Style::default().fg(theme.error).bg(bg),
            );
        }
        y += 1;

        let max_preview_rows = ((body.h as usize) / 3).clamp(3, 10);
        if preview.is_empty() && y < max_y {
            screen.put_str(
                body.x,
                y,
                body.w,
                &format!("  (all commits dropped — branch will match {})", self.base_label),
                Style::default().fg(theme.error).bg(bg),
            );
            y += 1;
        } else {
            for (idx, entry) in preview.iter().take(max_preview_rows).enumerate() {
                if y >= max_y {
                    break;
                }
                let mut cx = body.x;
                cx += screen.put_str(
                    cx,
                    y,
                    end_x.saturating_sub(cx),
                    "  ● ",
                    Style::default()
                        .fg(if entry.reworded || entry.edited {
                            theme.warn
                        } else {
                            theme.accent
                        })
                        .bg(bg),
                );
                cx += screen.put_str(
                    cx,
                    y,
                    end_x.saturating_sub(cx),
                    &format!("{}. ", idx + 1),
                    Style::default().fg(theme.fg_dim).bg(bg),
                );
                if entry.reworded || entry.edited {
                    cx += screen.put_str(
                        cx,
                        y,
                        end_x.saturating_sub(cx),
                        "[reword] ",
                        Style::default().fg(theme.warn).bg(bg).bold(),
                    );
                }
                if entry.squashed > 0 {
                    cx += screen.put_str(
                        cx,
                        y,
                        end_x.saturating_sub(cx),
                        &format!("[+{} squash] ", entry.squashed),
                        Style::default().fg(theme.accent_alt).bg(bg).bold(),
                    );
                }
                if entry.fixups > 0 {
                    cx += screen.put_str(
                        cx,
                        y,
                        end_x.saturating_sub(cx),
                        &format!("[+{} fixup] ", entry.fixups),
                        Style::default().fg(theme.syn_macro).bg(bg).bold(),
                    );
                }
                screen.put_str(
                    cx,
                    y,
                    end_x.saturating_sub(cx),
                    &entry.subject,
                    Style::default().fg(theme.fg).bg(bg),
                );
                y += 1;
            }
            if preview.len() > max_preview_rows && y < max_y {
                screen.put_str(
                    body.x,
                    y,
                    body.w,
                    &format!("  … +{} more commits", preview.len() - max_preview_rows),
                    Style::default().fg(theme.fg_dim).bg(bg),
                );
                y += 1;
            }
        }

        if y < max_y {
            y += 1;
        }
        if y >= max_y {
            return;
        }

        // Section 2: Selected Commit Inspector
        let Some(item) = self.selected_item() else {
            return;
        };
        let mut cx = body.x;
        cx += screen.put_str(
            cx,
            y,
            end_x.saturating_sub(cx),
            "▾ Selected Commit  ",
            Style::default().fg(theme.accent).bg(bg).bold(),
        );
        cx += screen.put_str(
            cx,
            y,
            end_x.saturating_sub(cx),
            &item.short_hash,
            Style::default().fg(theme.warn).bg(bg).bold(),
        );
        cx += screen.put_str(
            cx,
            y,
            end_x.saturating_sub(cx),
            "  ",
            Style::default().bg(bg),
        );
        screen.put_str(
            cx,
            y,
            end_x.saturating_sub(cx),
            item.action.pill(),
            Style::default()
                .fg(Self::action_color(item.action, theme))
                .bg(bg)
                .bold(),
        );
        y += 1;

        let det = self.selected_details();
        if y < max_y {
            let author_line = if let Some(d) = det {
                format!("Author  {}  ·  {}", d.author, d.author_date)
            } else {
                format!("Author  {}", item.author)
            };
            screen.put_str(
                body.x,
                y,
                body.w,
                &author_line,
                Style::default().fg(theme.fg_muted).bg(bg),
            );
            y += 1;
        }

        if y < max_y {
            y += 1;
        }

        let edited_msg = item
            .new_message
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(msg) = edited_msg {
            if y < max_y {
                screen.put_str(
                    body.x,
                    y,
                    body.w,
                    "Edited message (press e to refine):",
                    Style::default().fg(theme.warn).bg(bg).bold(),
                );
                y += 1;
            }
            for (mi, line) in msg.lines().take(4).enumerate() {
                if y >= max_y {
                    break;
                }
                screen.put_str(
                    body.x,
                    y,
                    body.w,
                    line,
                    Style::default()
                        .fg(if mi == 0 { theme.warn } else { theme.fg })
                        .bg(bg),
                );
                y += 1;
            }
        } else {
            let msg_src = if item.message.is_empty() {
                item.subject.as_str()
            } else {
                item.message.as_str()
            };
            for (mi, line) in msg_src.lines().take(4).enumerate() {
                if y >= max_y {
                    break;
                }
                screen.put_str(
                    body.x,
                    y,
                    body.w,
                    line,
                    Style::default()
                        .fg(if mi == 0 { theme.fg } else { theme.fg_muted })
                        .bg(bg)
                        .bold(),
                );
                y += 1;
            }
        }

        if y < max_y {
            y += 1;
        }

        if let Some(d) = det {
            if y < max_y {
                let total_add: usize = d.files.iter().map(|f| f.added).sum();
                let total_del: usize = d.files.iter().map(|f| f.removed).sum();
                let mut fx = body.x;
                fx += screen.put_str(
                    fx,
                    y,
                    end_x.saturating_sub(fx),
                    &format!(
                        "▾ {} {} changed  ",
                        d.files.len(),
                        if d.files.len() == 1 { "file" } else { "files" }
                    ),
                    Style::default().fg(theme.accent).bg(bg).bold(),
                );
                fx += screen.put_str(
                    fx,
                    y,
                    end_x.saturating_sub(fx),
                    &format!("+{total_add} "),
                    Style::default().fg(theme.ok).bg(bg),
                );
                screen.put_str(
                    fx,
                    y,
                    end_x.saturating_sub(fx),
                    &format!("-{total_del}"),
                    Style::default().fg(theme.error).bg(bg),
                );
                y += 1;
            }
            for f in &d.files {
                if y >= max_y {
                    break;
                }
                let st_col = match f.status {
                    'A' | '?' => theme.ok,
                    'D' => theme.error,
                    _ => theme.warn,
                };
                let mut fx = body.x;
                fx += screen.put_str(
                    fx,
                    y,
                    end_x.saturating_sub(fx),
                    &format!("  {}  ", f.status),
                    Style::default().fg(st_col).bg(bg).bold(),
                );
                if f.is_binary {
                    fx += screen.put_str(
                        fx,
                        y,
                        end_x.saturating_sub(fx),
                        "bin  ",
                        Style::default().fg(theme.fg_dim).bg(bg),
                    );
                } else {
                    fx += screen.put_str(
                        fx,
                        y,
                        end_x.saturating_sub(fx),
                        &format!("+{} ", f.added),
                        Style::default().fg(theme.ok).bg(bg),
                    );
                    fx += screen.put_str(
                        fx,
                        y,
                        end_x.saturating_sub(fx),
                        &format!("-{}  ", f.removed),
                        Style::default().fg(theme.error).bg(bg),
                    );
                }
                screen.put_str(
                    fx,
                    y,
                    end_x.saturating_sub(fx),
                    &f.path,
                    Style::default().fg(theme.fg).bg(bg),
                );
                y += 1;
            }
        }
    }

    fn render_message_editor(&self, screen: &mut Screen, area: Rect, theme: &Theme) {
        let w = area.w.saturating_sub(8).clamp(44, 78);
        let h = area.h.saturating_sub(6).clamp(8, 14);
        let x = area.x + (area.w.saturating_sub(w)) / 2;
        let y = area.y + (area.h.saturating_sub(h)) / 2;
        let rect = Rect::new(x, y, w, h);
        let bg = theme.bg_bar;
        screen.fill_rect(rect, Style::default().bg(bg));
        let sh = self
            .plan
            .get(self.editor_index)
            .map(|i| i.short_hash.as_str())
            .unwrap_or("");
        let title = format!("Edit Commit Message ({sh}) — Enter/Ctrl-S save · Esc cancel");
        screen.draw_box(
            rect,
            &title,
            Style::default().fg(theme.warn).bg(bg),
            Style::default().fg(theme.warn).bg(bg).bold(),
        );
        let inner = Rect::new(x + 2, y + 1, w.saturating_sub(4), h.saturating_sub(3));
        let lines: Vec<&str> = self.editor_text.split('\n').collect();
        for (idx, line) in lines.iter().enumerate() {
            let row = idx as u16;
            if row >= inner.h {
                break;
            }
            let display = if idx + 1 == lines.len() {
                format!("{line}▏")
            } else {
                (*line).to_string()
            };
            screen.put_str(
                inner.x,
                inner.y + row,
                inner.w,
                &display,
                Style::default().fg(theme.fg).bg(bg),
            );
        }
        screen.put_str(
            x + 2,
            y + h - 2,
            w.saturating_sub(4),
            "Ctrl+S or Enter: save message  ·  Shift+Enter / Ctrl+J: newline  ·  Esc: cancel",
            Style::default().fg(theme.fg_dim).bg(bg),
        );
    }
}
