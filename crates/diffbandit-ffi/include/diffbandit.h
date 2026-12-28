/* DiffBandit C ABI header (ABI version 4)
 * Licensed under the Apache License, Version 2.0.
 */
#ifndef DIFFBANDIT_H
#define DIFFBANDIT_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define DB_ABI_VERSION 4u

/* HunkKind numeric codes */
#define DB_HUNK_ADD    0u
#define DB_HUNK_DELETE 1u
#define DB_HUNK_CHANGE 2u
#define DB_HUNK_MOVE   3u

typedef struct {
    const uint8_t *ptr;
    size_t len;
} DbSlice;

typedef struct {
    uint32_t start1;
    uint32_t end1;
    uint32_t start2;
    uint32_t end2;
} DbRange;

typedef struct {
    const DbRange *ranges;
    size_t len;
} DbRangesResult;

typedef struct {
    uint32_t kind;
    uint32_t left_start;
    uint32_t left_count;
    uint32_t right_start;
    uint32_t right_count;
} DbSubHunk;

typedef struct {
    uint32_t line;
    uint32_t start;
    uint32_t end;
} DbLineSpanEntry;

typedef struct {
    uint32_t line;
    uint32_t col;
} DbAddStartEntry;

typedef struct {
    uint32_t index;
    uint32_t kind;
    uint32_t left_start;
    uint32_t left_count;
    uint32_t right_start;
    uint32_t right_count;
    uint32_t sub_hunks_offset;
    uint32_t sub_hunks_len;
    uint32_t left_spans_offset;
    uint32_t left_spans_len;
    uint32_t right_spans_offset;
    uint32_t right_spans_len;
    uint32_t add_starts_offset;
    uint32_t add_starts_len;
    uint8_t has_inner_spans;
    uint8_t eol_change;
    uint16_t _pad;
} DbHunk;

typedef struct {
    const DbHunk *hunks;
    size_t hunks_len;
    const DbSubHunk *sub_hunks;
    size_t sub_hunks_len;
    const DbLineSpanEntry *left_spans;
    size_t left_spans_len;
    const DbLineSpanEntry *right_spans;
    size_t right_spans_len;
    const DbAddStartEntry *add_starts;
    size_t add_starts_len;
} DbDiffResult;

typedef struct {
    uint32_t start;
    uint32_t end;
} DbSpan;

typedef struct {
    const DbSpan *left;
    size_t left_len;
    const DbSpan *right_changes;
    size_t right_changes_len;
    uint32_t prefix_len;
    uint32_t right_len;
    uint32_t change_end;
    uint32_t add_start;
    uint8_t has_add_start;
    uint8_t _pad[3];
} DbChangedSpansResult;

typedef struct {
    const uint8_t *ptr;
    size_t len;
    uint8_t resolved;
    uint8_t _pad[7];
} DbResolveResult;

uint32_t db_abi_version(void);

/* Fast line-only IntelliJ smart-align diff (0-based half-open ranges, no word diff). */
DbRangesResult *db_compare_lines(
    const DbSlice *left_lines,
    size_t left_count,
    const DbSlice *right_lines,
    size_t right_count,
    bool ignore_whitespace
);

void db_ranges_result_free(DbRangesResult *result);

DbDiffResult *db_compute_hunks(
    const uint8_t *left_ptr,
    size_t left_len,
    const uint8_t *right_ptr,
    size_t right_len,
    bool ignore_whitespace
);

DbDiffResult *db_compute_hunks_from_lines(
    const DbSlice *left_lines,
    size_t left_count,
    const DbSlice *right_lines,
    size_t right_count,
    bool ignore_whitespace,
    bool eol_left,
    bool eol_right
);

void db_diff_result_free(DbDiffResult *result);

DbChangedSpansResult *db_changed_spans(
    const uint8_t *left_ptr,
    size_t left_len,
    const uint8_t *right_ptr,
    size_t right_len
);

void db_changed_spans_free(DbChangedSpansResult *result);

DbResolveResult *db_merge_resolve_text(
    const uint8_t *left_ptr,
    size_t left_len,
    const uint8_t *base_ptr,
    size_t base_len,
    const uint8_t *right_ptr,
    size_t right_len,
    bool ignore_whitespace
);

void db_resolve_result_free(DbResolveResult *result);

