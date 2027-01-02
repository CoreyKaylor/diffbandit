//! Rust port of IntelliJ's low-level LCS engine (`com.intellij.util.diff`, from
//! `intellij-community`, Apache-2.0):
//! `Diff.buildChanges` -> `Reindexer.discardUnique` -> `MyersLCS`
//! (bidirectional O(ND) middle-snake Myers) -> `Reindexer.reindex`.
//!
//! Block boundaries match IntelliJ's output identically, including exact
//! tie-breaking and unique-element pre-discard.

use std::collections::{HashMap, HashSet};

use crate::range::Range;

const DELTA_THRESHOLD_SIZE: usize = 20_000;

/// Options bounding the Myers LCS edit-distance search.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MyersOptions {
    /// Optional cap on the edit-distance budget (clamped to the default
    /// IntelliJ threshold).
    pub max_edit_distance: Option<usize>,
    /// When `true`, return `Err(TooBig)` if the edit-distance budget is
    /// exceeded instead of falling back to marking the middle changed.
    pub abort_on_too_big: bool,
}

/// Returned by bounded Myers diff entry points when `abort_on_too_big` is set
/// and the edit-distance budget is exceeded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TooBig;

struct MyersState<'a> {
    first: &'a [u32],
    second: &'a [u32],
    changes1: Vec<bool>,
    changes2: Vec<bool>,
    v_forward: Vec<isize>,
    v_backward: Vec<isize>,
}

impl<'a> MyersState<'a> {
    fn new(first: &'a [u32], second: &'a [u32]) -> Self {
        let count1 = first.len();
        let count2 = second.len();
        let total = count1 + count2;
        Self {
            first,
            second,
            changes1: vec![true; count1],
            changes2: vec![true; count2],
            v_forward: vec![0; total + 2],
            v_backward: vec![0; total + 2],
        }
    }

    #[inline]
    fn common_forward(&self, old_index: usize, new_index: usize, max_length: usize) -> usize {
        let limit = max_length.min(
            self.first
                .len()
                .saturating_sub(old_index)
                .min(self.second.len().saturating_sub(new_index)),
        );
        let mut len = 0;
        while len < limit && self.first[old_index + len] == self.second[new_index + len] {
            len += 1;
        }
        len
    }

    #[inline]
    fn common_backward(&self, old_index: usize, new_index: usize, max_length: usize) -> usize {
        let limit = max_length.min(old_index.min(new_index) + 1);
        let mut len = 0;
        while len < limit && self.first[old_index - len] == self.second[new_index - len] {
            len += 1;
        }
        len
    }

    #[inline]
    fn add_unchanged(&mut self, s1: usize, s2: usize, count: usize) {
        for slot in &mut self.changes1[s1..s1 + count] {
            *slot = false;
        }
        for slot in &mut self.changes2[s2..s2 + count] {
            *slot = false;
        }
    }

    #[inline]
    fn parity_bit(a: isize, b: isize) -> isize {
        (a ^ b) & 1
    }

