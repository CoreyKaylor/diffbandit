//! Scroll-lock physics matching IntelliJ IDEA and `diffbandit.nvim`.
//!
//! Scrolling one side moves the opposite side 1:1 through matching context,
//! holds the opposite side at an insertion/deletion origin while scrolling
//! through an added/deleted block, and interpolates smoothly across changed
//! blocks of unequal height.

use diffbandit_diff::Hunk;

/// Map a 1-based line coordinate on the source side (`from_left == true` means
/// left -> right) to its aligned 1-based line coordinate on the opposite side.
pub fn map_line(
    hunks: &[Hunk],
    line: f64,
    from_left: bool,
    other_total: usize,
) -> f64 {
    let mut prev_src_end = 0.0f64;
    let mut prev_dst_end = 0.0f64;

    for h in hunks {
        let (src, dst) = if from_left {
            (h.left, h.right)
        } else {
            (h.right, h.left)
        };

        let src_start = if src.count > 0 {
            src.start as f64
        } else {
            src.start as f64 + 0.5
        };
        let src_end = if src.count > 0 {
            (src.start + src.count - 1) as f64
        } else {
            src.start as f64 + 0.5
        };

        let dst_start = if dst.count > 0 {
            dst.start as f64
        } else {
            (dst.start + 1) as f64
        };

        // Inside matching context before this hunk -> exact 1:1 shift!
        if line < src_start {
            let mapped = prev_dst_end + (line - prev_src_end);
            return clamp_line(mapped, other_total);
        }

        // Inside this hunk:
        if src.count > 0 && line <= src_end {
            if dst.count == 0 {
                // Pure add/delete on source side: hold opposite side at anchor!
                return clamp_line(dst_start, other_total);
            }
            // Change block: proportional interpolation across the block.
            let frac = if src.count <= 1 {
                0.0
            } else {
                (line - src_start) / (src.count - 1) as f64
            };
            let mapped = dst_start + frac * (dst.count - 1) as f64;
            return clamp_line(mapped, other_total);
        }

        prev_src_end = if src.count > 0 {
            (src.start + src.count - 1) as f64
        } else {
            src.start as f64
        };
        prev_dst_end = if dst.count > 0 {
            (dst.start + dst.count - 1) as f64
        } else {
            dst.start as f64
        };
    }

    let mapped = prev_dst_end + (line - prev_src_end);
    clamp_line(mapped, other_total)
}

#[inline]
fn clamp_line(v: f64, total: usize) -> f64 {
    let max_l = total.max(1) as f64;
    v.round().clamp(1.0, max_l)
}

/// Relative topline delta for the opposite pane when the scrolled pane moves
/// from `old_top` to `new_top` (mirrors `diffbandit.nvim`'s `follow_scroll_lock`).
///
/// Preserves any existing offset left by `]c`/`]s`, moves 1:1 across cohesive
/// lines, holds still (`delta == 0`) while the scrolled pane traverses a pure
/// add/delete block, and interpolates smoothly across unequal change blocks.
pub fn locked_delta(
    hunks: &[Hunk],
    old_top: usize,
    new_top: usize,
    from_left: bool,
    other_total: usize,
) -> isize {
    if old_top == new_top {
        return 0;
    }
    let before = map_line(hunks, old_top as f64, from_left, other_total).round() as isize;
    let after = map_line(hunks, new_top as f64, from_left, other_total).round() as isize;
    after - before
}

/// Align both panes' toplines (`change_top` strategy, matching `diffbandit.nvim`)
/// so the top edge of `hunk` sits at the exact same screen row on both sides
/// with a small fixed context margin above it.
///
/// For pure additions (`left.count == 0`), the insertion boundary sits under
/// `left.start` (i.e. at row `left.start + 1`), which aligns horizontally with
/// `right.start`. Symmetrically for pure deletions (`right.count == 0`).
pub fn align_for_hunk(
    hunk: &Hunk,
    rows: usize,
    left_total: usize,
    right_total: usize,
) -> (usize, usize) {
    let context = 3usize.min(rows / 4);
    let left_anchor = if hunk.left.count > 0 {
        hunk.left.start.max(1)
    } else {
        (hunk.left.start + 1).max(1)
    };
    let right_anchor = if hunk.right.count > 0 {
        hunk.right.start.max(1)
    } else {
        (hunk.right.start + 1).max(1)
    };
    let left_top = left_anchor
        .saturating_sub(context)
        .clamp(1, left_total.max(1));
    let right_top = right_anchor
        .saturating_sub(context)
        .clamp(1, right_total.max(1));
    (left_top, right_top)
}

