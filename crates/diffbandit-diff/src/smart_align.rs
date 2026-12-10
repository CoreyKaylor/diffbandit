//! Rust port of IntelliJ's line-comparison pipeline (`ByLineRt.doCompare`,
//! `ChangeCorrector.SmartLineChangeCorrector`, `ChunkOptimizer.LineChunkOptimizer`,
//! `ByLineRt.correctChangesSecondStep`) from `intellij-community`
//! `platform/util/diff` (Apache-2.0).

use crate::myers;
use crate::range::{
    changes_from_unchanged, strip_whitespace, unchanged_from_changes, Range,
};

const UNIMPORTANT_LINE_CHAR_COUNT: usize = 3;

struct PreparedLine<'a> {
    content: &'a str,
    iw: String,
    nonspace: usize,
}

fn make_lines<S: AsRef<str>>(raw: &[S]) -> Vec<PreparedLine<'_>> {
    raw.iter()
        .map(|s| {
            let content = s.as_ref();
            let iw = strip_whitespace(content);
            let nonspace = iw.len();
            PreparedLine {
                content,
                iw,
                nonspace,
            }
        })
        .collect()
}

fn expand_forward<F>(s1: usize, s2: usize, e1: usize, e2: usize, equals: &F) -> usize
where
    F: Fn(usize, usize) -> bool,
{
    let mut count = 0;
    while s1 + count < e1 && s2 + count < e2 && equals(s1 + count, s2 + count) {
        count += 1;
    }
    count
}

fn expand_backward<F>(s1: usize, s2: usize, e1: usize, e2: usize, equals: &F) -> usize
where
    F: Fn(usize, usize) -> bool,
{
    let mut count = 0;
    while e1 - count > s1 && e2 - count > s2 && equals(e1 - count - 1, e2 - count - 1) {
        count += 1;
    }
    count
}

fn expand_range<F>(s1: usize, s2: usize, e1: usize, e2: usize, equals: &F) -> Range
where
    F: Fn(usize, usize) -> bool,
{
    let f = expand_forward(s1, s2, e1, e2, equals);
    let s1 = s1 + f;
    let s2 = s2 + f;
    let b = expand_backward(s1, s2, e1, e2, equals);
    Range::new(s1, e1 - b, s2, e2 - b)
}

struct ChangeBuilder<F> {
    index1: usize,
    index2: usize,
    n1: usize,
    n2: usize,
    changes: Vec<Range>,
    expand_equals: Option<F>,
}

impl<F> ChangeBuilder<F>
where
    F: Fn(usize, usize) -> bool,
{
    fn new(n1: usize, n2: usize, expand_equals: Option<F>) -> Self {
        Self {
            index1: 0,
            index2: 0,
            n1,
            n2,
            changes: Vec::new(),
            expand_equals,
        }
    }

    fn add_change(&mut self, mut s1: usize, mut s2: usize, mut e1: usize, mut e2: usize) {
        if let Some(ref eq) = self.expand_equals {
            let r = expand_range(s1, s2, e1, e2, eq);
            if r.is_empty() {
                return;
            }
            s1 = r.start1;
            s2 = r.start2;
            e1 = r.end1;
            e2 = r.end2;
        }
        self.changes.push(Range::new(s1, e1, s2, e2));
    }

    fn mark_equal(&mut self, i1: usize, i2: usize, e1: usize, e2: usize) {
        if i1 == e1 && i2 == e2 {
            return;
        }
        if self.index1 != i1 || self.index2 != i2 {
            self.add_change(self.index1, self.index2, i1, i2);
        }
        self.index1 = e1;
        self.index2 = e2;
    }

    fn finish(mut self) -> Vec<Range> {
        if self.n1 != self.index1 || self.n2 != self.index2 {
            self.add_change(self.index1, self.index2, self.n1, self.n2);
        }
        self.changes
    }
}

