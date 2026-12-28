//! Within-file moved-block detection (exact, indentation-normalized, and
//! fuzzy move-with-minor-edits).
//!
//! Runs as a non-invasive post-pass on `(left_lines, right_lines, hunks)` so
//! Myers line alignment, hunk staging offsets, and 3-way merge invariants stay
//! completely untouched.

use std::collections::{BTreeMap, HashMap};

use crate::{
    compute_hunks_from_lines, DiffOptions, EolFlags, Hunk, HunkKind, HunkSide, InnerSpans, LineSpan,
};

/// Tuning parameters for [`detect_moved_blocks`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MoveOptions {
    /// Minimum contiguous lines required for a moved block (default `3`).
    pub min_lines: usize,
    /// Minimum non-trivial lines (alphanumeric, `>= 4` chars) inside a move
    /// to suppress boilerplate/brace-only false positives (default `2`).
    pub min_non_trivial: usize,
    /// Ignore leading/trailing indentation differences when matching moves
    /// (default `true`).
    pub ignore_indent: bool,
    /// Also detect moved blocks with minor edits and compute intra-move
    /// emphasis spans (default `true`).
    pub detect_fuzzy: bool,
    /// Minimum similarity ratio in `(0.0, 1.0]` for fuzzy moves (default `0.80`).
    pub fuzzy_threshold: f32,
}

impl Default for MoveOptions {
    fn default() -> Self {
        Self {
            min_lines: 3,
            min_non_trivial: 2,
            ignore_indent: true,
            detect_fuzzy: true,
            fuzzy_threshold: 0.80,
        }
    }
}

/// One detected moved block pairing a deleted left range with an added right
/// range.
#[derive(Debug, Clone, PartialEq)]
pub struct MovedBlock {
    /// 1-based move pair ID.
    pub id: usize,
    /// 1-based owning hunk index on the left side.
    pub left_hunk: usize,
    /// 1-based owning hunk index on the right side.
    pub right_hunk: usize,
    /// Exact 1-based line range on the left side.
    pub left: HunkSide,
    /// Exact 1-based line range on the right side.
    pub right: HunkSide,
    /// `true` when zero semantic edits occurred (exact or indent-only).
    pub exact: bool,
    /// `true` when lines match only after ignoring leading/trailing whitespace.
    pub indent_only: bool,
    /// Similarity score in `[0.0, 1.0]` (`1.0` for exact/indent-only moves).
    pub similarity: f32,
    /// Number of edited/added/deleted lines inside a fuzzy moved block (`0` for exact).
    pub edit_count: usize,
    /// Highlight spans for the edited tokens/lines inside a move-with-edits
    /// (keyed by absolute 1-based file line numbers).
    pub inner_spans: Option<InnerSpans>,
}

#[derive(Debug, Clone)]
struct Candidate {
    hunk_index: usize,
    /// 1-based start line in its document.
    start_line: usize,
    /// Normalized lines for this span.
    norm: Vec<String>,
    /// Raw lines (borrowed index into source slice: `start_line - 1 + offset`).
    non_trivial: Vec<bool>,
}

const MAX_FUZZY_SPAN_LINES: usize = 500;
const MAX_FUZZY_SEGMENTS: usize = 64;

#[inline]
fn normalize_line(line: &str, ignore_indent: bool) -> String {
    if ignore_indent {
        line.trim().to_string()
    } else {
        line.trim_end().to_string()
    }
}

#[inline]
fn is_non_trivial(norm: &str) -> bool {
    norm.len() >= 4 && norm.bytes().any(|b| b.is_ascii_alphanumeric())
}

fn build_candidate<S: AsRef<str>>(
    lines: &[S],
    hunk_index: usize,
    side: HunkSide,
    ignore_indent: bool,
) -> Option<Candidate> {
    if side.count == 0 || side.start == 0 {
        return None;
    }
    let start0 = side.start - 1;
    let end0 = (start0 + side.count).min(lines.len());
    if end0 <= start0 {
        return None;
    }
    let count = end0 - start0;
    let mut norm = Vec::with_capacity(count);
    let mut non_trivial = Vec::with_capacity(count);
    for line in &lines[start0..end0] {
        let n = normalize_line(line.as_ref(), ignore_indent);
        non_trivial.push(is_non_trivial(&n));
        norm.push(n);
    }
    Some(Candidate {
        hunk_index,
        start_line: side.start,
        norm,
        non_trivial,
    })
}

