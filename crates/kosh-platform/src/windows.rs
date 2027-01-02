//! Windows implementation of [`kosh_core::fsys::Fs`].
//!
//! Honors:
//! - F1: `create_new(true)` + `FlushFileBuffers` (`sync_all` on write handle) + `set_modified` before read-only
//! - F2: `FILE_FLAG_NO_BUFFERING` uncached target re-read with sector-aligned buffer
//! - F5: `GetFileInformationByHandle` with `FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT`
//! - F7: `FindFirstFileExW` real `dwReserved0` reparse tag; unknown tags -> `ReparseKind::Unknown` ("do not touch");
//!   `RemoveDirectoryW` for directory junctions (`IO_REPARSE_TAG_MOUNT_POINT`), never follow links
//! - F10: real `GetDiskFreeSpaceExW` free space and `GetVolumeInformationW` 4 GB FAT32 limit / case-rename rules
//! - F11: delegates Recycle Bin exclusively to sibling `kosh-shell.exe` over stdin pipe (never argv!)
//! - F16: cloud-only attributes + all `IO_REPARSE_TAG_CLOUD*` tags (`(t & 0xFFFF_0FFF) == 0x9000_001A`)
//! - F17: extended-length `\\?\` paths everywhere
//! - Metadata: copies `Zone.Identifier` NTFS Alternate Data Stream (MOTW); reports `AlternateStreams` if target rejects it.
//!   Note: NTFS ACLs inherit from destination (not copied yet).
//!
//! Compile-checked on macOS with `--target x86_64-pc-windows-msvc`; live execution awaits Sumit-PC testing.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use kosh_core::fsys::{
    Bin, Entry, FileId, Fs, Kind, Meta, MetadataKind, ReparseKind, Tick, UnreadableEntry, Volume,
};
use kosh_core::names;
use ks_utility::sha256::Sha256;

const FILE_ATTRIBUTE_READONLY: u32 = 0x0000_0001;
const FILE_ATTRIBUTE_HIDDEN: u32 = 0x0000_0002;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
const FILE_ATTRIBUTE_OFFLINE: u32 = 0x0000_1000;
const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;

const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;

const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
const IO_REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;
const IO_REPARSE_TAG_APPEXECLINK: u32 = 0x8000_001B;

const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
const MOVEFILE_WRITE_THROUGH: u32 = 0x8;

const FIND_EX_INFO_BASIC: u32 = 1;
const FIND_EX_SEARCH_NAME_MATCH: u32 = 0;
const FIND_FIRST_EX_LARGE_FETCH: u32 = 2;
const INVALID_HANDLE_VALUE: isize = -1;

const ERROR_FILE_NOT_FOUND: u32 = 2;
const ERROR_NO_MORE_FILES: u32 = 18;
const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const RECYCLE_TIMEOUT_SECS: u64 = 60;

#[repr(C)]
#[derive(Default)]
struct FileTime {
    dw_low_date_time: u32,
    dw_high_date_time: u32,
}

#[repr(C)]
struct Win32FindDataW {
    dw_file_attributes: u32,
    ft_creation_time: FileTime,
    ft_last_access_time: FileTime,
    ft_last_write_time: FileTime,
    n_file_size_high: u32,
    n_file_size_low: u32,
    dw_reserved0: u32,
    dw_reserved1: u32,
    c_file_name: [u16; 260],
    c_alternate_file_name: [u16; 14],
}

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
    fn FindFirstFileExW(
        file_name: *const u16,
        info_level: u32,
        find_data: *mut Win32FindDataW,
        search_op: u32,
        search_filter: *mut std::ffi::c_void,
        additional_flags: u32,
    ) -> isize;
    fn FindNextFileW(handle: isize, find_data: *mut Win32FindDataW) -> i32;
    fn FindClose(handle: isize) -> i32;
    fn GetDiskFreeSpaceExW(
        dir_name: *const u16,
        free_bytes_available: *mut u64,
        total_bytes: *mut u64,
        total_free_bytes: *mut u64,
    ) -> i32;
    fn GetDiskFreeSpaceW(
        root_path_name: *const u16,
        sectors_per_cluster: *mut u32,
        bytes_per_sector: *mut u32,
        number_of_free_clusters: *mut u32,
        total_number_of_clusters: *mut u32,
    ) -> i32;
    fn GetVolumePathNameW(
        file_name: *const u16,
        volume_path_name: *mut u16,
        buffer_len: u32,
    ) -> i32;
    fn GetVolumeInformationW(
        root_path_name: *const u16,
        volume_name_buf: *mut u16,
        volume_name_size: u32,
        volume_serial_number: *mut u32,
        max_component_len: *mut u32,
        fs_flags: *mut u32,
        fs_name_buf: *mut u16,
        fs_name_size: u32,
    ) -> i32;
    fn GetDriveTypeW(root_path_name: *const u16) -> u32;
    fn GetLogicalDrives() -> u32;
    fn GetLastError() -> u32;
}

