//! Unchanged-line folding (condensed view) and sparse display-row projection
//! for 2-way diffs and 3-way merges.
//!
//! Mirrors `diffbandit.nvim`'s `diff/fold.lua` and `util/rowmap.lua`:
//! - Pure range computation derives 1:1 matched unchanged gaps outside every
//!   hunk plus `context` lines (pairs for 2-way, triples for 3-way).
//! - [`RowMap`] maps between 1-based buffer lines and 1-based display rows in
//!   `O(log F)` (with an `O(1)` identity fast path when no folds are closed).
//! - [`project_hunks`] projects diff [`Hunk`]s into display-row space so
//!   connector renderers (Kitty ribbons & Unicode cells), overview minimaps,
//!   and scroll-lock physics work identically in folded and unfolded views.

use crate::{Hunk, HunkSide};

/// Configuration for unchanged-line folding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FoldOptions {
    /// Unchanged context lines preserved around each hunk (default `3`).
    pub context: usize,
    /// Minimum number of unchanged lines required to collapse into a fold
    /// (default `3`, clamped to `>= 2` so a fold always saves at least 1 row).
    pub min_lines: usize,
}

impl Default for FoldOptions {
    fn default() -> Self {
        Self {
            context: 3,
            min_lines: 3,
        }
    }
}

/// 1-based inclusive line interval `[start, end]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FoldRange {
    pub start: usize,
    pub end: usize,
}

impl FoldRange {
    #[inline]
    pub const fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }

    #[inline]
    pub const fn len(self) -> usize {
        if self.end >= self.start {
            self.end - self.start + 1
        } else {
            0
        }
    }

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.end < self.start
    }

    #[inline]
    pub const fn contains(self, line: usize) -> bool {
        line >= self.start && line <= self.end
    }

    #[inline]
    pub const fn overlaps(self, other: Self) -> bool {
        self.start <= other.end && other.start <= self.end
    }
}

/// One paired foldable unchanged span for a 2-way diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FoldPair {
    /// 0-based group index.
    pub id: usize,
    pub left: FoldRange,
    pub right: FoldRange,
    pub count: usize,
}

/// One tripled foldable unchanged span for a 3-way merge (`LOCAL | RESULT | REMOTE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FoldTriple {
    /// 0-based group index.
    pub id: usize,
    pub local: FoldRange,
    pub result: FoldRange,
    pub remote: FoldRange,
    pub count: usize,
}

#[inline]
fn hunk_side_zero_based(side: HunkSide, limit: usize) -> (usize, usize) {
    if side.count > 0 {
        let s = side.start.saturating_sub(1).min(limit);
        let e = s.saturating_add(side.count).min(limit);
        (s, e)
    } else {
        let p = side.start.min(limit);
        (p, p)
    }
}

/// Compute paired foldable unchanged spans for a 2-way diff.
///
/// Files with zero hunks stay unfolded so notices and identical files remain
/// visible.
pub fn compute_fold_pairs(
    hunks: &[Hunk],
    left_count: usize,
    right_count: usize,
    opts: FoldOptions,
) -> Vec<FoldPair> {
    if hunks.is_empty() {
        return Vec::new();
    }
    let min_lines = opts.min_lines.max(2);
    if left_count < min_lines || right_count < min_lines {
        return Vec::new();
    }

    let mut groups = Vec::new();
    let mut prev_l = 0usize;
    let mut prev_r = 0usize;

    let mut flush = |ls0: usize, le0: usize, rs0: usize, re0: usize| {
        let gap_l = le0.saturating_sub(ls0);
        let gap_r = re0.saturating_sub(rs0);
        if gap_l == 0 || gap_l != gap_r {
            return;
        }
        let run_l_start = ls0 + 1;
        let run_l_end = le0;
        let run_r_start = rs0 + 1;
        let run_r_end = re0;
        let has_above = run_l_start > 1 || run_r_start > 1;
        let has_below = run_l_end < left_count || run_r_end < right_count;
        let trim_top = if has_above { opts.context } else { 0 };
        let trim_bot = if has_below { opts.context } else { 0 };
        if gap_l >= trim_top.saturating_add(trim_bot).saturating_add(min_lines) {
            let fl_s = run_l_start + trim_top;
            let fl_e = run_l_end - trim_bot;
            let fr_s = run_r_start + trim_top;
            let fr_e = run_r_end - trim_bot;
            let count = fl_e - fl_s + 1;
            groups.push(FoldPair {
                id: groups.len(),
                left: FoldRange::new(fl_s, fl_e),
                right: FoldRange::new(fr_s, fr_e),
                count,
            });
        }
    };

    for h in hunks {
        let (s1, e1) = hunk_side_zero_based(h.left, left_count);
        let (s2, e2) = hunk_side_zero_based(h.right, right_count);
        flush(prev_l, s1, prev_r, s2);
        prev_l = prev_l.max(e1);
        prev_r = prev_r.max(e2);
    }
    flush(prev_l, left_count, prev_r, right_count);

    groups
}

