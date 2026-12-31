# Issues (ks-explorer)

| ID | Found | Platform | Issue | Status | Fixed in | Test |
|---|---|---|---|---|---|---|
| KE-001 | 2026-12-31 | windows | `windows_extended_path` did not normalize `/` to `\`, breaking Win32 `\\?\` calls (such as `WalkFinder` fallback in `RealFs::list`) on mixed-slash paths | fixed | PR #1 | `names::tests::windows_extended_paths_f17`, `finder::tests::file_index_finder_respects_safety_exclusions_and_fallback` |
