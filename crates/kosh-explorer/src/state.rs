//! Pure window state for Kosh Explorer (no GPUI dependency; easily unit-tested).

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Sender;
use std::time::Instant;

use kosh_core::batch_rename::{BatchRenameOptions, RenamePlanItem, RenameUndoBatch, plan_batch_rename};
use kosh_core::drives::{DriveEntry, format_bytes};
use kosh_core::fsys::{Entry, Kind, ReparseKind};
use kosh_core::names;
use kosh_core::ops::{Answer, Question};
use kosh_core::search::{SearchHit, SearchScope};
use kosh_core::settings::{Language, Settings, Theme};
use kosh_core::sort::{SortBy, SortOrder, sort_entries};
use kosh_core::tabs::{ViewMode, WorkspaceTabs};

use crate::preview::PreviewContent;
use crate::strings::{UiKey, t};
use ks_utility::journal::NoteKind;

/// Precomputed row ready for zero-allocation virtualized rendering.
#[derive(Debug, Clone)]
pub struct RowData {
    pub os_name: OsString,
    pub display_name: String,
    pub ext: Option<String>,
    pub kind: Kind,
    pub len: u64,
    pub modified: i64,
    pub hidden: bool,
    pub to_folder: bool,
    pub cloud_only: bool,
    pub readonly: bool,
    pub reparse: ReparseKind,
}

impl RowData {
    pub fn from_entry(e: Entry) -> Self {
        let display_name = names::display_name(&e.name);
        let ext = if e.kind == Kind::Folder || e.to_folder {
            None
        } else {
            names::real_extension(&e.name)
        };
        Self {
            os_name: e.name,
            display_name,
            ext,
            kind: e.kind,
            len: e.len,
            modified: e.modified,
            hidden: e.hidden,
            to_folder: e.to_folder,
            cloud_only: e.cloud_only,
            readonly: e.readonly,
            reparse: e.reparse,
        }
    }

    pub fn is_folder_like(&self) -> bool {
        self.kind == Kind::Folder || self.to_folder
    }

    /// Coarse kind label derived from real extension (never fooled by bidi overrides: F17).
    pub fn kind_key(&self) -> UiKey {
        use kosh_core::text::Key as CK;
        if self.kind == Kind::Folder {
            return UiKey::Core(CK::KindFolder);
        }
        if self.kind == Kind::Link && !self.to_folder {
            return UiKey::Link;
        }
        if self.to_folder {
            return UiKey::Core(CK::KindFolder);
        }
        match self.ext.as_deref() {
            Some("png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "svg" | "heic" | "tiff") => {
                UiKey::Core(CK::KindImages)
            }
            Some("mp4" | "mkv" | "mov" | "avi" | "webm" | "m4v") => UiKey::Core(CK::KindFilms),
            Some("mp3" | "flac" | "wav" | "aac" | "m4a" | "ogg" | "opus") => {
                UiKey::Core(CK::KindMusic)
            }
            Some("zip" | "tar" | "tar.gz" | "tgz" | "7z" | "rar" | "gz" | "xz" | "zst") => {
                UiKey::Core(CK::KindArchives)
            }
            Some(
                "pdf" | "doc" | "docx" | "txt" | "md" | "rtf" | "odt" | "xls" | "xlsx" | "csv"
                | "ppt" | "pptx",
            ) => UiKey::Core(CK::KindDocuments),
            _ => UiKey::Core(CK::KindFile),
        }
    }
}

/// Live data shown inside one explorer pane (left or right).
#[derive(Debug, Clone)]
pub struct PaneViewData {
    pub path: PathBuf,
    pub rows: Vec<RowData>,
    pub sort: SortOrder,
    pub selected: HashSet<usize>,
    pub cursor: usize,
    /// Map of folder name -> (counted bytes so far, still growing). Polish item #1.
    pub folder_sizes: HashMap<OsString, (u64, bool)>,
    /// True when folder sizes came instantaneously from `ks-file-index` `Dir.sums` (O(1)).
    pub indexed_sizes: bool,
    pub sizing_complete: bool,
    pub load_error: Option<String>,
    pub max_size: u64,
    pub total_size: u64,
}

