//! Per-hunk staging state detection and pure-text index hunk application.
//!
//! Instead of shelling out to `git apply --cached --unidiff-zero` (which fails
//! when earlier hunks shift line numbers or on EOL-only diffs), we map hunks
//! directly between `HEAD`, `index`, and `worktree` line coordinates.

use crate::text;
use crate::{compute_hunks, DiffOptions, Hunk};

/// Staging state of an individual diff hunk in a working-tree (`HEAD -> worktree`) diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HunkStageState {
    Unstaged,
    Partial,
    Staged,
}

#[inline]
fn side_interval(start: usize, count: usize) -> (usize, usize) {
    if count == 0 {
        (start, start)
    } else {
        (start, start + count - 1)
    }
}

#[inline]
fn sides_overlap(a_start: usize, a_count: usize, b_start: usize, b_count: usize) -> bool {
    if a_count == 0 && b_count == 0 {
        return a_start == b_start;
    }
    if a_count == 0 {
        return a_start >= b_start.saturating_sub(1) && a_start < b_start + b_count;
    }
    if b_count == 0 {
        return b_start >= a_start.saturating_sub(1) && b_start < a_start + a_count;
    }
    let (a0, a1) = side_interval(a_start, a_count);
    let (b0, b1) = side_interval(b_start, b_count);
    a0 <= b1 && b0 <= a1
}

/// Determine for every working-tree hunk (`head_text -> worktree_text`) whether
/// it is unstaged, partially staged, or fully staged in `index_text`.
pub fn staged_hunk_states(
    head_text: &str,
    index_text: &str,
    worktree_text: &str,
    worktree_hunks: &[Hunk],
    opts: DiffOptions,
) -> Vec<HunkStageState> {
    if worktree_hunks.is_empty() {
        return Vec::new();
    }
    if head_text == index_text {
        return vec![HunkStageState::Unstaged; worktree_hunks.len()];
    }
    if index_text == worktree_text {
        return vec![HunkStageState::Staged; worktree_hunks.len()];
    }

    let staged_hunks = compute_hunks(head_text, index_text, opts);
    if staged_hunks.is_empty() {
        return vec![HunkStageState::Unstaged; worktree_hunks.len()];
    }

    let (index_lines, _) = text::decode(index_text);
    let (worktree_lines, _) = text::decode(worktree_text);

    worktree_hunks
        .iter()
        .map(|h| {
            let mut any_overlap = false;
            let wt_rep = text::copy_range(&worktree_lines, h.right.start, h.right.count);
            for s in &staged_hunks {
                if s.left == h.left && s.eol_change == h.eol_change {
                    let idx_rep = text::copy_range(&index_lines, s.right.start, s.right.count);
                    if idx_rep == wt_rep {
                        return HunkStageState::Staged;
                    }
                    any_overlap = true;
                } else if sides_overlap(h.left.start, h.left.count, s.left.start, s.left.count) {
                    any_overlap = true;
                }
            }
            if any_overlap {
                HunkStageState::Partial
            } else {
                HunkStageState::Unstaged
            }
        })
        .collect()
}

