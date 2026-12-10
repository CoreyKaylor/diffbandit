# diffbandit

Native Rust core engine, C/FFI bindings, and upcoming standalone terminal VCS & diff workbench for DiffBandit.

## Workspace Crates

- **`diffbandit-diff`** — Zero-dependency pure Rust port of JetBrains IntelliJ IDEA's diff and 3-way simple conflict resolution engine (`com.intellij.util.diff`, Apache-2.0):
  - Bidirectional Myers LCS with unique-element pre-discard (`Reindexer` + `MyersLCS`)
  - Smart line alignment (`ByLineRt`: whitespace-agnostic primary matching skipping unimportant lines, `LineChunkOptimizer` boundary sliding, exact second-step realignment, and whitespace-ignoring policy)
  - Word-level diffing and sub-block splitting (`ByWordRt`: tokenization with continuous-script support, `WordChunkOptimizer`, `LineFragmentSplitter`, punctuation delimiter adjustment, intra-line emphasis spans)
  - 3-way merge region model & IntelliJ-style simple conflict auto-resolution (`MergeResolveUtil.tryResolve`)
- **`diffbandit-ffi`** — C ABI shared/static library (`libdiffbandit_ffi`) enabling LuaJIT FFI consumption by [`diffbandit.nvim`](https://github.com/CoreyKaylor/diffbandit.nvim) and other languages.

## Build & Test

```sh
cargo test
```

## License

Licensed under the Apache License, Version 2.0. See [LICENSE](LICENSE).