#[cfg(test)]
mod tests {
    use super::*;
    use diffbandit_diff::{compute_hunks, DiffOptions};

    #[test]
    fn scroll_lock_holds_opposite_pane_at_insertion_origin() {
        let left = "a\nb\nc\nd\n";
        let right = "a\nb\nX1\nX2\nX3\nX4\nc\nd\n";
        let hunks = compute_hunks(left, right, DiffOptions::default());
        assert_eq!(hunks.len(), 1);
        // Scrolling right side through inserted lines 3..6 keeps left anchored at line 3 (origin 2 + 1).
        assert_eq!(map_line(&hunks, 1.0, false, 4), 1.0);
        assert_eq!(map_line(&hunks, 2.0, false, 4), 2.0);
        assert_eq!(map_line(&hunks, 4.0, false, 4), 3.0);
        assert_eq!(map_line(&hunks, 6.0, false, 4), 3.0);
        // Past the insertion, line 7 on right aligns with line 3 on left!
        assert_eq!(map_line(&hunks, 7.0, false, 4), 3.0);
        assert_eq!(map_line(&hunks, 8.0, false, 4), 4.0);
    }

    #[test]
    fn align_for_hunk_snaps_both_sides_to_same_screen_row() {
        let mut left = String::new();
        let mut right = String::new();
        for i in 1..=20 {
            left.push_str(&format!("l{i}\n"));
            right.push_str(&format!("l{i}\n"));
        }
        // Pure add after line 20 on left (lines 21..25 on right)
        for i in 1..=5 {
            right.push_str(&format!("added {i}\n"));
        }
        for i in 21..=40 {
            left.push_str(&format!("l{i}\n"));
            right.push_str(&format!("l{i}\n"));
        }
        let hunks = compute_hunks(&left, &right, DiffOptions::default());
        assert_eq!(hunks.len(), 1);
        let (lt, rt) = align_for_hunk(&hunks[0], 30, 40, 45);
        // Left insertion boundary is (origin + 1) - lt = 21 - 18 = row 3.
        // Right added block top is right.start - rt = 21 - 18 = row 3.
        let left_boundary_row = (hunks[0].left.start + 1) - lt;
        let right_top_row = hunks[0].right.start - rt;
        assert_eq!(left_boundary_row, right_top_row);
    }

    #[test]
    fn locked_delta_holds_during_add_and_resumes_1_to_1_on_cohesive_lines() {
        let mut left = String::new();
        let mut right = String::new();
        for i in 1..=10 {
            left.push_str(&format!("head {i}\n"));
            right.push_str(&format!("head {i}\n"));
        }
        // 20-line pure addition on right (lines 11..=30)
        for i in 1..=20 {
            right.push_str(&format!("added {i}\n"));
        }
        for i in 11..=40 {
            left.push_str(&format!("tail {i}\n"));
            right.push_str(&format!("tail {i}\n"));
        }
        let hunks = compute_hunks(&left, &right, DiffOptions::default());
        assert_eq!(hunks.len(), 1);

        // Scrolling right from line 11 -> 25 (all inside the 20-line addition):
        // left holds completely still (delta == 0)!
        assert_eq!(locked_delta(&hunks, 11, 25, false, 40), 0);

        // Scrolling right from line 25 -> 35 (5 lines remaining in addition + 5 cohesive tail lines):
        // left holds for the 5 added lines, then advances by exactly 5 cohesive lines!
        assert_eq!(locked_delta(&hunks, 25, 35, false, 40), 4);

        // Once back in cohesive lines (35 -> 45), left moves 1:1 (+10)!
        assert_eq!(locked_delta(&hunks, 35, 45, false, 40), 10);
    }
}