/// Compute the updated `index` text after staging or unstaging one hunk from a
/// `head_text -> worktree_text` (or `index_text -> worktree_text`) diff.
///
/// Returns `Ok(new_index_text)` or an error message if the hunk cannot be
/// cleanly mapped (e.g., conflicting partial overlap with another staged edit).
pub fn apply_hunk_to_index_text(
    head_text: &str,
    index_text: &str,
    worktree_text: &str,
    hunk: &Hunk,
    unstage: bool,
    opts: DiffOptions,
) -> Result<String, String> {
    let (head_lines, head_fmt) = text::decode(head_text);
    let (index_lines, mut index_fmt) = text::decode(index_text);
    let (worktree_lines, wt_fmt) = text::decode(worktree_text);

    let staged_hunks = compute_hunks(head_text, index_text, opts);

    // Find any staged hunks that overlap `hunk.left` in HEAD coordinates, and
    // track cumulative line offset for staged hunks strictly before `hunk.left`.
    let mut offset: isize = 0;
    let mut overlapping: Vec<&Hunk> = Vec::new();
    for s in &staged_hunks {
        if sides_overlap(hunk.left.start, hunk.left.count, s.left.start, s.left.count) {
            overlapping.push(s);
        } else {
            let s_end = if s.left.count == 0 {
                s.left.start
            } else {
                s.left.start + s.left.count - 1
            };
            let h_start = hunk.left.start;
            if s_end < h_start || (s.left.count == 0 && s.left.start < h_start) {
                offset += s.right.count as isize - s.left.count as isize;
            }
        }
    }

    if unstage {
        if overlapping.is_empty() {
            return Err(format!("hunk #{} is not staged", hunk.index));
        }
        // Compute the combined HEAD and index spans across all overlapping staged hunks.
        let first = overlapping[0];
        let last = overlapping[overlapping.len() - 1];
        let head_start = first.left.start;
        let head_count = if first.left.count == 0 && last.left.count == 0 && first.left.start == last.left.start {
            0
        } else {
            let end = if last.left.count == 0 {
                last.left.start
            } else {
                last.left.start + last.left.count - 1
            };
            (end + 1).saturating_sub(head_start)
        };
        let idx_start = first.right.start;
        let idx_count = if first.right.count == 0 && last.right.count == 0 && first.right.start == last.right.start {
            0
        } else {
            let end = if last.right.count == 0 {
                last.right.start
            } else {
                last.right.start + last.right.count - 1
            };
            (end + 1).saturating_sub(idx_start)
        };

        let replacement = text::copy_range(&head_lines, head_start, head_count);
        let updated = text::replace_range(&index_lines, idx_start, idx_count, &replacement);
        if hunk.eol_change || overlapping.iter().any(|s| s.eol_change) {
            index_fmt.eol = head_fmt.eol;
        }
        return Ok(text::encode(&updated, index_fmt));
    }

    // Staging `hunk` into `index`.
    let replacement = text::copy_range(&worktree_lines, hunk.right.start, hunk.right.count);
    let updated = if overlapping.is_empty() {
        let idx_start = (hunk.left.start as isize + offset).max(0) as usize;
        let idx_count = hunk.left.count;
        text::replace_range(&index_lines, idx_start, idx_count, &replacement)
    } else {
        // Replace the exact region in `index` corresponding to `hunk.left`
        // (including any already-staged partial edits inside `hunk.left`).
        let first = overlapping[0];
        let last = overlapping[overlapping.len() - 1];
        // Verify overlapping staged hunks stay within `hunk.left` (or exact match).
        let h_start = hunk.left.start;
        let h_end = if hunk.left.count == 0 {
            hunk.left.start
        } else {
            hunk.left.start + hunk.left.count - 1
        };
        let f_start = first.left.start;
        let l_end = if last.left.count == 0 {
            last.left.start
        } else {
            last.left.start + last.left.count - 1
        };
        if f_start < h_start || l_end > h_end {
            return Err(format!(
                "hunk #{} partially overlaps a wider staged change; stage/unstage the file instead",
                hunk.index
            ));
        }
        let idx_start = (h_start as isize + offset).max(0) as usize;
        let overlap_delta: isize = overlapping
            .iter()
            .map(|s| s.right.count as isize - s.left.count as isize)
            .sum();
        let idx_count = (hunk.left.count as isize + overlap_delta).max(0) as usize;
        text::replace_range(&index_lines, idx_start, idx_count, &replacement)
    };

    if hunk.eol_change {
        index_fmt.eol = wt_fmt.eol;
    }
    if index_text.is_empty() && !worktree_text.is_empty() {
        index_fmt = wt_fmt;
    }
    Ok(text::encode(&updated, index_fmt))
}
