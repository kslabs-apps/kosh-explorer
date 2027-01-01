//! Tolerant settings storage (zero external deps, survives older or damaged files).

use crate::sort::{SortBy, SortOrder};
use crate::tabs::ViewMode;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Language {
    #[default]
    English,
    Hindi,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub version: u32,
    pub language: Language,
    pub theme: Theme,
    pub view: ViewMode,
    pub sort: SortOrder,
    pub show_hidden: bool,
    pub global_hotkey: bool,
    pub journal_enabled: bool,
    pub auto_check_updates: bool,
    pub tailscale_peer_picker: bool,
    pub last_update_success: Option<u64>,
    pub last_update_attempt: Option<u64>,
    pub update_etag: Option<String>,
    pub pinned: Vec<String>,
    pub saved_tabs: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            version: 1,
            language: Language::English,
            theme: Theme::System,
            view: ViewMode::List,
            sort: SortOrder { by: SortBy::Name, descending: false },
            show_hidden: false,
            global_hotkey: false,
            journal_enabled: true,
            auto_check_updates: false,
            tailscale_peer_picker: false,
            last_update_success: None,
            last_update_attempt: None,
            update_etag: None,
            pinned: Vec::new(),
            saved_tabs: Vec::new(),
        }
    }
}

impl Settings {
    /// Serializes to a simple line-based `key=value` format.
    pub fn encode(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!("version={}\n", self.version));
        out.push_str(&format!(
            "language={}\n",
            match self.language {
                Language::English => "en",
                Language::Hindi => "hi",
            }
        ));
        out.push_str(&format!(
            "theme={}\n",
            match self.theme {
                Theme::System => "system",
                Theme::Light => "light",
                Theme::Dark => "dark",
            }
        ));
        out.push_str(&format!(
            "view={}\n",
            match self.view {
                ViewMode::List => "list",
                ViewMode::Columns => "columns",
            }
        ));
        out.push_str(&format!(
            "sort_by={}\n",
            match self.sort.by {
                SortBy::Name => "name",
                SortBy::Size => "size",
                SortBy::Kind => "kind",
                SortBy::Modified => "modified",
            }
        ));
        out.push_str(&format!("sort_desc={}\n", self.sort.descending));
        out.push_str(&format!("show_hidden={}\n", self.show_hidden));
        out.push_str(&format!("global_hotkey={}\n", self.global_hotkey));
        out.push_str(&format!("journal_enabled={}\n", self.journal_enabled));
        out.push_str(&format!("auto_check_updates={}\n", self.auto_check_updates));
        out.push_str(&format!("tailscale_peer_picker={}\n", self.tailscale_peer_picker));
        if let Some(t) = self.last_update_success {
            out.push_str(&format!("last_update_success={t}\n"));
        }
        if let Some(t) = self.last_update_attempt {
            out.push_str(&format!("last_update_attempt={t}\n"));
        }
        if let Some(etag) = &self.update_etag
            && !etag.contains('\n')
            && !etag.contains('\r')
        {
            out.push_str(&format!("update_etag={etag}\n"));
        }
        for p in &self.pinned {
            if !p.contains('\n') && !p.contains('\r') {
                out.push_str(&format!("pinned={p}\n"));
            }
        }
        for t in &self.saved_tabs {
            if !t.contains('\n') && !t.contains('\r') {
                out.push_str(&format!("tab={t}\n"));
            }
        }
        out
    }

    /// Parses settings from an older, partial, or damaged file without ever panicking or failing.
    pub fn decode(raw: &str) -> Self {
        let mut s = Self::default();
        for line in raw.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else { continue };
            match k.trim() {
                "version" => {
                    if let Ok(n) = v.trim().parse::<u32>() {
                        s.version = n.max(1);
                    }
                }
                "language" => {
                    s.language = match v.trim() {
                        "hi" => Language::Hindi,
                        _ => Language::English,
                    };
                }
                "theme" => {
                    s.theme = match v.trim() {
                        "light" => Theme::Light,
                        "dark" => Theme::Dark,
                        _ => Theme::System,
                    };
                }
                "view" => {
                    s.view = match v.trim() {
                        "columns" => ViewMode::Columns,
                        _ => ViewMode::List,
                    };
                }
                "sort_by" => {
                    s.sort.by = match v.trim() {
                        "size" => SortBy::Size,
                        "kind" => SortBy::Kind,
                        "modified" => SortBy::Modified,
                        _ => SortBy::Name,
                    };
                }
                "sort_desc" => s.sort.descending = v.trim() == "true",
                "show_hidden" => s.show_hidden = v.trim() == "true",
                "global_hotkey" => s.global_hotkey = v.trim() == "true",
                "journal_enabled" => s.journal_enabled = v.trim() != "false",
                "auto_check_updates" => s.auto_check_updates = v.trim() == "true",
                "tailscale_peer_picker" => s.tailscale_peer_picker = v.trim() == "true",
                "last_update_success" => s.last_update_success = v.trim().parse::<u64>().ok(),
                "last_update_attempt" => s.last_update_attempt = v.trim().parse::<u64>().ok(),
                "update_etag" if !v.trim().is_empty() => s.update_etag = Some(v.trim().to_owned()),
                "pinned" => {
                    if !v.is_empty() {
                        s.pinned.push(v.to_owned());
                    }
                }
                "tab" if !v.is_empty() => s.saved_tabs.push(v.to_owned()),
                _ => {} // Unknown future/old keys ignored safely.
            }
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_damaged_or_older_file() {
        let mut s = Settings {
            language: Language::Hindi,
            theme: Theme::Dark,
            sort: SortOrder { by: SortBy::Size, descending: true },
            global_hotkey: true,
            auto_check_updates: true,
            tailscale_peer_picker: true,
            last_update_success: Some(1_800_000_000),
            last_update_attempt: Some(1_800_000_123),
            update_etag: Some("\"abc123\"".into()),
            ..Settings::default()
        };
        s.pinned.push("/Projects".into());
        let decoded = Settings::decode(&s.encode());
        assert_eq!(decoded, s);

        // Damaged / old garbage falls back safely to defaults.
        let broken = Settings::decode("not=valid\ngarbage\x00line\nversion=abc\njournal_enabled=false\n");
        assert_eq!(broken.language, Language::English);
        assert!(!broken.journal_enabled);
        assert_eq!(broken.version, 1);
    }
}
