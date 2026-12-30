# Progress

- Initialized 2026-12-30 via `new-app.mjs` (`rust-native`, platforms: `macos, windows`).
- 2026-12-30: Implemented full `kosh-core` (`fsys`, `names`, `sha256`, `ops` honoring ALL F1–F18 rules, `sort`, `tabs`, `crumbs`, `search`, `settings`, `journal`, `drives`, `text` EN+HI matched against `lang/hindi-terms.json`), `kosh-platform` (macOS live with `F_NOCACHE` + `SF_DATALESS` + `(dev, ino)` + `0o200` owner-write cleanup; Windows compile-checked skeleton with `FILE_FLAG_NO_BUFFERING`, `GetFileInformationByHandle`, `RemoveDirectoryW` junctions, `\\?\` extended paths), `kosh-shell` (GPUI-free stdin-pipe helper with `FOFX_RECYCLEONDELETE | FOF_ALLOWUNDO | FOF_NO_UI`), and `lang/en.json` + `lang/hi.json`.
- 2026-12-30: Verified `cargo test --workspace` (35/35 pass), `cargo clippy --workspace --all-targets -- -D warnings` (clean), and `cargo check --workspace --all-targets --target x86_64-pc-windows-msvc` (clean).
- Next: Step 4 — `kosh-explorer` GPUI window with approved ledger look + Neon's 3 polish items (growing sizes & `+` footer sum, right-pane bottom scroll padding under progress pill in split view, inline `This folder / Everywhere` search toggle).
