//! Fast in-memory [`kosh_core::search::Finder`] backed by [`ks_file_index::FileIndex`].
//!
//! Safety guarantees preserved:
//! - Never opens user files and never creates an index under real user data automatically: callers
//!   explicitly pass the index data folder to [`FileIndexFinder::open`] (or supply an already open
//!   [`FileIndex`] via [`FileIndexFinder::from_index`]).
//! - F7: `ks-file-index` never follows symlinks, junctions, or mount points; link hits are mapped
//!   to [`Kind::Link`] (checked before `is_folder`).
//! - F16: `ks-file-index` never hydrates cloud-only placeholders; `cloud_only` is forwarded from
//!   entry attributes.
//! - System and hidden exclusions: when `query.show_hidden` is `false`, system areas are excluded
//!   via `Filter::show_system = false`, and hidden entries (OS hidden flag or any dot-prefixed
//!   component inside `root`) are filtered out without starving `limit`.
//! - Safe fallback: if `root` is not indexed, disconnected, or the index returns an error other
//!   than cancellation, search falls back to [`WalkFinder`] using [`RealFs`].

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use kosh_core::fsys::Kind;
use kosh_core::search::{Finder, SearchHit, SearchQuery, WalkFinder};
use ks_file_index::{DriveId, Error as IndexError, FileIndex, Filter, Hit, Pace, ScanProgress, Searcher};

use crate::RealFs;

/// Upper bound when re-fetching to fill `limit` past hidden entries.
const MAX_HIDDEN_REFETCH: usize = 65_536;

/// [`Finder`] backed by `ks-file-index` with safe fallback to [`WalkFinder`].
#[derive(Clone)]
pub struct FileIndexFinder {
    index: FileIndex,
    searcher: Searcher,
}

impl FileIndexFinder {
    /// Opens (or creates) a `ks-file-index` database inside the caller-supplied `data_dir`.
    pub fn open(data_dir: &Path) -> Result<Self, IndexError> {
        std::fs::create_dir_all(data_dir)?;
        let index = FileIndex::open(data_dir)?;
        Ok(Self::from_index(index))
    }

    /// Wraps an already-opened [`FileIndex`].
    pub fn from_index(index: FileIndex) -> Self {
        let searcher = index.searcher();
        Self { index, searcher }
    }

    /// Returns a reference to the underlying [`FileIndex`].
    pub fn index(&self) -> &FileIndex {
        &self.index
    }

    /// Adds `root` to the index if it is not already covered by an existing root.
    pub fn ensure_root(&self, root: &Path) -> Result<DriveId, IndexError> {
        match self.index.add_root(root) {
            Ok(drive) => Ok(drive),
            Err(IndexError::AlreadyCovered) => {
                let canon = canonical_for_index(root);
                Ok(self.index.folder(&canon)?.drive)
            }
            Err(err) => Err(err),
        }
    }

    /// Ensures `root` is registered in the index and waits for a full scan to finish.
    pub fn add_and_scan_root(&self, root: &Path, pace: Pace) -> Result<ScanProgress, IndexError> {
        let drive = self.ensure_root(root)?;
        self.index.scan(drive, pace)?.wait()
    }

    /// Registers `root` if not already covered and starts (or joins) a background scan at `pace`
    /// unless its drive has already finished scanning. Returns `Ok(true)` if a scan was started
    /// or joined, `Ok(false)` when already scanned.
    pub fn ensure_root_scanned(&self, root: &Path, pace: Pace) -> Result<bool, IndexError> {
        let drive = self.ensure_root(root)?;
        if self.index.drives().into_iter().any(|d| d.id == drive && d.scanned > 0) {
            return Ok(false);
        }
        let _handle = self.index.scan(drive, pace)?;
        Ok(true)
    }

    /// Returns `true` when `folder` belongs to an indexed root whose initial scan has finished.
    pub fn is_scanned(&self, folder: &Path) -> bool {
        let canon = canonical_for_index(folder);
        let Ok(fid) = self.index.folder(&canon) else {
            return false;
        };
        self.index
            .drives()
            .into_iter()
            .any(|d| d.id == fid.drive && d.scanned > 0)
    }