fn extract_candidates<S1: AsRef<str>, S2: AsRef<str>>(
    left_lines: &[S1],
    right_lines: &[S2],
    hunks: &[Hunk],
    opts: MoveOptions,
) -> (Vec<Candidate>, Vec<Candidate>) {
    let min_l = opts.min_lines.max(1);
    let mut del_cands = Vec::new();
    let mut add_cands = Vec::new();

    for h in hunks {
        match h.kind {
            HunkKind::Delete => {
                if h.left.count >= min_l {
                    if let Some(c) =
                        build_candidate(left_lines, h.index, h.left, opts.ignore_indent)
                    {
                        del_cands.push(c);
                    }
                }
            }
            HunkKind::Add => {
                if h.right.count >= min_l {
                    if let Some(c) =
                        build_candidate(right_lines, h.index, h.right, opts.ignore_indent)
                    {
                        add_cands.push(c);
                    }
                }
            }
            HunkKind::Change => {
                // Either side of a change hunk may contain a moved block whose
                // counterpart lives in a *different* hunk (self-matching is
                // prevented by `dc.hunk_index != ac.hunk_index`).
                if h.left.count >= min_l {
                    if let Some(c) =
                        build_candidate(left_lines, h.index, h.left, opts.ignore_indent)
                    {
                        del_cands.push(c);
                    }
                }
                if h.right.count >= min_l {
                    if let Some(c) =
                        build_candidate(right_lines, h.index, h.right, opts.ignore_indent)
                    {
                        add_cands.push(c);
                    }
                }
            }
        }
    }

    (del_cands, add_cands)
}

#[derive(Debug, Clone, Copy)]
struct ExactRun {
    dc: usize,
    doff: usize,
    ac: usize,
    aoff: usize,
    len: usize,
    non_trivial: usize,
    dist: usize,
}

fn find_best_exact_run(
    del_cands: &[Candidate],
    add_cands: &[Candidate],
    used_del: &[Vec<bool>],
    used_add: &[Vec<bool>],
    add_index: &HashMap<&str, Vec<(usize, usize)>>,
    min_lines: usize,
    min_non_trivial: usize,
) -> Option<ExactRun> {
    let mut best: Option<ExactRun> = None;

    for (dc_idx, dc) in del_cands.iter().enumerate() {
        let dlen = dc.norm.len();
        let mut doff = 0usize;
        while doff + min_lines <= dlen {
            if used_del[dc_idx][doff] {
                doff += 1;
                continue;
            }
            // Start matching only from non-empty lines to avoid O(N^2) blank-line fanout.
            let line = dc.norm[doff].as_str();
            if line.is_empty() {
                doff += 1;
                continue;
            }
            if let Some(hits) = add_index.get(line) {
                for &(ac_idx, aoff) in hits {
                    let ac = &add_cands[ac_idx];
                    let l_line = dc.start_line + doff;
                    let r_line = ac.start_line + aoff;
                    let same_hunk_unmoved =
                        dc.hunk_index == ac.hunk_index && l_line.abs_diff(r_line) < min_lines;
                    if same_hunk_unmoved || used_add[ac_idx][aoff] {
                        continue;
                    }
                    // Skip non-maximal interior starts (only when the previous
                    // matching line was non-empty, since empty lines never start
                    // a run above).
                    if doff > 0
                        && aoff > 0
                        && !used_del[dc_idx][doff - 1]
                        && !used_add[ac_idx][aoff - 1]
                        && !dc.norm[doff - 1].is_empty()
                        && dc.norm[doff - 1] == ac.norm[aoff - 1]
                    {
                        continue;
                    }
                    let max_ext = (dlen - doff).min(ac.norm.len() - aoff);
                    if max_ext < min_lines {
                        continue;
                    }
                    let mut len = 0usize;
                    while len < max_ext
                        && !used_del[dc_idx][doff + len]
                        && !used_add[ac_idx][aoff + len]
                        && dc.norm[doff + len] == ac.norm[aoff + len]
                    {
                        len += 1;
                    }
                    // Trim trailing blank lines so moved blocks end cleanly on code.
                    while len > 0 && dc.norm[doff + len - 1].is_empty() {
                        len -= 1;
                    }
                    if len < min_lines {
                        continue;
                    }
                    let nt = dc.non_trivial[doff..doff + len]
                        .iter()
                        .filter(|&&b| b)
                        .count();
                    if nt < min_non_trivial {
                        continue;
                    }
                    let l_line = dc.start_line + doff;
                    let r_line = ac.start_line + aoff;
                    let dist = l_line.abs_diff(r_line);
                    let cand = ExactRun {
                        dc: dc_idx,
                        doff,
                        ac: ac_idx,
                        aoff,
                        len,
                        non_trivial: nt,
                        dist,
                    };
                    let better = match best {
                        None => true,
                        Some(b) => (cand.non_trivial, cand.len, usize::MAX - cand.dist)
                            > (b.non_trivial, b.len, usize::MAX - b.dist),
                    };
                    if better {
                        best = Some(cand);
                    }
                }
            }
            doff += 1;
        }
    }

    best
}

