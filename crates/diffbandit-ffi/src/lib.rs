//! C ABI and LuaJIT FFI layer over `diffbandit-diff`.
//!
//! All exported functions use flat `#[repr(C)]` buffers (zero JSON overhead on
//! hot paths) and guard against unwinding across the FFI boundary.

use std::panic::catch_unwind;
use std::ptr;
use std::slice;

use diffbandit_diff::merge::{resolve_text, SimpleResolveOptions};
use diffbandit_diff::smart_align;
use diffbandit_diff::{
    changed_spans, compute_hunks, compute_hunks_from_lines, DiffOptions, EolFlags, Hunk, HunkKind,
};
use diffbandit_gfx::kitty;
use diffbandit_gfx::{
    render_ribbons, srgb_to_display_p3, CellSize, ImageColorspace, InsertionLineSpec, RenderSpec,
    Rgb, Ribbon, RibbonColors, RibbonPalette,
};

pub const DB_ABI_VERSION: u32 = 1;

pub const DB_HUNK_ADD: u32 = 0;
pub const DB_HUNK_DELETE: u32 = 1;
pub const DB_HUNK_CHANGE: u32 = 2;

#[inline]
fn kind_code(kind: HunkKind) -> u32 {
    match kind {
        HunkKind::Add => DB_HUNK_ADD,
        HunkKind::Delete => DB_HUNK_DELETE,
        HunkKind::Change => DB_HUNK_CHANGE,
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DbSlice {
    pub ptr: *const u8,
    pub len: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DbRange {
    pub start1: u32,
    pub end1: u32,
    pub start2: u32,
    pub end2: u32,
}

#[repr(C)]
pub struct DbRangesResult {
    pub ranges: *const DbRange,
    pub len: usize,
}

#[repr(C)]
struct OwnedRangesResult {
    public: DbRangesResult,
    _ranges: Vec<DbRange>,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DbSubHunk {
    pub kind: u32,
    pub left_start: u32,
    pub left_count: u32,
    pub right_start: u32,
    pub right_count: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DbLineSpanEntry {
    pub line: u32,
    pub start: u32,
    pub end: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DbAddStartEntry {
    pub line: u32,
    pub col: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DbHunk {
    pub index: u32,
    pub kind: u32,
    pub left_start: u32,
    pub left_count: u32,
    pub right_start: u32,
    pub right_count: u32,
    pub sub_hunks_offset: u32,
    pub sub_hunks_len: u32,
    pub left_spans_offset: u32,
    pub left_spans_len: u32,
    pub right_spans_offset: u32,
    pub right_spans_len: u32,
    pub add_starts_offset: u32,
    pub add_starts_len: u32,
    pub has_inner_spans: u8,
    pub eol_change: u8,
    pub _pad: u16,
}

#[repr(C)]
pub struct DbDiffResult {
    pub hunks: *const DbHunk,
    pub hunks_len: usize,
    pub sub_hunks: *const DbSubHunk,
    pub sub_hunks_len: usize,
    pub left_spans: *const DbLineSpanEntry,
    pub left_spans_len: usize,
    pub right_spans: *const DbLineSpanEntry,
    pub right_spans_len: usize,
    pub add_starts: *const DbAddStartEntry,
    pub add_starts_len: usize,
}

#[repr(C)]
struct OwnedDiffResult {
    public: DbDiffResult,
    _hunks: Vec<DbHunk>,
    _sub_hunks: Vec<DbSubHunk>,
    _left_spans: Vec<DbLineSpanEntry>,
    _right_spans: Vec<DbLineSpanEntry>,
    _add_starts: Vec<DbAddStartEntry>,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DbSpan {
    pub start: u32,
    pub end: u32,
}

#[repr(C)]
pub struct DbChangedSpansResult {
    pub left: *const DbSpan,
    pub left_len: usize,
    pub right_changes: *const DbSpan,
    pub right_changes_len: usize,
    pub prefix_len: u32,
    pub right_len: u32,
    pub change_end: u32,
    pub add_start: u32,
    pub has_add_start: u8,
    pub _pad: [u8; 3],
}

#[repr(C)]
struct OwnedChangedSpansResult {
    public: DbChangedSpansResult,
    _left: Vec<DbSpan>,
    _right_changes: Vec<DbSpan>,
}

#[repr(C)]
pub struct DbResolveResult {
    pub ptr: *const u8,
    pub len: usize,
    pub resolved: u8,
    pub _pad: [u8; 7],
}

#[repr(C)]
struct OwnedResolveResult {
    public: DbResolveResult,
    _buf: Vec<u8>,
}

unsafe fn bytes_to_str<'a>(ptr: *const u8, len: usize) -> Option<&'a str> {
    if len == 0 {
        return Some("");
    }
    if ptr.is_null() {
        return None;
    }
    let bytes = slice::from_raw_parts(ptr, len);
    std::str::from_utf8(bytes).ok()
}

fn pack_hunks(hunks: Vec<Hunk>) -> *mut DbDiffResult {
    let mut flat_hunks = Vec::with_capacity(hunks.len());
    let mut flat_subs = Vec::new();
    let mut flat_left_spans = Vec::new();
    let mut flat_right_spans = Vec::new();
    let mut flat_add_starts = Vec::new();

    for h in hunks {
        let sub_offset = flat_subs.len() as u32;
        let mut sub_len = 0u32;
        if let Some(subs) = h.sub_hunks {
            sub_len = subs.len() as u32;
            for s in subs {
                flat_subs.push(DbSubHunk {
                    kind: kind_code(s.kind),
                    left_start: s.left.start as u32,
                    left_count: s.left.count as u32,
                    right_start: s.right.start as u32,
                    right_count: s.right.count as u32,
                });
            }
        }

        let ls_offset = flat_left_spans.len() as u32;
        let rs_offset = flat_right_spans.len() as u32;
        let as_offset = flat_add_starts.len() as u32;
        let has_inner = h.inner_spans.is_some();

        if let Some(inner) = h.inner_spans {
            for (line, spans) in inner.left {
                for sp in spans {
                    flat_left_spans.push(DbLineSpanEntry {
                        line: line as u32,
                        start: sp.start as u32,
                        end: sp.end as u32,
                    });
                }
            }
            for (line, spans) in inner.right {
                for sp in spans {
                    flat_right_spans.push(DbLineSpanEntry {
                        line: line as u32,
                        start: sp.start as u32,
                        end: sp.end as u32,
                    });
                }
            }
            for (line, col) in inner.add_start {
                flat_add_starts.push(DbAddStartEntry {
                    line: line as u32,
                    col: col as u32,
                });
            }
        }

        let ls_len = flat_left_spans.len() as u32 - ls_offset;
        let rs_len = flat_right_spans.len() as u32 - rs_offset;
        let as_len = flat_add_starts.len() as u32 - as_offset;

        flat_hunks.push(DbHunk {
            index: h.index as u32,
            kind: kind_code(h.kind),
            left_start: h.left.start as u32,
            left_count: h.left.count as u32,
            right_start: h.right.start as u32,
            right_count: h.right.count as u32,
            sub_hunks_offset: sub_offset,
            sub_hunks_len: sub_len,
            left_spans_offset: ls_offset,
            left_spans_len: ls_len,
            right_spans_offset: rs_offset,
            right_spans_len: rs_len,
            add_starts_offset: as_offset,
            add_starts_len: as_len,
            has_inner_spans: u8::from(has_inner),
            eol_change: u8::from(h.eol_change),
            _pad: 0,
        });
    }

    let owned = Box::new(OwnedDiffResult {
        public: DbDiffResult {
            hunks: flat_hunks.as_ptr(),
            hunks_len: flat_hunks.len(),
            sub_hunks: flat_subs.as_ptr(),
            sub_hunks_len: flat_subs.len(),
            left_spans: flat_left_spans.as_ptr(),
            left_spans_len: flat_left_spans.len(),
            right_spans: flat_right_spans.as_ptr(),
            right_spans_len: flat_right_spans.len(),
            add_starts: flat_add_starts.as_ptr(),
            add_starts_len: flat_add_starts.len(),
        },
        _hunks: flat_hunks,
        _sub_hunks: flat_subs,
        _left_spans: flat_left_spans,
        _right_spans: flat_right_spans,
        _add_starts: flat_add_starts,
    });

    Box::into_raw(owned) as *mut DbDiffResult
}

#[no_mangle]
pub extern "C" fn db_abi_version() -> u32 {
    DB_ABI_VERSION
}

/// Fast line-only IntelliJ smart-align diff over pre-split UTF-8 line slices.
///
/// Returns 0-based half-open change ranges without computing word sub-blocks or
/// intra-line emphasis spans (ideal for real-time gutter/sign plugins).
///
/// # Safety
/// `left_lines` and `right_lines` (and every contained [`DbSlice`]) must be
/// valid for reads of their respective lengths. Free with
/// [`db_ranges_result_free`].
#[no_mangle]
pub unsafe extern "C" fn db_compare_lines(
    left_lines: *const DbSlice,
    left_count: usize,
    right_lines: *const DbSlice,
    right_count: usize,
    ignore_whitespace: bool,
) -> *mut DbRangesResult {
    catch_unwind(|| {
        let mut left = Vec::with_capacity(left_count);
        if left_count > 0 {
            if left_lines.is_null() {
                return ptr::null_mut();
            }
            for s in slice::from_raw_parts(left_lines, left_count) {
                let Some(line) = bytes_to_str(s.ptr, s.len) else {
                    return ptr::null_mut();
                };
                left.push(line);
            }
        }
        let mut right = Vec::with_capacity(right_count);
        if right_count > 0 {
            if right_lines.is_null() {
                return ptr::null_mut();
            }
            for s in slice::from_raw_parts(right_lines, right_count) {
                let Some(line) = bytes_to_str(s.ptr, s.len) else {
                    return ptr::null_mut();
                };
                right.push(line);
            }
        }
        let ranges: Vec<DbRange> = smart_align::compare_lines(&left, &right, ignore_whitespace)
            .into_iter()
            .map(|r| DbRange {
                start1: r.start1 as u32,
                end1: r.end1 as u32,
                start2: r.start2 as u32,
                end2: r.end2 as u32,
            })
            .collect();
        let owned = Box::new(OwnedRangesResult {
            public: DbRangesResult {
                ranges: ranges.as_ptr(),
                len: ranges.len(),
            },
            _ranges: ranges,
        });
        Box::into_raw(owned) as *mut DbRangesResult
    })
    .unwrap_or(ptr::null_mut())
}

/// Free a [`DbRangesResult`] returned by [`db_compare_lines`].
///
/// # Safety
/// `result` must be null or a pointer previously returned by [`db_compare_lines`]
/// that has not yet been freed.
#[no_mangle]
pub unsafe extern "C" fn db_ranges_result_free(result: *mut DbRangesResult) {
    if !result.is_null() {
        let _ = catch_unwind(|| {
            drop(Box::from_raw(result as *mut OwnedRangesResult));
        });
    }
}

/// Compute hunks between raw UTF-8 left and right texts.
///
/// # Safety
/// If `left_len > 0` (`right_len > 0`), `left_ptr` (`right_ptr`) must be valid
/// for reads of `left_len` (`right_len`) bytes. Free the returned pointer with
/// [`db_diff_result_free`].
#[no_mangle]
pub unsafe extern "C" fn db_compute_hunks(
    left_ptr: *const u8,
    left_len: usize,
    right_ptr: *const u8,
    right_len: usize,
    ignore_whitespace: bool,
) -> *mut DbDiffResult {
    catch_unwind(|| {
        let Some(left) = bytes_to_str(left_ptr, left_len) else {
            return ptr::null_mut();
        };
        let Some(right) = bytes_to_str(right_ptr, right_len) else {
            return ptr::null_mut();
        };
        let hunks = compute_hunks(left, right, DiffOptions { ignore_whitespace });
        pack_hunks(hunks)
    })
    .unwrap_or(ptr::null_mut())
}

/// Compute hunks between pre-split UTF-8 line slices with explicit EOL flags.
///
/// # Safety
/// `left_lines` and `right_lines` (and every contained [`DbSlice`]) must be
/// valid for reads of their respective lengths. Free with [`db_diff_result_free`].
#[no_mangle]
pub unsafe extern "C" fn db_compute_hunks_from_lines(
    left_lines: *const DbSlice,
    left_count: usize,
    right_lines: *const DbSlice,
    right_count: usize,
    ignore_whitespace: bool,
    eol_left: bool,
    eol_right: bool,
) -> *mut DbDiffResult {
    catch_unwind(|| {
        let mut left = Vec::with_capacity(left_count);
        if left_count > 0 {
            if left_lines.is_null() {
                return ptr::null_mut();
            }
            for s in slice::from_raw_parts(left_lines, left_count) {
                let Some(line) = bytes_to_str(s.ptr, s.len) else {
                    return ptr::null_mut();
                };
                left.push(line);
            }
        }
        let mut right = Vec::with_capacity(right_count);
        if right_count > 0 {
            if right_lines.is_null() {
                return ptr::null_mut();
            }
            for s in slice::from_raw_parts(right_lines, right_count) {
                let Some(line) = bytes_to_str(s.ptr, s.len) else {
                    return ptr::null_mut();
                };
                right.push(line);
            }
        }
        let hunks = compute_hunks_from_lines(
            &left,
            &right,
            DiffOptions { ignore_whitespace },
            Some(EolFlags {
                left: eol_left,
                right: eol_right,
            }),
        );
        pack_hunks(hunks)
    })
    .unwrap_or(ptr::null_mut())
}

/// Free a [`DbDiffResult`] returned by [`db_compute_hunks`] or
/// [`db_compute_hunks_from_lines`].
///
/// # Safety
/// `result` must be null or a pointer previously returned by this library that
/// has not yet been freed.
#[no_mangle]
pub unsafe extern "C" fn db_diff_result_free(result: *mut DbDiffResult) {
    if !result.is_null() {
        let _ = catch_unwind(|| {
            drop(Box::from_raw(result as *mut OwnedDiffResult));
        });
    }
}

/// Compute intra-line emphasis spans for a pair of single UTF-8 lines.
///
/// # Safety
/// Non-zero-length byte pointers must be valid for reads. Free with
/// [`db_changed_spans_free`].
#[no_mangle]
pub unsafe extern "C" fn db_changed_spans(
    left_ptr: *const u8,
    left_len: usize,
    right_ptr: *const u8,
    right_len: usize,
) -> *mut DbChangedSpansResult {
    catch_unwind(|| {
        let Some(left) = bytes_to_str(left_ptr, left_len) else {
            return ptr::null_mut();
        };
        let Some(right) = bytes_to_str(right_ptr, right_len) else {
            return ptr::null_mut();
        };
        let cs = changed_spans(left, right);
        let left_vec: Vec<DbSpan> = cs
            .left
            .into_iter()
            .map(|s| DbSpan {
                start: s.start as u32,
                end: s.end as u32,
            })
            .collect();
        let right_vec: Vec<DbSpan> = cs
            .right_changes
            .into_iter()
            .map(|s| DbSpan {
                start: s.start as u32,
                end: s.end as u32,
            })
            .collect();
        let owned = Box::new(OwnedChangedSpansResult {
            public: DbChangedSpansResult {
                left: left_vec.as_ptr(),
                left_len: left_vec.len(),
                right_changes: right_vec.as_ptr(),
                right_changes_len: right_vec.len(),
                prefix_len: cs.prefix_len as u32,
                right_len: cs.right_len as u32,
                change_end: cs.change_end as u32,
                add_start: cs.add_start.unwrap_or(0) as u32,
                has_add_start: u8::from(cs.add_start.is_some()),
                _pad: [0; 3],
            },
            _left: left_vec,
            _right_changes: right_vec,
        });
        Box::into_raw(owned) as *mut DbChangedSpansResult
    })
    .unwrap_or(ptr::null_mut())
}

/// Free a [`DbChangedSpansResult`] returned by [`db_changed_spans`].
///
/// # Safety
/// `result` must be null or a pointer previously returned by [`db_changed_spans`]
/// that has not yet been freed.
#[no_mangle]
pub unsafe extern "C" fn db_changed_spans_free(result: *mut DbChangedSpansResult) {
    if !result.is_null() {
        let _ = catch_unwind(|| {
            drop(Box::from_raw(result as *mut OwnedChangedSpansResult));
        });
    }
}

/// Attempt IntelliJ-style three-way simple conflict resolution on UTF-8 texts.
///
/// # Safety
/// Non-zero-length byte pointers must be valid for reads. Free with
/// [`db_resolve_result_free`].
#[no_mangle]
pub unsafe extern "C" fn db_merge_resolve_text(
    left_ptr: *const u8,
    left_len: usize,
    base_ptr: *const u8,
    base_len: usize,
    right_ptr: *const u8,
    right_len: usize,
    ignore_whitespace: bool,
) -> *mut DbResolveResult {
    catch_unwind(|| {
        let Some(left) = bytes_to_str(left_ptr, left_len) else {
            return ptr::null_mut();
        };
        let Some(base) = bytes_to_str(base_ptr, base_len) else {
            return ptr::null_mut();
        };
        let Some(right) = bytes_to_str(right_ptr, right_len) else {
            return ptr::null_mut();
        };
        let (resolved, buf) = match resolve_text(
            left,
            base,
            right,
            SimpleResolveOptions { ignore_whitespace },
        ) {
            Some(s) => (true, s.into_bytes()),
            None => (false, Vec::new()),
        };
        let owned = Box::new(OwnedResolveResult {
            public: DbResolveResult {
                ptr: if resolved { buf.as_ptr() } else { ptr::null() },
                len: buf.len(),
                resolved: u8::from(resolved),
                _pad: [0; 7],
            },
            _buf: buf,
        });
        Box::into_raw(owned) as *mut DbResolveResult
    })
    .unwrap_or(ptr::null_mut())
}

/// Free a [`DbResolveResult`] returned by [`db_merge_resolve_text`].
///
/// # Safety
/// `result` must be null or a pointer previously returned by
/// [`db_merge_resolve_text`] that has not yet been freed.
#[no_mangle]
pub unsafe extern "C" fn db_resolve_result_free(result: *mut DbResolveResult) {
    if !result.is_null() {
        let _ = catch_unwind(|| {
            drop(Box::from_raw(result as *mut OwnedResolveResult));
        });
    }
}

// --- Graphics FFI -----------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DbRgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub _pad: u8,
}

impl From<DbRgb> for Rgb {
    #[inline]
    fn from(c: DbRgb) -> Self {
        Rgb::new(c.r, c.g, c.b)
    }
}

impl From<Rgb> for DbRgb {
    #[inline]
    fn from(c: Rgb) -> Self {
        DbRgb {
            r: c.r,
            g: c.g,
            b: c.b,
            _pad: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DbRibbon {
    pub kind: u32,
    pub chunk: u32,
    pub lt: f64,
    pub lb: f64,
    pub rt: f64,
    pub rb: f64,
    pub active: u8,
    pub _pad: [u8; 7],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DbRenderSpec {
    pub cols: u32,
    pub rows: u32,
    pub cell_w: u32,
    pub cell_h: u32,
    pub curve_x0: f64,
    pub curve_w: f64,
    pub min_px: f64,
    pub border_px: f64,
    pub ins_thickness: f64,
    pub ins_offset: f64,
    pub add_fill: DbRgb,
    pub add_border: DbRgb,
    pub del_fill: DbRgb,
    pub del_border: DbRgb,
    pub chg_fill: DbRgb,
    pub chg_border: DbRgb,
    pub has_add_border: u8,
    pub has_del_border: u8,
    pub has_chg_border: u8,
    pub display_p3: u8,
    pub _pad: u32,
}

#[repr(C)]
pub struct DbBytesResult {
    pub ptr: *const u8,
    pub len: usize,
    pub width_px: u32,
    pub height_px: u32,
}

#[repr(C)]
struct OwnedBytesResult {
    public: DbBytesResult,
    _buf: Vec<u8>,
}

fn pack_bytes(buf: Vec<u8>, width_px: u32, height_px: u32) -> *mut DbBytesResult {
    let owned = Box::new(OwnedBytesResult {
        public: DbBytesResult {
            ptr: buf.as_ptr(),
            len: buf.len(),
            width_px,
            height_px,
        },
        _buf: buf,
    });
    Box::into_raw(owned) as *mut DbBytesResult
}

fn decode_kind(code: u32) -> HunkKind {
    match code {
        DB_HUNK_ADD => HunkKind::Add,
        DB_HUNK_DELETE => HunkKind::Delete,
        _ => HunkKind::Change,
    }
}

fn decode_render_spec(s: &DbRenderSpec) -> RenderSpec {
    let mut palette = RibbonPalette {
        add: RibbonColors {
            fill: s.add_fill.into(),
            border: (s.has_add_border != 0).then(|| s.add_border.into()),
            insertion: None,
        },
        delete: RibbonColors {
            fill: s.del_fill.into(),
            border: (s.has_del_border != 0).then(|| s.del_border.into()),
            insertion: None,
        },
        change: RibbonColors {
            fill: s.chg_fill.into(),
            border: (s.has_chg_border != 0).then(|| s.chg_border.into()),
            insertion: None,
        },
    };
    if s.display_p3 != 0 {
        palette = palette.convert(ImageColorspace::DisplayP3);
    }
    RenderSpec {
        cols: s.cols,
        rows: s.rows,
        cell: CellSize::new(s.cell_w, s.cell_h),
        curve_x0: (s.curve_x0 >= 0.0).then_some(s.curve_x0),
        curve_w: (s.curve_w > 0.0).then_some(s.curve_w),
        palette,
        min_px: (s.min_px > 0.0).then_some(s.min_px),
        border_px: (s.border_px > 0.0).then_some(s.border_px),
        insertion_line: InsertionLineSpec {
            thickness: if s.ins_thickness > 0.0 {
                s.ins_thickness
            } else {
                1.0 / 18.0
            },
            offset: if s.ins_offset >= 0.0 {
                s.ins_offset
            } else {
                1.0 / 18.0
            },
        },
    }
}

unsafe fn decode_ribbons(ribbons: *const DbRibbon, len: usize) -> Option<Vec<Ribbon>> {
    if len == 0 {
        return Some(Vec::new());
    }
    if ribbons.is_null() {
        return None;
    }
    let slice = slice::from_raw_parts(ribbons, len);
    Some(
        slice
            .iter()
            .map(|r| Ribbon {
                kind: decode_kind(r.kind),
                chunk: r.chunk as usize,
                active: r.active != 0,
                lt: r.lt,
                lb: r.lb,
                rt: r.rt,
                rb: r.rb,
            })
            .collect(),
    )
}

/// Convert an sRGB color into Display P3 (Ghostty macOS matrix).
#[no_mangle]
pub extern "C" fn db_srgb_to_display_p3(rgb: DbRgb) -> DbRgb {
    srgb_to_display_p3(rgb.into()).into()
}

/// Rasterize bezier connector ribbons into straight-alpha RGBA bytes.
///
/// # Safety
/// `spec` must be non-null; if `ribbons_len > 0`, `ribbons` must be valid for
/// reads of `ribbons_len` entries. Free the returned pointer with
/// [`db_bytes_result_free`].
#[no_mangle]
pub unsafe extern "C" fn db_render_ribbons_rgba(
    ribbons: *const DbRibbon,
    ribbons_len: usize,
    spec: *const DbRenderSpec,
) -> *mut DbBytesResult {
    catch_unwind(|| {
        if spec.is_null() {
            return ptr::null_mut();
        }
        let Some(ribs) = decode_ribbons(ribbons, ribbons_len) else {
            return ptr::null_mut();
        };
        let rspec = decode_render_spec(&*spec);
        let img = render_ribbons(&ribs, &rspec);
        pack_bytes(img.pixels, img.width, img.height)
    })
    .unwrap_or(ptr::null_mut())
}

/// Rasterize bezier connector ribbons and encode directly into ready-to-send
/// Kitty Graphics Protocol escape sequence bytes (optionally zlib-compressed
/// and/or tmux DCS-passthrough wrapped).
///
/// # Safety
/// `spec` must be non-null; if `ribbons_len > 0`, `ribbons` must be valid for
/// reads of `ribbons_len` entries. Free the returned pointer with
/// [`db_bytes_result_free`].
#[no_mangle]
pub unsafe extern "C" fn db_render_ribbons_kitty(
    ribbons: *const DbRibbon,
    ribbons_len: usize,
    spec: *const DbRenderSpec,
    image_id: u32,
    compress: bool,
    tmux_wrap: bool,
) -> *mut DbBytesResult {
    catch_unwind(|| {
        if spec.is_null() {
            return ptr::null_mut();
        }
        let Some(ribs) = decode_ribbons(ribbons, ribbons_len) else {
            return ptr::null_mut();
        };
        let rspec = decode_render_spec(&*spec);
        let img = render_ribbons(&ribs, &rspec);
        let payload = if compress {
            diffbandit_gfx::zlib::compress_zlib(&img.pixels)
        } else {
            img.pixels
        };
        let chunks = kitty::transmit_virtual(&kitty::TransmitOptions::direct(
            image_id,
            img.width,
            img.height,
            rspec.cols,
            rspec.rows,
            &payload,
            compress,
        ));
        let wire = if tmux_wrap {
            kitty::wrap_tmux_all(&chunks)
        } else {
            chunks.concat()
        };
        pack_bytes(wire.into_bytes(), img.width, img.height)
    })
    .unwrap_or(ptr::null_mut())
}

/// Compress raw bytes into an RFC 1950 zlib stream.
///
/// # Safety
/// If `len > 0`, `ptr` must be valid for reads of `len` bytes. Free the
/// returned pointer with [`db_bytes_result_free`].
#[no_mangle]
pub unsafe extern "C" fn db_zlib_compress(ptr: *const u8, len: usize) -> *mut DbBytesResult {
    catch_unwind(|| {
        let data = if len == 0 {
            &[]
        } else if ptr.is_null() {
            return ptr::null_mut();
        } else {
            slice::from_raw_parts(ptr, len)
        };
        let compressed = diffbandit_gfx::zlib::compress_zlib(data);
        pack_bytes(compressed, 0, 0)
    })
    .unwrap_or(ptr::null_mut())
}

/// Free a [`DbBytesResult`] returned by any graphics/compression FFI call.
///
/// # Safety
/// `result` must be null or a pointer previously returned by this library that
/// has not yet been freed.
#[no_mangle]
pub unsafe extern "C" fn db_bytes_result_free(result: *mut DbBytesResult) {
    if !result.is_null() {
        let _ = catch_unwind(|| {
            drop(Box::from_raw(result as *mut OwnedBytesResult));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ffi_compute_hunks_and_free() {
        let left = b"fun a() {\n    body\n}\n\nfun c() {\n    body\n}\n";
        let right = b"fun a() {\n    body\n}\n\nfun b() {\n    body\n}\n\nfun c() {\n    body\n}\n";
        unsafe {
            assert_eq!(db_abi_version(), DB_ABI_VERSION);
            let res = db_compute_hunks(left.as_ptr(), left.len(), right.as_ptr(), right.len(), false);
            assert!(!res.is_null());
            let r = &*res;
            assert_eq!(r.hunks_len, 1);
            let h = *r.hunks;
            assert_eq!(h.kind, DB_HUNK_ADD);
            assert_eq!(h.left_start, 4);
            assert_eq!(h.left_count, 0);
            assert_eq!(h.right_start, 5);
            assert_eq!(h.right_count, 4);
            db_diff_result_free(res);
        }
    }

    #[test]
    fn ffi_changed_spans_and_resolve() {
        unsafe {
            let l = b"foo(a, b)";
            let r = b"foo(a, b, c)";
            let cs = db_changed_spans(l.as_ptr(), l.len(), r.as_ptr(), r.len());
            assert!(!cs.is_null());
            assert_eq!((*cs).right_len, r.len() as u32);
            db_changed_spans_free(cs);

            let base = b"foo(a, b)";
            let local = b"foo(a, b, c)";
            let remote = b"bar(a, b)";
            let res = db_merge_resolve_text(
                local.as_ptr(),
                local.len(),
                base.as_ptr(),
                base.len(),
                remote.as_ptr(),
                remote.len(),
                true,
            );
            assert!(!res.is_null());
            assert_eq!((*res).resolved, 1);
            let out = std::str::from_utf8(slice::from_raw_parts((*res).ptr, (*res).len)).unwrap();
            assert_eq!(out, "bar(a, b, c)");
            db_resolve_result_free(res);
        }
    }
}