    /// Refreshes a single indexed folder directly from disk (picking up adds/updates/deletes).
    pub fn refresh_folder(&self, folder: &Path) -> Result<(), IndexError> {
        let canon = canonical_for_index(folder);
        let fid = self.index.folder(&canon)?;
        self.index.refresh(fid)
    }

    /// Stops watchers, waits for active scans, saves dirty state, and releases the data-dir lock.
    pub fn close(&self) -> Result<(), IndexError> {
        self.index.close()
    }

    /// Returns `true` when `folder` belongs to an indexed root in memory.
    pub fn is_indexed(&self, folder: &Path) -> bool {
        let canon = canonical_for_index(folder);
        self.index.folder(&canon).is_ok()
    }

    /// Returns O(1) recursive `(bytes, files, folders)` from `ks-file-index` `Dir.sums`,
    /// or `None` when `folder` is not indexed.
    pub fn folder_size(&self, folder: &Path) -> Option<(u64, u64, u64)> {
        let canon = canonical_for_index(folder);
        let fid = self.index.folder(&canon).ok()?;
        let sz = self.index.folder_size(fid).ok()?;
        Some((sz.bytes, sz.files, sz.folders))
    }

    /// Returns O(1) child folder sizes `(os_name, recursive_bytes)` from `Dir.sums` for an
    /// indexed folder, with zero extra disk walks. Returns `None` if not indexed or not yet read.
    pub fn folder_children_sizes(&self, folder: &Path) -> Option<Vec<(OsString, u64)>> {
        let canon = canonical_for_index(folder);
        let fid = self.index.folder(&canon).ok()?;
        let listing = self.index.children(fid).ok()?;
        if !listing.read {
            return None;
        }
        let sizes = listing
            .entries
            .into_iter()
            .filter(|e| e.folder.is_some() && !e.attributes.is_link())
            .map(|e| (e.name, e.size))
            .collect();
        Some(sizes)
    }

    /// Fast global quick-jump search across all indexed roots (for `Cmd+P` / `Ctrl+P`).
    pub fn search_quick(
        &self,
        raw_query: &str,
        show_hidden: bool,
        limit: usize,
        cancel: &AtomicBool,
    ) -> Vec<SearchHit> {
        if limit == 0 || cancel.load(Ordering::Relaxed) {
            return Vec::new();
        }
        let query = SearchQuery::parse(raw_query.trim(), kosh_core::search::SearchScope::Everywhere);
        let text = build_index_query(&query);
        let filter = Filter {
            inside: None,
            show_system: show_hidden,
            only_connected: true,
            ..Filter::default()
        };
        let fetch_limit = if show_hidden {
            limit
        } else {
            limit.saturating_mul(4).max(100)
        };
        let Ok(res) = self.searcher.search(&text, &filter, fetch_limit) else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(res.hits.len().min(limit));
        for hit in &res.hits {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            if !show_hidden && hit.attributes.is_hidden() {
                continue;
            }
            if !show_hidden {
                let has_dot = hit.path().components().any(|comp| {
                    matches!(comp, Component::Normal(os) if os.as_encoded_bytes().starts_with(b"."))
                });
                if has_dot {
                    continue;
                }
            }
            out.push(map_hit(hit));
            if out.len() >= limit {
                break;
            }
        }
        out
    }

    fn search_indexed(
        &self,
        query: &SearchQuery,
        folder_id: ks_file_index::FolderId,
        canon_root: &Path,
        limit: usize,
        cancel: &AtomicBool,
    ) -> Result<Vec<SearchHit>, IndexError> {
        let text = build_index_query(query);
        let filter = Filter {
            inside: Some(folder_id),
            show_system: query.show_hidden,
            only_connected: true,
            ..Filter::default()
        };

        let mut fetch_limit = if query.show_hidden {
            limit
        } else {
            limit.saturating_mul(4).max(200)
        };

        loop {
            if cancel.load(Ordering::Relaxed) {
                return Ok(Vec::new());
            }
            let res = self.searcher.search(&text, &filter, fetch_limit)?;
            if cancel.load(Ordering::Relaxed) {
                return Ok(Vec::new());
            }

            let mut out = Vec::with_capacity(res.hits.len().min(limit));
            for hit in &res.hits {
                if cancel.load(Ordering::Relaxed) {
                    return Ok(out);
                }
                if !query.show_hidden && is_hidden_hit(hit, canon_root) {
                    continue;
                }
                out.push(map_hit(hit));
                if out.len() >= limit {
                    break;
                }
            }

            let need_more = !query.show_hidden
                && out.len() < limit
                && res.hits.len() == fetch_limit
                && res.total > fetch_limit as u64
                && fetch_limit < MAX_HIDDEN_REFETCH;
            if !need_more {
                return Ok(out);
            }
            fetch_limit = (res.total as usize).min(MAX_HIDDEN_REFETCH);
        }
    }
}

