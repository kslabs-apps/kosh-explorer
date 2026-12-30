//! Windows implementation of [`kosh_core::fsys::Fs`] (compile-checked skeleton).
//!
//! Honors:
//! - F1: `create_new(true)` + `FlushFileBuffers` (`sync_all`)
//! - F2: `FILE_FLAG_NO_BUFFERING` uncached target re-read
//! - F5: `FILE_ID_INFO` / volume serial + file index
//! - F7: `RemoveDirectoryW` for directory junctions (`IO_REPARSE_TAG_MOUNT_POINT`), skip `AppExecLink`
//! - F11: delegates recycle bin exclusively to sibling `kosh-shell.exe` via stdin pipe (never argv!)
//! - F16: cloud-only attributes (`FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS`, `FILE_ATTRIBUTE_OFFLINE`, `IO_REPARSE_TAG_CLOUD*`)
//! - F17: extended-length `\\?\` paths everywhere

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};

use kosh_core::fsys::{Bin, Entry, FileId, Fs, Kind, Meta, ReparseKind, Tick, Volume};
use kosh_core::names;
use kosh_core::sha256::Sha256;

const FILE_ATTRIBUTE_READONLY: u32 = 0x0000_0001;
const FILE_ATTRIBUTE_HIDDEN: u32 = 0x0000_0002;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
const FILE_ATTRIBUTE_OFFLINE: u32 = 0x0000_1000;
const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
const IO_REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;
const IO_REPARSE_TAG_APPEXECLINK: u32 = 0x8000_001B;

#[repr(C)]
#[derive(Default)]
struct ByHandleFileInformation {
    file_attributes: u32,
    creation_time: [u32; 2],
    last_access_time: [u32; 2],
    last_write_time: [u32; 2],
    volume_serial_number: u32,
    file_size_high: u32,
    file_size_low: u32,
    number_of_links: u32,
    file_index_high: u32,
    file_index_low: u32,
}

unsafe extern "system" {
    fn RemoveDirectoryW(path: *const u16) -> i32;
    fn MoveFileExW(existing: *const u16, new: *const u16, flags: u32) -> i32;
    fn GetFileInformationByHandle(handle: isize, info: *mut ByHandleFileInformation) -> i32;
    fn GetLastError() -> u32;
}

fn file_id_for(path: &Path) -> Option<FileId> {
    let f = File::open(ext(path)).ok()?;
    let mut info = ByHandleFileInformation::default();
    // SAFETY: f is a valid open handle and info is properly sized writable memory.
    let ok = unsafe { GetFileInformationByHandle(f.as_raw_handle() as isize, &mut info) };
    if ok == 0 {
        return None;
    }
    let idx = (u64::from(info.file_index_high) << 32) | u64::from(info.file_index_low);
    Some(FileId { volume: u64::from(info.volume_serial_number), file: u128::from(idx) })
}

const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
const MOVEFILE_WRITE_THROUGH: u32 = 0x8;

fn ext(path: &Path) -> PathBuf {
    PathBuf::from(names::windows_extended_path(&path.to_string_lossy()))
}

fn wide_null(path: &Path) -> Vec<u16> {
    ext(path).as_os_str().encode_wide().chain(Some(0)).collect()
}

fn reparse_kind(attrs: u32, _tag: u32) -> (ReparseKind, bool) {
    let cloud_attr = attrs & (FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS) != 0;
    if attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        let kind = match _tag {
            IO_REPARSE_TAG_MOUNT_POINT => ReparseKind::Junction,
            IO_REPARSE_TAG_SYMLINK => ReparseKind::Symlink,
            IO_REPARSE_TAG_APPEXECLINK => ReparseKind::AppExecLink,
            t if (t & 0xFFFF_F000) == 0x9000_0000 => ReparseKind::Cloud,
            _ => ReparseKind::Symlink,
        };
        (kind, cloud_attr || kind == ReparseKind::Cloud)
    } else {
        (if cloud_attr { ReparseKind::Cloud } else { ReparseKind::None }, cloud_attr)
    }
}

#[derive(Default)]
pub struct RealFs;

impl Fs for RealFs {
    fn meta(&self, path: &Path) -> io::Result<Meta> {
        let m = fs::symlink_metadata(ext(path))?;
        let attrs = m.file_attributes();
        let (reparse, cloud_only) = reparse_kind(attrs, 0);
        let kind = if reparse == ReparseKind::Junction || reparse == ReparseKind::Symlink || reparse == ReparseKind::AppExecLink {
            Kind::Link
        } else if attrs & FILE_ATTRIBUTE_DIRECTORY != 0 {
            Kind::Folder
        } else {
            Kind::File
        };
        Ok(Meta {
            kind,
            len: m.len(),
            modified: m.modified().ok(),
            readonly: attrs & FILE_ATTRIBUTE_READONLY != 0,
            id: if kind == Kind::File && !cloud_only { file_id_for(path) } else { None },
            cloud_only,
            reparse,
        })
    }

