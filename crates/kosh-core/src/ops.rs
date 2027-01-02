//! File operations engine honoring EVERY safety rule F1–F18.
//!
//! No window, no threads of its own: takes a [`Job`], an [`Fs`], a [`Decide`] callback, and a
//! [`Progress`] callback, and returns a [`Report`].

use std::collections::HashSet;
use std::ffi::OsStr;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::fsys::{
    Bin, FileId, Fs, Kind, Meta, MetadataKind, ReparseKind, UnreadableEntry, temp_part_name,
    temp_rename_name,
};
use crate::names::{self, BadName};

static NONCE: AtomicU64 = AtomicU64::new(1);

fn next_nonce() -> u64 {
    let n = NONCE.fetch_add(1, Ordering::Relaxed);
    let mix = n.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x517C_C1B7_2722_0A95;
    mix ^ (mix >> 29)
}

/// High-level operation requested by the user.
#[derive(Debug, Clone)]
pub enum Job {
    Copy {
        sources: Vec<PathBuf>,
        dest_dir: PathBuf,
        windows_rules: bool,
    },
    Move {
        sources: Vec<PathBuf>,
        dest_dir: PathBuf,
        windows_rules: bool,
    },
    Rename {
        source: PathBuf,
        new_name: String,
        windows_rules: bool,
    },
    Delete {
        sources: Vec<PathBuf>,
        /// True for `Shift+Delete` (F12). Always prompts with safe button default.
        permanent: bool,
    },
    CreateFolder {
        parent: PathBuf,
        name: String,
        windows_rules: bool,
    },
}

