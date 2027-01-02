//! Full-width Commit Graph & Commit Detail browser (modeled after
//! `diffbandit.nvim`'s `util/log_view.lua` and rendered with `diffbandit-gfx`'s
//! anti-aliased Kitty Graphics cubic-bezier commit graph).

use std::collections::HashMap;
use std::sync::mpsc::{self, TryRecvError};

use diffbandit_gfx::kitty::{self, TransmitOptions};
use diffbandit_gfx::{
    compute_graph_layout, graph_geometry_key, render_graph_cells, render_graph_rgba, zlib,
    CellSize, GraphCommit, GraphLayout, GraphRenderSpec, ImageColorspace,
};
use diffbandit_vcs::{list_commits_page_for, CommitDetails, CommitInfo, Repo};

use crate::fuzzy::fuzzy_matches_fields;
use crate::screen::{Rect, Screen, Style};
use crate::theme::Theme;

pub const ID_COMMIT_GRAPH: u32 = 0x0044_4216;
pub const DEFAULT_PAGE_SIZE: usize = 200;
const SEARCH_MIN: usize = 1000;
const SEARCH_MAX: usize = 8000;

struct PageLoadResult {
    seq: u64,
    wanted: usize,
    commits: Result<Vec<CommitInfo>, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogFocus {
    Commits,
    Details,
}

#[derive(Debug, Clone, Default)]
pub struct LogLayout {
    pub list_box: Rect,
    pub graph_rect: Rect,
    pub table_rect: Rect,
    pub details_box: Rect,
    pub details_body: Rect,
}

#[derive(Default)]
struct LogGfxCache {
    graph_key: String,
    transmitted: bool,
}

pub struct LogView {
    pub commits: Vec<CommitInfo>,
    pub visible_indices: Vec<usize>,
    pub filter: String,
    pub revset: Option<String>,
    pub is_jj: bool,
    jj_initialized: bool,
    pub graph: GraphLayout,
    pub all_branches: bool,
    pub page_size: usize,
    pub has_more: bool,
    pub loading_more: bool,
    browsed_len: Option<usize>,
    search_size: Option<usize>,
    load_seq: u64,
    pending_rx: Option<mpsc::Receiver<PageLoadResult>>,
    pub selected: usize,
    pub scroll: usize,
    pub focus: LogFocus,
    pub selected_file: usize,
    pub details_scroll: usize,
    pub details_cache: HashMap<String, CommitDetails>,
    pub layout: LogLayout,
    gfx: LogGfxCache,
}

impl Default for LogView {
    fn default() -> Self {
        Self::new()
    }
}

impl LogView {
    pub fn new() -> Self {
        Self::with_page_size(DEFAULT_PAGE_SIZE)
    }

    pub fn with_page_size(page_size: usize) -> Self {
        Self {
            commits: Vec::new(),
            visible_indices: Vec::new(),
            filter: String::new(),
            revset: None,
            is_jj: false,
            jj_initialized: false,
            graph: GraphLayout::default(),
            all_branches: true,
            page_size: page_size.max(1),
            has_more: false,
            loading_more: false,
            browsed_len: None,
            search_size: None,
            load_seq: 0,
            pending_rx: None,
            selected: 0,
            scroll: 0,
            focus: LogFocus::Commits,
            selected_file: 0,
            details_scroll: 0,
            details_cache: HashMap::new(),
            layout: LogLayout::default(),
            gfx: LogGfxCache::default(),
        }
    }

    fn cancel_load(&mut self) {
        self.load_seq = self.load_seq.wrapping_add(1);
        self.loading_more = false;
        self.pending_rx = None;
    }

    fn rebuild_graph(&mut self) {
        let g_commits: Vec<GraphCommit> = self
            .commits
            .iter()
            .map(|c| GraphCommit {
                hash: c.hash.clone(),
                parents: c.parents.clone(),
                is_head: c.is_head,
            })
            .collect();
        self.graph = compute_graph_layout(&g_commits);
    }

    fn next_page_size(&mut self) -> usize {
        if !self.is_filtered() {
            return self.page_size.max(1);
        }
        let size = self
            .search_size
            .unwrap_or_else(|| SEARCH_MIN.max(self.page_size));
        self.search_size = Some(size.saturating_mul(2).min(SEARCH_MAX).max(size));
        size
    }

    fn near_end(&self) -> bool {
        let vis_rows = (self.layout.table_rect.h as usize).max(20);
        let margin = (self.page_size / 2).max(1);
        let bottom = (self.selected + 1).max(self.scroll + vis_rows);
        bottom + margin >= self.visible_indices.len()
    }

