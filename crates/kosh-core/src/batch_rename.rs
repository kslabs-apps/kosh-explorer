//! Multi-file batch rename planner and atomic two-phase executor with reversible undo batch.
//!
//! Safety guarantees:
//! - Every proposed filename is validated via [`crate::names::check`] (F15).
//! - Detects intra-batch duplicates (case-insensitively on macOS/Windows) and collisions with
//!   existing non-participating entries in the same folder.
//! - Executes renames directly when no names collide (zero temp files). Only colliding batches
//!   (cycles `a.txt <-> b.txt`, chains, or case-only renames `Readme -> README`, F6) use two-phase
//!   temp names ([`temp_rename_name`]), and write a temporary crash-recovery manifest *before* the
//!   first temp rename (removed on completion or rollback).
//! - On any failure mid-batch, rolls back every completed rename so the batch is atomic.
//! - Note: reversible `(old_path, new_path)` undo batches live strictly in memory, NEVER in the
//!   privacy-first failure [`crate::journal::Journal`] (D113/D114: no paths or filenames on disk).

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::fsys::{Fs, temp_rename_name};
use crate::names::{self, BadName};

static BATCH_NONCE: AtomicU64 = AtomicU64::new(0x10_0000);

fn next_nonce() -> u64 {
    let n = BATCH_NONCE.fetch_add(1, Ordering::Relaxed);
    let mix = n.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xA5A5_5A5A_1234_5678;
    mix ^ (mix >> 29)
}

/// User-configured transformation for a batch rename operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchRenameOptions {
    pub find: String,
    pub replace: String,
    pub prefix: String,
    pub suffix: String,
    pub start_number: u32,
    pub pad_width: usize,
    pub append_counter: bool,
}

impl Default for BatchRenameOptions {
    fn default() -> Self {
        Self {
            find: String::new(),
            replace: String::new(),
            prefix: String::new(),
            suffix: String::new(),
            start_number: 1,
            pad_width: 2,
            append_counter: false,
        }
    }
}

/// Validation issue preventing a batch rename plan from running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanIssue {
    InvalidName(BadName),
    DuplicateTarget,
    ExistingCollision,
}

/// One planned rename row for live preview and execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenamePlanItem {
    pub source: PathBuf,
    pub target: PathBuf,
    pub old_name: String,
    pub new_name: String,
    pub issue: Option<PlanIssue>,
}

/// In-memory undo record representing one committed atomic batch rename.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameUndoBatch {
    /// `(original_path, renamed_path)` pairs in original order.
    pub pairs: Vec<(PathBuf, PathBuf)>,
}

/// Computes the transformed name for one item while preserving its real file extension.
pub fn compute_new_name(old_name: &str, index: usize, opts: &BatchRenameOptions) -> String {
    let ext_at = names::ending_at(old_name);
    let (raw_stem, ext) = old_name.split_at(ext_at);
    let mut stem = if opts.find.is_empty() {
        raw_stem.to_owned()
    } else {
        raw_stem.replace(&opts.find, &opts.replace)
    };
    if !opts.prefix.is_empty() {
        stem = format!("{}{stem}", opts.prefix);
    }
    if !opts.suffix.is_empty() {
        stem.push_str(&opts.suffix);
    }
    if opts.append_counter {
        let num = opts.start_number.saturating_add(index as u32);
        let width = opts.pad_width.clamp(1, 8);
        stem.push_str(&format!("{num:0width$}"));
    }
    format!("{stem}{ext}")
}

