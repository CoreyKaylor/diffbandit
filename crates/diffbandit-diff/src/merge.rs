//! Three-way merge region model and IntelliJ's "Resolve simple conflicts"
//! (`MergeResolveUtil.tryResolve`, `SimpleHelper` from `intellij-community`
//! `platform/util/diff`, Apache-2.0).

use crate::range::{strip_whitespace, MergeRange};
use crate::text;
use crate::word_diff::{compare_merge, MergeWordPolicy};
use crate::{compute_hunks_from_lines, DiffOptions, Hunk};

/// Options for simple conflict resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SimpleResolveOptions {
    /// Run a second whitespace-ignoring pass when the strict pass collides
    /// (default: `true`).
    pub ignore_whitespace: bool,
}

impl Default for SimpleResolveOptions {
    fn default() -> Self {
        Self {
            ignore_whitespace: true,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct MergeType {
    left: bool,
    right: bool,
    conflict: bool,
}

fn try_policy(left: &str, base: &str, right: &str, policy: MergeWordPolicy) -> Option<String> {
    let slice = |r: MergeRange, side: u8| -> &str {
        match side {
            1 => &left[r.start1..r.end1],
            2 => &base[r.start2..r.end2],
            3 => &right[r.start3..r.end3],
            _ => unreachable!(),
        }
    };

    let is_empty = |r: MergeRange, side: u8| -> bool {
        match side {
            1 => r.start1 == r.end1,
            2 => r.start2 == r.end2,
            3 => r.start3 == r.end3,
            _ => unreachable!(),
        }
    };

    let equal = |r: MergeRange, side1: u8, side2: u8, pol: MergeWordPolicy| -> bool {
        let a = slice(r, side1);
        let b = slice(r, side2);
        match pol {
            MergeWordPolicy::IgnoreWhitespace => strip_whitespace(a) == strip_whitespace(b),
            MergeWordPolicy::Default => a == b,
        }
    };

    let merge_type = |r: MergeRange, pol: MergeWordPolicy| -> MergeType {
        let left_empty = is_empty(r, 1);
        let base_empty = is_empty(r, 2);
        let right_empty = is_empty(r, 3);

        if base_empty {
            if left_empty {
                return MergeType {
                    right: true,
                    ..Default::default()
                };
            }
            if right_empty {
                return MergeType {
                    left: true,
                    ..Default::default()
                };
            }
            if equal(r, 1, 3, pol) {
                return MergeType {
                    left: true,
                    right: true,
                    conflict: false,
                };
            }
            return MergeType {
                left: true,
                right: true,
                conflict: true,
            };
        }

        if left_empty && right_empty {
            return MergeType {
                left: true,
                right: true,
                conflict: false,
            };
        }

        let unchanged_left = equal(r, 2, 1, pol);
        let unchanged_right = equal(r, 2, 3, pol);
        if unchanged_left && unchanged_right {
            return MergeType::default();
        }
        if unchanged_left {
            return MergeType {
                right: true,
                ..Default::default()
            };
        }
        if unchanged_right {
            return MergeType {
                left: true,
                ..Default::default()
            };
        }
        if equal(r, 1, 3, pol) {
            return MergeType {
                left: true,
                right: true,
                conflict: false,
            };
        }
        MergeType {
            left: true,
            right: true,
            conflict: true,
        }
    };

    let mut out = String::with_capacity(base.len().max(left.len()).max(right.len()));
    let (mut last1, mut last2, mut last3) = (0, 0, 0);

    let mut next_range = |e1: usize, e2: usize, e3: usize| -> MergeRange {
        let r = MergeRange::new(last1, e1, last2, e2, last3, e3);
        last1 = e1;
        last2 = e2;
        last3 = e3;
        r
    };

    let append_base = |out: &mut String, r: MergeRange| {
        if r.is_empty() {
            return;
        }
        if equal(r, 2, 1, MergeWordPolicy::Default) && equal(r, 2, 3, MergeWordPolicy::Default) {
            out.push_str(slice(r, 2));
            return;
        }
        let t = merge_type(r, MergeWordPolicy::Default);
        if t.left {
            out.push_str(slice(r, 1));
        } else if t.right {
            out.push_str(slice(r, 3));
        } else {
            out.push_str(slice(r, 2));
        }
    };

    let append_conflict = |out: &mut String, r: MergeRange| -> bool {
        let t = merge_type(r, policy);
        if t.conflict || !(t.left || t.right) {
            return false;
        }
        out.push_str(if t.left { slice(r, 1) } else { slice(r, 3) });
        true
    };

    for fragment in compare_merge(left, base, right, policy) {
        let before = next_range(fragment.start1, fragment.start2, fragment.start3);
        append_base(&mut out, before);
        let conflict = next_range(fragment.end1, fragment.end2, fragment.end3);
        if !append_conflict(&mut out, conflict) {
            return None;
        }
    }
    let tail = next_range(left.len(), base.len(), right.len());
    append_base(&mut out, tail);
    Some(out)
}

/// `MergeResolveUtil.tryResolve`: attempt to resolve a three-way conflict at
/// the word level (strict pass, then optional whitespace-ignoring pass).
///
/// Parameter order matches IntelliJ's `tryResolve(left, base, right)`.
/// Returns `Some(merged)` when every word change is non-colliding, or `None`
/// when a real conflict remains.
pub fn resolve_text(
    left: &str,
    base: &str,
    right: &str,
    opts: SimpleResolveOptions,
) -> Option<String> {
    if let Some(resolved) = try_policy(left, base, right, MergeWordPolicy::Default) {
        return Some(resolved);
    }
    if opts.ignore_whitespace {
        return try_policy(left, base, right, MergeWordPolicy::IgnoreWhitespace);
    }
    None
}

/// Resolve one conflict given each side's lines (`base`, `local`, `remote`).
pub fn resolve_lines<S1: AsRef<str>, S2: AsRef<str>, S3: AsRef<str>>(
    base_lines: &[S1],
    local_lines: &[S2],
    remote_lines: &[S3],
    opts: SimpleResolveOptions,
) -> Option<Vec<String>> {
    let resolved = resolve_text(
        &text::to_text(local_lines),
        &text::to_text(base_lines),
        &text::to_text(remote_lines),
        opts,
    )?;
    if resolved.is_empty() {
        return Some(Vec::new());
    }
    let trimmed = resolved.strip_suffix('\n')?;
    Some(trimmed.split('\n').map(String::from).collect())
}

// --- Three-way region model -------------------------------------------------

/// Which side owns a non-conflicting change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MergeSide {
    Local,
    Remote,
}

/// A conflicting region where local and remote hunks overlap in base lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictRegion {
    pub base_start: usize,
    pub base_count: usize,
    pub result_start: usize,
    pub result_count: usize,
    pub local_hunk: Hunk,
    pub remote_hunk: Hunk,
    pub local_replacement: Vec<String>,
    pub remote_replacement: Vec<String>,
}

/// A non-conflicting change from one side only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NonConflictingChange {
    pub side: MergeSide,
    pub base_start: usize,
    pub base_count: usize,
    pub hunk: Hunk,
    pub replacement: Vec<String>,
}