impl Finder for FileIndexFinder {
    fn search(&self, query: &SearchQuery, root: &Path, limit: usize, cancel: &AtomicBool) -> Vec<SearchHit> {
        if limit == 0 || cancel.load(Ordering::Relaxed) {
            return Vec::new();
        }
        let canon_root = canonical_for_index(root);
        let Ok(folder_id) = self.index.folder(&canon_root) else {
            return WalkFinder { fs: &RealFs }.search(query, root, limit, cancel);
        };
        match self.search_indexed(query, folder_id, &canon_root, limit, cancel) {
            Ok(hits) => hits,
            Err(IndexError::Cancelled) => Vec::new(),
            Err(_) => WalkFinder { fs: &RealFs }.search(query, root, limit, cancel),
        }
    }
}

fn map_hit(hit: &Hit) -> SearchHit {
    // Check `is_link()` before `is_folder()` so directory links/junctions stay `Kind::Link` (F7).
    let kind = if hit.attributes.is_link() {
        Kind::Link
    } else if hit.attributes.is_folder() {
        Kind::Folder
    } else {
        Kind::File
    };
    SearchHit {
        name: hit.name.clone(),
        place: hit.place.clone(),
        kind,
        len: hit.size,
        modified: hit.modified,
        connected: hit.connected,
        cloud_only: hit.attributes.is_cloud_only(),
    }
}

fn is_hidden_hit(hit: &Hit, canon_root: &Path) -> bool {
    if hit.attributes.is_hidden() {
        return true;
    }
    let full = hit.path();
    if let Ok(rel) = full.strip_prefix(canon_root) {
        return rel.components().any(|comp| {
            matches!(comp, Component::Normal(os) if os.as_encoded_bytes().starts_with(b"."))
        });
    }
    false
}

fn build_index_query(query: &SearchQuery) -> String {
    let mut parts = Vec::with_capacity(query.words.len() + query.exact_phrases.len());
    for word in &query.words {
        if word.starts_with("*.") {
            parts.push(word.clone());
        } else if needs_quoting_for_index(word) {
            parts.push(format!("\"{}\"", word.replace('"', "")));
        } else {
            parts.push(word.clone());
        }
    }
    for phrase in &query.exact_phrases {
        if !phrase.is_empty() {
            parts.push(format!("\"{}\"", phrase.replace('"', "")));
        }
    }
    parts.join(" ")
}

fn needs_quoting_for_index(word: &str) -> bool {
    let lower = word.to_ascii_lowercase();
    lower.starts_with("in:")
        || word.starts_with('>')
        || word.starts_with('<')
        || word.contains(char::is_whitespace)
}

fn canonical_for_index(path: &Path) -> PathBuf {
    let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    strip_win_prefix(&canon)
}