/// 0-based unchanged run keyed by RESULT lines `[res_start, res_end)` paired
/// with the corresponding other side's starting 0-based line `other_start`.
#[derive(Debug, Clone, Copy)]
struct ResultUnchangedRun {
    res_start: usize,
    res_end: usize,
    other_start: usize,
}

fn unchanged_runs_by_result(
    hunks: &[Hunk],
    result_is_right: bool,
    other_count: usize,
    result_count: usize,
) -> Vec<ResultUnchangedRun> {
    let mut runs = Vec::with_capacity(hunks.len() + 1);
    let mut prev_other = 0usize;
    let mut prev_res = 0usize;

    for h in hunks {
        let (other_side, res_side) = if result_is_right {
            (h.left, h.right)
        } else {
            (h.right, h.left)
        };
        let (os, oe) = hunk_side_zero_based(other_side, other_count);
        let (rs, re) = hunk_side_zero_based(res_side, result_count);
        let gap_o = os.saturating_sub(prev_other);
        let gap_r = rs.saturating_sub(prev_res);
        if gap_r > 0 && gap_r == gap_o {
            runs.push(ResultUnchangedRun {
                res_start: prev_res,
                res_end: rs,
                other_start: prev_other,
            });
        }
        prev_other = prev_other.max(oe);
        prev_res = prev_res.max(re);
    }
    let gap_o = other_count.saturating_sub(prev_other);
    let gap_r = result_count.saturating_sub(prev_res);
    if gap_r > 0 && gap_r == gap_o {
        runs.push(ResultUnchangedRun {
            res_start: prev_res,
            res_end: result_count,
            other_start: prev_other,
        });
    }
    runs
}

/// Compute tripled foldable unchanged spans for a 3-way merge view.
///
/// - `left_hunks` compares `LOCAL` (left) vs `RESULT` (right).
/// - `right_hunks` compares `RESULT` (left) vs `REMOTE` (right).
///
/// Only collapses spans unchanged on BOTH pairs outside every hunk plus
/// `opts.context` lines.
pub fn compute_fold_triples(
    left_hunks: &[Hunk],
    right_hunks: &[Hunk],
    local_count: usize,
    result_count: usize,
    remote_count: usize,
    opts: FoldOptions,
) -> Vec<FoldTriple> {
    if left_hunks.is_empty() && right_hunks.is_empty() {
        return Vec::new();
    }
    let min_lines = opts.min_lines.max(2);
    if local_count < min_lines || result_count < min_lines || remote_count < min_lines {
        return Vec::new();
    }

    let left_runs = unchanged_runs_by_result(left_hunks, true, local_count, result_count);
    let right_runs = unchanged_runs_by_result(right_hunks, false, remote_count, result_count);

    let mut groups = Vec::new();
    let (mut i, mut j) = (0usize, 0usize);
    while i < left_runs.len() && j < right_runs.len() {
        let lr = left_runs[i];
        let rr = right_runs[j];
        let rs = lr.res_start.max(rr.res_start);
        let re = lr.res_end.min(rr.res_end);
        if rs < re {
            let len = re - rs;
            let ls = lr.other_start + (rs - lr.res_start);
            let ms = rr.other_start + (rs - rr.res_start);
            let run_r_s = rs + 1;
            let run_r_e = re;
            let run_l_s = ls + 1;
            let run_l_e = ls + len;
            let run_m_s = ms + 1;
            let run_m_e = ms + len;

            let has_above = run_r_s > 1 || run_l_s > 1 || run_m_s > 1;
            let has_below =
                run_r_e < result_count || run_l_e < local_count || run_m_e < remote_count;
            let trim_top = if has_above { opts.context } else { 0 };
            let trim_bot = if has_below { opts.context } else { 0 };

            if len >= trim_top.saturating_add(trim_bot).saturating_add(min_lines) {
                let fl_s = run_l_s + trim_top;
                let fl_e = run_l_e - trim_bot;
                let fr_s = run_r_s + trim_top;
                let fr_e = run_r_e - trim_bot;
                let fm_s = run_m_s + trim_top;
                let fm_e = run_m_e - trim_bot;
                let count = fr_e - fr_s + 1;
                groups.push(FoldTriple {
                    id: groups.len(),
                    local: FoldRange::new(fl_s, fl_e),
                    result: FoldRange::new(fr_s, fr_e),
                    remote: FoldRange::new(fm_s, fm_e),
                    count,
                });
            }
        }
        if lr.res_end <= rr.res_end {
            i += 1;
        } else {
            j += 1;
        }
    }

    groups
}