/// Builds a validated live-preview plan for `sources` against `existing_names` (if provided).
pub fn plan_batch_rename(
    sources: &[PathBuf],
    opts: &BatchRenameOptions,
    windows_rules: bool,
    case_insensitive: bool,
    existing_in_dir: Option<&HashSet<OsString>>,
) -> Vec<RenamePlanItem> {
    let key = |s: &str| {
        if case_insensitive {
            s.to_lowercase()
        } else {
            s.to_owned()
        }
    };

    let mut source_keys: HashSet<(PathBuf, String)> = HashSet::with_capacity(sources.len());
    for src in sources {
        if let (Some(parent), Some(name)) = (src.parent(), src.file_name()) {
            source_keys.insert((parent.to_path_buf(), key(&name.to_string_lossy())));
        }
    }

    let existing_keys: HashSet<String> = existing_in_dir
        .into_iter()
        .flatten()
        .map(|n| key(&n.to_string_lossy()))
        .collect();

    let mut seen_targets: HashMap<(PathBuf, String), usize> = HashMap::new();
    let mut items: Vec<RenamePlanItem> = Vec::with_capacity(sources.len());

    for (idx, src) in sources.iter().enumerate() {
        let old_name = src
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let new_name = compute_new_name(&old_name, idx, opts);
        let parent = src.parent().unwrap_or_else(|| Path::new("")).to_path_buf();
        let target = parent.join(&new_name);

        let mut issue = names::check(&new_name, windows_rules)
            .err()
            .map(PlanIssue::InvalidName);

        if issue.is_none() {
            let tk = (parent.clone(), key(&new_name));
            if let Some(&prev_idx) = seen_targets.get(&tk) {
                issue = Some(PlanIssue::DuplicateTarget);
                if let Some(prev) = items.get_mut(prev_idx)
                    && prev.issue.is_none()
                {
                    prev.issue = Some(PlanIssue::DuplicateTarget);
                }
            } else {
                seen_targets.insert(tk.clone(), idx);
                let unchanged_or_member = source_keys.contains(&tk);
                if !unchanged_or_member && existing_keys.contains(&tk.1) {
                    issue = Some(PlanIssue::ExistingCollision);
                }
            }
        }

        items.push(RenamePlanItem {
            source: src.clone(),
            target,
            old_name,
            new_name,
            issue,
        });
    }

    items
}

/// Executes a validated batch rename atomically using two-phase temp names so cycles & case-only
/// changes never collide. Rolls back all prior steps on error.
pub fn execute_batch_rename(fs: &dyn Fs, plan: &[RenamePlanItem]) -> io::Result<RenameUndoBatch> {
    if let Some(bad) = plan.iter().find(|item| item.issue.is_some()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid batch rename target: {}", bad.old_name),
        ));
    }

    let pairs: Vec<(PathBuf, PathBuf)> = plan
        .iter()
        .filter(|item| item.source != item.target)
        .map(|item| (item.source.clone(), item.target.clone()))
        .collect();
    if pairs.is_empty() {
        return Ok(RenameUndoBatch { pairs });
    }

    run_batch_rename(fs, &pairs)?;
    Ok(RenameUndoBatch { pairs })
}

/// Reverses a committed [`RenameUndoBatch`] atomically as one undo step.
pub fn undo_batch_rename(fs: &dyn Fs, batch: &RenameUndoBatch) -> io::Result<usize> {
    let reversed: Vec<(PathBuf, PathBuf)> = batch
        .pairs
        .iter()
        .map(|(old, new)| (new.clone(), old.clone()))
        .collect();
    if reversed.is_empty() {
        return Ok(0);
    }
    run_batch_rename(fs, &reversed)?;
    Ok(reversed.len())
}

const MANIFEST_HEADER: &str = "KOSH-RENAME-MANIFEST-V1\n";

fn manifest_name(nonce: u64) -> std::ffi::OsString {
    format!(".kosh-rn-manifest-{nonce:016x}.tmp").into()
}

fn norm_key(path: &Path) -> (PathBuf, String) {
    let parent = path.parent().unwrap_or_else(|| Path::new("")).to_path_buf();
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    (parent, name)
}