impl Default for PaneViewData {
    fn default() -> Self {
        Self {
            path: PathBuf::new(),
            rows: Vec::new(),
            sort: SortOrder::default(),
            selected: HashSet::new(),
            cursor: 0,
            folder_sizes: HashMap::new(),
            indexed_sizes: false,
            sizing_complete: true,
            load_error: None,
            max_size: 1,
            total_size: 0,
        }
    }
}

impl PaneViewData {
    pub fn set_entries(&mut self, path: PathBuf, mut entries: Vec<Entry>, sort: SortOrder, show_hidden: bool) {
        if !show_hidden {
            entries.retain(|e| !e.hidden);
        }
        sort_entries(&mut entries, sort);
        self.path = path;
        self.sort = sort;
        self.rows = entries.into_iter().map(RowData::from_entry).collect();
        self.selected.clear();
        self.cursor = 0;
        self.folder_sizes.clear();
        self.indexed_sizes = false;
        self.sizing_complete = !self.rows.iter().any(|r| r.kind == Kind::Folder);
        self.load_error = None;
        self.recompute_totals();
    }

    /// Sorts rows while keeping `selected` and `cursor` attached to the same `OsString` filenames (A1).
    pub fn sort_preserving_selection(&mut self, order: SortOrder) {
        if self.rows.is_empty() {
            self.sort = order;
            return;
        }
        let selected_names: HashSet<OsString> = self
            .selected
            .iter()
            .filter_map(|&i| self.rows.get(i).map(|r| r.os_name.clone()))
            .collect();
        let cursor_name: Option<OsString> =
            self.rows.get(self.cursor).map(|r| r.os_name.clone());

        sort_row_data(&mut self.rows, order, &self.folder_sizes);
        self.sort = order;

        self.selected = self
            .rows
            .iter()
            .enumerate()
            .filter_map(|(i, r)| selected_names.contains(&r.os_name).then_some(i))
            .collect();
        self.cursor = cursor_name
            .and_then(|name| self.rows.iter().position(|r| r.os_name == name))
            .unwrap_or(0);
    }

    /// Applies O(1) recursive folder sizes from `ks-file-index` `Dir.sums` immediately (WizTree mode).
    pub fn apply_indexed_folder_sizes(&mut self, sums: Vec<(OsString, u64)>) {
        self.folder_sizes.clear();
        for (name, bytes) in sums {
            self.folder_sizes.insert(name, (bytes, false));
        }
        self.indexed_sizes = true;
        self.sizing_complete = true;
        if self.sort.by == SortBy::Size && !self.rows.is_empty() {
            self.sort_preserving_selection(self.sort);
        }
        self.recompute_totals();
    }

    pub fn effective_size(&self, row: &RowData) -> (u64, bool) {
        if row.kind == Kind::Folder {
            if let Some(&(bytes, growing)) = self.folder_sizes.get(&row.os_name) {
                (bytes, growing)
            } else {
                (0, !self.sizing_complete)
            }
        } else {
            (row.len, false)
        }
    }

    pub fn update_folder_size(&mut self, name: OsString, bytes: u64, growing: bool) {
        self.folder_sizes.insert(name, (bytes, growing));
        self.recompute_totals();
    }

    pub fn mark_sizing_done(&mut self) {
        for (_, growing) in self.folder_sizes.values_mut() {
            *growing = false;
        }
        self.sizing_complete = true;
        if self.sort.by == SortBy::Size && !self.rows.is_empty() {
            self.sort_preserving_selection(self.sort);
        }
        self.recompute_totals();
    }

    pub fn recompute_totals(&mut self) {
        let mut max_s = 0u64;
        let mut sum = 0u64;
        for r in &self.rows {
            let (sz, _) = if r.kind == Kind::Folder {
                self.folder_sizes.get(&r.os_name).copied().unwrap_or((0, true))
            } else {
                (r.len, false)
            };
            if sz > max_s {
                max_s = sz;
            }
            sum = sum.saturating_add(sz);
        }
        self.max_size = max_s.max(1);
        self.total_size = sum;
    }

    pub fn select_only(&mut self, index: usize) {
        self.selected.clear();
        if index < self.rows.len() {
            self.selected.insert(index);
            self.cursor = index;
        }
    }

