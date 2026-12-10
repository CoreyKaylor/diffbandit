//! Core range and hunk coordinate types.

/// 0-based half-open change or unchanged range across two sequences:
/// `[start1, end1)` in sequence 1 and `[start2, end2)` in sequence 2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Range {
    pub start1: usize,
    pub end1: usize,
    pub start2: usize,
    pub end2: usize,
}

impl Range {
    #[inline]
    pub const fn new(start1: usize, end1: usize, start2: usize, end2: usize) -> Self {
        Self {
            start1,
            end1,
            start2,
            end2,
        }
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.start1 == self.end1 && self.start2 == self.end2
    }
}

/// 0-based half-open merge range across three sequences:
/// 1 = left (local), 2 = base, 3 = right (remote).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MergeRange {
    pub start1: usize,
    pub end1: usize,
    pub start2: usize,
    pub end2: usize,
    pub start3: usize,
    pub end3: usize,
}

impl MergeRange {
    #[inline]
    pub const fn new(
        start1: usize,
        end1: usize,
        start2: usize,
        end2: usize,
        start3: usize,
        end3: usize,
    ) -> Self {
        Self {
            start1,
            end1,
            start2,
            end2,
            start3,
            end3,
        }
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.start1 == self.end1 && self.start2 == self.end2 && self.start3 == self.end3
    }
}

/// Semantic classification of a diff hunk or sub-hunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HunkKind {
    Add,
    Delete,
    Change,
}

impl HunkKind {
    #[inline]
    pub const fn classify(count1: usize, count2: usize) -> Self {
        if count1 == 0 && count2 > 0 {
            Self::Add
        } else if count2 == 0 && count1 > 0 {
            Self::Delete
        } else {
            Self::Change
        }
    }

    #[inline]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::Delete => "delete",
            Self::Change => "change",
        }
    }
}

/// 1-based line range for one side of a hunk.
///
/// When `count > 0`, covers 1-based lines `start ..= start + count - 1`.
/// When `count == 0`, denotes the insertion/deletion anchor after line `start`
/// (`0` means before line 1 / top of file).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HunkSide {
    pub start: usize,
    pub count: usize,
}

impl HunkSide {
    #[inline]
    pub const fn new(start: usize, count: usize) -> Self {
        Self { start, count }
    }

    /// Construct from a 0-based half-open `[start0, end0)` line interval.
    #[inline]
    pub const fn from_zero_based(start0: usize, end0: usize) -> Self {
        let count = end0 - start0;
        let start = if count > 0 { start0 + 1 } else { start0 };
        Self { start, count }
    }
}

/// Convert a sorted list of 0-based half-open change ranges into the
/// complementary list of unchanged ranges covering `[0, n1) x [0, n2)`.
pub(crate) fn unchanged_from_changes(changes: &[Range], n1: usize, n2: usize) -> Vec<Range> {
    let mut unchanged = Vec::with_capacity(changes.len() + 1);
    let mut last1 = 0;
    let mut last2 = 0;
    for c in changes {
        if c.start1 > last1 || c.start2 > last2 {
            unchanged.push(Range::new(last1, c.start1, last2, c.start2));
        }
        last1 = c.end1;
        last2 = c.end2;
    }
    if last1 < n1 || last2 < n2 {
        unchanged.push(Range::new(last1, n1, last2, n2));
    }
    unchanged
}

/// Convert a sorted list of 0-based half-open unchanged ranges into the
/// complementary list of change ranges covering `[0, n1) x [0, n2)`.
pub(crate) fn changes_from_unchanged(unchanged: &[Range], n1: usize, n2: usize) -> Vec<Range> {
    let mut changes = Vec::with_capacity(unchanged.len() + 1);
    let mut last1 = 0;
    let mut last2 = 0;
    for u in unchanged {
        if u.start1 > last1 || u.start2 > last2 {
            changes.push(Range::new(last1, u.start1, last2, u.start2));
        }
        last1 = u.end1;
        last2 = u.end2;
    }
    if last1 < n1 || last2 < n2 {
        changes.push(Range::new(last1, n1, last2, n2));
    }
    changes
}

/// Matches Lua's `%s` (C POSIX `isspace`): space, tab, LF, VT, FF, CR.
#[inline]
pub(crate) fn is_posix_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}

/// Strip all POSIX ASCII whitespace bytes (`%s+`).
pub(crate) fn strip_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if !(ch.is_ascii() && is_posix_space(ch as u8)) {
            out.push(ch);
        }
    }
    out
}
