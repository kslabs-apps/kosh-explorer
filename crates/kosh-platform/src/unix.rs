//! Unix / macOS implementation of [`kosh_core::fsys::Fs`].
//!
//! Uses:
//! - `F_NOCACHE` on macOS for F2 target verification reads and stream-copy fallback
//! - APFS `clonefile(2)` with `CLONE_NOFOLLOW` for zero-copy same-volume copies (< 1 ms, 0 extra bytes)
//! - `renamex_np(..., RENAME_EXCL)` on macOS for atomic non-replacing `rename_new`
//! - `symlink_metadata` / `lstat` so links are never dereferenced (F7)
//! - `SF_DATALESS` detection (F16) and `(st_dev, st_ino)` for F5
//! - `File::set_modified` and POSIX `mode` restoration in `finish()` (before read-only mark)
//! - macOS extended attributes (`tags`, `com.apple.quarantine`, etc.) copy with honest warning reporting
//! - macOS `NSFileManager trashItemAtURL:` for real Trash support (never permanently deletes: F11)

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use kosh_core::fsys::{
    Bin, Entry, FileId, Fs, Kind, Meta, MetadataKind, ReparseKind, Tick, UnreadableEntry, Volume,
};
use ks_utility::sha256::Sha256;

#[cfg(target_os = "macos")]
const SF_DATALESS: u32 = 0x4000_0000;
#[cfg(target_os = "macos")]
const UF_HIDDEN: u32 = 0x0000_8000;
#[cfg(target_os = "macos")]
const F_NOCACHE: i32 = 48;
#[cfg(target_os = "macos")]
const RENAME_EXCL: u32 = 0x0000_0004;
#[cfg(target_os = "macos")]
const XATTR_NOFOLLOW: i32 = 0x0001;
#[cfg(target_os = "macos")]
const CLONE_NOFOLLOW: u32 = 0x0001;
#[cfg(target_os = "macos")]
const ERRNO_EPERM: i32 = 1;
#[cfg(target_os = "macos")]
const ERRNO_EXDEV: i32 = 18;
#[cfg(target_os = "macos")]
const ERRNO_EINVAL: i32 = 22;
#[cfg(target_os = "macos")]
const ERRNO_ENOTSUP: i32 = 45;
#[cfg(target_os = "macos")]
const ERRNO_ENOSYS: i32 = 78;

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn clonefile(
        src: *const std::os::raw::c_char,
        dst: *const std::os::raw::c_char,
        flags: u32,
    ) -> std::os::raw::c_int;
    fn fcntl(fd: i32, cmd: i32, ...) -> i32;
    fn renamex_np(
        from: *const std::os::raw::c_char,
        to: *const std::os::raw::c_char,
        flags: u32,
    ) -> std::os::raw::c_int;
    fn listxattr(
        path: *const std::os::raw::c_char,
        namebuf: *mut std::os::raw::c_char,
        size: usize,
        options: std::os::raw::c_int,
    ) -> isize;
    fn getxattr(
        path: *const std::os::raw::c_char,
        name: *const std::os::raw::c_char,
        value: *mut std::ffi::c_void,
        size: usize,
        position: u32,
        options: std::os::raw::c_int,
    ) -> isize;
    fn setxattr(
        path: *const std::os::raw::c_char,
        name: *const std::os::raw::c_char,
        value: *const std::ffi::c_void,
        size: usize,
        position: u32,
        options: std::os::raw::c_int,
    ) -> std::os::raw::c_int;
}

/// Returns true when a `clonefile(2)` errno means the caller should fall back to streaming copy.
pub fn is_clone_fallback_errno(errno: i32) -> bool {
    #[cfg(target_os = "macos")]
    {
        matches!(errno, ERRNO_EPERM | ERRNO_EXDEV | ERRNO_EINVAL | ERRNO_ENOTSUP | ERRNO_ENOSYS)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = errno;
        true
    }
}

/// Returns true on macOS where `fcntl(fd, F_NOCACHE, 1)` is issued for F2 verification reads.
pub fn is_macos_nocache_supported() -> bool {
    cfg!(target_os = "macos")
}