/// Full 3-way merge decomposition of `(base, local, remote)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeRegions {
    pub conflicts: Vec<ConflictRegion>,
    pub non_conflicting: Vec<NonConflictingChange>,
    pub local_hunks: Vec<Hunk>,
    pub remote_hunks: Vec<Hunk>,
}

#[inline]
fn hunk_base_start(hunk: &Hunk) -> usize {
    hunk.left.start
}

#[inline]
fn hunk_base_end(hunk: &Hunk) -> usize {
    if hunk.left.count == 0 {
        hunk.left.start
    } else {
        hunk.left.start + hunk.left.count - 1
    }
}

#[inline]
fn ranges_overlap(left: &Hunk, right: &Hunk) -> bool {
    hunk_base_start(left) <= hunk_base_end(right) && hunk_base_start(right) <= hunk_base_end(left)
}

#[inline]
fn merged_base_count(left: &Hunk, right: &Hunk, start_row: usize, end_row: usize) -> usize {
    if left.left.count == 0 && right.left.count == 0 {
        0
    } else {
        (end_row + 1).saturating_sub(start_row)
    }
}

/// Build conflicting and non-conflicting regions for a 3-way merge.
pub fn build_regions<S1: AsRef<str>, S2: AsRef<str>, S3: AsRef<str>>(
    base_lines: &[S1],
    local_lines: &[S2],
    remote_lines: &[S3],
    opts: DiffOptions,
) -> MergeRegions {
    let local_hunks = compute_hunks_from_lines(base_lines, local_lines, opts, None);
    let remote_hunks = compute_hunks_from_lines(base_lines, remote_lines, opts, None);

    let mut local_conflicted = vec![false; local_hunks.len()];
    let mut remote_conflicted = vec![false; remote_hunks.len()];
    let mut conflicts = Vec::new();

    for (li, lh) in local_hunks.iter().enumerate() {
        for (ri, rh) in remote_hunks.iter().enumerate() {
            if ranges_overlap(lh, rh) {
                local_conflicted[li] = true;
                remote_conflicted[ri] = true;
                let start_row = hunk_base_start(lh).min(hunk_base_start(rh));
                let end_row = hunk_base_end(lh).max(hunk_base_end(rh));
                let base_count = merged_base_count(lh, rh, start_row, end_row);
                conflicts.push(ConflictRegion {
                    base_start: start_row,
                    base_count,
                    result_start: start_row,
                    result_count: base_count,
                    local_hunk: lh.clone(),
                    remote_hunk: rh.clone(),
                    local_replacement: text::copy_range(local_lines, lh.right.start, lh.right.count),
                    remote_replacement: text::copy_range(
                        remote_lines,
                        rh.right.start,
                        rh.right.count,
                    ),
                });
            }
        }
    }

    conflicts.sort_by_key(|c| c.base_start);

    let mut non_conflicting = Vec::new();
    for (i, h) in local_hunks.iter().enumerate() {
        if !local_conflicted[i] {
            non_conflicting.push(NonConflictingChange {
                side: MergeSide::Local,
                base_start: hunk_base_start(h),
                base_count: h.left.count,
                replacement: text::copy_range(local_lines, h.right.start, h.right.count),
                hunk: h.clone(),
            });
        }
    }
    for (i, h) in remote_hunks.iter().enumerate() {
        if !remote_conflicted[i] {
            non_conflicting.push(NonConflictingChange {
                side: MergeSide::Remote,
                base_start: hunk_base_start(h),
                base_count: h.left.count,
                replacement: text::copy_range(remote_lines, h.right.start, h.right.count),
                hunk: h.clone(),
            });
        }
    }
    // Bottom-to-top order for safe sequential application.
    non_conflicting.sort_by_key(|a| std::cmp::Reverse(a.base_start));

    MergeRegions {
        conflicts,
        non_conflicting,
        local_hunks,
        remote_hunks,
    }
}