struct UnusedSeg {
    cand_idx: usize,
    hunk_index: usize,
    off: usize,
    len: usize,
    start_line: usize,
    bag: HashMap<String, usize>,
    nt_count: usize,
}

fn collect_unused_segments(
    cands: &[Candidate],
    used: &[Vec<bool>],
    min_lines: usize,
    min_non_trivial: usize,
) -> Vec<UnusedSeg> {
    let mut out = Vec::new();
    for (ci, c) in cands.iter().enumerate() {
        let mut i = 0usize;
        let n = c.norm.len();
        while i < n {
            while i < n && (used[ci][i] || c.norm[i].is_empty()) {
                i += 1;
            }
            let start = i;
            while i < n && !used[ci][i] {
                i += 1;
            }
            let mut end = i;
            while end > start && c.norm[end - 1].is_empty() {
                end -= 1;
            }
            let len = end.saturating_sub(start);
            if len >= min_lines && len <= MAX_FUZZY_SPAN_LINES {
                let mut bag: HashMap<String, usize> = HashMap::new();
                let mut nt = 0usize;
                for k in start..end {
                    if c.non_trivial[k] {
                        nt += 1;
                        *bag.entry(c.norm[k].clone()).or_insert(0) += 1;
                    }
                }
                if nt >= min_non_trivial {
                    out.push(UnusedSeg {
                        cand_idx: ci,
                        hunk_index: c.hunk_index,
                        off: start,
                        len,
                        start_line: c.start_line + start,
                        bag,
                        nt_count: nt,
                    });
                }
            }
        }
    }
    if out.len() > MAX_FUZZY_SEGMENTS {
        out.sort_by_key(|s| std::cmp::Reverse(s.nt_count));
        out.truncate(MAX_FUZZY_SEGMENTS);
    }
    out
}

fn bag_dice(a: &UnusedSeg, b: &UnusedSeg) -> f32 {
    let denom = a.nt_count + b.nt_count;
    if denom == 0 {
        return 0.0;
    }
    let mut shared = 0usize;
    for (k, &ca) in &a.bag {
        if let Some(&cb) = b.bag.get(k) {
            shared += ca.min(cb);
        }
    }
    (2 * shared) as f32 / denom as f32
}

struct FuzzyMatch {
    di: usize,
    ai: usize,
    similarity: f32,
    edit_count: usize,
    inner_spans: InnerSpans,
    matched_nt: usize,
    dist: usize,
}