fn compare_smart(lines1: &[PreparedLine<'_>], lines2: &[PreparedLine<'_>]) -> Vec<Range> {
    let n1 = lines1.len();
    let n2 = lines2.len();

    let mut big1: Vec<&str> = Vec::new();
    let mut idx1: Vec<usize> = Vec::new();
    for (i, l) in lines1.iter().enumerate() {
        if l.nonspace > UNIMPORTANT_LINE_CHAR_COUNT {
            big1.push(&l.iw);
            idx1.push(i);
        }
    }

    let mut big2: Vec<&str> = Vec::new();
    let mut idx2: Vec<usize> = Vec::new();
    for (i, l) in lines2.iter().enumerate() {
        if l.nonspace > UNIMPORTANT_LINE_CHAR_COUNT {
            big2.push(&l.iw);
            idx2.push(i);
        }
    }

    let big_unchanged =
        unchanged_from_changes(&myers::diff_slices(&big1, &big2), big1.len(), big2.len());

    let eq = |i1: usize, i2: usize| lines1[i1].iw == lines2[i2].iw;
    let mut builder: ChangeBuilder<fn(usize, usize) -> bool> = ChangeBuilder::new(n1, n2, None);

    let match_gap = |builder: &mut ChangeBuilder<fn(usize, usize) -> bool>,
                     s1: usize,
                     e1: usize,
                     s2: usize,
                     e2: usize| {
        let ex = expand_range(s1, s2, e1, e2, &eq);
        builder.mark_equal(s1, s2, ex.start1, ex.start2);
        let inner1: Vec<&str> = lines1[ex.start1..ex.end1]
            .iter()
            .map(|l| l.iw.as_str())
            .collect();
        let inner2: Vec<&str> = lines2[ex.start2..ex.end2]
            .iter()
            .map(|l| l.iw.as_str())
            .collect();
        let inner_unchanged = unchanged_from_changes(
            &myers::diff_slices(&inner1, &inner2),
            inner1.len(),
            inner2.len(),
        );
        for u in inner_unchanged {
            builder.mark_equal(
                ex.start1 + u.start1,
                ex.start2 + u.start2,
                ex.start1 + u.end1,
                ex.start2 + u.end2,
            );
        }
        builder.mark_equal(ex.end1, ex.end2, e1, e2);
    };

    let mut last1 = 0;
    let mut last2 = 0;
    for u in big_unchanged {
        for i in 0..(u.end1 - u.start1) {
            let o1 = idx1[u.start1 + i];
            let o2 = idx2[u.start2 + i];
            match_gap(&mut builder, last1, o1, last2, o2);
            builder.mark_equal(o1, o2, o1 + 1, o2 + 1);
            last1 = o1 + 1;
            last2 = o2 + 1;
        }
    }
    match_gap(&mut builder, last1, n1, last2, n2);

    builder.finish()
}

