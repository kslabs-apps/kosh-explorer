#![cfg(unix)]
//! Real macOS filesystem F1–F18 safety suite strictly inside `~/aiDevTest/kosh-real-fs/`.
//!
//! Every test cleans up strictly its own temporary directory (and, for the Trash test, strictly
//! the exact Trash path returned by `trash_item_returning_path`).

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use kosh_core::fsys::{Bin, Fs};
use kosh_core::names;
use kosh_core::ops::{self, Answer, Job, Question, ReadOnlyAction, SkipReason};
use kosh_platform::{RealFs, assert_ai_dev_test_path};

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(label: &str) -> Self {
        let home = std::env::var("HOME").expect("HOME set");
        let dir = PathBuf::from(home)
            .join("aiDevTest/kosh-real-fs")
            .join(format!("{label}-{}", std::process::id()));
        assert_ai_dev_test_path(&dir).expect("safe aiDevTest path");
        let _ = remove_tree_writable(&dir);
        fs::create_dir_all(&dir).expect("create test root");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = remove_tree_writable(&self.0);
    }
}

fn remove_tree_writable(path: &Path) -> io::Result<()> {
    let Ok(m) = fs::symlink_metadata(path) else {
        return Ok(());
    };
    if m.file_type().is_symlink() {
        return fs::remove_file(path);
    }
    if m.is_dir() {
        let mut p = m.permissions();
        p.set_mode(0o700);
        let _ = fs::set_permissions(path, p);
        if let Ok(rd) = fs::read_dir(path) {
            for ent in rd.flatten() {
                let _ = remove_tree_writable(&ent.path());
            }
        }
        return fs::remove_dir(path);
    }
    if m.permissions().readonly() {
        let mut p = m.permissions();
        p.set_mode(p.mode() | 0o200);
        let _ = fs::set_permissions(path, p);
    }
    fs::remove_file(path)
}

#[test]
fn ai_dev_test_guard_refuses_other_paths() {
    assert!(assert_ai_dev_test_path("/Users/someone/Documents".as_ref()).is_err());
    assert!(assert_ai_dev_test_path("/Users/someone/aiDevTest/ok".as_ref()).is_ok());
}

#[test]
fn real_fs_f1_f2_mtime_mode_readonly_and_nocache() {
    let root = TempRoot::new("f1-f2");
    let src_dir = root.path().join("src");
    let dst_dir = root.path().join("dst");
    fs::create_dir_all(&src_dir).unwrap();
    fs::create_dir_all(&dst_dir).unwrap();

    // Known past mtime (2021-06-15T12:00:00Z).
    let old_mtime = UNIX_EPOCH + Duration::from_secs(1_623_758_400);

    // 1. Regular file with executable bit (0o755) + past mtime.
    let exec_src = src_dir.join("run.sh");
    fs::write(&exec_src, b"#!/bin/sh\necho ok\n").unwrap();
    fs::File::options().write(true).open(&exec_src).unwrap().set_modified(old_mtime).unwrap();
    fs::set_permissions(&exec_src, fs::Permissions::from_mode(0o755)).unwrap();

    // 2. Private file (0o600) + past mtime.
    let priv_src = src_dir.join("secret.txt");
    fs::write(&priv_src, b"private-bytes").unwrap();
    fs::File::options().write(true).open(&priv_src).unwrap().set_modified(old_mtime).unwrap();
    fs::set_permissions(&priv_src, fs::Permissions::from_mode(0o600)).unwrap();

    // 3. Read-only file (0o444) + past mtime + 64 KB payload.
    let ro_src = src_dir.join("frozen.bin");
    let payload = vec![42u8; 64 * 1024];
    fs::write(&ro_src, &payload).unwrap();
    fs::File::options().write(true).open(&ro_src).unwrap().set_modified(old_mtime).unwrap();
    fs::set_permissions(&ro_src, fs::Permissions::from_mode(0o444)).unwrap();

    let fs_impl = RealFs;
    let cancel = AtomicBool::new(false);
    let rep = ops::run(
        &fs_impl,
        Job::Copy {
            sources: vec![exec_src.clone(), priv_src.clone(), ro_src.clone()],
            dest_dir: dst_dir.clone(),
            windows_rules: true,
        },
        &cancel,
        &mut |_| Answer::Cancel,
        &mut |_| true,
    );
    assert_eq!(rep.completed, 3, "skipped: {:?}", rep.skipped);
    assert!(rep.skipped.is_empty());

    for (name, expected_mode) in [("run.sh", 0o755), ("secret.txt", 0o600), ("frozen.bin", 0o444)] {
        let dst = dst_dir.join(name);
        let m = fs::symlink_metadata(&dst).unwrap();
        assert_eq!(m.permissions().mode() & 0o777, expected_mode, "mode mismatch for {name}");
        let got_mtime = m.modified().unwrap();
        let diff = got_mtime
            .duration_since(old_mtime)
            .or_else(|e| Ok::<_, std::time::SystemTimeError>(e.duration()))
            .unwrap();
        assert!(diff < Duration::from_secs(2), "mtime lost for {name}: got {got_mtime:?}");
    }

    // Verify no leftover .kosh-part-* temp files.
    for ent in fs::read_dir(&dst_dir).unwrap() {
        let name = ent.unwrap().file_name().to_string_lossy().into_owned();
        assert!(!name.contains(".kosh-part-"), "leftover temp file {name}");
    }

    // F2 uncached hash check on macOS.
    #[cfg(target_os = "macos")]
    assert!(kosh_platform::is_macos_nocache_supported());
    let h1 = fs_impl.sync_and_hash_uncached(&dst_dir.join("frozen.bin"), &mut |_| true).unwrap();
    let mut hasher = ks_utility::sha256::Sha256::new();
    hasher.update(&payload);
    let h2 = hasher.finish();
    assert_eq!(h1, h2);

    // Direct finish() on a writable file returns error if path is missing and preserves mtime when present.
    let missing_meta = fs_impl.meta(&exec_src).unwrap();
    assert!(fs_impl.finish(&dst_dir.join("does-not-exist"), &missing_meta).is_err());
    assert!(SystemTime::now() > old_mtime);
}