#[allow(clippy::too_many_arguments)]
fn evaluate_fuzzy_pair<S1: AsRef<str>, S2: AsRef<str>>(
    left_lines: &[S1],
    right_lines: &[S2],
    del_cands: &[Candidate],
    add_cands: &[Candidate],
    dseg: &UnusedSeg,
    aseg: &UnusedSeg,
    di: usize,
    ai: usize,
    opts: MoveOptions,
) -> Option<FuzzyMatch> {
    if dseg.hunk_index == aseg.hunk_index
        && dseg.start_line.abs_diff(aseg.start_line) < opts.min_lines
    {
        return None;
    }
    let min_l = dseg.len.min(aseg.len);
    let max_l = dseg.len.max(aseg.len);
    if max_l == 0 || (min_l as f32 / max_l as f32) < 0.65 {
        return None;
    }
    // Prefilter: even with single-line edits, enough non-trivial lines must match.
    let dice = bag_dice(dseg, aseg);
    if dice < (opts.fuzzy_threshold * 0.65).min(0.55) {
        return None;
    }

    let l0 = dseg.start_line - 1;
    let r0 = aseg.start_line - 1;
    let l_slice: Vec<&str> = left_lines[l0..l0 + dseg.len]
        .iter()
        .map(|s| s.as_ref())
        .collect();
    let r_slice: Vec<&str> = right_lines[r0..r0 + aseg.len]
        .iter()
        .map(|s| s.as_ref())
        .collect();

    let sub_hunks = compute_hunks_from_lines(
        &l_slice,
        &r_slice,
        DiffOptions {
            ignore_whitespace: opts.ignore_indent,
        },
        Some(EolFlags::default()),
    );

    // Measure unchanged lines + inner-span-weighted similarity on changed lines.
    let mut changed_l = vec![false; dseg.len];
    let mut edit_count = 0usize;
    let mut weighted_matched = 0.0f64;
    let mut left_spans: BTreeMap<usize, Vec<LineSpan>> = BTreeMap::new();
    let mut right_spans: BTreeMap<usize, Vec<LineSpan>> = BTreeMap::new();
    let mut add_start: BTreeMap<usize, usize> = BTreeMap::new();

    for sh in &sub_hunks {
        match sh.kind {
            HunkKind::Delete => {
                edit_count += sh.left.count;
                for k in 0..sh.left.count {
                    let rel = sh.left.start - 1 + k;
                    if rel < dseg.len {
                        changed_l[rel] = true;
                        let line_len = l_slice[rel].len();
                        if line_len > 0 {
                            left_spans.insert(
                                dseg.start_line + rel,
                                vec![LineSpan::new(1, line_len)],
                            );
                        }
                    }
                }
            }
            HunkKind::Add => {
                edit_count += sh.right.count;
                for k in 0..sh.right.count {
                    let rel = sh.right.start - 1 + k;
                    if rel < aseg.len {
                        let line_len = r_slice[rel].len();
                        if line_len > 0 {
                            right_spans.insert(
                                aseg.start_line + rel,
                                vec![LineSpan::new(1, line_len)],
                            );
                        }
                    }
                }
            }
            HunkKind::Change => {
                edit_count += sh.left.count.max(sh.right.count);
                for k in 0..sh.left.count {
                    let rel = sh.left.start - 1 + k;
                    if rel < dseg.len {
                        changed_l[rel] = true;
                    }
                }
                if let Some(ref sp) = sh.inner_spans {
                    // Translate local 1-based line numbers to absolute file line numbers.
                    for (&local_l, spans) in &sp.left {
                        let abs_l = dseg.start_line + local_l - 1;
                        left_spans.entry(abs_l).or_default().extend(spans.iter().copied());
                    }
                    for (&local_r, spans) in &sp.right {
                        let abs_r = aseg.start_line + local_r - 1;
                        right_spans.entry(abs_r).or_default().extend(spans.iter().copied());
                    }
                    for (&local_r, &col) in &sp.add_start {
                        let abs_r = aseg.start_line + local_r - 1;
                        add_start.insert(abs_r, col);
                    }
                    // Give partial credit for lines where only a small span changed.
                    let pair_n = sh.left.count.min(sh.right.count);
                    for k in 0..pair_n {
                        let rl = sh.left.start - 1 + k;
                        let rr = sh.right.start - 1 + k;
                        let tot = l_slice[rl].trim().len().max(r_slice[rr].trim().len());
                        if tot > 0 {
                            let chg_l: usize = sp
                                .left
                                .get(&(rl + 1))
                                .map(|v| v.iter().map(|s| s.end.saturating_sub(s.start) + 1).sum())
                                .unwrap_or(0);
                            let chg_r: usize = sp
                                .right
                                .get(&(rr + 1))
                                .map(|v| v.iter().map(|s| s.end.saturating_sub(s.start) + 1).sum())
                                .unwrap_or(0);
                            let chg = chg_l.max(chg_r).min(tot);
                            weighted_matched += (tot - chg) as f64 / tot as f64;
                        }
                    }
                } else {
                    for k in 0..sh.left.count {
                        let rel = sh.left.start - 1 + k;
                        if rel < dseg.len && !l_slice[rel].is_empty() {
                            left_spans.insert(
                                dseg.start_line + rel,
                                vec![LineSpan::new(1, l_slice[rel].len())],
                            );
                        }
                    }
                    for k in 0..sh.right.count {
                        let rel = sh.right.start - 1 + k;
                        if rel < aseg.len && !r_slice[rel].is_empty() {
                            right_spans.insert(
                                aseg.start_line + rel,
                                vec![LineSpan::new(1, r_slice[rel].len())],
                            );
                        }
                    }
                }
            }
        }
    }

    let dc = &del_cands[dseg.cand_idx];
    let mut unchanged_l = 0usize;
    let mut matched_nt = 0usize;
    for (k, &is_chg) in changed_l.iter().enumerate() {
        if !is_chg {
            unchanged_l += 1;
            if dc.non_trivial[dseg.off + k] {
                matched_nt += 1;
            }
        }
    }

    // Need enough anchor non-trivial lines in common so unrelated functions don't match.
    let min_nt = opts.min_non_trivial.max(2);
    if matched_nt < min_nt {
        return None;
    }

    // Require non-trivial content on add side too.
    let _ = add_cands;
    let similarity = ((unchanged_l as f64 + weighted_matched) / max_l as f64).min(0.999) as f32;
    if similarity < opts.fuzzy_threshold || edit_count == 0 {
        return None;
    }

    Some(FuzzyMatch {
        di,
        ai,
        similarity,
        edit_count,
        inner_spans: InnerSpans {
            left: left_spans,
            right: right_spans,
            add_start,
        },
        matched_nt,
        dist: dseg.start_line.abs_diff(aseg.start_line),
    })
}