/// Group of overlapping [`ConflictRegion`]s sharing a base line range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictCluster {
    pub start: usize,
    pub count: usize,
    pub indices: Vec<usize>,
}

impl ConflictCluster {
    pub fn key(&self) -> String {
        format!("{}:{}", self.start, self.count)
    }
}

#[inline]
fn hunk_span(start: usize, count: usize) -> (usize, usize) {
    if count > 0 {
        (start, start + count - 1)
    } else {
        (start, start)
    }
}

/// Group conflict regions whose base ranges overlap.
pub fn cluster_conflicts(conflicts: &[ConflictRegion]) -> Vec<ConflictCluster> {
    let mut order: Vec<usize> = (0..conflicts.len()).collect();
    order.sort_by_key(|&i| conflicts[i].base_start);

    struct Acc {
        first: usize,
        last: usize,
        has_lines: bool,
        indices: Vec<usize>,
    }

    let mut accs: Vec<Acc> = Vec::new();
    for idx in order {
        let r = &conflicts[idx];
        let (first, last) = hunk_span(r.base_start, r.base_count);
        if let Some(cur) = accs.last_mut().filter(|c| first <= c.last) {
            cur.last = cur.last.max(last);
            cur.has_lines = cur.has_lines || r.base_count > 0;
            cur.indices.push(idx);
        } else {
            accs.push(Acc {
                first,
                last,
                has_lines: r.base_count > 0,
                indices: vec![idx],
            });
        }
    }

    accs.into_iter()
        .map(|a| ConflictCluster {
            start: a.first,
            count: if a.has_lines {
                a.last - a.first + 1
            } else {
                0
            },
            indices: a.indices,
        })
        .collect()
}