    /// Start loading the next page of older commits in the background when
    /// selection/viewport is near the end of the visible list (or while an
    /// active filter hasn't filled the list yet).
    pub fn maybe_load_more(&mut self, repo: &Repo) {
        if self.loading_more || !self.has_more || !self.near_end() {
            return;
        }
        let loaded = self.commits.len();
        let wanted = self.next_page_size();
        let overlap = usize::from(loaded > 0);
        let skip = loaded.saturating_sub(overlap);
        let limit = wanted.saturating_add(overlap);

        self.loading_more = true;
        let seq = self.load_seq;
        let kind = repo.kind;
        let root = repo.root.clone();
        let revset = self.revset.clone();
        let all_branches = self.all_branches;
        let (tx, rx) = mpsc::channel();
        self.pending_rx = Some(rx);

        std::thread::spawn(move || {
            let commits = list_commits_page_for(
                kind,
                &root,
                skip,
                limit,
                revset.as_deref(),
                all_branches,
            );
            let _ = tx.send(PageLoadResult {
                seq,
                wanted,
                commits,
            });
        });
    }

    /// Poll for a completed background page load. Returns `true` when state
    /// changed and the screen should redraw.
    pub fn poll_pending(&mut self, repo: Option<&Repo>) -> bool {
        let Some(ref rx) = self.pending_rx else {
            return false;
        };
        match rx.try_recv() {
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                self.pending_rx = None;
                self.loading_more = false;
                true
            }
            Ok(msg) => {
                self.pending_rx = None;
                self.loading_more = false;
                if msg.seq != self.load_seq {
                    return false;
                }
                match msg.commits {
                    Ok(page) => {
                        if !self.apply_page(page, msg.wanted, repo) {
                            if let Some(r) = repo {
                                self.reread_from_top(r, self.commits.len() + msg.wanted);
                            } else {
                                self.has_more = false;
                            }
                        }
                        if let Some(r) = repo {
                            self.maybe_load_more(r);
                        }
                    }
                    Err(_) => {
                        self.has_more = false;
                    }
                }
                true
            }
        }
    }

    fn apply_page(&mut self, page: Vec<CommitInfo>, wanted: usize, repo: Option<&Repo>) -> bool {
        let start = if let Some(last_loaded) = self.commits.last() {
            if page.first().map(|c| c.hash.as_str()) != Some(last_loaded.hash.as_str()) {
                return false;
            }
            1
        } else {
            0
        };
        let received = page.len().saturating_sub(start);
        self.has_more = received >= wanted;
        if received == 0 {
            return true;
        }
        let had_visible = !self.visible_indices.is_empty();
        let old_len = self.commits.len();
        self.commits.extend(page.into_iter().skip(start));
        self.rebuild_graph();
        if self.is_filtered() {
            for (idx, c) in self.commits.iter().enumerate().skip(old_len) {
                let refs_joined = c.refs.join(" ");
                if fuzzy_matches_fields(
                    &self.filter,
                    &[&c.short_hash, &c.hash, &c.author, &refs_joined, &c.subject],
                ) {
                    self.visible_indices.push(idx);
                }
            }
        } else {
            self.visible_indices.extend(old_len..self.commits.len());
        }
        if !had_visible && !self.visible_indices.is_empty() {
            self.selected = 0;
            self.scroll = 0;
            self.selected_file = 0;
            self.details_scroll = 0;
            if let Some(r) = repo {
                self.ensure_details(r);
            }
        }
        self.invalidate_gfx();
        true
    }

    fn reread_from_top(&mut self, repo: &Repo, count: usize) {
        let prev_hash = self.selected_commit().map(|c| c.hash.clone());
        let wanted = count.max(self.page_size);
        self.cancel_load();
        match repo.list_commits_page(0, wanted, self.revset.as_deref(), self.all_branches) {
            Ok(commits) => {
                self.has_more = commits.len() >= wanted;
                self.commits = commits;
                self.rebuild_graph();
                self.rebuild_filter();
                if self.visible_indices.is_empty() {
                    self.selected = 0;
                    self.scroll = 0;
                } else if let Some(prev) = prev_hash {
                    if let Some(pos) = self
                        .visible_indices
                        .iter()
                        .position(|&i| self.commits[i].hash == prev)
                    {
                        self.selected = pos;
                    } else {
                        self.selected = self.selected.min(self.visible_indices.len() - 1);
                    }
                } else {
                    self.selected = self.selected.min(self.visible_indices.len() - 1);
                }
                self.ensure_details(repo);
                self.invalidate_gfx();
            }
            Err(_) => {
                self.has_more = false;
            }
        }
    }

    pub fn reload(&mut self, repo: &Repo) {
        self.is_jj = repo.is_jj();
        if self.is_jj && !self.jj_initialized {
            self.jj_initialized = true;
            // In jj, default to jj's configured `revsets.log` (mutable + trunk + bookmarks);
            // `a` toggles `all()`.
            self.all_branches = false;
        }
        let prev_hash = self.selected_commit().map(|c| c.hash.clone());
        let wanted = self.commits.len().max(self.page_size);
        self.cancel_load();
        self.details_cache.clear();
        self.commits = repo
            .list_commits_page(0, wanted, self.revset.as_deref(), self.all_branches)
            .unwrap_or_default();
        self.has_more = self.commits.len() >= wanted;
        self.rebuild_graph();
        self.rebuild_filter();
        if self.visible_indices.is_empty() {
            self.selected = 0;
            self.scroll = 0;
        } else if let Some(prev) = prev_hash {
            if let Some(pos) = self
                .visible_indices
                .iter()
                .position(|&i| self.commits[i].hash == prev)
            {
                self.selected = pos;
            } else {
                self.selected = self.selected.min(self.visible_indices.len() - 1);
            }
        } else {
            self.selected = self.selected.min(self.visible_indices.len() - 1);
        }
        self.selected_file = 0;
        self.details_scroll = 0;
        self.ensure_details(repo);
        self.invalidate_gfx();
        self.maybe_load_more(repo);
    }