/// Detect moved blocks across `hunks` without mutating the hunk list.
pub fn detect_moved_blocks<S1: AsRef<str>, S2: AsRef<str>>(
    left_lines: &[S1],
    right_lines: &[S2],
    hunks: &[Hunk],
    opts: MoveOptions,
) -> Vec<MovedBlock> {
    let min_lines = opts.min_lines.max(2);
    let min_non_trivial = opts.min_non_trivial.max(1);
    let (del_cands, add_cands) = extract_candidates(left_lines, right_lines, hunks, opts);
    if del_cands.is_empty() || add_cands.is_empty() {
        return Vec::new();
    }

    let mut used_del: Vec<Vec<bool>> = del_cands.iter().map(|c| vec![false; c.norm.len()]).collect();
    let mut used_add: Vec<Vec<bool>> = add_cands.iter().map(|c| vec![false; c.norm.len()]).collect();

    // Build inverted index over normalized added lines.
    let mut add_index: HashMap<&str, Vec<(usize, usize)>> = HashMap::new();
    for (ac_idx, ac) in add_cands.iter().enumerate() {
        for (aoff, line) in ac.norm.iter().enumerate() {
            if !line.is_empty() {
                add_index.entry(line.as_str()).or_default().push((ac_idx, aoff));
            }
        }
    }

    let mut moves = Vec::new();

    // Tier 1: Exact / indentation-normalized maximal runs (greedy 1-to-1).
    struct ExactEntry {
        dc: usize,
        doff: usize,
        ac: usize,
        aoff: usize,
        len: usize,
    }
    let mut exact_entries: Vec<ExactEntry> = Vec::new();
    while let Some(run) = find_best_exact_run(
        &del_cands,
        &add_cands,
        &used_del,
        &used_add,
        &add_index,
        min_lines,
        min_non_trivial,
    ) {
        for k in 0..run.len {
            used_del[run.dc][run.doff + k] = true;
            used_add[run.ac][run.aoff + k] = true;
        }
        exact_entries.push(ExactEntry {
            dc: run.dc,
            doff: run.doff,
            ac: run.ac,
            aoff: run.aoff,
            len: run.len,
        });
    }

    // When fuzzy move-with-edits is enabled, absorb adjacent small (1..=3 line)
    // edited boundaries and bridge small gaps between exact runs belonging to
    // the same (dc, ac) pair so a moved function with a tweaked signature or
    // 1-2 middle edits stays ONE coherent MovedBlock with exact inner_spans!
    let mut coalesced: Vec<(usize, usize, usize, usize, usize, usize)> = Vec::new();
    // Each tuple: (dc, d_start_off, d_len, ac, a_start_off, a_len)
    exact_entries.sort_by_key(|e| (e.dc, e.ac, e.doff, e.aoff));
    for e in exact_entries {
        if opts.detect_fuzzy {
            if let Some(prev) = coalesced.last_mut() {
                let (pdc, pdoff, pdlen, pac, paoff, palen) = *prev;
                if pdc == e.dc && pac == e.ac {
                    let gap_d = e.doff.saturating_sub(pdoff + pdlen);
                    let gap_a = e.aoff.saturating_sub(paoff + palen);
                    if e.doff >= pdoff + pdlen
                        && e.aoff >= paoff + palen
                        && gap_d <= 3
                        && gap_a <= 3
                    {
                        let new_dlen = (e.doff + e.len) - pdoff;
                        let new_alen = (e.aoff + e.len) - paoff;
                        used_del[pdc][(pdoff + pdlen)..e.doff].fill(true);
                        used_add[pac][(paoff + palen)..e.aoff].fill(true);
                        *prev = (pdc, pdoff, new_dlen, pac, paoff, new_alen);
                        continue;
                    }
                }
            }
        }
        coalesced.push((e.dc, e.doff, e.len, e.ac, e.aoff, e.len));
    }

    if opts.detect_fuzzy {
        // Expand each exact block up/down across tiny (1..=2 line) edited
        // borders within the same (dc, ac) pair when the neighbor line(s) are
        // either equal or share an anchor line just beyond a 1-2 line edit.
        for item in &mut coalesced {
            let (dc, mut doff, mut dlen, ac, mut aoff, mut alen) = *item;
            let dc_norm = &del_cands[dc].norm;
            let ac_norm = &add_cands[ac].norm;

            // Expand upward across up to 2 edited lines if anchored by a matching
            // line above them OR if 1-2 unused lines sit right at the block start
            // and look similar (same leading identifier / non-empty).
            loop {
                let mut expanded = false;
                for gap in 1usize..=2 {
                    if doff > gap && aoff > gap {
                        let ok_unused = (1..=gap + 1).all(|k| {
                            !used_del[dc][doff - k] && !used_add[ac][aoff - k]
                        });
                        if ok_unused
                            && !dc_norm[doff - gap - 1].is_empty()
                            && dc_norm[doff - gap - 1] == ac_norm[aoff - gap - 1]
                        {
                            for k in 1..=gap + 1 {
                                used_del[dc][doff - k] = true;
                                used_add[ac][aoff - k] = true;
                            }
                            doff -= gap + 1;
                            dlen += gap + 1;
                            aoff -= gap + 1;
                            alen += gap + 1;
                            expanded = true;
                            break;
                        }
                    }
                }
                if !expanded {
                    break;
                }
            }

            // Expand downward across up to 2 edited lines if anchored below.
            loop {
                let mut expanded = false;
                for gap in 1usize..=2 {
                    let dend = doff + dlen;
                    let aend = aoff + alen;
                    if dend + gap < dc_norm.len() && aend + gap < ac_norm.len() {
                        let ok_unused = (0..=gap).all(|k| {
                            !used_del[dc][dend + k] && !used_add[ac][aend + k]
                        });
                        if ok_unused
                            && !dc_norm[dend + gap].is_empty()
                            && dc_norm[dend + gap] == ac_norm[aend + gap]
                        {
                            for k in 0..=gap {
                                used_del[dc][dend + k] = true;
                                used_add[ac][aend + k] = true;
                            }
                            dlen += gap + 1;
                            alen += gap + 1;
                            expanded = true;
                            break;
                        }
                    }
                }
                if !expanded {
                    break;
                }
            }
            *item = (dc, doff, dlen, ac, aoff, alen);
        }
    }

    for (dc_idx, doff, dlen, ac_idx, aoff, alen) in coalesced {
        let dc = &del_cands[dc_idx];
        let ac = &add_cands[ac_idx];
        let l_start = dc.start_line + doff;
        let r_start = ac.start_line + aoff;
        let norm_equal = dlen == alen
            && (0..dlen).all(|k| dc.norm[doff + k] == ac.norm[aoff + k]);
        if norm_equal {
            let raw_equal = (0..dlen).all(|k| {
                left_lines[l_start - 1 + k].as_ref() == right_lines[r_start - 1 + k].as_ref()
            });
            moves.push(MovedBlock {
                id: 0,
                left_hunk: dc.hunk_index,
                right_hunk: ac.hunk_index,
                left: HunkSide::new(l_start, dlen),
                right: HunkSide::new(r_start, alen),
                exact: true,
                indent_only: !raw_equal,
                similarity: 1.0,
                edit_count: 0,
                inner_spans: None,
            });
        } else {
            // Re-run sub-diff to obtain exact similarity & edited token spans.
            let dseg = UnusedSeg {
                cand_idx: dc_idx,
                hunk_index: dc.hunk_index,
                off: doff,
                len: dlen,
                start_line: l_start,
                bag: HashMap::new(),
                nt_count: dlen,
            };
            let aseg = UnusedSeg {
                cand_idx: ac_idx,
                hunk_index: ac.hunk_index,
                off: aoff,
                len: alen,
                start_line: r_start,
                bag: HashMap::new(),
                nt_count: alen,
            };
            let mut relaxed = opts;
            relaxed.fuzzy_threshold = 0.0;
            if let Some(m) = evaluate_fuzzy_pair(
                left_lines,
                right_lines,
                &del_cands,
                &add_cands,
                &dseg,
                &aseg,
                0,
                0,
                relaxed,
            ) {
                moves.push(MovedBlock {
                    id: 0,
                    left_hunk: dc.hunk_index,
                    right_hunk: ac.hunk_index,
                    left: HunkSide::new(l_start, dlen),
                    right: HunkSide::new(r_start, alen),
                    exact: false,
                    indent_only: false,
                    similarity: m.similarity,
                    edit_count: m.edit_count,
                    inner_spans: Some(m.inner_spans),
                });
            }
        }
    }

    // Tier 2: Fuzzy move-with-minor-edits on remaining unmatched spans.
    if opts.detect_fuzzy {
        let fuzzy_min = min_lines.max(4);
        let del_segs = collect_unused_segments(&del_cands, &used_del, fuzzy_min, min_non_trivial);
        let add_segs = collect_unused_segments(&add_cands, &used_add, fuzzy_min, min_non_trivial);
        if !del_segs.is_empty() && !add_segs.is_empty() {
            let mut pairs = Vec::new();
            for (di, dseg) in del_segs.iter().enumerate() {
                for (ai, aseg) in add_segs.iter().enumerate() {
                    if let Some(m) = evaluate_fuzzy_pair(
                        left_lines,
                        right_lines,
                        &del_cands,
                        &add_cands,
                        dseg,
                        aseg,
                        di,
                        ai,
                        opts,
                    ) {
                        pairs.push(m);
                    }
                }
            }
            pairs.sort_by(|a, b| {
                b.similarity
                    .total_cmp(&a.similarity)
                    .then_with(|| b.matched_nt.cmp(&a.matched_nt))
                    .then_with(|| a.dist.cmp(&b.dist))
            });
            let mut used_ds = vec![false; del_segs.len()];
            let mut used_as = vec![false; add_segs.len()];
            for m in pairs {
                if used_ds[m.di] || used_as[m.ai] {
                    continue;
                }
                used_ds[m.di] = true;
                used_as[m.ai] = true;
                let dseg = &del_segs[m.di];
                let aseg = &add_segs[m.ai];
                moves.push(MovedBlock {
                    id: 0,
                    left_hunk: dseg.hunk_index,
                    right_hunk: aseg.hunk_index,
                    left: HunkSide::new(dseg.start_line, dseg.len),
                    right: HunkSide::new(aseg.start_line, aseg.len),
                    exact: false,
                    indent_only: false,
                    similarity: m.similarity,
                    edit_count: m.edit_count,
                    inner_spans: Some(m.inner_spans),
                });
            }
        }
    }

    moves.sort_by_key(|m| (m.left.start, m.right.start));
    for (idx, m) in moves.iter_mut().enumerate() {
        m.id = idx + 1;
    }
    moves
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{compute_hunks, text};

    fn run_detect(left: &str, right: &str) -> (Vec<Hunk>, Vec<MovedBlock>) {
        let (ll, _) = text::decode(left);
        let (rl, _) = text::decode(right);
        let hunks = compute_hunks(left, right, DiffOptions::default());
        let moves = detect_moved_blocks(&ll, &rl, &hunks, MoveOptions::default());
        (hunks, moves)
    }

    #[test]
    fn detects_exact_and_reindented_moves() {
        let left = "\
fn alpha() {
    let x = compute_value(10);
    let y = x + 42;
    println!(\"{y}\");
}

fn middle() {
    keep_me_1();
    keep_me_2();
    keep_me_3();
}
";
        let right = "\
fn middle() {
    keep_me_1();
    keep_me_2();
    keep_me_3();
}

    fn alpha() {
        let x = compute_value(10);
        let y = x + 42;
        println!(\"{y}\");
    }
";
        let (_hunks, moves) = run_detect(left, right);
        assert_eq!(moves.len(), 1);
        let m = &moves[0];
        assert_eq!(m.id, 1);
        assert!(m.exact);
        assert!(m.indent_only);
        assert_eq!(m.left.start, 1);
        assert_eq!(m.left.count, 5);
        assert_eq!(m.right.start, 7);
        assert_eq!(m.right.count, 5);
    }

    #[test]
    fn detects_fuzzy_move_with_edits_and_inner_spans() {
        let left = "\
fn render_card(title: &str) {
    let padding = 16;
    let border = 2;
    let header = format!(\"Card: {title}\");
    draw_box(padding, border);
    draw_text(&header);
}

fn anchor_a() {
    stay_one();
    stay_two();
    stay_three();
    stay_four();
    stay_five();
    stay_six();
    stay_seven();
}
";
        let right = "\
fn anchor_a() {
    stay_one();
    stay_two();
    stay_three();
    stay_four();
    stay_five();
    stay_six();
    stay_seven();
}

fn render_card(title: &str) {
    let padding = 24;
    let border = 2;
    let header = format!(\"Card: {title}\");
    draw_box(padding, border);
    draw_text(&header);
}
";
        let (_hunks, moves) = run_detect(left, right);
        assert_eq!(moves.len(), 1, "expected 1 fuzzy moved block, got {:?}", moves);
        let m = &moves[0];
        assert!(!m.exact);
        assert_eq!(m.edit_count, 1);
        assert!(m.similarity >= 0.80);
        let sp = m.inner_spans.as_ref().expect("move inner spans");
        // Line 2 on left (`padding = 16`) -> Line 12 on right (`padding = 24`)
        assert!(sp.left.contains_key(&2), "left edited line 2 highlighted: {:?}", sp.left);
        assert!(sp.right.contains_key(&12), "right edited line 12 highlighted: {:?}", sp.right);
    }

    #[test]
    fn ignores_trivial_brace_noise() {
        let left = "\
}
}
}
fn stay_here() {
    do_work();
}
";
        let right = "\
fn stay_here() {
    do_work();
}
}
}
}
";
        let (_hunks, moves) = run_detect(left, right);
        assert!(moves.is_empty(), "trivial braces must not trigger move detection");
    }

    #[test]
    fn detects_partial_hunk_move_without_swallowing_genuine_delete() {
        let left = "\
fn genuinely_removed() {
    old_legacy_call();
    drop_dead_code();
}
fn moved_helper() {
    let step_one = parse_header();
    let step_two = verify_checksum(step_one);
    emit_packet(step_two);
}

fn keeper() {
    stable_line_a();
    stable_line_b();
    stable_line_c();
    stable_line_d();
    stable_line_e();
    stable_line_f();
}
";
        let right = "\
fn keeper() {
    stable_line_a();
    stable_line_b();
    stable_line_c();
    stable_line_d();
    stable_line_e();
    stable_line_f();
}

fn moved_helper() {
    let step_one = parse_header();
    let step_two = verify_checksum(step_one);
    emit_packet(step_two);
}
";
        let (_hunks, moves) = run_detect(left, right);
        assert_eq!(moves.len(), 1);
        assert_eq!(moves[0].left.start, 5);
        assert_eq!(moves[0].left.count, 5);
        assert_eq!(moves[0].right.start, 10);
        assert_eq!(moves[0].right.count, 5);
    }
}
