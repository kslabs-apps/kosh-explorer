# Kosh Explorer v0.1.0 — Day-1 Listing Plan

Do **not** apply these edits until `v0.1.0` is actually released on `kslabs-apps/kosh-explorer` (Day-1 listing rule in `KS-Suite/AGENTS.md`). After publishing `v0.1.0`, apply the patches below in the root `KS-Suite` and sibling `ks-suite-private` repositories, then run `node scripts/architecture.mjs check`.

---

## 1. `KS-Suite/suite-registry.json`

Add this entry to the `"apps"` array (after `"ks-code"`):

```diff
     {
       "id": "ks-code",
       "name": "Karya Code",
       "repo": "kslabs-apps/karya-code",
       "kind": "rust-native",
       "state": "active",
       "class": "A",
       "group": "desktop",
       "platforms": ["macos", "windows"],
       "issuePrefix": "CD"
     },
+    {
+      "id": "kosh-explorer",
+      "name": "Kosh Explorer",
+      "repo": "kslabs-apps/kosh-explorer",
+      "kind": "rust-native",
+      "state": "active",
+      "class": "A",
+      "group": "desktop",
+      "platforms": ["macos", "windows"],
+      "issuePrefix": "KE"
+    },
     {
       "id": "ks-ludo",
```

---

## 2. `KS-Suite/site/apps.json`

Add this entry to the `"apps"` array under group `"devtools"` (after `"karya-code"`). Replace `<DATE>`, `<MAC_SIZE>`, and `<WIN_SIZE>` with the exact values from the published `v0.1.0` GitHub release (or let `pages.yml` populate `builds` and `history` automatically once the entry exists):

```json
    {
      "id": "kosh-explorer",
      "name": "Kosh Explorer",
      "group": "devtools",
      "icon": "box",
      "platforms": [
        "macos",
        "windows"
      ],
      "stack": "Rust · gpui",
      "tagline": {
        "en": "Fast, calm, offline-first file manager for macOS and Windows with tabs, split panes, instant search, preview pane, and batch rename.",
        "hi": "macOS और Windows के लिए तेज़, शांत और ऑफ़लाइन फ़ाइल मैनेजर — टैब, बंटे हुए पेन, तुरंत खोज, पूर्वावलोकन और एक साथ नाम बदलने की सुविधा के साथ।"
      },
      "repo": "kslabs-apps/kosh-explorer",
      "status": "released",
      "builds": {
        "macos": {
          "version": "0.1.0",
          "tag": "v0.1.0",
          "date": "<DATE>",
          "file": "kosh-explorer-v0.1.0-macos-arm64.dmg",
          "url": "https://github.com/kslabs-apps/kosh-explorer/releases/download/v0.1.0/kosh-explorer-v0.1.0-macos-arm64.dmg",
          "size": "<MAC_SIZE>",
          "notes": "https://github.com/kslabs-apps/kosh-explorer/releases/tag/v0.1.0",
          "sums": "https://github.com/kslabs-apps/kosh-explorer/releases/download/v0.1.0/SHA256SUMS"
        },
        "windows": {
          "version": "0.1.0",
          "tag": "v0.1.0",
          "date": "<DATE>",
          "file": "kosh-explorer-v0.1.0-windows-x64.msi",
          "url": "https://github.com/kslabs-apps/kosh-explorer/releases/download/v0.1.0/kosh-explorer-v0.1.0-windows-x64.msi",
          "size": "<WIN_SIZE>",
          "notes": "https://github.com/kslabs-apps/kosh-explorer/releases/tag/v0.1.0",
          "sums": "https://github.com/kslabs-apps/kosh-explorer/releases/download/v0.1.0/SHA256SUMS"
        }
      },
      "history": [
        {
          "version": "0.1.0",
          "tag": "v0.1.0",
          "date": "<DATE>",
          "notes": "https://github.com/kslabs-apps/kosh-explorer/releases/tag/v0.1.0",
          "sums": "https://github.com/kslabs-apps/kosh-explorer/releases/download/v0.1.0/SHA256SUMS",
          "platforms": [
            "macos",
            "windows"
          ]
        }
      ]
    }
```

---

## 3. `KS-Suite/README.md`

Add a row to the `### DevTools` table (after `Karya Code`):