    fn execute(
        &mut self,
        old_start: usize,
        old_end: usize,
        new_start: usize,
        new_end: usize,
        difference_estimate: usize,
        throw_exception: bool,
    ) -> Result<(), TooBig> {
        if !(old_start < old_end && new_start < new_end) {
            return Ok(());
        }

        let old_length = (old_end - old_start) as isize;
        let new_length = (new_end - new_start) as isize;
        self.v_forward[(new_length + 1) as usize] = 0;
        self.v_backward[(new_length + 1) as usize] = 0;

        let half_d = difference_estimate.div_ceil(2) as isize;
        let mut xx: isize = -1;
        let mut kk: isize = -1;
        let mut td: isize = -1;

        'search: for d in 0..=half_d {
            let left_bound =
                new_length + (-d).max(-new_length + Self::parity_bit(d, new_length));
            let right_bound =
                new_length + d.min(old_length - Self::parity_bit(d, old_length));

            let mut k = left_bound;
            while k <= right_bound {
                let ku = k as usize;
                let mut x = if k == left_bound
                    || (k != right_bound && self.v_forward[ku - 1] < self.v_forward[ku + 1])
                {
                    self.v_forward[ku + 1]
                } else {
                    self.v_forward[ku - 1] + 1
                };
                let y = x - k + new_length;
                let max_len = (old_length - x).min(new_length - y);
                if max_len > 0 {
                    x += self.common_forward(
                        (old_start as isize + x) as usize,
                        (new_start as isize + y) as usize,
                        max_len as usize,
                    ) as isize;
                }
                self.v_forward[ku] = x;
                k += 2;
            }

            if ((old_length ^ new_length) & 1) != 0 {
                let mut k = left_bound;
                while k <= right_bound {
                    if old_length - (d - 1) <= k && k <= old_length + (d - 1) {
                        let ku = k as usize;
                        let mirror = (new_length + old_length - k) as usize;
                        if self.v_forward[ku] + self.v_backward[mirror] >= old_length {
                            xx = self.v_forward[ku];
                            kk = k;
                            td = 2 * d - 1;
                            break 'search;
                        }
                    }
                    k += 2;
                }
            }

            let mut k = left_bound;
            while k <= right_bound {
                let ku = k as usize;
                let mut x = if k == left_bound
                    || (k != right_bound && self.v_backward[ku - 1] < self.v_backward[ku + 1])
                {
                    self.v_backward[ku + 1]
                } else {
                    self.v_backward[ku - 1] + 1
                };
                let y = x - k + new_length;
                let max_len = (old_length - x).min(new_length - y);
                if max_len > 0 {
                    x += self.common_backward(
                        (old_end as isize - 1 - x) as usize,
                        (new_end as isize - 1 - y) as usize,
                        max_len as usize,
                    ) as isize;
                }
                self.v_backward[ku] = x;
                k += 2;
            }

            if ((old_length ^ new_length) & 1) == 0 {
                let mut k = left_bound;
                while k <= right_bound {
                    if old_length - d <= k && k <= old_length + d {
                        let ku = k as usize;
                        let mirror = (old_length + new_length - k) as usize;
                        if self.v_forward[mirror] + self.v_backward[ku] >= old_length {
                            xx = old_length - self.v_backward[ku];
                            kk = old_length + new_length - k;
                            td = 2 * d;
                            break 'search;
                        }
                    }
                    k += 2;
                }
            }
        }

        if td > 1 {
            let yy = (xx - kk + new_length) as usize;
            let xxu = xx as usize;
            let tdu = td as usize;
            let old_diff = tdu.div_ceil(2);
            if xxu > 0 && yy > 0 {
                self.execute(
                    old_start,
                    old_start + xxu,
                    new_start,
                    new_start + yy,
                    old_diff,
                    throw_exception,
                )?;
            }
            if old_start + xxu < old_end && new_start + yy < new_end {
                self.execute(
                    old_start + xxu,
                    old_end,
                    new_start + yy,
                    new_end,
                    tdu - old_diff,
                    throw_exception,
                )?;
            }
        } else if td >= 0 {
            let mut x = old_start;
            let mut y = new_start;
            while x < old_end && y < new_end {
                let common = self.common_forward(x, y, (old_end - x).min(new_end - y));
                if common > 0 {
                    self.add_unchanged(x, y, common);
                    x += common;
                    y += common;
                } else if old_end - old_start > new_end - new_start {
                    x += 1;
                } else {
                    y += 1;
                }
            }
        } else if throw_exception {
            return Err(TooBig);
        }

        Ok(())
    }
}

fn myers_lcs(
    first: &[u32],
    second: &[u32],
    opts: MyersOptions,
) -> Result<(Vec<bool>, Vec<bool>), TooBig> {
    let count1 = first.len();
    let count2 = second.len();
    let mut state = MyersState::new(first, second);
    if count1 == 0 || count2 == 0 {
        return Ok((state.changes1, state.changes2));
    }

    let total = count1 + count2;
    let mut threshold =
        (20_000 + 10 * ((total as f64).sqrt().floor() as usize)).max(DELTA_THRESHOLD_SIZE);
    if let Some(cap) = opts.max_edit_distance.filter(|&c| c > 0) {
        threshold = threshold.min(cap);
    }
    if state
        .execute(0, count1, 0, count2, threshold.min(total), true)
        .is_err()
    {
        if opts.abort_on_too_big {
            return Err(TooBig);
        }
        // Over budget: mark the non-common middle changed rather than
        // rerunning Myers unbounded (prevents O(N*D) stalls on huge
        // divergent inputs).
        state.changes1.fill(true);
        state.changes2.fill(true);
    }

    Ok((state.changes1, state.changes2))
}

struct DiscardedSide {
    items: Vec<u32>,
    old_indices: Vec<usize>,
    original_length: usize,
}