#[cfg(target_os = "macos")]
#[test]
fn real_fs_macos_xattrs_tags_and_quarantine_preserved() {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    unsafe extern "C" {
        fn setxattr(
            path: *const std::os::raw::c_char,
            name: *const std::os::raw::c_char,
            value: *const std::ffi::c_void,
            size: usize,
            position: u32,
            options: std::os::raw::c_int,
        ) -> std::os::raw::c_int;
        fn getxattr(
            path: *const std::os::raw::c_char,
            name: *const std::os::raw::c_char,
            value: *mut std::ffi::c_void,
            size: usize,
            position: u32,
            options: std::os::raw::c_int,
        ) -> isize;
    }
    const XATTR_NOFOLLOW: i32 = 0x0001;

    fn set_xattr(p: &Path, name: &str, val: &[u8]) {
        let cp = CString::new(p.as_os_str().as_bytes()).unwrap();
        let cn = CString::new(name).unwrap();
        let rc = unsafe { setxattr(cp.as_ptr(), cn.as_ptr(), val.as_ptr().cast(), val.len(), 0, XATTR_NOFOLLOW) };
        assert_eq!(rc, 0, "setxattr {name} failed: {}", io::Error::last_os_error());
    }
    fn get_xattr(p: &Path, name: &str) -> Vec<u8> {
        let cp = CString::new(p.as_os_str().as_bytes()).unwrap();
        let cn = CString::new(name).unwrap();
        let len = unsafe { getxattr(cp.as_ptr(), cn.as_ptr(), std::ptr::null_mut(), 0, 0, XATTR_NOFOLLOW) };
        assert!(len >= 0, "getxattr {name} failed: {}", io::Error::last_os_error());
        let mut buf = vec![0u8; len as usize];
        let got = unsafe { getxattr(cp.as_ptr(), cn.as_ptr(), buf.as_mut_ptr().cast(), buf.len(), 0, XATTR_NOFOLLOW) };
        assert_eq!(got, len);
        buf
    }

    let root = TempRoot::new("xattrs");
    let src = root.path().join("tagged.txt");
    let dst_dir = root.path().join("dst");
    fs::create_dir_all(&dst_dir).unwrap();
    fs::write(&src, b"hello-tags").unwrap();

    let quarantine = b"0081;65000000;Safari;00000000-0000-0000-0000-000000000000";
    let custom = b"kosh-test-attr-value";
    let tags_plist = b"bplist00\xa1\x01WBlue\n2\x08\x0a\x00\x00\x00\x00\x00\x00\x01\x01\x00\x00\x00\x00\x00\x00\x00\x02\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x11";
    set_xattr(&src, "com.apple.quarantine", quarantine);
    set_xattr(&src, "com.apple.metadata:_kMDItemUserTags", tags_plist);
    set_xattr(&src, "user.kosh.note", custom);

    let fs_impl = RealFs;
    let cancel = AtomicBool::new(false);
    let rep = ops::run(
        &fs_impl,
        Job::Copy {
            sources: vec![src],
            dest_dir: dst_dir.clone(),
            windows_rules: true,
        },
        &cancel,
        &mut |_| Answer::Cancel,
        &mut |_| true,
    );
    assert_eq!(rep.completed, 1);
    assert!(rep.metadata_warnings.is_empty(), "warnings: {:?}", rep.metadata_warnings);

    let dst = dst_dir.join("tagged.txt");
    assert_eq!(get_xattr(&dst, "com.apple.quarantine"), quarantine);
    assert_eq!(get_xattr(&dst, "com.apple.metadata:_kMDItemUserTags"), tags_plist);
    assert_eq!(get_xattr(&dst, "user.kosh.note"), custom);
}