/// What the engine needs the user to decide.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Question {
    /// Target already exists and is a file or link (F5, F8).
    Conflict {
        source_name: String,
        target_name: String,
        same_file: bool,
        target_readonly: bool,
    },
    /// Replacing/deleting a read-only file or overwriting a read-only target (F14).
    /// NEVER bypassed by "Do the same for all others".
    ConfirmReadOnly {
        name: String,
        action: ReadOnlyAction,
    },
    /// Delete cannot use Recycle Bin (F11) or user pressed Shift+Delete (F12).
    /// Default focus MUST be Cancel (safe button).
    ConfirmPermanentDelete {
        count: u64,
        first_name: String,
        no_bin: bool,
    },
    /// Source file is cloud-only (OneDrive/iCloud placeholder) (F16).
    ConfirmHydrate {
        name: String,
        len: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadOnlyAction {
    Replace,
    PermanentDelete,
}

/// User's answer to a [`Question`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Replace { apply_all: bool },
    KeepBoth { apply_all: bool },
    Skip { apply_all: bool },
    /// Explicitly confirms F14 / F11 / F12 / F16 for THIS item (never sets `apply_all` for F14).
    Confirm,
    Cancel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    UserSkipped,
    SameFile,
    IntoSelf,
    InvalidName(BadName),
    InUse,
    PermissionDenied,
    LinkNotPermitted,
    AppExecLink,
    UnknownReparse,
    CloudDeclined,
    ReadOnlyDeclined,
    SourceChanged,
    VerifyMismatch,
    DiskFull { missing_bytes: u64 },
    FileTooLarge { max_bytes: u64 },
    DriveRemoved,
    Io(io::ErrorKind),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedItem {
    pub path: PathBuf,
    pub reason: SkipReason,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProgressInfo {
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub items_done: u64,
    pub items_total: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetadataWarning {
    pub path: PathBuf,
    pub kind: MetadataKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenamedItem {
    pub source: PathBuf,
    pub from: PathBuf,
    pub to: PathBuf,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    pub completed: u64,
    pub bytes_copied: u64,
    pub skipped: Vec<SkippedItem>,
    /// Files and links saved under an alternate name (for example auto-`KeepBoth` on duplicate targets written by this job, KE-012).
    pub renamed: Vec<RenamedItem>,
    /// Metadata (e.g., xattrs/tags/quarantine/ADS) that could not be preserved for a copied/moved file.
    pub metadata_warnings: Vec<MetadataWarning>,
    pub cancelled: bool,
    /// Set if job halted early because target ran out of space (F10).
    pub space_missing: Option<u64>,
    /// Set if job halted early because source/target drive disappeared.
    pub drive_lost: bool,
}

pub type Decide<'a> = &'a mut dyn FnMut(Question) -> Answer;
pub type Progress<'a> = &'a mut dyn FnMut(&ProgressInfo) -> bool;

struct Ctx<'a> {
    fs: &'a dyn Fs,
    decide: Decide<'a>,
    progress: Progress<'a>,
    cancel: &'a AtomicBool,
    info: ProgressInfo,
    report: Report,
    conflict_all: Option<ConflictDefault>,
    windows_rules: bool,
    /// Post-write OS file IDs of files/links placed by this job (KE-012).
    written_ids: HashSet<FileId>,
    /// Fallback canonical `(parent, name)` keys for filesystems that do not report `Meta.id` (KE-012).
    written_keys: HashSet<(PathBuf, String)>,
    /// Destination root of the current copy/move job, bounding ancestor walks (KE-012 S1).
    job_dest_dir: Option<PathBuf>,
    /// Post-move OS file IDs of folders renamed whole onto the destination volume (KE-012 S1).
    moved_whole_dir_ids: HashSet<FileId>,
    /// Fallback canonical `(parent, name)` keys for whole-moved folders without `Meta.id` (KE-012 S1).
    moved_whole_dir_keys: HashSet<(PathBuf, String)>,
}

enum WrittenCollision {
    NotWritten,
    Skip,
    KeepBoth(PathBuf),
}

#[derive(Clone, Copy)]
enum ConflictDefault {
    Replace,
    KeepBoth,
    Skip,
}

impl<'a> Ctx<'a> {
    fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    fn tick(&mut self, delta: u64) -> bool {
        if self.is_cancelled() {
            self.report.cancelled = true;
            return false;
        }
        self.info.bytes_done = self.info.bytes_done.saturating_add(delta);
        if !(self.progress)(&self.info) {
            self.cancel.store(true, Ordering::Relaxed);
            self.report.cancelled = true;
            return false;
        }
        true
    }

    fn skip(&mut self, path: &Path, reason: SkipReason) {
        self.report.skipped.push(SkippedItem { path: path.to_path_buf(), reason });
    }

    fn is_written_by_job(&self, target: &Path, dst_meta: &Meta, case_insensitive: bool) -> bool {
        let direct_hit = if let Some(id) = dst_meta.id {
            self.written_ids.contains(&id)
        } else {
            canonical_entry_key(self.fs, target, case_insensitive)
                .is_some_and(|k| self.written_keys.contains(&k))
        };
        if direct_hit {
            return true;
        }
        if self.moved_whole_dir_ids.is_empty() && self.moved_whole_dir_keys.is_empty() {
            return false;
        }
        let mut anc = target.parent();
        while let Some(dir) = anc {
            if self.job_dest_dir.as_deref().is_some_and(|root| dir == root) {
                break;
            }
            if let Ok(m) = self.fs.meta(dir) {
                let hit = if let Some(id) = m.id {
                    self.moved_whole_dir_ids.contains(&id)
                } else {
                    canonical_entry_key(self.fs, dir, case_insensitive)
                        .is_some_and(|k| self.moved_whole_dir_keys.contains(&k))
                };
                if hit {
                    return true;
                }
            }
            anc = dir.parent();
        }
        false
    }

    fn record_moved_whole_dir(&mut self, dir_path: &Path, case_insensitive: bool) {
        if let Ok(meta) = self.fs.meta(dir_path)
            && let Some(id) = meta.id
        {
            self.moved_whole_dir_ids.insert(id);
            return;
        }
        if let Some(key) = canonical_entry_key(self.fs, dir_path, case_insensitive) {
            self.moved_whole_dir_keys.insert(key);
        }
    }

    fn record_written(&mut self, dest_path: &Path, case_insensitive: bool) {
        if let Ok(meta) = self.fs.meta(dest_path)
            && let Some(id) = meta.id
        {
            self.written_ids.insert(id);
            return;
        }
        if let Some(key) = canonical_entry_key(self.fs, dest_path, case_insensitive) {
            self.written_keys.insert(key);
        }
    }

    fn resolve_written_collision(
        &mut self,
        dest_dir: &Path,
        target: &Path,
        dst_meta: &Meta,
        is_folder: bool,
        case_insensitive: bool,
    ) -> WrittenCollision {
        if !self.is_written_by_job(target, dst_meta, case_insensitive) {
            return WrittenCollision::NotWritten;
        }
        if matches!(self.conflict_all, Some(ConflictDefault::Skip)) {
            return WrittenCollision::Skip;
        }
        let alt = find_free_name(
            self.fs,
            dest_dir,
            target.file_name().unwrap_or_default(),
            is_folder,
            self.windows_rules,
        );
        WrittenCollision::KeepBoth(alt)
    }

    fn record_renamed(&mut self, source: &Path, from: &Path, to: &Path) {
        if from != to {
            self.report.renamed.push(RenamedItem {
                source: source.to_path_buf(),
                from: from.to_path_buf(),
                to: to.to_path_buf(),
            });
        }
    }
}

/// Runs a file operation job synchronously on the caller's worker thread.
pub fn run(
    fs: &dyn Fs,
    job: Job,
    cancel: &AtomicBool,
    decide: Decide<'_>,
    progress: Progress<'_>,
) -> Report {
    let windows_rules = match &job {
        Job::Copy { windows_rules, .. }
        | Job::Move { windows_rules, .. }
        | Job::Rename { windows_rules, .. }
        | Job::CreateFolder { windows_rules, .. } => *windows_rules,
        Job::Delete { .. } => false,
    };
    let mut ctx = Ctx {
        fs,
        decide,
        progress,
        cancel,
        info: ProgressInfo::default(),
        report: Report::default(),
        conflict_all: None,
        windows_rules,
        written_ids: HashSet::new(),
        written_keys: HashSet::new(),
        job_dest_dir: None,
        moved_whole_dir_ids: HashSet::new(),
        moved_whole_dir_keys: HashSet::new(),
    };

    match job {
        Job::Copy { sources, dest_dir, .. } => run_copy_or_move(&mut ctx, &sources, &dest_dir, false),
        Job::Move { sources, dest_dir, .. } => run_copy_or_move(&mut ctx, &sources, &dest_dir, true),
        Job::Rename { source, new_name, windows_rules } => run_rename(&mut ctx, &source, &new_name, windows_rules),
        Job::Delete { sources, permanent } => run_delete(&mut ctx, &sources, permanent),
        Job::CreateFolder { parent, name, windows_rules } => run_create_folder(&mut ctx, &parent, &name, windows_rules),
    }

    ctx.report
}

/// F15 check for a single filename component before touching disk.
fn validate_component(name: &OsStr, windows: bool) -> Result<(), BadName> {
    let s = name.to_string_lossy();
    names::check(&s, windows)
}

/// Normalizes a canonical path for component-based `starts_with` comparison (F4).
fn normalize_for_inside_check(path: &Path, case_insensitive: bool) -> PathBuf {
    let stripped = names::strip_windows_extended(&path.to_string_lossy());
    if !case_insensitive {
        return PathBuf::from(stripped);
    }
    let mut out = PathBuf::new();
    for comp in Path::new(&stripped).components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str().to_string_lossy().to_lowercase()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::Normal(n) => out.push(n.to_string_lossy().to_lowercase()),
            Component::CurDir | Component::ParentDir => out.push(comp.as_os_str()),
        }
    }
    out
}

/// Returns true if `target_dir` is equal to or inside `source_dir` (F4).
fn is_inside_or_same(fs: &dyn Fs, source_dir: &Path, target_dir: &Path, case_insensitive: bool) -> io::Result<bool> {
    let real_src = fs.real_path(source_dir)?;
    let real_dst = fs.real_path(target_dir)?;
    let a = normalize_for_inside_check(&real_src, case_insensitive);
    let b = normalize_for_inside_check(&real_dst, case_insensitive);
    // Component-based starts_with: C:\Work2 does NOT start_with C:\Work (F4).
    Ok(b.starts_with(&a))
}

/// Canonicalizes the parent folder + entry name WITHOUT dereferencing the entry itself,
/// so self-move protection works even for symlinks, folders, and cloud placeholders (F5, F7).
fn canonical_entry_key(fs: &dyn Fs, path: &Path, case_insensitive: bool) -> Option<(PathBuf, String)> {
    let parent = path.parent()?;
    let name = path.file_name()?;
    let real_parent = fs.real_path(parent).ok()?;
    let norm_parent = normalize_for_inside_check(&real_parent, case_insensitive);
    let name_s = name.to_string_lossy();
    let norm_name = if case_insensitive {
        name_s.to_lowercase()
    } else {
        name_s.into_owned()
    };
    Some((norm_parent, norm_name))
}

fn is_same_entry_path(fs: &dyn Fs, src: &Path, target: &Path, case_insensitive: bool) -> bool {
    let Some(a) = canonical_entry_key(fs, src, case_insensitive) else { return false };
    let Some(b) = canonical_entry_key(fs, target, case_insensitive) else { return false };
    a == b
}

fn skip_reason_for_reparse(reparse: ReparseKind) -> SkipReason {
    if reparse == ReparseKind::Unknown {
        SkipReason::UnknownReparse
    } else {
        SkipReason::AppExecLink
    }
}

fn skip_reason_for_unreadable(u: &UnreadableEntry) -> SkipReason {
    let err = match u.raw_os_error {
        Some(code) => io::Error::from_raw_os_error(code),
        None => io::Error::from(u.kind),
    };
    map_io_reason(&err)
}

fn map_io_reason(err: &io::Error) -> SkipReason {
    if err.raw_os_error() == Some(1314) {
        return SkipReason::LinkNotPermitted;
    }
    match err.kind() {
        io::ErrorKind::PermissionDenied => SkipReason::PermissionDenied,
        io::ErrorKind::WouldBlock | io::ErrorKind::ResourceBusy => SkipReason::InUse,
        io::ErrorKind::StorageFull => SkipReason::DiskFull { missing_bytes: 0 },
        io::ErrorKind::NotConnected | io::ErrorKind::BrokenPipe => SkipReason::DriveRemoved,
        other => {
            #[cfg(windows)]
            if matches!(err.raw_os_error(), Some(32 | 33)) {
                return SkipReason::InUse;
            }
            #[cfg(windows)]
            if matches!(err.raw_os_error(), Some(15 | 21 | 55 | 433 | 1167)) {
                return SkipReason::DriveRemoved;
            }
            #[cfg(unix)]
            if matches!(err.raw_os_error(), Some(5 | 6 | 19 | 57)) {
                return SkipReason::DriveRemoved;
            }
            SkipReason::Io(other)
        }
    }
}

fn is_disk_full(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::StorageFull || matches!(err.raw_os_error(), Some(28 | 112 | 39))
}

/// Computes total regular-file bytes to copy (NEVER opens cloud-only files or follows links: F7, F16).
fn measure_tree(fs: &dyn Fs, path: &Path, items: &mut u64, bytes: &mut u64, max_file: &mut u64) -> io::Result<()> {
    let meta = fs.meta(path)?;
    match meta.kind {
        Kind::Link => {
            *items += 1;
            Ok(())
        }
        Kind::File => {
            *items += 1;
            if !meta.cloud_only {
                *bytes = bytes.saturating_add(meta.len);
                *max_file = (*max_file).max(meta.len);
            }
            Ok(())
        }
        Kind::Folder => {
            let entries = fs.list(path)?;
            for entry in entries {
                let child = path.join(&entry.name);
                match entry.kind {
                    Kind::Link => *items += 1,
                    Kind::File => {
                        *items += 1;
                        if !entry.cloud_only {
                            *bytes = bytes.saturating_add(entry.len);
                            *max_file = (*max_file).max(entry.len);
                        }
                    }
                    Kind::Folder => {
                        let _ = measure_tree(fs, &child, items, bytes, max_file);
                    }
                }
            }
            Ok(())
        }
    }
}

fn run_create_folder(ctx: &mut Ctx<'_>, parent: &Path, name: &str, windows_rules: bool) {
    if let Err(bad) = names::check(name, windows_rules) {
        ctx.skip(&parent.join(name), SkipReason::InvalidName(bad));
        return;
    }
    let target = parent.join(name);
    match ctx.fs.create_folder(&target) {
        Ok(()) => ctx.report.completed += 1,
        Err(e) => ctx.skip(&target, map_io_reason(&e)),
    }
}

fn run_rename(ctx: &mut Ctx<'_>, source: &Path, new_name: &str, windows_rules: bool) {
    if let Err(bad) = names::check(new_name, windows_rules) {
        ctx.skip(source, SkipReason::InvalidName(bad));
        return;
    }
    let Some(parent) = source.parent() else {
        ctx.skip(source, SkipReason::Io(io::ErrorKind::InvalidInput));
        return;
    };
    let Some(old_name) = source.file_name() else {
        ctx.skip(source, SkipReason::Io(io::ErrorKind::InvalidInput));
        return;
    };
    let target = parent.join(new_name);
    if old_name == OsStr::new(new_name) {
        return;
    }

    let vol = ctx.fs.volume(parent).ok();
    let case_only = names::only_case_differs(old_name, OsStr::new(new_name));

    // F6: Case-only rename (`Readme` -> `README`).
    if case_only {
        let needs_two_step = vol.as_ref().is_some_and(|v| v.needs_two_step_case_rename);
        let two_step_rename = |ctx: &mut Ctx<'_>| {
            let tmp = parent.join(temp_rename_name(next_nonce()));
            if let Err(e) = ctx.fs.rename_new(source, &tmp) {
                ctx.skip(source, map_io_reason(&e));
                return;
            }
            if let Err(e) = ctx.fs.rename_new(&tmp, &target) {
                // Roll back step 1 so original name is never left under temp name!
                let _ = ctx.fs.rename_new(&tmp, source);
                ctx.skip(source, map_io_reason(&e));
                return;
            }
            ctx.report.completed += 1;
        };
        // A13: Only replace when `target` does not exist OR both paths resolve to the exact same
        // file identity (dev/ino on Unix, volume/file index on Windows). Otherwise `readme -> README`
        // on a case-sensitive volume would silently destroy a distinct `README`.
        let src_meta = ctx.fs.meta(source);
        match ctx.fs.meta(&target) {
            Ok(dm) => {
                let same_file = src_meta.as_ref().is_ok_and(|sm| sm.is_same_file(&dm));
                if !same_file {
                    ctx.skip(source, SkipReason::Io(io::ErrorKind::AlreadyExists));
                    return;
                }
                if needs_two_step {
                    two_step_rename(ctx);
                    return;
                }
                match ctx.fs.replace(source, &target) {
                    Ok(()) => {
                        ctx.report.completed += 1;
                        return;
                    }
                    Err(_) => {
                        // Fallback to two-step rename if direct case rename failed.
                        two_step_rename(ctx);
                        return;
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if needs_two_step {
                    two_step_rename(ctx);
                    return;
                }
                // Target absent (e.g. case-sensitive volume): atomic non-replacing rename.
                match ctx.fs.rename_new(source, &target) {
                    Ok(()) => ctx.report.completed += 1,
                    Err(re) => ctx.skip(source, map_io_reason(&re)),
                }
                return;
            }
            Err(e) => {
                ctx.skip(source, map_io_reason(&e));
                return;
            }
        }
    }

    match ctx.fs.rename_new(source, &target) {
        Ok(()) => ctx.report.completed += 1,
        Err(e) => ctx.skip(source, map_io_reason(&e)),
    }
}

fn run_copy_or_move(ctx: &mut Ctx<'_>, sources: &[PathBuf], dest_dir: &Path, is_move: bool) {
    ctx.job_dest_dir = Some(dest_dir.to_path_buf());
    let dst_vol = match ctx.fs.volume(dest_dir) {
        Ok(v) => v,
        Err(e) => {
            ctx.skip(dest_dir, map_io_reason(&e));
            return;
        }
    };

    // Pre-flight F10: estimate total bytes and largest file across sources that need copying.
    let mut need_bytes = 0u64;
    let mut max_file = 0u64;
    let mut items_total = 0u64;
    for src in sources {
        let src_vol = ctx.fs.volume(src).ok();
        let same_vol = src_vol.as_ref().is_some_and(|sv| sv.id == dst_vol.id);
        if is_move && same_vol {
            items_total += 1;
            continue;
        }
        if !is_move && same_vol && dst_vol.clones {
            items_total += 1;
            continue;
        }
        let _ = measure_tree(ctx.fs, src, &mut items_total, &mut need_bytes, &mut max_file);
    }
    ctx.info.items_total = items_total;
    ctx.info.bytes_total = need_bytes;

    if let Some(limit) = dst_vol.largest_file
        && max_file > limit
    {
        ctx.report.space_missing = None;
        ctx.skip(dest_dir, SkipReason::FileTooLarge { max_bytes: limit });
        return;
    }
    if need_bytes > dst_vol.free {
        let missing = need_bytes - dst_vol.free;
        ctx.report.space_missing = Some(missing);
        ctx.skip(dest_dir, SkipReason::DiskFull { missing_bytes: missing });
        return;
    }

    for src in sources {
        if ctx.is_cancelled() {
            ctx.report.cancelled = true;
            break;
        }
        let Some(name) = src.file_name() else {
            ctx.skip(src, SkipReason::Io(io::ErrorKind::InvalidInput));
            continue;
        };
        if let Err(bad) = validate_component(name, ctx.windows_rules) {
            ctx.skip(src, SkipReason::InvalidName(bad));
            continue;
        }
        let src_meta = match ctx.fs.meta(src) {
            Ok(m) => m,
            Err(e) => {
                ctx.skip(src, map_io_reason(&e));
                continue;
            }
        };
        // F7: Skip AppExecLink / unknown reparse points safely.
        if src_meta.reparse.is_untouchable() {
            ctx.skip(src, skip_reason_for_reparse(src_meta.reparse));
            continue;
        }
        // F4: Never copy or move a folder into itself or below itself.
        if src_meta.kind == Kind::Folder {
            match is_inside_or_same(ctx.fs, src, dest_dir, dst_vol.case_insensitive) {
                Ok(true) => {
                    ctx.skip(src, SkipReason::IntoSelf);
                    continue;
                }
                Ok(false) => {}
                Err(e) => {
                    ctx.skip(src, map_io_reason(&e));
                    continue;
                }
            }
        }

        let target = dest_dir.join(name);
        if is_move {
            let same_vol = ctx.fs.volume(src).is_ok_and(|sv| sv.id == dst_vol.id);
            if same_vol {
                move_same_volume(ctx, src, &src_meta, dest_dir, &target, dst_vol.case_insensitive);
                continue;
            }
        }
        copy_or_cross_move_item(ctx, src, &src_meta, dest_dir, &target, is_move, &dst_vol);
        if ctx.report.space_missing.is_some() || ctx.report.drive_lost {
            break;
        }
    }
}

fn find_free_name(fs: &dyn Fs, dest_dir: &Path, name: &OsStr, is_folder: bool, windows: bool) -> PathBuf {
    for n in 2..10_000u32 {
        let candidate = names::numbered(name, n, is_folder, windows);
        let p = dest_dir.join(candidate);
        if fs.meta(&p).is_err() {
            return p;
        }
    }
    dest_dir.join(names::numbered(name, 10_000, is_folder, windows))
}

fn move_same_volume(
    ctx: &mut Ctx<'_>,
    src: &Path,
    src_meta: &Meta,
    dest_dir: &Path,
    target: &Path,
    case_insensitive: bool,
) {
    // F5: Compare canonical parent + name FIRST (works for folders, links, and cloud files).
    if is_same_entry_path(ctx.fs, src, target, case_insensitive) {
        ctx.skip(src, SkipReason::SameFile);
        return;
    }
    let dst_meta = ctx.fs.meta(target).ok();
    if let Some(dm) = dst_meta {
        // F5: Same OS file identity.
        if src_meta.is_same_file(&dm) {
            ctx.skip(src, SkipReason::SameFile);
            return;
        }
        if src_meta.kind == Kind::Folder && dm.kind == Kind::Folder {
            // F9: Merge folder into existing folder.
            merge_folder(ctx, src, dest_dir, target, true, case_insensitive);
            return;
        }
        match ctx.resolve_written_collision(
            dest_dir,
            target,
            &dm,
            src_meta.kind == Kind::Folder,
            case_insensitive,
        ) {
            WrittenCollision::Skip => {
                ctx.skip(src, SkipReason::UserSkipped);
                return;
            }
            WrittenCollision::KeepBoth(alt) => {
                match ctx.fs.rename_new(src, &alt) {
                    Ok(()) => {
                        if src_meta.kind == Kind::Folder {
                            ctx.record_moved_whole_dir(&alt, case_insensitive);
                        } else {
                            ctx.record_written(&alt, case_insensitive);
                        }
                        ctx.record_renamed(src, target, &alt);
                        ctx.report.completed += 1;
                    }
                    Err(e) => ctx.skip(src, map_io_reason(&e)),
                }
                return;
            }
            WrittenCollision::NotWritten => {}
        }
        match resolve_conflict(ctx, src, target, &dm) {
            ConflictChoice::Skip => {
                ctx.skip(src, SkipReason::UserSkipped);
                return;
            }
            ConflictChoice::Cancel => {
                ctx.report.cancelled = true;
                return;
            }
            ConflictChoice::KeepBoth => {
                let alt = find_free_name(ctx.fs, dest_dir, target.file_name().unwrap_or_default(), src_meta.kind == Kind::Folder, ctx.windows_rules);
                match ctx.fs.rename_new(src, &alt) {
                    Ok(()) => {
                        if src_meta.kind == Kind::Folder {
                            ctx.record_moved_whole_dir(&alt, case_insensitive);
                        } else {
                            ctx.record_written(&alt, case_insensitive);
                        }
                        ctx.record_renamed(src, target, &alt);
                        ctx.report.completed += 1;
                    }
                    Err(e) => ctx.skip(src, map_io_reason(&e)),
                }
                return;
            }
            ConflictChoice::Replace => {
                // F14: Ask explicitly for read-only target, never overridden by apply_all.
                if dm.readonly && !confirm_readonly(ctx, target, ReadOnlyAction::Replace) {
                    ctx.skip(src, SkipReason::ReadOnlyDeclined);
                    return;
                }
                if dm.readonly {
                    let _ = ctx.fs.set_readonly(target, false);
                }
                match ctx.fs.replace(src, target) {
                    Ok(()) => {
                        ctx.record_written(target, case_insensitive);
                        ctx.report.completed += 1;
                    }
                    Err(e) => {
                        if dm.readonly {
                            let _ = ctx.fs.set_readonly(target, true);
                        }
                        ctx.skip(src, map_io_reason(&e));
                    }
                }
                return;
            }
        }
    }

    match ctx.fs.rename_new(src, target) {
        Ok(()) => {
            if src_meta.kind == Kind::Folder {
                ctx.record_moved_whole_dir(target, case_insensitive);
            } else {
                ctx.record_written(target, case_insensitive);
            }
            ctx.report.completed += 1;
        }
        Err(e) => ctx.skip(src, map_io_reason(&e)),
    }
}

enum ConflictChoice {
    Replace,
    KeepBoth,
    Skip,
    Cancel,
}

fn resolve_conflict(ctx: &mut Ctx<'_>, src: &Path, target: &Path, dst_meta: &Meta) -> ConflictChoice {
    if let Some(def) = ctx.conflict_all {
        // NOTE: F14 read-only prompt is ALWAYS asked separately AFTER this returns Replace!
        return match def {
            ConflictDefault::Replace => ConflictChoice::Replace,
            ConflictDefault::KeepBoth => ConflictChoice::KeepBoth,
            ConflictDefault::Skip => ConflictChoice::Skip,
        };
    }
    let q = Question::Conflict {
        source_name: names::display_name(src.file_name().unwrap_or_default()),
        target_name: names::display_name(target.file_name().unwrap_or_default()),
        same_file: false,
        target_readonly: dst_meta.readonly,
    };
    match (ctx.decide)(q) {
        Answer::Replace { apply_all } => {
            if apply_all {
                ctx.conflict_all = Some(ConflictDefault::Replace);
            }
            ConflictChoice::Replace
        }
        Answer::KeepBoth { apply_all } => {
            if apply_all {
                ctx.conflict_all = Some(ConflictDefault::KeepBoth);
            }
            ConflictChoice::KeepBoth
        }
        Answer::Skip { apply_all } => {
            if apply_all {
                ctx.conflict_all = Some(ConflictDefault::Skip);
            }
            ConflictChoice::Skip
        }
        Answer::Confirm => ConflictChoice::Replace,
        Answer::Cancel => ConflictChoice::Cancel,
    }
}

fn confirm_readonly(ctx: &mut Ctx<'_>, target: &Path, action: ReadOnlyAction) -> bool {
    let q = Question::ConfirmReadOnly {
        name: names::display_name(target.file_name().unwrap_or_default()),
        action,
    };
    matches!((ctx.decide)(q), Answer::Confirm)
}

fn copy_or_cross_move_item(
    ctx: &mut Ctx<'_>,
    src: &Path,
    src_meta: &Meta,
    dest_dir: &Path,
    target: &Path,
    is_move: bool,
    dst_vol: &crate::fsys::Volume,
) {
    if ctx.is_cancelled() {
        ctx.report.cancelled = true;
        return;
    }
    if src_meta.reparse.is_untouchable() {
        ctx.skip(src, skip_reason_for_reparse(src_meta.reparse));
        return;
    }
    match src_meta.kind {
        Kind::Folder => merge_folder(ctx, src, dest_dir, target, is_move, dst_vol.case_insensitive),
        Kind::Link => copy_or_move_link(ctx, src, src_meta, dest_dir, target, is_move, dst_vol.case_insensitive),
        Kind::File => copy_or_move_file(ctx, src, src_meta, dest_dir, target, is_move, dst_vol),
    }
}

fn merge_folder(
    ctx: &mut Ctx<'_>,
    src: &Path,
    dest_parent: &Path,
    target: &Path,
    is_move: bool,
    case_insensitive: bool,
) {
    if is_same_entry_path(ctx.fs, src, target, case_insensitive) {
        ctx.skip(src, SkipReason::SameFile);
        return;
    }
    let target_dir = match ctx.fs.meta(target) {
        Ok(m) if m.kind == Kind::Folder => target.to_path_buf(),
        Ok(dst_meta) => match resolve_conflict(ctx, src, target, &dst_meta) {
            ConflictChoice::Skip => {
                ctx.skip(src, SkipReason::UserSkipped);
                return;
            }
            ConflictChoice::Cancel => {
                ctx.report.cancelled = true;
                return;
            }
            ConflictChoice::KeepBoth => {
                let alt = find_free_name(
                    ctx.fs,
                    dest_parent,
                    target.file_name().unwrap_or_default(),
                    true,
                    ctx.windows_rules,
                );
                if let Err(e) = ctx.fs.create_folder(&alt) {
                    ctx.skip(src, map_io_reason(&e));
                    return;
                }
                alt
            }
            ConflictChoice::Replace => {
                // Never silently delete a file when a folder shares its name.
                ctx.skip(src, SkipReason::Io(io::ErrorKind::AlreadyExists));
                return;
            }
        },
        Err(_) => {
            if let Err(e) = ctx.fs.create_folder(target) {
                ctx.skip(src, map_io_reason(&e));
                return;
            }
            target.to_path_buf()
        }
    };

    let (entries, unreadable) = match ctx.fs.list_checked(src) {
        Ok(res) => res,
        Err(e) => {
            ctx.skip(src, map_io_reason(&e));
            return;
        }
    };
    for u in unreadable {
        ctx.skip(&u.path, skip_reason_for_unreadable(&u));
    }
    let dst_vol = match ctx.fs.volume(&target_dir) {
        Ok(v) => v,
        Err(e) => {
            ctx.skip(&target_dir, map_io_reason(&e));
            return;
        }
    };
    for entry in entries {
        if ctx.is_cancelled() {
            ctx.report.cancelled = true;
            return;
        }
        let child_src = src.join(&entry.name);
        if let Err(bad) = validate_component(&entry.name, ctx.windows_rules) {
            ctx.skip(&child_src, SkipReason::InvalidName(bad));
            continue;
        }
        if entry.reparse.is_untouchable() {
            ctx.skip(&child_src, skip_reason_for_reparse(entry.reparse));
            continue;
        }
        let child_meta = match ctx.fs.meta(&child_src) {
            Ok(m) => m,
            Err(e) => {
                ctx.skip(&child_src, map_io_reason(&e));
                continue;
            }
        };
        let child_dst = target_dir.join(&entry.name);
        copy_or_cross_move_item(ctx, &child_src, &child_meta, &target_dir, &child_dst, is_move, &dst_vol);
        if ctx.report.space_missing.is_some() || ctx.report.drive_lost || ctx.report.cancelled {
            // F2: Never remove non-empty source directory on cancel/failure.
            return;
        }
    }

    if is_move {
        // F2: Remove source subdirectory ONLY when completely empty and readable!
        if ctx
            .fs
            .list_checked(src)
            .is_ok_and(|(rem, bad)| rem.is_empty() && bad.is_empty())
        {
            let _ = ctx.fs.remove_folder(src);
        }
    }
    ctx.report.completed += 1;
}

fn copy_or_move_link(
    ctx: &mut Ctx<'_>,
    src: &Path,
    src_meta: &Meta,
    dest_dir: &Path,
    target: &Path,
    is_move: bool,
    case_insensitive: bool,
) {
    // F5: Compare canonical parent + name FIRST so replacing a link onto itself never deletes the only copy!
    if is_same_entry_path(ctx.fs, src, target, case_insensitive) {
        ctx.skip(src, SkipReason::SameFile);
        return;
    }
    let mut final_target = target.to_path_buf();
    let mut replacing = None;
    if let Ok(dm) = ctx.fs.meta(target) {
        if src_meta.is_same_file(&dm) {
            ctx.skip(src, SkipReason::SameFile);
            return;
        }
        match ctx.resolve_written_collision(dest_dir, target, &dm, false, case_insensitive) {
            WrittenCollision::Skip => {
                ctx.skip(src, SkipReason::UserSkipped);
                return;
            }
            WrittenCollision::KeepBoth(alt) => {
                final_target = alt;
            }
            WrittenCollision::NotWritten => match resolve_conflict(ctx, src, target, &dm) {
                ConflictChoice::Skip => {
                    ctx.skip(src, SkipReason::UserSkipped);
                    return;
                }
                ConflictChoice::Cancel => {
                    ctx.report.cancelled = true;
                    return;
                }
                ConflictChoice::KeepBoth => {
                    final_target = find_free_name(ctx.fs, dest_dir, target.file_name().unwrap_or_default(), false, ctx.windows_rules);
                }
                ConflictChoice::Replace => replacing = Some(dm),
            },
        }
    }

    let tmp = dest_dir.join(temp_part_name(next_nonce()));
    if let Err(e) = ctx.fs.copy_link(src, &tmp) {
        let _ = ctx.fs.remove_link(&tmp, src_meta.reparse);
        // F7: NEVER dereference/copy target on 1314 privilege error.
        ctx.skip(src, map_io_reason(&e));
        return;
    }

    let placed = if let Some(dm) = replacing {
        if dm.readonly && !confirm_readonly(ctx, &final_target, ReadOnlyAction::Replace) {
            let _ = ctx.fs.remove_link(&tmp, src_meta.reparse);
            ctx.skip(src, SkipReason::ReadOnlyDeclined);
            return;
        }
        ctx.fs.replace(&tmp, &final_target)
    } else {
        ctx.fs.rename_new(&tmp, &final_target)
    };
    if let Err(e) = placed {
        let _ = ctx.fs.remove_link(&tmp, src_meta.reparse);
        ctx.skip(src, map_io_reason(&e));
        return;
    }
    ctx.record_written(&final_target, case_insensitive);
    ctx.record_renamed(src, target, &final_target);
    if is_move
        && let Err(e) = ctx.fs.remove_link(src, src_meta.reparse)
    {
        ctx.skip(src, map_io_reason(&e));
        return;
    }
    ctx.report.completed += 1;
}

fn copy_or_move_file(
    ctx: &mut Ctx<'_>,
    src: &Path,
    src_meta: &Meta,
    dest_dir: &Path,
    target: &Path,
    is_move: bool,
    dst_vol: &crate::fsys::Volume,
) {
    // F5: Compare canonical parent + name FIRST (works even if OS file ID is unavailable).
    if is_same_entry_path(ctx.fs, src, target, dst_vol.case_insensitive) {
        ctx.skip(src, SkipReason::SameFile);
        return;
    }

    // F10: FAT32 / volume max file size check per file.
    if let Some(limit) = dst_vol.largest_file
        && src_meta.len > limit
    {
        ctx.skip(src, SkipReason::FileTooLarge { max_bytes: limit });
        return;
    }

    // F16: Never silently hydrate a cloud-only file.
    if src_meta.cloud_only {
        let q = Question::ConfirmHydrate {
            name: names::display_name(src.file_name().unwrap_or_default()),
            len: src_meta.len,
        };
        if !matches!((ctx.decide)(q), Answer::Confirm) {
            ctx.skip(src, SkipReason::CloudDeclined);
            return;
        }
    }

    let mut final_target = target.to_path_buf();
    let mut replacing: Option<Meta> = None;

    if let Ok(dm) = ctx.fs.meta(target) {
        // F5: Same file check by OS identity.
        if src_meta.is_same_file(&dm) {
            let q = Question::Conflict {
                source_name: names::display_name(src.file_name().unwrap_or_default()),
                target_name: names::display_name(target.file_name().unwrap_or_default()),
                same_file: true,
                target_readonly: dm.readonly,
            };
            match (ctx.decide)(q) {
                Answer::KeepBoth { .. } => {
                    final_target = find_free_name(ctx.fs, dest_dir, target.file_name().unwrap_or_default(), false, ctx.windows_rules);
                }
                Answer::Cancel => {
                    ctx.report.cancelled = true;
                    return;
                }
                _ => {
                    ctx.skip(src, SkipReason::SameFile);
                    return;
                }
            }
        } else {
            match ctx.resolve_written_collision(
                dest_dir,
                target,
                &dm,
                false,
                dst_vol.case_insensitive,
            ) {
                WrittenCollision::Skip => {
                    ctx.skip(src, SkipReason::UserSkipped);
                    return;
                }
                WrittenCollision::KeepBoth(alt) => {
                    final_target = alt;
                }
                WrittenCollision::NotWritten => match resolve_conflict(ctx, src, target, &dm) {
                    ConflictChoice::Skip => {
                        ctx.skip(src, SkipReason::UserSkipped);
                        return;
                    }
                    ConflictChoice::Cancel => {
                        ctx.report.cancelled = true;
                        return;
                    }
                    ConflictChoice::KeepBoth => {
                        final_target = find_free_name(ctx.fs, dest_dir, target.file_name().unwrap_or_default(), false, ctx.windows_rules);
                    }
                    ConflictChoice::Replace => {
                        // F14: explicit prompt for read-only target, never skipped by apply_all!
                        if dm.readonly && !confirm_readonly(ctx, &final_target, ReadOnlyAction::Replace) {
                            ctx.skip(src, SkipReason::ReadOnlyDeclined);
                            return;
                        }
                        replacing = Some(dm);
                    }
                },
            }
        }
    }

    // F1: short fixed temp name `.kosh-part-<16hex>.tmp` in target directory.
    let tmp = dest_dir.join(temp_part_name(next_nonce()));
    let mut cloned = false;
    let mut src_hash = [0u8; 32];

    if !is_move && dst_vol.clones {
        match ctx.fs.clone_file(src, &tmp) {
            Ok(true) => {
                cloned = true;
                if !ctx.tick(src_meta.len) {
                    let _ = ctx.fs.remove_file(&tmp);
                    return;
                }
            }
            Ok(false) => {}
            Err(e) => {
                let _ = ctx.fs.remove_file(&tmp);
                if is_disk_full(&e) {
                    let free = ctx.fs.volume(dest_dir).map_or(0, |v| v.free);
                    let missing = src_meta.len.saturating_sub(free);
                    ctx.report.space_missing = Some(missing);
                    ctx.skip(src, SkipReason::DiskFull { missing_bytes: missing });
                    return;
                }
                let reason = map_io_reason(&e);
                if matches!(reason, SkipReason::DriveRemoved) {
                    ctx.report.drive_lost = true;
                }
                ctx.skip(src, reason);
                return;
            }
        }
    }

    if !cloned {
        let mut last_done = 0u64;
        let streamed_hash = {
            let cancel = ctx.cancel;
            let info = &mut ctx.info;
            let progress = &mut *ctx.progress;
            let report_cancelled = &mut ctx.report.cancelled;
            let mut tick = |done: u64| -> bool {
                let delta = done.saturating_sub(last_done);
                last_done = done;
                if cancel.load(Ordering::Relaxed) {
                    *report_cancelled = true;
                    return false;
                }
                info.bytes_done = info.bytes_done.saturating_add(delta);
                if !progress(info) {
                    cancel.store(true, Ordering::Relaxed);
                    *report_cancelled = true;
                    return false;
                }
                true
            };
            ctx.fs.copy_file_hashed(src, &tmp, &mut tick)
        };
        src_hash = match streamed_hash {
            Ok(h) => h,
            Err(e) => {
                // F1/F3/F10: Always remove temp file on error or cancel!
                let _ = ctx.fs.remove_file(&tmp);
                if e.kind() == io::ErrorKind::Interrupted || ctx.is_cancelled() {
                    ctx.report.cancelled = true;
                    return;
                }
                if is_disk_full(&e) {
                    let free = ctx.fs.volume(dest_dir).map_or(0, |v| v.free);
                    let missing = src_meta.len.saturating_sub(free);
                    ctx.report.space_missing = Some(missing);
                    ctx.skip(src, SkipReason::DiskFull { missing_bytes: missing });
                    return;
                }
                let reason = map_io_reason(&e);
                if matches!(reason, SkipReason::DriveRemoved) {
                    ctx.report.drive_lost = true;
                }
                ctx.skip(src, reason);
                return;
            }
        };
    }

    // F1: Compare length before finishing.
    let tmp_meta = match ctx.fs.meta(&tmp) {
        Ok(m) => m,
        Err(e) => {
            let _ = ctx.fs.remove_file(&tmp);
            ctx.skip(src, map_io_reason(&e));
            return;
        }
    };
    if tmp_meta.len != src_meta.len {
        let _ = ctx.fs.remove_file(&tmp);
        ctx.skip(src, SkipReason::VerifyMismatch);
        return;
    }

    // Copy extra metadata (xattrs/tags/quarantine, Zone.Identifier ADS) while `tmp` is still writable.
    // APFS `clonefile(2)` already preserves xattrs and flags.
    let meta_warns = if cloned {
        Vec::new()
    } else {
        ctx.fs.copy_metadata(src, &tmp)
    };

    // F2: Cross-volume move verification: uncached target-only SHA-256 re-read + source unchanged check.
    // Runs BEFORE `finish()` marks `tmp` read-only so Windows `FlushFileBuffers` always has write access!
    if is_move {
        let dst_hash = {
            let mut verify_tick = |_done: u64| -> bool { !ctx.is_cancelled() };
            ctx.fs.sync_and_hash_uncached(&tmp, &mut verify_tick)
        };
        let dst_hash = match dst_hash {
            Ok(h) => h,
            Err(e) => {
                let _ = ctx.fs.remove_file(&tmp);
                if e.kind() == io::ErrorKind::Interrupted || ctx.is_cancelled() {
                    ctx.report.cancelled = true;
                    return;
                }
                let reason = map_io_reason(&e);
                if matches!(reason, SkipReason::DriveRemoved) {
                    ctx.report.drive_lost = true;
                }
                ctx.skip(src, reason);
                return;
            }
        };
        if dst_hash != src_hash {
            let _ = ctx.fs.remove_file(&tmp);
            ctx.skip(src, SkipReason::VerifyMismatch);
            return;
        }
        // Check source (size, mtime, file_id) has not changed since copy started!
        match ctx.fs.meta(src) {
            Ok(now_meta) if now_meta.is_unchanged(src_meta) => {}
            Ok(_) => {
                let _ = ctx.fs.remove_file(&tmp);
                ctx.skip(src, SkipReason::SourceChanged);
                return;
            }
            Err(e) => {
                let _ = ctx.fs.remove_file(&tmp);
                ctx.skip(src, map_io_reason(&e));
                return;
            }
        }
    }

    // F1 / F8: Sync temp file and apply source mtime + mode + read-only mark (F14) BEFORE rename.
    // A zero-copy clone of a read-only file inherits its read-only mode, so briefly clear it
    // before `finish()` opens the file writable to sync and restore exact mode/mtime.
    if cloned && src_meta.readonly {
        let _ = ctx.fs.set_readonly(&tmp, false);
    }
    if let Err(e) = ctx.fs.finish(&tmp, src_meta) {
        let _ = ctx.fs.remove_file(&tmp);
        let reason = map_io_reason(&e);
        if matches!(reason, SkipReason::DriveRemoved) {
            ctx.report.drive_lost = true;
        }
        ctx.skip(src, reason);
        return;
    }

    if ctx.is_cancelled() {
        let _ = ctx.fs.remove_file(&tmp);
        ctx.report.cancelled = true;
        return;
    }

    // F8: Atomic place / replace.
    let place_res = if let Some(dm) = &replacing {
        if dm.readonly {
            let _ = ctx.fs.set_readonly(&final_target, false);
        }
        let r = ctx.fs.replace(&tmp, &final_target);
        if r.is_err() && dm.readonly {
            let _ = ctx.fs.set_readonly(&final_target, true);
        }
        r
    } else {
        ctx.fs.rename_new(&tmp, &final_target)
    };
    if let Err(e) = place_res {
        let _ = ctx.fs.remove_file(&tmp);
        if is_disk_full(&e) {
            ctx.report.space_missing = Some(src_meta.len);
            ctx.skip(src, SkipReason::DiskFull { missing_bytes: src_meta.len });
        } else {
            ctx.skip(src, map_io_reason(&e));
        }
        return;
    }

    ctx.record_written(&final_target, dst_vol.case_insensitive);
    ctx.record_renamed(src, target, &final_target);

    // F2: Only delete source AFTER target is durably placed & verified!
    if is_move {
        match ctx.fs.meta(src) {
            Ok(now_meta) if now_meta.is_unchanged(src_meta) => {
                if let Err(e) = ctx.fs.remove_file(src) {
                    ctx.skip(src, map_io_reason(&e));
                    return;
                }
            }
            Ok(_) => {
                ctx.skip(src, SkipReason::SourceChanged);
                return;
            }
            Err(e) => {
                ctx.skip(src, map_io_reason(&e));
                return;
            }
        }
    }

    for kind in meta_warns {
        ctx.report.metadata_warnings.push(MetadataWarning {
            path: final_target.clone(),
            kind,
        });
    }
    ctx.report.completed += 1;
    ctx.report.bytes_copied = ctx.report.bytes_copied.saturating_add(src_meta.len);
    ctx.info.items_done += 1;
}

fn run_delete(ctx: &mut Ctx<'_>, sources: &[PathBuf], permanent: bool) {
    if sources.is_empty() {
        return;
    }
    ctx.info.items_total = sources.len() as u64;

    // F12: Shift+Delete ALWAYS asks with count and first name.
    if permanent {
        let first_name = names::display_name(sources[0].file_name().unwrap_or_default());
        let q = Question::ConfirmPermanentDelete {
            count: sources.len() as u64,
            first_name,
            no_bin: false,
        };
        if !matches!((ctx.decide)(q), Answer::Confirm) {
            ctx.report.cancelled = true;
            return;
        }
    }

    for src in sources {
        if ctx.is_cancelled() {
            ctx.report.cancelled = true;
            break;
        }
        let meta = match ctx.fs.meta(src) {
            Ok(m) => m,
            Err(e) => {
                ctx.skip(src, map_io_reason(&e));
                continue;
            }
        };
        if meta.reparse.is_untouchable() {
            ctx.skip(src, skip_reason_for_reparse(meta.reparse));
            continue;
        }

        if !permanent {
            // F11: Recycle bin if available; otherwise ask explicitly "for good". NEVER silently permanent delete!
            if ctx.fs.bin(src) == Bin::Yes {
                match ctx.fs.recycle(src) {
                    Ok(()) => {
                        ctx.report.completed += 1;
                        ctx.info.items_done += 1;
                        continue;
                    }
                    Err(e) => {
                        // Fall through to explicit "for good" prompt only on refusal?
                        // Wait: spec says never silently for good! Ask the user explicitly.
                        let _ = e;
                    }
                }
            }
            let q = Question::ConfirmPermanentDelete {
                count: 1,
                first_name: names::display_name(src.file_name().unwrap_or_default()),
                no_bin: true,
            };
            if !matches!((ctx.decide)(q), Answer::Confirm) {
                ctx.skip(src, SkipReason::UserSkipped);
                continue;
            }
        }

        // Permanent delete path (after explicit F11 or F12 confirmation).
        delete_permanent_item(ctx, src, &meta);
        if !ctx.tick(0) {
            break;
        }
    }
}

fn delete_permanent_item(ctx: &mut Ctx<'_>, path: &Path, meta: &Meta) {
    // F14: Ask before permanently deleting a read-only file.
    if meta.readonly && !confirm_readonly(ctx, path, ReadOnlyAction::PermanentDelete) {
        ctx.skip(path, SkipReason::ReadOnlyDeclined);
        return;
    }
    match meta.kind {
        // F7: Delete link/junction as link (`RemoveDirectoryW` for junction), NEVER descend!
        Kind::Link => match ctx.fs.remove_link(path, meta.reparse) {
            Ok(()) => {
                ctx.report.completed += 1;
                ctx.info.items_done += 1;
            }
            Err(e) => ctx.skip(path, map_io_reason(&e)),
        },
        Kind::File => match ctx.fs.remove_file(path) {
            Ok(()) => {
                ctx.report.completed += 1;
                ctx.info.items_done += 1;
            }
            Err(e) => ctx.skip(path, map_io_reason(&e)),
        },
        Kind::Folder => {
            let (entries, unreadable) = match ctx.fs.list_checked(path) {
                Ok(res) => res,
                Err(e) => {
                    ctx.skip(path, map_io_reason(&e));
                    return;
                }
            };
            for u in unreadable {
                ctx.skip(&u.path, skip_reason_for_unreadable(&u));
            }
            for entry in entries {
                if ctx.is_cancelled() {
                    ctx.report.cancelled = true;
                    return;
                }
                let child = path.join(&entry.name);
                if entry.reparse.is_untouchable() {
                    ctx.skip(&child, skip_reason_for_reparse(entry.reparse));
                    continue;
                }
                let cm = match ctx.fs.meta(&child) {
                    Ok(m) => m,
                    Err(e) => {
                        ctx.skip(&child, map_io_reason(&e));
                        continue;
                    }
                };
                delete_permanent_item(ctx, &child, &cm);
            }
            match ctx.fs.remove_folder(path) {
                Ok(()) => {
                    ctx.report.completed += 1;
                    ctx.info.items_done += 1;
                }
                Err(e) => ctx.skip(path, map_io_reason(&e)),
            }
        }
    }
}