fn discard(needed: &HashSet<u32>, to_discard: &[u32]) -> DiscardedSide {
    let mut items = Vec::with_capacity(to_discard.len());
    let mut old_indices = Vec::with_capacity(to_discard.len());
    for (i, &value) in to_discard.iter().enumerate() {
        if needed.contains(&value) {
            items.push(value);
            old_indices.push(i);
        }
    }
    DiscardedSide {
        items,
        old_indices,
        original_length: to_discard.len(),
    }
}

fn reindex(
    side1: &DiscardedSide,
    side2: &DiscardedSide,
    dchanges1: Vec<bool>,
    dchanges2: Vec<bool>,
) -> (Vec<bool>, Vec<bool>) {
    let len1 = side1.original_length;
    let len2 = side2.original_length;
    let d1 = side1.items.len();
    let d2 = side2.items.len();

    if d1 == len1 && d2 == len2 {
        return (dchanges1, dchanges2);
    }

    let mut changes1 = vec![false; len1];
    let mut changes2 = vec![false; len2];

    #[inline]
    fn increment(
        indexes: &[usize],
        i: usize,
        set: &mut [bool],
        length: usize,
    ) -> usize {
        let from = indexes[i] + 1;
        let to = if i + 1 < indexes.len() {
            indexes[i + 1]
        } else {
            length
        };
        for slot in &mut set[from..to] {
            *slot = true;
        }
        i + 1
    }

    let mut x = 0;
    let mut y = 0;
    while x < d1 || y < d2 {
        if x < d1 && y < d2 && !dchanges1[x] && !dchanges2[y] {
            x = increment(&side1.old_indices, x, &mut changes1, len1);
            y = increment(&side2.old_indices, y, &mut changes2, len2);
        } else if x < d1 && dchanges1[x] {
            changes1[side1.old_indices[x]] = true;
            x = increment(&side1.old_indices, x, &mut changes1, len1);
        } else if y < d2 && dchanges2[y] {
            changes2[side2.old_indices[y]] = true;
            y = increment(&side2.old_indices, y, &mut changes2, len2);
        }
    }

    if d1 == 0 {
        changes1.fill(true);
    } else {
        for slot in &mut changes1[..side1.old_indices[0]] {
            *slot = true;
        }
    }
    if d2 == 0 {
        changes2.fill(true);
    } else {
        for slot in &mut changes2[..side2.old_indices[0]] {
            *slot = true;
        }
    }

    (changes1, changes2)
}

fn collect_changes(changes1: &[bool], changes2: &[bool], shift: usize) -> Vec<Range> {
    let len1 = changes1.len();
    let len2 = changes2.len();
    let mut out = Vec::new();
    let mut x = 0;
    let mut y = 0;

    let mut push = |x: &mut usize, y: &mut usize, dx: usize, dy: usize| {
        if dx != 0 || dy != 0 {
            out.push(Range::new(
                shift + *x,
                shift + *x + dx,
                shift + *y,
                shift + *y + dy,
            ));
            *x += dx;
            *y += dy;
        }
    };

    while x < len1 && y < len2 {
        while x < len1 && y < len2 && !changes1[x] && !changes2[y] {
            x += 1;
            y += 1;
        }
        let mut dx = 0;
        while x + dx < len1 && changes1[x + dx] {
            dx += 1;
        }
        let mut dy = 0;
        while y + dy < len2 && changes2[y + dy] {
            dy += 1;
        }
        push(&mut x, &mut y, dx, dy);
    }
    if x != len1 || y != len2 {
        let dx = len1 - x;
        let dy = len2 - y;
        push(&mut x, &mut y, dx, dy);
    }

    out
}