```diff
 | **Karya Code** | Lightweight native AI code editor in Rust (zero Electron) where Claude, Gemini and open models, in the cloud or on your computer, share one thread. | macOS · Windows | [Repository](https://github.com/kslabs-apps/karya-code) · [Releases](https://github.com/kslabs-apps/karya-code/releases) |
+| **Kosh Explorer** | Fast, calm, offline-first native file manager in Rust with tabs, split panes, instant search, preview pane, and batch rename. | macOS · Windows | [Repository](https://github.com/kslabs-apps/kosh-explorer) · [Releases](https://github.com/kslabs-apps/kosh-explorer/releases) |
```

---

## 4. `ks-suite-private/apps/kosh-explorer/README.md` (new file)

Create via `node scripts/architecture.mjs save "add kosh-explorer private card" -- apps/kosh-explorer/README.md`:

```markdown
---
type: Reference
title: kosh-explorer (Kosh Explorer by KS Labs)
description: Architecture, status, target stack, security model, and release notes for kosh-explorer (pure Rust + gpui file manager).
tags: [architecture, app, kosh-explorer, rust, gpui]
---

# `kosh-explorer` (**Kosh Explorer** by KS Labs)

Calm, ledger-styled, fast native file manager for macOS and Windows built on pure Rust and `gpui`.

## Status

**released** (`v0.1.0`, fill date after tag publish).

## Architecture

- **Platforms:** macOS (`arm64`), Windows (`x64`) — `kind: "rust-native"`, bundle ID `com.ks.koshexplorer`, Class A.
- **Crates:** `kosh-core` (zero-dep file ops, sort, tabs, search, settings, journal, EN/HI texts), `kosh-platform` (`ks-file-index` integration + OS adapters), `kosh-shell` (isolated Windows Recycle Bin helper), `kosh-explorer` (`gpui` UI + `ks-utility` signed updater).
- **Security & Privacy:** 100% offline-first, zero telemetry, safe journal without paths, Ed25519-signed updates via `ks-utility::app_update` (`signed-update` + `curl-transport`).
- **Languages:** English and Hindi (`lang/en.json`, `lang/hi.json`, `ks-utility` glossary compliant).
```

---

## Pre-Tag Checklist (must be resolved before tagging `v0.1.0`)

1. **Packaging & version scripts** (not yet present in repo; referenced by `.github/workflows/release.yml`):
   - `desktop/mac/Info.plist`, `desktop/mac/make-app.sh`, `desktop/mac/make-dmg.sh`, `desktop/mac/icon.icns` (and `icon-dev.icns`)
   - `desktop/windows/installer.wxs`, `desktop/windows/make-msi.sh`, `desktop/windows/test-installer.sh`, `desktop/windows/icon.ico` (and `icon-dev.ico`)
   - `scripts/set-version.mjs`, `scripts/release-notes.mjs`
   - `scripts/mac/import-cert.sh`, `scripts/mac/sign-app.sh`, `scripts/mac/verify-signed.sh`, `scripts/mac/remove-keychain.sh`
2. **GitHub environment & secrets** (owner only):
   - Create GitHub environment `production` on `kslabs-apps/kosh-explorer`
   - `KS_UPDATE_KEY` (suite Ed25519 update signing private key)
   - `KS_MAC_CERT_P12_BASE64`, `KS_MAC_CERT_PASSWORD` (suite macOS self-signed code-signing cert)
   - `KS_SITE_DISPATCH_TOKEN` (org secret for `pages.yml` dispatch on release)
3. **`suite-check.mjs` `pin-check.mjs` rule for pure-Rust `gpui` apps**:
   - Currently `pin-check.mjs` requires a `package.json` + `package-lock.json` pinning `ks-utility` for any non-Kotlin app using `ks-utility`. Either add a minimal root `package.json` + `package-lock.json` pinning `ks-utility#v0.42.0` (like `karya-code`) or extend `pin-check.mjs` in `ks-core` for `kind: "rust-native"` apps without JS/TS.
4. **DEV vs prod settings directory**:
   - `crates/kosh-explorer/src/window.rs` (`settings_path()`) currently writes to `com.ks.koshexplorer.dev/settings.cfg` unconditionally; gate `.dev` on dev builds (`updates::is_dev_build(updates::VERSION)`) before cutting `v0.1.0`.
5. **Interactive updater UI actions**:
   - Settings now includes the `auto_check_updates` toggle and version display; wire manual "Check for updates" / download progress / install trigger before shipping the first upgrade from `v0.1.0` to `v0.2.0`.
6. **Windows beta status**:
   - `release.yml` keeps `beta-platforms: "windows"` until the owner records `Windows hands-on pass: YYYY-MM-DD` in `specs/progress.md`.