/// Returns true when any destination collides (case-insensitively) with any source or another
/// destination, requiring two-phase temp renames with a recovery manifest.
fn has_name_collision(pairs: &[(PathBuf, PathBuf)]) -> bool {
    let src_keys: HashSet<(PathBuf, String)> = pairs.iter().map(|(s, _)| norm_key(s)).collect();
    let mut dst_keys: HashSet<(PathBuf, String)> = HashSet::with_capacity(pairs.len());
    for (_, dst) in pairs {
        let dk = norm_key(dst);
        if src_keys.contains(&dk) || !dst_keys.insert(dk) {
            return true;
        }
    }
    false
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn hex_decode(s: &str) -> io::Result<Vec<u8>> {
    let b = s.as_bytes();
    if !b.len().is_multiple_of(2) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "odd hex length"));
    }
    let val = |c: u8| -> io::Result<u8> {
        match c {
            b'0'..=b'9' => Ok(c - b'0'),
            b'a'..=b'f' => Ok(c - b'a' + 10),
            b'A'..=b'F' => Ok(c - b'A' + 10),
            _ => Err(io::Error::new(io::ErrorKind::InvalidData, "invalid hex digit")),
        }
    };
    let mut out = Vec::with_capacity(b.len() / 2);
    for &[hi, lo] in b.as_chunks::<2>().0 {
        out.push((val(hi)? << 4) | val(lo)?);
    }
    Ok(out)
}

fn encode_path_hex(path: &Path) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        hex_encode(path.as_os_str().as_bytes())
    }
    #[cfg(not(unix))]
    {
        hex_encode(path.to_string_lossy().as_bytes())
    }
}

fn decode_path_hex(hex: &str) -> io::Result<PathBuf> {
    let bytes = hex_decode(hex)?;
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Ok(PathBuf::from(std::ffi::OsStr::from_bytes(&bytes)))
    }
    #[cfg(not(unix))]
    {
        let s = String::from_utf8(bytes)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid utf-8 path"))?;
        Ok(PathBuf::from(s))
    }
}

/// Encodes planned `(src, tmp, dst)` triples into a lossless crash-recovery manifest.
pub fn encode_recovery_manifest(staged: &[(PathBuf, PathBuf, PathBuf)]) -> Vec<u8> {
    let mut out = String::from(MANIFEST_HEADER);
    for (src, tmp, dst) in staged {
        out.push_str(&encode_path_hex(src));
        out.push('\t');
        out.push_str(&encode_path_hex(tmp));
        out.push('\t');
        out.push_str(&encode_path_hex(dst));
        out.push('\n');
    }
    out.into_bytes()
}

/// Decodes a crash-recovery manifest produced by [`encode_recovery_manifest`].
pub fn parse_recovery_manifest(bytes: &[u8]) -> io::Result<Vec<(PathBuf, PathBuf, PathBuf)>> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid manifest utf-8"))?;
    let Some(rest) = text.strip_prefix(MANIFEST_HEADER) else {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "bad manifest header"));
    };
    let mut out = Vec::new();
    for line in rest.lines().filter(|l| !l.is_empty()) {
        let mut parts = line.split('\t');
        let (Some(s), Some(t), Some(d), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "malformed manifest row"));
        };
        out.push((decode_path_hex(s)?, decode_path_hex(t)?, decode_path_hex(d)?));
    }
    Ok(out)
}

fn run_batch_rename(fs: &dyn Fs, pairs: &[(PathBuf, PathBuf)]) -> io::Result<()> {
    if !has_name_collision(pairs) {
        return run_direct(fs, pairs);
    }
    run_two_phase(fs, pairs)
}

fn run_direct(fs: &dyn Fs, pairs: &[(PathBuf, PathBuf)]) -> io::Result<()> {
    let mut done: Vec<&(PathBuf, PathBuf)> = Vec::with_capacity(pairs.len());
    for pair in pairs {
        if let Err(e) = fs.rename_new(&pair.0, &pair.1) {
            for (src, dst) in done.iter().rev() {
                let _ = fs.rename_new(dst, src);
            }
            return Err(e);
        }
        done.push(pair);
    }
    Ok(())
}