/// Diff two slices of string-like elements with bounded edit-distance options.
pub fn diff_slices_with_opts<T: AsRef<str>>(
    items1: &[T],
    items2: &[T],
    opts: MyersOptions,
) -> Result<Vec<Range>, TooBig> {
    let n1 = items1.len();
    let n2 = items2.len();

    let mut start_shift = 0;
    let max_common = n1.min(n2);
    while start_shift < max_common && items1[start_shift].as_ref() == items2[start_shift].as_ref() {
        start_shift += 1;
    }

    let mut end_cut = 0;
    let max_cut = max_common - start_shift;
    while end_cut < max_cut
        && items1[n1 - 1 - end_cut].as_ref() == items2[n2 - 1 - end_cut].as_ref()
    {
        end_cut += 1;
    }

    let t1 = n1 - start_shift - end_cut;
    let t2 = n2 - start_shift - end_cut;
    if t1 == 0 || t2 == 0 {
        if t1 == 0 && t2 == 0 {
            return Ok(Vec::new());
        }
        return Ok(vec![Range::new(
            start_shift,
            start_shift + t1,
            start_shift,
            start_shift + t2,
        )]);
    }

    let mut ids: HashMap<&str, u32> = HashMap::with_capacity(t1 + t2);
    let mut next_id: u32 = 0;

    let mut ints1 = Vec::with_capacity(t1);
    for item in &items1[start_shift..start_shift + t1] {
        let s = item.as_ref();
        let id = *ids.entry(s).or_insert_with(|| {
            let v = next_id;
            next_id += 1;
            v
        });
        ints1.push(id);
    }
    let mut ints2 = Vec::with_capacity(t2);
    for item in &items2[start_shift..start_shift + t2] {
        let s = item.as_ref();
        let id = *ids.entry(s).or_insert_with(|| {
            let v = next_id;
            next_id += 1;
            v
        });
        ints2.push(id);
    }

    let set2: HashSet<u32> = ints2.iter().copied().collect();
    let side1 = discard(&set2, &ints1);
    let set1: HashSet<u32> = side1.items.iter().copied().collect();
    let side2 = discard(&set1, &ints2);

    if side1.items.is_empty() && side2.items.is_empty() {
        return Ok(vec![Range::new(
            start_shift,
            start_shift + t1,
            start_shift,
            start_shift + t2,
        )]);
    }

    let (dchanges1, dchanges2) = myers_lcs(&side1.items, &side2.items, opts)?;
    let (changes1, changes2) = reindex(&side1, &side2, dchanges1, dchanges2);
    Ok(collect_changes(&changes1, &changes2, start_shift))
}

/// Diff two slices of string-like elements.
///
/// Returns 0-based half-open change ranges matching IntelliJ's
/// `Diff.buildChanges` output identically.
pub fn diff_slices<T: AsRef<str>>(items1: &[T], items2: &[T]) -> Vec<Range> {
    diff_slices_with_opts(items1, items2, MyersOptions::default())
        .expect("default MyersOptions never aborts")
}

/// Convenience wrapper for integer/byte slices with bounded edit-distance options.
pub fn diff_bytes_with_opts(
    items1: &[u8],
    items2: &[u8],
    opts: MyersOptions,
) -> Result<Vec<Range>, TooBig> {
    let n1 = items1.len();
    let n2 = items2.len();

    let mut start_shift = 0;
    let max_common = n1.min(n2);
    while start_shift < max_common && items1[start_shift] == items2[start_shift] {
        start_shift += 1;
    }

    let mut end_cut = 0;
    let max_cut = max_common - start_shift;
    while end_cut < max_cut && items1[n1 - 1 - end_cut] == items2[n2 - 1 - end_cut] {
        end_cut += 1;
    }

    let t1 = n1 - start_shift - end_cut;
    let t2 = n2 - start_shift - end_cut;
    if t1 == 0 || t2 == 0 {
        if t1 == 0 && t2 == 0 {
            return Ok(Vec::new());
        }
        return Ok(vec![Range::new(
            start_shift,
            start_shift + t1,
            start_shift,
            start_shift + t2,
        )]);
    }

    let ints1: Vec<u32> = items1[start_shift..start_shift + t1]
        .iter()
        .map(|&b| b as u32)
        .collect();
    let ints2: Vec<u32> = items2[start_shift..start_shift + t2]
        .iter()
        .map(|&b| b as u32)
        .collect();

    let set2: HashSet<u32> = ints2.iter().copied().collect();
    let side1 = discard(&set2, &ints1);
    let set1: HashSet<u32> = side1.items.iter().copied().collect();
    let side2 = discard(&set1, &ints2);

    if side1.items.is_empty() && side2.items.is_empty() {
        return Ok(vec![Range::new(
            start_shift,
            start_shift + t1,
            start_shift,
            start_shift + t2,
        )]);
    }

    let (dchanges1, dchanges2) = myers_lcs(&side1.items, &side2.items, opts)?;
    let (changes1, changes2) = reindex(&side1, &side2, dchanges1, dchanges2);
    Ok(collect_changes(&changes1, &changes2, start_shift))
}

/// Convenience wrapper for integer/byte slices (e.g., punctuation char diffing).
pub fn diff_bytes(items1: &[u8], items2: &[u8]) -> Vec<Range> {
    diff_bytes_with_opts(items1, items2, MyersOptions::default())
        .expect("default MyersOptions never aborts")
}