    pub fn set_revset(&mut self, expr: Option<String>, repo: &Repo) -> Result<String, String> {
        let cleaned = expr
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty() && s != "default");
        let wanted = self.page_size;
        // Validate the revset before replacing state so typos never blank the graph.
        let test_commits =
            repo.list_commits_page(0, wanted, cleaned.as_deref(), self.all_branches)?;
        self.cancel_load();
        self.browsed_len = None;
        self.search_size = None;
        self.revset = cleaned.clone();
        self.selected = 0;
        self.scroll = 0;
        self.details_cache.clear();
        self.has_more = test_commits.len() >= wanted;
        self.commits = test_commits;
        self.rebuild_graph();
        self.rebuild_filter();
        self.selected_file = 0;
        self.details_scroll = 0;
        self.ensure_details(repo);
        self.invalidate_gfx();
        self.maybe_load_more(repo);
        let more = if self.has_more { "+" } else { "" };
        Ok(match cleaned {
            Some(r) => format!("Revset '{r}' ({}{more} changes)", self.commits.len()),
            None => format!("Revset reset to default ({}{more} changes)", self.commits.len()),
        })
    }

    pub fn set_filter(&mut self, query: &str, repo: Option<&Repo>) {
        if !self.is_filtered() && !query.trim().is_empty() {
            self.browsed_len = Some(self.commits.len());
        }
        self.filter = query.to_string();
        self.search_size = None;
        self.cancel_load();
        if let Some(browsed) = self.browsed_len {
            if self.commits.len() > browsed {
                self.commits.truncate(browsed);
                self.has_more = true;
                self.rebuild_graph();
            }
            if !self.is_filtered() {
                self.browsed_len = None;
            }
        }
        self.rebuild_filter();
        self.selected = 0;
        self.scroll = 0;
        self.selected_file = 0;
        self.details_scroll = 0;
        if let Some(r) = repo {
            self.ensure_details(r);
            self.maybe_load_more(r);
        }
        self.invalidate_gfx();
    }

    fn rebuild_filter(&mut self) {
        self.visible_indices.clear();
        if self.filter.trim().is_empty() {
            self.visible_indices.extend(0..self.commits.len());
            return;
        }
        for (i, c) in self.commits.iter().enumerate() {
            let refs_joined = c.refs.join(" ");
            if fuzzy_matches_fields(
                &self.filter,
                &[&c.short_hash, &c.hash, &c.author, &refs_joined, &c.subject],
            ) {
                self.visible_indices.push(i);
            }
        }
    }

    pub fn is_filtered(&self) -> bool {
        !self.filter.trim().is_empty()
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
        let cmd = kitty::delete(ID_COMMIT_GRAPH);
        if in_tmux {
            kitty::wrap_tmux_all(&[cmd])
        } else {
            cmd
        }
    }

    pub fn selected_commit(&self) -> Option<&CommitInfo> {
        let &idx = self.visible_indices.get(self.selected)?;
        self.commits.get(idx)
    }

    pub fn selected_details(&self) -> Option<&CommitDetails> {
        let hash = &self.selected_commit()?.hash;
        self.details_cache.get(hash)
    }

    pub fn selected_file_path(&self) -> Option<String> {
        self.selected_details()
            .and_then(|d| d.files.get(self.selected_file))
            .map(|f| f.path.clone())
    }

    pub fn ensure_details(&mut self, repo: &Repo) {
        let Some(hash) = self.selected_commit().map(|c| c.hash.clone()) else {
            return;
        };
        if let std::collections::hash_map::Entry::Vacant(e) = self.details_cache.entry(hash) {
            if let Ok(det) = repo.commit_details(e.key()) {
                e.insert(det);
            }
        }
    }

    pub fn move_selection(&mut self, delta: isize, repo: Option<&Repo>) {
        match self.focus {
            LogFocus::Commits => {
                if self.visible_indices.is_empty() {
                    return;
                }
                let next = (self.selected as isize + delta)
                    .clamp(0, self.visible_indices.len() as isize - 1) as usize;
                if next != self.selected {
                    self.selected = next;
                    self.selected_file = 0;
                    self.details_scroll = 0;
                    if let Some(r) = repo {
                        self.ensure_details(r);
                        self.maybe_load_more(r);
                    }
                } else if delta > 0 {
                    if let Some(r) = repo {
                        self.maybe_load_more(r);
                    }
                }
            }
            LogFocus::Details => {
                let file_count = self
                    .selected_details()
                    .map(|d| d.files.len())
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
            LogFocus::Commits => {
                self.selected = 0;
                self.scroll = 0;
                self.selected_file = 0;
                self.details_scroll = 0;
                if let Some(r) = repo {
                    self.ensure_details(r);
                }
            }
            LogFocus::Details => {
                self.selected_file = 0;
                self.details_scroll = 0;
            }
        }
    }

    pub fn jump_bottom(&mut self, repo: Option<&Repo>) {
        match self.focus {
            LogFocus::Commits => {
                if !self.visible_indices.is_empty() {
                    self.selected = self.visible_indices.len() - 1;
                    self.selected_file = 0;
                    self.details_scroll = 0;
                    if let Some(r) = repo {
                        self.ensure_details(r);
                        self.maybe_load_more(r);
                    }
                }
            }
            LogFocus::Details => {
                if let Some(det) = self.selected_details() {
                    if !det.files.is_empty() {
                        self.selected_file = det.files.len() - 1;
                    }
                }
            }
        }
    }

    pub fn toggle_all_branches(&mut self, repo: &Repo) -> String {
        self.revset = None;
        self.all_branches = !self.all_branches;
        self.commits.clear();
        self.browsed_len = None;
        self.selected = 0;
        self.scroll = 0;
        self.reload(repo);
        let more = if self.has_more { "+" } else { "" };
        if self.is_jj {
            if self.all_branches {
                format!("Revset: all() ({}{more} changes)", self.commits.len())
            } else {
                format!("Revset: default ({}{more} changes)", self.commits.len())
            }
        } else if self.all_branches {
            format!("Log scope: all branches ({}{more} commits)", self.commits.len())
        } else {
            format!("Log scope: current branch ({}{more} commits)", self.commits.len())
        }
    }

    pub fn click_at(&mut self, col: u16, row: u16, repo: Option<&Repo>) -> Option<bool> {
        // Click in commit graph / table pane.
        if self.layout.list_box.contains(col, row)
            && row >= self.layout.table_rect.y
            && row < self.layout.table_rect.y + self.layout.table_rect.h
        {
            self.focus = LogFocus::Commits;
            let idx = self.scroll + (row - self.layout.table_rect.y) as usize;
            if idx < self.visible_indices.len() {
                if idx != self.selected {
                    self.selected = idx;
                    self.selected_file = 0;
                    self.details_scroll = 0;
                    if let Some(r) = repo {
                        self.ensure_details(r);
                        self.maybe_load_more(r);
                    }
                }
                return Some(false);
            }
        }
        // Click in details pane -> focus details.
        if self.layout.details_box.contains(col, row) {
            self.focus = LogFocus::Details;
            return Some(false);
        }
        None
    }

    fn compute_layout(&mut self, area: Rect) {
        let (list_box, details_box) = if area.w >= 96 {
            let list_w = ((area.w as usize) * 65 / 100).max(52) as u16;
            let det_w = area.w.saturating_sub(list_w);
            (
                Rect::new(area.x, area.y, list_w, area.h),
                Rect::new(area.x + list_w, area.y, det_w, area.h),
            )
        } else {
            let list_h = ((area.h as usize) * 58 / 100).max(8) as u16;
            let det_h = area.h.saturating_sub(list_h);
            (
                Rect::new(area.x, area.y, area.w, list_h),
                Rect::new(area.x, area.y + list_h, area.w, det_h),
            )
        };

        let inner_x = list_box.x + 1;
        let inner_y = list_box.y + 1;
        let inner_w = list_box.w.saturating_sub(2);
        let inner_h = list_box.h.saturating_sub(2);

        let graph_cols = if self.is_filtered() {
            2
        } else {
            (self.graph.max_lanes.max(1) as u16 * 2)
                .clamp(4, 16)
                .min(inner_w / 3)
        };
        let graph_rect = Rect::new(inner_x, inner_y, graph_cols, inner_h);
        let table_rect = Rect::new(
            inner_x + graph_cols + 1,
            inner_y,
            inner_w.saturating_sub(graph_cols + 1),
            inner_h,
        );
        let details_body = Rect::new(
            details_box.x + 1,
            details_box.y + 1,
            details_box.w.saturating_sub(2),
            details_box.h.saturating_sub(2),
        );

        self.layout = LogLayout {
            list_box,
            graph_rect,
            table_rect,
            details_box,
            details_body,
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
        let det_box = self.layout.details_box;
        screen.fill_rect(list_box, Style::default().bg(theme.bg));
        screen.fill_rect(det_box, Style::default().bg(theme.bg_alt));

        let scope_tag = if let Some(ref expr) = self.revset {
            format!("revset: {expr}")
        } else if self.is_jj {
            if self.all_branches {
                "all()".to_string()
            } else {
                "default".to_string()
            }
        } else if self.all_branches {
            "all".to_string()
        } else {
            "HEAD".to_string()
        };
        let heading = if self.is_jj {
            "Change Graph"
        } else {
            "Commit Graph"
        };
        let more = if self.has_more { "+" } else { "" };
        let loading = if self.loading_more {
            if self.is_filtered() {
                " · searching…"
            } else {
                " · loading…"
            }
        } else {
            ""
        };
        let list_title = if self.is_filtered() {
            format!(
                "{heading} ({}/{}{more}) [{scope_tag}] [/{}]{loading}",
                self.visible_indices.len(),
                self.commits.len(),
                self.filter.trim()
            )
        } else {
            format!("{heading} ({}{more}) [{scope_tag}]{loading}", self.commits.len())
        };
        screen.draw_box(
            list_box,
            &list_title,
            Style::default()
                .fg(if self.focus == LogFocus::Commits {
                    theme.border_focused
                } else {
                    theme.border
                })
                .bg(theme.bg),
            Style::default()
                .fg(if self.focus == LogFocus::Commits {
                    theme.accent
                } else {
                    theme.fg_muted
                })
                .bg(theme.bg)
                .bold(),
        );

        let det_title = self
            .selected_commit()
            .map(|c| {
                if self.is_jj {
                    format!("Change {}", c.short_hash)
                } else {
                    format!("Commit {}", c.short_hash)
                }
            })
            .unwrap_or_else(|| {
                if self.is_jj {
                    "Change Details".to_string()
                } else {
                    "Commit Details".to_string()
                }
            });
        screen.draw_box(
            det_box,
            &det_title,
            Style::default()
                .fg(if self.focus == LogFocus::Details {
                    theme.border_focused
                } else {
                    theme.border
                })
                .bg(theme.bg_alt),
            Style::default()
                .fg(if self.focus == LogFocus::Details {
                    theme.accent
                } else {
                    theme.fg_muted
                })
                .bg(theme.bg_alt)
                .bold(),
        );

        let vis_rows = self.layout.table_rect.h as usize;
        if vis_rows == 0 {
            return;
        }

        if !self.visible_indices.is_empty() {
            if self.selected < self.scroll {
                self.scroll = self.selected;
            } else if self.selected >= self.scroll + vis_rows {
                self.scroll = self.selected + 1 - vis_rows;
            }
        } else if self.is_filtered() {
            kitty_prefix.push_str(&self.kitty_cleanup_seq(in_tmux));
            let empty_msg = if self.has_more || self.loading_more {
                format!("Searching older commits for '/{}'…", self.filter.trim())
            } else {
                format!("No commits matching '/{}' (Esc to clear)", self.filter.trim())
            };
            screen.put_str(
                self.layout.list_box.x + 2,
                self.layout.list_box.y + 2,
                self.layout.list_box.w.saturating_sub(4),
                &empty_msg,
                Style::default().fg(theme.warn).bg(theme.bg),
            );
            self.render_details(screen, theme);
            return;
        }

        // Measure aligned columns across the visible window (matching log_view.lua).
        if self.is_filtered() {
            kitty_prefix.push_str(&self.kitty_cleanup_seq(in_tmux));
        }
        let end_idx = (self.scroll + vis_rows).min(self.visible_indices.len());
        let vis_slice = &self.visible_indices[self.scroll..end_idx];
        let vis_commits: Vec<&CommitInfo> = vis_slice.iter().map(|&i| &self.commits[i]).collect();
        let hash_w = vis_commits
            .iter()
            .map(|c| c.short_hash.len())
            .max()
            .unwrap_or(7)
            .clamp(7, 10);
        let age_w = vis_commits
            .iter()
            .map(|c| c.age.len())
            .max()
            .unwrap_or(3)
            .clamp(3, 6);
        let table_w = self.layout.table_rect.w as usize;
        let author_w = (table_w / 6).clamp(8, 16);
        let show_author = table_w >= 68;

        let graph_pal = theme.graph_palette();

        // 1. Render Commit Graph column (Kitty Bezier DAG when unfiltered, or clean dots when filtered).
        let sel_offset = (self.selected >= self.scroll && self.selected < end_idx)
            .then_some(self.selected - self.scroll);

        let g_rect = self.layout.graph_rect;
        if self.is_filtered() {
            for (r, commit) in vis_commits.iter().enumerate() {
                let y = g_rect.y + r as u16;
                let row_bg = if sel_offset == Some(r) {
                    theme.bg_selected
                } else {
                    theme.bg
                };
                screen.fill_rect(Rect::new(g_rect.x, y, g_rect.w, 1), Style::default().bg(row_bg));
                let glyph = if commit.is_head {
                    "◉"
                } else if commit.parents.len() > 1 {
                    "◎"
                } else {
                    "●"
                };
                let fg = if commit.is_head {
                    theme.warn
                } else {
                    theme.accent
                };
                screen.set_cell(g_rect.x, y, glyph, Style::default().fg(fg).bg(row_bg));
            }
        } else {
            let vis_graph = if self.scroll < self.graph.rows.len() {
                let g_end = end_idx.min(self.graph.rows.len());
                &self.graph.rows[self.scroll..g_end]
            } else {
                &[]
            };
            if use_kitty && !modal_open && g_rect.w > 0 && g_rect.h > 0 && !vis_graph.is_empty() {
                for r in 0..vis_rows {
                    let y = g_rect.y + r as u16;
                    let row_bg = if sel_offset == Some(r) {
                        theme.bg_selected
                    } else {
                        theme.bg
                    };
                    screen.fill_rect(Rect::new(g_rect.x, y, g_rect.w, 1), Style::default().bg(row_bg));
                }
                let img_rows = vis_graph.len() as u32;
                let key = graph_geometry_key(
                    vis_graph,
                    g_rect.w as u32,
                    img_rows,
                    cell,
                    self.graph.max_lanes,
                    sel_offset,
                    colorspace,
                );
                if key != self.gfx.graph_key {
                    let img = render_graph_rgba(
                        vis_graph,
                        &GraphRenderSpec {
                            cols: g_rect.w as u32,
                            rows: img_rows,
                            cell,
                            max_lanes: self.graph.max_lanes,
                            selected_row: sel_offset,
                            palette: graph_pal.convert(colorspace),
                        },
                    );
                    let compressed = zlib::compress_zlib(&img.pixels);
                    let chunks = kitty::transmit_virtual(&TransmitOptions::direct(
                        ID_COMMIT_GRAPH,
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
                    let row_bg = if sel_offset == Some(r) {
                        Some(theme.bg_selected)
                    } else {
                        theme.surface_bg()
                    };
                    screen.put_kitty_placeholders_at_offset(
                        Rect::new(g_rect.x, g_rect.y + r as u16, g_rect.w, 1),
                        ID_COMMIT_GRAPH,
                        r,
                        row_bg,
                    );
                }
            } else {
                for (r, grow) in vis_graph.iter().enumerate() {
                    let y = g_rect.y + r as u16;
                    let is_sel = sel_offset == Some(r);
                    let row_bg = if is_sel {
                        theme.bg_selected
                    } else {
                        theme.bg
                    };
                    let node_col = grow.lane * 2;
                    let cells = render_graph_cells(grow, g_rect.w as usize);
                    for (c_idx, (ch, col_opt)) in cells.into_iter().enumerate() {
                        let is_node = c_idx == node_col;
                        let fg = if is_node && grow.is_head {
                            theme.warn
                        } else {
                            col_opt
                                .map(|cid| graph_pal.lane_color(cid))
                                .unwrap_or(theme.fg_dim)
                        };
                        let mut st = Style::default().fg(fg).bg(row_bg);
                        if is_node && (grow.is_head || is_sel) {
                            st = st.bold();
                        }
                        screen.set_cell(g_rect.x + c_idx as u16, y, ch.to_string(), st);
                    }
                }
            }
        }

        // 2. Render aligned tabular commit columns (matching log_view.lua).
        let tbl = self.layout.table_rect;
        for (r, commit) in vis_commits.iter().enumerate() {
            let y = tbl.y + r as u16;
            let is_sel = sel_offset == Some(r);
            let row_bg = if is_sel {
                theme.bg_selected
            } else {
                theme.bg
            };
            // Extend highlight across the 1-col separator between graph and table.
            screen.fill_rect(
                Rect::new(tbl.x.saturating_sub(1), y, tbl.w + 1, 1),
                Style::default().bg(row_bg),
            );

            let mut x = tbl.x;
            let right_edge = tbl.x + tbl.w;

            // Hash / jj Change ID (with jj shortest-unique-prefix highlighting!)
            if self.is_jj && commit.change_id_prefix_len > 0 {
                // Status glyph (`@` working copy, `×` conflict, `◆` immutable, `○` mutable)
                let (glyph, glyph_fg) = if commit.is_head {
                    ("@ ", theme.ok)
                } else if commit.is_conflict {
                    ("× ", theme.error)
                } else if commit.is_immutable {
                    ("◆ ", theme.accent)
                } else {
                    ("○ ", theme.fg_dim)
                };
                x += screen.put_str(
                    x,
                    y,
                    right_edge.saturating_sub(x),
                    glyph,
                    Style::default().fg(glyph_fg).bg(row_bg).bold(),
                );
                let byte_split = commit
                    .short_hash
                    .char_indices()
                    .nth(commit.change_id_prefix_len)
                    .map(|(i, _)| i)
                    .unwrap_or(commit.short_hash.len());
                let (prefix, rest) = commit.short_hash.split_at(byte_split);
                x += screen.put_str(
                    x,
                    y,
                    right_edge.saturating_sub(x),
                    prefix,
                    Style::default().fg(theme.accent_alt).bg(row_bg).bold(),
                );
                let pad_w = hash_w.saturating_sub(commit.change_id_prefix_len);
                let rest_s = format!("{rest:<pad_w$}  ");
                x += screen.put_str(
                    x,
                    y,
                    right_edge.saturating_sub(x),
                    &rest_s,
                    Style::default().fg(theme.fg_muted).bg(row_bg),
                );
            } else {
                let hash_s = format!("{:<width$}  ", commit.short_hash, width = hash_w);
                x += screen.put_str(
                    x,
                    y,
                    right_edge.saturating_sub(x),
                    &hash_s,
                    Style::default().fg(theme.warn).bg(row_bg),
                );
            }

            // Compact age
            let age_s = format!("{:>width$}  ", commit.age, width = age_w);
            x += screen.put_str(
                x,
                y,
                right_edge.saturating_sub(x),
                &age_s,
                Style::default().fg(theme.fg_muted).bg(row_bg),
            );

            // Author
            if show_author {
                let auth = truncate_dotted(&commit.author, author_w);
                let auth_s = format!("{:<width$}  ", auth, width = author_w);
                x += screen.put_str(
                    x,
                    y,
                    right_edge.saturating_sub(x),
                    &auth_s,
                    Style::default().fg(theme.fg_muted).bg(row_bg),
                );
            }

            // Colored ref pills (HEAD -> main, origin/main, tags) — capped at 50% of remaining width.
            if !commit.refs.is_empty() && right_edge > x + 12 {
                let avail = (right_edge - x) as usize;
                let budget = (avail * 50 / 100).max(20).min(avail.saturating_sub(8));
                let start_x = x;
                x += screen.put_str(
                    x,
                    y,
                    right_edge.saturating_sub(x),
                    "(",
                    Style::default().fg(theme.fg_dim).bg(row_bg),
                );
                for (ri, raw_ref) in commit.refs.iter().enumerate() {
                    let disp = raw_ref.replace("HEAD -> ", "HEAD → ");
                    let sep = if ri + 1 < commit.refs.len() { ", " } else { "" };
                    let used = (x - start_x) as usize;
                    if used + disp.chars().count() + sep.len() + 2 > budget {
                        let rem = budget.saturating_sub(used + 2);
                        if rem > 1 {
                            let tr = truncate_dotted(&disp, rem);
                            x += screen.put_str(
                                x,
                                y,
                                right_edge.saturating_sub(x),
                                &tr,
                                ref_style(raw_ref, theme, row_bg),
                            );
                        }
                        break;
                    }
                    x += screen.put_str(
                        x,
                        y,
                        right_edge.saturating_sub(x),
                        &disp,
                        ref_style(raw_ref, theme, row_bg),
                    );
                    if !sep.is_empty() {
                        x += screen.put_str(
                            x,
                            y,
                            right_edge.saturating_sub(x),
                            sep,
                            Style::default().fg(theme.fg_dim).bg(row_bg),
                        );
                    }
                }
                x += screen.put_str(
                    x,
                    y,
                    right_edge.saturating_sub(x),
                    ") ",
                    Style::default().fg(theme.fg_dim).bg(row_bg),
                );
            }

            // Jujutsu status pills (`conflict`, `divergent`, `empty`) before subject.
            if self.is_jj {
                if commit.is_conflict && right_edge > x + 10 {
                    x += screen.put_str(
                        x,
                        y,
                        right_edge.saturating_sub(x),
                        "[conflict] ",
                        Style::default().fg(theme.error).bg(row_bg).bold(),
                    );
                }
                if commit.is_divergent && right_edge > x + 11 {
                    x += screen.put_str(
                        x,
                        y,
                        right_edge.saturating_sub(x),
                        "[divergent] ",
                        Style::default().fg(theme.warn).bg(row_bg).bold(),
                    );
                }
                if commit.is_empty && right_edge > x + 8 {
                    x += screen.put_str(
                        x,
                        y,
                        right_edge.saturating_sub(x),
                        "(empty) ",
                        Style::default().fg(theme.fg_dim).bg(row_bg),
                    );
                }
            }

            // Subject
            let subj_st = if is_sel {
                Style::default().fg(theme.fg).bg(row_bg).bold()
            } else if self.is_jj && commit.subject == "(no description set)" {
                Style::default().fg(theme.fg_dim).bg(row_bg)
            } else {
                Style::default().fg(theme.fg).bg(row_bg)
            };
            screen.put_str(x, y, right_edge.saturating_sub(x), &commit.subject, subj_st);
        }

        // 3. Render Commit Details pane (right / bottom).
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
                "No commit selected",
                Style::default().fg(theme.fg_muted).bg(theme.bg_alt),
            );
            return;
        };

        let mut y = body.y;
        let max_y = body.y + body.h;
        let w = body.w.saturating_sub(1);
        let x0 = body.x + 1;

        // Full hash (or Change ID + Commit ID in Jujutsu)
        if y < max_y {
            if self.is_jj {
                let id_line = format!("Change {}  ·  Commit {}", det.hash, det.short_hash);
                screen.put_str(
                    x0,
                    y,
                    w,
                    &id_line,
                    Style::default().fg(theme.accent_alt).bg(theme.bg_alt).bold(),
                );
            } else {
                screen.put_str(
                    x0,
                    y,
                    w,
                    &det.hash,
                    Style::default().fg(theme.warn).bg(theme.bg_alt).bold(),
                );
            }
            y += 1;
        }
        // Refs
        if !det.refs.is_empty() && y < max_y {
            let mut rx = x0;
            for (i, r) in det.refs.iter().enumerate() {
                let disp = r.replace("HEAD -> ", "HEAD → ");
                rx += screen.put_str(
                    rx,
                    y,
                    (x0 + w).saturating_sub(rx),
                    &disp,
                    ref_style(r, theme, theme.bg_alt),
                );
                if i + 1 < det.refs.len() {
                    rx += screen.put_str(
                        rx,
                        y,
                        (x0 + w).saturating_sub(rx),
                        ", ",
                        Style::default().fg(theme.fg_dim).bg(theme.bg_alt),
                    );
                }
            }
            y += 1;
        }

        // Author / Date / Committer / Merge parents
        let mut draw_field = |label: &str, value: &str, y: &mut u16| {
            if *y >= max_y {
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
                Style::default().fg(theme.fg).bg(theme.bg_alt),
            );
            *y += 1;
        };

        let author_str = if det.author_email.is_empty() {
            det.author.clone()
        } else {
            format!("{} <{}>", det.author, det.author_email)
        };
        draw_field("Author", &author_str, &mut y);
        draw_field("Date", &det.author_date, &mut y);
        if det.committer != det.author || det.committer_email != det.author_email {
            let comm_str = format!("{} <{}>", det.committer, det.committer_email);
            draw_field("Commit", &comm_str, &mut y);
        }
        if det.parents.len() > 1 {
            let short_p: Vec<String> = det
                .parents
                .iter()
                .map(|p| p.chars().take(8).collect())
                .collect();
            draw_field("Merge", &short_p.join(" "), &mut y);
        }

        // Blank separator + commit message (subject + body, capped so file list always gets room).
        y += 1;
        let msg_budget = (body.h as usize / 3).clamp(2, 8);
        for (mi, line) in det.message_lines.iter().take(msg_budget).enumerate() {
            if y >= max_y {
                break;
            }
            let st = if mi == 0 {
                Style::default().fg(theme.accent).bg(theme.bg_alt).bold()
            } else {
                Style::default().fg(theme.fg).bg(theme.bg_alt)
            };
            screen.put_str(x0, y, w, line, st);
            y += 1;
        }
        if y < max_y {
            y += 1;
        }

        // Summary line: "N files changed  +added -removed"
        let total_add: usize = det.files.iter().map(|f| f.added).sum();
        let total_del: usize = det.files.iter().map(|f| f.removed).sum();
        if y < max_y {
            let summary = format!(
                "{} {} changed  ",
                det.files.len(),
                if det.files.len() == 1 { "file" } else { "files" }
            );
            let mut sx = x0;
            sx += screen.put_str(
                sx,
                y,
                w,
                &summary,
                Style::default().fg(theme.accent).bg(theme.bg_alt).bold(),
            );
            if !det.files.is_empty() {
                sx += screen.put_str(
                    sx,
                    y,
                    (x0 + w).saturating_sub(sx),
                    &format!("+{total_add} "),
                    Style::default().fg(theme.ok).bg(theme.bg_alt),
                );
                screen.put_str(
                    sx,
                    y,
                    (x0 + w).saturating_sub(sx),
                    &format!("-{total_del}"),
                    Style::default().fg(theme.error).bg(theme.bg_alt),
                );
            }
            y += 1;
        }

        // Changed files list
        let avail_rows = max_y.saturating_sub(y) as usize;
        if avail_rows == 0 || det.files.is_empty() {
            return;
        }
        if self.selected_file < self.details_scroll {
            self.details_scroll = self.selected_file;
        } else if self.selected_file >= self.details_scroll + avail_rows {
            self.details_scroll = self.selected_file + 1 - avail_rows;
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

        for row in 0..avail_rows {
            let idx = self.details_scroll + row;
            let Some(f) = det.files.get(idx) else { break };
            let ry = y + row as u16;
            let is_sel = self.focus == LogFocus::Details && idx == self.selected_file;
            let row_bg = if is_sel {
                theme.bg_selected
            } else {
                theme.bg_alt
            };
            screen.fill_rect(
                Rect::new(body.x, ry, body.w, 1),
                Style::default().bg(row_bg),
            );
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
                    (x0 + w).saturating_sub(fx),
                    &b_s,
                    Style::default().fg(theme.fg_dim).bg(row_bg),
                );
            } else {
                let a_s = format!("{:>width$} ", format!("+{}", f.added), width = add_w);
                let d_s = format!("{:<width$}  ", format!("-{}", f.removed), width = del_w);
                fx += screen.put_str(
                    fx,
                    ry,
                    (x0 + w).saturating_sub(fx),
                    &a_s,
                    Style::default().fg(theme.ok).bg(row_bg),
                );
                fx += screen.put_str(
                    fx,
                    ry,
                    (x0 + w).saturating_sub(fx),
                    &d_s,
                    Style::default().fg(theme.error).bg(row_bg),
                );
            }
            let display_path = match &f.old_path {
                Some(old) => format!("{old} → {}", f.path),
                None => f.path.clone(),
            };
            screen.put_str(
                fx,
                ry,
                (x0 + w).saturating_sub(fx),
                &display_path,
                Style::default()
                    .fg(if is_sel { theme.fg } else { theme.fg_muted })
                    .bg(row_bg),
            );
        }
    }
}

fn ref_style(raw: &str, theme: &Theme, bg: diffbandit_gfx::Rgb) -> Style {
    if raw == "HEAD" || raw.starts_with("HEAD -> ") {
        Style::default().fg(theme.ok).bg(bg).bold()
    } else if raw.starts_with("tag: ") {
        Style::default().fg(theme.warn).bg(bg).bold()
    } else if raw.contains('/') {
        Style::default().fg(theme.accent_alt).bg(bg)
    } else {
        Style::default().fg(theme.accent).bg(bg).bold()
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
