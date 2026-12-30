//! What the core knows of a disk. The real one is in `kosh-platform`; tests get a made-up one
//! that can run full, lose a drive or change a file at a chosen moment.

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

/// The same number on the same volume is the same file, whatever the path says.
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
    pub id: Option<FileId>,
}

impl Meta {
    pub fn is_same_file(&self, other: &Meta) -> bool {
        self.id.is_some() && self.id == other.id
    }

    /// Nobody wrote into it since `earlier` was read.
    pub fn is_unchanged(&self, earlier: &Meta) -> bool {
        self.kind == earlier.kind && self.id == earlier.id && (self.kind == Kind::Folder || (self.len == earlier.len && self.modified == earlier.modified))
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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Volume {
    pub id: u64,
    pub free: u64,
    /// The largest file it can hold, such as 4 GB on FAT32.
    pub largest_file: Option<u64>,
    /// A copy on the same volume shares its blocks with the original and needs no room.
    pub clones: bool,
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

/// Every call is about exactly the path it gets: nothing follows a link unless it says so.
pub trait Fs: Send + Sync {
    fn meta(&self, path: &Path) -> io::Result<Meta>;
    fn list(&self, folder: &Path) -> io::Result<Vec<Entry>>;
    /// The path with every link resolved.
    fn real_path(&self, path: &Path) -> io::Result<PathBuf>;
    /// The volume of an existing folder or file.
    fn volume(&self, path: &Path) -> io::Result<Volume>;
    fn create_folder(&self, path: &Path) -> io::Result<()>;
    /// Copies the whole file with its attributes to `to`, which must not exist. A stop is `Interrupted`. What was
    /// written until an error may stay under `to`: the caller removes it.
    fn copy_file(&self, from: &Path, to: &Path, tick: Tick) -> io::Result<()>;
    /// Makes the same link again at `to`, which must not exist.
    fn copy_link(&self, from: &Path, to: &Path) -> io::Result<()>;
    /// Compares every byte.
    fn same_content(&self, a: &Path, b: &Path, tick: Tick) -> io::Result<bool>;
    /// Writes the file through to the disk and gives it the date and the read-only mark of `like`.
    fn finish(&self, path: &Path, like: &Meta) -> io::Result<()>;
    /// Renames in one step. `AlreadyExists` when `to` is there, `CrossesDevices` when it is on another volume.
    fn rename_new(&self, from: &Path, to: &Path) -> io::Result<()>;
    /// Renames a file or link in one step onto the file `to`. When it fails, `to` is what it was. Also changes only
    /// the letter case of a name.
    fn replace(&self, from: &Path, to: &Path) -> io::Result<()>;
    /// Removes a file or a link for good, also a read-only one.
    fn remove_file(&self, path: &Path) -> io::Result<()>;
    /// Removes a folder that is empty.
    fn remove_folder(&self, path: &Path) -> io::Result<()>;
    fn bin(&self, path: &Path) -> Bin;
    /// Puts it into the recycle bin, or changes nothing. It never deletes for good.
    fn recycle(&self, path: &Path) -> io::Result<()>;
}