fn run_two_phase(fs: &dyn Fs, pairs: &[(PathBuf, PathBuf)]) -> io::Result<()> {
    let mut planned: Vec<(PathBuf, PathBuf, PathBuf)> = Vec::with_capacity(pairs.len());
    for (src, dst) in pairs {
        let Some(parent) = src.parent() else {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "source has no parent"));
        };
        let tmp = parent.join(temp_rename_name(next_nonce()));
        planned.push((src.clone(), tmp, dst.clone()));
    }

    // Write and sync the crash-recovery manifest strictly BEFORE the first temp rename.
    let manifest_parent = pairs[0]
        .0
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "source has no parent"))?;
    let manifest_path = manifest_parent.join(manifest_name(next_nonce()));
    let manifest_bytes = encode_recovery_manifest(&planned);
    fs.write_manifest(&manifest_path, &manifest_bytes)?;

    let mut staged: Vec<(PathBuf, PathBuf, PathBuf)> = Vec::with_capacity(planned.len());

    // Phase 1: move every source to its unique temporary name.
    for (src, tmp, dst) in planned {
        if let Err(e) = fs.rename_new(&src, &tmp) {
            rollback_staged(fs, &staged);
            let _ = fs.remove_file(&manifest_path);
            return Err(e);
        }
        staged.push((src, tmp, dst));
    }

    // Phase 2: move every temporary file to its final destination.
    let mut committed: Vec<(PathBuf, PathBuf, PathBuf)> = Vec::with_capacity(staged.len());
    for (idx, (src, tmp, dst)) in staged.iter().enumerate() {
        if let Err(e) = fs.rename_new(tmp, dst) {
            // Roll back committed items back to tmp, then all staged items back to original src.
            for (_, c_tmp, c_dst) in committed.iter().rev() {
                let _ = fs.rename_new(c_dst, c_tmp);
            }
            rollback_staged(fs, &staged[idx..]);
            rollback_staged(fs, &staged[..idx]);
            let _ = fs.remove_file(&manifest_path);
            return Err(e);
        }
        committed.push((src.clone(), tmp.clone(), dst.clone()));
    }

    let _ = fs.remove_file(&manifest_path);
    Ok(())
}

