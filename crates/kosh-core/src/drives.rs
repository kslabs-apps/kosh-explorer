//! Drive state, safe-eject watch handle lifecycle (F18), and ledger size formatting (polish #1).

use std::collections::HashSet;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveEntry {
    pub id: u64,
    pub label: String,
    pub mount: Option<PathBuf>,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub removable: bool,
    pub connected: bool,
}

/// Events surfaced by `kosh-platform` watchers to drop handles on `DBT_DEVICEQUERYREMOVE` (F18).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchEvent {
    FolderChanged(PathBuf),
    /// Windows is asking to safely remove this drive: drop all `ReadDirectoryChangesW` handles immediately.
    QueryRemove(u64),
    RemoveComplete(u64),
    Arrived(u64),
    Overflow(u64),
}

/// Tracks drives whose watchers were released for safe removal (F18).
#[derive(Debug, Default)]
pub struct WatchRegistry {
    active_drives: HashSet<u64>,
    released_drives: HashSet<u64>,
}

impl WatchRegistry {
    pub fn watch(&mut self, drive_id: u64) {
        self.released_drives.remove(&drive_id);
        self.active_drives.insert(drive_id);
    }

    pub fn release_for_eject(&mut self, drive_id: u64) -> bool {
        let was_active = self.active_drives.remove(&drive_id);
        self.released_drives.insert(drive_id);
        was_active
    }

    pub fn is_watching(&self, drive_id: u64) -> bool {
        self.active_drives.contains(&drive_id)
    }

    pub fn is_released(&self, drive_id: u64) -> bool {
        self.released_drives.contains(&drive_id)
    }
}

/// Formats a byte size for the ledger column without shifting the vertical rule (polish #1).
pub fn format_size(bytes: u64, growing: bool) -> String {
    let base = format_bytes(bytes);
    if growing { format!("~{base}…") } else { base }
}

/// Formats the footer sum row; appends `+` while folder sizes are still being counted (polish #1).
pub fn format_sum(bytes: u64, complete: bool) -> String {
    let base = format_bytes(bytes);
    if complete { base } else { format!("{base}+") }
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    const TB: f64 = GB * 1024.0;
    let b = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if b < MB {
        format!("{:.1} KB", b / KB)
    } else if b < GB {
        format!("{:.1} MB", b / MB)
    } else if b < TB {
        format!("{:.1} GB", b / GB)
    } else {
        format!("{:.2} TB", b / TB)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eject_drops_watch_handle_f18() {
        let mut reg = WatchRegistry::default();
        reg.watch(7);
        assert!(reg.is_watching(7));
        assert!(reg.release_for_eject(7));
        assert!(!reg.is_watching(7));
        assert!(reg.is_released(7));
    }

    #[test]
    fn growing_size_and_sum_formatting() {
        assert_eq!(format_size(1024, false), "1.0 KB");
        assert_eq!(format_size(1024, true), "~1.0 KB…");
        assert_eq!(format_sum(512 * 1024 * 1024, false), "512.0 MB+");
        assert_eq!(format_sum(512 * 1024 * 1024, true), "512.0 MB");
    }
}
