//! Rust port of the word layer of IntelliJ's diff engine (`ByWordRt.kt`,
//! `ChunkOptimizer.WordChunkOptimizer`, `LineFragmentSplitter.kt`,
//! `ComparisonMergeUtil.FairMergeBuilder` from `intellij-community`
//! `platform/util/diff`, Apache-2.0).

use crate::myers;
use crate::range::{
    changes_from_unchanged, strip_whitespace, unchanged_from_changes, MergeRange, Range,
};

const WORD_MYERS_OPTS: myers::MyersOptions = myers::MyersOptions {
    max_edit_distance: Some(4_000),
    abort_on_too_big: true,
};
const PUNCT_MYERS_OPTS: myers::MyersOptions = myers::MyersOptions {
    max_edit_distance: Some(4_000),
    abort_on_too_big: false,
};

/// Comparison policy for three-way word comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MergeWordPolicy {
    Default,
    IgnoreWhitespace,
}

/// A single word or newline token with 0-based half-open byte offsets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WordChunk<'a> {
    pub start: usize,
    pub end: usize,
    pub newline: bool,
    pub key: &'a str,
}

/// One sub-block returned by [`compare_and_split`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubBlock {
    /// Block-local 0-based half-open line range `[s1, e1)` / `[s2, e2)`.
    pub lines: Range,
    /// Sub-block start byte offsets inside the block texts.
    pub offset1: usize,
    pub offset2: usize,
    /// Inner difference byte ranges relative to the sub-block texts.
    pub fragments: Vec<Range>,
}

/// `TrimUtil.isPunctuation`: ASCII punctuation minus `'_'`.
#[inline]
fn is_punctuation(b: u8) -> bool {
    if b == b'_' {
        return false;
    }
    matches!(b, 33..=47 | 58..=64 | 91..=96 | 123..=126)
}

#[inline]
fn is_space_byte(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r')
}

#[inline]
fn is_space_enter_tab(bytes: &[u8], i: usize) -> bool {
    matches!(bytes.get(i), Some(b' ' | b'\n' | b'\t'))
}

/// `TrimUtil.isContinuousScript`: scripts written without spaces get one word
/// per character (CJK, kana, Thai, Javanese).
#[inline]
fn is_continuous_script(cp: u32) -> bool {
    if cp < 128 {
        return false;
    }
    matches!(
        cp,
        0x2E80..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x20000..=0x2FA1F
            | 0x0E00..=0x0E7F
            | 0xA980..=0xA9DF
    )
}

/// `ByWordRt.getInlineChunks`: tokenize text into word chunks and newline
/// chunks with 0-based half-open byte offsets.
pub fn tokenize(text: &str) -> Vec<WordChunk<'_>> {
    let mut chunks = Vec::new();
    let mut word_start: Option<usize> = None;

    for (i, ch) in text.char_indices() {
        let cp = ch as u32;
        let width = ch.len_utf8();
        let is_alpha = !(cp < 128 && (is_space_byte(cp as u8) || is_punctuation(cp as u8)));
        let is_word_part = is_alpha && !is_continuous_script(cp);

        if is_word_part {
            if word_start.is_none() {
                word_start = Some(i);
            }
        } else {
            if let Some(ws) = word_start.take() {
                chunks.push(WordChunk {
                    start: ws,
                    end: i,
                    newline: false,
                    key: &text[ws..i],
                });
            }
            if is_alpha {
                chunks.push(WordChunk {
                    start: i,
                    end: i + width,
                    newline: false,
                    key: &text[i..i + width],
                });
            } else if cp == b'\n' as u32 {
                chunks.push(WordChunk {
                    start: i,
                    end: i + 1,
                    newline: true,
                    key: "\n",
                });
            }
        }
    }

    if let Some(ws) = word_start {
        chunks.push(WordChunk {
            start: ws,
            end: text.len(),
            newline: false,
            key: &text[ws..],
        });
    }

    chunks
}

#[inline]
fn has_whitespace_between(bytes: &[u8], from: usize, to: usize) -> bool {
    if from >= to {
        return false;
    }
    for i in from..to {
        let b = bytes.get(i).copied().unwrap_or(b' ');
        if is_space_byte(b) {
            return true;
        }
    }
    false
}

