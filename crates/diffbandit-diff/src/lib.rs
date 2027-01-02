//! Zero-dependency Rust port of JetBrains IntelliJ IDEA's diff and 3-way simple
//! conflict resolution engine (`com.intellij.util.diff`, Apache-2.0).
//!
//! # Main Entry Points
//! - [`compute_hunks`] / [`compute_hunks_from_lines`] — full IntelliJ line +
//!   word sub-block diff pipeline producing [`Hunk`]s with sub-hunks and
//!   intra-line emphasis spans.
//! - [`changed_spans`] — intra-line word/punctuation emphasis spans for a pair
//!   of lines.
//! - [`smart_align::compare_lines`] — raw 0-based half-open line change ranges.
//! - [`word_diff::compare_and_split`] / [`word_diff::inner_fragments`] /
//!   [`word_diff::compare_merge`] — word-level comparison primitives.
//! - [`merge::resolve_text`] / [`merge::resolve_lines`] /
//!   [`merge::build_regions`] / [`merge::plan_simple_resolutions`] — 3-way
//!   merge model and IntelliJ "Resolve simple conflicts".

pub mod fold;
pub mod folder;
pub mod hex;
pub mod merge;
pub mod moved;
pub mod myers;
pub mod range;
pub mod smart_align;
pub mod staging;
pub mod structured;
pub mod text;
pub mod unified;
pub mod word_diff;

use std::collections::BTreeMap;

pub use folder::{
    compare_folders, copy_path_recursive, files_equal, remove_path_recursive, FolderComparison,
    FolderEntryKind, FolderOptions, FolderRow, FolderSideMeta, FolderStatus,
};
pub use hex::{dump as hex_dump, is_binary, HexDump, HexOptions};
pub use moved::{detect_moved_blocks, MoveOptions, MovedBlock};
pub use range::{HunkKind, HunkSide, MergeRange, Range};
pub use structured::{
    detect_structured_format, project_structured, StructuredFormat, StructuredProjection,
};
pub use unified::{
    parse_unified_diff, strip_ansi, UnifiedBlock, UnifiedFile, UnifiedFileStatus, UnifiedHunk,
};

/// Options controlling line-level diff comparison.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DiffOptions {
    /// When `true`, selects IntelliJ's `IGNORE_WHITESPACES` policy so
    /// whitespace-only changes disappear from the diff.
    pub ignore_whitespace: bool,
}

/// Whether each side's last line ended with a newline terminator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EolFlags {
    pub left: bool,
    pub right: bool,
}

impl Default for EolFlags {
    fn default() -> Self {
        Self {
            left: true,
            right: true,
        }
    }
}

/// 1-based inclusive column byte span `[start, end]` within a single line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LineSpan {
    pub start: usize,
    pub end: usize,
}

impl LineSpan {
    #[inline]
    pub const fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }
}

/// Intra-line emphasis spans keyed by 1-based absolute line numbers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InnerSpans {
    pub left: BTreeMap<usize, Vec<LineSpan>>,
    pub right: BTreeMap<usize, Vec<LineSpan>>,
    /// 1-based column start of a pure insertion reaching EOL on a right line.
    pub add_start: BTreeMap<usize, usize>,
}

/// One word-driven sub-block partition inside a merged change [`Hunk`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubHunk {
    pub kind: HunkKind,
    pub left: HunkSide,
    pub right: HunkSide,
}

/// One diff hunk between left and right documents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hunk {
    /// 1-based hunk index.
    pub index: usize,
    pub kind: HunkKind,
    pub left: HunkSide,
    pub right: HunkSide,
    /// Present when word-level matching split this change block into >= 2
    /// sub-hunks (`merged = true`).
    pub sub_hunks: Option<Vec<SubHunk>>,
    /// Intra-line emphasis spans derived from the block-wide word matching.
    pub inner_spans: Option<InnerSpans>,
    /// True when the two sides differ in whether the final line has a newline.
    pub eol_change: bool,
}

/// Result of [`changed_spans`] for a single line pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedSpans {
    pub left: Vec<LineSpan>,
    pub right_changes: Vec<LineSpan>,
    pub prefix_len: usize,
    pub right_len: usize,
    pub change_end: usize,
    pub add_start: Option<usize>,
}

struct LinePiece {
    line: usize,
    start: usize,
    end: usize,
    at_eol: bool,
}

