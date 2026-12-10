-- LuaJIT FFI binding for `libdiffbandit_ffi` (ABI version 1).
-- Exposes the exact same table shapes as `diffbandit.diff` and
-- `diffbandit.merge.simple_resolve.resolve_text`.

local ffi = require("ffi")

ffi.cdef([[
typedef struct {
    const uint8_t *ptr;
    size_t len;
} DbSlice;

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
  assert(abi == 1, "unsupported diffbandit_ffi ABI version: " .. tostring(abi))

  local api = { abi_version = abi }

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

  return api
end

return M