/// Build initial closed-state vector (`true` = closed, `false` = open) for
/// 2-way [`FoldPair`]s. Any group overlapping `open_left`/`open_right` or
/// containing any line in `keep_left`/`keep_right` starts open.
pub fn initial_pair_states(
    groups: &[FoldPair],
    open_left: &[FoldRange],
    open_right: &[FoldRange],
    keep_left: &[usize],
    keep_right: &[usize],
) -> Vec<bool> {
    groups
        .iter()
        .map(|g| {
            let keep = keep_left.iter().any(|&l| g.left.contains(l))
                || keep_right.iter().any(|&r| g.right.contains(r))
                || open_left.iter().any(|&iv| g.left.overlaps(iv))
                || open_right.iter().any(|&iv| g.right.overlaps(iv));
            !keep
        })
        .collect()
}

/// Build initial closed-state vector (`true` = closed, `false` = open) for
/// 3-way [`FoldTriple`]s using RESULT-side intervals and lines to keep open.
pub fn initial_triple_states(
    groups: &[FoldTriple],
    open_result: &[FoldRange],
    keep_result: &[usize],
) -> Vec<bool> {
    groups
        .iter()
        .map(|g| {
            let keep = keep_result.iter().any(|&r| g.result.contains(r))
                || open_result.iter().any(|&iv| g.result.overlaps(iv));
            !keep
        })
        .collect()
}

/// One closed fold stored inside a [`RowMap`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClosedFold {
    pub group_id: usize,
    pub start: usize, // 1-based inclusive
    pub end: usize,   // 1-based inclusive (`end > start`)
    /// Cumulative hidden lines (`sum(end - start)`) up to and including this fold.
    cum_hidden: usize,
}

impl ClosedFold {
    /// 1-based display row of this fold's banner line.
    #[inline]
    pub const fn banner_row(self) -> usize {
        let hidden_here = self.end - self.start;
        let prev_hidden = self.cum_hidden - hidden_here;
        self.start - prev_hidden
    }

    #[inline]
    pub const fn count(self) -> usize {
        self.end - self.start + 1
    }
}

/// Mapping result for a 1-based display row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowEntry {
    /// Unfolded 1-based buffer line.
    Line(usize),
    /// Collapsed fold banner representing `start..=end` (`count` lines).
    Fold {
        group_id: usize,
        start: usize,
        end: usize,
        count: usize,
    },
}

/// Sparse bidirectional map between 1-based buffer lines and 1-based display
/// rows for a single pane.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RowMap {
    folds: Vec<ClosedFold>,
    hidden_total: usize,
}

impl RowMap {
    /// Identity map (no closed folds; `row == line`).
    #[inline]
    pub const fn identity() -> Self {
        Self {
            folds: Vec::new(),
            hidden_total: 0,
        }
    }

    /// Construct a `RowMap` from `(group_id, FoldRange)` entries for all
    /// currently closed folds on one pane.
    pub fn from_closed(closed: impl IntoIterator<Item = (usize, FoldRange)>) -> Self {
        let mut raw: Vec<(usize, FoldRange)> = closed
            .into_iter()
            .filter(|(_, r)| r.start >= 1 && r.end > r.start)
            .collect();
        if raw.is_empty() {
            return Self::identity();
        }
        raw.sort_unstable_by_key(|(_, r)| r.start);

        let mut folds = Vec::with_capacity(raw.len());
        let mut hidden_acc = 0usize;
        let mut last_end = 0usize;
        for (group_id, r) in raw {
            if r.start <= last_end {
                continue;
            }
            hidden_acc += r.end - r.start;
            last_end = r.end;
            folds.push(ClosedFold {
                group_id,
                start: r.start,
                end: r.end,
                cum_hidden: hidden_acc,
            });
        }
        Self {
            folds,
            hidden_total: hidden_acc,
        }
    }

