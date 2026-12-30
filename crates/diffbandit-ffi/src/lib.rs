//! C ABI and LuaJIT FFI layer over `diffbandit-diff`.
//!
//! All exported functions use flat `#[repr(C)]` buffers (zero JSON overhead on
//! hot paths) and guard against unwinding across the FFI boundary.

use std::cell::RefCell;
use std::panic::catch_unwind;
use std::path::Path;
use std::ptr;
use std::slice;

use diffbandit_diff::fold::{compute_fold_pairs, compute_fold_triples, FoldOptions};
use diffbandit_diff::folder::{compare_folders, FolderOptions};
use diffbandit_diff::hex::{dump as hex_dump, is_binary, HexOptions};
use diffbandit_diff::merge::{resolve_text, SimpleResolveOptions};
use diffbandit_diff::smart_align;
use diffbandit_diff::unified::{parse_unified_diff, UnifiedBlock, UnifiedFileStatus};
use diffbandit_diff::{
    changed_spans, compute_hunks, compute_hunks_from_lines, detect_moved_blocks,
    project_structured, DiffOptions, EolFlags, Hunk, HunkKind, HunkSide, MoveOptions,
};
use diffbandit_gfx::image_diff::{
    analyze_image_diff, compose_image_diff, compose_image_diff_kitty, decode_image_bytes,
    decode_image_file, DecodedImage, ImageAnchor, ImageBackdrop, ImageComposeSpec,
    ImageDiffAnalysis, ImageDiffMode, ImageDiffSpec, ImageFormat,
};
use diffbandit_gfx::kitty;
use diffbandit_gfx::{
    compute_graph_layout, line_for_pixel_y, pressure_core_width_for_hunks, render_graph_cells,
    render_graph_rgba, render_minimap, render_ribbons, render_ribbons_into, srgb_to_display_p3,
    CellSize, GraphCommit, GraphPalette, GraphRenderSpec, ImageColorspace, InsertionLineSpec,
    MinimapMark, MinimapPalette, MinimapSpec, RenderSpec, Rgb, Ribbon, RibbonColors, RibbonPalette,
};