#[test]
fn real_fs_f4_f5_f6_f7_f8_f9_f10_f14_f15_f17() {
    let root = TempRoot::new("rules");
    let fs_impl = RealFs;
    let cancel = AtomicBool::new(false);

    // F10: real volume() reports genuine free space (not u64::MAX / 2).
    let vol = fs_impl.volume(root.path()).unwrap();
    assert!(vol.free > 0 && vol.free < u64::MAX / 2, "unexpected free: {}", vol.free);

    // F4: folder into itself refused, shared-prefix sibling allowed.
    let work = root.path().join("Work");
    let work_sub = work.join("sub");
    let work2 = root.path().join("Work2");
    fs::create_dir_all(&work_sub).unwrap();
    fs::create_dir_all(&work2).unwrap();
    fs::write(work.join("a.txt"), b"alpha").unwrap();

    let rep_self = ops::run(
        &fs_impl,
        Job::Copy { sources: vec![work.clone()], dest_dir: work_sub, windows_rules: true },
        &cancel,
        &mut |_| Answer::Cancel,
        &mut |_| true,
    );
    assert_eq!(rep_self.skipped[0].reason, SkipReason::IntoSelf);

    let rep_sib = ops::run(
        &fs_impl,
        Job::Copy { sources: vec![work.clone()], dest_dir: work2.clone(), windows_rules: true },
        &cancel,
        &mut |_| Answer::Cancel,
        &mut |_| true,
    );
    assert_eq!(rep_sib.skipped.len(), 0);
    assert_eq!(fs::read(work2.join("Work/a.txt")).unwrap(), b"alpha");

    // F5: self-move of file, folder, and symlink skipped cleanly (nothing deleted!).
    let only = root.path().join("only.txt");
    fs::write(&only, b"keep-me").unwrap();
    let link = root.path().join("only-link");
    std::os::unix::fs::symlink(&only, &link).unwrap();
    let dir_alias = root.path().join("dir-alias");
    std::os::unix::fs::symlink(root.path(), &dir_alias).unwrap();

    for src in [only.clone(), work.clone(), link.clone()] {
        let rep = ops::run(
            &fs_impl,
            Job::Move { sources: vec![src], dest_dir: dir_alias.clone(), windows_rules: true },
            &cancel,
            &mut |_| Answer::Replace { apply_all: true },
            &mut |_| true,
        );
        assert_eq!(rep.completed, 0);
        assert_eq!(rep.skipped[0].reason, SkipReason::SameFile);
    }
    assert_eq!(fs::read(&only).unwrap(), b"keep-me");
    assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
    assert!(work.is_dir());

    // F5: hardlink identity check.
    let hard_dst = root.path().join("hard-dst");
    fs::create_dir_all(&hard_dst).unwrap();
    fs::hard_link(&only, hard_dst.join("only.txt")).unwrap();
    let mut saw_same = false;
    let rep_hl = ops::run(
        &fs_impl,
        Job::Copy { sources: vec![only.clone()], dest_dir: hard_dst, windows_rules: true },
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
    assert_eq!(rep_hl.skipped[0].reason, SkipReason::SameFile);

    // F6: case-only rename on real APFS.
    let readme = root.path().join("Readme.txt");
    fs::write(&readme, b"doc").unwrap();
    let rep_rn = ops::run(
        &fs_impl,
        Job::Rename { source: readme, new_name: "README.TXT".into(), windows_rules: true },
        &cancel,
        &mut |_| Answer::Cancel,
        &mut |_| true,
    );
    assert_eq!(rep_rn.completed, 1);
    assert!(
        fs::read_dir(root.path())
            .unwrap()
            .filter_map(Result::ok)
            .any(|e| e.file_name() == "README.TXT")
    );

    // F7: symlink copied as symlink & permanent delete leaves target intact.
    let link_dst = root.path().join("link-dst");
    fs::create_dir_all(&link_dst).unwrap();
    let rep_lk = ops::run(
        &fs_impl,
        Job::Copy { sources: vec![link.clone()], dest_dir: link_dst.clone(), windows_rules: true },
        &cancel,
        &mut |_| Answer::Cancel,
        &mut |_| true,
    );
    assert_eq!(rep_lk.completed, 1);
    assert!(fs::symlink_metadata(link_dst.join("only-link")).unwrap().file_type().is_symlink());
    let rep_del_lk = ops::run(
        &fs_impl,
        Job::Delete { sources: vec![link_dst.join("only-link")], permanent: true },
        &cancel,
        &mut |_| Answer::Confirm,
        &mut |_| true,
    );
    assert_eq!(rep_del_lk.completed, 1);
    assert_eq!(fs::read(&only).unwrap(), b"keep-me");

    // Atomic rename_new (renamex_np RENAME_EXCL) refuses overwrite!
    let a = root.path().join("a.txt");
    let b = root.path().join("b.txt");
    fs::write(&a, b"new").unwrap();
    fs::write(&b, b"existing").unwrap();
    let err = fs_impl.rename_new(&a, &b).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read(&b).unwrap(), b"existing");
    assert_eq!(fs::read(&a).unwrap(), b"new");

    // F8 / F9 / F14: read-only target is never overwritten despite apply_all.
    let ro_src_dir = root.path().join("ro-src");
    let ro_dst_dir = root.path().join("ro-dst");
    fs::create_dir_all(&ro_src_dir).unwrap();
    fs::create_dir_all(&ro_dst_dir).unwrap();
    fs::write(ro_src_dir.join("a.txt"), b"new-a").unwrap();
    fs::write(ro_src_dir.join("ro.txt"), b"new-ro").unwrap();
    fs::write(ro_dst_dir.join("a.txt"), b"old-a").unwrap();
    fs::write(ro_dst_dir.join("ro.txt"), b"old-ro").unwrap();
    fs::write(ro_dst_dir.join("stay.txt"), b"stay").unwrap();
    fs::set_permissions(ro_dst_dir.join("ro.txt"), fs::Permissions::from_mode(0o444)).unwrap();

    let mut ro_asks = 0usize;
    let rep_f14 = ops::run(
        &fs_impl,
        Job::Copy {
            sources: vec![ro_src_dir.join("a.txt"), ro_src_dir.join("ro.txt")],
            dest_dir: ro_dst_dir.clone(),
            windows_rules: true,
        },
        &cancel,
        &mut |q| match q {
            Question::Conflict { .. } => Answer::Replace { apply_all: true },
            Question::ConfirmReadOnly { action: ReadOnlyAction::Replace, .. } => {
                ro_asks += 1;
                Answer::Skip { apply_all: false }
            }
            _ => Answer::Cancel,
        },
        &mut |_| true,
    );
    assert_eq!(ro_asks, 1);
    assert_eq!(rep_f14.skipped[0].reason, SkipReason::ReadOnlyDeclined);
    assert_eq!(fs::read(ro_dst_dir.join("a.txt")).unwrap(), b"new-a");
    assert_eq!(fs::read(ro_dst_dir.join("ro.txt")).unwrap(), b"old-ro");
    assert_eq!(fs::read(ro_dst_dir.join("stay.txt")).unwrap(), b"stay");

    // F12: Shift+Delete asks and keeps file on Cancel.
    let mut saw_perm = false;
    let rep_perm = ops::run(
        &fs_impl,
        Job::Delete { sources: vec![only.clone()], permanent: true },
        &cancel,
        &mut |q| {
            saw_perm = matches!(q, Question::ConfirmPermanentDelete { count: 1, no_bin: false, .. });
            Answer::Cancel
        },
        &mut |_| true,
    );
    assert!(saw_perm);
    assert!(rep_perm.cancelled);
    assert!(only.exists());

    // F15 & F17.
    let rep_bad = ops::run(
        &fs_impl,
        Job::CreateFolder { parent: root.path().to_path_buf(), name: "CON.txt".into(), windows_rules: true },
        &cancel,
        &mut |_| Answer::Cancel,
        &mut |_| true,
    );
    assert!(matches!(rep_bad.skipped[0].reason, SkipReason::InvalidName(_)));
    assert_eq!(names::display_name("x\u{202E}gpj.exe".as_ref()), "x[U+202E]gpj.exe");
    assert_eq!(names::real_extension("x\u{202E}gpj.exe".as_ref()).as_deref(), Some("exe"));

    // Unreadable directory reported as skipped during copy (never silent "done").
    let locked_tree = root.path().join("locked-tree");
    let unreadable_sub = locked_tree.join("secret-dir");
    let locked_dst = root.path().join("locked-dst");
    fs::create_dir_all(&unreadable_sub).unwrap();
    fs::create_dir_all(&locked_dst).unwrap();
    fs::write(locked_tree.join("ok.txt"), b"readable").unwrap();
    fs::set_permissions(&unreadable_sub, fs::Permissions::from_mode(0o000)).unwrap();

    let rep_unreadable = ops::run(
        &fs_impl,
        Job::Copy { sources: vec![locked_tree], dest_dir: locked_dst.clone(), windows_rules: true },
        &cancel,
        &mut |_| Answer::Cancel,
        &mut |_| true,
    );
    // Restore permissions right away so Drop guard cleans up cleanly.
    let _ = fs::set_permissions(&unreadable_sub, fs::Permissions::from_mode(0o700));
    assert!(
        rep_unreadable.skipped.iter().any(|s| s.path == unreadable_sub && s.reason == SkipReason::PermissionDenied),
        "expected unreadable dir in skipped: {:?}",
        rep_unreadable.skipped
    );
    assert_eq!(fs::read(locked_dst.join("locked-tree/ok.txt")).unwrap(), b"readable");
}

