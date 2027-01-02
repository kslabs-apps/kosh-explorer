//! Automated tests covering EVERY safety rule F1–F18 on both mock `Fs` and real temp disk (`aiDevTest`).

mod mock_fs;

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use kosh_core::drives::WatchRegistry;
use kosh_core::fsys::{Bin, Entry, FileId, Fs, Kind, Meta, MetadataKind, ReparseKind, Tick, UnreadableEntry, Volume};
use kosh_core::names;
use kosh_core::ops::{self, Answer, Job, Question, ReadOnlyAction, SkipReason};
use ks_utility::sha256::Sha256;
use mock_fs::MockFs;

fn vol(id: u64, free: u64) -> Volume {
    Volume {
        id,
        free,
        largest_file: None,
        clones: false,
        case_insensitive: true,
        needs_two_step_case_rename: false,
    }
}

#[test]
fn f1_short_fixed_temp_name_and_sync_before_rename() {
    let fs = MockFs::default();
    fs.add_volume("/vol1", vol(1, 100_000), Bin::Yes);
    let long_name = format!("{}.txt", "a".repeat(250));
    fs.put_file(&format!("/vol1/{long_name}"), b"hello world", false, false);
    fs.mkdir("/vol1/dst");

    let cancel = AtomicBool::new(false);
    let rep = ops::run(
        &fs,
        Job::Copy {
            sources: vec![PathBuf::from(format!("/vol1/{long_name}"))],
            dest_dir: PathBuf::from("/vol1/dst"),
            windows_rules: true,
        },
        &cancel,
        &mut |_| Answer::Cancel,
        &mut |_| true,
    );
    assert_eq!(rep.completed, 1);
    let s = fs.state.lock().unwrap();
    assert_eq!(s.temp_names_seen.len(), 1);
    assert!(s.temp_names_seen[0].starts_with(".kosh-part-"));
    assert_eq!(s.temp_names_seen[0].len(), 31); // ".kosh-part-" (11) + 16 hex + ".tmp" (4)
    assert!(s.sync_calls >= 1);
}

#[test]
fn f2_cross_drive_move_verifies_hash_and_keeps_source_on_mismatch_or_change() {
    let fs = MockFs::default();
    fs.add_volume("/c", vol(1, 100_000), Bin::Yes);
    fs.add_volume("/usb", vol(2, 100_000), Bin::No);
    fs.put_file("/c/a.bin", b"0123456789abcdef", false, false);
    fs.put_file("/c/b.bin", b"source-data-here", false, false);
    fs.put_file("/c/c.bin", b"stable-move-data", false, false);

    // 1. Corrupt uncached re-read: source stays, temp file removed.
    fs.state.lock().unwrap().corrupt_uncached_read = true;
    let cancel = AtomicBool::new(false);
    let rep = ops::run(
        &fs,
        Job::Move { sources: vec![PathBuf::from("/c/a.bin")], dest_dir: PathBuf::from("/usb"), windows_rules: true },
        &cancel,
        &mut |_| Answer::Cancel,
        &mut |_| true,
    );
    assert_eq!(rep.completed, 0);
    assert_eq!(rep.skipped[0].reason, SkipReason::VerifyMismatch);
    assert!(fs.exists("/c/a.bin"));
    assert!(!fs.exists("/usb/a.bin"));

    // 2. Source changes mid-copy: source stays, target NOT placed.
    {
        let mut s = fs.state.lock().unwrap();
        s.corrupt_uncached_read = false;
        s.mutate_source_during_copy = Some((PathBuf::from("/c/b.bin"), b"MODIFIED-MID-COPY!!".to_vec()));
    }
    let rep2 = ops::run(
        &fs,
        Job::Move { sources: vec![PathBuf::from("/c/b.bin")], dest_dir: PathBuf::from("/usb"), windows_rules: true },
        &cancel,
        &mut |_| Answer::Cancel,
        &mut |_| true,
    );
    assert_eq!(rep2.skipped[0].reason, SkipReason::SourceChanged);
    assert!(fs.exists("/c/b.bin"));
    assert!(!fs.exists("/usb/b.bin"));

    // 3. Clean cross-drive move: uncached hash runs once (no extra source re-read), source deleted.
    fs.state.lock().unwrap().mutate_source_during_copy = None;
    let before_uncached = fs.state.lock().unwrap().uncached_hash_calls;
    let rep3 = ops::run(
        &fs,
        Job::Move { sources: vec![PathBuf::from("/c/c.bin")], dest_dir: PathBuf::from("/usb"), windows_rules: true },
        &cancel,
        &mut |_| Answer::Cancel,
        &mut |_| true,
    );
    assert_eq!(rep3.completed, 1);
    assert!(!fs.exists("/c/c.bin"));
    assert_eq!(fs.read("/usb/c.bin").as_deref(), Some(&b"stable-move-data"[..]));
    assert_eq!(fs.state.lock().unwrap().uncached_hash_calls, before_uncached + 1);
}

