//! Multi-file batch rename planner and atomic two-phase executor with reversible undo batch.
//!
//! Safety guarantees:
//! - Every proposed filename is validated via [`crate::names::check`] (F15).
//! - Detects intra-batch duplicates (case-insensitively on macOS/Windows) and collisions with
//!   existing non-participating entries in the same folder.
//! - Executes in two phases using short fixed temporary names ([`temp_rename_name`]) so cycles
//!   (`a.txt <-> b.txt`) and case-only renames (`Readme -> README`, F6) succeed safely.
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

    run_two_phase(fs, &pairs)?;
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
    run_two_phase(fs, &reversed)?;
    Ok(reversed.len())
}

fn run_two_phase(fs: &dyn Fs, pairs: &[(PathBuf, PathBuf)]) -> io::Result<()> {
    let mut staged: Vec<(PathBuf, PathBuf, PathBuf)> = Vec::with_capacity(pairs.len());

    // Phase 1: move every source to a unique temporary name in its parent folder.
    for (src, dst) in pairs {
        let Some(parent) = src.parent() else {
            rollback_staged(fs, &staged);
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "source has no parent"));
        };
        let tmp = parent.join(temp_rename_name(next_nonce()));
        if let Err(e) = fs.rename_new(src, &tmp) {
            rollback_staged(fs, &staged);
            return Err(e);
        }
        staged.push((src.clone(), tmp, dst.clone()));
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
            return Err(e);
        }
        committed.push((src.clone(), tmp.clone(), dst.clone()));
    }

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
