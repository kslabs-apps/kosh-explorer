# Issues (ks-explorer)

| ID | Found | Platform | Issue | Status | Fixed in | Test |
|---|---|---|---|---|---|---|
| KE-001 | 2026-12-31 --:-- | windows | `windows_extended_path` did not normalize `/` to `\`, breaking Win32 `\\?\` calls (such as `WalkFinder` fallback in `RealFs::list`) on mixed-slash paths | fixed | PR #1 | `rules_f1_f18::ke_001_windows_extended_path_normalizes_forward_slashes`, `names::tests::windows_extended_paths_f17` |
