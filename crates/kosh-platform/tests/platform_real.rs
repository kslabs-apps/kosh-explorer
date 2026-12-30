//! Platform tests strictly inside `~/aiDevTest/kosh-tests/`.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use kosh_core::ops::{self, Answer, Job};
use kosh_platform::{RealFs, assert_ai_dev_test_path};

#[test]
fn ai_dev_test_guard_refuses_other_paths() {
    assert!(assert_ai_dev_test_path("/Users/someone/Documents".as_ref()).is_err());
    assert!(assert_ai_dev_test_path("/Users/someone/aiDevTest/ok".as_ref()).is_ok());
}

#[test]
fn real_fs_copy_and_nocache_verify_inside_aidevtest() {
    let home = std::env::var("HOME").unwrap();
    let root = PathBuf::from(home).join(format!("aiDevTest/kosh-tests/platform-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(root.join("dst")).unwrap();
    fs::write(root.join("src/sample.bin"), vec![42u8; 64 * 1024]).unwrap();

    let fs_impl = RealFs;
    let cancel = AtomicBool::new(false);
    let rep = ops::run(
        &fs_impl,
        Job::Copy {
            sources: vec![root.join("src/sample.bin")],
            dest_dir: root.join("dst"),
            windows_rules: true,
        },
        &cancel,
        &mut |_| Answer::Cancel,
        &mut |_| true,
    );
    assert_eq!(rep.completed, 1);
    assert_eq!(fs::read(root.join("dst/sample.bin")).unwrap().len(), 64 * 1024);

    #[cfg(target_os = "macos")]
    assert!(kosh_platform::is_macos_nocache_supported());

    // Direct F2 uncached hash call succeeds cleanly.
    use kosh_core::fsys::Fs;
    let h1 = fs_impl.sync_and_hash_uncached(&root.join("dst/sample.bin"), &mut |_| true).unwrap();
    let h2 = kosh_core::sha256::Sha256::digest(&vec![42u8; 64 * 1024]);
    assert_eq!(h1, h2);

    let _ = fs::remove_dir_all(&root);
}
