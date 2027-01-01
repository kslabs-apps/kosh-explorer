# Kosh Explorer (`ks-explorer`)

A very fast file manager for Windows and macOS (`com.ks.koshexplorer`, class A, `rust-native`), built on `gpui`. Command: `kosh`.
Read `specs/index.md` first. The plan is page 69 in `ks-suite-private/neon-specs/`.

## Where things are
- `crates/kosh-explorer/src/`: the `gpui` window (`dev` feature for DEV builds). It never waits for a disk.
- `crates/kosh-core/`: file operations, order, tabs, search words, settings, journal, texts. No window and `#![forbid(unsafe_code)]`.
- `crates/kosh-platform/`: the only crate with system calls. Every `unsafe` block says why it is right.
- `crates/kosh-shell/`: a program of its own on Windows for everything that loads other makers' DLLs.
- `lang/`, `desktop/`, `scripts/` (`licences.mjs`, `set-version.mjs`, `release-notes.mjs`, `make-icons.sh`), `specs/`.
- `ks-core`: `ks-utility` and `ks-file-index` pinned at `v0.42.1`.

## Commands (always through `../KS-Suite/scripts/quiet-build.sh`)
- `cargo test --workspace` · `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo check --workspace --target x86_64-pc-windows-msvc` (works on the Mac, nothing is linked)

## Rules broken most often
1. **Limits first (D118):** start under 150 ms, 10,000 files under 16 ms. A feature that breaks one is left out.
2. **File operations:** the rules F1 to F15 of page 69. Change one only with its test.
3. **Never the owner's files:** a test works only inside a folder named `aiDevTest`, and with the DEV identity.
4. No path or file name in the journal or in a log. Every text in English and Hindi.
