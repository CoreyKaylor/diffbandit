-- Cross-verifies 100% parity between diffbandit.nvim's pure-Lua engine and
-- the Rust `libdiffbandit_ffi` shared library loaded via LuaJIT FFI.
--
-- Run with:
--   DIFFBANDIT_NVIM_REPO=/path/to/diffbandit.nvim nvim -l tools/verify_lua_parity.lua

local script_dir = debug.getinfo(1, "S").source:sub(2):match("^(.*)/[^/]+$") or "."
local RUST_REPO = vim.env.DIFFBANDIT_RUST_REPO or vim.fn.fnamemodify(script_dir .. "/..", ":p"):gsub("/$", "")
local NVIM_REPO = vim.env.DIFFBANDIT_NVIM_REPO or (vim.fn.fnamemodify(RUST_REPO .. "/../diffbandit.nvim", ":p"):gsub("/$", ""))

local ext = vim.fn.has("mac") == 1 and "dylib" or (vim.fn.has("win32") == 1 and "dll" or "so")
local prefix = vim.fn.has("win32") == 1 and "" or "lib"

package.path = NVIM_REPO .. "/lua/?.lua;" .. NVIM_REPO .. "/lua/?/init.lua;"
  .. RUST_REPO .. "/bindings/lua/?.lua;" .. package.path

local lua_diff = require("diffbandit.diff")
local lua_smart_align = require("diffbandit.diff.smart_align")
local lua_simple = require("diffbandit.merge.simple_resolve")
local lua_text = require("diffbandit.util.text")
local lua_raster = require("diffbandit.kitty.raster")
local lua_color = require("diffbandit.kitty.color")
local rust_ffi = require("diffbandit_ffi").load(
  RUST_REPO .. "/target/release/" .. prefix .. "diffbandit_ffi." .. ext
)

local function deep_eq(a, b, path)
  if type(a) ~= type(b) then
    return false, string.format("%s: type %s ~= %s (%s vs %s)", path, type(a), type(b), vim.inspect(a), vim.inspect(b))
  end
  if type(a) ~= "table" then
    if a ~= b then
      return false, string.format("%s: %s ~= %s", path, vim.inspect(a), vim.inspect(b))
    end
    return true
  end
  for k, v in pairs(a) do
    local ok, err = deep_eq(v, b[k], path .. "." .. tostring(k))
    if not ok then
      return false, err
    end
  end
  for k, _ in pairs(b) do
    if a[k] == nil then
      return false, string.format("%s.%s: extra key in right (%s)", path, tostring(k), vim.inspect(b[k]))
    end
  end
  return true
end

local function read_file(path)
  local f = assert(io.open(path, "rb"))
  local data = f:read("*a")
  f:close()
  return data
end

local failures = 0
local checks = 0

local function check_pair(label, left_text, right_text, opts)
  checks = checks + 1
  local h_lua, err_lua = lua_diff.compute_hunks(left_text, right_text, opts)
  local h_rust, err_rust = rust_ffi.compute_hunks(left_text, right_text, opts)
  assert(err_lua == nil, label .. ": lua err " .. tostring(err_lua))
  assert(err_rust == nil, label .. ": rust err " .. tostring(err_rust))
  local ok, diff_err = deep_eq(h_lua, h_rust, label .. " [compute_hunks]")
  if not ok then
    failures = failures + 1
    print("FAIL " .. diff_err)
  end

  -- Also verify compute_hunks_from_lines and fast line-only compare_lines
  local ll, lf = lua_text.decode(left_text)
  local rl, rf = lua_text.decode(right_text)
  local cl_lua = lua_smart_align.compare_lines(ll, rl, opts)
  local cl_rust = rust_ffi.compare_lines(ll, rl, opts)
  checks = checks + 1
  local ok_cl, err_cl = deep_eq(cl_lua, cl_rust, label .. " [compare_lines]")
  if not ok_cl then
    failures = failures + 1
    print("FAIL " .. err_cl)
  end
  local eol = { left = lf.eol, right = rf.eol }
  local hl_lua = lua_diff.compute_hunks_from_lines(ll, rl, opts, eol)
  local hl_rust = rust_ffi.compute_hunks_from_lines(ll, rl, opts, eol)
  checks = checks + 1
  local ok2, err2 = deep_eq(hl_lua, hl_rust, label .. " [compute_hunks_from_lines]")
  if not ok2 then
    failures = failures + 1
    print("FAIL " .. err2)
  end

  -- Verify changed_spans on paired lines of change hunks
  for _, h in ipairs(h_lua) do
    if h.type == "change" then
      local n = math.min(h.left.count, h.right.count)
      for k = 0, n - 1 do
        local l1 = ll[h.left.start + k] or ""
        local l2 = rl[h.right.start + k] or ""
        checks = checks + 1
        local cs_lua = lua_diff.changed_spans(l1, l2)
        local cs_rust = rust_ffi.changed_spans(l1, l2)
        local ok3, err3 = deep_eq(cs_lua, cs_rust, label .. " [changed_spans]")
        if not ok3 then
          failures = failures + 1
          print("FAIL " .. err3)
          break
        end
      end
    end
  end