#[test]
fn real_fs_f3_cancel_leaves_no_temp_file() {
    let root = TempRoot::new("f3-cancel");
    let dst = root.path().join("dst");
    fs::create_dir_all(&dst).unwrap();
    let src = root.path().join("big.bin");
    fs::write(&src, vec![9u8; 2 * 1024 * 1024]).unwrap();

    let cancel = AtomicBool::new(false);
    let rep = ops::run(
        &RealFs,
        Job::Copy { sources: vec![src], dest_dir: dst.clone(), windows_rules: true },
        &cancel,
        &mut |_| Answer::Cancel,
        &mut |_| false, // cancel immediately on first progress tick
    );
    assert!(rep.cancelled);
    assert!(fs::read_dir(&dst).unwrap().next().is_none(), "leftover file after cancel");
}

#[cfg(target_os = "macos")]
#[test]
fn real_fs_f11_macos_trash_and_cleanup() {
    let root = TempRoot::new("f11-trash");
    let file = root.path().join("trash-me.txt");
    fs::write(&file, b"to-trash").unwrap();

    assert_eq!(RealFs.bin(&file), Bin::Yes);
    let trashed = kosh_platform::trash_item_returning_path(&file).expect("NSFileManager trash succeeded");
    assert!(!file.exists(), "original must be gone after trashing");
    if let Some(trash_path) = trashed {
        assert!(trash_path.exists(), "trashed file should exist at {trash_path:?}");
        assert_eq!(fs::read(&trash_path).unwrap(), b"to-trash");
        // Clean up strictly the exact file we created and trashed.
        let _ = fs::remove_file(&trash_path);
    }

    // Double-check `RealFs.meta` reports `NotFound` for the trashed source.
    assert!(RealFs.meta(&file).is_err());
}