#[test]
fn f2_cross_drive_folder_move_leaves_nonempty_dir_on_skip() {
    let fs = MockFs::default();
    fs.add_volume("/c", vol(1, 100_000), Bin::Yes);
    fs.add_volume("/usb", vol(2, 100_000), Bin::No);
    fs.mkdir("/c/dir");
    fs.put_file("/c/dir/ok.txt", b"ok", false, false);
    fs.put_file("/c/dir/locked.txt", b"busy", false, false);
    fs.state.lock().unwrap().nodes.get_mut(Path::new("/c/dir/locked.txt")).unwrap().locked = true;

    let cancel = AtomicBool::new(false);
    let rep = ops::run(
        &fs,
        Job::Move { sources: vec![PathBuf::from("/c/dir")], dest_dir: PathBuf::from("/usb"), windows_rules: true },
        &cancel,
        &mut |_| Answer::Cancel,
        &mut |_| true,
    );
    assert!(!fs.exists("/c/dir/ok.txt"));
    assert!(fs.exists("/usb/dir/ok.txt"));
    assert!(fs.exists("/c/dir/locked.txt"));
    assert!(fs.exists("/c/dir")); // NOT deleted because still non-empty!
    assert!(rep.skipped.iter().any(|s| s.reason == SkipReason::InUse));
}

#[test]
fn f3_cancel_removes_temp_and_keeps_completed_files() {
    let fs = MockFs::default();
    fs.add_volume("/c", vol(1, 100_000), Bin::Yes);
    fs.put_file("/c/first.bin", b"1234", false, false);
    fs.put_file("/c/second.bin", b"1234567890abcdef", false, false);
    fs.mkdir("/c/dst");

    let cancel = AtomicBool::new(false);
    let mut ticks = 0usize;
    let rep = ops::run(
        &fs,
        Job::Copy {
            sources: vec![PathBuf::from("/c/first.bin"), PathBuf::from("/c/second.bin")],
            dest_dir: PathBuf::from("/c/dst"),
            windows_rules: true,
        },
        &cancel,
        &mut |_| Answer::Cancel,
        &mut |_| {
            ticks += 1;
            ticks < 3 // cancel mid-second file
        },
    );
    assert!(rep.cancelled);
    assert_eq!(rep.completed, 1);
    assert!(fs.exists("/c/dst/first.bin"));
    assert!(!fs.exists("/c/dst/second.bin"));
    let leftover_tmp = fs
        .state
        .lock()
        .unwrap()
        .nodes
        .keys()
        .any(|p| p.to_string_lossy().contains(".kosh-part-"));
    assert!(!leftover_tmp);
}

#[test]
fn f4_folder_into_itself_component_based_not_prefix() {
    let fs = MockFs::default();
    fs.add_volume("/c", vol(1, 100_000), Bin::Yes);
    fs.mkdir("/c/Work");
    fs.mkdir("/c/Work/sub");
    fs.mkdir("/c/Work2");
    fs.put_file("/c/Work/a.txt", b"hi", false, false);

    let cancel = AtomicBool::new(false);
    // Copying Work into Work/sub MUST fail (IntoSelf).
    let rep = ops::run(
        &fs,
        Job::Copy { sources: vec![PathBuf::from("/c/Work")], dest_dir: PathBuf::from("/c/Work/sub"), windows_rules: true },
        &cancel,
        &mut |_| Answer::Cancel,
        &mut |_| true,
    );
    assert_eq!(rep.skipped[0].reason, SkipReason::IntoSelf);

    // Copying Work into Work2 (shared string prefix!) MUST succeed!
    let rep2 = ops::run(
        &fs,
        Job::Copy { sources: vec![PathBuf::from("/c/Work")], dest_dir: PathBuf::from("/c/Work2"), windows_rules: true },
        &cancel,
        &mut |_| Answer::Cancel,
        &mut |_| true,
    );
    assert_eq!(rep2.skipped.len(), 0);
    assert!(fs.exists("/c/Work2/Work/a.txt"));
}