/// Reconstruct one side's lines for the base region `(start, count)`.
/// Returns `None` if a hunk reaches outside the region.
pub fn side_lines<S1: AsRef<str>, S2: AsRef<str>>(
    base_lines: &[S1],
    side: &[S2],
    hunks: &[Hunk],
    start: usize,
    count: usize,
) -> Option<Vec<String>> {
    let last = if count > 0 { start + count - 1 } else { start };
    let mut out = Vec::new();
    let mut cursor = if count > 0 { start } else { start + 1 };

    let copy_base = |out: &mut Vec<String>, from: usize, to: usize| {
        if from <= to {
            for i in from..=to {
                let s = if i >= 1 && i <= base_lines.len() {
                    base_lines[i - 1].as_ref()
                } else {
                    ""
                };
                out.push(s.to_string());
            }
        }
    };

    for hunk in hunks {
        let hs = hunk.left.start;
        let hc = hunk.left.count;
        let (first, hl) = hunk_span(hs, hc);
        if first <= last && start <= hl {
            if hc > 0 {
                if count == 0 || hs < start || hl > last {
                    return None;
                }
                if hs > 0 {
                    copy_base(&mut out, cursor, hs - 1);
                }
                cursor = hs + hc;
            } else {
                if count == 0 && hs != start {
                    return None;
                }
                copy_base(&mut out, cursor, hs);
                cursor = hs + 1;
            }
            for i in hunk.right.start..(hunk.right.start + hunk.right.count) {
                let s = if i >= 1 && i <= side.len() {
                    side[i - 1].as_ref()
                } else {
                    ""
                };
                out.push(s.to_string());
            }
        }
    }
    copy_base(&mut out, cursor, last);
    Some(out)
}

/// Planned simple resolution edit in current result coordinates (bottom-to-top).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedResolution {
    pub start: usize,
    pub count: usize,
    pub replacement: Vec<String>,
    pub cluster: ConflictCluster,
}

/// Output of [`plan_simple_resolutions`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimpleResolvePlan {
    pub edits: Vec<PlannedResolution>,
    pub clusters: Vec<ConflictCluster>,
    pub touched: usize,
    pub not_simple: usize,
}

fn guard_extent(start: usize, count: usize) -> (i64, i64) {
    // Doubled coordinates to avoid floating point: `x.5` -> `2*x + 1`.
    let s = start as i64;
    if count > 0 {
        (2 * s - 1, 2 * (s + count as i64 - 1) + 1)
    } else {
        (2 * s - 1, 2 * s + 3)
    }
}

fn hunk_extent(start: usize, count: usize) -> (i64, i64) {
    let s = start as i64;
    if count > 0 {
        (2 * s, 2 * (s + count as i64 - 1))
    } else {
        (2 * s + 1, 2 * s + 1)
    }
}

/// Plan simple conflict resolutions against the current `result_lines`.
pub fn plan_simple_resolutions<S1: AsRef<str>, S2: AsRef<str>, S3: AsRef<str>, S4: AsRef<str>>(
    base_lines: &[S1],
    local_lines: &[S2],
    remote_lines: &[S3],
    result_lines: &[S4],
    regions: &MergeRegions,
    diff_opts: DiffOptions,
    resolve_opts: SimpleResolveOptions,
) -> SimpleResolvePlan {
    let clusters = cluster_conflicts(&regions.conflicts);
    let result_hunks = compute_hunks_from_lines(base_lines, result_lines, diff_opts, None);

    let mut edits = Vec::new();
    let mut touched = 0;
    let mut not_simple = 0;

    for cluster in &clusters {
        let (g_first, g_last) = guard_extent(cluster.start, cluster.count);
        let mut offset: isize = 0;
        let mut is_touched = false;
        for h in &result_hunks {
            let (h_first, h_last) = hunk_extent(h.left.start, h.left.count);
            let h_delta = h.right.count as isize - h.left.count as isize;
            if h_last < g_first {
                offset += h_delta;
            } else if h_first <= g_last {
                is_touched = true;
            }
        }

        if is_touched {
            touched += 1;
            continue;
        }

        let base_part = text::copy_range(base_lines, cluster.start, cluster.count);
        let local_part = side_lines(
            base_lines,
            local_lines,
            &regions.local_hunks,
            cluster.start,
            cluster.count,
        );
        let remote_part = side_lines(
            base_lines,
            remote_lines,
            &regions.remote_hunks,
            cluster.start,
            cluster.count,
        );

        let resolved = match (local_part, remote_part) {
            (Some(lp), Some(rp)) => resolve_lines(&base_part, &lp, &rp, resolve_opts),
            _ => None,
        };

        if let Some(replacement) = resolved {
            edits.push(PlannedResolution {
                start: (cluster.start as isize + offset) as usize,
                count: cluster.count,
                replacement,
                cluster: cluster.clone(),
            });
        } else {
            not_simple += 1;
        }
    }

    edits.sort_by_key(|a| std::cmp::Reverse(a.start));

    SimpleResolvePlan {
        edits,
        clusters,
        touched,
        not_simple,
    }
}