end

-- 1. All fixture pairs in diffbandit.nvim/tests/files/
local fixtures_dir = NVIM_REPO .. "/tests/files"
local files = vim.fn.readdir(fixtures_dir)
table.sort(files)
local pairs_tested = 0
for _, name in ipairs(files) do
  local suffix = name:match("^left_(.+)$")
  if suffix and not suffix:match("%.bin$") then
    local right_name = "right_" .. suffix
    local right_path = fixtures_dir .. "/" .. right_name
    if vim.fn.filereadable(right_path) == 1 then
      local lt = read_file(fixtures_dir .. "/" .. name)
      local rt = read_file(right_path)
      check_pair(suffix .. " (default)", lt, rt, { ignore_whitespace = false })
      check_pair(suffix .. " (iw)", lt, rt, { ignore_whitespace = true })
      pairs_tested = pairs_tested + 1
    end
  end
end
-- file1.txt vs file2.txt
check_pair("file1 vs file2 (default)", read_file(fixtures_dir .. "/file1.txt"), read_file(fixtures_dir .. "/file2.txt"), { ignore_whitespace = false })
check_pair("file1 vs file2 (iw)", read_file(fixtures_dir .. "/file1.txt"), read_file(fixtures_dir .. "/file2.txt"), { ignore_whitespace = true })
pairs_tested = pairs_tested + 1

-- 2. Edge cases: empty, no-eol, CRLF, mixed endings, BOM, CJK/UTF-8
local edges = {
  { "empty-empty", "", "" },
  { "empty-add", "", "a\nb\n" },
  { "del-empty", "a\nb\n", "" },
  { "no-eol-right", "a\nb\n", "a\nb" },
  { "no-eol-left", "a\nb", "a\nb\n" },
  { "crlf-vs-lf", "a\r\nb\r\nc\r\n", "a\nB\nc\n" },
  { "mixed-eol", "a\r\nb\nc\r\n", "a\nb\r\nc\n" },
  { "bom", "\239\187\191hello\nworld\n", "hello\nworld!\n" },
  { "cjk", "こんにちは世界\nテスト行\n", "こんにちは日本\nテスト行2\n" },
  { "thai", "สวัสดีโลก\n", "สวัสดีครับ\n" },
}
for _, e in ipairs(edges) do
  check_pair(e[1] .. " (default)", e[2], e[3], { ignore_whitespace = false })
  check_pair(e[1] .. " (iw)", e[2], e[3], { ignore_whitespace = true })
end