fn find_next_unimportant(
    lines: &[PreparedLine<'_>],
    offset: isize,
    count: usize,
    threshold: usize,
) -> isize {
    for i in 0..count {
        let idx = offset + i as isize;
        if idx < 0 || (idx as usize) >= lines.len() {
            return -1;
        }
        if lines[idx as usize].nonspace <= threshold {
            return i as isize;
        }
    }
    -1
}

fn find_prev_unimportant(
    lines: &[PreparedLine<'_>],
    offset: isize,
    count: usize,
    threshold: usize,
) -> isize {
    for i in 0..count {
        let idx = offset - i as isize;
        if idx < 0 || (idx as usize) >= lines.len() {
            return -1;
        }
        if lines[idx as usize].nonspace <= threshold {
            return i as isize;
        }
    }
    -1
}

fn pick_shift(fwd: isize, bwd: isize) -> Option<isize> {
    if fwd == -1 && bwd == -1 {
        return None;
    }
    if fwd == 0 || bwd == 0 {
        return Some(0);
    }
    if fwd != -1 {
        return Some(fwd);
    }
    Some(-bwd)
}

fn get_line_shift(
    lines1: &[PreparedLine<'_>],
    lines2: &[PreparedLine<'_>],
    touch_left: bool,
    equal_forward: usize,
    equal_backward: usize,
    r1: Range,
    r2: Range,
) -> isize {
    const SPECS: [(usize, bool); 4] = [
        (0, false),
        (0, true),
        (UNIMPORTANT_LINE_CHAR_COUNT, false),
        (UNIMPORTANT_LINE_CHAR_COUNT, true),
    ];

    for (threshold, changed) in SPECS {
        let shift = if !changed {
            let touch_lines = if touch_left { lines1 } else { lines2 };
            let touch_start = (if touch_left { r2.start1 } else { r2.start2 }) as isize;
            pick_shift(
                find_next_unimportant(touch_lines, touch_start, equal_forward + 1, threshold),
                find_prev_unimportant(touch_lines, touch_start - 1, equal_backward + 1, threshold),
            )
        } else {
            let non_lines = if touch_left { lines2 } else { lines1 };
            let change_start = (if touch_left { r1.end2 } else { r1.end1 }) as isize;
            let change_end = (if touch_left { r2.start2 } else { r2.start1 }) as isize;
            pick_shift(
                find_next_unimportant(non_lines, change_start, equal_forward + 1, threshold),
                find_prev_unimportant(non_lines, change_end - 1, equal_backward + 1, threshold),
            )
        };
        if let Some(s) = shift {
            return s;
        }
    }
    0
}

fn optimize_line_chunks<F>(
    lines1: &[PreparedLine<'_>],
    lines2: &[PreparedLine<'_>],
    changes: &[Range],
    eq: &F,
) -> Vec<Range>
where
    F: Fn(usize, usize) -> bool,
{
    let n1 = lines1.len();
    let n2 = lines2.len();
    let unchanged = unchanged_from_changes(changes, n1, n2);
    let mut ranges: Vec<Range> = Vec::with_capacity(unchanged.len());

    for u in unchanged {
        ranges.push(u);
        loop {
            if ranges.len() < 2 {
                break;
            }
            let r1 = ranges[ranges.len() - 2];
            let r2 = ranges[ranges.len() - 1];
            if r1.end1 != r2.start1 && r1.end2 != r2.start2 {
                break;
            }
            let count1 = r1.end1 - r1.start1;
            let count2 = r2.end1 - r2.start1;
            let equal_forward = expand_forward(
                r1.end1,
                r1.end2,
                (r1.end1 + count2).min(n1),
                (r1.end2 + count2).min(n2),
                eq,
            );
            let equal_backward = expand_backward(
                r2.start1.saturating_sub(count1),
                r2.start2.saturating_sub(count1),
                r2.start1,
                r2.start2,
                eq,
            );
            if equal_forward == 0 && equal_backward == 0 {
                break;
            }
            if equal_forward == count2 {
                ranges.pop();
                ranges.pop();
                ranges.push(Range::new(
                    r1.start1,
                    r1.end1 + count2,
                    r1.start2,
                    r1.end2 + count2,
                ));
            } else if equal_backward == count1 {
                ranges.pop();
                ranges.pop();
                ranges.push(Range::new(
                    r2.start1 - count1,
                    r2.end1,
                    r2.start2 - count1,
                    r2.end2,
                ));
            } else {
                let touch_left = r1.end1 == r2.start1;
                let shift = get_line_shift(
                    lines1,
                    lines2,
                    touch_left,
                    equal_forward,
                    equal_backward,
                    r1,
                    r2,
                );
                if shift != 0 {
                    ranges.pop();
                    ranges.pop();
                    ranges.push(Range::new(
                        r1.start1,
                        (r1.end1 as isize + shift) as usize,
                        r1.start2,
                        (r1.end2 as isize + shift) as usize,
                    ));
                    ranges.push(Range::new(
                        (r2.start1 as isize + shift) as usize,
                        r2.end1,
                        (r2.start2 as isize + shift) as usize,
                        r2.end2,
                    ));
                }
                break;
            }
        }
    }

    changes_from_unchanged(&ranges, n1, n2)
}

fn align_exact_matching<F>(
    lines1: &[PreparedLine<'_>],
    lines2: &[PreparedLine<'_>],
    sub1: &[usize],
    sub2: &[usize],
    builder: &mut ChangeBuilder<F>,
) where
    F: Fn(usize, usize) -> bool,
{
    let n = sub1.len().max(sub2.len());
    if n > 10 || sub1.len() == sub2.len() {
        for (&i1, &i2) in sub1.iter().zip(sub2.iter()) {
            if lines1[i1].content == lines2[i2].content {
                builder.mark_equal(i1, i2, i1 + 1, i2 + 1);
            }
        }
        return;
    }

    let (small, large, small_lines, large_lines, swapped) = if sub1.len() < sub2.len() {
        (sub1, sub2, lines1, lines2, false)
    } else {
        (sub2, sub1, lines2, lines1, true)
    };

    let size = small.len();
    let mut comb = vec![0usize; size];
    let mut best: Vec<usize> = (0..size).collect();
    let mut best_weight = 0usize;

    #[allow(clippy::too_many_arguments)]
    fn combinations(
        start: usize,
        k: usize,
        size: usize,
        small: &[usize],
        large: &[usize],
        small_lines: &[PreparedLine<'_>],
        large_lines: &[PreparedLine<'_>],
        comb: &mut [usize],
        best: &mut [usize],
        best_weight: &mut usize,
    ) {
        if k == size {
            let mut weight = 0;
            for i in 0..size {
                if small_lines[small[i]].content == large_lines[large[comb[i]]].content {
                    weight += 1;
                }
            }
            if weight > *best_weight {
                *best_weight = weight;
                best.copy_from_slice(comb);
            }
            return;
        }
        for i in start..large.len() {
            comb[k] = i;
            combinations(
                i + 1,
                k + 1,
                size,
                small,
                large,
                small_lines,
                large_lines,
                comb,
                best,
                best_weight,
            );
        }
    }

    combinations(
        0,
        0,
        size,
        small,
        large,
        small_lines,
        large_lines,
        &mut comb,
        &mut best,
        &mut best_weight,
    );

    for i in 0..size {
        let (i1, i2) = if swapped {
            (large[best[i]], small[i])
        } else {
            (small[i], large[best[i]])
        };
        if lines1[i1].content == lines2[i2].content {
            builder.mark_equal(i1, i2, i1 + 1, i2 + 1);
        }
    }
}

fn correct_changes_second_step(
    lines1: &[PreparedLine<'_>],
    lines2: &[PreparedLine<'_>],
    iw_changes: &[Range],
) -> Vec<Range> {
    let n1 = lines1.len();
    let n2 = lines2.len();
    let unchanged = unchanged_from_changes(iw_changes, n1, n2);
    let exact_eq = |i1: usize, i2: usize| lines1[i1].content == lines2[i2].content;
    let mut builder = ChangeBuilder::new(n1, n2, Some(exact_eq));

    let mut sample: Option<&str> = None;
    let mut last1 = 0usize;
    let mut last2 = 0usize;

    let flush = |sample: &mut Option<&str>,
                 last1: &mut usize,
                 last2: &mut usize,
                 builder: &mut ChangeBuilder<_>,
                 line1_end: usize,
                 line2_end: usize| {
        let Some(samp) = *sample else {
            return;
        };
        let start1 = (*last1).max(builder.index1);
        let start2 = (*last2).max(builder.index2);

        let mut sub1 = Vec::new();
        for (i, line) in lines1.iter().enumerate().take(line1_end).skip(start1) {
            if line.iw == samp {
                sub1.push(i);
                *last1 = i + 1;
            }
        }
        let mut sub2 = Vec::new();
        for (i, line) in lines2.iter().enumerate().take(line2_end).skip(start2) {
            if line.iw == samp {
                sub2.push(i);
                *last2 = i + 1;
            }
        }

        align_exact_matching(lines1, lines2, &sub1, &sub2, builder);
        *sample = None;
    };

    for u in unchanged {
        for i in 0..(u.end1 - u.start1) {
            let i1 = u.start1 + i;
            let i2 = u.start2 + i;
            let l1 = &lines1[i1];
            let l2 = &lines2[i2];
            if sample.map_or(true, |s| l1.iw != s) {
                if l1.content == l2.content {
                    flush(&mut sample, &mut last1, &mut last2, &mut builder, i1, i2);
                    builder.mark_equal(i1, i2, i1 + 1, i2 + 1);
                } else {
                    flush(&mut sample, &mut last1, &mut last2, &mut builder, i1, i2);
                    sample = Some(l1.iw.as_str());
                }
            }
        }
    }
    flush(&mut sample, &mut last1, &mut last2, &mut builder, n1, n2);

    builder.finish()
}

/// Compare two line slices with IntelliJ's smart-alignment pipeline.
///
/// Returns 0-based half-open change [`Range`]s. When `ignore_whitespace` is
/// `true`, selects `ComparisonPolicy.IGNORE_WHITESPACES` (whitespace-only
/// differences disappear).
pub fn compare_lines<S1: AsRef<str>, S2: AsRef<str>>(
    raw1: &[S1],
    raw2: &[S2],
    ignore_whitespace: bool,
) -> Vec<Range> {
    let lines1 = make_lines(raw1);
    let lines2 = make_lines(raw2);
    let iw_changes = compare_smart(&lines1, &lines2);

    if ignore_whitespace {
        let eq = |i1: usize, i2: usize| lines1[i1].iw == lines2[i2].iw;
        let optimized = optimize_line_chunks(&lines1, &lines2, &iw_changes, &eq);
        let mut out = Vec::with_capacity(optimized.len());
        for c in optimized {
            let r = expand_range(c.start1, c.start2, c.end1, c.end2, &eq);
            if !r.is_empty() {
                out.push(r);
            }
        }
        return out;
    }

    let exact_eq = |i1: usize, i2: usize| lines1[i1].content == lines2[i2].content;
    let optimized = optimize_line_chunks(&lines1, &lines2, &iw_changes, &exact_eq);
    correct_changes_second_step(&lines1, &lines2, &optimized)
}