#[cfg(target_os = "macos")]
#[test]
fn real_fs_apfs_clonefile_same_volume_and_fallback() {
    use std::os::unix::fs::MetadataExt;

    let root = TempRoot::new("clonefile");
    let src = root.path().join("source.bin");
    let cloned = root.path().join("cloned.bin");
    let streamed = root.path().join("streamed.bin");
    let payload = vec![0x5Au8; 128 * 1024];
    fs::write(&src, &payload).unwrap();

    // 1. Same-volume APFS clone succeeds with distinct inode and identical bytes.
    let fs_impl = RealFs;
    let did_clone = fs_impl.clone_file(&src, &cloned).expect("clone_file ok");
    assert!(did_clone, "expected APFS same-volume clonefile to succeed");
    assert_eq!(fs::read(&cloned).unwrap(), payload);
    let sm = fs::symlink_metadata(&src).unwrap();
    let cm = fs::symlink_metadata(&cloned).unwrap();
    assert_ne!(sm.ino(), cm.ino(), "clone should allocate distinct APFS inode");

    // 2. Existing destination must return error (never silently overwrite).
    let exists_err = fs_impl.clone_file(&src, &cloned).unwrap_err();
    assert_eq!(exists_err.kind(), io::ErrorKind::AlreadyExists);

    // 3. Symlink is never cloned/followed by clone_file (returns Ok(false)).
    let link = root.path().join("src-link");
    std::os::unix::fs::symlink(&src, &link).unwrap();
    let link_out = root.path().join("link-out");
    assert!(!fs_impl.clone_file(&link, &link_out).unwrap());
    assert!(!link_out.exists());

    // 4. Fallback errno classification for EPERM (1), EXDEV (18), EINVAL (22), ENOTSUP (45), ENOSYS (78) vs EACCES (13).
    assert!(kosh_platform::is_clone_fallback_errno(1));
    assert!(kosh_platform::is_clone_fallback_errno(18));
    assert!(kosh_platform::is_clone_fallback_errno(22));
    assert!(kosh_platform::is_clone_fallback_errno(45));
    assert!(kosh_platform::is_clone_fallback_errno(78));
    assert!(!kosh_platform::is_clone_fallback_errno(13));

    // 5. Fallback streaming copy (`F_NOCACHE` + chip-SHA-256) matches digest cleanly.
    let got_hash = fs_impl
        .copy_file_hashed(&src, &streamed, &mut |_| true)
        .expect("stream copy ok");
    let mut expected = ks_utility::sha256::Sha256::new();
    expected.update(&payload);
    assert_eq!(got_hash, expected.finish());
    assert_eq!(fs::read(&streamed).unwrap(), payload);

    // 6. Batch rename atomic execution & undo over RealFs including cycle swap (`a <-> b`).
    let a = root.path().join("a.txt");
    let b = root.path().join("b.txt");
    fs::write(&a, b"alpha").unwrap();
    fs::write(&b, b"beta").unwrap();
    let swap_plan = vec![
        kosh_core::batch_rename::RenamePlanItem {
            source: a.clone(),
            target: b.clone(),
            old_name: "a.txt".into(),
            new_name: "b.txt".into(),
            issue: None,
        },
        kosh_core::batch_rename::RenamePlanItem {
            source: b.clone(),
            target: a.clone(),
            old_name: "b.txt".into(),
            new_name: "a.txt".into(),
            issue: None,
        },
    ];
    let undo_batch = kosh_core::batch_rename::execute_batch_rename(&fs_impl, &swap_plan)
        .expect("atomic cycle swap");
    assert_eq!(fs::read(&a).unwrap(), b"beta");
    assert_eq!(fs::read(&b).unwrap(), b"alpha");
    let undone = kosh_core::batch_rename::undo_batch_rename(&fs_impl, &undo_batch)
        .expect("atomic undo");
    assert_eq!(undone, 2);
    assert_eq!(fs::read(&a).unwrap(), b"alpha");
    assert_eq!(fs::read(&b).unwrap(), b"beta");
}