fn is_separated(bytes: &[u8], w1: &WordChunk<'_>, w2: &WordChunk<'_>) -> bool {
    if w1.newline || w2.newline {
        return true;
    }
    has_whitespace_between(bytes, w1.end, w2.start)
}

fn find_sequence_edge_shift(
    bytes: &[u8],
    words: &[WordChunk<'_>],
    offset: isize,
    count: usize,
    left_to_right: bool,
) -> isize {
    for i in 0..count {
        let (idx1, idx2) = if left_to_right {
            (offset + i as isize, offset + i as isize + 1)
        } else {
            (offset - i as isize - 1, offset - i as isize)
        };
        if idx1 < 0 || idx2 < 0 || (idx1 as usize) >= words.len() || (idx2 as usize) >= words.len()
        {
            return -1;
        }
        if is_separated(bytes, &words[idx1 as usize], &words[idx2 as usize]) {
            return (i + 1) as isize;
        }
    }
    -1
}

#[allow(clippy::too_many_arguments)]
fn get_word_shift(
    text1: &[u8],
    text2: &[u8],
    words1: &[WordChunk<'_>],
    words2: &[WordChunk<'_>],
    touch_left: bool,
    equal_forward: usize,
    equal_backward: usize,
    r2: Range,
) -> isize {
    let (touch_words, touch_text, touch_start) = if touch_left {
        (words1, text1, r2.start1 as isize)
    } else {
        (words2, text2, r2.start2 as isize)
    };

    if touch_start <= 0 || (touch_start as usize) >= touch_words.len() {
        return 0;
    }
    let before = &touch_words[(touch_start - 1) as usize];
    let at = &touch_words[touch_start as usize];
    if is_separated(touch_text, before, at) {
        return 0;
    }

    let left_shift =
        find_sequence_edge_shift(touch_text, touch_words, touch_start, equal_forward, true);
    if left_shift > 0 {
        return left_shift;
    }
    let right_shift = find_sequence_edge_shift(
        touch_text,
        touch_words,
        touch_start - 1,
        equal_backward,
        false,
    );
    if right_shift > 0 {
        return -right_shift;
    }
    0
}

fn optimize_word_chunks(
    text1: &str,
    text2: &str,
    words1: &[WordChunk<'_>],
    words2: &[WordChunk<'_>],
    unchanged: &[Range],
) -> Vec<Range> {
    let n1 = words1.len();
    let n2 = words2.len();
    let b1 = text1.as_bytes();
    let b2 = text2.as_bytes();

    let mut ranges: Vec<Range> = Vec::with_capacity(unchanged.len());

    for &u in unchanged {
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

            let mut equal_forward = 0;
            let e1 = (r1.end1 + count2).min(n1);
            let e2 = (r1.end2 + count2).min(n2);
            while r1.end1 + equal_forward < e1
                && r1.end2 + equal_forward < e2
                && words1[r1.end1 + equal_forward].key == words2[r1.end2 + equal_forward].key
            {
                equal_forward += 1;
            }

            let mut equal_backward = 0;
            let s1 = r2.start1.saturating_sub(count1);
            let s2 = r2.start2.saturating_sub(count1);
            while r2.start1 - equal_backward > s1
                && r2.start2 - equal_backward > s2
                && words1[r2.start1 - equal_backward - 1].key
                    == words2[r2.start2 - equal_backward - 1].key
            {
                equal_backward += 1;
            }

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
                let shift = get_word_shift(
                    b1,
                    b2,
                    words1,
                    words2,
                    touch_left,
                    equal_forward,
                    equal_backward,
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

    ranges
}

struct WordBlock {
    words: Range,
    offsets: Range,
}

struct PendingChunk {
    block: WordBlock,
    has_equal_words: bool,
    has_words_inside: bool,
    is_equal_iw: bool,
}

fn split_word_blocks(
    text1: &str,
    text2: &str,
    words1: &[WordChunk<'_>],
    words2: &[WordChunk<'_>],
    unchanged: &[Range],
) -> Vec<WordBlock> {
    let n1 = words1.len();
    let n2 = words2.len();
    let mut result = Vec::new();
    let mut last1: isize = -1;
    let mut last2: isize = -1;
    let mut pending: Option<PendingChunk> = None;

    let get_offset = |words: &[WordChunk<'_>], text: &str, index: isize| -> usize {
        if index == -1 {
            0
        } else if index == words.len() as isize {
            text.len()
        } else {
            words[index as usize].end
        }
    };

    let has_words_inside = |block: &WordBlock| -> bool {
        for w in &words1[block.words.start1..block.words.end1] {
            if !w.newline {
                return true;
            }
        }
        for w in &words2[block.words.start2..block.words.end2] {
            if !w.newline {
                return true;
            }
        }
        false
    };

    let create_chunk =
        |s1: isize, s2: isize, e1: isize, e2: isize, has_equal_words: bool| -> PendingChunk {
            let so1 = get_offset(words1, text1, s1);
            let so2 = get_offset(words2, text2, s2);
            let eo1 = get_offset(words1, text1, e1);
            let eo2 = get_offset(words2, text2, e2);
            let block = WordBlock {
                words: Range::new(
                    (s1 + 1).max(0) as usize,
                    ((e1 + 1).max(0) as usize).min(n1),
                    (s2 + 1).max(0) as usize,
                    ((e2 + 1).max(0) as usize).min(n2),
                ),
                offsets: Range::new(so1, eo1, so2, eo2),
            };
            let inside = has_words_inside(&block);
            let is_equal_iw = strip_whitespace(&text1[so1..eo1]) == strip_whitespace(&text2[so2..eo2]);
            PendingChunk {
                block,
                has_equal_words,
                has_words_inside: inside,
                is_equal_iw,
            }
        };

    let should_merge = |c1: &PendingChunk, c2: &PendingChunk| -> bool {
        if !c1.has_equal_words && !c2.has_equal_words {
            return true;
        }
        if c1.is_equal_iw && c2.is_equal_iw {
            return true;
        }
        if !c1.has_words_inside || !c2.has_words_inside {
            return true;
        }
        false
    };

    let merge_chunks = |c1: PendingChunk, c2: PendingChunk| -> PendingChunk {
        let block = WordBlock {
            words: Range::new(
                c1.block.words.start1,
                c2.block.words.end1,
                c1.block.words.start2,
                c2.block.words.end2,
            ),
            offsets: Range::new(
                c1.block.offsets.start1,
                c2.block.offsets.end1,
                c1.block.offsets.start2,
                c2.block.offsets.end2,
            ),
        };
        PendingChunk {
            block,
            has_equal_words: c1.has_equal_words || c2.has_equal_words,
            has_words_inside: c1.has_words_inside || c2.has_words_inside,
            is_equal_iw: c1.is_equal_iw && c2.is_equal_iw,
        }
    };

    let mut add_line_chunk = |e1: isize, e2: isize, has_equal_words: bool| {
        if last1 > e1 || last2 > e2 {
            return;
        }
        let mut chunk = create_chunk(last1, last2, e1, e2, has_equal_words);
        if chunk.block.offsets.is_empty() {
            return;
        }
        if let Some(prev) = pending.take() {
            if should_merge(&prev, &chunk) {
                chunk = merge_chunks(prev, chunk);
            } else {
                result.push(prev.block);
            }
        }
        pending = Some(chunk);
        last1 = e1;
        last2 = e2;
    };

    let is_first_in_line = |words: &[WordChunk<'_>], index: usize| -> bool {
        index == 0 || words[index - 1].newline
    };

    let mut has_equal_words = false;
    for range in unchanged {
        for i in 0..(range.end1 - range.start1) {
            let index1 = range.start1 + i;
            let index2 = range.start2 + i;
            if words1[index1].newline && words2[index2].newline {
                add_line_chunk(index1 as isize, index2 as isize, has_equal_words);
                has_equal_words = false;
            } else {
                if is_first_in_line(words1, index1) && is_first_in_line(words2, index2) {
                    add_line_chunk(index1 as isize - 1, index2 as isize - 1, has_equal_words);
                }
                has_equal_words = true;
            }
        }
    }
    add_line_chunk(n1 as isize, n2 as isize, has_equal_words);

    if let Some(prev) = pending {
        result.push(prev.block);
    }

    result
}

struct SimpleChangeBuilder {
    index1: usize,
    index2: usize,
    n1: usize,
    n2: usize,
    changes: Vec<Range>,
}

impl SimpleChangeBuilder {
    fn new(n1: usize, n2: usize) -> Self {
        Self {
            index1: 0,
            index2: 0,
            n1,
            n2,
            changes: Vec::new(),
        }
    }

    fn mark_equal(&mut self, s1: usize, s2: usize, e1: usize, e2: usize) {
        if s1 == e1 && s2 == e2 {
            return;
        }
        if self.index1 != s1 || self.index2 != s2 {
            self.changes
                .push(Range::new(self.index1, s1, self.index2, s2));
        }
        self.index1 = e1;
        self.index2 = e2;
    }

    fn finish(mut self) -> Vec<Range> {
        if self.index1 != self.n1 || self.index2 != self.n2 {
            self.changes
                .push(Range::new(self.index1, self.n1, self.index2, self.n2));
        }
        self.changes
    }
}

fn compare_punctuation(text1: &[u8], text2: &[u8]) -> Vec<Range> {
    let mut chars1 = Vec::new();
    let mut offsets1 = Vec::new();
    for (i, &b) in text1.iter().enumerate() {
        if is_punctuation(b) {
            chars1.push(b);
            offsets1.push(i);
        }
    }

    let mut chars2 = Vec::new();
    let mut offsets2 = Vec::new();
    for (i, &b) in text2.iter().enumerate() {
        if is_punctuation(b) {
            chars2.push(b);
            offsets2.push(i);
        }
    }

    let unchanged = unchanged_from_changes(
        &myers::diff_bytes_with_opts(&chars1, &chars2, PUNCT_MYERS_OPTS)
            .expect("PUNCT_MYERS_OPTS never aborts"),
        chars1.len(),
        chars2.len(),
    );

    let mut builder = SimpleChangeBuilder::new(text1.len(), text2.len());
    for range in unchanged {
        for i in 0..(range.end1 - range.start1) {
            let o1 = offsets1[range.start1 + i];
            let o2 = offsets2[range.start2 + i];
            builder.mark_equal(o1, o2, o1 + 1, o2 + 1);
        }
    }
    unchanged_from_changes(&builder.finish(), text1.len(), text2.len())
}

#[derive(Clone, Copy)]
struct PendingGap {
    s1: usize,
    s2: usize,
    e1: usize,
    e2: usize,
}

fn match_adjustment_delimiters(
    text1: &str,
    text2: &str,
    words1: &[WordChunk<'_>],
    words2: &[WordChunk<'_>],
    unchanged: &[Range],
) -> Vec<Range> {
    let b1 = text1.as_bytes();
    let b2 = text2.as_bytes();
    let len1 = b1.len();
    let len2 = b2.len();
    let n1 = words1.len();
    let n2 = words2.len();
    let mut builder = SimpleChangeBuilder::new(len1, len2);
    let mut last: Option<PendingGap> = None;

    let match_range = |builder: &mut SimpleChangeBuilder, s1: usize, s2: usize, e1: usize, e2: usize| {
        if s1 == e1 && s2 == e2 {
            return;
        }
        let matched = compare_punctuation(&b1[s1..e1], &b2[s2..e2]);
        for ch in matched {
            builder.mark_equal(s1 + ch.start1, s2 + ch.start2, s1 + ch.end1, s2 + ch.end2);
        }
    };

    #[allow(clippy::too_many_arguments)]
    let match_complex = |builder: &mut SimpleChangeBuilder,
                         one_text: &[u8],
                         one_start: usize,
                         two_text_a: &[u8],
                         a_start: usize,
                         two_text_b: &[u8],
                         b_start: usize,
                         mirrored: bool| {
        let mut merged = Vec::with_capacity(two_text_a.len() + two_text_b.len());
        merged.extend_from_slice(two_text_a);
        merged.extend_from_slice(two_text_b);
        let matched = compare_punctuation(one_text, &merged);
        let seam = two_text_a.len();
        for ch in matched {
            let mut emit = |os1: usize, oe1: usize, os2: usize, oe2: usize, other_base: usize| {
                if mirrored {
                    builder.mark_equal(
                        other_base + os2,
                        one_start + os1,
                        other_base + oe2,
                        one_start + oe1,
                    );
                } else {
                    builder.mark_equal(
                        one_start + os1,
                        other_base + os2,
                        one_start + oe1,
                        other_base + oe2,
                    );
                }
            };
            if ch.end2 <= seam {
                emit(ch.start1, ch.end1, ch.start2, ch.end2, a_start);
            } else if ch.start2 >= seam {
                emit(ch.start1, ch.end1, ch.start2 - seam, ch.end2 - seam, b_start);
            } else {
                let len_a = seam - ch.start2;
                emit(ch.start1, ch.start1 + len_a, ch.start2, seam, a_start);
                emit(ch.start1 + len_a, ch.end1, 0, ch.end2 - seam, b_start);
            }
        }
    };

    let match_backward = |builder: &mut SimpleChangeBuilder,
                          last: &mut Option<PendingGap>,
                          index1: usize,
                          index2: usize| {
        let s1 = if index1 == 0 { 0 } else { words1[index1 - 1].end };
        let s2 = if index2 == 0 { 0 } else { words2[index2 - 1].end };
        let e1 = if index1 == n1 { len1 } else { words1[index1].start };
        let e2 = if index2 == n2 { len2 } else { words2[index2].start };

        let prev = last.take().expect("match_forward must precede match_backward");
        if prev.s1 == s1 && prev.s2 == s2 {
            match_range(builder, s1, s2, e1, e2);
        } else if prev.s1 < s1 && prev.s2 < s2 {
            match_range(builder, prev.s1, prev.s2, prev.e1, prev.e2);
            match_range(builder, s1, s2, e1, e2);
        } else if prev.s1 == s1 && prev.e1 == e1 {
            match_complex(
                builder,
                &b1[s1..e1],
                s1,
                &b2[prev.s2..prev.e2],
                prev.s2,
                &b2[s2..e2],
                s2,
                false,
            );
        } else if prev.s2 == s2 && prev.e2 == e2 {
            match_complex(
                builder,
                &b2[s2..e2],
                s2,
                &b1[prev.s1..prev.e1],
                prev.s1,
                &b1[s1..e1],
                s1,
                true,
            );
        }
    };

    let match_forward = |last: &mut Option<PendingGap>, index1: isize, index2: isize| {
        let s1 = if index1 == -1 { 0 } else { words1[index1 as usize].end };
        let s2 = if index2 == -1 { 0 } else { words2[index2 as usize].end };
        let e1 = if (index1 + 1) as usize == n1 {
            len1
        } else {
            words1[(index1 + 1) as usize].start
        };
        let e2 = if (index2 + 1) as usize == n2 {
            len2
        } else {
            words2[(index2 + 1) as usize].start
        };
        *last = Some(PendingGap { s1, s2, e1, e2 });
    };

    match_forward(&mut last, -1, -1);
    for range in unchanged {
        for i in 0..(range.end1 - range.start1) {
            let index1 = range.start1 + i;
            let index2 = range.start2 + i;
            match_backward(&mut builder, &mut last, index1, index2);
            builder.mark_equal(
                words1[index1].start,
                words2[index2].start,
                words1[index1].end,
                words2[index2].end,
            );
            match_forward(&mut last, index1 as isize, index2 as isize);
        }
    }
    match_backward(&mut builder, &mut last, n1, n2);

    builder.finish()
}

fn default_corrector(changes: &[Range], text1: &str, text2: &str) -> Vec<Range> {
    let b1 = text1.as_bytes();
    let b2 = text2.as_bytes();
    let mut out = Vec::with_capacity(changes.len());
    for range in changes {
        let (s1, s2, e1, e2) = (range.start1, range.start2, range.end1, range.end2);
        let mut end_cut = 0;
        while s1 < e1 - end_cut
            && s2 < e2 - end_cut
            && b1[e1 - end_cut - 1] == b2[e2 - end_cut - 1]
            && is_space_byte(b1[e1 - end_cut - 1])
        {
            end_cut += 1;
        }
        let mut start_cut = 0;
        while s1 + start_cut < e1 - end_cut
            && s2 + start_cut < e2 - end_cut
            && b1[s1 + start_cut] == b2[s2 + start_cut]
            && is_space_byte(b1[s1 + start_cut])
        {
            start_cut += 1;
        }
        let r = Range::new(s1 + start_cut, e1 - end_cut, s2 + start_cut, e2 - end_cut);
        if !r.is_empty() {
            out.push(r);
        }
    }
    out
}

/// `ByWordRt.compare` for the `DEFAULT` policy: inner difference fragments
/// between two texts as 0-based half-open byte ranges.
pub fn inner_fragments(text1: &str, text2: &str) -> Vec<Range> {
    let words1 = tokenize(text1);
    let words2 = tokenize(text2);

    let keys1: Vec<&str> = words1.iter().map(|w| w.key).collect();
    let keys2: Vec<&str> = words2.iter().map(|w| w.key).collect();

    let Ok(raw_changes) = myers::diff_slices_with_opts(&keys1, &keys2, WORD_MYERS_OPTS) else {
        return Vec::new();
    };
    let unchanged = unchanged_from_changes(&raw_changes, words1.len(), words2.len());
    let unchanged = optimize_word_chunks(text1, text2, &words1, &words2, &unchanged);
    let changes = match_adjustment_delimiters(text1, text2, &words1, &words2, &unchanged);
    default_corrector(&changes, text1, text2)
}

fn unchanged_chars(
    base_text: &str,
    side_text: &str,
    base_words: &[WordChunk<'_>],
    side_words: &[WordChunk<'_>],
) -> Vec<Range> {
    let keys1: Vec<&str> = base_words.iter().map(|w| w.key).collect();
    let keys2: Vec<&str> = side_words.iter().map(|w| w.key).collect();
    let unchanged = unchanged_from_changes(
        &myers::diff_slices_with_opts(&keys1, &keys2, PUNCT_MYERS_OPTS)
            .expect("PUNCT_MYERS_OPTS never aborts"),
        base_words.len(),
        side_words.len(),
    );
    let unchanged = optimize_word_chunks(base_text, side_text, base_words, side_words, &unchanged);
    let changes = match_adjustment_delimiters(base_text, side_text, base_words, side_words, &unchanged);
    unchanged_from_changes(&changes, base_text.len(), side_text.len())
}

fn build_merge_ranges(
    unchanged1: &[Range],
    unchanged2: &[Range],
    len1: usize,
    len2: usize,
    len3: usize,
) -> Vec<MergeRange> {
    let mut ranges = Vec::new();
    let (mut index1, mut index2, mut index3) = (0, 0, 0);
    let mut add_change = |s1: usize, s2: usize, s3: usize, e1: usize, e2: usize, e3: usize| {
        let r = MergeRange::new(s1, e1, s2, e2, s3, e3);
        if !r.is_empty() {
            ranges.push(r);
        }
    };

    let (mut a, mut b) = (0, 0);
    while a < unchanged1.len() && b < unchanged2.len() {
        let r1 = unchanged1[a];
        let r2 = unchanged2[b];
        if r1.end1 <= r2.start1 {
            a += 1;
        } else if r2.end1 <= r1.start1 {
            b += 1;
        } else {
            let start_base = r1.start1.max(r2.start1);
            let end_base = r1.end1.min(r2.end1);
            let count = end_base - start_base;
            let start_left = r1.start2 + (start_base - r1.start1);
            let start_right = r2.start2 + (start_base - r2.start1);
            add_change(index1, index2, index3, start_left, start_base, start_right);
            index1 = start_left + count;
            index2 = end_base;
            index3 = start_right + count;
            if r1.end1 <= r2.end1 {
                a += 1;
            } else {
                b += 1;
            }
        }
    }
    add_change(index1, index2, index3, len1, len2, len3);
    ranges
}

#[allow(clippy::too_many_arguments)]
fn expand_ws_forward(
    b1: &[u8],
    b2: &[u8],
    b3: &[u8],
    s1: usize,
    s2: usize,
    s3: usize,
    e1: usize,
    e2: usize,
    e3: usize,
) -> usize {
    let mut n = 0;
    while s1 + n < e1 && s2 + n < e2 && s3 + n < e3 {
        let c = b1[s1 + n];
        if c != b2[s2 + n] || c != b3[s3 + n] || !is_space_enter_tab(b1, s1 + n) {
            break;
        }
        n += 1;
    }
    n
}

#[allow(clippy::too_many_arguments)]
fn expand_ws_backward(
    b1: &[u8],
    b2: &[u8],
    b3: &[u8],
    s1: usize,
    s2: usize,
    s3: usize,
    e1: usize,
    e2: usize,
    e3: usize,
) -> usize {
    let mut n = 0;
    while s1 < e1 - n && s2 < e2 - n && s3 < e3 - n {
        let c = b1[e1 - n - 1];
        if c != b2[e2 - n - 1] || c != b3[e3 - n - 1] || !is_space_enter_tab(b1, e1 - n - 1) {
            break;
        }
        n += 1;
    }
    n
}

fn merge_default_corrector(
    ranges: &[MergeRange],
    t1: &str,
    t2: &str,
    t3: &str,
) -> Vec<MergeRange> {
    let (b1, b2, b3) = (t1.as_bytes(), t2.as_bytes(), t3.as_bytes());
    let mut out = Vec::with_capacity(ranges.len());
    for r in ranges {
        let end_cut =
            expand_ws_backward(b1, b2, b3, r.start1, r.start2, r.start3, r.end1, r.end2, r.end3);
        let start_cut = expand_ws_forward(
            b1,
            b2,
            b3,
            r.start1,
            r.start2,
            r.start3,
            r.end1 - end_cut,
            r.end2 - end_cut,
            r.end3 - end_cut,
        );
        let e = MergeRange::new(
            r.start1 + start_cut,
            r.end1 - end_cut,
            r.start2 + start_cut,
            r.end2 - end_cut,
            r.start3 + start_cut,
            r.end3 - end_cut,
        );
        if !e.is_empty() {
            out.push(e);
        }
    }
    out
}

fn merge_ignore_spaces_corrector(
    ranges: &[MergeRange],
    t1: &str,
    t2: &str,
    t3: &str,
) -> Vec<MergeRange> {
    let (b1, b2, b3) = (t1.as_bytes(), t2.as_bytes(), t3.as_bytes());
    let trim = |bytes: &[u8], mut s: usize, mut e: usize| -> (usize, usize) {
        while s < e && is_space_enter_tab(bytes, s) {
            s += 1;
        }
        while s < e && is_space_enter_tab(bytes, e - 1) {
            e -= 1;
        }
        (s, e)
    };

    let mut out = Vec::with_capacity(ranges.len());
    for r in ranges {
        let f = expand_ws_forward(b1, b2, b3, r.start1, r.start2, r.start3, r.end1, r.end2, r.end3);
        let (mut s1, mut s2, mut s3) = (r.start1 + f, r.start2 + f, r.start3 + f);
        let b = expand_ws_backward(b1, b2, b3, s1, s2, s3, r.end1, r.end2, r.end3);
        let (mut e1, mut e2, mut e3) = (r.end1 - b, r.end2 - b, r.end3 - b);
        (s1, e1) = trim(b1, s1, e1);
        (s2, e2) = trim(b2, s2, e2);
        (s3, e3) = trim(b3, s3, e3);
        let t = MergeRange::new(s1, e1, s2, e2, s3, e3);
        if !t.is_empty() {
            let base = strip_whitespace(&t2[s2..e2]);
            let equal = strip_whitespace(&t1[s1..e1]) == base
                && strip_whitespace(&t3[s3..e3]) == base;
            if !equal {
                out.push(t);
            }
        }
    }
    out
}

/// `ByWordRt.compare(text1, text2, text3, policy)`: three-way word comparison
/// of `left` (`text1`), `base` (`text2`), and `right` (`text3`).
pub fn compare_merge(
    left: &str,
    base: &str,
    right: &str,
    policy: MergeWordPolicy,
) -> Vec<MergeRange> {
    let words1 = tokenize(left);
    let words2 = tokenize(base);
    let words3 = tokenize(right);
    let unchanged1 = unchanged_chars(base, left, &words2, &words1);
    let unchanged2 = unchanged_chars(base, right, &words2, &words3);
    let ranges = build_merge_ranges(&unchanged1, &unchanged2, left.len(), base.len(), right.len());
    match policy {
        MergeWordPolicy::Default => merge_default_corrector(&ranges, left, base, right),
        MergeWordPolicy::IgnoreWhitespace => merge_ignore_spaces_corrector(&ranges, left, base, right),
    }
}

fn count_newlines(words: &[WordChunk<'_>], from: usize, to: usize) -> usize {
    words[from..to].iter().filter(|w| w.newline).count()
}

/// Bounded variant of [`compare_and_split`] that returns `None` when word-level
/// Myers LCS exceeds the edit-distance budget instead of stalling on huge
/// divergent blocks.
pub fn try_compare_and_split(
    text1: &str,
    text2: &str,
    count1: usize,
    count2: usize,
) -> Option<Vec<SubBlock>> {
    let words1 = tokenize(text1);
    let words2 = tokenize(text2);
    let n1 = words1.len();
    let n2 = words2.len();

    let keys1: Vec<&str> = words1.iter().map(|w| w.key).collect();
    let keys2: Vec<&str> = words2.iter().map(|w| w.key).collect();

    let raw_changes = myers::diff_slices_with_opts(&keys1, &keys2, WORD_MYERS_OPTS).ok()?;
    let unchanged = unchanged_from_changes(&raw_changes, n1, n2);
    let unchanged = optimize_word_chunks(text1, text2, &words1, &words2, &unchanged);
    let changed = changes_from_unchanged(&unchanged, n1, n2);
    let blocks = split_word_blocks(text1, text2, &words1, &words2, &unchanged);

    let mut result = Vec::with_capacity(blocks.len());
    let mut line1 = 0;
    let mut line2 = 0;
    let mut index = 0;

    let block_count = blocks.len();
    for (i, block) in blocks.into_iter().enumerate() {
        let w = block.words;
        let o = block.offsets;

        while index < changed.len() {
            let r = changed[index];
            if r.end1 < w.start1 || r.end2 < w.start2 {
                index += 1;
            } else {
                break;
            }
        }

        let mut local_changes = Vec::new();
        let mut j = index;
        while j < changed.len() {
            let r = changed[j];
            j += 1;
            if r.end1 < w.start1 || r.end2 < w.start2 {
                continue;
            }
            if r.start1 > w.end1 || r.start2 > w.end2 {
                break;
            }
            let nr = Range::new(
                w.start1.max(r.start1) - w.start1,
                w.end1.min(r.end1) - w.start1,
                w.start2.max(r.start2) - w.start2,
                w.end2.min(r.end2) - w.start2,
            );
            if !nr.is_empty() {
                local_changes.push(nr);
            }
        }

        let subtext1 = &text1[o.start1..o.end1];
        let subtext2 = &text2[o.start2..o.end2];
        let subwords1: Vec<WordChunk<'_>> = words1[w.start1..w.end1]
            .iter()
            .map(|word| WordChunk {
                start: word.start - o.start1,
                end: word.end - o.start1,
                newline: word.newline,
                key: word.key,
            })
            .collect();
        let subwords2: Vec<WordChunk<'_>> = words2[w.start2..w.end2]
            .iter()
            .map(|word| WordChunk {
                start: word.start - o.start2,
                end: word.end - o.start2,
                newline: word.newline,
                key: word.key,
            })
            .collect();

        let sub_unchanged =
            unchanged_from_changes(&local_changes, subwords1.len(), subwords2.len());
        let fragments =
            match_adjustment_delimiters(subtext1, subtext2, &subwords1, &subwords2, &sub_unchanged);
        let fragments = default_corrector(&fragments, subtext1, subtext2);

        let (e1, e2) = if i + 1 != block_count {
            (
                line1 + count_newlines(&words1, w.start1, w.end1),
                line2 + count_newlines(&words2, w.start2, w.end2),
            )
        } else {
            (count1, count2)
        };

        result.push(SubBlock {
            lines: Range::new(line1, e1, line2, e2),
            offset1: o.start1,
            offset2: o.start2,
            fragments,
        });
        line1 = e1;
        line2 = e2;
    }

    Some(result)
}

/// `ByWordRt.compareAndSplit`: run word matching once over a changed block,
/// split into sub-blocks (`LineFragmentSplitter`), and compute each sub-block's
/// inner fragments restricted to that sub-block (`SubiterableDiffIterable`).
pub fn compare_and_split(
    text1: &str,
    text2: &str,
    count1: usize,
    count2: usize,
) -> Vec<SubBlock> {
    try_compare_and_split(text1, text2, count1, count2).unwrap_or_else(|| {
        vec![SubBlock {
            lines: Range::new(0, count1, 0, count2),
            offset1: 0,
            offset2: 0,
            fragments: Vec::new(),
        }]
    })
}
