//! What the core knows of a disk. The real one is in `kosh-platform`; tests get a made-up one
//! that can run full, lose a drive, lock a file, mark cloud-only, or change a file at a chosen moment.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    Folder,
    File,
    /// A symbolic link or a junction. Never followed when something is copied or deleted.
    Link,
}

/// Kind of reparse point / link (F7, F16).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ReparseKind {
    #[default]
    None,
    /// Symbolic link to a file or folder.
    Symlink,
    /// Windows directory junction (`IO_REPARSE_TAG_MOUNT_POINT`). Must be deleted with `RemoveDirectoryW`.
    Junction,
    /// Windows `AppExecLink` or other non-symlink reparse point (`WindowsApps`): skip safely.
    AppExecLink,
    /// Cloud placeholder reparse point (`IO_REPARSE_TAG_CLOUD*`). Never hydrate silently.
    Cloud,
    /// Unrecognized reparse tag: treat strictly as "do not touch" (never copy, move, or delete).
    Unknown,
}

impl ReparseKind {
    /// Returns true for reparse points Kosh Explorer must never modify, follow, or delete.
    pub fn is_untouchable(self) -> bool {
        matches!(self, ReparseKind::AppExecLink | ReparseKind::Unknown)
    }
}

/// An entry in a folder that could not be read during listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnreadableEntry {
    pub path: PathBuf,
    pub kind: io::ErrorKind,
    pub raw_os_error: Option<i32>,
}

/// Kind of file metadata that could not be preserved during copy/move.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetadataKind {
    Permissions,
    ExtendedAttributes,
    AlternateStreams,
}

/// The same number on the same volume is the same file, whatever the path says (F5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileId {
    pub volume: u64,
    pub file: u128,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Meta {
    pub kind: Kind,
    pub len: u64,
    pub modified: Option<SystemTime>,
    pub readonly: bool,
    /// Unix POSIX permission mode bits (`0o7777`) when available.
    pub mode: Option<u32>,
    pub id: Option<FileId>,
    /// Cloud-only placeholder (OneDrive `RECALL_ON_DATA_ACCESS`/`OFFLINE`, macOS `SF_DATALESS`) (F16).
    pub cloud_only: bool,
    /// Specific reparse kind when `kind == Kind::Link` or cloud placeholder (F7, F16).
    pub reparse: ReparseKind,
}

impl Meta {
    pub fn is_same_file(&self, other: &Meta) -> bool {
        self.id.is_some() && self.id == other.id
    }

    /// Nobody wrote into it since `earlier` was read (F2).
    pub fn is_unchanged(&self, earlier: &Meta) -> bool {
        self.kind == earlier.kind
            && self.id == earlier.id
            && (self.kind == Kind::Folder || (self.len == earlier.len && self.modified == earlier.modified))
    }
}

/// One name in a folder, with what the system tells along with it: no file is opened for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: OsString,
    pub kind: Kind,
    pub len: u64,
    /// Seconds since 1970; 0 when the system has none.
    pub modified: i64,
    pub hidden: bool,
    /// A link that leads to a folder: it opens like one.
    pub to_folder: bool,
    /// Online-only cloud placeholder; never opened or hydrated while listing/sizing (F16).
    pub cloud_only: bool,
    pub readonly: bool,
    pub reparse: ReparseKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Volume {
    pub id: u64,
    pub free: u64,
    /// The largest file it can hold, such as 4 GB - 1 on FAT32.
    pub largest_file: Option<u64>,
    /// A copy on the same volume shares its blocks with the original and needs no room.
    pub clones: bool,
    /// Filesystem behaves case-insensitively (NTFS, FAT32, exFAT, default APFS).
    pub case_insensitive: bool,
    /// FAT32 / exFAT where single-step case-only rename can no-op or fail (F6).
    pub needs_two_step_case_rename: bool,
}

/// Whether something can go to the recycle bin (the Trash).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bin {
    Yes,
    /// Network and USB drives often have none; also a file that is larger than the bin.
    No,
}

/// Called with the bytes done so far; `false` stops the copy. May block while the job is paused.
pub type Tick<'a> = &'a mut dyn FnMut(u64) -> bool;

/// Short fixed temporary file name for F1 (28 chars, never overflows 255-char component limit).
pub fn temp_part_name(nonce: u64) -> OsString {
    format!(".kosh-part-{nonce:016x}.tmp").into()
}

/// Short fixed temporary rename name for F6 two-step case-only rename.
pub fn temp_rename_name(nonce: u64) -> OsString {
    format!(".kosh-rn-{nonce:016x}").into()
}