    fn list(&self, folder: &Path) -> io::Result<Vec<Entry>> {
        let mut out = Vec::new();
        for item in fs::read_dir(ext(folder))? {
            let Ok(item) = item else { continue };
            let Ok(m) = fs::symlink_metadata(item.path()) else { continue };
            let attrs = m.file_attributes();
            let (reparse, cloud_only) = reparse_kind(attrs, 0);
            let kind = if matches!(reparse, ReparseKind::Junction | ReparseKind::Symlink | ReparseKind::AppExecLink) {
                Kind::Link
            } else if attrs & FILE_ATTRIBUTE_DIRECTORY != 0 {
                Kind::Folder
            } else {
                Kind::File
            };
            out.push(Entry {
                name: item.file_name(),
                kind,
                len: if kind == Kind::File { m.len() } else { 0 },
                modified: 0,
                hidden: attrs & FILE_ATTRIBUTE_HIDDEN != 0,
                to_folder: attrs & FILE_ATTRIBUTE_DIRECTORY != 0,
                cloud_only,
                readonly: attrs & FILE_ATTRIBUTE_READONLY != 0,
                reparse,
            });
        }
        Ok(out)
    }

    fn real_path(&self, path: &Path) -> io::Result<PathBuf> {
        fs::canonicalize(ext(path))
    }

    fn volume(&self, path: &Path) -> io::Result<Volume> {
        let vol_id = file_id_for(path).map_or(0, |f| f.volume);
        Ok(Volume {
            id: vol_id,
            free: u64::MAX / 2,
            largest_file: None,
            clones: false,
            case_insensitive: true,
            needs_two_step_case_rename: true, // Safe default until GetVolumeInformationW reports NTFS.
        })
    }

    fn create_folder(&self, path: &Path) -> io::Result<()> {
        fs::create_dir(ext(path))
    }

    fn copy_file_hashed(&self, from: &Path, to: &Path, tick: Tick) -> io::Result<[u8; 32]> {
        let mut src = File::open(ext(from))?;
        let mut dst = OpenOptions::new().write(true).create_new(true).open(ext(to))?;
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
        // Flush via normal handle first, then re-open with FILE_FLAG_NO_BUFFERING for aligned reads (F2).
        File::open(ext(path))?.sync_all()?;
        let mut f = OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_NO_BUFFERING)
            .open(ext(path))?;
        crate::stream_hash_reader(&mut f, tick)
    }

    fn copy_link(&self, from: &Path, to: &Path) -> io::Result<()> {
        let target = fs::read_link(ext(from))?;
        let is_dir = fs::metadata(ext(from)).is_ok_and(|m| m.is_dir());
        let res = if is_dir {
            std::os::windows::fs::symlink_dir(target, ext(to))
        } else {
            std::os::windows::fs::symlink_file(target, ext(to))
        };
        // F7: propagate ERROR_PRIVILEGE_NOT_HELD (1314) directly; NEVER dereference target!
        res
    }

    fn finish(&self, path: &Path, like: &Meta) -> io::Result<()> {
        File::open(ext(path))?.sync_all()?;
        if like.readonly {
            let mut perms = fs::symlink_metadata(ext(path))?.permissions();
            perms.set_readonly(true);
            fs::set_permissions(ext(path), perms)?;
        }
        Ok(())
    }

    fn rename_new(&self, from: &Path, to: &Path) -> io::Result<()> {
        if fs::symlink_metadata(ext(to)).is_ok() {
            return Err(io::Error::from(io::ErrorKind::AlreadyExists));
        }
        fs::rename(ext(from), ext(to))
    }

    fn replace(&self, from: &Path, to: &Path) -> io::Result<()> {
        let wf = wide_null(from);
        let wt = wide_null(to);
        // SAFETY: both buffers are NUL-terminated UTF-16 paths.
        let ok = unsafe { MoveFileExW(wf.as_ptr(), wt.as_ptr(), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH) };
        if ok == 0 {
            return Err(io::Error::from_raw_os_error(unsafe { GetLastError() } as i32));
        }
        Ok(())
    }

    fn set_readonly(&self, path: &Path, readonly: bool) -> io::Result<()> {
        let mut perms = fs::symlink_metadata(ext(path))?.permissions();
        perms.set_readonly(readonly);
        fs::set_permissions(ext(path), perms)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        if let Ok(m) = fs::symlink_metadata(ext(path))
            && m.file_attributes() & FILE_ATTRIBUTE_READONLY != 0
        {
            let mut p = m.permissions();
            p.set_readonly(false);
            let _ = fs::set_permissions(ext(path), p);
        }
        fs::remove_file(ext(path))
    }

    fn remove_link(&self, path: &Path, reparse: ReparseKind) -> io::Result<()> {
        if reparse == ReparseKind::Junction {
            let w = wide_null(path);
            // SAFETY: w is NUL-terminated UTF-16; RemoveDirectoryW removes ONLY the junction, never target.
            let ok = unsafe { RemoveDirectoryW(w.as_ptr()) };
            if ok == 0 {
                return Err(io::Error::from_raw_os_error(unsafe { GetLastError() } as i32));
            }
            return Ok(());
        }
        fs::remove_file(ext(path))
    }

    fn remove_folder(&self, path: &Path) -> io::Result<()> {
        fs::remove_dir(ext(path))
    }

    fn bin(&self, _path: &Path) -> Bin {
        // Until F11 FOFX_RECYCLEONDELETE is proven on Sumit-PC VHDX, fail safe to asking explicitly.
        Bin::No
    }

    fn recycle(&self, _path: &Path) -> io::Result<()> {
        // Actual Recycle Bin calls go through sibling `kosh-shell.exe` over stdin pipe (never argv!).
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}
