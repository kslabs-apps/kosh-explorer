//! Regression tests for KE-012 (Spec 113 X1): duplicate targets written by the same job
//! must never overwrite each other (including under "Replace, apply to all"), while folders
//! still merge and "Skip all" stays skip.

#[allow(dead_code)]
mod mock_fs;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use kosh_core::fsys::{Bin, Entry, Fs, Kind, Meta, MetadataKind, ReparseKind, Tick, UnreadableEntry, Volume};
use kosh_core::ops::{self, Answer, Job, Question, SkipReason};
use mock_fs::MockFs;

fn vol(id: u64, free: u64, case_insensitive: bool) -> Volume {
    Volume {
        id,
        free,
        largest_file: None,
        clones: false,
        case_insensitive,
        needs_two_step_case_rename: false,
    }
}

/// Wrapper over `MockFs` that optionally strips OS `FileId`s (`meta().id = None`)
/// and/or folds NFC `é` (U+00E9) and NFD `e\u{0301}` to simulate APFS normalization folding.
struct WrappedFs {
    inner: MockFs,
    strip_file_ids: bool,
    fold_nfc_nfd_e_acute: bool,
}

impl WrappedFs {
    fn new(inner: MockFs) -> Self {
        Self { inner, strip_file_ids: false, fold_nfc_nfd_e_acute: false }
    }

    fn map_path(&self, path: &Path) -> PathBuf {
        if !self.fold_nfc_nfd_e_acute {
            return path.to_path_buf();
        }
        let s = path.to_string_lossy();
        if s.contains("e\u{0301}") {
            PathBuf::from(s.replace("e\u{0301}", "\u{00E9}"))
        } else {
            path.to_path_buf()
        }
    }

    fn read(&self, path: &str) -> Option<Vec<u8>> {
        let p = self.map_path(Path::new(path));
        self.inner.read(&p.to_string_lossy())
    }

    fn exists(&self, path: &str) -> bool {
        let p = self.map_path(Path::new(path));
        self.inner.exists(&p.to_string_lossy())
    }
}

impl Fs for WrappedFs {
    fn meta(&self, path: &Path) -> io::Result<Meta> {
        let mut m = self.inner.meta(&self.map_path(path))?;
        if self.strip_file_ids {
            m.id = None;
        }
        Ok(m)
    }

    fn list(&self, folder: &Path) -> io::Result<Vec<Entry>> {
        self.inner.list(&self.map_path(folder))
    }

    fn list_checked(&self, folder: &Path) -> io::Result<(Vec<Entry>, Vec<UnreadableEntry>)> {
        self.inner.list_checked(&self.map_path(folder))
    }

    fn real_path(&self, path: &Path) -> io::Result<PathBuf> {
        self.inner.real_path(&self.map_path(path))
    }

    fn volume(&self, path: &Path) -> io::Result<Volume> {
        self.inner.volume(&self.map_path(path))
    }

    fn create_folder(&self, path: &Path) -> io::Result<()> {
        self.inner.create_folder(&self.map_path(path))
    }

    fn copy_file_hashed(&self, from: &Path, to: &Path, tick: Tick) -> io::Result<[u8; 32]> {
        self.inner.copy_file_hashed(&self.map_path(from), &self.map_path(to), tick)
    }

    fn copy_metadata(&self, from: &Path, to: &Path) -> Vec<MetadataKind> {
        self.inner.copy_metadata(&self.map_path(from), &self.map_path(to))
    }

    fn sync_and_hash_uncached(&self, path: &Path, tick: Tick) -> io::Result<[u8; 32]> {
        self.inner.sync_and_hash_uncached(&self.map_path(path), tick)
    }

    fn copy_link(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.inner.copy_link(&self.map_path(from), &self.map_path(to))
    }

    fn finish(&self, path: &Path, like: &Meta) -> io::Result<()> {
        self.inner.finish(&self.map_path(path), like)
    }

    fn rename_new(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.inner.rename_new(&self.map_path(from), &self.map_path(to))
    }

    fn replace(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.inner.replace(&self.map_path(from), &self.map_path(to))
    }

    fn set_readonly(&self, path: &Path, readonly: bool) -> io::Result<()> {
        self.inner.set_readonly(&self.map_path(path), readonly)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        self.inner.remove_file(&self.map_path(path))
    }

    fn remove_link(&self, path: &Path, reparse: ReparseKind) -> io::Result<()> {
        self.inner.remove_link(&self.map_path(path), reparse)
    }

    fn remove_folder(&self, path: &Path) -> io::Result<()> {
        self.inner.remove_folder(&self.map_path(path))
    }

    fn bin(&self, path: &Path) -> Bin {
        self.inner.bin(&self.map_path(path))
    }

    fn recycle(&self, path: &Path) -> io::Result<()> {
        self.inner.recycle(&self.map_path(path))
    }
}

