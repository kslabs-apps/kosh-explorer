#![cfg(unix)]
//! Regression tests for copy/hash progress monotonicity (`C3` / `KE-011`).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use kosh_core::fsys::{Bin, Fs, Meta, ReparseKind, Tick, Volume};
use kosh_core::ops::{self, Answer, Job};
use kosh_platform::{RealFs, assert_ai_dev_test_path};

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(label: &str) -> Self {
        let home = std::env::var("HOME").expect("HOME set");
        let dir = PathBuf::from(home)
            .join("aiDevTest/kosh-ke011")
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

/// Wrapper forcing `clones: false` so `ops::run` always streams via `RealFs::copy_file_hashed`.
struct NoCloneRealFs;

impl Fs for NoCloneRealFs {
    fn meta(&self, path: &Path) -> io::Result<Meta> { RealFs.meta(path) }
    fn list(&self, folder: &Path) -> io::Result<Vec<kosh_core::fsys::Entry>> { RealFs.list(folder) }
    fn real_path(&self, path: &Path) -> io::Result<PathBuf> { RealFs.real_path(path) }
    fn volume(&self, path: &Path) -> io::Result<Volume> {
        let mut v = RealFs.volume(path)?;
        v.clones = false;
        Ok(v)
    }
    fn create_folder(&self, path: &Path) -> io::Result<()> { RealFs.create_folder(path) }
    fn copy_file_hashed(&self, from: &Path, to: &Path, tick: Tick) -> io::Result<[u8; 32]> {
        RealFs.copy_file_hashed(from, to, tick)
    }
    fn sync_and_hash_uncached(&self, path: &Path, tick: Tick) -> io::Result<[u8; 32]> {
        RealFs.sync_and_hash_uncached(path, tick)
    }
    fn copy_link(&self, from: &Path, to: &Path) -> io::Result<()> { RealFs.copy_link(from, to) }
    fn finish(&self, temp: &Path, like: &Meta) -> io::Result<()> { RealFs.finish(temp, like) }
    fn rename_new(&self, from: &Path, to: &Path) -> io::Result<()> { RealFs.rename_new(from, to) }
    fn replace(&self, from: &Path, to: &Path) -> io::Result<()> { RealFs.replace(from, to) }
    fn remove_file(&self, path: &Path) -> io::Result<()> { RealFs.remove_file(path) }
    fn remove_folder(&self, path: &Path) -> io::Result<()> { RealFs.remove_folder(path) }
    fn remove_link(&self, path: &Path, reparse: ReparseKind) -> io::Result<()> {
        RealFs.remove_link(path, reparse)
    }
    fn set_readonly(&self, path: &Path, readonly: bool) -> io::Result<()> {
        RealFs.set_readonly(path, readonly)
    }
    fn bin(&self, path: &Path) -> Bin { RealFs.bin(path) }
    fn recycle(&self, path: &Path) -> io::Result<()> { RealFs.recycle(path) }
}

// C3: copy_file_hashed, sync_and_hash_uncached, and ops::run advance cumulative bytes monotonically > 1 MiB.
// issue: KE-011
#[test]
fn ke_011_copy_file_hashed_and_ops_progress_advance_monotonically() {
    let root = TempRoot::new("multi-chunk");
    let src_dir = root.path().join("src");
    let dst_dir = root.path().join("dst");
    fs::create_dir_all(&src_dir).unwrap();
    fs::create_dir_all(&dst_dir).unwrap();

    // 1 MiB + 123,456 bytes = 1,172,032 bytes (> 4 chunks of 256 KiB).
    let file_len = 1_024 * 1_024 + 123_456usize;
    let payload: Vec<u8> = (0..file_len).map(|i| (i % 251) as u8).collect();
    let src = src_dir.join("big.bin");
    fs::write(&src, &payload).unwrap();

    // 1. Direct RealFs::copy_file_hashed reports cumulative bytes monotonically up to file_len.
    let direct_dst = dst_dir.join("direct.bin");
    let mut copy_ticks = Vec::new();
    let h_copy = RealFs
        .copy_file_hashed(&src, &direct_dst, &mut |done| {
            copy_ticks.push(done);
            true
        })
        .expect("copy_file_hashed succeeds");
    assert!(
        copy_ticks.len() >= 5,
        "expected >= 5 chunk ticks for {file_len} bytes, got {:?}",
        copy_ticks
    );
    for w in copy_ticks.windows(2) {
        assert!(
            w[1] > w[0],
            "copy_file_hashed tick must strictly increase (cumulative bytes), got {:?}",
            copy_ticks
        );
    }
    assert_eq!(copy_ticks.last().copied(), Some(file_len as u64));

    // 2. Direct RealFs::sync_and_hash_uncached reports cumulative bytes monotonically up to file_len.
    let mut hash_ticks = Vec::new();
    let h_sync = RealFs
        .sync_and_hash_uncached(&direct_dst, &mut |done| {
            hash_ticks.push(done);
            true
        })
        .expect("sync_and_hash_uncached succeeds");
    assert_eq!(h_copy, h_sync);
    assert!(
        hash_ticks.len() >= 5,
        "expected >= 5 chunk ticks for {file_len} bytes, got {:?}",
        hash_ticks
    );
    for w in hash_ticks.windows(2) {
        assert!(
            w[1] > w[0],
            "sync_and_hash_uncached tick must strictly increase (cumulative bytes), got {:?}",
            hash_ticks
        );
    }
    assert_eq!(hash_ticks.last().copied(), Some(file_len as u64));

    // 3. End-to-end ops::run Job::Copy advances ProgressInfo.bytes_done monotonically to bytes_total.
    let ops_dst_dir = root.path().join("ops-dst");
    fs::create_dir_all(&ops_dst_dir).unwrap();
    let cancel = AtomicBool::new(false);
    let mut progress_seen = Vec::new();
    let report = ops::run(
        &NoCloneRealFs,
        Job::Copy {
            sources: vec![src.clone()],
            dest_dir: ops_dst_dir.clone(),
            windows_rules: false,
        },
        &cancel,
        &mut |_| Answer::Cancel,
        &mut |info| {
            progress_seen.push((info.bytes_done, info.bytes_total));
            true
        },
    );
    assert_eq!(report.completed, 1);
    assert!(report.skipped.is_empty());
    assert!(
        progress_seen.len() >= 5,
        "expected >= 5 progress updates, got {:?}",
        progress_seen
    );
    for w in progress_seen.windows(2) {
        assert!(
            w[1].0 > w[0].0,
            "ops::run ProgressInfo.bytes_done must strictly increase, got {:?}",
            progress_seen
        );
    }
    assert_eq!(
        progress_seen.last().copied(),
        Some((file_len as u64, file_len as u64))
    );
}
