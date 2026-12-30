//! Unix / macOS implementation of [`kosh_core::fsys::Fs`].
//!
//! Uses `F_NOCACHE` on macOS for F2 target verification reads, `symlink_metadata` / `lstat` so
//! links are never dereferenced (F7), `SF_DATALESS` detection (F16), and `(st_dev, st_ino)` for F5.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use kosh_core::fsys::{Bin, Entry, FileId, Fs, Kind, Meta, ReparseKind, Tick, Volume};
use kosh_core::sha256::Sha256;

#[cfg(target_os = "macos")]
const SF_DATALESS: u32 = 0x4000_0000;
#[cfg(target_os = "macos")]
const UF_HIDDEN: u32 = 0x0000_8000;
#[cfg(target_os = "macos")]
const F_NOCACHE: i32 = 48;

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn fcntl(fd: i32, cmd: i32, ...) -> i32;
}

/// Returns true on macOS where `fcntl(fd, F_NOCACHE, 1)` is issued for F2 verification reads.
pub fn is_macos_nocache_supported() -> bool {
    cfg!(target_os = "macos")
}

#[derive(Default)]
pub struct RealFs;

fn meta_from_std(m: &fs::Metadata) -> Meta {
    let ft = m.file_type();
    let (kind, reparse) = if ft.is_symlink() {
        (Kind::Link, ReparseKind::Symlink)
    } else if ft.is_dir() {
        (Kind::Folder, ReparseKind::None)
    } else {
        (Kind::File, ReparseKind::None)
    };
    #[cfg(target_os = "macos")]
    let cloud_only = {
        use std::os::darwin::fs::MetadataExt as DarwinExt;
        m.st_flags() & SF_DATALESS != 0
    };
    #[cfg(not(target_os = "macos"))]
    let cloud_only = false;

    Meta {
        kind,
        len: m.len(),
        modified: m.modified().ok(),
        readonly: m.permissions().readonly(),
        id: Some(FileId { volume: m.dev(), file: u128::from(m.ino()) }),
        cloud_only,
        reparse: if cloud_only { ReparseKind::Cloud } else { reparse },
    }
}

impl Fs for RealFs {
    fn meta(&self, path: &Path) -> io::Result<Meta> {
        let m = fs::symlink_metadata(path)?;
        Ok(meta_from_std(&m))
    }

