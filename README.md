# Kosh Explorer

[हिन्दी गाइड (Hindi Guide)](README.hi.md)

Kosh Explorer is a fast, calm, ledger-styled file manager for macOS and Windows built in Rust with [GPUI](https://www.gpui.rs/). It is part of [KS Labs](https://github.com/kslabs-apps). It is free, offline-first, and ships with **zero telemetry, zero ads, zero analytics, zero external CDNs, and no account**.

## Key features

- **Dual-pane and tabs:** open tabs (`Cmd/Ctrl+T`, `Cmd/Ctrl+W`, `Ctrl+Tab`), split the window (`F3`), switch panes (`F6`), copy to the opposite pane (`F5`), and toggle between List (`Cmd/Ctrl+1`) and Column (`Cmd/Ctrl+2`) views.
- **Global search (`<5 ms` indexed):** powered by `ks-file-index` when `KOSH_INDEX_DIR` is configured, with inline **This folder** (`Cmd/Ctrl+F`) / **Everywhere** (`Cmd/Ctrl+Shift+F`) scope toggle and a quick-open palette (`Cmd/Ctrl+P`). Falls back safely to a filesystem walk without following links or hydrating cloud-only files.
- **`O(1)` folder size bars:** reads instant folder totals from the index when available; otherwise streams background folder counts with growing `~size…` values and a `+` footer sum until complete.
- **APFS zero-copy clone (macOS):** same-volume copies use `clonefile(2)` with `CLONE_NOFOLLOW` for instant, zero-extra-byte clones, automatically falling back to streaming copy on `EPERM`, `EXDEV`, `EINVAL`, `ENOTSUP`, or `ENOSYS`.
- **`Space` quick preview:** zero-subprocess, zero-FFmpeg preview pane showing UTF-8 text/code (first 64 KB), native images with pixel dimensions (PNG/GIF/BMP/JPEG), top 20 entries in `.zip` archives, and pure-Rust media metadata via `ks-utility`. Never opens cloud-only placeholders.
- **Batch rename with undo:** find/replace, prefix/suffix, and optional numbered counter (`01…N`). Checks F15 filename rules, detects intra-batch duplicates and collisions, executes atomically in two phases (safe for cycles and case-only renames), and rolls back on failure. Reversible undo (`Cmd/Ctrl+Z`) stays strictly in memory and is never written to disk.
- **KS-Suite handoffs:** context menu surfaces only the KS Labs apps installed on your machine (**Karya Code**, **Agni Forge**, **JaiPlayer**, **Potli Zip**), plus **Open terminal here**.
- **English and Hindi, Light and Dark:** follows your system or switches in Settings (`Cmd/Ctrl+,`), with Hindi line heights tuned for clean Devanagari legibility.
- **Virtualized rendering:** draws only the visible rows, keeping 100,000-entry folders smooth and responsive.

## Privacy and safety rules (F1–F18)

Kosh Explorer stores no paths, file names, or free text in logs. Its optional failure journal (toggleable in Settings) accepts only fixed event codes, prunes entries older than 15 days, and caps total size at 5 MB.

| Rule | Guarantee |
|---|---|
| **F1** | Short fixed temp file name (28 chars) flushed with `sync_all` before atomic rename. |
| **F2** | Cross-drive move verifies SHA-256 hash and bypasses OS cache where supported; source stays intact on mismatch, change, or non-empty folder. |
| **F3** | Cancelling removes incomplete temp files and keeps already completed files. |
| **F4** | Component-based path check blocks copying or moving a folder into itself (never misled by name prefixes like `Work` vs `Work2`). |
| **F5** | OS file identity `(dev, ino)` / canonical parent+name prevents self-overwrite through hardlinks or symlinks. |
| **F6** | Two-step temp rename handles case-only renames (`Readme` → `README`) on FAT32/exFAT. |
| **F7** | Never follows symlinks, junctions, or mount points while sizing/searching; skips `AppExecLink` and unknown reparse points; never dereferences on Windows error `1314`. |
| **F8** | Failed replace leaves the existing destination file untouched. |
| **F9** | Copying or moving a folder onto an existing folder merges contents cleanly. |
| **F10** | Free-space pre-flight check before copying and clean halt on mid-copy disk-full. |
| **F11** | Sends deletes to Trash / Recycle Bin where available; drives without a bin prompt before permanent deletion (defaulting to **Cancel**). |
| **F12** | Permanent delete (`Shift+Delete` / `Shift+Backspace`) always prompts with count and first item name (defaulting to **Cancel**). |
| **F13** | Locked or in-use files are skipped while remaining items continue. |
| **F14** | Replacing or permanently deleting a read-only file always asks explicitly — **Do the same for all others** never bypasses it. |
| **F15** | Invalid or reserved filenames are rejected before touching disk. |
| **F16** | Cloud-only placeholders (iCloud `SF_DATALESS`, OneDrive cloud files) are never hydrated or opened without explicit confirmation. |
| **F17** | Bidi override characters render visibly as `[U+XXXX]`, real file extensions stay clear, and Windows extended `\\?\` paths (>260 chars) are supported. |
| **F18** | Folder watch handles are released cleanly on drive `QueryRemove`. |

## Keyboard shortcuts

`Cmd` on macOS is `Ctrl` on Windows.

| Key | Action |
|---|---|
| `Cmd/Ctrl+T` / `Cmd/Ctrl+W` / `Ctrl+Tab` | New tab / Close tab / Next tab |
| `F3` / `F6` / `F5` | Toggle split view / Switch pane / Copy to other pane |
| `Cmd/Ctrl+1` / `Cmd/Ctrl+2` | List view / Column view |
| `Cmd/Ctrl+F` / `Cmd/Ctrl+Shift+F` | Search this folder / Search everywhere |
| `Cmd/Ctrl+P` | Quick open palette |
| `Space` | Toggle quick preview |
| `F2` / `Cmd/Ctrl+Z` | Rename selected / Undo last batch rename |
| `Cmd/Ctrl+L` | Edit folder path |
| `Alt+Left` / `Alt+Right` / `Alt+Up` / `Backspace` | Back / Forward / Up |
| `Delete` (`Cmd+Backspace`) / `Shift+Delete` | Trash / Permanent delete (with confirmation) |
| `Cmd/Ctrl+,` / `Esc` | Toggle Settings / Dismiss overlay |

## Platforms

- **macOS:** Apple silicon (`arm64`), macOS 13 or later.
- **Windows:** x64, Windows 10 (1903) or later, with a separate `kosh-shell` helper process for Recycle Bin operations.

## Workspace layout

- `crates/kosh-core/` — file operations (F1–F18), batch rename, sorting, tabs, search, settings, privacy journal, EN/HI strings (`#![forbid(unsafe_code)]`, zero window code).
- `crates/kosh-platform/` — OS layer (APFS `clonefile`, `F_NOCACHE`, `SF_DATALESS`, `FileIndexFinder`, Windows platform layer).
- `crates/kosh-shell/` — isolated Windows Recycle Bin helper (no GPUI dependency).
- `crates/kosh-explorer/` — GPUI ledger window, icons, quick preview, strings, and UI tests.
- `lang/` — flat dot-key `en.json` and `hi.json` message catalogs.

## Build and test

Requires [Rust](https://rustup.rs) (edition 2024). On Windows, install the Visual Studio Build Tools with the Windows SDK.

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo check --workspace --target x86_64-pc-windows-msvc  # cross-check from macOS
cargo run --release                                      # launch Kosh Explorer
```

Inside the KS-Suite monorepo, wrap `cargo` commands with `../KS-Suite/scripts/quiet-build.sh`.

## Pre-release status (`v0.1.0`)

`ks-utility` signed in-app updater integration is planned before production auto-updates ship; `suite-check.mjs` currently reports the missing updater as an expected pre-release item.