    pub fn toggle_select(&mut self, index: usize) {
        if index >= self.rows.len() {
            return;
        }
        if !self.selected.remove(&index) {
            self.selected.insert(index);
        }
        self.cursor = index;
    }

    pub fn select_range_to(&mut self, index: usize) {
        if index >= self.rows.len() {
            return;
        }
        let (lo, hi) = if self.cursor <= index {
            (self.cursor, index)
        } else {
            (index, self.cursor)
        };
        for i in lo..=hi {
            self.selected.insert(i);
        }
        self.cursor = index;
    }

    pub fn move_cursor(&mut self, delta: isize) {
        if self.rows.is_empty() {
            self.cursor = 0;
            return;
        }
        let max_i = self.rows.len().saturating_sub(1) as isize;
        let next = (self.cursor as isize + delta).clamp(0, max_i) as usize;
        self.select_only(next);
    }

    pub fn jump_to_prefix(&mut self, prefix: &str) -> Option<usize> {
        let low = prefix.to_lowercase();
        let found = self
            .rows
            .iter()
            .position(|r| r.display_name.to_lowercase().starts_with(&low))?;
        self.select_only(found);
        Some(found)
    }

    pub fn selected_bytes(&self) -> u64 {
        self.selected
            .iter()
            .filter_map(|&i| self.rows.get(i))
            .map(|r| self.effective_size(r).0)
            .sum()
    }

    pub fn selected_paths(&self) -> Vec<PathBuf> {
        let mut idxs: Vec<_> = self.selected.iter().copied().collect();
        idxs.sort_unstable();
        idxs.into_iter()
            .filter_map(|i| self.rows.get(i).map(|r| self.path.join(&r.os_name)))
            .collect()
    }
}

/// Which KS Labs apps are installed on this computer (context menu shows entries only if installed).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InstalledKsApps {
    pub karya_code: bool,
    pub agni_forge: bool,
    pub jaiplayer: bool,
    pub potli_zip: bool,
}