-- 3. Large real-file diff parity + benchmark (diffbandit's own Lua source files!)
local big1 = read_file(NVIM_REPO .. "/lua/diffbandit/diff/word_diff.lua")
local big2 = read_file(NVIM_REPO .. "/lua/diffbandit/diff/smart_align.lua")
check_pair("word_diff vs smart_align (default)", big1, big2, { ignore_whitespace = false })
check_pair("word_diff vs smart_align (iw)", big1, big2, { ignore_whitespace = true })

-- 4. Simple merge resolve parity
local merge_cases = {
  { "", "", "" },
  { "x x x", "x Y x", "x x x" },
  { "x x", "x x", "x Y x" },
  { "x X x", "x x", "x X x" },
  { "x x x", "x Y x", "x Y x" },
  { "x x x", "x Y x x", "x x Z x" },
  { "x", "x Y", "Z x" },
  { "x x", "x", "Z x x" },
  { "x x x", "x Y x", "x Z x" },
  { "x x", "x Y x", "x Z x" },
  { "version: 1.0.0", "version: 2.0.0", "version: 1.0.4" },
  { "i\n", "i", "\ni" },
  { "Y X Y", "Y C\nX\nC Y", "Y \nX\n Y" },
  { "foo(a, b)", "foo(a, b, c)", "bar(a, b)" },
}
for idx, c in ipairs(merge_cases) do
  for _, iw in ipairs({ true, false }) do
    checks = checks + 1
    local r_lua = lua_simple.resolve_text(c[2], c[1], c[3], { ignore_whitespace = iw })
    local r_rust = rust_ffi.resolve_text(c[2], c[1], c[3], { ignore_whitespace = iw })
    if r_lua ~= r_rust then
      failures = failures + 1
      print(string.format("FAIL merge case %d (iw=%s): lua=%s rust=%s", idx, tostring(iw), vim.inspect(r_lua), vim.inspect(r_rust)))
    end
  end
end

-- 5. Graphics parity: Display P3 conversion & byte-for-byte AA bezier RGBA pixels
for r = 0, 255, 85 do
  for g = 0, 255, 85 do
    for b = 0, 255, 85 do
      checks = checks + 1
      local p_lua = lua_color.srgb_to_display_p3({ r, g, b })
      local p_rust = rust_ffi.srgb_to_display_p3({ r, g, b })
      if p_lua[1] ~= p_rust[1] or p_lua[2] ~= p_rust[2] or p_lua[3] ~= p_rust[3] then
        failures = failures + 1
        print(string.format("FAIL p3(%d,%d,%d): lua={%d,%d,%d} rust={%d,%d,%d}",
          r, g, b, p_lua[1], p_lua[2], p_lua[3], p_rust[1], p_rust[2], p_rust[3]))
      end
    end
  end
end

local gfx_palette = {
  add = { fill = { 45, 74, 62 }, border = { 166, 227, 161 } },
  delete = { fill = { 76, 44, 56 }, border = { 243, 139, 168 } },
  change = { fill = { 42, 59, 87 }, border = { 137, 180, 250 } },
}
local gfx_ribbons = {
  { kind = "add", chunk = 1, active = false, lt = 2, lb = 2, rt = 1, rb = 5 },
  { kind = "delete", chunk = 2, active = false, lt = 6, lb = 10, rt = 8, rb = 8 },
  { kind = "change", chunk = 3, active = true, lt = 11, lb = 15, rt = 9, rb = 16 },
  { kind = "change", chunk = 4, active = false, lt = -2, lb = 1, rt = 0, rb = 3 },
}
local gfx_spec = {
  cols = 5,
  rows = 24,
  cell_w = 18,
  cell_h = 36,
  curve_w = 52,
  palette = gfx_palette,
}
checks = checks + 1
local px_lua, wl, hl = lua_raster.render(gfx_ribbons, gfx_spec)
local px_rust, wr, hr = rust_ffi.render_ribbons_rgba(gfx_ribbons, gfx_spec)
if wl ~= wr or hl ~= hr or px_lua ~= px_rust then
  failures = failures + 1
  local first_diff = -1
  for idx = 1, math.min(#px_lua, #px_rust) do
    if px_lua:byte(idx) ~= px_rust:byte(idx) then
      first_diff = idx
      break
    end
  end
  print(string.format("FAIL raster RGBA parity: dim=%dx%d vs %dx%d len=%d vs %d first_diff=%d",
    wl, hl, wr, hr, #px_lua, #px_rust, first_diff))
end

-- Verify pure-Rust zlib decompresses cleanly back to exact RGBA pixels using system zlib!
local ok_zlib, ffi_zlib = pcall(function()
  local f = require("ffi")
  f.cdef([[
    int uncompress(unsigned char *dest, unsigned long *destLen, const unsigned char *source, unsigned long sourceLen);
  ]])
  return f.load("z")
end)
if ok_zlib then
  checks = checks + 1
  local zbytes = rust_ffi.zlib_compress(px_rust)
  local f = require("ffi")
  local dst = f.new("unsigned char[?]", #px_rust)
  local dlen = f.new("unsigned long[1]", #px_rust)
  local rc = ffi_zlib.uncompress(dst, dlen, zbytes, #zbytes)
  if rc ~= 0 or tonumber(dlen[0]) ~= #px_rust or f.string(dst, #px_rust) ~= px_rust then
    failures = failures + 1
    print(string.format("FAIL zlib decompress: rc=%d len=%d expected=%d", rc, tonumber(dlen[0]), #px_rust))
  else
    print(string.format("Zlib RGBA compression: %d -> %d bytes (%.1fx ratio, verified by libz)",
      #px_rust, #zbytes, #px_rust / #zbytes))
  end
end

-- 6. Quick speed comparison on real files + rasterizer
local iters = 30
local t0 = vim.uv.hrtime()
for _ = 1, iters do
  lua_diff.compute_hunks(big1, big2, { ignore_whitespace = false })
end
local lua_ms = (vim.uv.hrtime() - t0) / 1e6

local t1 = vim.uv.hrtime()
for _ = 1, iters do
  rust_ffi.compute_hunks(big1, big2, { ignore_whitespace = false })
end
local rust_ms = (vim.uv.hrtime() - t1) / 1e6

local r_iters = 50
local rt0 = vim.uv.hrtime()
for _ = 1, r_iters do
  lua_raster.render(gfx_ribbons, gfx_spec)
end
local r_lua_ms = (vim.uv.hrtime() - rt0) / 1e6

local rt1 = vim.uv.hrtime()
for _ = 1, r_iters do
  rust_ffi.render_ribbons_rgba(gfx_ribbons, gfx_spec)
end
local r_rust_ms = (vim.uv.hrtime() - rt1) / 1e6

print(string.format("Fixture pairs: %d | Total parity checks: %d | Failures: %d", pairs_tested, checks, failures))
print(string.format("Diff benchmark (%dx word_diff.lua vs smart_align.lua): Lua=%.2fms  Rust-FFI=%.2fms  Speedup=%.1fx",
  iters, lua_ms, rust_ms, lua_ms / rust_ms))
print(string.format("Raster benchmark (%dx 90x864px 4 ribbons): Lua=%.2fms  Rust-FFI=%.2fms  Speedup=%.1fx",
  r_iters, r_lua_ms, r_rust_ms, r_lua_ms / r_rust_ms))

if failures > 0 then
  os.exit(1)
end