/// Moves `path` to the macOS Trash via `NSFileManager` and returns the resulting URL path in Trash
/// (so automated tests can clean up strictly their own trashed test file).
#[cfg(target_os = "macos")]
pub fn trash_item_returning_path(path: &Path) -> io::Result<Option<PathBuf>> {
    mac_trash_item(path)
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
        mode: Some(m.permissions().mode() & 0o7777),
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
        Ok(self.list_checked(folder)?.0)
    }

    fn list_checked(&self, folder: &Path) -> io::Result<(Vec<Entry>, Vec<UnreadableEntry>)> {
        let mut out = Vec::new();
        let mut unreadable = Vec::new();
        for item in fs::read_dir(folder)? {
            let item = match item {
                Ok(it) => it,
                Err(e) => {
                    unreadable.push(UnreadableEntry {
                        path: folder.to_path_buf(),
                        kind: e.kind(),
                        raw_os_error: e.raw_os_error(),
                    });
                    continue;
                }
            };
            let item_path = item.path();
            let name = item.file_name();
            let m = match fs::symlink_metadata(&item_path) {
                Ok(m) => m,
                Err(e) => {
                    unreadable.push(UnreadableEntry {
                        path: item_path,
                        kind: e.kind(),
                        raw_os_error: e.raw_os_error(),
                    });
                    continue;
                }
            };
            let meta = meta_from_std(&m);
            let to_folder = if meta.kind == Kind::Folder {
                true
            } else if meta.kind == Kind::Link {
                fs::metadata(&item_path).is_ok_and(|tm| tm.is_dir())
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
        Ok((out, unreadable))
    }

    fn real_path(&self, path: &Path) -> io::Result<PathBuf> {
        fs::canonicalize(path)
    }

    fn volume(&self, path: &Path) -> io::Result<Volume> {
        let m = fs::symlink_metadata(path)?;
        #[cfg(target_os = "macos")]
        let info = mac_statfs(path)?;
        #[cfg(target_os = "macos")]
        let (free, clones, largest_file, needs_two_step_case_rename) = {
            let clones = info.fstype == "apfs";
            let largest_file = if info.fstype == "msdos" {
                Some(u32::MAX as u64)
            } else {
                None
            };
            let two_step = matches!(info.fstype.as_str(), "msdos" | "exfat");
            (info.free, clones, largest_file, two_step)
        };
        #[cfg(not(target_os = "macos"))]
        let (free, clones, largest_file, needs_two_step_case_rename) = (0, false, None, false);
        Ok(Volume {
            id: m.dev(),
            free,
            largest_file,
            clones,
            case_insensitive: cfg!(target_os = "macos"),
            needs_two_step_case_rename,
        })
    }

    fn create_folder(&self, path: &Path) -> io::Result<()> {
        fs::create_dir(path)
    }

    fn clone_file(&self, from: &Path, to: &Path) -> io::Result<bool> {
        #[cfg(target_os = "macos")]
        {
            clone_file_apfs(from, to)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (from, to);
            Ok(false)
        }
    }

    fn copy_file_hashed(&self, from: &Path, to: &Path, tick: Tick) -> io::Result<[u8; 32]> {
        let mut src = File::open(from)?;
        #[cfg(target_os = "macos")]
        {
            use std::os::fd::AsRawFd;
            // Bypass page cache on streaming fallback reads (F2 / Spec 83 §3.5).
            // SAFETY: `src` is a valid open file descriptor owned by this function.
            unsafe {
                let _ = fcntl(src.as_raw_fd(), F_NOCACHE, 1);
            }
        }
        // Start private (`0o600`) so restricted source files are never briefly world-readable
        // before `finish()` restores the source's POSIX mode.
        let mut dst = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(to)?;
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
        #[cfg(target_os = "macos")]
        {
            copy_macos_xattrs(from, to)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (from, to);
            Vec::new()
        }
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
        let f = OpenOptions::new().write(true).open(path)?;
        f.sync_all()?;
        if let Some(m) = like.modified {
            f.set_modified(m)?;
        }
        drop(f);
        if let Some(mode) = like.mode {
            fs::set_permissions(path, fs::Permissions::from_mode(mode & 0o7777))?;
        } else if like.readonly {
            let mut perms = fs::symlink_metadata(path)?.permissions();
            perms.set_readonly(true);
            fs::set_permissions(path, perms)?;
        }
        Ok(())
    }

    fn rename_new(&self, from: &Path, to: &Path) -> io::Result<()> {
        #[cfg(target_os = "macos")]
        {
            use std::ffi::CString;
            use std::os::unix::ffi::OsStrExt;
            let c_from = CString::new(from.as_os_str().as_bytes())
                .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
            let c_to = CString::new(to.as_os_str().as_bytes())
                .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
            // SAFETY: c_from and c_to are valid NUL-terminated byte strings; RENAME_EXCL guarantees
            // atomic failure with EEXIST if `to` exists (no TOCTOU overwrite race).
            let rc = unsafe { renamex_np(c_from.as_ptr(), c_to.as_ptr(), RENAME_EXCL) };
            if rc != 0 {
                let err = io::Error::last_os_error();
                if matches!(err.raw_os_error(), Some(ERRNO_ENOTSUP | ERRNO_EINVAL)) {
                    return rename_new_fallback(from, to);
                }
                return Err(err);
            }
            Ok(())
        }
        #[cfg(not(target_os = "macos"))]
        {
            rename_new_fallback(from, to)
        }
    }

    fn write_manifest(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        if let Err(e) = f.write_all(bytes).and_then(|()| f.sync_all()) {
            drop(f);
            let _ = fs::remove_file(path);
            return Err(e);
        }
        Ok(())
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
        #[cfg(target_os = "macos")]
        {
            match mac_statfs(path) {
                Ok(info) => {
                    if matches!(
                        info.fstype.as_str(),
                        "smbfs" | "nfs" | "afpfs" | "webdav" | "ftpfs" | "cifs"
                    ) {
                        Bin::No
                    } else {
                        Bin::Yes
                    }
                }
                Err(_) => Bin::No,
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = path;
            Bin::No
        }
    }

    fn recycle(&self, path: &Path) -> io::Result<()> {
        #[cfg(target_os = "macos")]
        {
            mac_trash_item(path).map(|_| ())
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = path;
            Err(io::Error::from(io::ErrorKind::Unsupported))
        }
    }
}

fn rename_new_fallback(from: &Path, to: &Path) -> io::Result<()> {
    let is_dir = fs::symlink_metadata(from)?.is_dir();
    if is_dir {
        match fs::symlink_metadata(to) {
            Ok(_) => return Err(io::Error::from(io::ErrorKind::AlreadyExists)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        return fs::rename(from, to);
    }
    // Atomically reserve `to` for regular files / symlinks (`O_CREAT | O_EXCL`); never use a file
    // placeholder for directories (`rename(dir, file)` fails with ENOTDIR).
    let placeholder = OpenOptions::new().write(true).create_new(true).open(to)?;
    drop(placeholder);
    if let Err(e) = fs::rename(from, to) {
        let _ = fs::remove_file(to);
        return Err(e);
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn clone_file_apfs(from: &Path, to: &Path) -> io::Result<bool> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let src_meta = fs::symlink_metadata(from)?;
    if !src_meta.file_type().is_file() {
        return Ok(false);
    }
    let Some(dst_parent) = to.parent() else {
        return Ok(false);
    };
    let dst_parent_meta = fs::symlink_metadata(dst_parent)?;
    // Only attempt COW clone on the same volume (`st_dev`); cross-volume falls back cleanly.
    if src_meta.dev() != dst_parent_meta.dev() {
        return Ok(false);
    }

    let c_from = CString::new(from.as_os_str().as_bytes())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let c_to = CString::new(to.as_os_str().as_bytes())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    // SAFETY: `c_from` and `c_to` are valid NUL-terminated paths; `CLONE_NOFOLLOW` prevents
    // following symlinks (F7). `clonefile` fails with EEXIST if `to` already exists.
    let rc = unsafe { clonefile(c_from.as_ptr(), c_to.as_ptr(), CLONE_NOFOLLOW) };
    if rc == 0 {
        return Ok(true);
    }
    let err = io::Error::last_os_error();
    if err.raw_os_error().is_some_and(is_clone_fallback_errno) {
        return Ok(false);
    }
    Err(err)
}

#[cfg(target_os = "macos")]
fn copy_macos_xattrs(from: &Path, to: &Path) -> Vec<MetadataKind> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let Ok(c_from) = CString::new(from.as_os_str().as_bytes()) else {
        return vec![MetadataKind::ExtendedAttributes];
    };
    let Ok(c_to) = CString::new(to.as_os_str().as_bytes()) else {
        return vec![MetadataKind::ExtendedAttributes];
    };
    // SAFETY: c_from is NUL-terminated; passing null buffer and 0 size queries required length.
    let size = unsafe { listxattr(c_from.as_ptr(), std::ptr::null_mut(), 0, XATTR_NOFOLLOW) };
    if size == 0 {
        return Vec::new();
    }
    if size < 0 {
        let e = io::Error::last_os_error();
        if matches!(e.raw_os_error(), Some(45 | 93)) {
            // ENOTSUP / ENOATTR: source filesystem has no xattrs.
            return Vec::new();
        }
        return vec![MetadataKind::ExtendedAttributes];
    }
    let mut names_buf = vec![0u8; size as usize];
    // SAFETY: names_buf is writable and sized to `size`.
    let got = unsafe {
        listxattr(
            c_from.as_ptr(),
            names_buf.as_mut_ptr().cast(),
            names_buf.len(),
            XATTR_NOFOLLOW,
        )
    };
    if got < 0 {
        return vec![MetadataKind::ExtendedAttributes];
    }
    names_buf.truncate(got as usize);

    let mut failed = false;
    for raw_name in names_buf.split(|&b| b == 0).filter(|n| !n.is_empty()) {
        // Kernel-managed provenance attribute cannot be copied manually.
        if raw_name == b"com.apple.provenance" {
            continue;
        }
        let Ok(c_name) = CString::new(raw_name) else {
            failed = true;
            continue;
        };
        // SAFETY: c_from and c_name are NUL-terminated; null value/0 size queries attribute length.
        let vlen = unsafe {
            getxattr(
                c_from.as_ptr(),
                c_name.as_ptr(),
                std::ptr::null_mut(),
                0,
                0,
                XATTR_NOFOLLOW,
            )
        };
        if vlen < 0 {
            failed = true;
            continue;
        }
        let mut val = vec![0u8; vlen as usize];
        if vlen > 0 {
            // SAFETY: val is writable and sized to `vlen`.
            let vgot = unsafe {
                getxattr(
                    c_from.as_ptr(),
                    c_name.as_ptr(),
                    val.as_mut_ptr().cast(),
                    val.len(),
                    0,
                    XATTR_NOFOLLOW,
                )
            };
            if vgot < 0 {
                failed = true;
                continue;
            }
            val.truncate(vgot as usize);
        }
        // SAFETY: c_to, c_name are NUL-terminated and val holds valid readable bytes of len val.len().
        let ptr = if val.is_empty() {
            std::ptr::null()
        } else {
            val.as_ptr().cast()
        };
        let rc = unsafe {
            setxattr(
                c_to.as_ptr(),
                c_name.as_ptr(),
                ptr,
                val.len(),
                0,
                XATTR_NOFOLLOW,
            )
        };
        if rc != 0 {
            failed = true;
        }
    }
    if failed {
        vec![MetadataKind::ExtendedAttributes]
    } else {
        Vec::new()
    }
}

#[cfg(target_os = "macos")]
fn mac_trash_item(path: &Path) -> io::Result<Option<PathBuf>> {
    use std::ffi::{CStr, CString, c_char, c_void};
    use std::os::unix::ffi::OsStrExt;

    #[link(name = "Foundation", kind = "framework")]
    #[link(name = "objc")]
    unsafe extern "C" {
        fn objc_getClass(name: *const c_char) -> *mut c_void;
        fn sel_registerName(name: *const c_char) -> *mut c_void;
        fn objc_msgSend();
    }

    struct AutoreleasePool(*mut c_void);
    impl Drop for AutoreleasePool {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let sel_drain = sel_registerName(c"drain".as_ptr());
                    let send: unsafe extern "C" fn(*mut c_void, *mut c_void) =
                        std::mem::transmute(objc_msgSend as *const ());
                    send(self.0, sel_drain);
                }
            }
        }
    }

    let is_dir = fs::symlink_metadata(path).map(|m| m.is_dir())?;
    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;

    // SAFETY: All Objective-C classes/selectors are standard Foundation symbols; `objc_msgSend`
    // is transmuted to each exact method signature (required on arm64/x86_64); pool drains on return.
    unsafe {
        let send_0: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
            std::mem::transmute(objc_msgSend as *const ());
        let send_url: unsafe extern "C" fn(
            *mut c_void,
            *mut c_void,
            *const c_char,
            i8,
            *mut c_void,
        ) -> *mut c_void = std::mem::transmute(objc_msgSend as *const ());
        let send_trash: unsafe extern "C" fn(
            *mut c_void,
            *mut c_void,
            *mut c_void,
            *mut *mut c_void,
            *mut *mut c_void,
        ) -> i8 = std::mem::transmute(objc_msgSend as *const ());
        let send_cstr: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *const c_char =
            std::mem::transmute(objc_msgSend as *const ());

        let pool_cls = objc_getClass(c"NSAutoreleasePool".as_ptr());
        let sel_alloc = sel_registerName(c"alloc".as_ptr());
        let sel_init = sel_registerName(c"init".as_ptr());
        let raw_pool = send_0(send_0(pool_cls, sel_alloc), sel_init);
        let _pool = AutoreleasePool(raw_pool);

        let url_cls = objc_getClass(c"NSURL".as_ptr());
        let sel_file_url = sel_registerName(c"fileURLWithFileSystemRepresentation:isDirectory:relativeToURL:".as_ptr());
        let url = send_url(
            url_cls,
            sel_file_url,
            c_path.as_ptr(),
            i8::from(is_dir),
            std::ptr::null_mut(),
        );
        if url.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "could not build NSURL for Trash",
            ));
        }

        let fm_cls = objc_getClass(c"NSFileManager".as_ptr());
        let sel_default = sel_registerName(c"defaultManager".as_ptr());
        let fm = send_0(fm_cls, sel_default);
        if fm.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "NSFileManager unavailable",
            ));
        }

        let sel_trash = sel_registerName(c"trashItemAtURL:resultingItemURL:error:".as_ptr());
        let mut resulting: *mut c_void = std::ptr::null_mut();
        let mut ns_err: *mut c_void = std::ptr::null_mut();
        let ok = send_trash(fm, sel_trash, url, &mut resulting, &mut ns_err);
        if ok == 0 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "macOS Trash refused item",
            ));
        }

        if resulting.is_null() {
            return Ok(None);
        }
        let sel_fsr = sel_registerName(c"fileSystemRepresentation".as_ptr());
        let rep = send_cstr(resulting, sel_fsr);
        if rep.is_null() {
            return Ok(None);
        }
        let bytes = CStr::from_ptr(rep).to_bytes();
        Ok(Some(PathBuf::from(std::ffi::OsStr::from_bytes(bytes))))
    }
}