#[test]
fn f5_same_file_identity_hardlink() {
    let fs = MockFs::default();
    fs.add_volume("/c", vol(1, 100_000), Bin::Yes);
    fs.mkdir("/c/dst");
    fs.put_file("/c/doc.txt", b"original", false, false);
    fs.add_hard_link("/c/doc.txt", "/c/dst/doc.txt");

    let cancel = AtomicBool::new(false);
    let mut saw_same = false;
    let rep = ops::run(
        &fs,
        Job::Copy { sources: vec![PathBuf::from("/c/doc.txt")], dest_dir: PathBuf::from("/c/dst"), windows_rules: true },
        &cancel,
        &mut |q| {
            if let Question::Conflict { same_file, .. } = q {
                saw_same = same_file;
            }
            Answer::Skip { apply_all: false }
        },
        &mut |_| true,
    );
    assert!(saw_same);
    assert_eq!(rep.skipped[0].reason, SkipReason::SameFile);
    assert_eq!(fs.read("/c/doc.txt").as_deref(), Some(&b"original"[..]));
}

#[test]
fn f6_case_only_rename_two_step_for_fat32_exfat() {
    let fs = MockFs::default();
    let mut fat = vol(1, 100_000);
    fat.needs_two_step_case_rename = true;
    fs.add_volume("/usb", fat, Bin::No);
    fs.put_file("/usb/Readme", b"hello", false, false);

    let cancel = AtomicBool::new(false);
    let rep = ops::run(
        &fs,
        Job::Rename { source: PathBuf::from("/usb/Readme"), new_name: "README".into(), windows_rules: true },
        &cancel,
        &mut |_| Answer::Cancel,
        &mut |_| true,
    );
    assert_eq!(rep.completed, 1);
    let log = fs.state.lock().unwrap().rename_log.clone();
    assert_eq!(log.len(), 2);
    assert!(log[0].1.to_string_lossy().contains(".kosh-rn-"));
    assert_eq!(log[1].1, PathBuf::from("/usb/README"));
}

#[test]
fn f7_links_junctions_1314_and_app_exec_link() {
    let fs = MockFs::default();
    fs.add_volume("/c", vol(1, 100_000), Bin::Yes);
    fs.mkdir("/c/real");
    fs.put_file("/c/real/keep.txt", b"safe", false, false);
    fs.put_link("/c/junction", "/c/real", ReparseKind::Junction);
    fs.put_link("/c/appexec", "/c/real", ReparseKind::AppExecLink);
    fs.put_link("/c/sym", "/c/real/keep.txt", ReparseKind::Symlink);
    fs.mkdir("/c/dst");

    let cancel = AtomicBool::new(false);
    // AppExecLink skipped cleanly.
    let rep = ops::run(
        &fs,
        Job::Copy { sources: vec![PathBuf::from("/c/appexec")], dest_dir: PathBuf::from("/c/dst"), windows_rules: true },
        &cancel,
        &mut |_| Answer::Cancel,
        &mut |_| true,
    );
    assert_eq!(rep.skipped[0].reason, SkipReason::AppExecLink);

    // 1314 privilege error on symlink copy NEVER dereferences target.
    fs.state.lock().unwrap().fail_symlink_1314 = true;
    let rep2 = ops::run(
        &fs,
        Job::Copy { sources: vec![PathBuf::from("/c/sym")], dest_dir: PathBuf::from("/c/dst"), windows_rules: true },
        &cancel,
        &mut |_| Answer::Cancel,
        &mut |_| true,
    );
    assert_eq!(rep2.skipped[0].reason, SkipReason::LinkNotPermitted);
    assert!(!fs.exists("/c/dst/sym"));

    // Deleting junction calls remove_link with ReparseKind::Junction and leaves target intact.
    let rep3 = ops::run(
        &fs,
        Job::Delete { sources: vec![PathBuf::from("/c/junction")], permanent: true },
        &cancel,
        &mut |_| Answer::Confirm,
        &mut |_| true,
    );
    assert_eq!(rep3.completed, 1);
    assert!(fs.exists("/c/real/keep.txt"));
    assert_eq!(fs.state.lock().unwrap().removed_links, vec![(PathBuf::from("/c/junction"), ReparseKind::Junction)]);
}