fn file_payloads(fs: &MockFs, dir: &str) -> Vec<(String, Vec<u8>)> {
    let s = fs.state.lock().unwrap();
    let parent = Path::new(dir);
    let mut out: Vec<(String, Vec<u8>)> = s
        .nodes
        .iter()
        .filter(|(p, n)| p.parent() == Some(parent) && n.kind == Kind::File)
        .map(|(p, n)| (p.file_name().unwrap().to_string_lossy().into_owned(), n.data.clone()))
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

// issue: KE-012
#[test]
fn ke_012_x1_duplicate_source_names_with_replace_all_preserve_both_files() {
    // 1. Same-volume Move with pre-existing target and "Replace, apply to all".
    {
        let fs = MockFs::default();
        fs.add_volume("/c", vol(1, 100_000, true), Bin::Yes);
        fs.mkdir("/c/s1");
        fs.mkdir("/c/s2");
        fs.mkdir("/c/dst");
        fs.put_file("/c/dst/report.txt", b"old-dest", false, false);
        fs.put_file("/c/s1/report.txt", b"from-s1", false, false);
        fs.put_file("/c/s2/report.txt", b"from-s2", false, false);

        let cancel = AtomicBool::new(false);
        let rep = ops::run(
            &fs,
            Job::Move {
                sources: vec![PathBuf::from("/c/s1/report.txt"), PathBuf::from("/c/s2/report.txt")],
                dest_dir: PathBuf::from("/c/dst"),
                windows_rules: true,
            },
            &cancel,
            &mut |q| match q {
                Question::Conflict { .. } => Answer::Replace { apply_all: true },
                _ => Answer::Cancel,
            },
            &mut |_| true,
        );
        assert_eq!(rep.completed, 2);
        assert!(rep.skipped.is_empty());
        assert_eq!(fs.read("/c/dst/report.txt").as_deref(), Some(&b"from-s1"[..]));
        assert_eq!(fs.read("/c/dst/report (2).txt").as_deref(), Some(&b"from-s2"[..]));
        assert!(!fs.exists("/c/s1/report.txt"));
        assert!(!fs.exists("/c/s2/report.txt"));
        assert_eq!(rep.renamed.len(), 1);
        assert_eq!(rep.renamed[0].source, Path::new("/c/s2").join("report.txt"));
        assert_eq!(rep.renamed[0].from, Path::new("/c/dst").join("report.txt"));
        assert_eq!(rep.renamed[0].to, Path::new("/c/dst").join("report (2).txt"));
    }

    // 2. Copy with pre-existing target and "Replace, apply to all".
    {
        let fs = MockFs::default();
        fs.add_volume("/c", vol(1, 100_000, true), Bin::Yes);
        fs.mkdir("/c/s1");
        fs.mkdir("/c/s2");
        fs.mkdir("/c/dst");
        fs.put_file("/c/dst/report.txt", b"old-dest", false, false);
        fs.put_file("/c/s1/report.txt", b"from-s1", false, false);
        fs.put_file("/c/s2/report.txt", b"from-s2", false, false);

        let cancel = AtomicBool::new(false);
        let rep = ops::run(
            &fs,
            Job::Copy {
                sources: vec![PathBuf::from("/c/s1/report.txt"), PathBuf::from("/c/s2/report.txt")],
                dest_dir: PathBuf::from("/c/dst"),
                windows_rules: true,
            },
            &cancel,
            &mut |q| match q {
                Question::Conflict { .. } => Answer::Replace { apply_all: true },
                _ => Answer::Cancel,
            },
            &mut |_| true,
        );
        assert_eq!(rep.completed, 2);
        assert!(rep.skipped.is_empty());
        assert_eq!(fs.read("/c/dst/report.txt").as_deref(), Some(&b"from-s1"[..]));
        assert_eq!(fs.read("/c/dst/report (2).txt").as_deref(), Some(&b"from-s2"[..]));
        assert_eq!(rep.renamed.len(), 1);
        assert_eq!(rep.renamed[0].source, Path::new("/c/s2").join("report.txt"));
        assert_eq!(rep.renamed[0].to, Path::new("/c/dst").join("report (2).txt"));
    }

    // 3. Cross-volume Move with pre-existing target and "Replace, apply to all".
    {
        let fs = MockFs::default();
        fs.add_volume("/src1", vol(1, 100_000, true), Bin::Yes);
        fs.add_volume("/src2", vol(2, 100_000, true), Bin::Yes);
        fs.add_volume("/dst", vol(3, 100_000, true), Bin::Yes);
        fs.put_file("/dst/report.txt", b"old-dest", false, false);
        fs.put_file("/src1/report.txt", b"from-src1", false, false);
        fs.put_file("/src2/report.txt", b"from-src2", false, false);

        let cancel = AtomicBool::new(false);
        let rep = ops::run(
            &fs,
            Job::Move {
                sources: vec![PathBuf::from("/src1/report.txt"), PathBuf::from("/src2/report.txt")],
                dest_dir: PathBuf::from("/dst"),
                windows_rules: true,
            },
            &cancel,
            &mut |q| match q {
                Question::Conflict { .. } => Answer::Replace { apply_all: true },
                _ => Answer::Cancel,
            },
            &mut |_| true,
        );
        assert_eq!(rep.completed, 2);
        assert!(rep.skipped.is_empty());
        assert_eq!(fs.read("/dst/report.txt").as_deref(), Some(&b"from-src1"[..]));
        assert_eq!(fs.read("/dst/report (2).txt").as_deref(), Some(&b"from-src2"[..]));
        assert_eq!(rep.renamed.len(), 1);
        assert_eq!(rep.renamed[0].source, Path::new("/src2").join("report.txt"));
        assert_eq!(rep.renamed[0].to, Path::new("/dst").join("report (2).txt"));
    }
}

// issue: KE-012
#[test]
fn ke_012_x1_empty_folder_single_replace_preserves_both_files() {
    // Empty destination folder: duplicate sources preserve both even if user answers single Replace.
    let fs = MockFs::default();
    fs.add_volume("/c", vol(1, 100_000, true), Bin::Yes);
    fs.mkdir("/c/s1");
    fs.mkdir("/c/s2");
    fs.mkdir("/c/dst");
    fs.put_file("/c/s1/note.txt", b"first", false, false);
    fs.put_file("/c/s2/note.txt", b"second", false, false);

    let cancel = AtomicBool::new(false);
    let rep = ops::run(
        &fs,
        Job::Copy {
            sources: vec![PathBuf::from("/c/s1/note.txt"), PathBuf::from("/c/s2/note.txt")],
            dest_dir: PathBuf::from("/c/dst"),
            windows_rules: true,
        },
        &cancel,
        &mut |q| match q {
            Question::Conflict { .. } => Answer::Replace { apply_all: false },
            _ => Answer::Cancel,
        },
        &mut |_| true,
    );
    assert_eq!(rep.completed, 2);
    assert_eq!(
        file_payloads(&fs, "/c/dst"),
        vec![("note (2).txt".into(), b"second".to_vec()), ("note.txt".into(), b"first".to_vec())]
    );
    assert_eq!(rep.renamed.len(), 1);
    assert_eq!(rep.renamed[0].to, Path::new("/c/dst").join("note (2).txt"));

    // Pre-existing file replaced with single Replace (apply_all: false), then duplicate source arrives.
    let fs2 = MockFs::default();
    fs2.add_volume("/c", vol(1, 100_000, true), Bin::Yes);
    fs2.mkdir("/c/s1");
    fs2.mkdir("/c/s2");
    fs2.mkdir("/c/dst");
    fs2.put_file("/c/dst/note.txt", b"pre-existing", false, false);
    fs2.put_file("/c/s1/note.txt", b"first", false, false);
    fs2.put_file("/c/s2/note.txt", b"second", false, false);

    let rep2 = ops::run(
        &fs2,
        Job::Move {
            sources: vec![PathBuf::from("/c/s1/note.txt"), PathBuf::from("/c/s2/note.txt")],
            dest_dir: PathBuf::from("/c/dst"),
            windows_rules: true,
        },
        &cancel,
        &mut |q| match q {
            Question::Conflict { .. } => Answer::Replace { apply_all: false },
            _ => Answer::Cancel,
        },
        &mut |_| true,
    );
    assert_eq!(rep2.completed, 2);
    assert_eq!(
        file_payloads(&fs2, "/c/dst"),
        vec![("note (2).txt".into(), b"second".to_vec()), ("note.txt".into(), b"first".to_vec())]
    );
    assert_eq!(rep2.renamed.len(), 1);
    assert_eq!(rep2.renamed[0].to, Path::new("/c/dst").join("note (2).txt"));
}

// issue: KE-012
#[test]
fn ke_012_x1_case_only_difference_preserves_both_files() {
    // Case-insensitive FS (Windows NTFS / default macOS APFS): keep both.
    let fs = MockFs::default();
    fs.add_volume("/c", vol(1, 100_000, true), Bin::Yes);
    fs.mkdir("/c/s1");
    fs.mkdir("/c/s2");
    fs.mkdir("/c/dst");
    fs.put_file("/c/s1/Report.pdf", b"upper", false, false);
    fs.put_file("/c/s2/report.pdf", b"lower", false, false);

    let cancel = AtomicBool::new(false);
    let rep = ops::run(
        &fs,
        Job::Move {
            sources: vec![PathBuf::from("/c/s1/Report.pdf"), PathBuf::from("/c/s2/report.pdf")],
            dest_dir: PathBuf::from("/c/dst"),
            windows_rules: true,
        },
        &cancel,
        &mut |q| match q {
            Question::Conflict { .. } => Answer::Replace { apply_all: true },
            _ => Answer::Cancel,
        },
        &mut |_| true,
    );
    assert_eq!(rep.completed, 2);
    assert_eq!(
        file_payloads(&fs, "/c/dst"),
        vec![("Report.pdf".into(), b"upper".to_vec()), ("report (2).pdf".into(), b"lower".to_vec())]
    );
    assert_eq!(rep.renamed.len(), 1);
    assert_eq!(rep.renamed[0].source, Path::new("/c/s2").join("report.pdf"));
    assert_eq!(rep.renamed[0].to, Path::new("/c/dst").join("report (2).pdf"));

    // Case-sensitive FS: both keep their own distinct names without renaming.
    let cs = MockFs::default();
    cs.add_volume("/cs", vol(1, 100_000, false), Bin::Yes);
    cs.mkdir("/cs/s1");
    cs.mkdir("/cs/s2");
    cs.mkdir("/cs/dst");
    cs.put_file("/cs/s1/Report.pdf", b"upper", false, false);
    cs.put_file("/cs/s2/report.pdf", b"lower", false, false);
    let rep_cs = ops::run(
        &cs,
        Job::Move {
            sources: vec![PathBuf::from("/cs/s1/Report.pdf"), PathBuf::from("/cs/s2/report.pdf")],
            dest_dir: PathBuf::from("/cs/dst"),
            windows_rules: false,
        },
        &cancel,
        &mut |_| panic!("no conflict on case-sensitive volume"),
        &mut |_| true,
    );
    assert_eq!(rep_cs.completed, 2);
    assert_eq!(
        file_payloads(&cs, "/cs/dst"),
        vec![("Report.pdf".into(), b"upper".to_vec()), ("report.pdf".into(), b"lower".to_vec())]
    );
    assert!(rep_cs.renamed.is_empty());
}

// issue: KE-012
#[test]
fn ke_012_x1_nfc_vs_nfd_e_acute_preserves_both_files() {
    let inner = MockFs::default();
    inner.add_volume("/c", vol(1, 100_000, true), Bin::Yes);
    inner.mkdir("/c/s1");
    inner.mkdir("/c/s2");
    inner.mkdir("/c/dst");
    // Store NFC in s1 and a distinct file under a non-colliding key in s2; feed NFD path into Job.
    let nfc_src = "/c/s1/caf\u{00E9}.txt";
    let nfd_src = "/c/s2/cafe\u{0301}.txt";
    inner.put_file(nfc_src, b"nfc-bytes", false, false);
    // For the wrapped FS, both NFC and NFD fold to NFC in `/c/dst`, so put NFD directly in `s2` with raw key.
    inner.put_file(nfd_src, b"nfd-bytes", false, false);

    // Override only destination folding by testing through a thin FS that folds NFC/NFD inside `/c/dst`.
    struct DstFoldFs(MockFs);
    impl DstFoldFs {
        fn fold(&self, p: &Path) -> PathBuf {
            if p.parent() == Some(Path::new("/c/dst"))
                && let Some(name) = p.file_name().map(|n| n.to_string_lossy())
                && name.contains("e\u{0301}")
            {
                return Path::new("/c/dst").join(name.replace("e\u{0301}", "\u{00E9}"));
            }
            p.to_path_buf()
        }
    }
    impl Fs for DstFoldFs {
        fn meta(&self, p: &Path) -> io::Result<Meta> { self.0.meta(&self.fold(p)) }
        fn list(&self, f: &Path) -> io::Result<Vec<Entry>> { self.0.list(&self.fold(f)) }
        fn real_path(&self, p: &Path) -> io::Result<PathBuf> { self.0.real_path(&self.fold(p)) }
        fn volume(&self, p: &Path) -> io::Result<Volume> { self.0.volume(&self.fold(p)) }
        fn create_folder(&self, p: &Path) -> io::Result<()> { self.0.create_folder(&self.fold(p)) }
        fn copy_file_hashed(&self, f: &Path, t: &Path, tick: Tick) -> io::Result<[u8; 32]> { self.0.copy_file_hashed(f, &self.fold(t), tick) }
        fn sync_and_hash_uncached(&self, p: &Path, tick: Tick) -> io::Result<[u8; 32]> { self.0.sync_and_hash_uncached(&self.fold(p), tick) }
        fn copy_link(&self, f: &Path, t: &Path) -> io::Result<()> { self.0.copy_link(f, &self.fold(t)) }
        fn finish(&self, p: &Path, like: &Meta) -> io::Result<()> { self.0.finish(&self.fold(p), like) }
        fn rename_new(&self, f: &Path, t: &Path) -> io::Result<()> { self.0.rename_new(f, &self.fold(t)) }
        fn replace(&self, f: &Path, t: &Path) -> io::Result<()> { self.0.replace(f, &self.fold(t)) }
        fn set_readonly(&self, p: &Path, ro: bool) -> io::Result<()> { self.0.set_readonly(&self.fold(p), ro) }
        fn remove_file(&self, p: &Path) -> io::Result<()> { self.0.remove_file(&self.fold(p)) }
        fn remove_link(&self, p: &Path, r: ReparseKind) -> io::Result<()> { self.0.remove_link(&self.fold(p), r) }
        fn remove_folder(&self, p: &Path) -> io::Result<()> { self.0.remove_folder(&self.fold(p)) }
        fn bin(&self, p: &Path) -> Bin { self.0.bin(&self.fold(p)) }
        fn recycle(&self, p: &Path) -> io::Result<()> { self.0.recycle(&self.fold(p)) }
    }

    let fs = DstFoldFs(inner);
    let cancel = AtomicBool::new(false);
    let rep = ops::run(
        &fs,
        Job::Move {
            sources: vec![PathBuf::from(nfc_src), PathBuf::from(nfd_src)],
            dest_dir: PathBuf::from("/c/dst"),
            windows_rules: true,
        },
        &cancel,
        &mut |q| match q {
            Question::Conflict { .. } => Answer::Replace { apply_all: true },
            _ => Answer::Cancel,
        },
        &mut |_| true,
    );
    assert_eq!(rep.completed, 2);
    assert_eq!(
        file_payloads(&fs.0, "/c/dst"),
        vec![("caf\u{00E9} (2).txt".into(), b"nfd-bytes".to_vec()), ("caf\u{00E9}.txt".into(), b"nfc-bytes".to_vec())]
    );
    assert_eq!(rep.renamed.len(), 1);
    assert_eq!(rep.renamed[0].to, Path::new("/c/dst").join("cafe\u{0301} (2).txt"));
}

// issue: KE-012
#[test]
fn ke_012_x1_merge_folder_keeps_colliding_files_and_symlinks() {
    let fs = MockFs::default();
    fs.add_volume("/c", vol(1, 100_000, true), Bin::Yes);
    fs.mkdir("/c/s1");
    fs.mkdir("/c/s2");
    fs.mkdir("/c/dst");
    fs.mkdir("/c/s1/dir");
    fs.mkdir("/c/s2/dir");
    fs.mkdir("/c/dst/dir");

    fs.put_file("/c/s1/dir/only1.txt", b"only-1", false, false);
    fs.put_file("/c/s2/dir/only2.txt", b"only-2", false, false);
    fs.put_file("/c/s1/dir/dup.txt", b"dup-1", false, false);
    fs.put_file("/c/s2/dir/dup.txt", b"dup-2", false, false);
    fs.put_link("/c/s1/dir/sym", "/target-one", ReparseKind::Symlink);
    fs.put_link("/c/s2/dir/sym", "/target-two", ReparseKind::Symlink);

    let cancel = AtomicBool::new(false);
    let rep = ops::run(
        &fs,
        Job::Copy {
            sources: vec![PathBuf::from("/c/s1/dir"), PathBuf::from("/c/s2/dir")],
            dest_dir: PathBuf::from("/c/dst"),
            windows_rules: true,
        },
        &cancel,
        &mut |q| match q {
            Question::Conflict { .. } => Answer::Replace { apply_all: true },
            _ => Answer::Cancel,
        },
        &mut |_| true,
    );
    assert!(rep.skipped.is_empty());
    // Folders merged into /c/dst/dir (no /c/dst/dir (2)).
    assert!(!fs.exists("/c/dst/dir (2)"));
    assert_eq!(fs.read("/c/dst/dir/only1.txt").as_deref(), Some(&b"only-1"[..]));
    assert_eq!(fs.read("/c/dst/dir/only2.txt").as_deref(), Some(&b"only-2"[..]));
    // Colliding file preserved.
    assert_eq!(fs.read("/c/dst/dir/dup.txt").as_deref(), Some(&b"dup-1"[..]));
    assert_eq!(fs.read("/c/dst/dir/dup (2).txt").as_deref(), Some(&b"dup-2"[..]));
    // Colliding symlink preserved with distinct targets.
    let s = fs.state.lock().unwrap();
    let t1 = s.nodes.get(Path::new("/c/dst/dir/sym")).and_then(|n| n.target.clone());
    let t2 = s.nodes.get(Path::new("/c/dst/dir/sym (2)")).and_then(|n| n.target.clone());
    assert_eq!(t1, Some(PathBuf::from("/target-one")));
    assert_eq!(t2, Some(PathBuf::from("/target-two")));
    assert_eq!(rep.renamed.len(), 2);
    assert!(rep.renamed.iter().any(|r| r.to == Path::new("/c/dst/dir").join("dup (2).txt")));
    assert!(rep.renamed.iter().any(|r| r.to == Path::new("/c/dst/dir").join("sym (2)")));
}

// issue: KE-012
#[test]
fn ke_012_x1_skip_all_stays_skip() {
    let fs = MockFs::default();
    fs.add_volume("/c", vol(1, 100_000, true), Bin::Yes);
    fs.mkdir("/c/s1");
    fs.mkdir("/c/s2");
    fs.mkdir("/c/dst");
    fs.put_file("/c/dst/existing.txt", b"keep-me", false, false);
    fs.put_file("/c/s1/existing.txt", b"new-existing", false, false);
    fs.put_file("/c/s1/dup.txt", b"first-dup", false, false);
    fs.put_file("/c/s2/dup.txt", b"second-dup", false, false);

    let cancel = AtomicBool::new(false);
    let rep = ops::run(
        &fs,
        Job::Copy {
            sources: vec![
                PathBuf::from("/c/s1/existing.txt"),
                PathBuf::from("/c/s1/dup.txt"),
                PathBuf::from("/c/s2/dup.txt"),
            ],
            dest_dir: PathBuf::from("/c/dst"),
            windows_rules: true,
        },
        &cancel,
        &mut |q| match q {
            Question::Conflict { .. } => Answer::Skip { apply_all: true },
            _ => Answer::Cancel,
        },
        &mut |_| true,
    );
    assert_eq!(fs.read("/c/dst/existing.txt").as_deref(), Some(&b"keep-me"[..]));
    assert_eq!(fs.read("/c/dst/dup.txt").as_deref(), Some(&b"first-dup"[..]));
    assert!(!fs.exists("/c/dst/dup (2).txt"));
    assert_eq!(rep.skipped.len(), 2);
    assert!(rep.skipped.iter().all(|s| s.reason == SkipReason::UserSkipped));
    assert!(rep.renamed.is_empty());
}

// issue: KE-012
#[test]
fn ke_012_x1_no_file_id_fallback_preserves_both_files() {
    let inner = MockFs::default();
    inner.add_volume("/c", vol(1, 100_000, true), Bin::Yes);
    inner.mkdir("/c/s1");
    inner.mkdir("/c/s2");
    inner.mkdir("/c/dst");
    inner.put_file("/c/s1/Report.pdf", b"upper", false, false);
    inner.put_file("/c/s2/report.pdf", b"lower", false, false);
    let mut fs = WrappedFs::new(inner);
    fs.strip_file_ids = true;

    let cancel = AtomicBool::new(false);
    let rep = ops::run(
        &fs,
        Job::Move {
            sources: vec![PathBuf::from("/c/s1/Report.pdf"), PathBuf::from("/c/s2/report.pdf")],
            dest_dir: PathBuf::from("/c/dst"),
            windows_rules: true,
        },
        &cancel,
        &mut |q| match q {
            Question::Conflict { .. } => Answer::Replace { apply_all: true },
            _ => Answer::Cancel,
        },
        &mut |_| true,
    );
    assert_eq!(rep.completed, 2);
    assert!(fs.exists("/c/dst/Report.pdf"));
    assert!(fs.exists("/c/dst/report (2).pdf"));
    assert_eq!(fs.read("/c/dst/Report.pdf").as_deref(), Some(&b"upper"[..]));
    assert_eq!(fs.read("/c/dst/report (2).pdf").as_deref(), Some(&b"lower"[..]));
    assert_eq!(rep.renamed.len(), 1);
    assert_eq!(rep.renamed[0].to, Path::new("/c/dst").join("report (2).pdf"));
}

// issue: KE-012
#[test]
fn proof_move_same_volume_two_folders_same_name() {
    for all in [true, false] {
        let fs = MockFs::default();
        fs.add_volume("/c", vol(1, 100_000, true), Bin::Yes);
        for d in ["/c/s1", "/c/s2", "/c/dst", "/c/s1/dir", "/c/s2/dir"] {
            fs.mkdir(d);
        }
        fs.put_file("/c/s1/dir/dup.txt", b"dup-1", false, false);
        fs.put_file("/c/s2/dir/dup.txt", b"dup-2", false, false);
        let cancel = AtomicBool::new(false);
        let rep = ops::run(
            &fs,
            Job::Move {
                sources: vec![PathBuf::from("/c/s1/dir"), PathBuf::from("/c/s2/dir")],
                dest_dir: PathBuf::from("/c/dst"),
                windows_rules: true,
            },
            &cancel,
            &mut |q| match q {
                Question::Conflict { .. } => Answer::Replace { apply_all: all },
                _ => Answer::Cancel,
            },
            &mut |_| true,
        );
        assert_eq!(
            file_payloads(&fs, "/c/dst/dir"),
            vec![("dup (2).txt".into(), b"dup-2".to_vec()), ("dup.txt".into(), b"dup-1".to_vec())],
            "apply_all={all}: one file was lost"
        );
        assert!(rep.skipped.is_empty(), "apply_all={all}");
        assert_eq!(rep.renamed.len(), 1, "apply_all={all}");
        assert_eq!(rep.renamed[0].to, Path::new("/c/dst/dir").join("dup (2).txt"));
    }
}

// issue: KE-012
#[test]
fn ke_012_s1_move_same_volume_nested_two_levels_deep() {
    let fs = MockFs::default();
    fs.add_volume("/c", vol(1, 100_000, true), Bin::Yes);
    for d in [
        "/c/s1",
        "/c/s2",
        "/c/dst",
        "/c/s1/dir",
        "/c/s1/dir/a",
        "/c/s1/dir/a/b",
        "/c/s2/dir",
        "/c/s2/dir/a",
        "/c/s2/dir/a/b",
    ] {
        fs.mkdir(d);
    }
    fs.put_file("/c/s1/dir/a/b/dup.txt", b"nested-1", false, false);
    fs.put_file("/c/s2/dir/a/b/dup.txt", b"nested-2", false, false);

    let cancel = AtomicBool::new(false);
    let rep = ops::run(
        &fs,
        Job::Move {
            sources: vec![PathBuf::from("/c/s1/dir"), PathBuf::from("/c/s2/dir")],
            dest_dir: PathBuf::from("/c/dst"),
            windows_rules: true,
        },
        &cancel,
        &mut |q| match q {
            Question::Conflict { .. } => Answer::Replace { apply_all: true },
            _ => Answer::Cancel,
        },
        &mut |_| true,
    );
    assert!(rep.skipped.is_empty());
    assert_eq!(
        file_payloads(&fs, "/c/dst/dir/a/b"),
        vec![("dup (2).txt".into(), b"nested-2".to_vec()), ("dup.txt".into(), b"nested-1".to_vec())]
    );
    assert_eq!(rep.renamed.len(), 1);
    assert_eq!(rep.renamed[0].to, Path::new("/c/dst/dir/a/b").join("dup (2).txt"));
}

// issue: KE-012
#[test]
fn ke_012_s1_move_same_volume_colliding_symlink_inside_folders() {
    let fs = MockFs::default();
    fs.add_volume("/c", vol(1, 100_000, true), Bin::Yes);
    for d in ["/c/s1", "/c/s2", "/c/dst", "/c/s1/dir", "/c/s2/dir"] {
        fs.mkdir(d);
    }
    fs.put_link("/c/s1/dir/lnk", "/target-one", ReparseKind::Symlink);
    fs.put_link("/c/s2/dir/lnk", "/target-two", ReparseKind::Symlink);

    let cancel = AtomicBool::new(false);
    let rep = ops::run(
        &fs,
        Job::Move {
            sources: vec![PathBuf::from("/c/s1/dir"), PathBuf::from("/c/s2/dir")],
            dest_dir: PathBuf::from("/c/dst"),
            windows_rules: true,
        },
        &cancel,
        &mut |q| match q {
            Question::Conflict { .. } => Answer::Replace { apply_all: true },
            _ => Answer::Cancel,
        },
        &mut |_| true,
    );
    assert!(rep.skipped.is_empty());
    let s = fs.state.lock().unwrap();
    assert_eq!(
        s.nodes.get(Path::new("/c/dst/dir/lnk")).and_then(|n| n.target.clone()),
        Some(PathBuf::from("/target-one"))
    );
    assert_eq!(
        s.nodes.get(Path::new("/c/dst/dir/lnk (2)")).and_then(|n| n.target.clone()),
        Some(PathBuf::from("/target-two"))
    );
    assert_eq!(rep.renamed.len(), 1);
    assert_eq!(rep.renamed[0].to, Path::new("/c/dst/dir").join("lnk (2)"));
}

// issue: KE-012
#[test]
fn ke_012_s1_move_same_volume_two_folders_without_file_ids() {
    let inner = MockFs::default();
    inner.add_volume("/c", vol(1, 100_000, true), Bin::Yes);
    for d in ["/c/s1", "/c/s2", "/c/dst", "/c/s1/dir", "/c/s2/dir"] {
        inner.mkdir(d);
    }
    inner.put_file("/c/s1/dir/dup.txt", b"no-id-1", false, false);
    inner.put_file("/c/s2/dir/dup.txt", b"no-id-2", false, false);
    let mut fs = WrappedFs::new(inner);
    fs.strip_file_ids = true;

    let cancel = AtomicBool::new(false);
    let rep = ops::run(
        &fs,
        Job::Move {
            sources: vec![PathBuf::from("/c/s1/dir"), PathBuf::from("/c/s2/dir")],
            dest_dir: PathBuf::from("/c/dst"),
            windows_rules: true,
        },
        &cancel,
        &mut |q| match q {
            Question::Conflict { .. } => Answer::Replace { apply_all: true },
            _ => Answer::Cancel,
        },
        &mut |_| true,
    );
    assert!(rep.skipped.is_empty());
    assert_eq!(
        file_payloads(&fs.inner, "/c/dst/dir"),
        vec![("dup (2).txt".into(), b"no-id-2".to_vec()), ("dup.txt".into(), b"no-id-1".to_vec())]
    );
    assert_eq!(rep.renamed.len(), 1);
    assert_eq!(rep.renamed[0].to, Path::new("/c/dst/dir").join("dup (2).txt"));
}

// issue: KE-012
#[test]
fn ke_012_s1_move_same_volume_three_colliding_folders() {
    let fs = MockFs::default();
    fs.add_volume("/c", vol(1, 100_000, true), Bin::Yes);
    for d in ["/c/s1", "/c/s2", "/c/s3", "/c/dst", "/c/s1/dir", "/c/s2/dir", "/c/s3/dir"] {
        fs.mkdir(d);
    }
    fs.put_file("/c/s1/dir/dup.txt", b"one", false, false);
    fs.put_file("/c/s2/dir/dup.txt", b"two", false, false);
    fs.put_file("/c/s3/dir/dup.txt", b"three", false, false);

    let cancel = AtomicBool::new(false);
    let rep = ops::run(
        &fs,
        Job::Move {
            sources: vec![
                PathBuf::from("/c/s1/dir"),
                PathBuf::from("/c/s2/dir"),
                PathBuf::from("/c/s3/dir"),
            ],
            dest_dir: PathBuf::from("/c/dst"),
            windows_rules: true,
        },
        &cancel,
        &mut |q| match q {
            Question::Conflict { .. } => Answer::Replace { apply_all: true },
            _ => Answer::Cancel,
        },
        &mut |_| true,
    );
    assert!(rep.skipped.is_empty());
    assert_eq!(
        file_payloads(&fs, "/c/dst/dir"),
        vec![
            ("dup (2).txt".into(), b"two".to_vec()),
            ("dup (3).txt".into(), b"three".to_vec()),
            ("dup.txt".into(), b"one".to_vec()),
        ]
    );
    assert_eq!(rep.renamed.len(), 2);
}

// issue: KE-012
#[test]
fn ke_012_s1_control_preexisting_destination_file_still_prompts_and_replaces() {
    let fs = MockFs::default();
    fs.add_volume("/c", vol(1, 100_000, true), Bin::Yes);
    for d in [
        "/c/s1",
        "/c/dst",
        "/c/dst/dir",
        "/c/s1/dir",
        "/c/s1/whole",
        "/c/s2",
        "/c/s2/whole",
    ] {
        fs.mkdir(d);
    }
    // Pre-existing destination file under /c/dst/dir.
    fs.put_file("/c/dst/dir/pre.txt", b"before-job", false, false);
    fs.put_file("/c/s1/dir/pre.txt", b"replacement", false, false);
    // Whole-moved colliding folder in the same job must NOT suppress prompt for /c/dst/dir/pre.txt.
    fs.put_file("/c/s1/whole/dup.txt", b"w1", false, false);
    fs.put_file("/c/s2/whole/dup.txt", b"w2", false, false);

    let cancel = AtomicBool::new(false);
    let mut prompted_pre = 0usize;
    let rep = ops::run(
        &fs,
        Job::Move {
            sources: vec![
                PathBuf::from("/c/s1/whole"),
                PathBuf::from("/c/s2/whole"),
                PathBuf::from("/c/s1/dir"),
            ],
            dest_dir: PathBuf::from("/c/dst"),
            windows_rules: true,
        },
        &cancel,
        &mut |q| match q {
            Question::Conflict { target_name, .. } => {
                if target_name == "pre.txt" {
                    prompted_pre += 1;
                }
                Answer::Replace { apply_all: false }
            }
            _ => Answer::Cancel,
        },
        &mut |_| true,
    );
    assert!(rep.skipped.is_empty());
    assert_eq!(prompted_pre, 1, "pre-existing destination file must still prompt");
    assert_eq!(fs.read("/c/dst/dir/pre.txt").as_deref(), Some(&b"replacement"[..]));
    assert_eq!(
        file_payloads(&fs, "/c/dst/whole"),
        vec![("dup (2).txt".into(), b"w2".to_vec()), ("dup.txt".into(), b"w1".to_vec())]
    );
    assert_eq!(rep.renamed.len(), 1);
    assert_eq!(rep.renamed[0].to, Path::new("/c/dst/whole").join("dup (2).txt"));
}
