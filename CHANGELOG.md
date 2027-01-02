# Changelog

All notable changes to Kosh Explorer will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.2] - 2027-01-02

### Fixed
- **Updater retry after rollback (`KE-013`):** Switch `updates::install` to `ks_utility::app_update::install::install_retrying` (which wraps `install_before_swap`) with `retry_failed = true` so explicit user retries after a rolled-back macOS update clear `failed-update.json` and proceed instead of being refused.
- **Duplicate targets in one job (`KE-012`, Spec 113 X1, Spec 118 S1/S2):** Track post-write file/link identities (`Meta.id`, with canonicalized `(parent, name)` fallback where no file ID is available) and whole-moved folder identities (`O(depth)` ancestor check, zero tree walk) on the job context so duplicate sources — including under "Replace, apply to all", single Replace, case-only differences, NFC/NFD `é`, colliding files or symlinks inside merged folders, and same-volume moves of same-named folders — automatically keep both instead of overwriting the output just written by the same job. Folders continue to merge, pre-existing destination files still prompt, `"Skip all"` continues to skip, `ops::Report::renamed` lists every renamed file, and the status notice reports renamed and skipped counts in English and Hindi.
- **Wave 8 & Wave 10 safety/correctness fixes included since `v0.1.1`:** Selection/cursor remap across size sorts (`KE-003`), guarded file-list shortcuts (`KE-004`), exFAT/FAT32 `rename_new` fallback (`KE-005`), case-only rename distinct-target guard and batch-rename recovery manifest (`KE-006`), `ShellExecuteW` open/terminal without `cmd /C start` (`KE-007`), real-fault journal callers (`KE-008`), Quick-Open root indexing and bounded fallback (`KE-009`), async generation guards (`KE-010`), and cumulative copy/hash progress ticks (`KE-011`).

### Changed
- **Own-computer release builds (`D121`):** Added `release-build.json` and wired `.github/workflows/release.yml` to build macOS and Windows release packages on our own M5 Mac and `Sumit-PC` (`KS_BUILD_PLACE=own`), with zero Windows compile jobs on GitHub and `own-release-publish.yml` handling draft verification, signature, and publish.

## [0.1.1] - 2027-01-01

### Fixed
- Windows MSI now installs the main GUI binary as `Kosh Explorer.exe` (alongside `kosh-shell.exe`) so installers and verifiers launch the desktop window rather than the stdin Recycle Bin helper.

## [0.1.0] - 2027-01-01

### Added
- **Kosh Kagaz offline receipt/PDF indexer:** indexes receipts and PDFs completely offline with fast search and CSV export.
- **Optional read-only Tailscale peer picker:** browse and pick Tailscale peers when Tailscale is connected (read-only and off by default).
- **GPUI ledger window (`kosh-explorer`):** dual-pane view (`F3`/`F5`/`F6`), tabs (`Cmd/Ctrl+T`, `Cmd/Ctrl+W`, `Ctrl+Tab`), List and Column views, virtualized rows tested for 100k items, custom vector icons, Light/Dark themes, and full EN/HI UI strings with Devanagari-safe line heights.
- **Safety-first file engine (`kosh-core`):** `#![forbid(unsafe_code)]` engine honoring all F1–F18 rules, atomic temp writes, SHA-256 cross-drive verification via `ks-utility`, bidi display safety, conflict/read-only/permanent-delete modals defaulting to the safe button, and a fixed-code-only failure journal (zero paths/names, 15-day / 5 MB cap).
- **Platform layer (`kosh-platform`) and Windows helper (`kosh-shell`):** macOS APFS `clonefile(2)` (`CLONE_NOFOLLOW`) zero-copy fast path with `EPERM`/`EXDEV`/`EINVAL`/`ENOTSUP`/`ENOSYS` streaming fallback, `F_NOCACHE`, `SF_DATALESS`, `(dev, ino)` identity, Trash helper, Windows extended `\\?\` paths and hidden-console Recycle Bin helper.
- **Indexed search and `O(1)` folder sizes:** `FileIndexFinder` backed by `ks-file-index` (`ks-core` v0.42.1) for `<5 ms` global search and instant folder size bars, with safe `WalkFinder` fallback and growing `~size…` / `+` footer totals.
- **Quick-open, `Space` quick preview, batch rename, and handoffs:** `Cmd/Ctrl+P` palette, zero-subprocess preview pane (text up to 64 KB, images with dimensions, top 20 `.zip` entries, pure-Rust media metadata), atomic two-phase batch rename with in-memory undo, and installed-only KS-Suite context menu handoffs (Karya Code, Agni Forge, JaiPlayer, Potli Zip, terminal).
- **Manual update check:** Settings › "Check for updates" asks for a newer signed release on demand and shows the answer inline (checking, up to date, newer version available, could not check, DEV build), with a "Download and install" action that verifies the suite signature and SHA-256 before installing. English and Hindi.
- **Packaging:** macOS `.app` + `.dmg` and Windows per-user `.msi` packaging, version and release-notes scripts, and suite-certificate Mac signing scripts used by `.github/workflows/release.yml`.
- **Documentation and CI:** bilingual `README.md` / `README.hi.md`, `CHANGELOG.md`, flat dot-key `lang/{en,hi}.json` catalogs, and `.github/workflows/ci.yml` with SHA-pinned actions and required `ci-pass` gate.

### Fixed
- Real-FS safety, metadata, Trash/Recycle Bin, directory symlink, folder-size sort, and drive-size accuracy fixes across macOS and Windows.
- Windows helper console flash suppression, `GetShortPathNameW` fallback on `SHCreateItemFromParsingName` failure, write-access open before `sync_all` in Windows tests, and `cfg(unix)` gating for Unix permission tests.
- Restored `codegen-units = 16` in release profile and added `EINVAL`/`EPERM` fallback for `clonefile(2)`.
- Corrected Hindi `diskFull` wording and aligned Hindi labels with everyday KS-Suite wording.

### Changed
- Bumped `ks-utility` and `ks-file-index` workspace dependencies to `ks-core` `v0.42.1`.