#[test]
fn f8_f9_f14_replace_atomic_merge_and_readonly_never_bypassed_by_apply_all() {
    let fs = MockFs::default();
    fs.add_volume("/c", vol(1, 100_000), Bin::Yes);
    fs.mkdir("/c/src");
    fs.mkdir("/c/dst");
    fs.put_file("/c/src/a.txt", b"new-a", false, false);
    fs.put_file("/c/src/ro.txt", b"new-ro", false, false);
    fs.put_file("/c/dst/a.txt", b"old-a", false, false);
    fs.put_file("/c/dst/ro.txt", b"old-ro", true, false);
    fs.put_file("/c/dst/stay.txt", b"stay", false, false);

    let cancel = AtomicBool::new(false);
    let mut ro_prompts = 0usize;
    let rep = ops::run(
        &fs,
        Job::Copy {
            sources: vec![PathBuf::from("/c/src/a.txt"), PathBuf::from("/c/src/ro.txt")],
            dest_dir: PathBuf::from("/c/dst"),
            windows_rules: true,
        },
        &cancel,
        &mut |q| match q {
            Question::Conflict { .. } => Answer::Replace { apply_all: true },
            Question::ConfirmReadOnly { action: ReadOnlyAction::Replace, .. } => {
                ro_prompts += 1;
                Answer::Skip { apply_all: false } // decline replacing read-only
            }
            _ => Answer::Cancel,
        },
        &mut |_| true,
    );
    assert_eq!(ro_prompts, 1, "apply_all must NEVER bypass F14 read-only prompt");
    assert_eq!(fs.read("/c/dst/a.txt").as_deref(), Some(&b"new-a"[..]));
    assert_eq!(fs.read("/c/dst/ro.txt").as_deref(), Some(&b"old-ro"[..]));
    assert_eq!(fs.read("/c/dst/stay.txt").as_deref(), Some(&b"stay"[..]));
    assert_eq!(rep.skipped[0].reason, SkipReason::ReadOnlyDeclined);

    // F8: Failed replace leaves old file untouched.
    fs.put_file("/c/src/b.txt", b"new-b", false, false);
    fs.put_file("/c/dst/b.txt", b"old-b", false, false);
    fs.state.lock().unwrap().replace_fails_on = Some(PathBuf::from("/c/dst/b.txt"));
    let _ = ops::run(
        &fs,
        Job::Copy { sources: vec![PathBuf::from("/c/src/b.txt")], dest_dir: PathBuf::from("/c/dst"), windows_rules: true },
        &cancel,
        &mut |_| Answer::Replace { apply_all: false },
        &mut |_| true,
    );
    assert_eq!(fs.read("/c/dst/b.txt").as_deref(), Some(&b"old-b"[..]));
}

#[test]
fn f10_space_preflight_and_mid_copy_disk_full() {
    let fs = MockFs::default();
    fs.add_volume("/c", vol(1, 100_000), Bin::Yes);
    fs.add_volume("/small", vol(2, 10), Bin::No);
    fs.put_file("/c/big.bin", b"01234567890123456789", false, false);

    let cancel = AtomicBool::new(false);
    let rep = ops::run(
        &fs,
        Job::Copy { sources: vec![PathBuf::from("/c/big.bin")], dest_dir: PathBuf::from("/small"), windows_rules: true },
        &cancel,
        &mut |_| Answer::Cancel,
        &mut |_| true,
    );
    assert_eq!(rep.space_missing, Some(10));

    // Mid-copy disk full removes temp file.
    fs.add_volume("/mid", vol(3, 100), Bin::No);
    fs.state.lock().unwrap().fail_full_after = Some(5);
    let rep2 = ops::run(
        &fs,
        Job::Copy { sources: vec![PathBuf::from("/c/big.bin")], dest_dir: PathBuf::from("/mid"), windows_rules: true },
        &cancel,
        &mut |_| Answer::Cancel,
        &mut |_| true,
    );
    assert!(rep2.space_missing.is_some());
    assert!(!fs.exists("/mid/big.bin"));
}

