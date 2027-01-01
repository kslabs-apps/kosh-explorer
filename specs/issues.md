# Issues (ks-explorer)

| ID | Found | Platform | Issue | Status | Fixed in | Test |
|---|---|---|---|---|---|---|
| KE-001 | 2026-12-31 --:-- | windows | `windows_extended_path` did not normalize `/` to `\`, breaking Win32 `\\?\` calls (such as `WalkFinder` fallback in `RealFs::list`) on mixed-slash paths | fixed | PR #1 | `rules_f1_f18::ke_001_windows_extended_path_normalizes_forward_slashes`, `names::tests::windows_extended_paths_f17` |
| KE-002 | 2027-01-01 --:-- | macos, windows | Settings offered only the automatic update switch: no way to check for updates on demand, see the answer, or install a found update | fixed | feat/release-readiness-010 | `update_check::ke_002_manual_update_check_has_status_and_keeps_user_switch`, `tests::settings_check_for_updates_shows_inline_status`, `updates::tests::manual_check_status_and_settings_memory_round_trip` |