#[link(name = "shell32")]
unsafe extern "system" {
    fn ShellExecuteW(
        hwnd: *mut std::ffi::c_void,
        lp_operation: *const u16,
        lp_file: *const u16,
        lp_parameters: *const u16,
        lp_directory: *const u16,
        n_show_cmd: i32,
    ) -> isize;
}

struct FindGuard(isize);
impl Drop for FindGuard {
    fn drop(&mut self) {
        if self.0 != INVALID_HANDLE_VALUE {
            // SAFETY: self.0 is a live handle returned by FindFirstFileExW.
            unsafe {
                let _ = FindClose(self.0);
            }
        }
    }
}

fn last_err() -> io::Error {
    // SAFETY: reads thread-local Win32 error code.
    io::Error::from_raw_os_error(unsafe { GetLastError() } as i32)
}

fn file_id_for(path: &Path) -> io::Result<FileId> {
    // FILE_FLAG_BACKUP_SEMANTICS opens folders; FILE_FLAG_OPEN_REPARSE_POINT opens links without
    // following or hydrating them; access_mode(0) queries metadata without requiring read/write rights.
    let f = OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(ext(path))?;
    let mut info = ByHandleFileInformation::default();
    // SAFETY: f is a valid open handle and info is properly sized writable memory.
    let ok = unsafe { GetFileInformationByHandle(f.as_raw_handle() as isize, &mut info) };
    if ok == 0 {
        return Err(last_err());
    }
    let idx = (u64::from(info.file_index_high) << 32) | u64::from(info.file_index_low);
    Ok(FileId {
        volume: u64::from(info.volume_serial_number),
        file: u128::from(idx),
    })
}

fn ext(path: &Path) -> PathBuf {
    PathBuf::from(names::windows_extended_path(&path.to_string_lossy()))
}

fn wide_null_str(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn wide_null(path: &Path) -> Vec<u16> {
    ext(path).as_os_str().encode_wide().chain(Some(0)).collect()
}

fn wide_to_os(buf: &[u16]) -> std::ffi::OsString {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    std::ffi::OsString::from_wide(&buf[..end])
}

fn filetime_to_system_time(ft: &FileTime) -> Option<SystemTime> {
    const WINDOWS_TO_UNIX_100NS: u64 = 116_444_736_000_000_000;
    let ticks = (u64::from(ft.dw_high_date_time) << 32) | u64::from(ft.dw_low_date_time);
    if ticks < WINDOWS_TO_UNIX_100NS {
        return None;
    }
    let since_unix = ticks - WINDOWS_TO_UNIX_100NS;
    let secs = since_unix / 10_000_000;
    let nanos = ((since_unix % 10_000_000) * 100) as u32;
    Some(UNIX_EPOCH + Duration::new(secs, nanos))
}

fn reparse_kind(attrs: u32, tag: Option<u32>) -> (ReparseKind, bool) {
    let cloud_attr = attrs
        & (FILE_ATTRIBUTE_OFFLINE
            | FILE_ATTRIBUTE_RECALL_ON_OPEN
            | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS)
        != 0;
    if attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        let kind = match tag {
            Some(IO_REPARSE_TAG_MOUNT_POINT) => ReparseKind::Junction,
            Some(IO_REPARSE_TAG_SYMLINK) => ReparseKind::Symlink,
            Some(IO_REPARSE_TAG_APPEXECLINK) => ReparseKind::AppExecLink,
            // Matches IO_REPARSE_TAG_CLOUD (0x9000_001A) and CLOUD_1..CLOUD_F (0x9000_101A..0x9000_F01A).
            Some(t) if (t & 0xFFFF_0FFF) == 0x9000_001A => ReparseKind::Cloud,
            // Unknown or unavailable tag: strictly "do not touch"!
            _ => ReparseKind::Unknown,
        };
        (kind, cloud_attr || kind == ReparseKind::Cloud)
    } else {
        (
            if cloud_attr {
                ReparseKind::Cloud
            } else {
                ReparseKind::None
            },
            cloud_attr,
        )
    }
}

