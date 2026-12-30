//! Privacy-first failure journal (D113, D114).
//!
//! Four strict rules:
//! 1. **Age:** entries older than 15 days are pruned automatically.
//! 2. **Size:** total encoded journal never exceeds 5 MB (oldest dropped first).
//! 3. **Nothing private:** accepts ONLY fixed [`EventCode`] values — **NO paths, NO file names, NO free text**.
//! 4. **Off switch:** when `enabled == false`, nothing is recorded.

pub const MAX_AGE_SECS: i64 = 15 * 24 * 60 * 60;
pub const MAX_BYTES: usize = 5 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventCode {
    OpDiskFull,
    OpDriveRemoved,
    OpVerifyMismatch,
    OpSourceChanged,
    OpPermissionDenied,
    OpInUse,
    OpLinkNotPermitted,
    OpAppExecLinkSkipped,
    OpCloudHydrateDeclined,
    OpReadOnlyDeclined,
    OpRecycleUnavailable,
    OpInvalidName,
    ShellHelperTimeout,
    ShellHelperCrashed,
    ShellHelperInvalidResponse,
    WatchQueryRemoveReleased,
    WatchOverflowRescan,
    SettingsRecovered,
    IndexRecovered,
}

impl EventCode {
    pub fn as_str(self) -> &'static str {
        match self {
            EventCode::OpDiskFull => "OP_DISK_FULL",
            EventCode::OpDriveRemoved => "OP_DRIVE_REMOVED",
            EventCode::OpVerifyMismatch => "OP_VERIFY_MISMATCH",
            EventCode::OpSourceChanged => "OP_SOURCE_CHANGED",
            EventCode::OpPermissionDenied => "OP_PERMISSION_DENIED",
            EventCode::OpInUse => "OP_IN_USE",
            EventCode::OpLinkNotPermitted => "OP_LINK_NOT_PERMITTED",
            EventCode::OpAppExecLinkSkipped => "OP_APP_EXEC_LINK_SKIPPED",
            EventCode::OpCloudHydrateDeclined => "OP_CLOUD_HYDRATE_DECLINED",
            EventCode::OpReadOnlyDeclined => "OP_READ_ONLY_DECLINED",
            EventCode::OpRecycleUnavailable => "OP_RECYCLE_UNAVAILABLE",
            EventCode::OpInvalidName => "OP_INVALID_NAME",
            EventCode::ShellHelperTimeout => "SHELL_HELPER_TIMEOUT",
            EventCode::ShellHelperCrashed => "SHELL_HELPER_CRASHED",
            EventCode::ShellHelperInvalidResponse => "SHELL_HELPER_INVALID_RESPONSE",
            EventCode::WatchQueryRemoveReleased => "WATCH_QUERY_REMOVE_RELEASED",
            EventCode::WatchOverflowRescan => "WATCH_OVERFLOW_RESCAN",
            EventCode::SettingsRecovered => "SETTINGS_RECOVERED",
            EventCode::IndexRecovered => "INDEX_RECOVERED",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "OP_DISK_FULL" => EventCode::OpDiskFull,
            "OP_DRIVE_REMOVED" => EventCode::OpDriveRemoved,
            "OP_VERIFY_MISMATCH" => EventCode::OpVerifyMismatch,
            "OP_SOURCE_CHANGED" => EventCode::OpSourceChanged,
            "OP_PERMISSION_DENIED" => EventCode::OpPermissionDenied,
            "OP_IN_USE" => EventCode::OpInUse,
            "OP_LINK_NOT_PERMITTED" => EventCode::OpLinkNotPermitted,
            "OP_APP_EXEC_LINK_SKIPPED" => EventCode::OpAppExecLinkSkipped,
            "OP_CLOUD_HYDRATE_DECLINED" => EventCode::OpCloudHydrateDeclined,
            "OP_READ_ONLY_DECLINED" => EventCode::OpReadOnlyDeclined,
            "OP_RECYCLE_UNAVAILABLE" => EventCode::OpRecycleUnavailable,
            "OP_INVALID_NAME" => EventCode::OpInvalidName,
            "SHELL_HELPER_TIMEOUT" => EventCode::ShellHelperTimeout,
            "SHELL_HELPER_CRASHED" => EventCode::ShellHelperCrashed,
            "SHELL_HELPER_INVALID_RESPONSE" => EventCode::ShellHelperInvalidResponse,
            "WATCH_QUERY_REMOVE_RELEASED" => EventCode::WatchQueryRemoveReleased,
            "WATCH_OVERFLOW_RESCAN" => EventCode::WatchOverflowRescan,
            "SETTINGS_RECOVERED" => EventCode::SettingsRecovered,
            "INDEX_RECOVERED" => EventCode::IndexRecovered,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JournalEntry {
    pub timestamp: i64,
    pub code: EventCode,
    pub count: u32,
}

#[derive(Debug, Clone)]
pub struct Journal {
    pub enabled: bool,
    pub entries: Vec<JournalEntry>,
}

impl Default for Journal {
    fn default() -> Self {
        Self { enabled: true, entries: Vec::new() }
    }
}

impl Journal {
    pub fn record(&mut self, now_secs: i64, code: EventCode) {
        if !self.enabled {
            return;
        }
        self.entries.push(JournalEntry { timestamp: now_secs, code, count: 1 });
        self.prune(now_secs);
    }

    pub fn prune(&mut self, now_secs: i64) {
        let cutoff = now_secs.saturating_sub(MAX_AGE_SECS);
        self.entries.retain(|e| e.timestamp >= cutoff);
        let mut encoded_len = self.encoded_len();
        let mut drop_count = 0usize;
        while encoded_len > MAX_BYTES && drop_count < self.entries.len() {
            let line_len = self.entries[drop_count].timestamp.to_string().len()
                + 1
                + self.entries[drop_count].code.as_str().len()
                + 1
                + self.entries[drop_count].count.to_string().len()
                + 1;
            encoded_len = encoded_len.saturating_sub(line_len);
            drop_count += 1;
        }
        if drop_count > 0 {
            self.entries.drain(0..drop_count);
        }
    }

    fn encoded_len(&self) -> usize {
        self.entries
            .iter()
            .map(|e| e.timestamp.to_string().len() + 1 + e.code.as_str().len() + 1 + e.count.to_string().len() + 1)
            .sum()
    }

    pub fn encode(&self) -> String {
        let mut out = String::new();
        for e in &self.entries {
            out.push_str(&format!("{} {} {}\n", e.timestamp, e.code.as_str(), e.count));
        }
        out
    }

    /// Parses only valid `<timestamp> <EVENT_CODE> <count>` lines; silently drops anything else
    /// (so no stray path can ever enter the journal).
    pub fn decode(raw: &str, now_secs: i64) -> Self {
        let mut j = Self::default();
        for line in raw.lines() {
            let mut parts = line.split_whitespace();
            let (Some(ts), Some(code), Some(cnt), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
                continue;
            };
            if let (Ok(timestamp), Some(code), Ok(count)) = (ts.parse::<i64>(), EventCode::parse(code), cnt.parse::<u32>()) {
                j.entries.push(JournalEntry { timestamp, code, count });
            }
        }
        j.prune(now_secs);
        j
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_four_journal_rules() {
        let now = 2_000_000_000i64;
        let mut j = Journal::default();

        // 1. Age limit (15 days)
        j.entries.push(JournalEntry { timestamp: now - MAX_AGE_SECS - 1, code: EventCode::OpDiskFull, count: 1 });
        j.record(now, EventCode::OpVerifyMismatch);
        assert_eq!(j.entries.len(), 1);
        assert_eq!(j.entries[0].code, EventCode::OpVerifyMismatch);

        // 2. Size limit (5 MB)
        for i in 0..200_000 {
            j.entries.push(JournalEntry { timestamp: now, code: EventCode::ShellHelperTimeout, count: i });
        }
        j.prune(now);
        assert!(j.encode().len() <= MAX_BYTES);

        // 3. Nothing private: non-code lines dropped on decode
        let clean = Journal::decode(&format!("{now} /Users/secret/file.pdf 1\n{now} OP_IN_USE 1\n"), now);
        assert_eq!(clean.entries.len(), 1);
        assert_eq!(clean.entries[0].code, EventCode::OpInUse);

        // 4. Off switch
        let mut off = Journal { enabled: false, entries: Vec::new() };
        off.record(now, EventCode::OpDiskFull);
        assert!(off.entries.is_empty());
    }
}