// --- Stateful 3-way MergeDocument reducer -----------------------------------

/// Resolution status of one clustered conflict in a [`MergeDocument`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConflictChoice {
    Unresolved,
    Local,
    Remote,
    BothLocalFirst,
    BothRemoteFirst,
    SimpleResolved,
    Manual,
}

impl ConflictChoice {
    #[inline]
    pub const fn is_resolved(self) -> bool {
        !matches!(self, Self::Unresolved)
    }
}

/// One clustered conflict tracked in live `result` coordinates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeConflictSlot {
    pub index: usize,
    pub base_start: usize,
    pub base_count: usize,
    pub result_start: usize,
    pub result_count: usize,
    pub base_lines: Vec<String>,
    pub local_lines: Vec<String>,
    pub remote_lines: Vec<String>,
    pub choice: ConflictChoice,
}

/// Summary returned by [`MergeDocument::resolve_all_simple`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SimpleResolveSummary {
    pub resolved: usize,
    pub skipped_already_resolved: usize,
    pub remaining: usize,
}

#[derive(Debug, Clone)]
struct MergeSnapshot {
    result_lines: Vec<String>,
    slots: Vec<MergeConflictSlot>,
}

/// Stateful 3-way merge session model with undo/redo, conflict resolution
/// actions, word-level IntelliJ simple-conflict resolution, and live left/right
/// diff hunks for dual-connector rendering.
#[derive(Debug, Clone)]
pub struct MergeDocument {
    pub base_lines: Vec<String>,
    pub local_lines: Vec<String>,
    pub remote_lines: Vec<String>,
    pub result_lines: Vec<String>,
    pub format: text::TextFormat,
    pub diff_opts: DiffOptions,
    pub regions: MergeRegions,
    pub slots: Vec<MergeConflictSlot>,
    undo_stack: Vec<MergeSnapshot>,
    redo_stack: Vec<MergeSnapshot>,
}

impl MergeDocument {
    /// Build a 3-way merge document starting from `base` with all
    /// non-conflicting local and remote changes already applied cleanly.
    pub fn new(base_text: &str, local_text: &str, remote_text: &str, diff_opts: DiffOptions) -> Self {
        let (base_lines, base_fmt) = text::decode(base_text);
        let (local_lines, local_fmt) = text::decode(local_text);
        let (remote_lines, remote_fmt) = text::decode(remote_text);
        let format = if !base_text.is_empty() {
            base_fmt
        } else if !local_text.is_empty() {
            local_fmt
        } else {
            remote_fmt
        };

        let regions = build_regions(&base_lines, &local_lines, &remote_lines, diff_opts);
        let mut result_lines = base_lines.clone();
        // `regions.non_conflicting` is already sorted bottom-to-top.
        for change in &regions.non_conflicting {
            result_lines = text::replace_range(
                &result_lines,
                change.base_start,
                change.base_count,
                &change.replacement,
            );
        }

        let clusters = cluster_conflicts(&regions.conflicts);
        let mut slots = Vec::with_capacity(clusters.len());
        for (index, cluster) in clusters.iter().enumerate() {
            // Compute cumulative line delta of non-conflicting changes strictly
            // preceding this cluster in base coordinates.
            let mut offset: isize = 0;
            for change in &regions.non_conflicting {
                let c_end = if change.base_count == 0 {
                    change.base_start
                } else {
                    change.base_start + change.base_count - 1
                };
                if c_end < cluster.start
                    || (change.base_count == 0 && change.base_start < cluster.start)
                {
                    offset += change.replacement.len() as isize - change.base_count as isize;
                }
            }
            let result_start = (cluster.start as isize + offset).max(0) as usize;
            let base_part = text::copy_range(&base_lines, cluster.start, cluster.count);
            let local_part = side_lines(
                &base_lines,
                &local_lines,
                &regions.local_hunks,
                cluster.start,
                cluster.count,
            )
            .unwrap_or_else(|| {
                cluster
                    .indices
                    .first()
                    .map(|&i| regions.conflicts[i].local_replacement.clone())
                    .unwrap_or_default()
            });
            let remote_part = side_lines(
                &base_lines,
                &remote_lines,
                &regions.remote_hunks,
                cluster.start,
                cluster.count,
            )
            .unwrap_or_else(|| {
                cluster
                    .indices
                    .first()
                    .map(|&i| regions.conflicts[i].remote_replacement.clone())
                    .unwrap_or_default()
            });

            slots.push(MergeConflictSlot {
                index,
                base_start: cluster.start,
                base_count: cluster.count,
                result_start,
                result_count: cluster.count,
                base_lines: base_part,
                local_lines: local_part,
                remote_lines: remote_part,
                choice: ConflictChoice::Unresolved,
            });
        }

        Self {
            base_lines,
            local_lines,
            remote_lines,
            result_lines,
            format,
            diff_opts,
            regions,
            slots,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        }
    }