#[cfg(target_os = "macos")]
struct MacStatFs {
    free: u64,
    total: u64,
    fstype: String,
}

#[cfg(target_os = "macos")]
fn mac_statfs(path: &Path) -> io::Result<MacStatFs> {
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
    let c = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let mut sf = std::mem::MaybeUninit::<StatFs>::zeroed();
    // SAFETY: c is NUL-terminated and sf points to writable StatFs memory.
    let rc = unsafe { statfs(c.as_ptr(), sf.as_mut_ptr()) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: statfs returned 0.
    let sf = unsafe { sf.assume_init() };
    let free = sf.f_bavail.saturating_mul(u64::from(sf.f_bsize));
    let total = sf.f_blocks.saturating_mul(u64::from(sf.f_bsize));
    let fstype: String = sf
        .f_fstypename
        .iter()
        .take_while(|&&ch| ch != 0)
        .map(|&ch| ch as u8 as char)
        .collect();
    Ok(MacStatFs { free, total, fstype })
}

pub fn list_drives() -> Vec<crate::DriveInfo> {
    #[cfg(target_os = "macos")]
    {
        let mut out = Vec::new();
        if let Ok(entries) = fs::read_dir("/Volumes") {
            for (idx, ent) in entries.flatten().enumerate() {
                let p = ent.path();
                let name = ent.file_name().to_string_lossy().into_owned();
                let (free, total) = mac_statfs(&p).map_or((0, 0), |s| (s.free, s.total));
                let removable = fs::symlink_metadata(&p)
                    .map(|m| m.dev())
                    .ok()
                    .zip(fs::symlink_metadata("/").map(|m| m.dev()).ok())
                    .is_some_and(|(d, root)| d != root);
                out.push(crate::DriveInfo {
                    id: idx as u64 + 1,
                    label: name,
                    mount: p,
                    total_bytes: total,
                    free_bytes: free,
                    removable,
                });
            }
        }
        out
    }
    #[cfg(not(target_os = "macos"))]
    {
        vec![crate::DriveInfo {
            id: 1,
            label: "/".into(),
            mount: PathBuf::from("/"),
            total_bytes: 0,
            free_bytes: 0,
            removable: false,
        }]
    }
}