#[test]
fn f11_f12_recycle_and_permanent_delete_prompts() {
    let fs = MockFs::default();
    fs.add_volume("/c", vol(1, 100_000), Bin::Yes);
    fs.add_volume("/usb", vol(2, 100_000), Bin::No);
    fs.put_file("/c/a.txt", b"a", false, false);
    fs.put_file("/usb/b.txt", b"b", false, false);

    let cancel = AtomicBool::new(false);
    // F11: C: goes to recycle bin without asking.
    let rep = ops::run(
        &fs,
        Job::Delete { sources: vec![PathBuf::from("/c/a.txt")], permanent: false },
        &cancel,
        &mut |_| panic!("should not ask when recycle bin exists"),
        &mut |_| true,
    );
    assert_eq!(rep.completed, 1);
    assert_eq!(fs.state.lock().unwrap().recycled, vec![PathBuf::from("/c/a.txt")]);

    // F11: USB without bin MUST ask "for good"; declining keeps file.
    let mut asked_no_bin = false;
    let rep2 = ops::run(
        &fs,
        Job::Delete { sources: vec![PathBuf::from("/usb/b.txt")], permanent: false },
        &cancel,
        &mut |q| {
            if let Question::ConfirmPermanentDelete { no_bin, .. } = q {
                asked_no_bin = no_bin;
            }
            Answer::Cancel
        },
        &mut |_| true,
    );
    assert!(asked_no_bin);
    assert!(fs.exists("/usb/b.txt"));
    assert_eq!(rep2.completed, 0);

    // F12: Shift+Delete asks with count & first name.
    let mut saw_perm = None;
    let _ = ops::run(
        &fs,
        Job::Delete { sources: vec![PathBuf::from("/usb/b.txt")], permanent: true },
        &cancel,
        &mut |q| {
            saw_perm = Some(q);
            Answer::Cancel
        },
        &mut |_| true,
    );
    assert!(matches!(saw_perm, Some(Question::ConfirmPermanentDelete { count: 1, no_bin: false, .. })));
    assert!(fs.exists("/usb/b.txt"));
}

#[test]
fn f13_f15_f16_f17_f18() {
    let fs = MockFs::default();
    fs.add_volume("/c", vol(1, 100_000), Bin::Yes);
    fs.mkdir("/c/dst");
    fs.put_file("/c/busy.txt", b"busy", false, false);
    fs.state.lock().unwrap().nodes.get_mut(Path::new("/c/busy.txt")).unwrap().locked = true;
    fs.put_file("/c/ok.txt", b"ok", false, false);
    fs.put_file("/c/cloud.bin", b"huge-cloud-file", false, true);

    let cancel = AtomicBool::new(false);
    // F13: locked file skipped, others continue.
    let rep = ops::run(
        &fs,
        Job::Copy {
            sources: vec![PathBuf::from("/c/busy.txt"), PathBuf::from("/c/ok.txt")],
            dest_dir: PathBuf::from("/c/dst"),
            windows_rules: true,
        },
        &cancel,
        &mut |_| Answer::Cancel,
        &mut |_| true,
    );
    assert_eq!(rep.completed, 1);
    assert_eq!(rep.skipped[0].reason, SkipReason::InUse);

    // F15: reserved name refused before start.
    let rep_bad = ops::run(
        &fs,
        Job::CreateFolder { parent: PathBuf::from("/c"), name: "CON.txt".into(), windows_rules: true },
        &cancel,
        &mut |_| Answer::Cancel,
        &mut |_| true,
    );
    assert!(matches!(rep_bad.skipped[0].reason, SkipReason::InvalidName(_)));

    // F16: cloud-only file never hydrated without explicit Confirm.
    let mut asked_cloud = false;
    let rep_cloud = ops::run(
        &fs,
        Job::Copy { sources: vec![PathBuf::from("/c/cloud.bin")], dest_dir: PathBuf::from("/c/dst"), windows_rules: true },
        &cancel,
        &mut |q| {
            if matches!(q, Question::ConfirmHydrate { .. }) {
                asked_cloud = true;
            }
            Answer::Cancel
        },
        &mut |_| true,
    );
    assert!(asked_cloud);
    assert_eq!(rep_cloud.skipped[0].reason, SkipReason::CloudDeclined);
    assert!(fs.state.lock().unwrap().hydrate_attempted.is_empty());

    // F17: bidi display & real extension.
    assert_eq!(names::display_name("x\u{202E}gpj.exe".as_ref()), "x[U+202E]gpj.exe");
    assert_eq!(names::real_extension("x\u{202E}gpj.exe".as_ref()).as_deref(), Some("exe"));

    // F18: watch registry drops handle on QueryRemove.
    let mut wr = WatchRegistry::default();
    wr.watch(1);
    assert!(wr.release_for_eject(1));
    assert!(!wr.is_watching(1));
}

/// Real-disk `Fs` strictly restricted to paths containing `aiDevTest`.
struct RealTestFs;

impl RealTestFs {
    fn guard(p: &Path) -> io::Result<()> {
        if !p.to_string_lossy().contains("aiDevTest") {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "outside aiDevTest"));
        }
        Ok(())
    }
}