/* --- Graphics (Bezier Ribbons, P3 Color, Minimap, Kitty Protocol) --- */

typedef struct {
    uint8_t r;
    uint8_t g;
    uint8_t b;
    uint8_t _pad;
} DbRgb;

typedef struct {
    uint32_t kind;   /* DB_HUNK_ADD / DELETE / CHANGE */
    uint32_t chunk;
    double lt;
    double lb;
    double rt;
    double rb;
    uint8_t active;
    uint8_t _pad[7];
} DbRibbon;

typedef struct {
    uint32_t cols;
    uint32_t rows;
    uint32_t cell_w;
    uint32_t cell_h;
    double curve_x0;     /* negative = auto-center */
    double curve_w;      /* <= 0 = full image width */
    double min_px;       /* <= 0 = auto from insertion_line */
    double border_px;    /* <= 0 = auto from cell_h */
    double ins_thickness;/* <= 0 = default 1/18 */
    double ins_offset;   /* < 0 = default 1/18 */
    DbRgb add_fill;
    DbRgb add_border;
    DbRgb del_fill;
    DbRgb del_border;
    DbRgb chg_fill;
    DbRgb chg_border;
    uint8_t has_add_border;
    uint8_t has_del_border;
    uint8_t has_chg_border;
    uint8_t display_p3;
    uint32_t _pad;
} DbRenderSpec;

typedef struct {
    const uint8_t *ptr;
    size_t len;
    uint32_t width_px;
    uint32_t height_px;
} DbBytesResult;

DbRgb db_srgb_to_display_p3(DbRgb rgb);

DbBytesResult *db_render_ribbons_rgba(
    const DbRibbon *ribbons,
    size_t ribbons_len,
    const DbRenderSpec *spec
);

DbBytesResult *db_render_ribbons_kitty(
    const DbRibbon *ribbons,
    size_t ribbons_len,
    const DbRenderSpec *spec,
    uint32_t image_id,
    bool compress,
    bool tmux_wrap
);

DbBytesResult *db_zlib_compress(const uint8_t *ptr, size_t len);

void db_bytes_result_free(DbBytesResult *result);

/* --- Pixel-Resolution Overview Minimap --- */

typedef struct {
    uint32_t kind;
    uint32_t start_line;
    uint32_t line_count;
    uint8_t active;
    uint8_t _pad[3];
} DbMinimapMark;

typedef struct {
    uint32_t cols;
    uint32_t rows;
    uint32_t cell_w;
    uint32_t cell_h;
    uint32_t total_lines;
    uint32_t cursor_line; /* 0 = no cursor indicator */
    double viewport_top;
    double viewport_lines;
    DbRgb track_bg;
    DbRgb add;
    DbRgb delete_;
    DbRgb change;
    DbRgb active_border;
    DbRgb viewport_fill;
    DbRgb viewport_border;
    DbRgb cursor;
    uint8_t has_track_bg;
    uint8_t display_p3;
    uint8_t _pad[2];
} DbMinimapSpec;

DbBytesResult *db_render_minimap_rgba(
    const DbMinimapMark *marks,
    size_t marks_len,
    const DbMinimapSpec *spec
);

uint32_t db_minimap_line_for_pixel_y(uint32_t py, uint32_t height_px, uint32_t total_lines);

/* --- Commit & Branch Graph (Bezier RGBA + Box-Drawing Cells) --- */

typedef struct {
    DbSlice hash;
    const DbSlice *parents;
    size_t parents_len;
    uint8_t is_head;
    uint8_t _pad[7];
} DbGraphCommit;

typedef struct {
    uint32_t cols;
    uint32_t rows;
    uint32_t cell_w;
    uint32_t cell_h;
    uint32_t start_row;
    uint32_t selected_row; /* UINT32_MAX = none */
    DbRgb bg;
    DbRgb selected_bg;
    DbRgb head_core;
    DbRgb lane_colors[8];
    uint8_t display_p3;
    uint8_t _pad[3];
} DbGraphRenderSpec;

typedef struct {
    const uint8_t *text_ptr;
    size_t text_len;
    const uint8_t *cell_colors; /* 0..7 = lane color, 254 = HEAD, 255 = blank */
    size_t cell_colors_len;
    uint32_t lane;
    uint32_t color;
    uint8_t is_head;
    uint8_t is_merge;
    uint8_t _pad[2];
} DbGraphCellsRow;