fn kind_from_attrs(attrs: u32, reparse: ReparseKind) -> Kind {
    if matches!(
        reparse,
        ReparseKind::Junction | ReparseKind::Symlink | ReparseKind::AppExecLink | ReparseKind::Unknown
    ) {
        Kind::Link
    } else if attrs & FILE_ATTRIBUTE_DIRECTORY != 0 {
        Kind::Folder
    } else {
        Kind::File
    }
}

fn find_single(path: &Path) -> io::Result<Win32FindDataW> {
    let w = wide_null(path);
    let mut data = std::mem::MaybeUninit::<Win32FindDataW>::zeroed();
    // SAFETY: w is NUL-terminated UTF-16 and data points to writable Win32FindDataW.
    let h = unsafe {
        FindFirstFileExW(
            w.as_ptr(),
            FIND_EX_INFO_BASIC,
            data.as_mut_ptr(),
            FIND_EX_SEARCH_NAME_MATCH,
            std::ptr::null_mut(),
            0,
        )
    };
    if h == INVALID_HANDLE_VALUE {
        return Err(last_err());
    }
    let _guard = FindGuard(h);
    // SAFETY: FindFirstFileExW succeeded and initialized `data`.
    Ok(unsafe { data.assume_init() })
}

fn volume_root(path: &Path) -> io::Result<Vec<u16>> {
    let w = wide_null(path);
    let mut root = vec![0u16; 1024];
    // SAFETY: w is NUL-terminated UTF-16; root is writable with capacity root.len().
    let ok = unsafe { GetVolumePathNameW(w.as_ptr(), root.as_mut_ptr(), root.len() as u32) };
    if ok == 0 {
        return Err(last_err());
    }
    let end = root.iter().position(|&c| c == 0).unwrap_or(root.len());
    root.truncate(end + 1);
    Ok(root)
}

fn bytes_per_sector_for(path: &Path) -> usize {
    let Ok(root) = volume_root(path) else {
        return 4096;
    };
    let mut spc = 0u32;
    let mut bps = 0u32;
    let mut free_c = 0u32;
    let mut total_c = 0u32;
    // SAFETY: root is NUL-terminated UTF-16; output pointers are valid writable locals.
    let ok = unsafe {
        GetDiskFreeSpaceW(root.as_ptr(), &mut spc, &mut bps, &mut free_c, &mut total_c)
    };
    if ok == 0 || bps == 0 {
        4096
    } else {
        (bps as usize).max(4096).next_power_of_two()
    }
}

fn sibling_shell_exe() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let helper = exe.parent()?.join("kosh-shell.exe");
    helper.is_file().then_some(helper)
}

#[derive(Default)]
pub struct RealFs;