fn fragment_line_pieces<S: AsRef<str>>(
    range_s: usize,
    range_e: usize,
    lines: &[S],
    first_line: usize,
) -> Vec<LinePiece> {
    let mut out = Vec::new();
    let mut off = 0usize;
    for (k, line) in lines.iter().enumerate() {
        let line_len = line.as_ref().len();
        let line_s = off;
        let line_e = off + line_len;
        if line_s > range_e {
            break;
        }
        let s = range_s.max(line_s);
        let e = range_e.min(line_e);
        if s < e {
            out.push(LinePiece {
                line: first_line + k,
                start: s - line_s + 1,
                end: e - line_s,
                at_eol: e == line_e,
            });
        }
        off = line_e + 1;
    }
    out
}

fn join_lines<S: AsRef<str>>(lines: &[S]) -> String {
    if lines.is_empty() {
        return String::new();
    }
    let cap: usize = lines.iter().map(|l| l.as_ref().len() + 1).sum();
    let mut out = String::with_capacity(cap);
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str(line.as_ref());
    }
    out
}

// Guard block-level word diffing and single-line inner emphasis against huge
// blocks (e.g. large binary/hex/minified files) that would stall the UI in
// O(N*D) token Myers. When skipped, viewports compute per-line emphasis lazily
// for visible rows only.
const MAX_WORD_DIFF_BLOCK_LINES: usize = 800;
const MAX_WORD_DIFF_BLOCK_BYTES: usize = 131_072;
const MAX_INNER_LINE_BYTES: usize = 32_768;

fn block_sub_hunks<S1: AsRef<str>, S2: AsRef<str>>(
    left_lines: &[S1],
    right_lines: &[S2],
    range: Range,
) -> (Option<Vec<SubHunk>>, Option<InnerSpans>) {
    let (s1, e1, s2, e2) = (range.start1, range.end1, range.start2, range.end2);
    let c1 = e1 - s1;
    let c2 = e2 - s2;
    if c1 == 0 || c2 == 0 || (c1 + c2) > MAX_WORD_DIFF_BLOCK_LINES {
        return (None, None);
    }

    let bytes1: usize = left_lines[s1..e1]
        .iter()
        .map(|l| l.as_ref().len() + 1)
        .sum();
    let bytes2: usize = right_lines[s2..e2]
        .iter()
        .map(|l| l.as_ref().len() + 1)
        .sum();
    if bytes1 + bytes2 > MAX_WORD_DIFF_BLOCK_BYTES + 2 {
        return (None, None);
    }

    let t1 = join_lines(&left_lines[s1..e1]);
    let t2 = join_lines(&right_lines[s2..e2]);
    if t1.len() + t2.len() > MAX_WORD_DIFF_BLOCK_BYTES {
        return (None, None);
    }
    let Some(sub_blocks) = word_diff::try_compare_and_split(&t1, &t2, c1, c2) else {
        return (None, None);
    };

    let mut spans = InnerSpans::default();
    let mut subs = Vec::with_capacity(sub_blocks.len());

    for sb in sub_blocks {
        let r = sb.lines;
        let sc1 = r.end1 - r.start1;
        let sc2 = r.end2 - r.start2;
        subs.push(SubHunk {
            kind: HunkKind::classify(sc1, sc2),
            left: HunkSide::from_zero_based(s1 + r.start1, s1 + r.end1),
            right: HunkSide::from_zero_based(s2 + r.start2, s2 + r.end2),
        });

        let sub_left = &left_lines[(s1 + r.start1)..(s1 + r.end1)];
        let sub_right = &right_lines[(s2 + r.start2)..(s2 + r.end2)];
        let left_first = s1 + r.start1 + 1;
        let right_first = s2 + r.start2 + 1;

        for f in sb.fragments {
            for p in fragment_line_pieces(f.start1, f.end1, sub_left, left_first) {
                spans
                    .left
                    .entry(p.line)
                    .or_default()
                    .push(LineSpan::new(p.start, p.end));
            }
            let is_insertion = f.start1 == f.end1;
            for p in fragment_line_pieces(f.start2, f.end2, sub_right, right_first) {
                if is_insertion && p.at_eol {
                    spans
                        .add_start
                        .entry(p.line)
                        .and_modify(|prev| *prev = (*prev).min(p.start))
                        .or_insert(p.start);
                } else {
                    spans
                        .right
                        .entry(p.line)
                        .or_default()
                        .push(LineSpan::new(p.start, p.end));
                }
            }
        }
    }

    if subs.len() <= 1 {
        (None, Some(spans))
    } else {
        (Some(subs), Some(spans))
    }
}