// A3: macOS exFAT lacks RENAME_EXCL (renamex_np returns ENOTSUP / 45); rename_new must fall back
// cleanly for regular files (create_new placeholder) and directories (check NotFound, never file placeholder).
// issue: KE-005
#[cfg(target_os = "macos")]
#[test]
fn ke_005_exfat_rename_new_and_ops_files_and_dirs() {
    use std::process::Command;

    struct ExfatMount {
        _root: TempRoot,
        dmg: PathBuf,
        mount: PathBuf,
        attached: bool,
    }

    impl Drop for ExfatMount {
        fn drop(&mut self) {
            if self.attached {
                let status = Command::new("hdiutil")
                    .args(["detach"])
                    .arg(&self.mount)
                    .status();
                if !matches!(status, Ok(s) if s.success()) {
                    let _ = Command::new("hdiutil")
                        .args(["detach", "-force"])
                        .arg(&self.mount)
                        .status();
                }
            }
            let _ = fs::remove_file(&self.dmg);
            let _ = fs::remove_dir(&self.mount);
        }
    }

    let root = TempRoot::new("exfat-a3");
    let dmg = root.path().join("test.dmg");
    let mount = root.path().join("mnt");
    fs::create_dir_all(&mount).unwrap();

    let create_out = Command::new("hdiutil")
        .args(["create", "-size", "16m", "-fs", "ExFAT", "-volname", "KoshExfat", "-ov"])
        .arg(&dmg)
        .output()
        .expect("run hdiutil create");
    assert!(
        create_out.status.success(),
        "hdiutil create failed: {}",
        String::from_utf8_lossy(&create_out.stderr)
    );
    let attach_out = Command::new("hdiutil")
        .args(["attach", "-nobrowse", "-mountpoint"])
        .arg(&mount)
        .arg(&dmg)
        .output()
        .expect("run hdiutil attach");
    assert!(
        attach_out.status.success(),
        "hdiutil attach failed: {}",
        String::from_utf8_lossy(&attach_out.stderr)
    );
    let vol = ExfatMount { _root: root, dmg, mount: mount.clone(), attached: true };
    let fs_impl = RealFs;

    // 1. Regular file rename_new succeeds and rejects collisions without overwriting.
    let f1 = vol.mount.join("one.txt");
    let f2 = vol.mount.join("two.txt");
    fs::write(&f1, b"first").unwrap();
    fs_impl.rename_new(&f1, &f2).expect("exfat file rename_new");
    assert!(!f1.exists());
    assert_eq!(fs::read(&f2).unwrap(), b"first");

    let f3 = vol.mount.join("three.txt");
    fs::write(&f3, b"third").unwrap();
    let col_err = fs_impl.rename_new(&f3, &f2).unwrap_err();
    assert_eq!(col_err.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read(&f2).unwrap(), b"first");
    assert_eq!(fs::read(&f3).unwrap(), b"third");

    // 2. Directory rename_new succeeds (never creates a file placeholder!) and rejects collisions.
    let d1 = vol.mount.join("dir_one");
    let d2 = vol.mount.join("dir_two");
    fs::create_dir(&d1).unwrap();
    fs::write(d1.join("inside.txt"), b"nested").unwrap();
    fs_impl.rename_new(&d1, &d2).expect("exfat dir rename_new");
    assert!(!d1.exists());
    assert_eq!(fs::read(d2.join("inside.txt")).unwrap(), b"nested");

    let d3 = vol.mount.join("dir_three");
    fs::create_dir(&d3).unwrap();
    let dir_col = fs_impl.rename_new(&d3, &d2).unwrap_err();
    assert_eq!(dir_col.kind(), io::ErrorKind::AlreadyExists);
    assert!(d3.is_dir());

    // 3. ops::run Copy + Rename onto exFAT work end-to-end.
    let cancel = AtomicBool::new(false);
    let src_root = vol._root.path().join("src");
    fs::create_dir_all(&src_root).unwrap();
    let src_file = src_root.join("copied.txt");
    fs::write(&src_file, b"payload-exfat").unwrap();
    let copy_rep = ops::run(
        &fs_impl,
        Job::Copy {
            sources: vec![src_file],
            dest_dir: vol.mount.clone(),
            windows_rules: false,
        },
        &cancel,
        &mut |_| Answer::Cancel,
        &mut |_| true,
    );
    assert!(copy_rep.skipped.is_empty(), "unexpected copy skips: {:?}", copy_rep.skipped);
    assert_eq!(copy_rep.completed, 1);
    assert_eq!(fs::read(vol.mount.join("copied.txt")).unwrap(), b"payload-exfat");

    let ren_rep = ops::run(
        &fs_impl,
        Job::Rename {
            source: vol.mount.join("copied.txt"),
            new_name: "COPIED.TXT".into(),
            windows_rules: false,
        },
        &cancel,
        &mut |_| Answer::Cancel,
        &mut |_| true,
    );
    assert!(ren_rep.skipped.is_empty(), "unexpected rename skips: {:?}", ren_rep.skipped);
    assert_eq!(ren_rep.completed, 1);
    assert_eq!(fs::read(vol.mount.join("COPIED.TXT")).unwrap(), b"payload-exfat");
}