impl InstalledKsApps {
    pub fn detect() -> Self {
        #[cfg(target_os = "macos")]
        {
            let has = |app: &str| Path::new("/Applications").join(app).exists();
            Self {
                karya_code: has("Karya Code.app"),
                agni_forge: has("Agni Forge.app"),
                jaiplayer: has("JaiPlayer.app"),
                potli_zip: has("Potli Zip.app"),
            }
        }
        #[cfg(windows)]
        {
            let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
            let has = |sub: &str| {
                local
                    .as_ref()
                    .is_some_and(|b| b.join("Programs").join(sub).exists())
            };
            Self {
                karya_code: has("Karya Code"),
                agni_forge: has("Agni Forge"),
                jaiplayer: has("JaiPlayer"),
                potli_zip: has("Potli Zip"),
            }
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        {
            Self::default()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpKind {
    Copy,
    Move,
    Delete,
}

/// Background operation state driving the floating progress pill (polish #2).
pub struct ActiveOp {
    pub kind: OpKind,
    pub item_count: u64,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub started_at: Instant,
    pub paused: Arc<AtomicBool>,
    pub cancel: Arc<AtomicBool>,
}

impl ActiveOp {
    pub fn is_paused(&self) -> bool {
        self.paused.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn fraction(&self) -> f32 {
        if self.bytes_total == 0 {
            0.0
        } else {
            (self.bytes_done as f32 / self.bytes_total as f32).clamp(0.0, 1.0)
        }
    }

    pub fn speed_text(&self) -> String {
        let secs = self.started_at.elapsed().as_secs_f64().max(0.1);
        let bps = (self.bytes_done as f64 / secs) as u64;
        format!("{}/s", format_bytes(bps))
    }

    pub fn title(&self, lang: Language) -> String {
        let tpl = match self.kind {
            OpKind::Copy => t(lang, UiKey::PillCopying),
            OpKind::Move => t(lang, UiKey::PillMoving),
            OpKind::Delete => t(lang, UiKey::PillDeleting),
        };
        tpl.replace("{count}", &self.item_count.to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardOp {
    Copy(Vec<PathBuf>),
    Cut(Vec<PathBuf>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptKind {
    NewFolder,
    Rename { source: PathBuf, original: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchField {
    Find,
    Replace,
    Prefix,
    Suffix,
    StartNumber,
}

impl BatchField {
    pub fn next(self) -> Self {
        match self {
            Self::Find => Self::Replace,
            Self::Replace => Self::Prefix,
            Self::Prefix => Self::Suffix,
            Self::Suffix => Self::StartNumber,
            Self::StartNumber => Self::Find,
        }
    }
}

pub enum ModalState {
    Prompt {
        kind: PromptKind,
        value: String,
    },
    BatchRename {
        sources: Vec<PathBuf>,
        existing_names: HashSet<OsString>,
        opts: BatchRenameOptions,
        start_text: String,
        active_field: BatchField,
        plan: Vec<RenamePlanItem>,
    },
    Question {
        question: Question,
        apply_all: bool,
        /// Safe-by-default selection: Cancel for permanent delete / read-only / cloud; KeepBoth for conflict.
        focused_action: ModalAction,
        responder: Option<Sender<Answer>>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModalAction {
    Cancel,
    KeepBoth,
    Replace,
    Skip,
    Confirm,
}

impl ModalState {
    pub fn batch_rename(sources: Vec<PathBuf>, existing_names: HashSet<OsString>) -> Self {
        let opts = BatchRenameOptions::default();
        let plan = plan_batch_rename(
            &sources,
            &opts,
            cfg!(windows),
            cfg!(any(target_os = "macos", windows)),
            Some(&existing_names),
        );
        Self::BatchRename {
            sources,
            existing_names,
            opts,
            start_text: "1".into(),
            active_field: BatchField::Find,
            plan,
        }
    }

    pub fn recompute_batch_plan(&mut self) {
        if let Self::BatchRename { sources, existing_names, opts, start_text, plan, .. } = self {
            opts.start_number = start_text.trim().parse::<u32>().unwrap_or(1);
            *plan = plan_batch_rename(
                sources,
                opts,
                cfg!(windows),
                cfg!(any(target_os = "macos", windows)),
                Some(existing_names),
            );
        }
    }
    pub fn from_question(question: Question, responder: Option<Sender<Answer>>) -> Self {
        let focused_action = match &question {
            Question::Conflict { .. } => ModalAction::KeepBoth,
            Question::ConfirmReadOnly { .. }
            | Question::ConfirmPermanentDelete { .. }
            | Question::ConfirmHydrate { .. } => ModalAction::Cancel,
        };
        Self::Question {
            question,
            apply_all: false,
            focused_action,
            responder,
        }
    }

    /// F14 guarantee: "Do the same for all others" is never allowed on read-only confirmations.
    pub fn allows_apply_all(&self) -> bool {
        matches!(self, Self::Question { question: Question::Conflict { .. }, .. })
    }
}

#[derive(Debug, Clone)]
pub struct ContextMenuState {
    pub path: PathBuf,
    pub name: String,
    pub is_folder: bool,
    pub ext: Option<String>,
    pub right_pane: bool,
}

#[derive(Debug, Clone)]
pub struct QuickAccessItem {
    pub label_key: UiKey,
    pub custom_label: Option<String>,
    pub path: PathBuf,
}

impl QuickAccessItem {
    pub fn label(&self, lang: Language) -> String {
        self.custom_label
            .clone()
            .unwrap_or_else(|| t(lang, self.label_key).to_owned())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchFilter {
    All,
    Folders,
    Films,
    Images,
    Music,
    Documents,
    Archives,
}

/// Complete non-GPUI state of a Kosh Explorer window.
pub struct ExplorerState {
    pub settings: Settings,
    pub tabs: WorkspaceTabs,
    pub left_data: PaneViewData,
    pub right_data: PaneViewData,
    pub drives: Vec<DriveEntry>,
    pub quick_access: Vec<QuickAccessItem>,
    pub ks_apps: InstalledKsApps,
    pub search_open: bool,
    pub search_query: String,
    pub search_scope: SearchScope,
    pub search_filter: SearchFilter,
    pub search_hits: Vec<SearchHit>,
    pub search_running: bool,
    pub quick_open: bool,
    pub quick_query: String,
    pub quick_hits: Vec<SearchHit>,
    pub quick_cursor: usize,
    pub preview_open: bool,
    pub preview: PreviewContent,
    pub undo_stack: Vec<RenameUndoBatch>,
    pub path_editing: bool,
    pub path_input: String,
    pub settings_open: bool,
    pub note_kind: NoteKind,
    pub note_text: String,
    pub note_input_focused: bool,
    pub note_status: Option<(UiKey, bool)>,
    pub context_menu: Option<ContextMenuState>,
    pub modal: Option<ModalState>,
    pub active_op: Option<ActiveOp>,
    pub clipboard: Option<ClipboardOp>,
    pub status_notice: Option<String>,
    pub type_buffer: String,
    pub type_at: Option<Instant>,
    /// Ancestor columns shown in `ViewMode::Columns` (`Ctrl+2`).
    pub column_levels: Vec<(PathBuf, Vec<RowData>)>,
}

impl ExplorerState {
    pub fn new(initial_dir: PathBuf, mut settings: Settings) -> Self {
        let mut tabs = WorkspaceTabs::new(initial_dir.clone());
        // Restore persisted tabs if their folders still exist.
        let saved: Vec<PathBuf> = settings
            .saved_tabs
            .iter()
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
            .collect();
        if !saved.is_empty() {
            tabs.left.tabs = saved
                .into_iter()
                .map(kosh_core::tabs::TabState::new)
                .collect();
            tabs.left.active = 0;
        }
        tabs.left.current_mut().view = settings.view;
        let quick_access = default_quick_access(&settings.pinned);
        settings.saved_tabs = tabs
            .left
            .tabs
            .iter()
            .map(|t| t.path.to_string_lossy().into_owned())
            .collect();

        Self {
            settings,
            tabs,
            left_data: PaneViewData::default(),
            right_data: PaneViewData::default(),
            drives: Vec::new(),
            quick_access,
            ks_apps: InstalledKsApps::detect(),
            search_open: false,
            search_query: String::new(),
            search_scope: SearchScope::ThisFolder,
            search_filter: SearchFilter::All,
            search_hits: Vec::new(),
            search_running: false,
            quick_open: false,
            quick_query: String::new(),
            quick_hits: Vec::new(),
            quick_cursor: 0,
            preview_open: false,
            preview: PreviewContent::Empty,
            undo_stack: Vec::new(),
            path_editing: false,
            path_input: initial_dir.to_string_lossy().into_owned(),
            settings_open: false,
            note_kind: NoteKind::Bug,
            note_text: String::new(),
            note_input_focused: false,
            note_status: None,
            context_menu: None,
            modal: None,
            active_op: None,
            clipboard: None,
            status_notice: None,
            type_buffer: String::new(),
            type_at: None,
            column_levels: Vec::new(),
        }
    }

    pub fn active_data(&self) -> &PaneViewData {
        if self.tabs.right_focused && self.tabs.right.is_some() {
            &self.right_data
        } else {
            &self.left_data
        }
    }

    pub fn active_data_mut(&mut self) -> &mut PaneViewData {
        if self.tabs.right_focused && self.tabs.right.is_some() {
            &mut self.right_data
        } else {
            &mut self.left_data
        }
    }

    pub fn pane_data(&self, right: bool) -> &PaneViewData {
        if right { &self.right_data } else { &self.left_data }
    }

    pub fn pane_data_mut(&mut self, right: bool) -> &mut PaneViewData {
        if right { &mut self.right_data } else { &mut self.left_data }
    }

    pub fn active_view(&self) -> ViewMode {
        self.tabs.active_pane().current().view
    }

    pub fn set_view(&mut self, mode: ViewMode) {
        self.tabs.active_pane_mut().current_mut().view = mode;
        self.settings.view = mode;
    }

    pub fn sync_saved_tabs(&mut self) {
        self.settings.saved_tabs = self
            .tabs
            .left
            .tabs
            .iter()
            .map(|t| t.path.to_string_lossy().into_owned())
            .collect();
    }

    pub fn toggle_sort(&mut self, by: SortBy) {
        let mut order = self.settings.sort;
        if order.by == by {
            order.descending = !order.descending;
        } else {
            order.by = by;
            order.descending = matches!(by, SortBy::Size | SortBy::Modified);
        }
        self.settings.sort = order;
        for data in [&mut self.left_data, &mut self.right_data] {
            data.sort_preserving_selection(order);
        }
    }

    pub fn filtered_search_hits(&self) -> Vec<&SearchHit> {
        self.search_hits
            .iter()
            .filter(|h| match self.search_filter {
                SearchFilter::All => true,
                SearchFilter::Folders => h.kind == Kind::Folder,
                other => {
                    if h.kind == Kind::Folder {
                        return false;
                    }
                    let ext = names::real_extension(&h.name);
                    matches!(
                        (other, ext.as_deref()),
                        (
                            SearchFilter::Films,
                            Some("mp4" | "mkv" | "mov" | "avi" | "webm" | "m4v")
                        ) | (
                            SearchFilter::Images,
                            Some(
                                "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "svg" | "heic"
                                    | "tiff"
                            )
                        ) | (
                            SearchFilter::Music,
                            Some("mp3" | "flac" | "wav" | "aac" | "m4a" | "ogg" | "opus")
                        ) | (
                            SearchFilter::Documents,
                            Some(
                                "pdf" | "doc" | "docx" | "txt" | "md" | "rtf" | "odt" | "xls"
                                    | "xlsx" | "csv" | "ppt" | "pptx"
                            )
                        ) | (
                            SearchFilter::Archives,
                            Some("zip" | "tar" | "tar.gz" | "tgz" | "7z" | "rar" | "gz" | "xz" | "zst")
                        )
                    )
                }
            })
            .collect()
    }

    pub fn type_jump_char(&mut self, ch: char) -> Option<usize> {
        let now = Instant::now();
        let reset = self
            .type_at
            .is_none_or(|prev| now.duration_since(prev).as_millis() > 900);
        if reset {
            self.type_buffer.clear();
        }
        self.type_at = Some(now);
        self.type_buffer.push(ch);
        let q = self.type_buffer.clone();
        self.active_data_mut().jump_to_prefix(&q)
    }

    /// Context menu labels for KS Labs apps (only entries for installed apps appear).
    pub fn ks_context_actions(&self, is_folder: bool, ext: Option<&str>) -> Vec<UiKey> {
        let mut out = Vec::new();
        if self.ks_apps.karya_code
            && (is_folder
                || matches!(
                    ext,
                    Some(
                        "rs" | "kt" | "kts" | "java" | "js" | "mjs" | "ts" | "tsx" | "jsx" | "py"
                            | "go" | "c" | "cc" | "cpp" | "h" | "hpp" | "m" | "mm" | "swift"
                            | "sh" | "ps1" | "toml" | "json" | "yaml" | "yml" | "xml" | "html"
                            | "css" | "md" | "txt"
                    )
                ))
        {
            out.push(UiKey::OpenInKarya);
        }
        if is_folder && self.ks_apps.agni_forge {
            out.push(UiKey::OpenInAgni);
        }
        if !is_folder
            && self.ks_apps.jaiplayer
            && matches!(
                ext,
                Some(
                    "mp4" | "mkv" | "mov" | "avi" | "webm" | "m4v" | "mp3" | "flac" | "wav"
                        | "aac" | "m4a" | "ogg" | "opus"
                )
            )
        {
            out.push(UiKey::PlayInJaiPlayer);
        }
        if self.ks_apps.potli_zip {
            if matches!(ext, Some("zip" | "tar" | "tar.gz" | "tgz" | "7z" | "rar")) {
                out.push(UiKey::ExtractPotliZip);
            } else {
                out.push(UiKey::PackPotliZip);
            }
        }
        out
    }

    /// Whether the right pane (or single pane) must reserve bottom scroll padding for the pill.
    pub fn needs_pill_bottom_padding(&self, right_pane: bool) -> bool {
        if self.active_op.is_none() {
            return false;
        }
        if self.tabs.right.is_some() {
            right_pane
        } else {
            true
        }
    }

    pub fn active_drive_free(&self) -> Option<(String, u64)> {
        let cur = &self.tabs.active_pane().current().path;
        self.drives
            .iter()
            .filter(|d| d.connected)
            .filter(|d| d.mount.as_ref().is_some_and(|m| cur.starts_with(m)))
            .max_by_key(|d| d.mount.as_ref().map_or(0, |m| m.as_os_str().len()))
            .map(|d| (d.label.clone(), d.free_bytes))
    }

    pub fn format_date(secs: i64) -> String {
        if secs <= 0 {
            return String::new();
        }
        // Simple UTC YYYY-MM-DD HH:MM without adding chrono/time crate.
        let days = secs.div_euclid(86_400);
        let rem = secs.rem_euclid(86_400);
        let (y, m, d) = civil_from_days(days);
        let hh = rem / 3600;
        let mm = (rem % 3600) / 60;
        format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}")
    }
}

fn sort_row_data(
    rows: &mut [RowData],
    order: SortOrder,
    folder_sizes: &HashMap<OsString, (u64, bool)>,
) {
    let size_of = |r: &RowData| {
        if r.kind == Kind::Folder {
            folder_sizes.get(&r.os_name).map_or(0, |(bytes, _)| *bytes)
        } else {
            r.len
        }
    };
    rows.sort_unstable_by(|a, b| match order.by {
        SortBy::Name => {
            let fg = b.is_folder_like().cmp(&a.is_folder_like());
            fg.then_with(|| {
                let ord = names::order_key(&a.os_name).cmp(&names::order_key(&b.os_name));
                if order.descending { ord.reverse() } else { ord }
            })
        }
        SortBy::Size => {
            let ord = size_of(a).cmp(&size_of(b));
            let ord = if order.descending { ord.reverse() } else { ord };
            ord.then_with(|| names::order_key(&a.os_name).cmp(&names::order_key(&b.os_name)))
        }
        SortBy::Kind => {
            let ord = a.ext.as_deref().unwrap_or("").cmp(b.ext.as_deref().unwrap_or(""));
            let ord = if order.descending { ord.reverse() } else { ord };
            ord.then_with(|| names::order_key(&a.os_name).cmp(&names::order_key(&b.os_name)))
        }
        SortBy::Modified => {
            let ord = a.modified.cmp(&b.modified);
            let ord = if order.descending { ord.reverse() } else { ord };
            ord.then_with(|| names::order_key(&a.os_name).cmp(&names::order_key(&b.os_name)))
        }
    });
}

/// Howard Hinnant civil-from-days algorithm (UTC, no external crate).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (y + i64::from(m <= 2), m as u32, d as u32)
}

fn default_quick_access(pinned: &[String]) -> Vec<QuickAccessItem> {
    let mut items = Vec::new();
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    if let Some(h) = home {
        items.push(QuickAccessItem {
            label_key: UiKey::Home,
            custom_label: None,
            path: h.clone(),
        });
        for (key, sub) in [
            (UiKey::Desktop, "Desktop"),
            (UiKey::Downloads, "Downloads"),
            (UiKey::Documents, "Documents"),
        ] {
            let p = h.join(sub);
            if p.is_dir() {
                items.push(QuickAccessItem {
                    label_key: key,
                    custom_label: None,
                    path: p,
                });
            }
        }
    }
    for p in pinned {
        let pb = PathBuf::from(p);
        let label = pb
            .file_name()
            .map(names::display_name)
            .unwrap_or_else(|| p.clone());
        items.push(QuickAccessItem {
            label_key: UiKey::Home,
            custom_label: Some(label),
            path: pb,
        });
    }
    items
}

pub fn tab_title(path: &Path) -> String {
    path.file_name()
        .map(names::display_name)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            let s = path.to_string_lossy().into_owned();
            if s.is_empty() { "/".into() } else { s }
        })
}

pub fn theme_label(lang: Language, theme: Theme) -> &'static str {
    use kosh_core::text::Key as CK;
    t(
        lang,
        UiKey::Core(match theme {
            Theme::Light => CK::ThemeLight,
            Theme::Dark => CK::ThemeDark,
            Theme::System => CK::ThemeSystem,
        }),
    )
}