fn mark_eol_change(
    hunks: &mut Vec<Hunk>,
    left_len: usize,
    right_len: usize,
    eol: Option<EolFlags>,
) {
    let flags = eol.unwrap_or_default();
    if flags.left == flags.right {
        return;
    }
    if let Some(last) = hunks.last_mut() {
        if text::reaches_end(last.left.start, last.left.count, left_len)
            && text::reaches_end(last.right.start, last.right.count, right_len)
        {
            last.eol_change = true;
            return;
        }
    }
    if left_len == 0 || right_len == 0 {
        return;
    }
    hunks.push(Hunk {
        index: hunks.len() + 1,
        kind: HunkKind::Change,
        left: HunkSide::new(left_len, 1),
        right: HunkSide::new(right_len, 1),
        sub_hunks: None,
        inner_spans: Some(InnerSpans::default()),
        eol_change: true,
    });
}

/// Compute O(N) row-aligned hunks for fixed-offset views (such as binary hex
/// dumps), keeping byte offsets aligned 1:1 without running Myers LCS or
/// block-level word diffing. Visible rows can compute per-line emphasis lazily
/// via [`changed_spans`].
pub fn compute_aligned_hunks<S1: AsRef<str>, S2: AsRef<str>>(
    left_lines: &[S1],
    right_lines: &[S2],
) -> Vec<Hunk> {
    let n1 = left_lines.len();
    let n2 = right_lines.len();
    if n1 == 0 && n2 == 0 {
        return Vec::new();
    }
    if n1 == 0 {
        return vec![Hunk {
            index: 1,
            kind: HunkKind::Add,
            left: HunkSide::new(0, 0),
            right: HunkSide::new(1, n2),
            sub_hunks: None,
            inner_spans: None,
            eol_change: false,
        }];
    }
    if n2 == 0 {
        return vec![Hunk {
            index: 1,
            kind: HunkKind::Delete,
            left: HunkSide::new(1, n1),
            right: HunkSide::new(0, 0),
            sub_hunks: None,
            inner_spans: None,
            eol_change: false,
        }];
    }

    let mut hunks = Vec::new();
    let common = n1.min(n2);
    let mut i = 0;
    let mut tail_absorbed = false;

    while i < common {
        if left_lines[i].as_ref() == right_lines[i].as_ref() {
            i += 1;
        } else {
            let start = i;
            while i < common && left_lines[i].as_ref() != right_lines[i].as_ref() {
                i += 1;
            }
            let (left_count, right_count) = if i >= common && n1 != n2 {
                tail_absorbed = true;
                (n1 - start, n2 - start)
            } else {
                (i - start, i - start)
            };
            hunks.push(Hunk {
                index: hunks.len() + 1,
                kind: HunkKind::Change,
                left: HunkSide::new(start + 1, left_count),
                right: HunkSide::new(start + 1, right_count),
                sub_hunks: None,
                inner_spans: None,
                eol_change: false,
            });
        }
    }

    if !tail_absorbed && n1 != n2 {
        if n2 > n1 {
            hunks.push(Hunk {
                index: hunks.len() + 1,
                kind: HunkKind::Add,
                left: HunkSide::new(n1, 0),
                right: HunkSide::new(n1 + 1, n2 - n1),
                sub_hunks: None,
                inner_spans: None,
                eol_change: false,
            });
        } else {
            hunks.push(Hunk {
                index: hunks.len() + 1,
                kind: HunkKind::Delete,
                left: HunkSide::new(n2 + 1, n1 - n2),
                right: HunkSide::new(n2, 0),
                sub_hunks: None,
                inner_spans: None,
                eol_change: false,
            });
        }
    }

    hunks
}

/// Compute hunks between pre-split line slices.
pub fn compute_hunks_from_lines<S1: AsRef<str>, S2: AsRef<str>>(
    left_lines: &[S1],
    right_lines: &[S2],
    opts: DiffOptions,
    eol: Option<EolFlags>,
) -> Vec<Hunk> {
    let ranges = smart_align::compare_lines(left_lines, right_lines, opts.ignore_whitespace);
    let mut hunks = Vec::with_capacity(ranges.len());

    for r in ranges {
        let c1 = r.end1 - r.start1;
        let c2 = r.end2 - r.start2;
        let (sub_hunks, inner_spans) = block_sub_hunks(left_lines, right_lines, r);
        hunks.push(Hunk {
            index: hunks.len() + 1,
            kind: HunkKind::classify(c1, c2),
            left: HunkSide::from_zero_based(r.start1, r.end1),
            right: HunkSide::from_zero_based(r.start2, r.end2),
            sub_hunks,
            inner_spans,
            eol_change: false,
        });
    }

    mark_eol_change(&mut hunks, left_lines.len(), right_lines.len(), eol);
    hunks
}