impl Fs for RealFs {
    fn meta(&self, path: &Path) -> io::Result<Meta> {
        // Prefer FindFirstFileExW so we read the REAL dwReserved0 reparse tag without hydrating or following.
        if let Ok(d) = find_single(path) {
            let attrs = d.dw_file_attributes;
            let tag = (attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0).then_some(d.dw_reserved0);
            let (reparse, cloud_only) = reparse_kind(attrs, tag);
            let kind = kind_from_attrs(attrs, reparse);
            let len = (u64::from(d.n_file_size_high) << 32) | u64::from(d.n_file_size_low);
            let id = if !cloud_only && !reparse.is_untouchable() {
                file_id_for(path).ok()
            } else {
                None
            };
            return Ok(Meta {
                kind,
                len,
                modified: filetime_to_system_time(&d.ft_last_write_time),
                readonly: attrs & FILE_ATTRIBUTE_READONLY != 0,
                mode: None,
                id,
                cloud_only,
                reparse,
            });
        }

        // Fallback for drive roots (e.g., `C:\` / `\\?\C:\`), where FindFirstFileExW returns not found.
        let m = fs::symlink_metadata(ext(path))?;
        let attrs = m.file_attributes();
        let (reparse, cloud_only) = reparse_kind(attrs, None);
        let kind = kind_from_attrs(attrs, reparse);
        Ok(Meta {
            kind,
            len: m.len(),
            modified: m.modified().ok(),
            readonly: attrs & FILE_ATTRIBUTE_READONLY != 0,
            mode: None,
            id: if !cloud_only && !reparse.is_untouchable() {
                file_id_for(path).ok()
            } else {
                None
            },
            cloud_only,
            reparse,
        })
    }

    fn list(&self, folder: &Path) -> io::Result<Vec<Entry>> {
        Ok(self.list_checked(folder)?.0)
    }