    #[inline]
    pub fn is_identity(&self) -> bool {
        self.folds.is_empty()
    }

    #[inline]
    pub fn closed_folds(&self) -> &[ClosedFold] {
        &self.folds
    }

    #[inline]
    pub fn closed_count(&self) -> usize {
        self.folds.len()
    }

    /// Total display rows occupied by a document of `line_count` buffer lines.
    #[inline]
    pub fn total_rows(&self, line_count: usize) -> usize {
        line_count.saturating_sub(self.hidden_total)
    }

    /// Return the closed fold covering 1-based buffer `line`, if any.
    pub fn fold_at_line(&self, line: usize) -> Option<ClosedFold> {
        if self.folds.is_empty() || line == 0 {
            return None;
        }
        let idx = self.folds.partition_point(|f| f.start <= line);
        if idx == 0 {
            return None;
        }
        let f = self.folds[idx - 1];
        (line <= f.end).then_some(f)
    }

    /// Convert a 1-based buffer line into its 1-based display row.
    /// Lines inside a closed fold map to that fold's banner row.
    pub fn line_to_row(&self, line: usize) -> usize {
        if line == 0 || self.folds.is_empty() {
            return line;
        }
        let idx = self.folds.partition_point(|f| f.start <= line);
        if idx == 0 {
            return line;
        }
        let f = self.folds[idx - 1];
        if line <= f.end {
            f.banner_row()
        } else {
            line - f.cum_hidden
        }
    }

    /// Convert a pure insertion/deletion origin anchor (`0` = before line 1,
    /// `k > 0` = below buffer line `k`) into its display-row anchor.
    #[inline]
    pub fn boundary_to_row(&self, origin: usize) -> usize {
        if origin == 0 {
            0
        } else {
            self.line_to_row(origin)
        }
    }

    /// Resolve a 1-based display row back to either an unfolded buffer line or
    /// a closed fold banner.
    pub fn row_to_entry(&self, row: usize) -> RowEntry {
        if row == 0 || self.folds.is_empty() {
            return RowEntry::Line(row);
        }
        let idx = self.folds.partition_point(|f| f.banner_row() <= row);
        if idx == 0 {
            return RowEntry::Line(row);
        }
        let f = self.folds[idx - 1];
        if f.banner_row() == row {
            RowEntry::Fold {
                group_id: f.group_id,
                start: f.start,
                end: f.end,
                count: f.count(),
            }
        } else {
            RowEntry::Line(row + f.cum_hidden)
        }
    }

    /// Canonical 1-based buffer line representing display `row` (for a closed
    /// fold banner, this is `fold.start`).
    #[inline]
    pub fn row_to_first_line(&self, row: usize) -> usize {
        match self.row_to_entry(row) {
            RowEntry::Line(l) => l,
            RowEntry::Fold { start, .. } => start,
        }
    }

    /// Normalize a 1-based buffer line so any line inside a closed fold snaps
    /// to that fold's `start` line.
    #[inline]
    pub fn normalize_line(&self, line: usize) -> usize {
        match self.fold_at_line(line) {
            Some(f) => f.start,
            None => line,
        }
    }
}

