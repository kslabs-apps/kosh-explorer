//! Platform implementation of [`kosh_core::fsys::Fs`], fast folder listing, drives, and watchers.
//!
//! This is the ONLY crate in Kosh Explorer permitted to use `unsafe`. Every `unsafe` block states its invariant.

use std::io;
use std::path::{Path, PathBuf};

use kosh_core::fsys::{Bin, Entry, Fs, Meta, ReparseKind, Volume};
#[cfg(unix)]
use kosh_core::fsys::Tick;
#[cfg(unix)]
use ks_utility::sha256::Sha256;

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;
mod finder;

pub use finder::FileIndexFinder;
#[cfg(unix)]
pub use unix::{RealFs, is_macos_nocache_supported, list_drives};
#[cfg(target_os = "macos")]
pub use unix::trash_item_returning_path;
#[cfg(windows)]
pub use windows::{RealFs, list_drives};

/// Real mounted drive metadata reported by the OS (no guessed totals).
#[derive(Debug, Clone)]
pub struct DriveInfo {
    pub id: u64,
    pub label: String,
    pub mount: PathBuf,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub removable: bool,
}

/// Helper verifying `path` is safe for automated tests (refuses anything outside `aiDevTest`).
pub fn assert_ai_dev_test_path(path: &Path) -> io::Result<()> {
    if !path.to_string_lossy().contains("aiDevTest") {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "refused path outside aiDevTest",
        ));
    }
    Ok(())
}

/// Streams a file through SHA-256 without loading it into memory.
#[cfg(unix)]
pub(crate) fn stream_hash_reader(
    reader: &mut dyn io::Read,
    tick: Tick<'_>,
) -> io::Result<[u8; 32]> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        if !tick(n as u64) {
            return Err(io::Error::from(io::ErrorKind::Interrupted));
        }
    }
    Ok(hasher.finish())
}

/// Re-exports core trait types for callers.
pub fn _type_check<T: Fs>(_t: &T) {
    let _ = (Bin::Yes, ReparseKind::None, core::marker::PhantomData::<(Entry, Meta, Volume, PathBuf)>);
}