    fn list_checked(&self, folder: &Path) -> io::Result<(Vec<Entry>, Vec<UnreadableEntry>)> {
        let mut pat = names::windows_extended_path(&folder.to_string_lossy());
        if !pat.ends_with('\\') && !pat.ends_with('/') {
            pat.push('\\');
        }
        pat.push('*');
        let w = wide_null_str(&pat);

        let mut data = std::mem::MaybeUninit::<Win32FindDataW>::zeroed();
        // SAFETY: w is NUL-terminated UTF-16 and data is writable Win32FindDataW.
        let h = unsafe {
            FindFirstFileExW(
                w.as_ptr(),
                FIND_EX_INFO_BASIC,
                data.as_mut_ptr(),
                FIND_EX_SEARCH_NAME_MATCH,
                std::ptr::null_mut(),
                FIND_FIRST_EX_LARGE_FETCH,
            )
        };
        if h == INVALID_HANDLE_VALUE {
            let err = unsafe { GetLastError() };
            if err == ERROR_FILE_NOT_FOUND || err == ERROR_NO_MORE_FILES {
                return Ok((Vec::new(), Vec::new()));
            }
            return Err(io::Error::from_raw_os_error(err as i32));
        }
        let _guard = FindGuard(h);

        let mut out = Vec::new();
        let mut unreadable = Vec::new();
        loop {
            // SAFETY: FindFirstFileExW / FindNextFileW returned success.
            let d = unsafe { data.assume_init_read() };
            let name = wide_to_os(&d.c_file_name);
            if name != "." && name != ".." {
                let attrs = d.dw_file_attributes;
                let tag = (attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0).then_some(d.dw_reserved0);
                let (reparse, cloud_only) = reparse_kind(attrs, tag);
                let kind = kind_from_attrs(attrs, reparse);
                let len = if kind == Kind::File {
                    (u64::from(d.n_file_size_high) << 32) | u64::from(d.n_file_size_low)
                } else {
                    0
                };
                let modified = filetime_to_system_time(&d.ft_last_write_time)
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |dur| dur.as_secs() as i64);

                out.push(Entry {
                    name,
                    kind,
                    len,
                    modified,
                    hidden: attrs & FILE_ATTRIBUTE_HIDDEN != 0,
                    to_folder: attrs & FILE_ATTRIBUTE_DIRECTORY != 0,
                    cloud_only,
                    readonly: attrs & FILE_ATTRIBUTE_READONLY != 0,
                    reparse,
                });
            }

            // SAFETY: h is a valid search handle and data is writable Win32FindDataW.
            let ok = unsafe { FindNextFileW(h, data.as_mut_ptr()) };
            if ok == 0 {
                let err = unsafe { GetLastError() };
                if err != ERROR_NO_MORE_FILES {
                    let e = io::Error::from_raw_os_error(err as i32);
                    unreadable.push(UnreadableEntry {
                        path: folder.to_path_buf(),
                        kind: e.kind(),
                        raw_os_error: e.raw_os_error(),
                    });
                }
                break;
            }
        }
        Ok((out, unreadable))
    }

    fn real_path(&self, path: &Path) -> io::Result<PathBuf> {
        fs::canonicalize(ext(path))
    }

    fn volume(&self, path: &Path) -> io::Result<Volume> {
        let vol_id = file_id_for(path)?.volume;

        let dir_for_space = match fs::symlink_metadata(ext(path)) {
            Ok(m) if m.is_dir() => path,
            _ => path.parent().unwrap_or(path),
        };
        let w_dir = wide_null(dir_for_space);
        let mut free_avail = 0u64;
        let mut total_bytes = 0u64;
        let mut total_free = 0u64;
        // SAFETY: w_dir is NUL-terminated UTF-16 and output pointers are valid locals.
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                w_dir.as_ptr(),
                &mut free_avail,
                &mut total_bytes,
                &mut total_free,
            )
        };
        if ok == 0 {
            return Err(last_err());
        }

        let root = volume_root(dir_for_space)?;
        let mut fs_name_buf = [0u16; 64];
        let mut serial = 0u32;
        let mut max_comp = 0u32;
        let mut fs_flags = 0u32;
        // SAFETY: root is NUL-terminated UTF-16; buffers/pointers are valid writable memory.
        let info_ok = unsafe {
            GetVolumeInformationW(
                root.as_ptr(),
                std::ptr::null_mut(),
                0,
                &mut serial,
                &mut max_comp,
                &mut fs_flags,
                fs_name_buf.as_mut_ptr(),
                fs_name_buf.len() as u32,
            )
        };
        let fs_name = if info_ok != 0 {
            wide_to_os(&fs_name_buf).to_string_lossy().to_uppercase()
        } else {
            String::new()
        };

        let largest_file = if matches!(fs_name.as_str(), "FAT32" | "FAT") {
            Some(u32::MAX as u64)
        } else {
            None
        };
        let needs_two_step_case_rename = !matches!(fs_name.as_str(), "NTFS" | "REFS");
        let clones = fs_name == "REFS";

        Ok(Volume {
            id: vol_id,
            free: free_avail,
            largest_file,
            clones,
            case_insensitive: true,
            needs_two_step_case_rename,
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

    fn copy_metadata(&self, from: &Path, to: &Path) -> Vec<MetadataKind> {
        // Preserve Windows Mark-of-the-Web (`Zone.Identifier` ADS). NTFS ACLs inherit from destination.
        let src_ads = format!("{}:Zone.Identifier", ext(from).to_string_lossy());
        let dst_ads = format!("{}:Zone.Identifier", ext(to).to_string_lossy());
        let mut src_f = match OpenOptions::new().read(true).open(&src_ads) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Vec::new(),
            Err(_) => return Vec::new(),
        };
        let mut data = Vec::new();
        if src_f.read_to_end(&mut data).is_err() {
            return vec![MetadataKind::AlternateStreams];
        }
        let res = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&dst_ads)
            .and_then(|mut dst_f| {
                dst_f.write_all(&data)?;
                dst_f.flush()
            });
        if res.is_err() {
            vec![MetadataKind::AlternateStreams]
        } else {
            Vec::new()
        }
    }

    fn sync_and_hash_uncached(&self, path: &Path, tick: Tick) -> io::Result<[u8; 32]> {
        // FlushFileBuffers requires write access on Windows!
        OpenOptions::new().write(true).open(ext(path))?.sync_all()?;

        let align = bytes_per_sector_for(path);
        let chunk_len = (256 * 1024usize).max(align);
        let mut raw = vec![0u8; chunk_len + align];
        let base_addr = raw.as_ptr() as usize;
        let offset = (align - (base_addr % align)) % align;
        let buf = &mut raw[offset..offset + chunk_len];

        let mut f = OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_NO_BUFFERING)
            .open(ext(path))?;

        let mut hasher = Sha256::new();
        let mut done = 0u64;
        loop {
            let n = f.read(buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            done = done.saturating_add(n as u64);
            if !tick(done) {
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
            // On FILE_FLAG_NO_BUFFERING reads, a short non-aligned read marks EOF.
            if n < buf.len() && n % align != 0 {
                break;
            }
        }
        Ok(hasher.finish())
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
        // FlushFileBuffers and SetFileTime require write access on Windows; apply BEFORE read-only mark.
        let f = OpenOptions::new().write(true).open(ext(path))?;
        f.sync_all()?;
        if let Some(m) = like.modified {
            f.set_modified(m)?;
        }
        drop(f);
        if like.readonly {
            let mut perms = fs::symlink_metadata(ext(path))?.permissions();
            perms.set_readonly(true);
            fs::set_permissions(ext(path), perms)?;
        }
        Ok(())
    }

    fn rename_new(&self, from: &Path, to: &Path) -> io::Result<()> {
        let wf = wide_null(from);
        let wt = wide_null(to);
        // No MOVEFILE_REPLACE_EXISTING: atomic non-overwriting rename (ERROR_ALREADY_EXISTS if `to` exists).
        // SAFETY: both buffers are NUL-terminated UTF-16 paths.
        let ok = unsafe { MoveFileExW(wf.as_ptr(), wt.as_ptr(), MOVEFILE_WRITE_THROUGH) };
        if ok == 0 {
            return Err(last_err());
        }
        Ok(())
    }

    fn write_manifest(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        let p = ext(path);
        let mut f = OpenOptions::new().write(true).create_new(true).open(&p)?;
        if let Err(e) = f.write_all(bytes).and_then(|()| f.sync_all()) {
            drop(f);
            let _ = fs::remove_file(&p);
            return Err(e);
        }
        Ok(())
    }

    fn replace(&self, from: &Path, to: &Path) -> io::Result<()> {
        let wf = wide_null(from);
        let wt = wide_null(to);
        // SAFETY: both buffers are NUL-terminated UTF-16 paths.
        let ok = unsafe {
            MoveFileExW(
                wf.as_ptr(),
                wt.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if ok == 0 {
            return Err(last_err());
        }
        Ok(())
    }

    fn set_readonly(&self, path: &Path, readonly: bool) -> io::Result<()> {
        let mut perms = fs::symlink_metadata(ext(path))?.permissions();
        perms.set_readonly(readonly);
        fs::set_permissions(ext(path), perms)
    }

    #[allow(clippy::permissions_set_readonly_false)] // Windows-only: clears FILE_ATTRIBUTE_READONLY only.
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
        let is_dir_link = match reparse {
            ReparseKind::Junction => true,
            ReparseKind::Symlink => fs::symlink_metadata(ext(path))
                .map(|m| m.file_attributes() & FILE_ATTRIBUTE_DIRECTORY != 0)
                .unwrap_or(false),
            _ => false,
        };
        if is_dir_link {
            let w = wide_null(path);
            // SAFETY: w is NUL-terminated UTF-16; RemoveDirectoryW removes ONLY the link, never its target.
            let ok = unsafe { RemoveDirectoryW(w.as_ptr()) };
            if ok == 0 {
                return Err(last_err());
            }
            return Ok(());
        }
        fs::remove_file(ext(path))
    }

    fn remove_folder(&self, path: &Path) -> io::Result<()> {
        fs::remove_dir(ext(path))
    }

    fn bin(&self, path: &Path) -> Bin {
        if sibling_shell_exe().is_none() {
            return Bin::No;
        }
        let Ok(root) = volume_root(path) else {
            return Bin::No;
        };
        // SAFETY: root is NUL-terminated UTF-16.
        let dtype = unsafe { GetDriveTypeW(root.as_ptr()) };
        if dtype == DRIVE_FIXED {
            Bin::Yes
        } else {
            Bin::No
        }
    }

    fn recycle(&self, path: &Path) -> io::Result<()> {
        let helper = sibling_shell_exe().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "kosh-shell.exe not found")
        })?;
        // Pass path strictly over stdin pipe (NEVER argv!).
        // Pass clean path first; kosh-shell falls back to GetShortPathNameW for >259-char paths.
        let arg_path = names::strip_windows_extended(&path.to_string_lossy());
        let mut child = Command::new(helper)
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            let mut payload = Vec::with_capacity(arg_path.len() + 12);
            payload.extend_from_slice(b"recycle\0");
            payload.extend_from_slice(arg_path.as_bytes());
            payload.extend_from_slice(b"\0\0");
            stdin.write_all(&payload)?;
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(RECYCLE_TIMEOUT_SECS);
        loop {
            match child.try_wait()? {
                Some(_) => break,
                None if std::time::Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "kosh-shell timeout",
                    ));
                }
                None => std::thread::sleep(Duration::from_millis(25)),
            }
        }
        let mut out = String::new();
        if let Some(mut stdout) = child.stdout.take() {
            let _ = stdout.read_to_string(&mut out);
        }
        if out.trim() == "OK 1" {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "recycle refused",
            ))
        }
    }
}