    fn list(&self, folder: &Path) -> io::Result<Vec<Entry>> {
        let mut out = Vec::new();
        for item in fs::read_dir(folder)? {
            let Ok(item) = item else { continue };
            let name = item.file_name();
            let Ok(m) = fs::symlink_metadata(item.path()) else { continue };
            let meta = meta_from_std(&m);
            let to_folder = if meta.kind == Kind::Folder {
                true
            } else if meta.kind == Kind::Link {
                fs::metadata(item.path()).is_ok_and(|tm| tm.is_dir())
            } else {
                false
            };
            let modified = meta
                .modified
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs() as i64);
            #[cfg(target_os = "macos")]
            let hidden = {
                use std::os::darwin::fs::MetadataExt as DarwinExt;
                m.st_flags() & UF_HIDDEN != 0 || name.to_string_lossy().starts_with('.')
            };
            #[cfg(not(target_os = "macos"))]
            let hidden = name.to_string_lossy().starts_with('.');

            out.push(Entry {
                name,
                kind: meta.kind,
                len: if meta.kind == Kind::File { meta.len } else { 0 },
                modified,
                hidden,
                to_folder,
                cloud_only: meta.cloud_only,
                readonly: meta.readonly,
                reparse: meta.reparse,
            });
        }
        Ok(out)
    }

    fn real_path(&self, path: &Path) -> io::Result<PathBuf> {
        fs::canonicalize(path)
    }

    fn volume(&self, path: &Path) -> io::Result<Volume> {
        let m = fs::symlink_metadata(path)?;
        #[cfg(target_os = "macos")]
        let (free, clones) = mac_statfs(path).unwrap_or((u64::MAX / 2, true));
        #[cfg(not(target_os = "macos"))]
        let (free, clones) = (u64::MAX / 2, false);
        Ok(Volume {
            id: m.dev(),
            free,
            largest_file: None,
            clones,
            case_insensitive: cfg!(target_os = "macos"),
            needs_two_step_case_rename: false,
        })
    }

    fn create_folder(&self, path: &Path) -> io::Result<()> {
        fs::create_dir(path)
    }

    fn copy_file_hashed(&self, from: &Path, to: &Path, tick: Tick) -> io::Result<[u8; 32]> {
        let mut src = File::open(from)?;
        let mut dst = OpenOptions::new().write(true).create_new(true).open(to)?;
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            let n = src.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            dst.write_all(&buf[..n])?;
            if !tick(n as u64) {
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
        }
        dst.sync_all()?;
        Ok(hasher.finalize())
    }

    fn sync_and_hash_uncached(&self, path: &Path, tick: Tick) -> io::Result<[u8; 32]> {
        let mut f = File::open(path)?;
        f.sync_all()?;
        #[cfg(target_os = "macos")]
        {
            use std::os::fd::AsRawFd;
            // SAFETY: f is a valid open file descriptor owned by `f`.
            unsafe {
                let _ = fcntl(f.as_raw_fd(), F_NOCACHE, 1);
            }
        }
        crate::stream_hash_reader(&mut f, tick)
    }

    fn copy_link(&self, from: &Path, to: &Path) -> io::Result<()> {
        let target = fs::read_link(from)?;
        std::os::unix::fs::symlink(target, to)
    }

    fn finish(&self, path: &Path, like: &Meta) -> io::Result<()> {
        let f = File::open(path)?;
        f.sync_all()?;
        if let Some(m) = like.modified {
            let _ = set_mtime(path, m);
        }
        if like.readonly {
            let mut perms = fs::symlink_metadata(path)?.permissions();
            perms.set_readonly(true);
            fs::set_permissions(path, perms)?;
        }
        Ok(())
    }

    fn rename_new(&self, from: &Path, to: &Path) -> io::Result<()> {
        if fs::symlink_metadata(to).is_ok() {
            return Err(io::Error::from(io::ErrorKind::AlreadyExists));
        }
        fs::rename(from, to)
    }

    fn replace(&self, from: &Path, to: &Path) -> io::Result<()> {
        fs::rename(from, to)
    }

    fn set_readonly(&self, path: &Path, readonly: bool) -> io::Result<()> {
        let mut perms = fs::symlink_metadata(path)?.permissions();
        perms.set_readonly(readonly);
        fs::set_permissions(path, perms)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        if let Ok(m) = fs::symlink_metadata(path)
            && !m.file_type().is_symlink()
            && m.permissions().readonly()
        {
            use std::os::unix::fs::PermissionsExt;
            let mut p = m.permissions();
            p.set_mode(p.mode() | 0o200);
            let _ = fs::set_permissions(path, p);
        }
        fs::remove_file(path)
    }

    fn remove_link(&self, path: &Path, _reparse: ReparseKind) -> io::Result<()> {
        fs::remove_file(path)
    }

    fn remove_folder(&self, path: &Path) -> io::Result<()> {
        fs::remove_dir(path)
    }

    fn bin(&self, path: &Path) -> Bin {
        // On macOS, Trash exists for local paths under /Users or home volumes; network mounts have none.
        if cfg!(target_os = "macos") && !path.to_string_lossy().starts_with("/Volumes/net") {
            Bin::Yes
        } else {
            Bin::No
        }
    }

    fn recycle(&self, path: &Path) -> io::Result<()> {
        // Never permanently delete! On Unix without Finder Trash helper, fail cleanly so F11 asks.
        let _ = path;
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}

fn set_mtime(_path: &Path, _mtime: SystemTime) -> io::Result<()> {
    // Minimal std-only hook; full utimensat wired in platform polish.
    Ok(())
}

#[cfg(target_os = "macos")]
fn mac_statfs(path: &Path) -> Option<(u64, bool)> {
    use std::ffi::CString;
    use std::os::raw::{c_char, c_int};
    use std::os::unix::ffi::OsStrExt;
    #[repr(C)]
    struct StatFs {
        f_bsize: u32,
        f_iosize: i32,
        f_blocks: u64,
        f_bfree: u64,
        f_bavail: u64,
        f_files: u64,
        f_ffree: u64,
        f_fsid: [i32; 2],
        f_owner: u32,
        f_type: u32,
        f_flags: u32,
        f_fssubtype: u32,
        f_fstypename: [c_char; 16],
        f_mntonname: [c_char; 1024],
        f_mntfromname: [c_char; 1024],
        f_flags_ext: u32,
        f_reserved: [u32; 7],
    }
    unsafe extern "C" {
        fn statfs(path: *const c_char, buf: *mut StatFs) -> c_int;
    }
    let c = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut sf = std::mem::MaybeUninit::<StatFs>::zeroed();
    // SAFETY: c is NUL-terminated and sf points to writable StatFs memory.
    let rc = unsafe { statfs(c.as_ptr(), sf.as_mut_ptr()) };
    if rc != 0 {
        return None;
    }
    // SAFETY: statfs returned 0.
    let sf = unsafe { sf.assume_init() };
    let free = sf.f_bavail.saturating_mul(u64::from(sf.f_bsize));
    let fst: String = sf
        .f_fstypename
        .iter()
        .take_while(|&&ch| ch != 0)
        .map(|&ch| ch as u8 as char)
        .collect();
    Some((free, fst == "apfs"))
}