typedef struct {
    uint32_t max_lanes;
    uint32_t _pad;
    const DbGraphCellsRow *rows;
    size_t rows_len;
} DbGraphCellsResult;

DbBytesResult *db_render_graph_rgba(
    const DbGraphCommit *commits,
    size_t commits_len,
    const DbGraphRenderSpec *spec
);

DbGraphCellsResult *db_render_graph_cells(
    const DbGraphCommit *commits,
    size_t commits_len,
    uint32_t cols
);

void db_graph_cells_result_free(DbGraphCellsResult *result);

/* --- Cell Connector Pressure Width --- */

typedef struct {
    uint32_t index;
    uint32_t kind;
    uint32_t left_start;
    uint32_t left_count;
    uint32_t right_start;
    uint32_t right_count;
} DbSimpleHunk;

uint32_t db_pressure_core_width(
    const DbSimpleHunk *hunks,
    size_t hunks_len,
    uint32_t min_width,
    uint32_t max_width,
    uint32_t viewport_rows
);

/* --- Visual Image Diffing (ABI v3) --- */

typedef struct DbImage DbImage;
typedef struct DbImageDiffResult DbImageDiffResult;

typedef struct {
    uint32_t width;
    uint32_t height;
    uint32_t orig_width;
    uint32_t orig_height;
    uint32_t format;
    uint8_t has_alpha;
    uint8_t _pad[3];
} DbImageInfo;

typedef struct {
    uint8_t r;
    uint8_t g;
    uint8_t b;
    uint8_t a;
} DbRgba;

typedef struct {
    uint32_t x;
    uint32_t y;
    uint32_t w;
    uint32_t h;
    uint32_t changed_pixels;
    float max_delta;
} DbImageRect;

typedef struct {
    uint64_t changed_pixels;
    uint64_t total_pixels;
    double changed_ratio;
    double mae;
    double psnr;
    uint32_t canvas_w;
    uint32_t canvas_h;
    uint8_t size_mismatch;
    uint8_t identical;
    uint8_t _pad[2];
    const DbImageRect *regions;
    size_t regions_len;
} DbImageDiffSummary;

typedef struct {
    float threshold;
    uint8_t ignore_antialiasing;
    uint8_t anchor;
    uint16_t cluster_radius_px;
    uint32_t max_regions;
} DbImageDiffSpec;

typedef struct {
    uint32_t cols;
    uint32_t rows;
    uint32_t cell_w;
    uint32_t cell_h;
    uint32_t mode;
    float split_pos;
    uint8_t swipe_vertical;
    uint8_t flicker_side;
    uint8_t diff_style;
    uint8_t backdrop;
    float onion_alpha;
    float subtract_gain;
    uint8_t anchor;
    uint8_t show_boxes;
    uint8_t show_loupe;
    uint8_t display_p3;
    float zoom;
    float pan_x;
    float pan_y;
    uint32_t active_region;
    uint32_t loupe_x;
    uint32_t loupe_y;
    DbRgb theme_bg;
    DbRgb divider_color;
    DbRgb add_color;
    DbRgb delete_color;
    DbRgb change_color;
    DbRgb active_box_color;
    DbRgb inactive_box_color;
    DbRgb loupe_color;
} DbImageComposeSpec;

DbImage *db_image_decode_bytes(
    const uint8_t *ptr,
    size_t len,
    uint32_t format_hint,
    uint32_t max_dim
);

DbImage *db_image_decode_file(
    const uint8_t *path_ptr,
    size_t path_len,
    uint32_t max_dim
);

DbImage *db_image_from_rgba(
    const uint8_t *rgba_ptr,
    size_t rgba_len,
    uint32_t width,
    uint32_t height,
    uint32_t orig_width,
    uint32_t orig_height,
    uint32_t format_code,
    bool has_alpha
);

DbImageInfo db_image_info(const DbImage *img);
DbRgba db_image_pixel_at(const DbImage *img, uint32_t x, uint32_t y);
void db_image_free(DbImage *img);

DbImageDiffResult *db_image_analyze_diff(
    const DbImage *left,
    const DbImage *right,
    const DbImageDiffSpec *spec
);

DbImageDiffSummary db_image_diff_summary(const DbImageDiffResult *diff);
void db_image_diff_free(DbImageDiffResult *diff);