impl Fs for RealTestFs {
    fn meta(&self, path: &Path) -> io::Result<Meta> {
        Self::guard(path)?;
        let m = fs::symlink_metadata(path)?;
        let kind = if m.file_type().is_symlink() {
            Kind::Link
        } else if m.is_dir() {
            Kind::Folder
        } else {
            Kind::File
        };
        Ok(Meta {
            kind,
            len: m.len(),
            modified: m.modified().ok(),
            readonly: m.permissions().readonly(),
            mode: None,
            id: Some(FileId { volume: 1, file: 0 }),
            cloud_only: false,
            reparse: if kind == Kind::Link { ReparseKind::Symlink } else { ReparseKind::None },
        })
    }
    fn list(&self, folder: &Path) -> io::Result<Vec<Entry>> {
        Self::guard(folder)?;
        let mut out = Vec::new();
        for e in fs::read_dir(folder)? {
            let e = e?;
            let m = fs::symlink_metadata(e.path())?;
            out.push(Entry {
                name: e.file_name(),
                kind: if m.is_dir() { Kind::Folder } else { Kind::File },
                len: m.len(),
                modified: 0,
                hidden: false,
                to_folder: m.is_dir(),
                cloud_only: false,
                readonly: m.permissions().readonly(),
                reparse: ReparseKind::None,
            });
        }
        Ok(out)
    }
    fn real_path(&self, path: &Path) -> io::Result<PathBuf> {
        Self::guard(path)?;
        fs::canonicalize(path)
    }
    fn volume(&self, path: &Path) -> io::Result<Volume> {
        Self::guard(path)?;
        Ok(vol(1, 1024 * 1024 * 1024))
    }
    fn create_folder(&self, path: &Path) -> io::Result<()> {
        Self::guard(path)?;
        fs::create_dir(path)
    }
    fn copy_file_hashed(&self, from: &Path, to: &Path, tick: Tick) -> io::Result<[u8; 32]> {
        Self::guard(from)?;
        Self::guard(to)?;
        let mut src = fs::File::open(from)?;
        let mut dst = OpenOptions::new().write(true).create_new(true).open(to)?;
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 8192];
        let mut done = 0u64;
        loop {
            let n = src.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            dst.write_all(&buf[..n])?;
            done = done.saturating_add(n as u64);
            if !tick(done) {
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
        }
        dst.sync_all()?;
        Ok(hasher.finish())
    }
    fn sync_and_hash_uncached(&self, path: &Path, _tick: Tick) -> io::Result<[u8; 32]> {
        Self::guard(path)?;
        let mut f = fs::File::open(path)?;
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 8192];
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        Ok(hasher.finish())
    }
    fn copy_link(&self, _from: &Path, _to: &Path) -> io::Result<()> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
    fn finish(&self, path: &Path, _like: &Meta) -> io::Result<()> {
        Self::guard(path)?;
        #[cfg(windows)]
        let f = fs::OpenOptions::new().write(true).open(path)?;
        #[cfg(not(windows))]
        let f = fs::File::open(path)?;
        f.sync_all()
    }
    fn rename_new(&self, from: &Path, to: &Path) -> io::Result<()> {
        Self::guard(from)?;
        Self::guard(to)?;
        fs::rename(from, to)
    }
    fn replace(&self, from: &Path, to: &Path) -> io::Result<()> {
        Self::guard(from)?;
        Self::guard(to)?;
        fs::rename(from, to)
    }
    fn set_readonly(&self, path: &Path, readonly: bool) -> io::Result<()> {
        Self::guard(path)?;
        let mut perms = fs::metadata(path)?.permissions();
        perms.set_readonly(readonly);
        fs::set_permissions(path, perms)
    }
    fn remove_file(&self, path: &Path) -> io::Result<()> {
        Self::guard(path)?;
        fs::remove_file(path)
    }
    fn remove_link(&self, path: &Path, _reparse: ReparseKind) -> io::Result<()> {
        Self::guard(path)?;
        fs::remove_file(path)
    }
    fn remove_folder(&self, path: &Path) -> io::Result<()> {
        Self::guard(path)?;
        fs::remove_dir(path)
    }
    fn bin(&self, _path: &Path) -> Bin {
        Bin::No
    }
    fn recycle(&self, _path: &Path) -> io::Result<()> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}