/// Compute hunks between two raw stored texts (decoding BOM/CRLF/LF/EOL like
/// Vim via [`text::decode`]).
pub fn compute_hunks(left_text: &str, right_text: &str, opts: DiffOptions) -> Vec<Hunk> {
    let (left_lines, left_fmt) = text::decode(left_text);
    let (right_lines, right_fmt) = text::decode(right_text);
    compute_hunks_from_lines(
        &left_lines,
        &right_lines,
        opts,
        Some(EolFlags {
            left: left_fmt.eol,
            right: right_fmt.eol,
        }),
    )
}

/// Compute intra-line emphasis spans for a pair of single lines.
pub fn changed_spans(left_line: &str, right_line: &str) -> ChangedSpans {
    let right_len = right_line.len();
    if left_line == right_line || left_line.len() + right_len > MAX_INNER_LINE_BYTES {
        return ChangedSpans {
            left: Vec::new(),
            right_changes: Vec::new(),
            prefix_len: 0,
            right_len,
            change_end: 0,
            add_start: None,
        };
    }

    let b1 = left_line.as_bytes();
    let b2 = right_line.as_bytes();
    let max_prefix = b1.len().min(b2.len());
    let mut prefix = 0;
    while prefix < max_prefix && b1[prefix] == b2[prefix] {
        prefix += 1;
    }

    let mut spans_left = Vec::new();
    let mut right_changes = Vec::new();
    let mut add_start = None;

    let fragments = word_diff::inner_fragments(left_line, right_line);
    let frag_count = fragments.len();
    for (i, f) in fragments.into_iter().enumerate() {
        if f.end1 > f.start1 {
            spans_left.push(LineSpan::new(f.start1 + 1, f.end1));
        }
        if f.end2 > f.start2 {
            if i + 1 == frag_count && f.start1 == f.end1 && f.end2 == right_len {
                add_start = Some(f.start2 + 1);
            } else {
                right_changes.push(LineSpan::new(f.start2 + 1, f.end2));
            }
        }
    }

    let change_end = right_changes.last().map_or(prefix, |s| s.end);

    ChangedSpans {
        left: spans_left,
        right_changes,
        prefix_len: prefix,
        right_len,
        change_end,
        add_start,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::merge::{
        build_regions, cluster_conflicts, plan_simple_resolutions, resolve_lines, resolve_text,
        side_lines, SimpleResolveOptions,
    };

    fn assert_hunks(
        label: &str,
        left: &[&str],
        right: &[&str],
        expected: &[(HunkKind, usize, usize, usize, usize)],
    ) -> Vec<Hunk> {
        let hunks = compute_hunks(&text::to_text(left), &text::to_text(right), DiffOptions::default());
        assert_eq!(hunks.len(), expected.len(), "{label}: hunk count");
        for (i, &(kind, ls, lc, rs, rc)) in expected.iter().enumerate() {
            let h = &hunks[i];
            assert_eq!(h.kind, kind, "{label}: hunk {} kind", i + 1);
            assert_eq!(h.left.start, ls, "{label}: hunk {} left start", i + 1);
            assert_eq!(h.left.count, lc, "{label}: hunk {} left count", i + 1);
            assert_eq!(h.right.start, rs, "{label}: hunk {} right start", i + 1);
            assert_eq!(h.right.count, rc, "{label}: hunk {} right count", i + 1);
        }
        hunks
    }

    #[test]
    fn intellij_oracle_goldens() {
        assert_hunks(
            "iw-realign",
            &[".{", "..{", "...{"],
            &["..{", "...{"],
            &[(HunkKind::Delete, 1, 1, 0, 0)],
        );

        assert_hunks(
            "blank-line slide",
            &["fun a() {", "    body", "}", "", "fun c() {", "    body", "}"],
            &[
                "fun a() {",
                "    body",
                "}",
                "",
                "fun b() {",
                "    body",
                "}",
                "",
                "fun c() {",
                "    body",
                "}",
            ],
            &[(HunkKind::Add, 4, 0, 5, 4)],
        );

        assert_hunks(
            "unimportant-line anchoring",
            &["alpha one", "{", "}", "", "beta two", "{", "}"],
            &[
                "gamma three",
                "{",
                "}",
                "",
                "alpha one",
                "{",
                "}",
                "",
                "beta two",
                "{",
                "}",
            ],
            &[(HunkKind::Add, 0, 0, 1, 4)],
        );

        assert_hunks(
            "block reorder",
            &["aa bb", "cc dd", "ee ff", "gg hh"],
            &["ee ff", "gg hh", "aa bb", "cc dd"],
            &[
                (HunkKind::Delete, 1, 2, 0, 0),
                (HunkKind::Add, 4, 0, 3, 2),
            ],
        );

        let hunks = assert_hunks(
            "word sub-blocks",
            &["val x = compute(a, b)", "return x"],
            &["val x = compute(a, b, c)", "log(x)", "return x"],
            &[(HunkKind::Change, 1, 1, 1, 2)],
        );
        assert!(hunks[0].sub_hunks.is_none());
        assert!(hunks[0].inner_spans.is_some());
    }

    #[test]
    fn simple_resolve_intellij_cases() {
        let opts = SimpleResolveOptions::default();
        let check = |base: &str, left: &str, right: &str, expected: Option<&str>, label: &str| {
            let got = resolve_text(left, base, right, opts);
            assert_eq!(got.as_deref(), expected, "{label}");
        };

        check("", "", "", Some(""), "empty texts");
        check("x x x", "x Y x", "x x x", Some("x Y x"), "change on one side");
        check("x x", "x x", "x Y x", Some("x Y x"), "insertion on one side");
        check("x X x", "x x", "x X x", Some("x x"), "deletion on one side");
        check("x x x", "x Y x", "x Y x", Some("x Y x"), "same change both sides");
        check("x X x", "x x", "x x", Some("x x"), "same deletion both sides");
        check("x x x", "x Y x x", "x x Z x", Some("x Y x Z x"), "separate insertions");
        check("x", "x Y", "Z x", Some("Z x Y"), "insertions at either end");
        check("x x", "x", "Z x x", Some("Z x"), "deletion and separate insertion");
        check("x x x", "x Y x", "x Z x", None, "different changes to one word conflict");
        check("x x", "x Y x", "x Z x", None, "different insertions at one point conflict");
        check(
            "version: 1.0.0",
            "version: 2.0.0",
            "version: 1.0.4",
            Some("version: 2.0.4"),
            "punctuation separates words (IDEA-200696)",
        );
        check("i\n", "i", "\ni", Some("i"), "regression: newline edits");
        check(
            "Y X Y",
            "Y C\nX\nC Y",
            "Y \nX\n Y",
            Some("Y \nC\nX\nC Y"),
            "regression: lines around a word",
        );
        check("foo(a, b)", "foo(a, b, c)", "bar(a, b)", Some("bar(a, b, c)"), "issue #17 example");

        let base = [
            "  public static class ChangeData {",
            "    @NotNull public final ChangeKind kind;",
            "  }",
            "",
            "  private enum ChangeKind {",
            "    MODIFIED((byte)0),",
            "    RENAMED_FROM((byte)1);",
        ]
        .join("\n");
        let left = [
            "  public enum ChangeKind {",
            "    NOT_CHANGED((byte)-1),",
            "    MODIFIED((byte)0),",
            "    ADDED((byte)1);",
        ]
        .join("\n");
        let right = [
            "  public static class ChangeData {",
            "  @NotNull public final ChangeKind kind;",
            "}",
            "",
            "private enum ChangeKind {",
            "  MODIFIED((byte)0),",
            "  RENAMED_FROM((byte)1);",
        ]
        .join("\n");
        let expected = [
            "  public enum ChangeKind {",
            "    NOT_CHANGED((byte)-1),",
            "  MODIFIED((byte)0),",
            "  ADDED((byte)1);",
        ]
        .join("\n");

        check(&base, &left, &right, Some(&expected), "reindent does not block rename");
        assert_eq!(
            resolve_text(
                &left,
                &base,
                &right,
                SimpleResolveOptions {
                    ignore_whitespace: false
                }
            ),
            None
        );

        assert_eq!(
            resolve_lines(&["x"], &[] as &[&str], &["x"], opts),
            Some(Vec::new())
        );
        assert_eq!(
            resolve_lines(&["x"], &[""], &["x"], opts),
            Some(vec![String::new()])
        );
    }

    #[test]
    fn merge_planning_and_clustering() {
        let base = ["keep", "foo(a, b)", "keep2", "x = 1", "keep3"];
        let local_lines = ["keep", "foo(a, b, c)", "keep2", "x = 2", "keep3"];
        let remote_lines = ["keep", "bar(a, b)", "keep2", "x = 3", "keep3"];

        let regions = build_regions(&base, &local_lines, &remote_lines, DiffOptions::default());
        assert_eq!(regions.conflicts.len(), 2);

        let clusters = cluster_conflicts(&regions.conflicts);
        assert_eq!(clusters.len(), 2);
        assert_eq!(
            side_lines(&base, &local_lines, &regions.local_hunks, 2, 1),
            Some(vec!["foo(a, b, c)".to_string()])
        );

        let plan = plan_simple_resolutions(
            &base,
            &local_lines,
            &remote_lines,
            &base,
            &regions,
            DiffOptions::default(),
            SimpleResolveOptions::default(),
        );
        assert_eq!(plan.edits.len(), 1);
        assert_eq!(plan.not_simple, 1);

        let result = text::replace_range(
            &base,
            plan.edits[0].start,
            plan.edits[0].count,
            &plan.edits[0].replacement,
        );
        assert_eq!(
            result.join("|"),
            "keep|bar(a, b, c)|keep2|x = 1|keep3"
        );

        let again = plan_simple_resolutions(
            &base,
            &local_lines,
            &remote_lines,
            &result,
            &regions,
            DiffOptions::default(),
            SimpleResolveOptions::default(),
        );
        assert_eq!(again.edits.len(), 0);
        assert_eq!(again.touched, 1);
    }

    #[test]
    fn text_decode_encode_roundtrip() {
        for raw in [
            "",
            "a\nb\n",
            "a\nb",
            "a\r\nb\r\n",
            "a\r\nb",
            "a\r\nb\n",
            "\u{FEFF}hello\nworld\n",
            "\u{FEFF}",
        ] {
            let (lines, fmt) = text::decode(raw);
            let back = text::encode(&lines, fmt);
            assert_eq!(back, raw, "roundtrip failed for {raw:?}");
        }
    }

    #[test]
    fn eol_change_detection() {
        let hunks = compute_hunks("a\nb\n", "a\nb", DiffOptions::default());
        assert_eq!(hunks.len(), 1);
        assert!(hunks[0].eol_change);
        assert_eq!(hunks[0].left, HunkSide::new(2, 1));
        assert_eq!(hunks[0].right, HunkSide::new(2, 1));
    }

    #[test]
    fn continuous_script_word_diff() {
        let cs = changed_spans("こんにちは世界", "こんにちは日本");
        assert_eq!(cs.left.len(), 1);
        assert_eq!(cs.right_changes.len(), 1);
        assert_eq!(cs.prefix_len, "こんにちは".len());
    }

    #[test]
    fn hunk_staging_multi_hunk_offset_and_eol() {
        use crate::staging::{apply_hunk_to_index_text, staged_hunk_states, HunkStageState};

        let head = "line1\nline2\nline3\nline4\nline5\nline6\n";
        let worktree = "line1_a\nline1_b\nline2\nline3\nline4\nline5_new\nline6\n";
        let hunks = compute_hunks(head, worktree, DiffOptions::default());
        assert_eq!(hunks.len(), 2);

        // Initially nothing staged.
        assert_eq!(
            staged_hunk_states(head, head, worktree, &hunks, DiffOptions::default()),
            vec![HunkStageState::Unstaged, HunkStageState::Unstaged]
        );

        // Stage hunk #2 first, then stage hunk #1 (line numbers shift!).
        let idx1 = apply_hunk_to_index_text(
            head,
            head,
            worktree,
            &hunks[1],
            false,
            DiffOptions::default(),
        )
        .unwrap();
        assert_eq!(
            staged_hunk_states(head, &idx1, worktree, &hunks, DiffOptions::default()),
            vec![HunkStageState::Unstaged, HunkStageState::Staged]
        );

        let idx2 = apply_hunk_to_index_text(
            head,
            &idx1,
            worktree,
            &hunks[0],
            false,
            DiffOptions::default(),
        )
        .unwrap();
        assert_eq!(idx2, worktree);
        assert_eq!(
            staged_hunk_states(head, &idx2, worktree, &hunks, DiffOptions::default()),
            vec![HunkStageState::Staged, HunkStageState::Staged]
        );

        // Unstage hunk #1 while hunk #2 stays staged.
        let idx3 = apply_hunk_to_index_text(
            head,
            &idx2,
            worktree,
            &hunks[0],
            true,
            DiffOptions::default(),
        )
        .unwrap();
        assert_eq!(idx3, idx1);
        assert_eq!(
            staged_hunk_states(head, &idx3, worktree, &hunks, DiffOptions::default()),
            vec![HunkStageState::Unstaged, HunkStageState::Staged]
        );

        // EOL-only hunk staging and unstaging.
        let eol_head = "alpha\nbeta\n";
        let eol_wt = "alpha\nbeta";
        let eol_hunks = compute_hunks(eol_head, eol_wt, DiffOptions::default());
        assert_eq!(eol_hunks.len(), 1);
        let staged_eol = apply_hunk_to_index_text(
            eol_head,
            eol_head,
            eol_wt,
            &eol_hunks[0],
            false,
            DiffOptions::default(),
        )
        .unwrap();
        assert_eq!(staged_eol, eol_wt);
        let unstaged_eol = apply_hunk_to_index_text(
            eol_head,
            &staged_eol,
            eol_wt,
            &eol_hunks[0],
            true,
            DiffOptions::default(),
        )
        .unwrap();
        assert_eq!(unstaged_eol, eol_head);
    }

    #[test]
    fn merge_document_lifecycle_and_undo_redo() {
        use crate::merge::{ConflictChoice, MergeDocument, SimpleResolveOptions};

        let base = "top\nctx1\nfoo(a, b)\nmid\nval = 1\nctx2\nbottom\n";
        let local = "TOP_NONCONFLICT\nctx1\nbar(a, b)\nmid\nval = 2\nctx2\nbottom\n";
        let remote = "top\nctx1\nfoo(a, b, c)\nmid\nval = 3\nctx2\nBOTTOM_NONCONFLICT\n";

        let mut doc = MergeDocument::new(base, local, remote, DiffOptions::default());
        // Non-conflicting top & bottom changes are applied automatically.
        assert_eq!(doc.slots.len(), 2);
        assert_eq!(doc.unresolved_count(), 2);
        assert_eq!(doc.result_lines[0], "TOP_NONCONFLICT");
        assert_eq!(doc.result_lines.last().unwrap(), "BOTTOM_NONCONFLICT");

        // Simple resolve solves slot 0 (`bar(a, b, c)`) and leaves slot 1 (`val = 2` vs `3`).
        let summary = doc.resolve_all_simple(SimpleResolveOptions::default());
        assert_eq!(summary.resolved, 1);
        assert_eq!(summary.remaining, 1);
        assert_eq!(doc.slots[0].choice, ConflictChoice::SimpleResolved);
        assert_eq!(doc.slots[1].choice, ConflictChoice::Unresolved);
        assert_eq!(doc.result_lines[2], "bar(a, b, c)");

        // Accept both (local first) on slot 1 — expands line count and marks resolved.
        assert!(doc.accept_both(1, true));
        assert!(doc.is_resolved());
        assert_eq!(
            doc.result_text(),
            "TOP_NONCONFLICT\nctx1\nbar(a, b, c)\nmid\nval = 2\nval = 3\nctx2\nBOTTOM_NONCONFLICT\n"
        );

        // Undo reverts slot 1 back to unresolved; redo restores it.
        assert!(doc.undo());
        assert_eq!(doc.unresolved_count(), 1);
        assert_eq!(doc.slots[1].choice, ConflictChoice::Unresolved);
        assert!(doc.redo());
        assert!(doc.is_resolved());

        // Reset slot 1 and accept remote.
        assert!(doc.reset_conflict(1));
        assert_eq!(doc.slots[1].choice, ConflictChoice::Unresolved);
        assert!(doc.accept_remote(1));
        assert_eq!(doc.slots[1].choice, ConflictChoice::Remote);
        assert_eq!(
            doc.result_text(),
            "TOP_NONCONFLICT\nctx1\nbar(a, b, c)\nmid\nval = 3\nctx2\nBOTTOM_NONCONFLICT\n"
        );
        assert!(!doc.left_diff_hunks().is_empty());
        assert!(!doc.right_diff_hunks().is_empty());
    }

    #[test]
    fn compute_aligned_hunks_preserves_offsets_and_tails() {
        assert!(compute_aligned_hunks(&["a", "b"], &["a", "b"]).is_empty());

        let added = compute_aligned_hunks::<&str, &str>(&[], &["x", "y"]);
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].kind, HunkKind::Add);
        assert_eq!(added[0].left, HunkSide::new(0, 0));
        assert_eq!(added[0].right, HunkSide::new(1, 2));

        let deleted = compute_aligned_hunks::<&str, &str>(&["x", "y"], &[]);
        assert_eq!(deleted.len(), 1);
        assert_eq!(deleted[0].kind, HunkKind::Delete);
        assert_eq!(deleted[0].left, HunkSide::new(1, 2));
        assert_eq!(deleted[0].right, HunkSide::new(0, 0));

        // Disjoint changed runs + unabsorbed trailing addition.
        let h = compute_aligned_hunks(&["a", "b1", "c", "d"], &["a", "b2", "c", "d", "e"]);
        assert_eq!(h.len(), 2);
        assert_eq!(h[0].kind, HunkKind::Change);
        assert_eq!(h[0].left, HunkSide::new(2, 1));
        assert_eq!(h[0].right, HunkSide::new(2, 1));
        assert_eq!(h[1].kind, HunkKind::Add);
        assert_eq!(h[1].left, HunkSide::new(4, 0));
        assert_eq!(h[1].right, HunkSide::new(5, 1));

        // Trailing unequal tail absorbed into final change run.
        let h2 = compute_aligned_hunks(&["a", "b1"], &["a", "b2", "c"]);
        assert_eq!(h2.len(), 1);
        assert_eq!(h2[0].kind, HunkKind::Change);
        assert_eq!(h2[0].left, HunkSide::new(2, 1));
        assert_eq!(h2[0].right, HunkSide::new(2, 2));
    }

    #[test]
    fn divergent_64k_hex_dumps_do_not_stall_compute_hunks_or_myers() {
        use std::time::Instant;

        let make_bytes = |mut seed: u32, len: usize| -> Vec<u8> {
            let mut out = Vec::with_capacity(len);
            for _ in 0..len {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                out.push(((seed >> 16) & 0xFF) as u8);
            }
            out[0] = 0;
            out
        };
        let left_bytes = make_bytes(1, 70_000);
        let right_bytes = make_bytes(2, 70_000);
        let ld = hex::dump(&left_bytes, HexOptions::default());
        let rd = hex::dump(&right_bytes, HexOptions::default());
        assert_eq!(ld.lines.len(), 4097);
        assert_eq!(rd.lines.len(), 4097);

        // Issue #7: O(N) aligned hex hunks must complete in milliseconds.
        let t0 = Instant::now();
        let aligned = compute_aligned_hunks(&ld.lines, &rd.lines);
        assert!(
            t0.elapsed().as_secs_f64() < 0.5,
            "compute_aligned_hunks took {:?}",
            t0.elapsed()
        );
        assert!(!aligned.is_empty());

        // Even full compute_hunks on 4,097 completely divergent hex lines must
        // stay bounded (previously hung 30-50s in unbounded word-level Myers).
        let t1 = Instant::now();
        let hunks = compute_hunks(&ld.text, &rd.text, DiffOptions::default());
        assert!(
            t1.elapsed().as_secs_f64() < 2.0,
            "compute_hunks on 64KB divergent hex took {:?}",
            t1.elapsed()
        );
        assert!(!hunks.is_empty());
        assert!(hunks[0].sub_hunks.is_none());

        // Oversized single lines must skip inner emphasis cleanly.
        let huge_l = "a ".repeat(20_000);
        let huge_r = "b ".repeat(20_000);
        let cs = changed_spans(&huge_l, &huge_r);
        assert!(cs.left.is_empty());
        assert!(cs.right_changes.is_empty());

        // Bounded Myers honors abort_on_too_big and non-aborting budget cap.
        let seq_a: Vec<String> = (0..300).map(|i| format!("t{}", i % 17)).collect();
        let seq_b: Vec<String> = (0..300).map(|i| format!("t{}", (i * 5 + 3) % 17)).collect();
        assert!(myers::diff_slices_with_opts(
            &seq_a,
            &seq_b,
            myers::MyersOptions {
                max_edit_distance: Some(40),
                abort_on_too_big: true,
            }
        )
        .is_err());
        let capped = myers::diff_slices_with_opts(
            &seq_a,
            &seq_b,
            myers::MyersOptions {
                max_edit_distance: Some(40),
                abort_on_too_big: false,
            },
        )
        .unwrap();
        assert_eq!(capped, vec![Range::new(0, 300, 0, 300)]);
    }
}