DbBytesResult *db_image_compose_rgba(
    const DbImage *left,
    const DbImage *right,
    const DbImageDiffResult *diff,
    const DbImageComposeSpec *spec
);

DbBytesResult *db_image_compose_kitty(
    const DbImage *left,
    const DbImage *right,
    const DbImageDiffResult *diff,
    const DbImageComposeSpec *spec,
    uint32_t image_id,
    bool compress,
    bool tmux_wrap
);

/* --- Moved-Block Detection (ABI v4) --- */

typedef struct {
    uint32_t min_lines;
    uint32_t min_non_trivial;
    uint8_t ignore_indent;
    uint8_t detect_fuzzy;
    uint8_t _pad[2];
    float fuzzy_threshold;
} DbMoveOptions;

typedef struct {
    uint32_t id;
    uint32_t left_hunk;
    uint32_t right_hunk;
    uint32_t left_start;
    uint32_t left_count;
    uint32_t right_start;
    uint32_t right_count;
    uint8_t exact;
    uint8_t indent_only;
    uint8_t _pad[2];
    float similarity;
    uint32_t edit_count;
    uint32_t left_spans_offset;
    uint32_t left_spans_len;
    uint32_t right_spans_offset;
    uint32_t right_spans_len;
} DbMovedBlock;

typedef struct {
    const DbMovedBlock *moves;
    size_t moves_len;
    const DbLineSpanEntry *left_spans;
    size_t left_spans_len;
    const DbLineSpanEntry *right_spans;
    size_t right_spans_len;
} DbMovesResult;

DbMovesResult *db_detect_moved_blocks(
    const uint8_t *left_ptr,
    size_t left_len,
    const uint8_t *right_ptr,
    size_t right_len,
    bool ignore_whitespace,
    const DbMoveOptions *opts
);

void db_moves_result_free(DbMovesResult *result);

/* --- Structured Data & Lockfile Diff Projection (ABI v4) --- */

typedef struct {
    const uint8_t *left_ptr;
    size_t left_len;
    const uint8_t *right_ptr;
    size_t right_len;
    const uint8_t *summary_ptr;
    size_t summary_len;
    uint32_t format_code;
    uint32_t reordered_hidden;
    uint8_t default_smart;
    uint8_t ok;
    uint8_t _pad[2];
} DbStructuredResult;

DbStructuredResult *db_project_structured(
    const uint8_t *path_ptr,
    size_t path_len,
    const uint8_t *left_ptr,
    size_t left_len,
    const uint8_t *right_ptr,
    size_t right_len
);

void db_structured_result_free(DbStructuredResult *result);

/* --- Binary Detection & Hex Dump (ABI v4) --- */

typedef struct {
    uint32_t bytes_per_row; /* 0 = default 16 */
    uint64_t max_bytes;     /* 0 = unlimited; UINT64_MAX = default 65536 */
    uint64_t total_bytes;   /* 0 = use len */
    uint8_t  show_ascii;
    uint8_t  show_offsets;
    uint8_t  _pad[6];
} DbHexOptions;

typedef struct {
    const DbSlice *lines;
    size_t         lines_len;
    const DbSlice *display_numbers;
    size_t         display_numbers_len;
    const uint8_t *text_ptr;
    size_t         text_len;
    uint32_t       display_number_width;
    uint8_t        truncated;
    uint8_t        _pad[3];
    uint64_t       total_bytes;
    uint64_t       visible_bytes;
} DbHexDumpResult;

bool db_is_binary(const uint8_t *ptr, size_t len);

DbHexDumpResult *db_hex_dump(
    const uint8_t *ptr,
    size_t len,
    const DbHexOptions *opts
);

void db_hex_dump_free(DbHexDumpResult *result);

/* --- Recursive Folder Comparison (ABI v4) --- */

typedef struct {
    const DbSlice *include;
    size_t         include_len;
    const DbSlice *exclude;
    size_t         exclude_len;
    uint8_t        compare_contents;
    uint8_t        _pad[7];
} DbFolderOptions;

typedef struct {
    uint8_t  present;
    uint8_t  has_error;
    uint8_t  has_link_target;
    uint8_t  _pad;
    uint32_t kind;         /* 0=file, 1=directory, 2=link, 3=other */
    uint64_t size;
    int64_t  mtime_secs;
    uint32_t mtime_nanos;
    uint32_t _pad2;
    DbSlice  path;
    DbSlice  link_target;
    DbSlice  error;
} DbFolderSide;