    pub fn unresolved_count(&self) -> usize {
        self.slots.iter().filter(|s| !s.choice.is_resolved()).count()
    }

    pub fn is_resolved(&self) -> bool {
        self.unresolved_count() == 0
    }

    pub fn result_text(&self) -> String {
        text::encode(&self.result_lines, self.format)
    }

    /// Live hunks between the left (`local`) pane and the center (`result`) pane.
    pub fn left_diff_hunks(&self) -> Vec<Hunk> {
        compute_hunks_from_lines(&self.local_lines, &self.result_lines, self.diff_opts, None)
    }

    /// Live hunks between the center (`result`) pane and the right (`remote`) pane.
    pub fn right_diff_hunks(&self) -> Vec<Hunk> {
        compute_hunks_from_lines(&self.result_lines, &self.remote_lines, self.diff_opts, None)
    }

    fn push_undo(&mut self) {
        self.undo_stack.push(MergeSnapshot {
            result_lines: self.result_lines.clone(),
            slots: self.slots.clone(),
        });
        if self.undo_stack.len() > 64 {
            self.undo_stack.remove(0);
        }
        self.redo_stack.clear();
    }

    fn apply_slot_inner(
        &mut self,
        slot_idx: usize,
        replacement: &[String],
        choice: ConflictChoice,
    ) -> bool {
        let Some(slot) = self.slots.get(slot_idx) else {
            return false;
        };
        let old_start = slot.result_start;
        let old_count = slot.result_count;
        let new_count = replacement.len();
        let delta = new_count as isize - old_count as isize;

        self.result_lines =
            text::replace_range(&self.result_lines, old_start, old_count, replacement);

        let new_start = match (old_count == 0, new_count == 0) {
            (true, false) => old_start + 1,
            (false, true) => old_start.saturating_sub(1),
            _ => old_start,
        };

        if let Some(slot) = self.slots.get_mut(slot_idx) {
            slot.result_start = new_start;
            slot.result_count = new_count;
            slot.choice = choice;
        }
        for s in self.slots.iter_mut().skip(slot_idx + 1) {
            s.result_start = (s.result_start as isize + delta).max(0) as usize;
        }
        true
    }

    pub fn accept_local(&mut self, slot_idx: usize) -> bool {
        let Some(rep) = self.slots.get(slot_idx).map(|s| s.local_lines.clone()) else {
            return false;
        };
        self.push_undo();
        self.apply_slot_inner(slot_idx, &rep, ConflictChoice::Local)
    }

    pub fn accept_remote(&mut self, slot_idx: usize) -> bool {
        let Some(rep) = self.slots.get(slot_idx).map(|s| s.remote_lines.clone()) else {
            return false;
        };
        self.push_undo();
        self.apply_slot_inner(slot_idx, &rep, ConflictChoice::Remote)
    }

    pub fn accept_both(&mut self, slot_idx: usize, local_first: bool) -> bool {
        let Some(slot) = self.slots.get(slot_idx) else {
            return false;
        };
        let mut rep = Vec::with_capacity(slot.local_lines.len() + slot.remote_lines.len());
        if local_first {
            rep.extend(slot.local_lines.iter().cloned());
            rep.extend(slot.remote_lines.iter().cloned());
        } else {
            rep.extend(slot.remote_lines.iter().cloned());
            rep.extend(slot.local_lines.iter().cloned());
        }
        let choice = if local_first {
            ConflictChoice::BothLocalFirst
        } else {
            ConflictChoice::BothRemoteFirst
        };
        self.push_undo();
        self.apply_slot_inner(slot_idx, &rep, choice)
    }

