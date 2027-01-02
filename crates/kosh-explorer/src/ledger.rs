//! Offline Spec 96 issue & diagnostics ledger wired to `ks_utility::journal`.
//!
//! Stores two strict JSONL files under `<app_data_dir>/ledger/`:
//! - `user-notes.jsonl`: user-entered Bug / UX Polish / Idea notes (never auto-pruned before harvest-ack).
//! - `fault-journal.jsonl`: anonymized fixed-code diagnostics (15-day / 5 MiB cap, off switch, zero paths/PII).

use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub use ks_utility::journal::{
    EventCode, FAULT_JOURNAL_FILE, FaultJournal, NoteKind, NoteMeta, NoteStatus, USER_NOTES_FILE,
    UserNote, UserNotesJournal, ledger_dir,
};

pub const APP_ID: &str = "kosh-explorer";
pub const SETTINGS_SCREEN_ID: &str = "settings";

/// Current platform tag stored in `user-notes.jsonl`.
pub fn current_platform() -> &'static str {
    std::env::consts::OS
}

/// Current Unix epoch seconds (clamped to `>= 0`).
pub fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Resolves `<app_data_dir>` from the app's `settings.cfg` file path.
pub fn app_data_dir_from_settings_file(settings_file: Option<&Path>) -> Option<PathBuf> {
    settings_file.and_then(|p| p.parent().map(Path::to_path_buf))
}

/// Saves a new offline user note to `<app_data_dir>/ledger/user-notes.jsonl`.
///
/// Rejects empty/whitespace-only text with `io::ErrorKind::InvalidInput`.
pub fn save_user_note(
    app_data_dir: &Path,
    kind: NoteKind,
    version: &str,
    screen_id: &str,
    text: &str,
    now_secs: i64,
) -> io::Result<UserNote> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "note text cannot be empty",
        ));
    }
    let dir = ledger_dir(app_data_dir);
    let mut journal = UserNotesJournal::load(&dir)?;
    let meta = NoteMeta {
        app: APP_ID.to_owned(),
        version: version.to_owned(),
        platform: current_platform().to_owned(),
        screen_id: screen_id.to_owned(),
    };
    let saved = journal.add(now_secs, kind, &meta, trimmed).clone();
    journal.save(&dir)?;
    Ok(saved)
}

/// Loads `<app_data_dir>/ledger/fault-journal.jsonl` with the current toggle state applied.
pub fn load_fault_journal(
    app_data_dir: &Path,
    enabled: bool,
    now_secs: i64,
) -> io::Result<FaultJournal> {
    let dir = ledger_dir(app_data_dir);
    let mut journal = FaultJournal::load(&dir, now_secs)?;
    journal.enabled = enabled;
    Ok(journal)
}

/// Persists the pruned `<app_data_dir>/ledger/fault-journal.jsonl` after toggling diagnostics.
///
/// When toggled off, no new entries are recorded; existing entries are only pruned by age/size
/// and contain zero paths, filenames, or PII.
pub fn sync_fault_journal_toggle(
    app_data_dir: &Path,
    enabled: bool,
    now_secs: i64,
) -> io::Result<FaultJournal> {
    let dir = ledger_dir(app_data_dir);
    let mut journal = load_fault_journal(app_data_dir, enabled, now_secs)?;
    journal.prune(now_secs);
    journal.save(&dir)?;
    Ok(journal)
}