/// Every call is about exactly the path it gets: nothing follows a link unless it says so.
pub trait Fs: Send + Sync {
    fn meta(&self, path: &Path) -> io::Result<Meta>;
    fn list(&self, folder: &Path) -> io::Result<Vec<Entry>>;
    /// Lists a folder and also returns any entries that could not be read, instead of silently dropping them.
    fn list_checked(&self, folder: &Path) -> io::Result<(Vec<Entry>, Vec<UnreadableEntry>)> {
        Ok((self.list(folder)?, Vec::new()))
    }
    /// The path with every link, junction, `..`, and `\\?\` spelling resolved (F4).
    fn real_path(&self, path: &Path) -> io::Result<PathBuf>;
    /// The volume of an existing folder or file.
    fn volume(&self, path: &Path) -> io::Result<Volume>;
    fn create_folder(&self, path: &Path) -> io::Result<()>;
    /// Attempts a zero-copy same-volume clone (`clonefile(2)` on macOS APFS) to `to`, which MUST
    /// NOT exist. Returns `Ok(true)` if cloned, `Ok(false)` when unsupported or cross-volume
    /// (caller falls back to [`Fs::copy_file_hashed`]), or `Err` on hard I/O errors.
    fn clone_file(&self, _from: &Path, _to: &Path) -> io::Result<bool> {
        Ok(false)
    }
    /// Copies the whole file to `to` (which MUST NOT exist — `create_new(true)`), streaming SHA-256
    /// of the source bytes during the copy (F1, F2). Returns the SHA-256 digest of the source bytes.
    /// A stop is `Interrupted`. What was written until an error may stay under `to`: the caller removes it.
    fn copy_file_hashed(&self, from: &Path, to: &Path, tick: Tick) -> io::Result<[u8; 32]>;
    /// Best-effort copy of extra metadata (macOS xattrs/tags/quarantine, Windows `Zone.Identifier` ADS).
    /// Returns the kinds that could NOT be preserved so callers report them honestly.
    fn copy_metadata(&self, _from: &Path, _to: &Path) -> Vec<MetadataKind> {
        Vec::new()
    }
    /// Flushes `path` to durable storage (`sync_all` / `FlushFileBuffers`) and re-reads it bypassing
    /// OS cache where supported (`F_NOCACHE` / `FILE_FLAG_NO_BUFFERING`), returning its SHA-256 digest (F2).
    fn sync_and_hash_uncached(&self, path: &Path, tick: Tick) -> io::Result<[u8; 32]>;
    /// Makes the same link again at `to`, which must not exist.
    /// On Windows without symlink privilege, returns `PermissionDenied` (raw 1314) — NEVER dereferences (F7).
    fn copy_link(&self, from: &Path, to: &Path) -> io::Result<()>;
    /// Flushes the file through to durable storage (`sync_all`) and gives it the date and read-only mark of `like` (F1, F14).
    fn finish(&self, path: &Path, like: &Meta) -> io::Result<()>;
    /// Renames in one step. `AlreadyExists` when `to` is there, `CrossesDevices` when on another volume.
    fn rename_new(&self, from: &Path, to: &Path) -> io::Result<()>;
    /// Writes a short crash-recovery manifest atomically (`create_new` + `sync_all`) before a
    /// colliding two-phase batch rename. Removed once the batch completes or rolls back.
    fn write_manifest(&self, _path: &Path, _bytes: &[u8]) -> io::Result<()> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
    /// Renames a file or link in one step onto `to`. When it fails, `to` is what it was (F8).
    /// Also handles case-only rename when `from` and `to` differ only in letter case (F6).
    fn replace(&self, from: &Path, to: &Path) -> io::Result<()>;
    /// Clears or restores the read-only mark on an existing file (used strictly after F14 confirmation on Windows).
    fn set_readonly(&self, path: &Path, readonly: bool) -> io::Result<()>;
    /// Removes a file or a file symlink for good, also a read-only one (F14 checked by caller).
    fn remove_file(&self, path: &Path) -> io::Result<()>;
    /// Removes a directory symlink or Windows junction (`RemoveDirectoryW`) without descending into its target (F7).
    fn remove_link(&self, path: &Path, reparse: ReparseKind) -> io::Result<()>;
    /// Removes a folder that is empty.
    fn remove_folder(&self, path: &Path) -> io::Result<()>;
    fn bin(&self, path: &Path) -> Bin;
    /// Puts it into the recycle bin, or changes nothing. MUST NEVER permanently delete (F11).
    fn recycle(&self, path: &Path) -> io::Result<()>;
}