/// Project line-space [`Hunk`]s into display-row space using `left_map` and
/// `right_map`.
///
/// The projected hunks keep identical `index`, `kind`, and `count` values while
/// remapping `start` (or insertion boundary anchor when `count == 0`) so
/// connectors, minimaps, and scroll-lock operate seamlessly in display-row space.
pub fn project_hunks(hunks: &[Hunk], left_map: &RowMap, right_map: &RowMap) -> Vec<Hunk> {
    if left_map.is_identity() && right_map.is_identity() {
        return hunks.to_vec();
    }
    hunks
        .iter()
        .map(|h| {
            let left_start = if h.left.count > 0 {
                left_map.line_to_row(h.left.start)
            } else {
                left_map.boundary_to_row(h.left.start)
            };
            let right_start = if h.right.count > 0 {
                right_map.line_to_row(h.right.start)
            } else {
                right_map.boundary_to_row(h.right.start)
            };
            Hunk {
                index: h.index,
                kind: h.kind,
                left: HunkSide::new(left_start, h.left.count),
                right: HunkSide::new(right_start, h.right.count),
                sub_hunks: None,
                inner_spans: None,
                eol_change: h.eol_change,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{compute_hunks, text, DiffOptions};

    fn numbered_lines(n: usize) -> Vec<String> {
        (1..=n).map(|i| format!("line {i}")).collect()
    }

    #[test]
    fn zero_hunks_never_fold() {
        let lines = numbered_lines(30);
        let raw = text::to_text(&lines);
        let hunks = compute_hunks(&raw, &raw, DiffOptions::default());
        assert!(hunks.is_empty());
        assert!(compute_fold_pairs(&hunks, 30, 30, FoldOptions::default()).is_empty());
    }

    #[test]
    fn compute_pairs_respects_context_edges_and_min_lines() {
        let left = numbered_lines(30);
        let mut right = left.clone();
        // Change line 15 -> leaves 1..=14 above (14 lines, edge top -> trim bottom 3 => 1..=11)
        // and 16..=30 below (15 lines, edge bottom -> trim top 3 => 19..=30).
        right[14] = "CHANGED 15".to_string();
        let hunks = compute_hunks(
            &text::to_text(&left),
            &text::to_text(&right),
            DiffOptions::default(),
        );
        let pairs = compute_fold_pairs(&hunks, left.len(), right.len(), FoldOptions::default());
        assert_eq!(pairs.len(), 2);
        assert_eq!(pairs[0].left, FoldRange::new(1, 11));
        assert_eq!(pairs[0].right, FoldRange::new(1, 11));
        assert_eq!(pairs[0].count, 11);
        assert_eq!(pairs[1].left, FoldRange::new(19, 30));
        assert_eq!(pairs[1].right, FoldRange::new(19, 30));
        assert_eq!(pairs[1].count, 12);

        // Interior gap between two hunks trims BOTH top and bottom by context.
        let mut right2 = left.clone();
        right2[1] = "CHANGED 2".to_string();
        right2[18] = "CHANGED 19".to_string();
        // Gap is lines 3..=18 (16 lines). With context=3, trims to 6..=15 (10 lines).
        // Trailing gap is 20..=30 (11 lines), trims top 3 -> 23..=30 (8 lines).
        let hunks2 = compute_hunks(
            &text::to_text(&left),
            &text::to_text(&right2),
            DiffOptions::default(),
        );
        let pairs2 = compute_fold_pairs(&hunks2, left.len(), right2.len(), FoldOptions::default());
        assert_eq!(pairs2.len(), 2);
        assert_eq!(pairs2[0].left, FoldRange::new(6, 15));
        assert_eq!(pairs2[1].left, FoldRange::new(23, 30));

        // Increasing min_lines above 10 drops the 10-line and 8-line gaps.
        let pairs3 = compute_fold_pairs(
            &hunks2,
            left.len(),
            right2.len(),
            FoldOptions {
                context: 3,
                min_lines: 11,
            },
        );
        assert!(pairs3.is_empty());
    }

    #[test]
    fn compute_pairs_handles_pure_add_at_top_and_context_zero() {
        let left = numbered_lines(12);
        let mut right = vec!["ADDED 1".to_string(), "ADDED 2".to_string()];
        right.extend(left.clone());
        let hunks = compute_hunks(
            &text::to_text(&left),
            &text::to_text(&right),
            DiffOptions::default(),
        );
        assert_eq!(hunks.len(), 1);
        // Pure add before line 1: `has_above` must be true because right starts at 3!
        let pairs = compute_fold_pairs(&hunks, left.len(), right.len(), FoldOptions::default());
        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].left, FoldRange::new(4, 12));
        assert_eq!(pairs[0].right, FoldRange::new(6, 14));

        // With context=0, all 12 unchanged lines fold and boundary_to_row(0) stays 0.
        let pairs0 = compute_fold_pairs(
            &hunks,
            left.len(),
            right.len(),
            FoldOptions {
                context: 0,
                min_lines: 2,
            },
        );
        assert_eq!(pairs0.len(), 1);
        assert_eq!(pairs0[0].left, FoldRange::new(1, 12));
        assert_eq!(pairs0[0].right, FoldRange::new(3, 14));

        let lmap = RowMap::from_closed([(0, pairs0[0].left)]);
        let rmap = RowMap::from_closed([(0, pairs0[0].right)]);
        let proj = project_hunks(&hunks, &lmap, &rmap);
        assert_eq!(proj[0].left, HunkSide::new(0, 0));
        assert_eq!(proj[0].right, HunkSide::new(1, 2));
        assert_eq!(lmap.total_rows(12), 1);
        assert_eq!(rmap.total_rows(14), 3);
    }

    #[test]
    fn compute_pairs_pure_add_below_closed_fold_context_zero() {
        let left = numbered_lines(12);
        let mut right = left[..6].to_vec();
        right.push("INSERTED".to_string());
        right.extend_from_slice(&left[6..]);
        let hunks = compute_hunks(
            &text::to_text(&left),
            &text::to_text(&right),
            DiffOptions::default(),
        );
        assert_eq!(hunks.len(), 1);
        assert_eq!(hunks[0].left, HunkSide::new(6, 0));
        assert_eq!(hunks[0].right, HunkSide::new(7, 1));

        let pairs = compute_fold_pairs(
            &hunks,
            left.len(),
            right.len(),
            FoldOptions {
                context: 0,
                min_lines: 2,
            },
        );
        assert_eq!(pairs.len(), 2);
        let lmap = RowMap::from_closed(pairs.iter().map(|p| (p.id, p.left)));
        let rmap = RowMap::from_closed(pairs.iter().map(|p| (p.id, p.right)));
        let proj = project_hunks(&hunks, &lmap, &rmap);
        // Fold 0 collapses lines 1..=6 -> display row 1; insertion sits below row 1!
        assert_eq!(proj[0].left, HunkSide::new(1, 0));
        assert_eq!(proj[0].right, HunkSide::new(2, 1));
    }

    #[test]
    fn rowmap_bijection_and_project_hunks() {
        let map = RowMap::from_closed([
            (0, FoldRange::new(4, 8)),   // 5 lines -> row 4 (4 hidden)
            (1, FoldRange::new(12, 15)), // 4 lines -> row 8 (3 hidden, cum 7)
        ]);
        assert_eq!(map.total_rows(20), 13);

        for l in 1..=3 {
            assert_eq!(map.line_to_row(l), l);
            assert_eq!(map.row_to_entry(l), RowEntry::Line(l));
        }
        for l in 4..=8 {
            assert_eq!(map.line_to_row(l), 4);
            assert_eq!(map.normalize_line(l), 4);
        }
        assert_eq!(
            map.row_to_entry(4),
            RowEntry::Fold {
                group_id: 0,
                start: 4,
                end: 8,
                count: 5
            }
        );
        assert_eq!(map.line_to_row(9), 5);
        assert_eq!(map.row_to_entry(5), RowEntry::Line(9));
        assert_eq!(map.line_to_row(11), 7);
        assert_eq!(map.row_to_entry(7), RowEntry::Line(11));
        for l in 12..=15 {
            assert_eq!(map.line_to_row(l), 8);
        }
        assert_eq!(
            map.row_to_entry(8),
            RowEntry::Fold {
                group_id: 1,
                start: 12,
                end: 15,
                count: 4
            }
        );
        assert_eq!(map.line_to_row(16), 9);
        assert_eq!(map.row_to_entry(9), RowEntry::Line(16));
        assert_eq!(map.line_to_row(20), 13);
        assert_eq!(map.row_to_entry(13), RowEntry::Line(20));
    }

    #[test]
    fn compute_triples_intersects_local_and_remote_hunks() {
        let base = numbered_lines(40);
        let mut local = base.clone();
        let mut remote = base.clone();
        // Local changes line 5; remote changes line 25 -> result keeps base on both
        // for a clean test of independent hunks on left and right pairs.
        local[4] = "LOCAL 5".to_string();
        remote[24] = "REMOTE 25".to_string();
        let left_hunks = compute_hunks(
            &text::to_text(&local),
            &text::to_text(&base),
            DiffOptions::default(),
        );
        let right_hunks = compute_hunks(
            &text::to_text(&base),
            &text::to_text(&remote),
            DiffOptions::default(),
        );

        let triples = compute_fold_triples(
            &left_hunks,
            &right_hunks,
            local.len(),
            base.len(),
            remote.len(),
            FoldOptions::default(),
        );
        // 1..=4 (len 4, trim bottom 3 -> len 1 < 3, skipped)
        // 6..=24 (len 19, trim top 3 & bot 3 -> 9..=21, len 13)
        // 26..=40 (len 15, trim top 3 -> 29..=40, len 12)
        assert_eq!(triples.len(), 2);
        assert_eq!(triples[0].result, FoldRange::new(9, 21));
        assert_eq!(triples[0].local, FoldRange::new(9, 21));
        assert_eq!(triples[0].remote, FoldRange::new(9, 21));
        assert_eq!(triples[1].result, FoldRange::new(29, 40));
        assert_eq!(triples[1].local, FoldRange::new(29, 40));
        assert_eq!(triples[1].remote, FoldRange::new(29, 40));
    }
}