/// Records one anonymized [`EventCode`] into `<app_data_dir>/ledger/fault-journal.jsonl`
/// if and only if `enabled` is true.
pub fn record_fault_event(
    app_data_dir: &Path,
    enabled: bool,
    code: EventCode,
    now_secs: i64,
) -> io::Result<bool> {
    if !enabled {
        return Ok(false);
    }
    let dir = ledger_dir(app_data_dir);
    let mut journal = FaultJournal::load(&dir, now_secs)?;
    journal.enabled = true;
    journal.record(now_secs, code);
    journal.save(&dir)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_app_dir(label: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir()
            .join(format!("kosh-ledger-test-{}-{}-{n}", std::process::id(), label));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn save_user_note_writes_tagged_open_entry_and_survives_reload() {
        let dir = temp_app_dir("user-note");
        let now = 1_800_000_000i64;

        let saved = save_user_note(
            &dir,
            NoteKind::UxPolish,
            "0.1.1",
            SETTINGS_SCREEN_ID,
            "  Add spacing below theme toggle  ",
            now,
        )
        .unwrap();

        assert_eq!(saved.app, APP_ID);
        assert_eq!(saved.version, "0.1.1");
        assert_eq!(saved.platform, current_platform());
        assert_eq!(saved.screen_id, SETTINGS_SCREEN_ID);
        assert_eq!(saved.kind, NoteKind::UxPolish);
        assert_eq!(saved.status, NoteStatus::Open);
        assert_eq!(saved.text, "Add spacing below theme toggle");

        let ledger_path = ledger_dir(&dir).join(USER_NOTES_FILE);
        assert!(ledger_path.is_file());

        let reloaded = UserNotesJournal::load(&ledger_dir(&dir)).unwrap();
        assert_eq!(reloaded.entries.len(), 1);
        assert_eq!(reloaded.open_notes().len(), 1);
        assert_eq!(reloaded.entries[0].kind, NoteKind::UxPolish);

        // Blank notes are rejected without creating extra entries.
        let err = save_user_note(&dir, NoteKind::Bug, "0.1.1", SETTINGS_SCREEN_ID, "   ", now);
        assert_eq!(err.unwrap_err().kind(), io::ErrorKind::InvalidInput);
        let reloaded_after = UserNotesJournal::load(&ledger_dir(&dir)).unwrap();
        assert_eq!(reloaded_after.entries.len(), 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fault_journal_toggle_respects_off_switch_and_drops_pii() {
        let dir = temp_app_dir("fault-journal");
        let ldir = ledger_dir(&dir);
        let now = 1_800_000_000i64;

        // Off switch records nothing and creates no entry.
        assert!(!record_fault_event(&dir, false, EventCode::OpDiskFull, now).unwrap());
        let off_loaded = load_fault_journal(&dir, false, now).unwrap();
        assert!(!off_loaded.enabled);
        assert!(off_loaded.entries.is_empty());

        // On switch records fixed event code to <app_data_dir>/ledger/fault-journal.jsonl.
        assert!(record_fault_event(&dir, true, EventCode::SettingsRecovered, now).unwrap());
        let fpath = ldir.join(FAULT_JOURNAL_FILE);
        assert!(fpath.is_file());
        let raw = fs::read_to_string(&fpath).unwrap();
        assert!(raw.contains("SETTINGS_RECOVERED"));
        assert!(!raw.contains(&dir.to_string_lossy().to_string()));

        // Inject a poisoned line containing a path/filename; sync_fault_journal_toggle drops it.
        fs::write(
            &fpath,
            format!(
                "{raw}{{\"ts\":{now},\"code\":\"OP_IN_USE\",\"count\":1,\"path\":\"/Users/secret/tax.pdf\"}}\n"
            ),
        )
        .unwrap();
        let cleaned = sync_fault_journal_toggle(&dir, false, now).unwrap();
        assert!(!cleaned.enabled);
        assert_eq!(cleaned.entries.len(), 1);
        assert_eq!(cleaned.entries[0].code, EventCode::SettingsRecovered);
        let rewritten = fs::read_to_string(&fpath).unwrap();
        assert!(!rewritten.contains("tax.pdf"));
        assert!(!rewritten.contains("/Users/secret"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn app_data_dir_resolves_parent_of_settings_file() {
        let p = Path::new("/aiDevTest/com.ks.koshexplorer.dev/settings.cfg");
        assert_eq!(
            app_data_dir_from_settings_file(Some(p)),
            Some(PathBuf::from("/aiDevTest/com.ks.koshexplorer.dev"))
        );
        assert_eq!(app_data_dir_from_settings_file(None), None);
    }
}
