-- LuaJIT FFI binding for `libdiffbandit_ffi` (ABI version 2..4).
-- Exposes the exact same table shapes as `diffbandit.diff`,
-- `diffbandit.merge.simple_resolve.resolve_text`, and `diffbandit.native`.

local ffi = require("ffi")

ffi.cdef([[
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

typedef struct {
    uint8_t r;
    uint8_t g;
    uint8_t b;
    uint8_t _pad;
} DbRgb;

typedef struct {
    uint32_t kind;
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
    double curve_x0;
    double curve_w;
    double min_px;
    double border_px;
    double ins_thickness;
    double ins_offset;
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
    uint32_t cursor_line;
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
    uint32_t selected_row;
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
    const uint8_t *cell_colors;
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

typedef struct {
    uint32_t bytes_per_row;
    uint64_t max_bytes;
    uint64_t total_bytes;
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
DbHexDumpResult *db_hex_dump(const uint8_t *ptr, size_t len, const DbHexOptions *opts);
void db_hex_dump_free(DbHexDumpResult *result);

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
    uint32_t kind;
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
    uint32_t     direct_status;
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
    uint32_t kind;
    uint32_t status;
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
]])

local KIND_NAMES = {
  [0] = "add",
  [1] = "delete",
  [2] = "change",
}

local M = {}

local function unpack_diff_result(lib, res)
  if res == nil then
    return nil, "diffbandit_ffi returned null"
  end

  local hunks = {}
  local hcount = tonumber(res.hunks_len)
  for i = 0, hcount - 1 do
    local ch = res.hunks[i]
    local h = {
      index = tonumber(ch.index),
      type = KIND_NAMES[tonumber(ch.kind)] or "change",
      left = { start = tonumber(ch.left_start), count = tonumber(ch.left_count) },
      right = { start = tonumber(ch.right_start), count = tonumber(ch.right_count) },
    }
    if ch.eol_change ~= 0 then
      h.eol_change = true
    end

    local sub_len = tonumber(ch.sub_hunks_len)
    if sub_len > 0 then
      local subs = {}
      local sub_off = tonumber(ch.sub_hunks_offset)
      for j = 0, sub_len - 1 do
        local s = res.sub_hunks[sub_off + j]
        subs[j + 1] = {
          type = KIND_NAMES[tonumber(s.kind)] or "change",
          left = { start = tonumber(s.left_start), count = tonumber(s.left_count) },
          right = { start = tonumber(s.right_start), count = tonumber(s.right_count) },
        }
      end
      h.sub_hunks = subs
      h.merged = true
    end

    if ch.has_inner_spans ~= 0 then
      local inner = { left = {}, right = {}, add_start = {} }
      local ls_off, ls_len = tonumber(ch.left_spans_offset), tonumber(ch.left_spans_len)
      for j = 0, ls_len - 1 do
        local e = res.left_spans[ls_off + j]
        local line = tonumber(e.line)
        local list = inner.left[line]
        if not list then
          list = {}
          inner.left[line] = list
        end
        list[#list + 1] = { tonumber(e.start), tonumber(e["end"]) }
      end
      local rs_off, rs_len = tonumber(ch.right_spans_offset), tonumber(ch.right_spans_len)
      for j = 0, rs_len - 1 do
        local e = res.right_spans[rs_off + j]
        local line = tonumber(e.line)
        local list = inner.right[line]
        if not list then
          list = {}
          inner.right[line] = list
        end
        list[#list + 1] = { tonumber(e.start), tonumber(e["end"]) }
      end
      local as_off, as_len = tonumber(ch.add_starts_offset), tonumber(ch.add_starts_len)
      for j = 0, as_len - 1 do
        local e = res.add_starts[as_off + j]
        inner.add_start[tonumber(e.line)] = tonumber(e.col)
      end
      h.inner_spans = inner
    end

    hunks[i + 1] = h
  end

  lib.db_diff_result_free(res)
  return hunks, nil
end

function M.load(lib_path)
  local lib = ffi.load(lib_path)
  local abi = tonumber(lib.db_abi_version())
  assert(abi >= 2 and abi <= 4, "unsupported diffbandit_ffi ABI version: " .. tostring(abi))

  local api = { abi_version = abi }

  function api.compare_lines(left_lines, right_lines, opts)
    left_lines = left_lines or {}
    right_lines = right_lines or {}
    local n1, n2 = #left_lines, #right_lines
    local s1 = n1 > 0 and ffi.new("DbSlice[?]", n1) or nil
    local s2 = n2 > 0 and ffi.new("DbSlice[?]", n2) or nil
    for i = 1, n1 do
      local str = left_lines[i]
      s1[i - 1].ptr = str
      s1[i - 1].len = #str
    end
    for i = 1, n2 do
      local str = right_lines[i]
      s2[i - 1].ptr = str
      s2[i - 1].len = #str
    end
    local iw = (opts and opts.ignore_whitespace) == true
    local res = lib.db_compare_lines(s1, n1, s2, n2, iw)
    if res == nil then
      return nil, "diffbandit_ffi returned null"
    end
    local out = {}
    for i = 0, tonumber(res.len) - 1 do
      local r = res.ranges[i]
      out[i + 1] = {
        start1 = tonumber(r.start1),
        end1 = tonumber(r.end1),
        start2 = tonumber(r.start2),
        end2 = tonumber(r.end2),
      }
    end
    lib.db_ranges_result_free(res)
    return out, nil
  end

  function api.compute_hunks(left_text, right_text, opts)
    left_text = left_text or ""
    right_text = right_text or ""
    local iw = (opts and opts.ignore_whitespace) == true
    local res = lib.db_compute_hunks(left_text, #left_text, right_text, #right_text, iw)
    return unpack_diff_result(lib, res)
  end

  function api.compute_hunks_from_lines(left_lines, right_lines, opts, eol)
    left_lines = left_lines or {}
    right_lines = right_lines or {}
    local n1, n2 = #left_lines, #right_lines
    local s1 = n1 > 0 and ffi.new("DbSlice[?]", n1) or nil
    local s2 = n2 > 0 and ffi.new("DbSlice[?]", n2) or nil
    for i = 1, n1 do
      local str = left_lines[i]
      s1[i - 1].ptr = str
      s1[i - 1].len = #str
    end
    for i = 1, n2 do
      local str = right_lines[i]
      s2[i - 1].ptr = str
      s2[i - 1].len = #str
    end
    local iw = (opts and opts.ignore_whitespace) == true
    local eol_left = not eol or eol.left ~= false
    local eol_right = not eol or eol.right ~= false
    local res = lib.db_compute_hunks_from_lines(s1, n1, s2, n2, iw, eol_left, eol_right)
    return unpack_diff_result(lib, res)
  end

  function api.changed_spans(left_line, right_line)
    left_line = left_line or ""
    right_line = right_line or ""
    local res = lib.db_changed_spans(left_line, #left_line, right_line, #right_line)
    if res == nil then
      return nil
    end
    local left_spans = {}
    for i = 0, tonumber(res.left_len) - 1 do
      left_spans[i + 1] = { tonumber(res.left[i].start), tonumber(res.left[i]["end"]) }
    end
    local right_changes = {}
    for i = 0, tonumber(res.right_changes_len) - 1 do
      right_changes[i + 1] = { tonumber(res.right_changes[i].start), tonumber(res.right_changes[i]["end"]) }
    end
    local out = {
      left = left_spans,
      right_changes = right_changes,
      prefix_len = tonumber(res.prefix_len),
      right_len = tonumber(res.right_len),
      change_end = tonumber(res.change_end),
      add_start = res.has_add_start ~= 0 and tonumber(res.add_start) or nil,
    }
    lib.db_changed_spans_free(res)
    return out
  end

  function api.resolve_text(left, base, right, opts)
    left = left or ""
    base = base or ""
    right = right or ""
    local iw = not opts or opts.ignore_whitespace ~= false
    local res = lib.db_merge_resolve_text(left, #left, base, #base, right, #right, iw)
    if res == nil then
      return nil
    end
    local out = nil
    if res.resolved ~= 0 then
      out = ffi.string(res.ptr, res.len)
    end
    lib.db_resolve_result_free(res)
    return out
  end

  function api.srgb_to_display_p3(rgb)
    local c = ffi.new("DbRgb", { rgb[1], rgb[2], rgb[3], 0 })
    local out = lib.db_srgb_to_display_p3(c)
    return { tonumber(out.r), tonumber(out.g), tonumber(out.b) }
  end

  local function pack_gfx(ribbons, spec)
    local KIND_CODE = { add = 0, delete = 1, change = 2 }
    local n = #(ribbons or {})
    local arr = n > 0 and ffi.new("DbRibbon[?]", n) or nil
    for i = 1, n do
      local r = ribbons[i]
      arr[i - 1].kind = KIND_CODE[r.kind] or 2
      arr[i - 1].chunk = r.chunk or 0
      arr[i - 1].lt = r.lt
      arr[i - 1].lb = r.lb
      arr[i - 1].rt = r.rt
      arr[i - 1].rb = r.rb
      arr[i - 1].active = r.active and 1 or 0
    end
    local p = spec.palette or {}
    local il = spec.insertion_line or {}
    local cs = ffi.new("DbRenderSpec")
    cs.cols = spec.cols or 0
    cs.rows = spec.rows or 0
    cs.cell_w = spec.cell_w or 0
    cs.cell_h = spec.cell_h or 0
    cs.curve_x0 = spec.curve_x0 or -1.0
    cs.curve_w = spec.curve_w or 0.0
    cs.min_px = spec.min_px or 0.0
    cs.border_px = spec.border_px or 0.0
    cs.ins_thickness = il.thickness or 0.0
    cs.ins_offset = il.offset ~= nil and il.offset or -1.0
    local function set_color(dst, rgb)
      if rgb then
        dst.r, dst.g, dst.b = rgb[1], rgb[2], rgb[3]
      end
    end
    if p.add then
      set_color(cs.add_fill, p.add.fill)
      if p.add.border then
        set_color(cs.add_border, p.add.border)
        cs.has_add_border = 1
      end
    end
    if p.delete then
      set_color(cs.del_fill, p.delete.fill)
      if p.delete.border then
        set_color(cs.del_border, p.delete.border)
        cs.has_del_border = 1
      end
    end
    if p.change then
      set_color(cs.chg_fill, p.change.fill)
      if p.change.border then
        set_color(cs.chg_border, p.change.border)
        cs.has_chg_border = 1
      end
    end
    cs.display_p3 = spec.display_p3 and 1 or 0
    return arr, n, cs
  end

  function api.render_ribbons_rgba(ribbons, spec)
    local arr, n, cs = pack_gfx(ribbons, spec)
    local res = lib.db_render_ribbons_rgba(arr, n, cs)
    if res == nil then
      return "", 0, 0
    end
    local bytes = ffi.string(res.ptr, res.len)
    local w, h = tonumber(res.width_px), tonumber(res.height_px)
    lib.db_bytes_result_free(res)
    return bytes, w, h
  end

  function api.render_ribbons_kitty(ribbons, spec, image_id, compress, tmux_wrap)
    local arr, n, cs = pack_gfx(ribbons, spec)
    local res = lib.db_render_ribbons_kitty(arr, n, cs, image_id, compress ~= false, tmux_wrap == true)
    if res == nil then
      return "", 0, 0
    end
    local wire = ffi.string(res.ptr, res.len)
    local w, h = tonumber(res.width_px), tonumber(res.height_px)
    lib.db_bytes_result_free(res)
    return wire, w, h
  end

  function api.zlib_compress(data)
    data = data or ""
    local res = lib.db_zlib_compress(data, #data)
    if res == nil then
      return nil
    end
    local out = ffi.string(res.ptr, res.len)
    lib.db_bytes_result_free(res)
    return out
  end

  local function set_rgb(dst, rgb)
    if rgb then
      dst.r, dst.g, dst.b = rgb[1], rgb[2], rgb[3]
    end
  end

  function api.render_minimap_rgba(marks, spec)
    local KIND_CODE = { add = 0, delete = 1, change = 2 }
    local n = #(marks or {})
    local arr = n > 0 and ffi.new("DbMinimapMark[?]", n) or nil
    for i = 1, n do
      local m = marks[i]
      arr[i - 1].kind = KIND_CODE[m.kind] or 2
      arr[i - 1].start_line = m.start_line or m.line or 1
      arr[i - 1].line_count = m.line_count or 1
      arr[i - 1].active = (m.active or m.current) and 1 or 0
    end
    local pal = spec.palette or {}
    local cs = ffi.new("DbMinimapSpec")
    cs.cols = spec.cols or 1
    cs.rows = spec.rows or 1
    cs.cell_w = spec.cell_w or 10
    cs.cell_h = spec.cell_h or 20
    cs.total_lines = math.max(1, spec.total_lines or 1)
    cs.cursor_line = spec.cursor_line or 0
    cs.viewport_top = spec.viewport_top or 1.0
    cs.viewport_lines = spec.viewport_lines or 1.0
    if pal.track_bg then
      set_rgb(cs.track_bg, pal.track_bg)
      cs.has_track_bg = 1
    end
    set_rgb(cs.add, pal.add)
    set_rgb(cs.delete_, pal.delete)
    set_rgb(cs.change, pal.change)
    set_rgb(cs.active_border, pal.active_border)
    set_rgb(cs.viewport_fill, pal.viewport_fill)
    set_rgb(cs.viewport_border, pal.viewport_border)
    set_rgb(cs.cursor, pal.cursor)
    cs.display_p3 = spec.display_p3 and 1 or 0
    local res = lib.db_render_minimap_rgba(arr, n, cs)
    if res == nil then
      return "", 0, 0
    end
    local bytes = ffi.string(res.ptr, res.len)
    local w, h = tonumber(res.width_px), tonumber(res.height_px)
    lib.db_bytes_result_free(res)
    return bytes, w, h
  end

  function api.minimap_line_for_pixel_y(py, height_px, total_lines)
    return tonumber(lib.db_minimap_line_for_pixel_y(py or 0, height_px or 1, total_lines or 1))
  end

  local function pack_graph_commits(commits)
    local n = #(commits or {})
    if n == 0 then
      return nil, 0, nil
    end
    local arr = ffi.new("DbGraphCommit[?]", n)
    local keep = {}
    for i = 1, n do
      local c = commits[i]
      local h = c.hash or ""
      keep[#keep + 1] = h
      arr[i - 1].hash.ptr = h
      arr[i - 1].hash.len = #h
      local parents = c.parents or {}
      local pn = #parents
      if pn > 0 then
        local parr = ffi.new("DbSlice[?]", pn)
        for j = 1, pn do
          local p = parents[j] or ""
          keep[#keep + 1] = p
          parr[j - 1].ptr = p
          parr[j - 1].len = #p
        end
        keep[#keep + 1] = parr
        arr[i - 1].parents = parr
        arr[i - 1].parents_len = pn
      else
        arr[i - 1].parents = nil
        arr[i - 1].parents_len = 0
      end
      local is_head = c.is_head == true
      if not is_head and type(c.refs) == "table" then
        for _, r in ipairs(c.refs) do
          if r == "HEAD" or (type(r) == "string" and r:match("^HEAD %-> ")) then
            is_head = true
            break
          end
        end
      end
      arr[i - 1].is_head = is_head and 1 or 0
    end
    return arr, n, keep
  end

  function api.render_graph_rgba(commits, spec)
    local arr, n, _keep = pack_graph_commits(commits)
    if n == 0 then
      return "", 0, 0
    end
    local pal = spec.palette or {}
    local cs = ffi.new("DbGraphRenderSpec")
    cs.cols = spec.cols or 4
    cs.rows = spec.rows or 1
    cs.cell_w = spec.cell_w or 10
    cs.cell_h = spec.cell_h or 20
    cs.start_row = spec.start_row or 0
    cs.selected_row = spec.selected_row ~= nil and spec.selected_row or 0xFFFFFFFF
    set_rgb(cs.bg, pal.bg)
    set_rgb(cs.selected_bg, pal.selected_bg)
    set_rgb(cs.head_core, pal.head_core)
    local lanes = pal.lane_colors or {}
    for i = 0, 7 do
      set_rgb(cs.lane_colors[i], lanes[i + 1])
    end
    cs.display_p3 = spec.display_p3 and 1 or 0
    local res = lib.db_render_graph_rgba(arr, n, cs)
    if res == nil then
      return "", 0, 0
    end
    local bytes = ffi.string(res.ptr, res.len)
    local w, h = tonumber(res.width_px), tonumber(res.height_px)
    lib.db_bytes_result_free(res)
    return bytes, w, h
  end

  function api.render_graph_cells(commits, cols)
    local arr, n, _keep = pack_graph_commits(commits)
    if n == 0 then
      return { max_lanes = 1, rows = {} }
    end
    local res = lib.db_render_graph_cells(arr, n, cols or 0)
    if res == nil then
      return nil
    end
    local rows = {}
    local count = tonumber(res.rows_len)
    for i = 0, count - 1 do
      local r = res.rows[i]
      local text = ffi.string(r.text_ptr, r.text_len)
      local c_len = tonumber(r.cell_colors_len)
      local colors = {}
      for j = 0, c_len - 1 do
        colors[j + 1] = tonumber(r.cell_colors[j])
      end
      rows[i + 1] = {
        text = text,
        cell_colors = colors,
        lane = tonumber(r.lane),
        color = tonumber(r.color),
        is_head = r.is_head ~= 0,
        is_merge = r.is_merge ~= 0,
      }
    end
    local out = {
      max_lanes = tonumber(res.max_lanes),
      rows = rows,
    }
    lib.db_graph_cells_result_free(res)
    return out
  end

  function api.pressure_core_width(hunks, min_width, max_width, viewport_rows)
    local KIND_CODE = { add = 0, delete = 1, change = 2 }
    local n = #(hunks or {})
    local arr = n > 0 and ffi.new("DbSimpleHunk[?]", n) or nil
    for i = 1, n do
      local h = hunks[i]
      arr[i - 1].index = h.index or i
      arr[i - 1].kind = KIND_CODE[h.type or h.kind] or 2
      arr[i - 1].left_start = (h.left and h.left.start) or 0
      arr[i - 1].left_count = (h.left and h.left.count) or 0
      arr[i - 1].right_start = (h.right and h.right.start) or 0
      arr[i - 1].right_count = (h.right and h.right.count) or 0
    end
    return tonumber(lib.db_pressure_core_width(
      arr,
      n,
      min_width or 3,
      max_width or 24,
      viewport_rows or 0
    ))
  end

  function api.is_binary(text)
    if not text or #text == 0 then
      return false
    end
    return lib.db_is_binary(text, #text)
  end

  function api.hex_dump(text, opts)
    text = text or ""
    opts = opts or {}
    local co = ffi.new("DbHexOptions")
    co.bytes_per_row = tonumber(opts.bytes_per_row) or 16
    if opts.max_bytes == nil then
      co.max_bytes = 0xFFFFFFFFFFFFFFFFULL
    else
      co.max_bytes = tonumber(opts.max_bytes) or 0
    end
    co.total_bytes = tonumber(opts.total_bytes) or 0
    co.show_ascii = opts.show_ascii == false and 0 or 1
    co.show_offsets = opts.show_offsets == false and 0 or 1
    local res = lib.db_hex_dump(text, #text, co)
    if res == nil then
      return nil
    end
    local lines = {}
    for i = 0, tonumber(res.lines_len) - 1 do
      local s = res.lines[i]
      lines[i + 1] = s.len > 0 and ffi.string(s.ptr, s.len) or ""
    end
    local out = {
      lines = lines,
      text = res.text_len > 0 and ffi.string(res.text_ptr, res.text_len) or "",
      total_bytes = tonumber(res.total_bytes),
      visible_bytes = tonumber(res.visible_bytes),
      truncated = res.truncated ~= 0,
    }
    if opts.show_offsets ~= false then
      local nums = {}
      for i = 0, tonumber(res.display_numbers_len) - 1 do
        local s = res.display_numbers[i]
        nums[i + 1] = s.len > 0 and ffi.string(s.ptr, s.len) or ""
      end
      out.display_numbers = nums
      out.display_number_width = tonumber(res.display_number_width)
    end
    lib.db_hex_dump_free(res)
    return out
  end

  return api
end

return M