fn strip_win_prefix(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{Duration, Instant};

    use kosh_core::search::SearchScope;

    use crate::assert_ai_dev_test_path;

    struct TempRoot(PathBuf);

    impl TempRoot {
        fn new(label: &str) -> Self {
            let home = std::env::var("HOME")
                .or_else(|_| std::env::var("USERPROFILE"))
                .expect("HOME/USERPROFILE set");
            let dir = PathBuf::from(home)
                .join("aiDevTest/kosh-finder-tests")
                .join(format!("{label}-{}", std::process::id()));
            assert_ai_dev_test_path(&dir).expect("safe aiDevTest path");
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("create temp test root");
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn build_index_query_preserves_globs_phrases_and_quotes_operators() {
        let q = SearchQuery::parse(r#"report *.pdf "2026 final" in:docs >10MB <foo"#, SearchScope::Everywhere);
        assert_eq!(
            build_index_query(&q),
            r#"report *.pdf "in:docs" ">10mb" "<foo" "2026 final""#
        );
    }

    #[test]
    fn file_index_finder_indexes_searches_scopes_and_handles_cancel_and_limit() {
        let root = TempRoot::new("search");
        let data = root.path().join("index-data");
        let tree = root.path().join("tree");
        fs::create_dir_all(tree.join("Wedding")).unwrap();
        fs::create_dir_all(tree.join("Docs")).unwrap();
        fs::write(tree.join("Wedding/part 1.mp4"), vec![1u8; 2048]).unwrap();
        fs::write(tree.join("Wedding/clip 2.mp4"), vec![2u8; 1024]).unwrap();
        fs::write(tree.join("Wedding/album.zip"), vec![3u8; 512]).unwrap();
        fs::write(tree.join("Docs/café.pdf"), vec![4u8; 256]).unwrap();

        let finder = FileIndexFinder::open(&data).unwrap();
        let prog = finder.add_and_scan_root(&tree, Pace::Fast).unwrap();
        assert!(prog.finished);
        assert!(prog.files >= 4);

        // Idempotent when called again on an already-covered subfolder.
        let sub_prog = finder.add_and_scan_root(&tree.join("Docs"), Pace::Fast).unwrap();
        assert!(sub_prog.finished);

        let cancel = AtomicBool::new(false);

        // Exact phrase + extension glob.
        let q = SearchQuery::parse(r#""part 1" *.mp4"#, SearchScope::Everywhere);
        let hits = finder.search(&q, &tree, 50, &cancel);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].name, "part 1.mp4");
        assert_eq!(hits[0].kind, Kind::File);
        assert_eq!(hits[0].len, 2048);
        assert!(hits[0].connected);

        // Unicode accent folding.
        let q_cafe = SearchQuery::parse("cafe", SearchScope::Everywhere);
        let cafe_hits = finder.search(&q_cafe, &tree, 50, &cancel);
        assert_eq!(cafe_hits.len(), 1);
        assert_eq!(cafe_hits[0].name, "café.pdf");

        // Scoped to subfolder (`ThisFolder`).
        let q_mp4 = SearchQuery::parse("*.mp4", SearchScope::ThisFolder);
        assert!(finder.search(&q_mp4, &tree.join("Docs"), 50, &cancel).is_empty());
        assert_eq!(finder.search(&q_mp4, &tree.join("Wedding"), 50, &cancel).len(), 2);

        // Respects limit.
        assert_eq!(finder.search(&q_mp4, &tree, 1, &cancel).len(), 1);

        // Respects cancel flag.
        let cancelled = AtomicBool::new(true);
        assert!(finder.search(&q_mp4, &tree, 50, &cancelled).is_empty());

        finder.close().unwrap();
    }

    #[test]
    fn file_index_finder_handles_add_update_rename_and_delete() {
        let root = TempRoot::new("updates");
        let data = root.path().join("index-data");
        let tree = root.path().join("tree");
        let sub = tree.join("sub");
        fs::create_dir_all(&sub).unwrap();
        let initial = sub.join("alpha.txt");
        fs::write(&initial, b"hello").unwrap();

        let finder = FileIndexFinder::open(&data).unwrap();
        finder.add_and_scan_root(&tree, Pace::Fast).unwrap();
        let cancel = AtomicBool::new(false);

        let q_alpha = SearchQuery::parse("alpha", SearchScope::ThisFolder);
        let hits = finder.search(&q_alpha, &tree, 50, &cancel);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].len, 5);

        // 1. Update size on disk and refresh folder deterministically.
        fs::write(&initial, b"hello world!").unwrap();
        finder.refresh_folder(&sub).unwrap();
        let updated = finder.search(&q_alpha, &tree, 50, &cancel);
        assert_eq!(updated.len(), 1);
        assert_eq!(updated[0].len, 12);

        // 2. Add a new file and refresh folder.
        let added = sub.join("beta_note.txt");
        fs::write(&added, b"new").unwrap();
        finder.refresh_folder(&sub).unwrap();
        let q_beta = SearchQuery::parse("beta_note", SearchScope::ThisFolder);
        assert_eq!(finder.search(&q_beta, &tree, 50, &cancel).len(), 1);

        // 3. Rename file and refresh folder.
        let renamed = sub.join("gamma_note.txt");
        fs::rename(&added, &renamed).unwrap();
        finder.refresh_folder(&sub).unwrap();
        assert!(finder.search(&q_beta, &tree, 50, &cancel).is_empty());
        let q_gamma = SearchQuery::parse("gamma_note", SearchScope::ThisFolder);
        assert_eq!(finder.search(&q_gamma, &tree, 50, &cancel).len(), 1);

        // 4. Delete files and refresh folder.
        fs::remove_file(&initial).unwrap();
        fs::remove_file(&renamed).unwrap();
        finder.refresh_folder(&sub).unwrap();
        assert!(finder.search(&q_alpha, &tree, 50, &cancel).is_empty());
        assert!(finder.search(&q_gamma, &tree, 50, &cancel).is_empty());

        // 5. Verify live OS watcher also picks up a new file and its deletion without manual refresh.
        #[cfg(any(target_os = "macos", windows))]
        {
            let watched = sub.join("watched_item.txt");
            let q_watch = SearchQuery::parse("watched_item", SearchScope::ThisFolder);
            let mut rev = finder.index().changes(0).revision;
            fs::write(&watched, b"watch").unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline && finder.search(&q_watch, &tree, 10, &cancel).is_empty() {
                rev = finder.index().wait_changes(rev, Duration::from_millis(200)).revision;
            }
            assert_eq!(finder.search(&q_watch, &tree, 10, &cancel).len(), 1);

            fs::remove_file(&watched).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline && !finder.search(&q_watch, &tree, 10, &cancel).is_empty() {
                rev = finder.index().wait_changes(rev, Duration::from_millis(200)).revision;
            }
            assert!(finder.search(&q_watch, &tree, 10, &cancel).is_empty());
        }

        finder.close().unwrap();
    }

    #[test]
    fn file_index_finder_respects_safety_exclusions_and_fallback() {
        let root = TempRoot::new("safety");
        let data = root.path().join("index-data");
        let tree = root.path().join("tree");
        let outside = root.path().join("outside");
        let unindexed = root.path().join("unindexed");
        fs::create_dir_all(tree.join(".hidden_dir")).unwrap();
        fs::create_dir_all(tree.join("visible")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::create_dir_all(&unindexed).unwrap();

        fs::write(tree.join(".hidden_file.txt"), b"secret").unwrap();
        fs::write(tree.join(".hidden_dir/buried_token.txt"), b"buried").unwrap();
        fs::write(tree.join("visible/public_token.txt"), b"public").unwrap();
        fs::write(outside.join("outside_token.txt"), b"outside").unwrap();
        fs::write(unindexed.join("fallback_token.txt"), b"fallback").unwrap();

        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, tree.join("link_to_outside")).unwrap();

        let finder = FileIndexFinder::open(&data).unwrap();
        finder.add_and_scan_root(&tree, Pace::Fast).unwrap();
        let cancel = AtomicBool::new(false);

        // Hidden file and file inside hidden folder are excluded when `show_hidden == false`.
        let q_hidden = SearchQuery::parse("token", SearchScope::Everywhere);
        let visible_hits = finder.search(&q_hidden, &tree, 50, &cancel);
        assert_eq!(visible_hits.len(), 1, "expected only public_token.txt, got: {visible_hits:?}");
        assert_eq!(visible_hits[0].name, "public_token.txt");

        // When `show_hidden == true`, hidden items appear — but symlink target MUST STILL NEVER appear (F7).
        let mut q_show = SearchQuery::parse("token", SearchScope::Everywhere);
        q_show.show_hidden = true;
        let all_hits = finder.search(&q_show, &tree, 50, &cancel);
        let names: Vec<String> = all_hits.iter().map(SearchHit::display_name).collect();
        assert!(names.contains(&"public_token.txt".to_owned()));
        assert!(names.contains(&"buried_token.txt".to_owned()));
        assert!(!names.contains(&"outside_token.txt".to_owned()), "symlink target leaked: {names:?}");

        let q_dot = SearchQuery::parse("hidden_file", SearchScope::Everywhere);
        assert!(finder.search(&q_dot, &tree, 50, &cancel).is_empty());
        let mut q_dot_show = q_dot;
        q_dot_show.show_hidden = true;
        assert_eq!(finder.search(&q_dot_show, &tree, 50, &cancel).len(), 1);

        // Symlink itself is reported as `Kind::Link`, never `Kind::Folder` (F7).
        #[cfg(unix)]
        {
            let q_link = SearchQuery::parse("link_to_outside", SearchScope::Everywhere);
            let link_hits = finder.search(&q_link, &tree, 10, &cancel);
            assert_eq!(link_hits.len(), 1);
            assert_eq!(link_hits[0].kind, Kind::Link);
            assert_eq!(link_hits[0].len, 0);
        }

        // Hidden-refetch: many hidden matches must not starve a visible match under a small `limit`.
        let crowd = tree.join(".crowd");
        fs::create_dir_all(&crowd).unwrap();
        for i in 0..25 {
            fs::write(crowd.join(format!("crowd_{i:02}.txt")), b"x").unwrap();
        }
        fs::write(tree.join("visible/zzzzzz_crowd_winner.txt"), b"win").unwrap();
        finder.refresh_folder(&tree).unwrap();
        finder.refresh_folder(&crowd).unwrap();
        finder.refresh_folder(&tree.join("visible")).unwrap();
        let q_crowd = SearchQuery::parse("crowd", SearchScope::Everywhere);
        let winner = finder.search(&q_crowd, &tree, 1, &cancel);
        assert_eq!(winner.len(), 1);
        assert_eq!(winner[0].name, "zzzzzz_crowd_winner.txt");

        // Unindexed directory falls back cleanly to WalkFinder (still honoring safety rules).
        let q_fb = SearchQuery::parse("fallback_token", SearchScope::ThisFolder);
        let fb_hits = finder.search(&q_fb, &unindexed, 10, &cancel);
        assert_eq!(fb_hits.len(), 1);
        assert_eq!(fb_hits[0].name, "fallback_token.txt");

        finder.close().unwrap();
    }

    #[test]
    fn file_index_finder_returns_o1_recursive_folder_sizes_and_quick_jump() {
        let root = TempRoot::new("sums");
        let data = root.path().join("index-data");
        let tree = root.path().join("tree");
        let media = tree.join("Media");
        let nested = media.join("2026");
        let docs = tree.join("Docs");
        fs::create_dir_all(&nested).unwrap();
        fs::create_dir_all(&docs).unwrap();
        fs::write(nested.join("clip.mp4"), vec![0u8; 4096]).unwrap();
        fs::write(media.join("cover.jpg"), vec![0u8; 1024]).unwrap();
        fs::write(docs.join("readme.md"), vec![0u8; 512]).unwrap();

        let finder = FileIndexFinder::open(&data).unwrap();
        let prog = finder.add_and_scan_root(&tree, Pace::Fast).unwrap();
        assert!(prog.finished);
        assert!(finder.is_indexed(&tree));

        let (total_bytes, total_files, total_folders) = finder.folder_size(&tree).expect("indexed size");
        assert_eq!(total_bytes, 4096 + 1024 + 512);
        assert_eq!(total_files, 3);
        assert!(total_folders >= 3);

        let child_sizes = finder.folder_children_sizes(&tree).expect("child sums");
        let media_sum = child_sizes
            .iter()
            .find(|(n, _)| n == "Media")
            .map(|(_, s)| *s);
        let docs_sum = child_sizes
            .iter()
            .find(|(n, _)| n == "Docs")
            .map(|(_, s)| *s);
        assert_eq!(media_sum, Some(4096 + 1024));
        assert_eq!(docs_sum, Some(512));

        let cancel = AtomicBool::new(false);
        let quick = finder.search_quick("clip", false, 10, &cancel);
        assert_eq!(quick.len(), 1);
        assert_eq!(quick[0].name, "clip.mp4");

        finder.close().unwrap();
    }
}