    pub fn reset_conflict(&mut self, slot_idx: usize) -> bool {
        let Some(rep) = self.slots.get(slot_idx).map(|s| s.base_lines.clone()) else {
            return false;
        };
        self.push_undo();
        self.apply_slot_inner(slot_idx, &rep, ConflictChoice::Unresolved)
    }

    /// Apply an arbitrary line-range replacement in `result` coordinates (e.g.
    /// pulling a non-conflicting change from `LOCAL` or `REMOTE` into `RESULT`)
    /// with full undo/redo support and automatic conflict-slot coordinate shifting.
    pub fn apply_result_range(
        &mut self,
        start: usize,
        count: usize,
        replacement: &[String],
    ) -> bool {
        self.push_undo();
        let new_count = replacement.len();
        let delta = new_count as isize - count as isize;
        self.result_lines = text::replace_range(&self.result_lines, start, count, replacement);

        let edit_end = if count > 0 {
            start + count - 1
        } else {
            start
        };
        for slot in &mut self.slots {
            if slot.result_count == 0 {
                if slot.result_start > edit_end
                    || (count == 0 && slot.result_start > start)
                {
                    slot.result_start = (slot.result_start as isize + delta).max(0) as usize;
                }
            } else {
                let s_end = slot.result_start + slot.result_count - 1;
                if slot.result_start > edit_end
                    || (count == 0 && slot.result_start > start)
                {
                    slot.result_start = (slot.result_start as isize + delta).max(1) as usize;
                } else if s_end >= start && slot.result_start <= edit_end {
                    slot.result_count = (slot.result_count as isize + delta).max(0) as usize;
                    slot.choice = ConflictChoice::Manual;
                }
            }
        }
        true
    }

    /// Attempt IntelliJ word-level simple resolution on a single conflict slot.
    pub fn resolve_simple(&mut self, slot_idx: usize, opts: SimpleResolveOptions) -> bool {
        let Some(slot) = self.slots.get(slot_idx) else {
            return false;
        };
        let Some(rep) = resolve_lines(&slot.base_lines, &slot.local_lines, &slot.remote_lines, opts)
        else {
            return false;
        };
        self.push_undo();
        self.apply_slot_inner(slot_idx, &rep, ConflictChoice::SimpleResolved)
    }

    /// Attempt IntelliJ word-level simple resolution on every currently
    /// unresolved conflict slot as a single undoable step.
    pub fn resolve_all_simple(&mut self, opts: SimpleResolveOptions) -> SimpleResolveSummary {
        let mut planned: Vec<(usize, Vec<String>)> = Vec::new();
        let mut skipped = 0;
        let mut remaining = 0;

        for (idx, slot) in self.slots.iter().enumerate() {
            if slot.choice.is_resolved() {
                skipped += 1;
                continue;
            }
            if let Some(rep) =
                resolve_lines(&slot.base_lines, &slot.local_lines, &slot.remote_lines, opts)
            {
                planned.push((idx, rep));
            } else {
                remaining += 1;
            }
        }

        let resolved = planned.len();
        if resolved > 0 {
            self.push_undo();
            // Apply in index order (`apply_slot_inner` adjusts all later slots).
            for (idx, rep) in planned {
                self.apply_slot_inner(idx, &rep, ConflictChoice::SimpleResolved);
            }
        }

        SimpleResolveSummary {
            resolved,
            skipped_already_resolved: skipped,
            remaining,
        }
    }

    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.undo_stack.pop() else {
            return false;
        };
        self.redo_stack.push(MergeSnapshot {
            result_lines: std::mem::replace(&mut self.result_lines, prev.result_lines),
            slots: std::mem::replace(&mut self.slots, prev.slots),
        });
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo_stack.pop() else {
            return false;
        };
        self.undo_stack.push(MergeSnapshot {
            result_lines: std::mem::replace(&mut self.result_lines, next.result_lines),
            slots: std::mem::replace(&mut self.slots, next.slots),
        });
        true
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }
}