fn wide_null_os_checked(s: &std::ffi::OsStr) -> io::Result<Vec<u16>> {
    let mut w: Vec<u16> = s.encode_wide().collect();
    if w.contains(&0) {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    w.push(0);
    Ok(w)
}

/// Opens `path` using Win32 `ShellExecuteW` with zero `cmd.exe` shell parsing (B1).
pub fn open_with_os(path: &Path) -> io::Result<()> {
    let spec = crate::windows_shell_open_spec(path);
    let op = wide_null_str(spec.operation);
    let file = wide_null_os_checked(spec.file.as_os_str())?;
    // SAFETY: op and file are valid NUL-terminated UTF-16 buffers; null parameters/directory avoid
    // shell command-line parsing of `&`, `%`, and `^`.
    let rc = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            op.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            spec.show_cmd,
        )
    };
    if rc <= 32 {
        return Err(io::Error::other(format!("ShellExecuteW failed with code {rc}")));
    }
    Ok(())
}

/// Spawns `cmd.exe` directly in `dir` with `CREATE_NEW_CONSOLE` (zero `/C start` or `/K cd /D`: B1).
pub fn open_os_terminal(dir: &Path) -> io::Result<()> {
    let spec = crate::windows_terminal_spec(dir);
    Command::new(spec.program)
        .args(spec.args)
        .current_dir(&spec.current_dir)
        .creation_flags(spec.creation_flags)
        .spawn()
        .map(|_| ())
}