thread_local! {
    static RGBA_SCRATCH: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

pub const DB_ABI_VERSION: u32 = 4;

pub const DB_HUNK_ADD: u32 = 0;
pub const DB_HUNK_DELETE: u32 = 1;
pub const DB_HUNK_CHANGE: u32 = 2;
pub const DB_HUNK_MOVE: u32 = 3;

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
    /// Optional alpha in `1..=255` (`0` = default 255 opaque for ABI v2/v3 callers).
    pub alpha: u8,
    /// Optional custom RGB fill (`has_custom_rgb != 0`).
    pub custom_r: u8,
    pub custom_g: u8,
    pub custom_b: u8,
    pub has_custom_rgb: u8,
    pub _pad: [u8; 2],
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
        moved: RibbonPalette::default_moved(),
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
            .map(|r| {
                let is_move = r.kind == DB_HUNK_MOVE;
                let alpha = if r.alpha == 0 {
                    1.0
                } else {
                    r.alpha as f32 / 255.0
                };
                let custom_fill = (r.has_custom_rgb != 0)
                    .then(|| Rgb::new(r.custom_r, r.custom_g, r.custom_b));
                Ribbon {
                    kind: decode_kind(r.kind),
                    chunk: r.chunk as usize,
                    active: r.active != 0,
                    lt: r.lt,
                    lb: r.lb,
                    rt: r.rt,
                    rb: r.rb,
                    is_move,
                    alpha,
                    custom_fill,
                }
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
        let (width, height, wire) = RGBA_SCRATCH.with(|cell| {
            let mut pixels = cell.borrow_mut();
            let (w, h) = render_ribbons_into(&ribs, &rspec, &mut pixels);
            let payload_owned;
            let payload: &[u8] = if compress {
                payload_owned = diffbandit_gfx::zlib::compress_zlib(&pixels);
                &payload_owned
            } else {
                &pixels
            };
            let chunks = kitty::transmit_virtual(&kitty::TransmitOptions::direct(
                image_id, w, h, rspec.cols, rspec.rows, payload, compress,
            ));
            let wire = if tmux_wrap {
                kitty::wrap_tmux_all(&chunks)
            } else {
                chunks.concat()
            };
            (w, h, wire)
        });
        pack_bytes(wire.into_bytes(), width, height)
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

// ============================================================================
// Pixel-Resolution Overview Minimap FFI
// ============================================================================

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DbMinimapMark {
    pub kind: u32,
    pub start_line: u32,
    pub line_count: u32,
    pub active: u8,
    pub _pad: [u8; 3],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DbMinimapSpec {
    pub cols: u32,
    pub rows: u32,
    pub cell_w: u32,
    pub cell_h: u32,
    pub total_lines: u32,
    pub cursor_line: u32, // 0 = no cursor indicator
    pub viewport_top: f64,
    pub viewport_lines: f64,
    pub track_bg: DbRgb,
    pub add: DbRgb,
    pub delete: DbRgb,
    pub change: DbRgb,
    pub active_border: DbRgb,
    pub viewport_fill: DbRgb,
    pub viewport_border: DbRgb,
    pub cursor: DbRgb,
    pub has_track_bg: u8,
    pub display_p3: u8,
    pub _pad: [u8; 2],
}

/// Rasterize a pixel-resolution overview minimap into RGBA bytes.
///
/// # Safety
/// `spec` must be non-null; if `marks_len > 0`, `marks` must be valid for
/// reads of `marks_len` entries. Free with [`db_bytes_result_free`].
#[no_mangle]
pub unsafe extern "C" fn db_render_minimap_rgba(
    marks: *const DbMinimapMark,
    marks_len: usize,
    spec: *const DbMinimapSpec,
) -> *mut DbBytesResult {
    catch_unwind(|| {
        if spec.is_null() {
            return ptr::null_mut();
        }
        let mark_vec = if marks_len == 0 {
            Vec::new()
        } else if marks.is_null() {
            return ptr::null_mut();
        } else {
            slice::from_raw_parts(marks, marks_len)
                .iter()
                .map(|m| MinimapMark {
                    kind: decode_kind(m.kind),
                    start_line: m.start_line as usize,
                    line_count: m.line_count as usize,
                    active: m.active != 0,
                })
                .collect()
        };
        let s = &*spec;
        let cs = if s.display_p3 != 0 {
            ImageColorspace::DisplayP3
        } else {
            ImageColorspace::Srgb
        };
        let pal = MinimapPalette {
            track_bg: (s.has_track_bg != 0).then(|| s.track_bg.into()),
            add: s.add.into(),
            delete: s.delete.into(),
            change: s.change.into(),
            active_border: s.active_border.into(),
            viewport_fill: s.viewport_fill.into(),
            viewport_border: s.viewport_border.into(),
            cursor: s.cursor.into(),
        }
        .convert(cs);
        let mspec = MinimapSpec {
            cols: s.cols,
            rows: s.rows,
            cell: CellSize::new(s.cell_w, s.cell_h),
            total_lines: (s.total_lines as usize).max(1),
            viewport_top: s.viewport_top,
            viewport_lines: s.viewport_lines,
            cursor_line: (s.cursor_line > 0).then_some(s.cursor_line as usize),
            palette: pal,
        };
        let img = render_minimap(&mark_vec, &mspec);
        pack_bytes(img.pixels, img.width, img.height)
    })
    .unwrap_or(ptr::null_mut())
}

/// Convert a pixel y-coordinate inside a minimap back to a 1-based line number.
#[no_mangle]
pub extern "C" fn db_minimap_line_for_pixel_y(
    py: u32,
    height_px: u32,
    total_lines: u32,
) -> u32 {
    line_for_pixel_y(py, height_px, total_lines as usize) as u32
}

// ============================================================================
// Commit & Branch Graph (Kitty Bezier RGBA + Connected Box-Drawing Cells) FFI
// ============================================================================

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DbGraphCommit {
    pub hash: DbSlice,
    pub parents: *const DbSlice,
    pub parents_len: usize,
    pub is_head: u8,
    pub _pad: [u8; 7],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DbGraphRenderSpec {
    pub cols: u32,
    pub rows: u32,
    pub cell_w: u32,
    pub cell_h: u32,
    pub start_row: u32,
    /// 0-based visible row index (`u32::MAX` = none selected).
    pub selected_row: u32,
    pub bg: DbRgb,
    pub selected_bg: DbRgb,
    pub head_core: DbRgb,
    pub lane_colors: [DbRgb; 8],
    pub display_p3: u8,
    pub _pad: [u8; 3],
}

#[repr(C)]
pub struct DbGraphCellsRow {
    pub text_ptr: *const u8,
    pub text_len: usize,
    /// Per-column color index (`0..=7` = lane color, `254` = HEAD gold, `255` = blank).
    pub cell_colors: *const u8,
    pub cell_colors_len: usize,
    pub lane: u32,
    pub color: u32,
    pub is_head: u8,
    pub is_merge: u8,
    pub _pad: [u8; 2],
}

#[repr(C)]
pub struct DbGraphCellsResult {
    pub max_lanes: u32,
    pub _pad: u32,
    pub rows: *const DbGraphCellsRow,
    pub rows_len: usize,
}

#[repr(C)]
struct OwnedGraphCellsResult {
    public: DbGraphCellsResult,
    _rows: Vec<DbGraphCellsRow>,
    _texts: Vec<String>,
    _colors: Vec<Vec<u8>>,
}

unsafe fn decode_graph_commits(
    commits: *const DbGraphCommit,
    len: usize,
) -> Option<Vec<GraphCommit>> {
    if len == 0 {
        return Some(Vec::new());
    }
    if commits.is_null() {
        return None;
    }
    let slice = slice::from_raw_parts(commits, len);
    let mut out = Vec::with_capacity(len);
    for c in slice {
        let hash = if c.hash.len == 0 {
            String::new()
        } else if c.hash.ptr.is_null() {
            return None;
        } else {
            String::from_utf8_lossy(slice::from_raw_parts(c.hash.ptr, c.hash.len)).into_owned()
        };
        let mut parents = Vec::with_capacity(c.parents_len);
        if c.parents_len > 0 {
            if c.parents.is_null() {
                return None;
            }
            for p in slice::from_raw_parts(c.parents, c.parents_len) {
                if p.len > 0 && !p.ptr.is_null() {
                    parents.push(
                        String::from_utf8_lossy(slice::from_raw_parts(p.ptr, p.len)).into_owned(),
                    );
                }
            }
        }
        out.push(GraphCommit {
            hash,
            parents,
            is_head: c.is_head != 0,
        });
    }
    Some(out)
}

/// Compute topological commit-graph layout and rasterize a visible window of
/// rows into anti-aliased cubic-bezier RGBA pixels.
///
/// # Safety
/// `spec` must be non-null; if `commits_len > 0`, `commits` and all nested
/// slices must be valid for reads. Free with [`db_bytes_result_free`].
#[no_mangle]
pub unsafe extern "C" fn db_render_graph_rgba(
    commits: *const DbGraphCommit,
    commits_len: usize,
    spec: *const DbGraphRenderSpec,
) -> *mut DbBytesResult {
    catch_unwind(|| {
        if spec.is_null() {
            return ptr::null_mut();
        }
        let Some(gc) = decode_graph_commits(commits, commits_len) else {
            return ptr::null_mut();
        };
        let s = &*spec;
        let layout = compute_graph_layout(&gc);
        let start = (s.start_row as usize).min(layout.rows.len());
        let end = start.saturating_add(s.rows as usize).min(layout.rows.len());
        let vis = &layout.rows[start..end];
        let cs = if s.display_p3 != 0 {
            ImageColorspace::DisplayP3
        } else {
            ImageColorspace::Srgb
        };
        let mut lane_colors = [Rgb::default(); 8];
        for (dst, &src) in lane_colors.iter_mut().zip(s.lane_colors.iter()) {
            *dst = src.into();
        }
        let palette = GraphPalette {
            bg: s.bg.into(),
            selected_bg: s.selected_bg.into(),
            head_core: s.head_core.into(),
            lane_colors,
        }
        .convert(cs);
        let rspec = GraphRenderSpec {
            cols: s.cols,
            rows: vis.len() as u32,
            cell: CellSize::new(s.cell_w, s.cell_h),
            max_lanes: layout.max_lanes,
            selected_row: (s.selected_row != u32::MAX).then_some(s.selected_row as usize),
            palette,
        };
        let img = render_graph_rgba(vis, &rspec);
        pack_bytes(img.pixels, img.width, img.height)
    })
    .unwrap_or(ptr::null_mut())
}

/// Compute topological commit-graph layout and render connected Unicode
/// box-drawing rows (`◉─╮`, `◎─┼─╮`, `├─┼─●`, `●─╯`) with per-column color IDs.
///
/// If `cols == 0`, automatically uses `(max_lanes.max(1) * 2).clamp(4, 16)`.
///
/// # Safety
/// If `commits_len > 0`, `commits` and all nested slices must be valid for
/// reads. Free with [`db_graph_cells_result_free`].
#[no_mangle]
pub unsafe extern "C" fn db_render_graph_cells(
    commits: *const DbGraphCommit,
    commits_len: usize,
    cols: u32,
) -> *mut DbGraphCellsResult {
    catch_unwind(|| {
        let Some(gc) = decode_graph_commits(commits, commits_len) else {
            return ptr::null_mut();
        };
        let layout = compute_graph_layout(&gc);
        let width = if cols == 0 {
            (layout.max_lanes.max(1) * 2).clamp(4, 16)
        } else {
            cols as usize
        };

        let mut texts = Vec::with_capacity(layout.rows.len());
        let mut color_vecs = Vec::with_capacity(layout.rows.len());
        for row in &layout.rows {
            let cells = render_graph_cells(row, width);
            let mut text = String::with_capacity(width * 3);
            let mut col_ids = Vec::with_capacity(width);
            let node_col = row.lane * 2;
            for (ci, (ch, c_opt)) in cells.into_iter().enumerate() {
                text.push(ch);
                let code = if ci == node_col && row.is_head {
                    254u8
                } else if let Some(cid) = c_opt {
                    (cid % 8) as u8
                } else {
                    255u8
                };
                col_ids.push(code);
            }
            texts.push(text);
            color_vecs.push(col_ids);
        }

        let mut rows = Vec::with_capacity(layout.rows.len());
        for ((row, text), cvec) in layout
            .rows
            .iter()
            .zip(texts.iter())
            .zip(color_vecs.iter())
        {
            rows.push(DbGraphCellsRow {
                text_ptr: text.as_ptr(),
                text_len: text.len(),
                cell_colors: cvec.as_ptr(),
                cell_colors_len: cvec.len(),
                lane: row.lane as u32,
                color: (row.color % 8) as u32,
                is_head: u8::from(row.is_head),
                is_merge: u8::from(row.is_merge),
                _pad: [0; 2],
            });
        }

        let owned = Box::new(OwnedGraphCellsResult {
            public: DbGraphCellsResult {
                max_lanes: layout.max_lanes as u32,
                _pad: 0,
                rows: rows.as_ptr(),
                rows_len: rows.len(),
            },
            _rows: rows,
            _texts: texts,
            _colors: color_vecs,
        });
        Box::into_raw(owned) as *mut DbGraphCellsResult
    })
    .unwrap_or(ptr::null_mut())
}

/// Free a [`DbGraphCellsResult`] returned by [`db_render_graph_cells`].
///
/// # Safety
/// `result` must be null or a pointer previously returned by
/// [`db_render_graph_cells`] that has not yet been freed.
#[no_mangle]
pub unsafe extern "C" fn db_graph_cells_result_free(result: *mut DbGraphCellsResult) {
    if !result.is_null() {
        let _ = catch_unwind(|| {
            drop(Box::from_raw(result as *mut OwnedGraphCellsResult));
        });
    }
}

// ============================================================================
// Cell Connector Pressure Width Sizer FFI
// ============================================================================

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DbSimpleHunk {
    pub index: u32,
    pub kind: u32,
    pub left_start: u32,
    pub left_count: u32,
    pub right_start: u32,
    pub right_count: u32,
}

/// Compute document-stable connector core width from diff hunks and viewport
/// height (`viewport_rows == 0` disables scroll-stacking pressure).
///
/// # Safety
/// If `hunks_len > 0`, `hunks` must be valid for reads of `hunks_len` entries.
#[no_mangle]
pub unsafe extern "C" fn db_pressure_core_width(
    hunks: *const DbSimpleHunk,
    hunks_len: usize,
    min_width: u32,
    max_width: u32,
    viewport_rows: u32,
) -> u32 {
    catch_unwind(|| {
        let hunk_vec = if hunks_len == 0 {
            Vec::new()
        } else if hunks.is_null() {
            return min_width.max(3);
        } else {
            slice::from_raw_parts(hunks, hunks_len)
                .iter()
                .map(|h| Hunk {
                    index: h.index as usize,
                    kind: decode_kind(h.kind),
                    left: HunkSide::new(h.left_start as usize, h.left_count as usize),
                    right: HunkSide::new(h.right_start as usize, h.right_count as usize),
                    sub_hunks: None,
                    inner_spans: None,
                    eol_change: false,
                })
                .collect()
        };
        let vp = (viewport_rows > 0).then_some(viewport_rows as usize);
        pressure_core_width_for_hunks(&hunk_vec, min_width as usize, max_width as usize, vp) as u32
    })
    .unwrap_or(min_width.max(3))
}

// ============================================================================
// ABI v3: Visual Image Diffing (Kitty Graphics)
// ============================================================================

pub struct DbImage {
    inner: DecodedImage,
}

pub struct DbImageDiffResult {
    inner: ImageDiffAnalysis,
    flat_regions: Vec<DbImageRect>,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DbImageInfo {
    pub width: u32,
    pub height: u32,
    pub orig_width: u32,
    pub orig_height: u32,
    pub format: u32,
    pub has_alpha: u8,
    pub _pad: [u8; 3],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DbRgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DbImageRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    pub changed_pixels: u32,
    pub max_delta: f32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DbImageDiffSummary {
    pub changed_pixels: u64,
    pub total_pixels: u64,
    pub changed_ratio: f64,
    pub mae: f64,
    pub psnr: f64,
    pub canvas_w: u32,
    pub canvas_h: u32,
    pub size_mismatch: u8,
    pub identical: u8,
    pub _pad: [u8; 2],
    pub regions: *const DbImageRect,
    pub regions_len: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DbImageDiffSpec {
    pub threshold: f32,
    pub ignore_antialiasing: u8,
    pub anchor: u8,
    pub cluster_radius_px: u16,
    pub max_regions: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DbImageComposeSpec {
    pub cols: u32,
    pub rows: u32,
    pub cell_w: u32,
    pub cell_h: u32,
    pub mode: u32,
    pub split_pos: f32,
    pub swipe_vertical: u8,
    pub flicker_side: u8,
    pub diff_style: u8,
    pub backdrop: u8,
    pub onion_alpha: f32,
    pub subtract_gain: f32,
    pub anchor: u8,
    pub show_boxes: u8,
    pub show_loupe: u8,
    pub display_p3: u8,
    pub zoom: f32,
    pub pan_x: f32,
    pub pan_y: f32,
    pub active_region: u32,
    pub loupe_x: u32,
    pub loupe_y: u32,
    pub theme_bg: DbRgb,
    pub divider_color: DbRgb,
    pub add_color: DbRgb,
    pub delete_color: DbRgb,
    pub change_color: DbRgb,
    pub active_box_color: DbRgb,
    pub inactive_box_color: DbRgb,
    pub loupe_color: DbRgb,
}

fn convert_compose_spec(s: &DbImageComposeSpec) -> ImageComposeSpec {
    ImageComposeSpec {
        cols: s.cols,
        rows: s.rows,
        cell_w: s.cell_w,
        cell_h: s.cell_h,
        mode: ImageDiffMode::from_u32(s.mode),
        split_pos: s.split_pos,
        swipe_vertical: s.swipe_vertical != 0,
        flicker_side: s.flicker_side,
        heatmap: s.diff_style != 0,
        backdrop: ImageBackdrop::from_u8(s.backdrop),
        onion_alpha: s.onion_alpha,
        subtract_gain: s.subtract_gain,
        anchor: ImageAnchor::from_u8(s.anchor),
        show_boxes: s.show_boxes != 0,
        show_loupe: s.show_loupe != 0,
        display_p3: s.display_p3 != 0,
        zoom: s.zoom,
        pan_x: s.pan_x,
        pan_y: s.pan_y,
        active_region: if s.active_region == u32::MAX {
            None
        } else {
            Some(s.active_region as usize)
        },
        loupe_x: s.loupe_x,
        loupe_y: s.loupe_y,
        theme_bg: s.theme_bg.into(),
        transparent_bg: false,
        divider_color: s.divider_color.into(),
        add_color: s.add_color.into(),
        delete_color: s.delete_color.into(),
        change_color: s.change_color.into(),
        active_box_color: s.active_box_color.into(),
        inactive_box_color: s.inactive_box_color.into(),
        loupe_color: s.loupe_color.into(),
    }
}

/// Decode an image from raw bytes into an opaque [`DbImage`] handle.
///
/// # Safety
/// If `len > 0`, `ptr` must be valid for `len` bytes of reads. Free with [`db_image_free`].
#[no_mangle]
pub unsafe extern "C" fn db_image_decode_bytes(
    ptr: *const u8,
    len: usize,
    format_hint: u32,
    max_dim: u32,
) -> *mut DbImage {
    catch_unwind(|| {
        if ptr.is_null() || len == 0 {
            return ptr::null_mut();
        }
        let bytes = slice::from_raw_parts(ptr, len);
        let Some(img) = decode_image_bytes(bytes, ImageFormat::from_u32(format_hint), max_dim) else {
            return ptr::null_mut();
        };
        Box::into_raw(Box::new(DbImage { inner: img }))
    })
    .unwrap_or(ptr::null_mut())
}

/// Decode an image from a UTF-8 file path into an opaque [`DbImage`] handle.
///
/// # Safety
/// If `path_len > 0`, `path_ptr` must be valid for `path_len` bytes of reads. Free with [`db_image_free`].
#[no_mangle]
pub unsafe extern "C" fn db_image_decode_file(
    path_ptr: *const u8,
    path_len: usize,
    max_dim: u32,
) -> *mut DbImage {
    catch_unwind(|| {
        let Some(path_str) = bytes_to_str(path_ptr, path_len) else {
            return ptr::null_mut();
        };
        let Some(img) = decode_image_file(std::path::Path::new(path_str), max_dim) else {
            return ptr::null_mut();
        };
        Box::into_raw(Box::new(DbImage { inner: img }))
    })
    .unwrap_or(ptr::null_mut())
}

/// Create an opaque [`DbImage`] handle from raw RGBA8 pixels.
///
/// # Safety
/// `rgba_ptr` must be valid for at least `width * height * 4` bytes (and `rgba_len` bytes). Free with [`db_image_free`].
#[no_mangle]
pub unsafe extern "C" fn db_image_from_rgba(
    rgba_ptr: *const u8,
    rgba_len: usize,
    width: u32,
    height: u32,
    orig_width: u32,
    orig_height: u32,
    format_code: u32,
    has_alpha: bool,
) -> *mut DbImage {
    catch_unwind(|| {
        let expected = (width as usize).saturating_mul(height as usize).saturating_mul(4);
        if rgba_ptr.is_null() || expected == 0 || rgba_len < expected {
            return ptr::null_mut();
        }
        let pixels = slice::from_raw_parts(rgba_ptr, expected).to_vec();
        Box::into_raw(Box::new(DbImage {
            inner: DecodedImage {
                width,
                height,
                orig_width: orig_width.max(width),
                orig_height: orig_height.max(height),
                format: ImageFormat::from_u32(format_code),
                has_alpha,
                pixels,
            },
        }))
    })
    .unwrap_or(ptr::null_mut())
}

/// Query decoded dimensions and metadata for a [`DbImage`] handle.
///
/// # Safety
/// `img` must be null or a valid pointer returned by `db_image_decode_*` / [`db_image_from_rgba`].
#[no_mangle]
pub unsafe extern "C" fn db_image_info(img: *const DbImage) -> DbImageInfo {
    catch_unwind(|| {
        if img.is_null() {
            return DbImageInfo {
                width: 0,
                height: 0,
                orig_width: 0,
                orig_height: 0,
                format: 0,
                has_alpha: 0,
                _pad: [0; 3],
            };
        }
        let i = &(*img).inner;
        DbImageInfo {
            width: i.width,
            height: i.height,
            orig_width: i.orig_width,
            orig_height: i.orig_height,
            format: i.format as u32,
            has_alpha: u8::from(i.has_alpha),
            _pad: [0; 3],
        }
    })
    .unwrap_or(DbImageInfo {
        width: 0,
        height: 0,
        orig_width: 0,
        orig_height: 0,
        format: 0,
        has_alpha: 0,
        _pad: [0; 3],
    })
}

/// Sample a single RGBA pixel at `(x, y)` from a [`DbImage`] handle.
///
/// # Safety
/// `img` must be null or a valid pointer returned by `db_image_decode_*` / [`db_image_from_rgba`].
#[no_mangle]
pub unsafe extern "C" fn db_image_pixel_at(img: *const DbImage, x: u32, y: u32) -> DbRgba {
    catch_unwind(|| {
        if img.is_null() {
            return DbRgba { r: 0, g: 0, b: 0, a: 0 };
        }
        let p = (*img).inner.pixel_at(x, y);
        DbRgba { r: p[0], g: p[1], b: p[2], a: p[3] }
    })
    .unwrap_or(DbRgba { r: 0, g: 0, b: 0, a: 0 })
}

/// Free a [`DbImage`] handle allocated by `db_image_decode_*` or [`db_image_from_rgba`].
///
/// # Safety
/// `img` must be null or a pointer previously returned by this library and not yet freed.
#[no_mangle]
pub unsafe extern "C" fn db_image_free(img: *mut DbImage) {
    if !img.is_null() {
        let _ = catch_unwind(|| {
            drop(Box::from_raw(img));
        });
    }
}

/// Compute perceptual YIQ image diff analysis and Image Hunk bounding boxes.
///
/// # Safety
/// `left` and `right` must be null or valid [`DbImage`] pointers; `spec` must be null or valid for reads.
/// Free the returned handle with [`db_image_diff_free`].
#[no_mangle]
pub unsafe extern "C" fn db_image_analyze_diff(
    left: *const DbImage,
    right: *const DbImage,
    spec: *const DbImageDiffSpec,
) -> *mut DbImageDiffResult {
    catch_unwind(|| {
        let l = if left.is_null() { None } else { Some(&(*left).inner) };
        let r = if right.is_null() { None } else { Some(&(*right).inner) };
        let ds = if spec.is_null() {
            ImageDiffSpec::default()
        } else {
            let s = &*spec;
            ImageDiffSpec {
                threshold: s.threshold,
                ignore_antialiasing: s.ignore_antialiasing != 0,
                anchor: ImageAnchor::from_u8(s.anchor),
                cluster_radius_px: s.cluster_radius_px,
                max_regions: s.max_regions,
            }
        };
        let inner = analyze_image_diff(l, r, &ds);
        let flat_regions: Vec<DbImageRect> = inner
            .regions
            .iter()
            .map(|rg| DbImageRect {
                x: rg.x,
                y: rg.y,
                w: rg.w,
                h: rg.h,
                changed_pixels: rg.changed_pixels,
                max_delta: rg.max_delta,
            })
            .collect();
        Box::into_raw(Box::new(DbImageDiffResult { inner, flat_regions }))
    })
    .unwrap_or(ptr::null_mut())
}

/// Read summary metrics and Image Hunk regions from a [`DbImageDiffResult`] handle.
///
/// # Safety
/// `diff` must be null or a valid pointer returned by [`db_image_analyze_diff`].
/// The returned `regions` pointer remains valid until [`db_image_diff_free`] is called.
#[no_mangle]
pub unsafe extern "C" fn db_image_diff_summary(diff: *const DbImageDiffResult) -> DbImageDiffSummary {
    catch_unwind(|| {
        if diff.is_null() {
            return DbImageDiffSummary {
                changed_pixels: 0,
                total_pixels: 0,
                changed_ratio: 0.0,
                mae: 0.0,
                psnr: -1.0,
                canvas_w: 0,
                canvas_h: 0,
                size_mismatch: 0,
                identical: 1,
                _pad: [0; 2],
                regions: ptr::null(),
                regions_len: 0,
            };
        }
        let d = &*diff;
        DbImageDiffSummary {
            changed_pixels: d.inner.changed_pixels,
            total_pixels: d.inner.total_pixels,
            changed_ratio: d.inner.changed_ratio,
            mae: d.inner.mae,
            psnr: d.inner.psnr,
            canvas_w: d.inner.canvas_w,
            canvas_h: d.inner.canvas_h,
            size_mismatch: u8::from(d.inner.size_mismatch),
            identical: u8::from(d.inner.identical),
            _pad: [0; 2],
            regions: d.flat_regions.as_ptr(),
            regions_len: d.flat_regions.len(),
        }
    })
    .unwrap_or(DbImageDiffSummary {
        changed_pixels: 0,
        total_pixels: 0,
        changed_ratio: 0.0,
        mae: 0.0,
        psnr: -1.0,
        canvas_w: 0,
        canvas_h: 0,
        size_mismatch: 0,
        identical: 1,
        _pad: [0; 2],
        regions: ptr::null(),
        regions_len: 0,
    })
}

/// Free a [`DbImageDiffResult`] handle allocated by [`db_image_analyze_diff`].
///
/// # Safety
/// `diff` must be null or a pointer previously returned by [`db_image_analyze_diff`] and not yet freed.
#[no_mangle]
pub unsafe extern "C" fn db_image_diff_free(diff: *mut DbImageDiffResult) {
    if !diff.is_null() {
        let _ = catch_unwind(|| {
            drop(Box::from_raw(diff));
        });
    }
}

/// Composite a visual image diff viewport into RGBA8 pixels.
///
/// # Safety
/// `left`, `right`, and `diff` must be null or valid handles; `spec` must be non-null and valid for reads.
/// Free the returned buffer with [`db_bytes_result_free`].
#[no_mangle]
pub unsafe extern "C" fn db_image_compose_rgba(
    left: *const DbImage,
    right: *const DbImage,
    diff: *const DbImageDiffResult,
    spec: *const DbImageComposeSpec,
) -> *mut DbBytesResult {
    catch_unwind(|| {
        if spec.is_null() {
            return ptr::null_mut();
        }
        let l = if left.is_null() { None } else { Some(&(*left).inner) };
        let r = if right.is_null() { None } else { Some(&(*right).inner) };
        let d = if diff.is_null() { None } else { Some(&(*diff).inner) };
        let cs = convert_compose_spec(&*spec);
        let img = compose_image_diff(l, r, d, &cs);
        pack_bytes(img.pixels, img.width, img.height)
    })
    .unwrap_or(ptr::null_mut())
}

/// Composite a visual image diff viewport and encode it as Kitty Graphics `U=1` wire sequences.
///
/// # Safety
/// `left`, `right`, and `diff` must be null or valid handles; `spec` must be non-null and valid for reads.
/// Free the returned buffer with [`db_bytes_result_free`].
#[no_mangle]
pub unsafe extern "C" fn db_image_compose_kitty(
    left: *const DbImage,
    right: *const DbImage,
    diff: *const DbImageDiffResult,
    spec: *const DbImageComposeSpec,
    image_id: u32,
    compress: bool,
    tmux_wrap: bool,
) -> *mut DbBytesResult {
    catch_unwind(|| {
        if spec.is_null() {
            return ptr::null_mut();
        }
        let l = if left.is_null() { None } else { Some(&(*left).inner) };
        let r = if right.is_null() { None } else { Some(&(*right).inner) };
        let d = if diff.is_null() { None } else { Some(&(*diff).inner) };
        let cs = convert_compose_spec(&*spec);
        let (wire, w, h) = compose_image_diff_kitty(l, r, d, &cs, image_id, compress, tmux_wrap);
        pack_bytes(wire.into_bytes(), w, h)
    })
    .unwrap_or(ptr::null_mut())
}

// ============================================================================
// Moved-Block Detection (ABI v4)
// ============================================================================

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DbMoveOptions {
    pub min_lines: u32,
    pub min_non_trivial: u32,
    pub ignore_indent: u8,
    pub detect_fuzzy: u8,
    pub _pad: [u8; 2],
    pub fuzzy_threshold: f32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DbMovedBlock {
    pub id: u32,
    pub left_hunk: u32,
    pub right_hunk: u32,
    pub left_start: u32,
    pub left_count: u32,
    pub right_start: u32,
    pub right_count: u32,
    pub exact: u8,
    pub indent_only: u8,
    pub _pad: [u8; 2],
    pub similarity: f32,
    pub edit_count: u32,
    pub left_spans_offset: u32,
    pub left_spans_len: u32,
    pub right_spans_offset: u32,
    pub right_spans_len: u32,
}

#[repr(C)]
pub struct DbMovesResult {
    pub moves: *const DbMovedBlock,
    pub moves_len: usize,
    pub left_spans: *const DbLineSpanEntry,
    pub left_spans_len: usize,
    pub right_spans: *const DbLineSpanEntry,
    pub right_spans_len: usize,
}

#[repr(C)]
struct OwnedMovesResult {
    public: DbMovesResult,
    _moves: Vec<DbMovedBlock>,
    _left_spans: Vec<DbLineSpanEntry>,
    _right_spans: Vec<DbLineSpanEntry>,
}

/// Detect exact, indentation-normalized, and fuzzy moved blocks between two
/// UTF-8 document buffers.
///
/// # Safety
/// If `left_len > 0` / `right_len > 0`, `left_ptr` / `right_ptr` must be valid
/// for reads. `opts` may be null (uses defaults) or valid for reads.
/// Free the returned handle with [`db_moves_result_free`].
#[no_mangle]
pub unsafe extern "C" fn db_detect_moved_blocks(
    left_ptr: *const u8,
    left_len: usize,
    right_ptr: *const u8,
    right_len: usize,
    ignore_whitespace: bool,
    opts: *const DbMoveOptions,
) -> *mut DbMovesResult {
    catch_unwind(|| {
        let Some(left) = bytes_to_str(left_ptr, left_len) else {
            return ptr::null_mut();
        };
        let Some(right) = bytes_to_str(right_ptr, right_len) else {
            return ptr::null_mut();
        };
        let mopts = if opts.is_null() {
            MoveOptions::default()
        } else {
            let o = &*opts;
            MoveOptions {
                min_lines: if o.min_lines > 0 {
                    o.min_lines as usize
                } else {
                    3
                },
                min_non_trivial: if o.min_non_trivial > 0 {
                    o.min_non_trivial as usize
                } else {
                    2
                },
                ignore_indent: o.ignore_indent != 0,
                detect_fuzzy: o.detect_fuzzy != 0,
                fuzzy_threshold: if o.fuzzy_threshold > 0.0 && o.fuzzy_threshold <= 1.0 {
                    o.fuzzy_threshold
                } else {
                    0.80
                },
            }
        };
        let (ll, _) = diffbandit_diff::text::decode(left);
        let (rl, _) = diffbandit_diff::text::decode(right);
        let hunks = compute_hunks(left, right, DiffOptions { ignore_whitespace });
        let found = detect_moved_blocks(&ll, &rl, &hunks, mopts);

        let mut moves = Vec::with_capacity(found.len());
        let mut left_spans = Vec::new();
        let mut right_spans = Vec::new();
        for m in found {
            let ls_off = left_spans.len() as u32;
            let rs_off = right_spans.len() as u32;
            if let Some(ref sp) = m.inner_spans {
                for (&line, list) in &sp.left {
                    for s in list {
                        left_spans.push(DbLineSpanEntry {
                            line: line as u32,
                            start: s.start as u32,
                            end: s.end as u32,
                        });
                    }
                }
                for (&line, list) in &sp.right {
                    for s in list {
                        right_spans.push(DbLineSpanEntry {
                            line: line as u32,
                            start: s.start as u32,
                            end: s.end as u32,
                        });
                    }
                }
            }
            let ls_len = (left_spans.len() as u32) - ls_off;
            let rs_len = (right_spans.len() as u32) - rs_off;
            moves.push(DbMovedBlock {
                id: m.id as u32,
                left_hunk: m.left_hunk as u32,
                right_hunk: m.right_hunk as u32,
                left_start: m.left.start as u32,
                left_count: m.left.count as u32,
                right_start: m.right.start as u32,
                right_count: m.right.count as u32,
                exact: u8::from(m.exact),
                indent_only: u8::from(m.indent_only),
                _pad: [0; 2],
                similarity: m.similarity,
                edit_count: m.edit_count as u32,
                left_spans_offset: ls_off,
                left_spans_len: ls_len,
                right_spans_offset: rs_off,
                right_spans_len: rs_len,
            });
        }
        let owned = Box::new(OwnedMovesResult {
            public: DbMovesResult {
                moves: moves.as_ptr(),
                moves_len: moves.len(),
                left_spans: left_spans.as_ptr(),
                left_spans_len: left_spans.len(),
                right_spans: right_spans.as_ptr(),
                right_spans_len: right_spans.len(),
            },
            _moves: moves,
            _left_spans: left_spans,
            _right_spans: right_spans,
        });
        Box::into_raw(owned) as *mut DbMovesResult
    })
    .unwrap_or(ptr::null_mut())
}

/// Free a [`DbMovesResult`] returned by [`db_detect_moved_blocks`].
///
/// # Safety
/// `result` must be null or a pointer previously returned by
/// [`db_detect_moved_blocks`] and not yet freed.
#[no_mangle]
pub unsafe extern "C" fn db_moves_result_free(result: *mut DbMovesResult) {
    if !result.is_null() {
        let _ = catch_unwind(|| {
            drop(Box::from_raw(result as *mut OwnedMovesResult));
        });
    }
}

// ============================================================================
// Structured Data & Lockfile Diff Projection (ABI v4)
// ============================================================================

#[repr(C)]
pub struct DbStructuredResult {
    pub left_ptr: *const u8,
    pub left_len: usize,
    pub right_ptr: *const u8,
    pub right_len: usize,
    pub summary_ptr: *const u8,
    pub summary_len: usize,
    pub format_code: u32,
    pub reordered_hidden: u32,
    pub default_smart: u8,
    pub ok: u8,
    pub _pad: [u8; 2],
}

#[repr(C)]
struct OwnedStructuredResult {
    public: DbStructuredResult,
    _left: String,
    _right: String,
    _summary: String,
}

/// Project a lockfile or structured config/data file into a canonical Smart
/// View pair (`left_text`, `right_text`, `summary`). Returns null when the file
/// is unsupported, oversized, or fails parsing.
///
/// # Safety
/// `path_ptr`, `left_ptr`, and `right_ptr` must be valid for reads for their
/// respective byte lengths when length > 0. Free with [`db_structured_result_free`].
#[no_mangle]
pub unsafe extern "C" fn db_project_structured(
    path_ptr: *const u8,
    path_len: usize,
    left_ptr: *const u8,
    left_len: usize,
    right_ptr: *const u8,
    right_len: usize,
) -> *mut DbStructuredResult {
    catch_unwind(|| {
        let Some(path) = bytes_to_str(path_ptr, path_len) else {
            return ptr::null_mut();
        };
        let Some(left) = bytes_to_str(left_ptr, left_len) else {
            return ptr::null_mut();
        };
        let Some(right) = bytes_to_str(right_ptr, right_len) else {
            return ptr::null_mut();
        };
        let Some(proj) = project_structured(path, left, right) else {
            return ptr::null_mut();
        };
        let owned = Box::new(OwnedStructuredResult {
            public: DbStructuredResult {
                left_ptr: proj.left_text.as_ptr(),
                left_len: proj.left_text.len(),
                right_ptr: proj.right_text.as_ptr(),
                right_len: proj.right_text.len(),
                summary_ptr: proj.summary.as_ptr(),
                summary_len: proj.summary.len(),
                format_code: proj.format as u32,
                reordered_hidden: proj.reordered_hidden as u32,
                default_smart: u8::from(proj.default_smart),
                ok: 1,
                _pad: [0; 2],
            },
            _left: proj.left_text,
            _right: proj.right_text,
            _summary: proj.summary,
        });
        Box::into_raw(owned) as *mut DbStructuredResult
    })
    .unwrap_or(ptr::null_mut())
}

/// Free a [`DbStructuredResult`] returned by [`db_project_structured`].
///
/// # Safety
/// `result` must be null or a pointer previously returned by
/// [`db_project_structured`] and not yet freed.
#[no_mangle]
pub unsafe extern "C" fn db_structured_result_free(result: *mut DbStructuredResult) {
    if !result.is_null() {
        let _ = catch_unwind(|| {
            drop(Box::from_raw(result as *mut OwnedStructuredResult));
        });
    }
}

// ============================================================================
// Binary Detection & Hex Dump (ABI v4)
// ============================================================================

#[inline]
fn str_slice(s: &str) -> DbSlice {
    if s.is_empty() {
        DbSlice {
            ptr: ptr::null(),
            len: 0,
        }
    } else {
        DbSlice {
            ptr: s.as_ptr(),
            len: s.len(),
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DbHexOptions {
    pub bytes_per_row: u32,
    pub max_bytes: u64,
    pub total_bytes: u64,
    pub show_ascii: u8,
    pub show_offsets: u8,
    pub _pad: [u8; 6],
}

#[repr(C)]
pub struct DbHexDumpResult {
    pub lines: *const DbSlice,
    pub lines_len: usize,
    pub display_numbers: *const DbSlice,
    pub display_numbers_len: usize,
    pub text_ptr: *const u8,
    pub text_len: usize,
    pub display_number_width: u32,
    pub truncated: u8,
    pub _pad: [u8; 3],
    pub total_bytes: u64,
    pub visible_bytes: u64,
}

#[repr(C)]
struct OwnedHexDumpResult {
    public: DbHexDumpResult,
    _line_slices: Vec<DbSlice>,
    _offset_slices: Vec<DbSlice>,
    _lines: Vec<String>,
    _offsets: Vec<String>,
    _text: String,
}

/// Detect whether raw bytes represent binary content (NUL byte or >30% control
/// bytes in the first 8 KiB).
///
/// # Safety
/// If `len > 0`, `ptr` must be valid for reads of `len` bytes.
#[no_mangle]
pub unsafe extern "C" fn db_is_binary(ptr: *const u8, len: usize) -> bool {
    catch_unwind(|| {
        if len == 0 || ptr.is_null() {
            return false;
        }
        is_binary(slice::from_raw_parts(ptr, len))
    })
    .unwrap_or(false)
}

/// Format raw bytes as a canonical side-by-side hex dump matching
/// `diffbandit.nvim`'s `util/hex.lua`.
///
/// # Safety
/// If `len > 0`, `ptr` must be valid for reads of `len` bytes. `opts` may be
/// null for defaults. Free with [`db_hex_dump_free`].
#[no_mangle]
pub unsafe extern "C" fn db_hex_dump(
    ptr: *const u8,
    len: usize,
    opts: *const DbHexOptions,
) -> *mut DbHexDumpResult {
    catch_unwind(|| {
        let bytes = if len == 0 {
            &[][..]
        } else if ptr.is_null() {
            return ptr::null_mut();
        } else {
            slice::from_raw_parts(ptr, len)
        };
        let hex_opts = if opts.is_null() {
            HexOptions::default()
        } else {
            let o = &*opts;
            let max_bytes = if o.max_bytes == u64::MAX {
                Some(diffbandit_diff::hex::DEFAULT_MAX_BYTES)
            } else if o.max_bytes == 0 {
                None
            } else {
                Some(o.max_bytes as usize)
            };
            HexOptions {
                bytes_per_row: o.bytes_per_row as usize,
                max_bytes,
                total_bytes: (o.total_bytes > 0).then_some(o.total_bytes as usize),
                show_ascii: o.show_ascii != 0,
                show_offsets: o.show_offsets != 0,
            }
        };

        let dumped = hex_dump(bytes, hex_opts);
        let line_slices: Vec<DbSlice> = dumped.lines.iter().map(|s| str_slice(s)).collect();
        let offset_slices: Vec<DbSlice> = dumped
            .display_numbers
            .iter()
            .map(|s| str_slice(s))
            .collect();

        let owned = Box::new(OwnedHexDumpResult {
            public: DbHexDumpResult {
                lines: line_slices.as_ptr(),
                lines_len: line_slices.len(),
                display_numbers: offset_slices.as_ptr(),
                display_numbers_len: offset_slices.len(),
                text_ptr: dumped.text.as_ptr(),
                text_len: dumped.text.len(),
                display_number_width: dumped.display_number_width as u32,
                truncated: u8::from(dumped.truncated),
                _pad: [0; 3],
                total_bytes: dumped.total_bytes as u64,
                visible_bytes: dumped.visible_bytes as u64,
            },
            _line_slices: line_slices,
            _offset_slices: offset_slices,
            _lines: dumped.lines,
            _offsets: dumped.display_numbers,
            _text: dumped.text,
        });
        Box::into_raw(owned) as *mut DbHexDumpResult
    })
    .unwrap_or(ptr::null_mut())
}

/// Free a [`DbHexDumpResult`] returned by [`db_hex_dump`].
///
/// # Safety
/// `result` must be null or previously returned by [`db_hex_dump`].
#[no_mangle]
pub unsafe extern "C" fn db_hex_dump_free(result: *mut DbHexDumpResult) {
    if !result.is_null() {
        let _ = catch_unwind(|| {
            drop(Box::from_raw(result as *mut OwnedHexDumpResult));
        });
    }
}

// ============================================================================
// Recursive Folder Comparison (ABI v4)
// ============================================================================

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DbFolderOptions {
    pub include: *const DbSlice,
    pub include_len: usize,
    pub exclude: *const DbSlice,
    pub exclude_len: usize,
    pub compare_contents: u8,
    pub _pad: [u8; 7],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DbFolderSide {
    pub present: u8,
    pub has_error: u8,
    pub has_link_target: u8,
    pub _pad: u8,
    pub kind: u32,
    pub size: u64,
    pub mtime_secs: i64,
    pub mtime_nanos: u32,
    pub _pad2: u32,
    pub path: DbSlice,
    pub link_target: DbSlice,
    pub error: DbSlice,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DbFolderRow {
    pub rel: DbSlice,
    pub name: DbSlice,
    pub parent: DbSlice,
    pub depth: u32,
    pub kind: u32,
    pub direct_status: u32,
    pub status: u32,
    pub diff_count: u32,
    pub pending_count: u32,
    pub child_count: u32,
    pub sibling_last: u8,
    pub _pad: [u8; 3],
    pub left: DbFolderSide,
    pub right: DbFolderSide,
}

#[repr(C)]
pub struct DbFolderResult {
    pub rows: *const DbFolderRow,
    pub rows_len: usize,
    pub left_file_count: u64,
    pub right_file_count: u64,
    pub error: DbSlice,
    pub ok: u8,
    pub _pad: [u8; 7],
}

#[repr(C)]
struct OwnedFolderResult {
    public: DbFolderResult,
    _rows: Vec<DbFolderRow>,
    _strings: Vec<String>,
}

fn empty_folder_side() -> DbFolderSide {
    DbFolderSide {
        present: 0,
        has_error: 0,
        has_link_target: 0,
        _pad: 0,
        kind: 0,
        size: 0,
        mtime_secs: 0,
        mtime_nanos: 0,
        _pad2: 0,
        path: DbSlice {
            ptr: ptr::null(),
            len: 0,
        },
        link_target: DbSlice {
            ptr: ptr::null(),
            len: 0,
        },
        error: DbSlice {
            ptr: ptr::null(),
            len: 0,
        },
    }
}

/// Recursively scan and compare two directory trees.
///
/// # Safety
/// `left_ptr` and `right_ptr` must be valid UTF-8 byte slices. `opts` may be
/// null for defaults. Free with [`db_folder_result_free`].
#[no_mangle]
pub unsafe extern "C" fn db_folder_compare(
    left_ptr: *const u8,
    left_len: usize,
    right_ptr: *const u8,
    right_len: usize,
    opts: *const DbFolderOptions,
) -> *mut DbFolderResult {
    catch_unwind(|| {
        let Some(left_str) = bytes_to_str(left_ptr, left_len) else {
            return ptr::null_mut();
        };
        let Some(right_str) = bytes_to_str(right_ptr, right_len) else {
            return ptr::null_mut();
        };

        let mut fopts = FolderOptions::default();
        if !opts.is_null() {
            let o = &*opts;
            fopts.compare_contents = o.compare_contents != 0;
            if o.include_len > 0 && !o.include.is_null() {
                for s in slice::from_raw_parts(o.include, o.include_len) {
                    if let Some(p) = bytes_to_str(s.ptr, s.len) {
                        fopts.include.push(p.to_string());
                    }
                }
            }
            if o.exclude_len > 0 && !o.exclude.is_null() {
                for s in slice::from_raw_parts(o.exclude, o.exclude_len) {
                    if let Some(p) = bytes_to_str(s.ptr, s.len) {
                        fopts.exclude.push(p.to_string());
                    }
                }
            }
        }

        match compare_folders(Path::new(left_str), Path::new(right_str), &fopts) {
            Err(err) => {
                let strings = vec![err];
                let err_slice = str_slice(&strings[0]);
                let owned = Box::new(OwnedFolderResult {
                    public: DbFolderResult {
                        rows: ptr::null(),
                        rows_len: 0,
                        left_file_count: 0,
                        right_file_count: 0,
                        error: err_slice,
                        ok: 0,
                        _pad: [0; 7],
                    },
                    _rows: Vec::new(),
                    _strings: strings,
                });
                Box::into_raw(owned) as *mut DbFolderResult
            }
            Ok(cmp) => {
                // Collect every owned string up-front so `_strings` never
                // reallocates after we derive `DbSlice` pointers into it.
                let mut strings: Vec<String> = Vec::with_capacity(cmp.rows.len() * 6);
                struct SideIdx {
                    present: bool,
                    kind: u32,
                    size: u64,
                    mtime_secs: i64,
                    mtime_nanos: u32,
                    path: Option<usize>,
                    link_target: Option<usize>,
                    error: Option<usize>,
                }
                struct RowIdx {
                    rel: usize,
                    name: usize,
                    parent: Option<usize>,
                    depth: u32,
                    kind: u32,
                    direct_status: u32,
                    status: u32,
                    diff_count: u32,
                    pending_count: u32,
                    child_count: u32,
                    sibling_last: u8,
                    left: SideIdx,
                    right: SideIdx,
                }
                let mut push_str = |s: String| -> usize {
                    let i = strings.len();
                    strings.push(s);
                    i
                };
                let mut row_indices = Vec::with_capacity(cmp.rows.len());
                for r in cmp.rows {
                    let rel = push_str(r.rel);
                    let name = push_str(r.name);
                    let parent = r.parent.map(&mut push_str);
                    let mut pack_side =
                        |s: Option<diffbandit_diff::FolderSideMeta>| -> SideIdx {
                            match s {
                                None => SideIdx {
                                    present: false,
                                    kind: 0,
                                    size: 0,
                                    mtime_secs: 0,
                                    mtime_nanos: 0,
                                    path: None,
                                    link_target: None,
                                    error: None,
                                },
                                Some(m) => SideIdx {
                                    present: true,
                                    kind: m.kind as u32,
                                    size: m.size,
                                    mtime_secs: m.mtime_secs,
                                    mtime_nanos: m.mtime_nanos,
                                    path: Some(push_str(m.path.to_string_lossy().into_owned())),
                                    link_target: m.link_target.map(&mut push_str),
                                    error: m.error.map(&mut push_str),
                                },
                            }
                        };
                    let left = pack_side(r.left);
                    let right = pack_side(r.right);
                    row_indices.push(RowIdx {
                        rel,
                        name,
                        parent,
                        depth: r.depth as u32,
                        kind: r.kind as u32,
                        direct_status: r.direct_status as u32,
                        status: r.status as u32,
                        diff_count: r.diff_count as u32,
                        pending_count: r.pending_count as u32,
                        child_count: r.child_count as u32,
                        sibling_last: u8::from(r.sibling_last),
                        left,
                        right,
                    });
                }

                let make_side = |s: &SideIdx| -> DbFolderSide {
                    if !s.present {
                        return empty_folder_side();
                    }
                    DbFolderSide {
                        present: 1,
                        has_error: u8::from(s.error.is_some()),
                        has_link_target: u8::from(s.link_target.is_some()),
                        _pad: 0,
                        kind: s.kind,
                        size: s.size,
                        mtime_secs: s.mtime_secs,
                        mtime_nanos: s.mtime_nanos,
                        _pad2: 0,
                        path: s.path.map_or(DbSlice { ptr: ptr::null(), len: 0 }, |i| {
                            str_slice(&strings[i])
                        }),
                        link_target: s
                            .link_target
                            .map_or(DbSlice { ptr: ptr::null(), len: 0 }, |i| {
                                str_slice(&strings[i])
                            }),
                        error: s.error.map_or(DbSlice { ptr: ptr::null(), len: 0 }, |i| {
                            str_slice(&strings[i])
                        }),
                    }
                };

                let rows: Vec<DbFolderRow> = row_indices
                    .iter()
                    .map(|ri| DbFolderRow {
                        rel: str_slice(&strings[ri.rel]),
                        name: str_slice(&strings[ri.name]),
                        parent: ri
                            .parent
                            .map_or(DbSlice { ptr: ptr::null(), len: 0 }, |i| {
                                str_slice(&strings[i])
                            }),
                        depth: ri.depth,
                        kind: ri.kind,
                        direct_status: ri.direct_status,
                        status: ri.status,
                        diff_count: ri.diff_count,
                        pending_count: ri.pending_count,
                        child_count: ri.child_count,
                        sibling_last: ri.sibling_last,
                        _pad: [0; 3],
                        left: make_side(&ri.left),
                        right: make_side(&ri.right),
                    })
                    .collect();

                let owned = Box::new(OwnedFolderResult {
                    public: DbFolderResult {
                        rows: rows.as_ptr(),
                        rows_len: rows.len(),
                        left_file_count: cmp.left_file_count as u64,
                        right_file_count: cmp.right_file_count as u64,
                        error: DbSlice {
                            ptr: ptr::null(),
                            len: 0,
                        },
                        ok: 1,
                        _pad: [0; 7],
                    },
                    _rows: rows,
                    _strings: strings,
                });
                Box::into_raw(owned) as *mut DbFolderResult
            }
        }
    })
    .unwrap_or(ptr::null_mut())
}

/// Free a [`DbFolderResult`] returned by [`db_folder_compare`].
///
/// # Safety
/// `result` must be null or previously returned by [`db_folder_compare`].
#[no_mangle]
pub unsafe extern "C" fn db_folder_result_free(result: *mut DbFolderResult) {
    if !result.is_null() {
        let _ = catch_unwind(|| {
            drop(Box::from_raw(result as *mut OwnedFolderResult));
        });
    }
}

// ============================================================================
// Unchanged-Line Fold Computation (ABI v4)
// ============================================================================

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DbFoldPair {
    pub id: u32,
    pub left_start: u32,
    pub left_end: u32,
    pub right_start: u32,
    pub right_end: u32,
    pub count: u32,
}

#[repr(C)]
pub struct DbFoldPairsResult {
    pub pairs: *const DbFoldPair,
    pub len: usize,
}

#[repr(C)]
struct OwnedFoldPairsResult {
    public: DbFoldPairsResult,
    _pairs: Vec<DbFoldPair>,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DbFoldTriple {
    pub id: u32,
    pub local_start: u32,
    pub local_end: u32,
    pub result_start: u32,
    pub result_end: u32,
    pub remote_start: u32,
    pub remote_end: u32,
    pub count: u32,
}

#[repr(C)]
pub struct DbFoldTriplesResult {
    pub triples: *const DbFoldTriple,
    pub len: usize,
}

#[repr(C)]
struct OwnedFoldTriplesResult {
    public: DbFoldTriplesResult,
    _triples: Vec<DbFoldTriple>,
}

unsafe fn decode_simple_hunks(hunks: *const DbSimpleHunk, len: usize) -> Option<Vec<Hunk>> {
    if len == 0 {
        return Some(Vec::new());
    }
    if hunks.is_null() {
        return None;
    }
    Some(
        slice::from_raw_parts(hunks, len)
            .iter()
            .map(|h| Hunk {
                index: h.index as usize,
                kind: decode_kind(h.kind),
                left: HunkSide::new(h.left_start as usize, h.left_count as usize),
                right: HunkSide::new(h.right_start as usize, h.right_count as usize),
                sub_hunks: None,
                inner_spans: None,
                eol_change: false,
            })
            .collect(),
    )
}

/// Compute 2-way foldable unchanged spans from diff hunks.
///
/// # Safety
/// If `hunks_len > 0`, `hunks` must be valid for reads. Free with
/// [`db_fold_pairs_result_free`].
#[no_mangle]
pub unsafe extern "C" fn db_compute_fold_pairs(
    hunks: *const DbSimpleHunk,
    hunks_len: usize,
    left_count: u32,
    right_count: u32,
    context: u32,
    min_lines: u32,
) -> *mut DbFoldPairsResult {
    catch_unwind(|| {
        let Some(hv) = decode_simple_hunks(hunks, hunks_len) else {
            return ptr::null_mut();
        };
        let opts = FoldOptions {
            context: context as usize,
            min_lines: (min_lines as usize).max(2),
        };
        let pairs: Vec<DbFoldPair> =
            compute_fold_pairs(&hv, left_count as usize, right_count as usize, opts)
                .into_iter()
                .map(|p| DbFoldPair {
                    id: (p.id + 1) as u32,
                    left_start: p.left.start as u32,
                    left_end: p.left.end as u32,
                    right_start: p.right.start as u32,
                    right_end: p.right.end as u32,
                    count: p.count as u32,
                })
                .collect();
        let owned = Box::new(OwnedFoldPairsResult {
            public: DbFoldPairsResult {
                pairs: pairs.as_ptr(),
                len: pairs.len(),
            },
            _pairs: pairs,
        });
        Box::into_raw(owned) as *mut DbFoldPairsResult
    })
    .unwrap_or(ptr::null_mut())
}

/// Free a [`DbFoldPairsResult`] returned by [`db_compute_fold_pairs`].
///
/// # Safety
/// `result` must be null or previously returned by [`db_compute_fold_pairs`].
#[no_mangle]
pub unsafe extern "C" fn db_fold_pairs_result_free(result: *mut DbFoldPairsResult) {
    if !result.is_null() {
        let _ = catch_unwind(|| {
            drop(Box::from_raw(result as *mut OwnedFoldPairsResult));
        });
    }
}

/// Compute 3-way foldable unchanged spans (`LOCAL | RESULT | REMOTE`).
///
/// - `left_hunks` compares `LOCAL` (left) vs `RESULT` (right).
/// - `right_hunks` compares `RESULT` (left) vs `REMOTE` (right).
///
/// # Safety
/// Pointer arguments must be valid when their lengths > 0. Free with
/// [`db_fold_triples_result_free`].
#[no_mangle]
pub unsafe extern "C" fn db_compute_fold_triples(
    left_hunks: *const DbSimpleHunk,
    left_hunks_len: usize,
    right_hunks: *const DbSimpleHunk,
    right_hunks_len: usize,
    local_count: u32,
    result_count: u32,
    remote_count: u32,
    context: u32,
    min_lines: u32,
) -> *mut DbFoldTriplesResult {
    catch_unwind(|| {
        let Some(lh) = decode_simple_hunks(left_hunks, left_hunks_len) else {
            return ptr::null_mut();
        };
        let Some(rh) = decode_simple_hunks(right_hunks, right_hunks_len) else {
            return ptr::null_mut();
        };
        let opts = FoldOptions {
            context: context as usize,
            min_lines: (min_lines as usize).max(2),
        };
        let triples: Vec<DbFoldTriple> = compute_fold_triples(
            &lh,
            &rh,
            local_count as usize,
            result_count as usize,
            remote_count as usize,
            opts,
        )
        .into_iter()
        .map(|t| DbFoldTriple {
            id: (t.id + 1) as u32,
            local_start: t.local.start as u32,
            local_end: t.local.end as u32,
            result_start: t.result.start as u32,
            result_end: t.result.end as u32,
            remote_start: t.remote.start as u32,
            remote_end: t.remote.end as u32,
            count: t.count as u32,
        })
        .collect();
        let owned = Box::new(OwnedFoldTriplesResult {
            public: DbFoldTriplesResult {
                triples: triples.as_ptr(),
                len: triples.len(),
            },
            _triples: triples,
        });
        Box::into_raw(owned) as *mut DbFoldTriplesResult
    })
    .unwrap_or(ptr::null_mut())
}

/// Free a [`DbFoldTriplesResult`] returned by [`db_compute_fold_triples`].
///
/// # Safety
/// `result` must be null or previously returned by [`db_compute_fold_triples`].
#[no_mangle]
pub unsafe extern "C" fn db_fold_triples_result_free(result: *mut DbFoldTriplesResult) {
    if !result.is_null() {
        let _ = catch_unwind(|| {
            drop(Box::from_raw(result as *mut OwnedFoldTriplesResult));
        });
    }
}

// ============================================================================
// Unified Diff Parser (ABI v4)
// ============================================================================

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DbUnifiedHunk {
    pub left_start: u32,
    pub left_count: u32,
    pub right_start: u32,
    pub right_count: u32,
    pub heading: DbSlice,
    pub left_lines_offset: u32,
    pub left_lines_len: u32,
    pub right_lines_offset: u32,
    pub right_lines_len: u32,
    pub left_eol: u8,
    pub right_eol: u8,
    pub _pad: [u8; 2],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DbUnifiedBlock {
    pub kind: u32,   /* 0=preamble, 1=file, 2=raw_file */
    pub status: u32, /* 0=modified, 1=added, 2=deleted, 3=renamed, 4=copied */
    pub old_path: DbSlice,
    pub new_path: DbSlice,
    pub old_mode: DbSlice,
    pub new_mode: DbSlice,
    pub binary_notice: DbSlice,
    pub lines_offset: u32,
    pub lines_len: u32,
    pub hunks_offset: u32,
    pub hunks_len: u32,
    pub binary: u8,
    pub has_similarity: u8,
    pub similarity: u8,
    pub _pad: u8,
}

#[repr(C)]
pub struct DbUnifiedResult {
    pub blocks: *const DbUnifiedBlock,
    pub blocks_len: usize,
    pub hunks: *const DbUnifiedHunk,
    pub hunks_len: usize,
    pub lines: *const DbSlice,
    pub lines_len: usize,
}

#[repr(C)]
struct OwnedUnifiedResult {
    public: DbUnifiedResult,
    _blocks: Vec<DbUnifiedBlock>,
    _hunks: Vec<DbUnifiedHunk>,
    _line_slices: Vec<DbSlice>,
    _line_strings: Vec<String>,
    _meta_strings: Vec<String>,
}

fn unified_status_code(status: UnifiedFileStatus) -> u32 {
    match status {
        UnifiedFileStatus::Modified => 0,
        UnifiedFileStatus::Added => 1,
        UnifiedFileStatus::Deleted => 2,
        UnifiedFileStatus::Renamed => 3,
        UnifiedFileStatus::Copied => 4,
    }
}

/// Parse a unified diff stream (`git diff`, `git show`, `diff -u`, etc.) into
/// structured blocks, files, and hunks.
///
/// # Safety
/// If `len > 0`, `ptr` must be valid for reads. Free with
/// [`db_unified_result_free`].
#[no_mangle]
pub unsafe extern "C" fn db_parse_unified_diff(
    ptr: *const u8,
    len: usize,
) -> *mut DbUnifiedResult {
    catch_unwind(|| {
        let Some(input) = bytes_to_str(ptr, len) else {
            return ptr::null_mut();
        };
        let parsed = parse_unified_diff(input);

        let mut line_strings: Vec<String> = Vec::new();
        let mut meta_strings: Vec<String> = Vec::new();

        struct HunkIdx {
            left_start: u32,
            left_count: u32,
            right_start: u32,
            right_count: u32,
            heading: Option<usize>,
            left_lines_offset: u32,
            left_lines_len: u32,
            right_lines_offset: u32,
            right_lines_len: u32,
            left_eol: u8,
            right_eol: u8,
        }
        struct BlockIdx {
            kind: u32,
            status: u32,
            old_path: Option<usize>,
            new_path: Option<usize>,
            old_mode: Option<usize>,
            new_mode: Option<usize>,
            binary_notice: Option<usize>,
            lines_offset: u32,
            lines_len: u32,
            hunks_offset: u32,
            hunks_len: u32,
            binary: u8,
            has_similarity: u8,
            similarity: u8,
        }

        let mut hunk_indices: Vec<HunkIdx> = Vec::new();
        let mut block_indices: Vec<BlockIdx> = Vec::with_capacity(parsed.len());

        let mut push_meta = |s: String| -> usize {
            let i = meta_strings.len();
            meta_strings.push(s);
            i
        };

        for blk in parsed {
            match blk {
                UnifiedBlock::Preamble(lines) => {
                    let off = line_strings.len() as u32;
                    let cnt = lines.len() as u32;
                    line_strings.extend(lines);
                    block_indices.push(BlockIdx {
                        kind: 0,
                        status: 0,
                        old_path: None,
                        new_path: None,
                        old_mode: None,
                        new_mode: None,
                        binary_notice: None,
                        lines_offset: off,
                        lines_len: cnt,
                        hunks_offset: 0,
                        hunks_len: 0,
                        binary: 0,
                        has_similarity: 0,
                        similarity: 0,
                    });
                }
                UnifiedBlock::File(file) => {
                    let h_off = hunk_indices.len() as u32;
                    for h in file.hunks {
                        let loff = line_strings.len() as u32;
                        let llen = h.left_lines.len() as u32;
                        line_strings.extend(h.left_lines);
                        let roff = line_strings.len() as u32;
                        let rlen = h.right_lines.len() as u32;
                        line_strings.extend(h.right_lines);
                        hunk_indices.push(HunkIdx {
                            left_start: h.left_start as u32,
                            left_count: h.left_count as u32,
                            right_start: h.right_start as u32,
                            right_count: h.right_count as u32,
                            heading: h.heading.map(&mut push_meta),
                            left_lines_offset: loff,
                            left_lines_len: llen,
                            right_lines_offset: roff,
                            right_lines_len: rlen,
                            left_eol: u8::from(h.left_eol),
                            right_eol: u8::from(h.right_eol),
                        });
                    }
                    let h_len = hunk_indices.len() as u32 - h_off;
                    block_indices.push(BlockIdx {
                        kind: 1,
                        status: unified_status_code(file.status),
                        old_path: file.old_path.map(&mut push_meta),
                        new_path: file.new_path.map(&mut push_meta),
                        old_mode: file.old_mode.map(&mut push_meta),
                        new_mode: file.new_mode.map(&mut push_meta),
                        binary_notice: file.binary_notice.map(&mut push_meta),
                        lines_offset: 0,
                        lines_len: 0,
                        hunks_offset: h_off,
                        hunks_len: h_len,
                        binary: u8::from(file.binary),
                        has_similarity: u8::from(file.similarity.is_some()),
                        similarity: file.similarity.unwrap_or(0),
                    });
                }
                UnifiedBlock::RawFile {
                    header,
                    path,
                    lines,
                } => {
                    let off = line_strings.len() as u32;
                    let cnt = lines.len() as u32;
                    line_strings.extend(lines);
                    block_indices.push(BlockIdx {
                        kind: 2,
                        status: 0,
                        old_path: Some(push_meta(header)),
                        new_path: Some(push_meta(path)),
                        old_mode: None,
                        new_mode: None,
                        binary_notice: None,
                        lines_offset: off,
                        lines_len: cnt,
                        hunks_offset: 0,
                        hunks_len: 0,
                        binary: 0,
                        has_similarity: 0,
                        similarity: 0,
                    });
                }
            }
        }

        let line_slices: Vec<DbSlice> = line_strings.iter().map(|s| str_slice(s)).collect();
        let meta_slice = |opt: Option<usize>| -> DbSlice {
            opt.map_or(
                DbSlice {
                    ptr: ptr::null(),
                    len: 0,
                },
                |i| str_slice(&meta_strings[i]),
            )
        };
        let hunks: Vec<DbUnifiedHunk> = hunk_indices
            .iter()
            .map(|h| DbUnifiedHunk {
                left_start: h.left_start,
                left_count: h.left_count,
                right_start: h.right_start,
                right_count: h.right_count,
                heading: meta_slice(h.heading),
                left_lines_offset: h.left_lines_offset,
                left_lines_len: h.left_lines_len,
                right_lines_offset: h.right_lines_offset,
                right_lines_len: h.right_lines_len,
                left_eol: h.left_eol,
                right_eol: h.right_eol,
                _pad: [0; 2],
            })
            .collect();
        let blocks: Vec<DbUnifiedBlock> = block_indices
            .iter()
            .map(|b| DbUnifiedBlock {
                kind: b.kind,
                status: b.status,
                old_path: meta_slice(b.old_path),
                new_path: meta_slice(b.new_path),
                old_mode: meta_slice(b.old_mode),
                new_mode: meta_slice(b.new_mode),
                binary_notice: meta_slice(b.binary_notice),
                lines_offset: b.lines_offset,
                lines_len: b.lines_len,
                hunks_offset: b.hunks_offset,
                hunks_len: b.hunks_len,
                binary: b.binary,
                has_similarity: b.has_similarity,
                similarity: b.similarity,
                _pad: 0,
            })
            .collect();

        let owned = Box::new(OwnedUnifiedResult {
            public: DbUnifiedResult {
                blocks: blocks.as_ptr(),
                blocks_len: blocks.len(),
                hunks: hunks.as_ptr(),
                hunks_len: hunks.len(),
                lines: line_slices.as_ptr(),
                lines_len: line_slices.len(),
            },
            _blocks: blocks,
            _hunks: hunks,
            _line_slices: line_slices,
            _line_strings: line_strings,
            _meta_strings: meta_strings,
        });
        Box::into_raw(owned) as *mut DbUnifiedResult
    })
    .unwrap_or(ptr::null_mut())
}

/// Free a [`DbUnifiedResult`] returned by [`db_parse_unified_diff`].
///
/// # Safety
/// `result` must be null or previously returned by [`db_parse_unified_diff`].
#[no_mangle]
pub unsafe extern "C" fn db_unified_result_free(result: *mut DbUnifiedResult) {
    if !result.is_null() {
        let _ = catch_unwind(|| {
            drop(Box::from_raw(result as *mut OwnedUnifiedResult));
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

    #[test]
    fn ffi_minimap_graph_and_pressure_width() {
        unsafe {
            // 1. Minimap RGBA + pixel hit-test.
            let marks = [DbMinimapMark {
                kind: DB_HUNK_ADD,
                start_line: 10,
                line_count: 5,
                active: 1,
                _pad: [0; 3],
            }];
            let mspec = DbMinimapSpec {
                cols: 1,
                rows: 10,
                cell_w: 10,
                cell_h: 20,
                total_lines: 100,
                cursor_line: 12,
                viewport_top: 1.0,
                viewport_lines: 25.0,
                track_bg: Rgb::from_hex(0x181825).into(),
                add: Rgb::from_hex(0xa6e3a1).into(),
                delete: Rgb::from_hex(0xf38ba8).into(),
                change: Rgb::from_hex(0x89b4fa).into(),
                active_border: Rgb::from_hex(0xf9e2af).into(),
                viewport_fill: Rgb::from_hex(0xcdd6f4).into(),
                viewport_border: Rgb::from_hex(0x7f849c).into(),
                cursor: Rgb::from_hex(0xf5e0dc).into(),
                has_track_bg: 0,
                display_p3: 0,
                _pad: [0; 2],
            };
            let mm = db_render_minimap_rgba(marks.as_ptr(), marks.len(), &mspec);
            assert!(!mm.is_null());
            assert_eq!((*mm).width_px, 10);
            assert_eq!((*mm).height_px, 200);
            assert_eq!((*mm).len, 10 * 200 * 4);
            db_bytes_result_free(mm);
            assert_eq!(db_minimap_line_for_pixel_y(100, 200, 100), 51);

            // 2. Graph cells + Graph RGBA.
            let h_m = b"M";
            let h_b = b"B";
            let h_a = b"A";
            let h_base = b"Base";
            let m_parents = [
                DbSlice {
                    ptr: h_a.as_ptr(),
                    len: h_a.len(),
                },
                DbSlice {
                    ptr: h_b.as_ptr(),
                    len: h_b.len(),
                },
            ];
            let base_parent = [DbSlice {
                ptr: h_base.as_ptr(),
                len: h_base.len(),
            }];
            let commits = [
                DbGraphCommit {
                    hash: DbSlice {
                        ptr: h_m.as_ptr(),
                        len: h_m.len(),
                    },
                    parents: m_parents.as_ptr(),
                    parents_len: m_parents.len(),
                    is_head: 1,
                    _pad: [0; 7],
                },
                DbGraphCommit {
                    hash: DbSlice {
                        ptr: h_b.as_ptr(),
                        len: h_b.len(),
                    },
                    parents: base_parent.as_ptr(),
                    parents_len: 1,
                    is_head: 0,
                    _pad: [0; 7],
                },
                DbGraphCommit {
                    hash: DbSlice {
                        ptr: h_a.as_ptr(),
                        len: h_a.len(),
                    },
                    parents: base_parent.as_ptr(),
                    parents_len: 1,
                    is_head: 0,
                    _pad: [0; 7],
                },
                DbGraphCommit {
                    hash: DbSlice {
                        ptr: h_base.as_ptr(),
                        len: h_base.len(),
                    },
                    parents: ptr::null(),
                    parents_len: 0,
                    is_head: 0,
                    _pad: [0; 7],
                },
            ];
            let gcells = db_render_graph_cells(commits.as_ptr(), commits.len(), 4);
            assert!(!gcells.is_null());
            assert_eq!((*gcells).max_lanes, 2);
            assert_eq!((*gcells).rows_len, 4);
            let r0 = &*(*gcells).rows;
            let s0 = std::str::from_utf8(slice::from_raw_parts(r0.text_ptr, r0.text_len)).unwrap();
            assert_eq!(s0, "◉─╮ ");
            let c0 = slice::from_raw_parts(r0.cell_colors, r0.cell_colors_len);
            assert_eq!(c0[0], 254); // HEAD gold marker
            db_graph_cells_result_free(gcells);

            let pal = GraphPalette::dark_default();
            let mut lc = [DbRgb {
                r: 0,
                g: 0,
                b: 0,
                _pad: 0,
            }; 8];
            for (d, s) in lc.iter_mut().zip(pal.lane_colors.iter()) {
                *d = (*s).into();
            }
            let gspec = DbGraphRenderSpec {
                cols: 4,
                rows: 4,
                cell_w: 10,
                cell_h: 20,
                start_row: 0,
                selected_row: 0,
                bg: pal.bg.into(),
                selected_bg: pal.selected_bg.into(),
                head_core: pal.head_core.into(),
                lane_colors: lc,
                display_p3: 0,
                _pad: [0; 3],
            };
            let grgba = db_render_graph_rgba(commits.as_ptr(), commits.len(), &gspec);
            assert!(!grgba.is_null());
            assert_eq!((*grgba).width_px, 40);
            assert_eq!((*grgba).height_px, 80);
            db_bytes_result_free(grgba);

            // 3. Pressure core width.
            let sh = [DbSimpleHunk {
                index: 1,
                kind: DB_HUNK_ADD,
                left_start: 2,
                left_count: 0,
                right_start: 3,
                right_count: 4,
            }];
            let w = db_pressure_core_width(sh.as_ptr(), sh.len(), 3, 24, 20);
            assert!((5..=24).contains(&w));
        }
    }

    #[test]
    fn abi_v3_image_diff_roundtrip() {
        assert_eq!(db_abi_version(), 4);
        let w = 24u32;
        let h = 16u32;
        let mut rgba_a = vec![0u8; (w * h * 4) as usize];
        let mut rgba_b = vec![0u8; (w * h * 4) as usize];
        for px in rgba_a.chunks_exact_mut(4) {
            px.copy_from_slice(&[20, 30, 50, 255]);
        }
        for px in rgba_b.chunks_exact_mut(4) {
            px.copy_from_slice(&[20, 30, 50, 255]);
        }
        for y in 4..12 {
            for x in 6..18 {
                let o = ((y * w + x) * 4) as usize;
                rgba_b[o..o + 4].copy_from_slice(&[240, 80, 120, 255]);
            }
        }
        let png_b = diffbandit_gfx::zlib::encode_png(&diffbandit_gfx::raster::RgbaImage {
            width: w,
            height: h,
            pixels: rgba_b,
        });

        unsafe {
            let img_a = db_image_from_rgba(rgba_a.as_ptr(), rgba_a.len(), w, h, w, h, 1, false);
            let img_b = db_image_decode_bytes(png_b.as_ptr(), png_b.len(), 0, 0);
            assert!(!img_a.is_null());
            assert!(!img_b.is_null());

            let info = db_image_info(img_b);
            assert_eq!(info.width, w);
            assert_eq!(info.height, h);

            let px = db_image_pixel_at(img_b, 8, 6);
            assert_eq!([px.r, px.g, px.b, px.a], [240, 80, 120, 255]);

            let dspec = DbImageDiffSpec {
                threshold: 0.05,
                ignore_antialiasing: 1,
                anchor: 0,
                cluster_radius_px: 8,
                max_regions: 32,
            };
            let diff = db_image_analyze_diff(img_a, img_b, &dspec);
            assert!(!diff.is_null());

            let summary = db_image_diff_summary(diff);
            assert_eq!(summary.identical, 0);
            assert!(summary.changed_pixels >= 80);
            assert!(summary.regions_len >= 1);

            let cspec = DbImageComposeSpec {
                cols: 12,
                rows: 6,
                cell_w: 8,
                cell_h: 16,
                mode: 1, // Swipe
                split_pos: 0.5,
                swipe_vertical: 0,
                flicker_side: 0,
                diff_style: 0,
                backdrop: 0,
                onion_alpha: 0.5,
                subtract_gain: 4.0,
                anchor: 0,
                show_boxes: 1,
                show_loupe: 0,
                display_p3: 0,
                zoom: 0.0,
                pan_x: 0.5,
                pan_y: 0.5,
                active_region: 0,
                loupe_x: 0,
                loupe_y: 0,
                theme_bg: DbRgb { r: 24, g: 24, b: 36, _pad: 0 },
                divider_color: DbRgb { r: 100, g: 110, b: 130, _pad: 0 },
                add_color: DbRgb { r: 50, g: 200, b: 100, _pad: 0 },
                delete_color: DbRgb { r: 220, g: 70, b: 90, _pad: 0 },
                change_color: DbRgb { r: 244, g: 63, b: 148, _pad: 0 },
                active_box_color: DbRgb { r: 250, g: 200, b: 50, _pad: 0 },
                inactive_box_color: DbRgb { r: 220, g: 70, b: 90, _pad: 0 },
                loupe_color: DbRgb { r: 250, g: 200, b: 50, _pad: 0 },
            };
            let rgba_out = db_image_compose_rgba(img_a, img_b, diff, &cspec);
            assert!(!rgba_out.is_null());
            assert_eq!((*rgba_out).width_px, 96);
            assert_eq!((*rgba_out).height_px, 96);
            db_bytes_result_free(rgba_out);

            let kitty_out = db_image_compose_kitty(img_a, img_b, diff, &cspec, 0x444219, true, false);
            assert!(!kitty_out.is_null());
            let wire = std::str::from_utf8(slice::from_raw_parts((*kitty_out).ptr, (*kitty_out).len)).unwrap();
            assert!(wire.contains("U=1"));
            db_bytes_result_free(kitty_out);

            db_image_diff_free(diff);
            db_image_free(img_a);
            db_image_free(img_b);
        }
    }

    #[test]
    fn abi_v4_moved_blocks_roundtrip() {
        let left = b"fn render_card(title: &str) {\n    let padding = 16;\n    let border = 2;\n    let header = title;\n    draw_box(padding, border);\n    draw_text(header);\n}\n\nfn anchor() {\n    s1();\n    s2();\n    s3();\n    s4();\n    s5();\n    s6();\n    s7();\n}\n";
        let right = b"fn anchor() {\n    s1();\n    s2();\n    s3();\n    s4();\n    s5();\n    s6();\n    s7();\n}\n\nfn render_card(title: &str) {\n    let padding = 24;\n    let border = 2;\n    let header = title;\n    draw_box(padding, border);\n    draw_text(header);\n}\n";
        unsafe {
            let res = db_detect_moved_blocks(
                left.as_ptr(),
                left.len(),
                right.as_ptr(),
                right.len(),
                false,
                ptr::null(),
            );
            assert!(!res.is_null());
            let r = &*res;
            assert_eq!(r.moves_len, 1);
            let m = *r.moves;
            assert_eq!(m.id, 1);
            assert_eq!(m.exact, 0);
            assert_eq!(m.edit_count, 1);
            assert!(m.left_spans_len >= 1);
            assert!(m.right_spans_len >= 1);
            db_moves_result_free(res);

            // Structured projection FFI round-trip (JSON with reordered keys)
            let p = b"config.json";
            let jl = br#"{"z": 1, "a": "42"}"#;
            let jr = br#"{"a": 42, "z": 1}"#;
            let sr = db_project_structured(
                p.as_ptr(),
                p.len(),
                jl.as_ptr(),
                jl.len(),
                jr.as_ptr(),
                jr.len(),
            );
            assert!(!sr.is_null());
            assert_eq!((*sr).ok, 1);
            assert_eq!((*sr).default_smart, 0);
            assert!((*sr).reordered_hidden >= 1);
            let rt = std::str::from_utf8(slice::from_raw_parts((*sr).right_ptr, (*sr).right_len)).unwrap();
            assert!(rt.contains("/* number */"));
            db_structured_result_free(sr);
        }
    }

    #[test]
    fn abi_v4_hex_folder_fold_and_unified_roundtrip() {
        unsafe {
            // 1. Hex detection & dump
            let bin = b"Hi!\0\x7f";
            assert!(db_is_binary(bin.as_ptr(), bin.len()));
            assert!(!db_is_binary(b"plain text\n".as_ptr(), 11));
            let hd = db_hex_dump(bin.as_ptr(), bin.len(), ptr::null());
            assert!(!hd.is_null());
            assert_eq!((*hd).lines_len, 1);
            assert_eq!((*hd).display_numbers_len, 1);
            assert_eq!((*hd).display_number_width, 8);
            let l0 = *(*hd).lines;
            let s0 = std::str::from_utf8(slice::from_raw_parts(l0.ptr, l0.len)).unwrap();
            assert!(s0.starts_with("48 69 21 00 7F"));
            db_hex_dump_free(hd);

            // 2. Folder compare
            let tmp = std::env::temp_dir().join(format!("db-ffi-folder-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&tmp);
            let ldir = tmp.join("l");
            let rdir = tmp.join("r");
            std::fs::create_dir_all(&ldir).unwrap();
            std::fs::create_dir_all(&rdir).unwrap();
            std::fs::write(ldir.join("a.txt"), b"same").unwrap();
            std::fs::write(rdir.join("a.txt"), b"same").unwrap();
            std::fs::write(ldir.join("b.txt"), b"left").unwrap();
            std::fs::write(rdir.join("b.txt"), b"rght").unwrap();
            let ls = ldir.to_string_lossy().into_owned();
            let rs = rdir.to_string_lossy().into_owned();
            let fr = db_folder_compare(ls.as_ptr(), ls.len(), rs.as_ptr(), rs.len(), ptr::null());
            assert!(!fr.is_null());
            assert_eq!((*fr).ok, 1);
            assert_eq!((*fr).rows_len, 2);
            let rows = slice::from_raw_parts((*fr).rows, (*fr).rows_len);
            assert_eq!(rows[0].status, 0); // Same
            assert_eq!(rows[1].status, 2); // Different
            db_folder_result_free(fr);
            let _ = std::fs::remove_dir_all(&tmp);

            // 3. Fold pairs & triples
            let h = [DbSimpleHunk {
                index: 1,
                kind: DB_HUNK_CHANGE,
                left_start: 1,
                left_count: 1,
                right_start: 1,
                right_count: 1,
            }];
            let fp = db_compute_fold_pairs(h.as_ptr(), h.len(), 20, 20, 3, 3);
            assert!(!fp.is_null());
            assert_eq!((*fp).len, 1);
            let p0 = *(*fp).pairs;
            assert_eq!(p0.left_start, 5);
            assert_eq!(p0.left_end, 20);
            db_fold_pairs_result_free(fp);

            let ft = db_compute_fold_triples(h.as_ptr(), h.len(), h.as_ptr(), h.len(), 20, 20, 20, 3, 3);
            assert!(!ft.is_null());
            assert_eq!((*ft).len, 1);
            let t0 = *(*ft).triples;
            assert_eq!(t0.result_start, 5);
            assert_eq!(t0.result_end, 20);
            db_fold_triples_result_free(ft);

            // 4. Unified diff parser
            let patch = b"diff --git a/foo.rs b/foo.rs\n--- a/foo.rs\n+++ b/foo.rs\n@@ -1,2 +1,2 @@ fn main()\n-old\n+new\n ctx\n";
            let ur = db_parse_unified_diff(patch.as_ptr(), patch.len());
            assert!(!ur.is_null());
            assert_eq!((*ur).blocks_len, 1);
            assert_eq!((*ur).hunks_len, 1);
            let b0 = *(*ur).blocks;
            assert_eq!(b0.kind, 1);
            let np = std::str::from_utf8(slice::from_raw_parts(b0.new_path.ptr, b0.new_path.len)).unwrap();
            assert_eq!(np, "foo.rs");
            db_unified_result_free(ur);
        }
    }
}
