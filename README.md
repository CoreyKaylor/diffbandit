# diffbandit

Native Rust core engine, C/FFI bindings, and upcoming standalone terminal VCS & diff workbench for DiffBandit.

## Workspace Crates

- **`diffbandit-diff`** — Zero-dependency pure Rust port of JetBrains IntelliJ IDEA's diff and 3-way simple conflict resolution engine (`com.intellij.util.diff`, Apache-2.0):
  - Bidirectional Myers LCS with unique-element pre-discard (`Reindexer` + `MyersLCS`)
  - Smart line alignment (`ByLineRt`: whitespace-agnostic primary matching skipping unimportant lines, `LineChunkOptimizer` boundary sliding, exact second-step realignment, and whitespace-ignoring policy)
  - Word-level diffing and sub-block splitting (`ByWordRt`: tokenization with continuous-script support, `WordChunkOptimizer`, `LineFragmentSplitter`, punctuation delimiter adjustment, intra-line emphasis spans)
  - 3-way merge region model & IntelliJ-style simple conflict auto-resolution (`MergeResolveUtil.tryResolve`)
- **`diffbandit-gfx`** — Zero-dependency pure Rust graphics & terminal protocol crate:
  - IntelliJ cubic bezier ribbon geometry (`CTRL_PROXIMITY_X = 0.3`) and 4x-subsampled anti-aliased RGBA rasterizer
  - Pixel-resolution overview minimap rasterizer (semantic hunk bands, active halo, translucent viewport thumb, cursor indicator, mouse hit-testing)
  - Ghostty macOS sRGB → Display P3 colorspace conversion
  - Pure-Rust RFC 1950/1951 zlib compressor & PNG encoder
  - Kitty Graphics Protocol encoder (`U+10EEEE` Unicode placeholders, 297 row/col diacritics, chunked direct & temp-file transmission, tmux DCS passthrough, DEC 2026 synchronized output)
- **`diffbandit-vcs`** — Unified Git and Jujutsu (`jj`) backend (status, working-tree/staged/compare/range/commit diffs, commit log, file & hunk staging, discard, commit/amend).
- **`diffbandit-tui`** — Standalone interactive `diffbandit` TUI binary (sidebar Files/Log panels, IntelliJ scroll-locked side-by-side diff, live Kitty bezier ribbons & clickable pixel-resolution minimaps, mouse support, commit modal, `$EDITOR` & `diffbandit.nvim` handoff).
- **`diffbandit-ffi`** — C ABI shared/static library (`libdiffbandit_ffi`) enabling LuaJIT FFI consumption by [`diffbandit.nvim`](https://github.com/CoreyKaylor/diffbandit.nvim) and other languages.

## Build, Test & Run

```sh
cargo test
cargo build --release

# Run the standalone interactive TUI inside any Git or Jujutsu repo:
./target/release/diffbandit
./target/release/diffbandit log
./target/release/diffbandit show HEAD
./target/release/diffbandit diff left.rs right.rs

# Live Kitty Graphics visual demo (Ghostty, Kitty, or tmux with allow-passthrough):
cargo run --release -p diffbandit-gfx --example showcase
```

## License

Licensed under the Apache License, Version 2.0. See [LICENSE](LICENSE).