typedef struct {
    DbSlice      rel;
    DbSlice      name;
    DbSlice      parent;
    uint32_t     depth;
    uint32_t     kind;
    uint32_t     direct_status; /* 0=same, 1=pending, 2=different, 3=type_mismatch, 4=left_only, 5=right_only, 6=error */
    uint32_t     status;
    uint32_t     diff_count;
    uint32_t     pending_count;
    uint32_t     child_count;
    uint8_t      sibling_last;
    uint8_t      _pad[3];
    DbFolderSide left;
    DbFolderSide right;
} DbFolderRow;

typedef struct {
    const DbFolderRow *rows;
    size_t             rows_len;
    uint64_t           left_file_count;
    uint64_t           right_file_count;
    DbSlice            error;
    uint8_t            ok;
    uint8_t            _pad[7];
} DbFolderResult;

DbFolderResult *db_folder_compare(
    const uint8_t *left_ptr,
    size_t left_len,
    const uint8_t *right_ptr,
    size_t right_len,
    const DbFolderOptions *opts
);

void db_folder_result_free(DbFolderResult *result);

/* --- Unchanged-Line Fold Computation (ABI v4) --- */

typedef struct {
    uint32_t id;
    uint32_t left_start;
    uint32_t left_end;
    uint32_t right_start;
    uint32_t right_end;
    uint32_t count;
} DbFoldPair;

typedef struct {
    const DbFoldPair *pairs;
    size_t            len;
} DbFoldPairsResult;

typedef struct {
    uint32_t id;
    uint32_t local_start;
    uint32_t local_end;
    uint32_t result_start;
    uint32_t result_end;
    uint32_t remote_start;
    uint32_t remote_end;
    uint32_t count;
} DbFoldTriple;

typedef struct {
    const DbFoldTriple *triples;
    size_t              len;
} DbFoldTriplesResult;

DbFoldPairsResult *db_compute_fold_pairs(
    const DbSimpleHunk *hunks,
    size_t hunks_len,
    uint32_t left_count,
    uint32_t right_count,
    uint32_t context,
    uint32_t min_lines
);

void db_fold_pairs_result_free(DbFoldPairsResult *result);

DbFoldTriplesResult *db_compute_fold_triples(
    const DbSimpleHunk *left_hunks,
    size_t left_hunks_len,
    const DbSimpleHunk *right_hunks,
    size_t right_hunks_len,
    uint32_t local_count,
    uint32_t result_count,
    uint32_t remote_count,
    uint32_t context,
    uint32_t min_lines
);

void db_fold_triples_result_free(DbFoldTriplesResult *result);

/* --- Unified Diff Parser (ABI v4) --- */

typedef struct {
    uint32_t left_start;
    uint32_t left_count;
    uint32_t right_start;
    uint32_t right_count;
    DbSlice  heading;
    uint32_t left_lines_offset;
    uint32_t left_lines_len;
    uint32_t right_lines_offset;
    uint32_t right_lines_len;
    uint8_t  left_eol;
    uint8_t  right_eol;
    uint8_t  _pad[2];
} DbUnifiedHunk;

typedef struct {
    uint32_t kind;   /* 0=preamble, 1=file, 2=raw_file */
    uint32_t status; /* 0=modified, 1=added, 2=deleted, 3=renamed, 4=copied */
    DbSlice  old_path;
    DbSlice  new_path;
    DbSlice  old_mode;
    DbSlice  new_mode;
    DbSlice  binary_notice;
    uint32_t lines_offset;
    uint32_t lines_len;
    uint32_t hunks_offset;
    uint32_t hunks_len;
    uint8_t  binary;
    uint8_t  has_similarity;
    uint8_t  similarity;
    uint8_t  _pad;
} DbUnifiedBlock;

typedef struct {
    const DbUnifiedBlock *blocks;
    size_t                blocks_len;
    const DbUnifiedHunk  *hunks;
    size_t                hunks_len;
    const DbSlice        *lines;
    size_t                lines_len;
} DbUnifiedResult;

DbUnifiedResult *db_parse_unified_diff(const uint8_t *ptr, size_t len);

void db_unified_result_free(DbUnifiedResult *result);

#ifdef __cplusplus
}
#endif

#endif /* DIFFBANDIT_H */
