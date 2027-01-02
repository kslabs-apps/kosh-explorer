//! Regression tests for Wave 10 Kosh Explorer bugs (`C1` / `KE-009`, `C2` / `KE-010`).

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use gpui::TestAppContext;
use kosh_core::fsys::{Entry, Kind, ReparseKind};
use kosh_core::search::SearchHit;
use kosh_core::settings::Settings;
use kosh_core::sort::SortOrder;
use kosh_explorer::window::{KoshWindow, bind_keys, bounded_quick_walk};
use kosh_platform::{FileIndexFinder, RealFs, assert_ai_dev_test_path};

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(label: &str) -> Self {
        let home = std::env::var("HOME")
            .or_else(|_| std::env::var("USERPROFILE"))
            .expect("HOME/USERPROFILE set");
        let dir = PathBuf::from(home)
            .join("aiDevTest/kosh-wave10")
            .join(format!("{label}-{}", std::process::id()));
        assert_ai_dev_test_path(&dir).expect("safe aiDevTest path");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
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

fn fake_entry(name: &str, kind: Kind, len: u64) -> Entry {
    Entry {
        name: OsString::from(name),
        kind,
        len,
        modified: 0,
        hidden: false,
        to_folder: kind == Kind::Folder,
        cloud_only: false,
        readonly: false,
        reparse: ReparseKind::None,
    }
}

fn fake_hit(name: &str, place: &str) -> SearchHit {
    SearchHit {
        name: OsString::from(name),
        place: PathBuf::from(place),
        kind: Kind::File,
        len: 42,
        modified: 0,
        connected: true,
        cloud_only: false,
    }
}

// C1: Quick-Open (`Cmd+P`) registers & scans the active root in the background (deduplicated)
// and falls back to a bounded live walk when the index is not yet ready.
// issue: KE-009
#[gpui::test]
fn ke_009_quick_open_indexes_root_and_falls_back_to_bounded_walk(cx: &mut TestAppContext) {
    let root = TempRoot::new("ke009");
    let data = root.path().join("index-data");
    let tree = root.path().join("tree");
    let sub = tree.join("sub");
    fs::create_dir_all(&sub).unwrap();
    fs::write(tree.join("other.txt"), b"hello").unwrap();
    fs::write(sub.join("needle_report.txt"), b"found me").unwrap();

    // 1. Bounded live walk finds files immediately before any index exists (and respects max_dirs).
    let cancel = AtomicBool::new(false);
    let walked = bounded_quick_walk(&RealFs, &tree, "needle_report", false, 40, 64, &cancel);
    assert_eq!(walked.len(), 1);
    assert_eq!(walked[0].name, "needle_report.txt");

    // Strict bound check: max_dirs=1 visits only `tree` and does not descend into `sub`.
    let bounded = bounded_quick_walk(&RealFs, &tree, "needle_report", false, 40, 1, &cancel);
    assert!(bounded.is_empty());

    // 2. KoshWindow with an initially empty FileIndexFinder immediately finds `needle_report.txt`
    //    via fallback AND registers + scans `tree` in the background (deduplicated across subdirs).
    let finder = Arc::new(FileIndexFinder::open(&data).expect("open index"));
    assert!(!finder.is_indexed(&tree));
    assert!(!finder.is_scanned(&tree));

    cx.update(bind_keys);
    let (view, cx) = cx.add_window_view(|window, cx| {
        KoshWindow::new_with_finder(
            tree.clone(),
            Settings::default(),
            None,
            Some(finder.clone()),
            window,
            cx,
        )
    });

    // Run Quick-Open immediately and verify it finds the nested file.
    view.update(cx, |v, cx| {
        v.state.quick_open = true;
        v.state.quick_query = "needle_report".into();
        v.run_quick_search(cx);
    });
    cx.background_executor.run_until_parked();

    let quick_names: Vec<String> = view.read_with(cx, |v, _| {
        v.state.quick_hits.iter().map(SearchHit::display_name).collect()
    });
    assert!(
        quick_names.contains(&"needle_report.txt".to_owned()),
        "Quick-Open must immediately find needle_report.txt, got: {quick_names:?}"
    );

    // Wait for background polite scan scheduled by KoshWindow to finish.
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline && !finder.is_scanned(&tree) {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(finder.is_indexed(&tree), "expected root to be registered in index");
    assert!(finder.is_scanned(&tree), "expected background scan to complete");

    let indexed_hits = finder.search_quick("needle_report", false, 10, &cancel);
    assert_eq!(indexed_hits.len(), 1);
    assert_eq!(indexed_hits[0].name, "needle_report.txt");

    // Navigating to a child folder and back must not duplicate roots in the index.
    view.update(cx, |v, cx| v.navigate_active(sub.clone(), cx));
    cx.background_executor.run_until_parked();
    view.update(cx, |v, cx| v.navigate_active(tree.clone(), cx));
    cx.background_executor.run_until_parked();

    let total_roots: usize = finder.index().drives().iter().map(|d| d.roots.len()).sum();
    assert_eq!(total_roots, 1, "expected deduplicated root count of 1, got {total_roots}");

    finder.close().expect("close index cleanly");
}

// C2: Stale async folder loads, folder-size updates, search hits, and Quick-Open hits
// whose generation ID no longer matches the active request are discarded.
// issue: KE-010
#[gpui::test]
fn ke_010_stale_async_folder_load_and_search_results_are_discarded(cx: &mut TestAppContext) {
    let dir_a = PathBuf::from("/aiDevTest/ke010/folder-a");
    let dir_b = PathBuf::from("/aiDevTest/ke010/folder-b");
    let dir_right = PathBuf::from("/aiDevTest/ke010/right");

    cx.update(bind_keys);
    let (view, cx) = cx.add_window_view(|window, cx| {
        KoshWindow::new_with_finder(dir_a.clone(), Settings::default(), None, None, window, cx)
    });

    // 1. Folder load generation guard (left pane): A started -> B started -> B finishes -> stale A arrives.
    view.update(cx, |v, cx| {
        let (gen_a, cancel_a) = v.begin_pane_load(false);
        let (gen_b, cancel_b) = v.begin_pane_load(false);
        assert!(cancel_a.load(std::sync::atomic::Ordering::Relaxed));
        assert!(!cancel_b.load(std::sync::atomic::Ordering::Relaxed));

        // Browsing the right pane uses an independent generation and must NOT invalidate left `gen_b`.
        let (gen_r, _) = v.begin_pane_load(true);
        assert!(v.is_pane_load_current(false, gen_b));
        assert!(v.is_pane_load_current(true, gen_r));

        // Deliver B first (accepted).
        assert!(v.finish_pane_load(
            false,
            gen_b,
            dir_b.clone(),
            Ok(vec![fake_entry("SubB", Kind::Folder, 0), fake_entry("b.txt", Kind::File, 20)]),
            None,
            SortOrder::default(),
            false,
            cx,
        ));
        // Deliver stale A afterward (must be discarded!).
        assert!(!v.finish_pane_load(
            false,
            gen_a,
            dir_a.clone(),
            Ok(vec![fake_entry("a_stale.txt", Kind::File, 10)]),
            None,
            SortOrder::default(),
            false,
            cx,
        ));
        // Stale folder-size and sizing-done notifications for `gen_a` must also be discarded.
        assert!(!v.apply_folder_size_if_current(false, gen_a, OsString::from("SubB"), 9999, cx));
        assert!(!v.mark_pane_sizing_done_if_current(false, gen_a, cx));

        assert_eq!(v.state.left_data.path, dir_b);
        assert_eq!(v.state.left_data.rows.len(), 2);
        assert_eq!(v.state.left_data.rows[0].display_name, "SubB");
        assert!(!v.state.left_data.folder_sizes.contains_key(&OsString::from("SubB")));
        assert!(!v.state.left_data.sizing_complete);

        // Current `gen_b` folder-size update and sizing-done are accepted.
        assert!(v.apply_folder_size_if_current(false, gen_b, OsString::from("SubB"), 1234, cx));
        assert!(v.mark_pane_sizing_done_if_current(false, gen_b, cx));
        assert_eq!(
            v.state.left_data.folder_sizes.get(&OsString::from("SubB")),
            Some(&(1234, false))
        );
        assert!(v.state.left_data.sizing_complete);

        // Right pane load `gen_r` still succeeds independently.
        assert!(v.finish_pane_load(
            true,
            gen_r,
            dir_right.clone(),
            Ok(vec![fake_entry("r.txt", Kind::File, 5)]),
            None,
            SortOrder::default(),
            false,
            cx,
        ));
        assert_eq!(v.state.right_data.path, dir_right);
    });

    // 2. Search generation guard: A started -> B started -> B finishes -> stale A arrives.
    view.update(cx, |v, cx| {
        v.state.search_running = true;
        let (gen_a, cancel_a) = v.begin_search();
        let (gen_b, cancel_b) = v.begin_search();
        assert!(cancel_a.load(std::sync::atomic::Ordering::Relaxed));
        assert!(!cancel_b.load(std::sync::atomic::Ordering::Relaxed));

        assert!(v.finish_search(gen_b, vec![fake_hit("fresh.txt", "/b")], cx));
        assert!(!v.finish_search(gen_a, vec![fake_hit("stale.txt", "/a")], cx));

        assert!(!v.state.search_running);
        assert_eq!(v.state.search_hits.len(), 1);
        assert_eq!(v.state.search_hits[0].name, "fresh.txt");

        // Starting a new generation (e.g. clearing search) discards late hits from `gen_b`.
        let (_gen_c, _) = v.begin_search();
        assert!(!v.finish_search(gen_b, vec![fake_hit("late.txt", "/b")], cx));
    });

    // 3. Quick-Open generation guard: A started -> B started -> B finishes -> stale A arrives.
    view.update(cx, |v, cx| {
        let (gen_a, cancel_a) = v.begin_quick_search();
        let (gen_b, cancel_b) = v.begin_quick_search();
        assert!(cancel_a.load(std::sync::atomic::Ordering::Relaxed));
        assert!(!cancel_b.load(std::sync::atomic::Ordering::Relaxed));

        assert!(v.finish_quick_search(gen_b, vec![fake_hit("quick_fresh.txt", "/b")], cx));
        assert!(!v.finish_quick_search(gen_a, vec![fake_hit("quick_stale.txt", "/a")], cx));

        assert_eq!(v.state.quick_hits.len(), 1);
        assert_eq!(v.state.quick_hits[0].name, "quick_fresh.txt");
    });
}