fn rollback_staged(fs: &dyn Fs, staged: &[(PathBuf, PathBuf, PathBuf)]) {
    for (src, tmp, _) in staged.iter().rev() {
        let _ = fs.rename_new(tmp, src);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use crate::fsys::{Bin, Entry, Meta, ReparseKind, Tick, Volume};

    struct RecordingFs {
        log: Mutex<Vec<String>>,
        files: Mutex<HashMap<PathBuf, Vec<u8>>>,
        manifests: Mutex<Vec<(PathBuf, Vec<u8>)>>,
        fail_manifest: bool,
    }

    impl RecordingFs {
        fn new(initial: &[(&str, &[u8])], fail_manifest: bool) -> Self {
            let mut files = HashMap::new();
            for (p, d) in initial {
                files.insert(PathBuf::from(p), d.to_vec());
            }
            Self {
                log: Mutex::new(Vec::new()),
                files: Mutex::new(files),
                manifests: Mutex::new(Vec::new()),
                fail_manifest,
            }
        }
    }

    impl Fs for RecordingFs {
        fn meta(&self, _path: &Path) -> io::Result<Meta> { Err(io::Error::from(io::ErrorKind::NotFound)) }
        fn list(&self, _folder: &Path) -> io::Result<Vec<Entry>> { Ok(Vec::new()) }
        fn real_path(&self, path: &Path) -> io::Result<PathBuf> { Ok(path.to_path_buf()) }
        fn volume(&self, _path: &Path) -> io::Result<Volume> {
            Err(io::Error::from(io::ErrorKind::Unsupported))
        }
        fn create_folder(&self, _path: &Path) -> io::Result<()> { Ok(()) }
        fn copy_file_hashed(&self, _f: &Path, _t: &Path, _tick: Tick) -> io::Result<[u8; 32]> {
            Err(io::Error::from(io::ErrorKind::Unsupported))
        }
        fn sync_and_hash_uncached(&self, _p: &Path, _tick: Tick) -> io::Result<[u8; 32]> {
            Err(io::Error::from(io::ErrorKind::Unsupported))
        }
        fn copy_link(&self, _f: &Path, _t: &Path) -> io::Result<()> { Ok(()) }
        fn finish(&self, _p: &Path, _like: &Meta) -> io::Result<()> { Ok(()) }
        fn rename_new(&self, from: &Path, to: &Path) -> io::Result<()> {
            let mut files = self.files.lock().unwrap();
            let Some(data) = files.remove(from) else {
                return Err(io::Error::from(io::ErrorKind::NotFound));
            };
            if files.contains_key(to) {
                files.insert(from.to_path_buf(), data);
                return Err(io::Error::from(io::ErrorKind::AlreadyExists));
            }
            files.insert(to.to_path_buf(), data);
            self.log.lock().unwrap().push(format!("rename:{}=>{}", from.display(), to.display()));
            Ok(())
        }
        fn write_manifest(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
            if self.fail_manifest {
                return Err(io::Error::from(io::ErrorKind::StorageFull));
            }
            self.manifests.lock().unwrap().push((path.to_path_buf(), bytes.to_vec()));
            self.files.lock().unwrap().insert(path.to_path_buf(), bytes.to_vec());
            self.log.lock().unwrap().push(format!("manifest:{}", path.display()));
            Ok(())
        }
        fn replace(&self, _f: &Path, _t: &Path) -> io::Result<()> {
            Err(io::Error::from(io::ErrorKind::Unsupported))
        }
        fn set_readonly(&self, _p: &Path, _ro: bool) -> io::Result<()> { Ok(()) }
        fn remove_file(&self, path: &Path) -> io::Result<()> {
            self.files.lock().unwrap().remove(path);
            self.log.lock().unwrap().push(format!("remove:{}", path.display()));
            Ok(())
        }
        fn remove_link(&self, _p: &Path, _r: ReparseKind) -> io::Result<()> { Ok(()) }
        fn remove_folder(&self, _p: &Path) -> io::Result<()> { Ok(()) }
        fn bin(&self, _p: &Path) -> Bin { Bin::No }
        fn recycle(&self, _p: &Path) -> io::Result<()> {
            Err(io::Error::from(io::ErrorKind::Unsupported))
        }
    }

    // issue: KE-006
    #[test]
    fn ke_006_batch_rename_direct_when_disjoint_and_manifest_before_two_phase() {
        let dir = Path::new("/aiDevTest/batch");
        // 1. Disjoint batch: direct renames, zero temp files, zero manifest.
        let disjoint_fs = RecordingFs::new(
            &[("/aiDevTest/batch/a.txt", b"1"), ("/aiDevTest/batch/b.txt", b"2")],
            false,
        );
        let disjoint_plan = vec![
            RenamePlanItem {
                source: dir.join("a.txt"),
                target: dir.join("x.txt"),
                old_name: "a.txt".into(),
                new_name: "x.txt".into(),
                issue: None,
            },
            RenamePlanItem {
                source: dir.join("b.txt"),
                target: dir.join("y.txt"),
                old_name: "b.txt".into(),
                new_name: "y.txt".into(),
                issue: None,
            },
        ];
        execute_batch_rename(&disjoint_fs, &disjoint_plan).unwrap();
        let dlog = disjoint_fs.log.lock().unwrap();
        assert!(dlog.iter().all(|l| !l.contains(".kosh-rn-")));
        assert!(disjoint_fs.manifests.lock().unwrap().is_empty());
        assert_eq!(disjoint_fs.files.lock().unwrap().get(&dir.join("x.txt")).map(Vec::as_slice), Some(b"1".as_slice()));
        assert_eq!(disjoint_fs.files.lock().unwrap().get(&dir.join("y.txt")).map(Vec::as_slice), Some(b"2".as_slice()));

        // 2. Colliding cycle: manifest written strictly before first temp rename, parsed accurately, then removed.
        let cycle_fs = RecordingFs::new(
            &[("/aiDevTest/batch/a.txt", b"A"), ("/aiDevTest/batch/b.txt", b"B")],
            false,
        );
        let cycle_plan = vec![
            RenamePlanItem {
                source: dir.join("a.txt"),
                target: dir.join("b.txt"),
                old_name: "a.txt".into(),
                new_name: "b.txt".into(),
                issue: None,
            },
            RenamePlanItem {
                source: dir.join("b.txt"),
                target: dir.join("a.txt"),
                old_name: "b.txt".into(),
                new_name: "a.txt".into(),
                issue: None,
            },
        ];
        execute_batch_rename(&cycle_fs, &cycle_plan).unwrap();
        let clog = cycle_fs.log.lock().unwrap();
        assert!(clog[0].starts_with("manifest:"), "manifest must be written first, got: {clog:?}");
        assert!(clog[1].starts_with("rename:"));
        assert!(clog.last().unwrap().starts_with("remove:"));
        let manifests = cycle_fs.manifests.lock().unwrap();
        assert_eq!(manifests.len(), 1);
        assert!(!cycle_fs.files.lock().unwrap().contains_key(&manifests[0].0));
        let parsed = parse_recovery_manifest(&manifests[0].1).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].0, dir.join("a.txt"));
        assert_eq!(parsed[0].2, dir.join("b.txt"));
        assert_eq!(parsed[1].0, dir.join("b.txt"));
        assert_eq!(parsed[1].2, dir.join("a.txt"));
        assert_eq!(cycle_fs.files.lock().unwrap().get(&dir.join("a.txt")).map(Vec::as_slice), Some(b"B".as_slice()));
        assert_eq!(cycle_fs.files.lock().unwrap().get(&dir.join("b.txt")).map(Vec::as_slice), Some(b"A".as_slice()));

        // 3. Manifest write failure aborts with zero renames executed.
        let fail_fs = RecordingFs::new(
            &[("/aiDevTest/batch/a.txt", b"A"), ("/aiDevTest/batch/b.txt", b"B")],
            true,
        );
        let err = execute_batch_rename(&fail_fs, &cycle_plan).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::StorageFull);
        assert!(fail_fs.log.lock().unwrap().is_empty());
        assert_eq!(fail_fs.files.lock().unwrap().get(&dir.join("a.txt")).map(Vec::as_slice), Some(b"A".as_slice()));
    }

    #[test]
    fn computes_find_replace_prefix_suffix_and_counter() {
        let opts = BatchRenameOptions {
            find: "IMG".into(),
            replace: "Trip".into(),
            prefix: "2026_".into(),
            suffix: "_".into(),
            start_number: 5,
            pad_width: 3,
            append_counter: true,
        };
        assert_eq!(compute_new_name("IMG_raw.jpg", 0, &opts), "2026_Trip_raw_005.jpg");
        assert_eq!(compute_new_name("IMG_raw.tar.gz", 1, &opts), "2026_Trip_raw_006.tar.gz");
    }

    #[test]
    fn detects_invalid_names_duplicates_and_existing_collisions() {
        let dir = PathBuf::from("/aiDevTest/ren");
        let sources = vec![dir.join("a.txt"), dir.join("b.txt")];
        let mut existing = HashSet::new();
        existing.insert(OsString::from("a.txt"));
        existing.insert(OsString::from("b.txt"));
        existing.insert(OsString::from("taken.txt"));

        // Duplicate target when replacing distinct stems with same literal.
        let dup_opts = BatchRenameOptions {
            find: "a".into(),
            replace: "b".into(),
            ..Default::default()
        };
        let dup_plan = plan_batch_rename(&sources, &dup_opts, true, true, Some(&existing));
        assert_eq!(dup_plan[0].issue, Some(PlanIssue::DuplicateTarget));
        assert_eq!(dup_plan[1].issue, Some(PlanIssue::DuplicateTarget));

        // Reserved Windows name rejected by kosh_core::names::check.
        let bad_opts = BatchRenameOptions {
            find: "a".into(),
            replace: "CON".into(),
            ..Default::default()
        };
        let bad_plan = plan_batch_rename(&[dir.join("a.txt")], &bad_opts, true, true, Some(&existing));
        assert_eq!(bad_plan[0].issue, Some(PlanIssue::InvalidName(BadName::Reserved)));

        // Collision with existing non-participating file detected.
        let col_opts = BatchRenameOptions {
            find: "a".into(),
            replace: "taken".into(),
            ..Default::default()
        };
        let col_plan = plan_batch_rename(&[dir.join("a.txt")], &col_opts, true, true, Some(&existing));
        assert_eq!(col_plan[0].issue, Some(PlanIssue::ExistingCollision));
    }
}