pub fn list_drives() -> Vec<crate::DriveInfo> {
    let mask = unsafe { GetLogicalDrives() };
    let mut out = Vec::new();
    for i in 0..26u8 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let letter = (b'A' + i) as char;
        let root = format!("{letter}:\\");
        let w = wide_null(Path::new(&root));
        let dtype = unsafe { GetDriveTypeW(w.as_ptr()) };
        let mut free_avail = 0u64;
        let mut total_bytes = 0u64;
        let mut total_free = 0u64;
        let got_space = unsafe {
            GetDiskFreeSpaceExW(
                w.as_ptr(),
                &mut free_avail,
                &mut total_bytes,
                &mut total_free,
            )
        } != 0;
        let mut label_buf = [0u16; 261];
        let mut serial = 0u32;
        let mut max_comp = 0u32;
        let mut fs_flags = 0u32;
        let ok = unsafe {
            GetVolumeInformationW(
                w.as_ptr(),
                label_buf.as_mut_ptr(),
                label_buf.len() as u32,
                &mut serial,
                &mut max_comp,
                &mut fs_flags,
                std::ptr::null_mut(),
                0,
            )
        };
        let label = if ok != 0 {
            let n = wide_to_os(&label_buf).to_string_lossy().into_owned();
            if n.is_empty() { root.clone() } else { format!("{n} ({letter}:)") }
        } else {
            root.clone()
        };
        out.push(crate::DriveInfo {
            id: if serial != 0 { u64::from(serial) } else { u64::from(i) + 1 },
            label,
            mount: PathBuf::from(root),
            total_bytes: if got_space { total_bytes } else { 0 },
            free_bytes: if got_space { free_avail } else { 0 },
            removable: dtype == DRIVE_REMOVABLE,
        });
    }
    out
}