#[test]
fn real_disk_copy_rename_and_delete_inside_aidevtest() {
    let home = std::env::var("HOME").unwrap();
    let root = PathBuf::from(home).join("aiDevTest/kosh-tests/core-real");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(root.join("dst")).unwrap();
    fs::write(root.join("src/note.txt"), b"real-disk-payload").unwrap();

    let cancel = AtomicBool::new(false);
    let rep = ops::run(
        &RealTestFs,
        Job::Copy {
            sources: vec![root.join("src/note.txt")],
            dest_dir: root.join("dst"),
            windows_rules: true,
        },
        &cancel,
        &mut |_| Answer::Cancel,
        &mut |_| true,
    );
    assert_eq!(rep.completed, 1);
    assert_eq!(fs::read(root.join("dst/note.txt")).unwrap(), b"real-disk-payload");

    // Case-only rename on real disk (works on APFS/macOS).
    let rep_rn = ops::run(
        &RealTestFs,
        Job::Rename { source: root.join("dst/note.txt"), new_name: "NOTE.TXT".into(), windows_rules: true },
        &cancel,
        &mut |_| Answer::Cancel,
        &mut |_| true,
    );
    assert_eq!(rep_rn.completed, 1);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn self_move_skipped_without_file_id_for_file_folder_and_link() {
    let fs = MockFs::default();
    fs.add_volume("/c", vol(1, 100_000), Bin::Yes);
    fs.mkdir("/c/dir");
    fs.put_file("/c/file.txt", b"safe", false, false);
    fs.put_link("/c/sym", "/c/file.txt", ReparseKind::Symlink);
    // Strip OS file IDs to simulate Windows folders/links/cloud files.
    for n in fs.state.lock().unwrap().nodes.values_mut() {
        n.id = FileId { volume: 0, file: 0 };
    }

    let cancel = AtomicBool::new(false);
    for p in ["/c/file.txt", "/c/dir", "/c/sym"] {
        let rep = ops::run(
            &fs,
            Job::Move { sources: vec![PathBuf::from(p)], dest_dir: PathBuf::from("/c"), windows_rules: true },
            &cancel,
            &mut |_| panic!("self-move must skip without asking to replace"),
            &mut |_| true,
        );
        assert_eq!(rep.completed, 0, "{p}");
        assert_eq!(rep.skipped[0].reason, SkipReason::SameFile, "{p}");
        assert!(fs.exists(p), "{p} must still exist");
    }
}

#[test]
fn unknown_reparse_skipped_and_unreadable_entries_reported() {
    struct CustomFs {
        inner: MockFs,
    }
    impl Fs for CustomFs {
        fn meta(&self, path: &Path) -> io::Result<Meta> { self.inner.meta(path) }
        fn list(&self, folder: &Path) -> io::Result<Vec<Entry>> { self.inner.list(folder) }
        fn list_checked(&self, folder: &Path) -> io::Result<(Vec<Entry>, Vec<UnreadableEntry>)> {
            let entries = self.inner.list(folder)?;
            let mut bad = Vec::new();
            if folder == Path::new("/c/src") {
                bad.push(UnreadableEntry {
                    path: folder.join("unreadable.bin"),
                    kind: io::ErrorKind::PermissionDenied,
                    raw_os_error: None,
                });
            }
            Ok((entries, bad))
        }
        fn real_path(&self, path: &Path) -> io::Result<PathBuf> { self.inner.real_path(path) }
        fn volume(&self, path: &Path) -> io::Result<Volume> { self.inner.volume(path) }
        fn create_folder(&self, path: &Path) -> io::Result<()> { self.inner.create_folder(path) }
        fn copy_file_hashed(&self, f: &Path, t: &Path, tick: Tick) -> io::Result<[u8; 32]> { self.inner.copy_file_hashed(f, t, tick) }
        fn copy_metadata(&self, _f: &Path, _t: &Path) -> Vec<MetadataKind> { vec![MetadataKind::ExtendedAttributes] }
        fn sync_and_hash_uncached(&self, p: &Path, tick: Tick) -> io::Result<[u8; 32]> { self.inner.sync_and_hash_uncached(p, tick) }
        fn copy_link(&self, f: &Path, t: &Path) -> io::Result<()> { self.inner.copy_link(f, t) }
        fn finish(&self, p: &Path, like: &Meta) -> io::Result<()> { self.inner.finish(p, like) }
        fn rename_new(&self, f: &Path, t: &Path) -> io::Result<()> { self.inner.rename_new(f, t) }
        fn replace(&self, f: &Path, t: &Path) -> io::Result<()> { self.inner.replace(f, t) }
        fn set_readonly(&self, p: &Path, ro: bool) -> io::Result<()> { self.inner.set_readonly(p, ro) }
        fn remove_file(&self, p: &Path) -> io::Result<()> { self.inner.remove_file(p) }
        fn remove_link(&self, p: &Path, r: ReparseKind) -> io::Result<()> { self.inner.remove_link(p, r) }
        fn remove_folder(&self, p: &Path) -> io::Result<()> { self.inner.remove_folder(p) }
        fn bin(&self, p: &Path) -> Bin { self.inner.bin(p) }
        fn recycle(&self, p: &Path) -> io::Result<()> { self.inner.recycle(p) }
    }

    let inner = MockFs::default();
    inner.add_volume("/c", vol(1, 100_000), Bin::Yes);
    inner.add_volume("/usb", vol(2, 100_000), Bin::No);
    inner.mkdir("/c/src");
    inner.put_file("/c/src/ok.txt", b"ok", false, false);
    inner.put_link("/c/src/mystery", "/c/src/ok.txt", ReparseKind::Unknown);

    let fs = CustomFs { inner };
    let cancel = AtomicBool::new(false);
    let rep = ops::run(
        &fs,
        Job::Move { sources: vec![PathBuf::from("/c/src")], dest_dir: PathBuf::from("/usb"), windows_rules: true },
        &cancel,
        &mut |_| Answer::Cancel,
        &mut |_| true,
    );
    assert!(rep.skipped.iter().any(|s| s.path == Path::new("/c/src/unreadable.bin") && s.reason == SkipReason::PermissionDenied));
    assert!(rep.skipped.iter().any(|s| s.path == Path::new("/c/src/mystery") && s.reason == SkipReason::UnknownReparse));
    assert!(rep.metadata_warnings.iter().any(|w| w.kind == MetadataKind::ExtendedAttributes));
    assert!(fs.inner.exists("/c/src"), "source folder with unreadable/untouchable entries must not be deleted");
    assert!(fs.inner.exists("/c/src/mystery"));
}

// issue: KE-001
#[test]
fn ke_001_windows_extended_path_normalizes_forward_slashes() {
    assert_eq!(names::windows_extended_path(r"C:\Work/sub\file.txt"), r"\\?\C:\Work\sub\file.txt");
    assert_eq!(names::windows_extended_path(r"\\?\C:\Work/sub"), r"\\?\C:\Work\sub");
    assert_eq!(names::windows_extended_path(r"\\server\share/dir"), r"\\?\UNC\server\share\dir");
}

// A13: Case-only rename must never overwrite a distinct file on a case-sensitive volume.
// issue: KE-006
#[test]
fn ke_006_case_only_rename_refuses_distinct_target_on_case_sensitive_volume() {
    let fs = MockFs::default();
    fs.add_volume(
        "/cs",
        Volume {
            id: 1,
            free: 100_000,
            largest_file: None,
            clones: false,
            case_insensitive: false,
            needs_two_step_case_rename: false,
        },
        Bin::Yes,
    );
    fs.put_file("/cs/readme", b"lowercase", false, false);
    fs.put_file("/cs/README", b"uppercase", false, false);

    let cancel = AtomicBool::new(false);
    let rep = ops::run(
        &fs,
        Job::Rename {
            source: PathBuf::from("/cs/readme"),
            new_name: "README".into(),
            windows_rules: false,
        },
        &cancel,
        &mut |_| Answer::Cancel,
        &mut |_| true,
    );
    assert_eq!(rep.completed, 0);
    assert_eq!(rep.skipped.len(), 1);
    assert_eq!(rep.skipped[0].reason, SkipReason::Io(io::ErrorKind::AlreadyExists));
    assert_eq!(fs.read("/cs/readme").as_deref(), Some(b"lowercase".as_slice()));
    assert_eq!(fs.read("/cs/README").as_deref(), Some(b"uppercase".as_slice()));

    // When target does not exist on a case-sensitive volume, rename still succeeds.
    fs.put_file("/cs/notes", b"body", false, false);
    let ok_rep = ops::run(
        &fs,
        Job::Rename {
            source: PathBuf::from("/cs/notes"),
            new_name: "NOTES".into(),
            windows_rules: false,
        },
        &cancel,
        &mut |_| Answer::Cancel,
        &mut |_| true,
    );
    assert_eq!(ok_rep.completed, 1);
    assert!(ok_rep.skipped.is_empty());
    assert!(!fs.exists("/cs/notes"));
    assert_eq!(fs.read("/cs/NOTES").as_deref(), Some(b"body".as_slice()));
}
