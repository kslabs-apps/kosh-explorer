//! Calm ledger GPUI window for Kosh Explorer (`69-kosh-explorer.md` §§1, 3, 5, 6, 8).
//!
//! - Virtualized list via `uniform_list` (draws `< 80` rows even for 100,000 files).
//! - Single vertical size rule + inline proportional bars + double-ruled sum footer.
//! - Polish #1: live growing folder sizes (`~…` / footer `…+`) without shifting the rule.
//! - Polish #2: bottom scroll padding in the right pane when the floating progress pill is visible.
//! - Polish #3: inline `This folder / Everywhere` scope toggle in search mode.

use std::collections::{HashSet, VecDeque};
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, AnyView, App, Context, Div, ElementId, FocusHandle, KeyBinding, KeyDownEvent,
    MouseButton, Role, Stateful, Window, actions, div, img, prelude::*, px, relative,
    uniform_list,
};
use kosh_core::batch_rename::{self, PlanIssue};
use kosh_core::crumbs;
use kosh_core::drives::{DriveEntry, format_bytes, format_size, format_sum};
use kosh_core::fsys::{Fs, Kind};
#[cfg(test)]
use kosh_core::fsys::Entry;
use kosh_core::ops::{self, Answer, Job, Question};
use kosh_core::search::{Finder, SearchHit, SearchQuery, SearchScope, WalkFinder};
use kosh_core::settings::{Language, Settings, Theme};
use kosh_core::sort::SortBy;
use kosh_core::tabs::ViewMode;
use kosh_core::text::Key as CoreKey;
use kosh_platform::{FileIndexFinder, Pace, RealFs};

/// Maximum directories visited during Quick-Open (`Cmd+P`) bounded live walk fallback.
const QUICK_WALK_MAX_DIRS: usize = 256;
/// Maximum results shown in Quick-Open (`Cmd+P`).
const QUICK_RESULT_LIMIT: usize = 40;

use crate::icons::{self, Icon, kind_icon_for};
use crate::ledger::{self, NoteKind};
use crate::preview::{self, PreviewContent};
use crate::state::{
    ActiveOp, BatchField, ClipboardOp, ContextMenuState, ExplorerState, ModalAction, ModalState,
    OpKind, PromptKind, SearchFilter, tab_title, theme_label,
};
use crate::strings::{UiKey, t, tc};
use crate::theme::{
    BODY_LINE, COMPACT_LINE, Colors, DATE_COL_PX, FOOTER_HEIGHT_PX, HEADER_HEIGHT_PX, KIND_COL_PX,
    PILL_SCROLL_PAD_PX, ROW_HEIGHT_PX, SIDEBAR_WIDTH_PX, SIZE_BAR_TRACK_PX,
    SIZE_BAR_TRACK_SPLIT_PX, SIZE_COL_PX, SUM_HEIGHT_PX, TABBAR_HEIGHT_PX, WAYBAR_HEIGHT_PX,
    ui_font,
};

actions!(
    kosh,
    [
        NewTab,
        CloseTab,
        NextTab,
        ToggleSplit,
        FocusOtherPane,
        CopyToOtherPane,
        SetListView,
        SetColumnView,
        EditPath,
        SearchHere,
        SearchEverywhere,
        GoBack,
        GoForward,
        GoUp,
        MoveUp,
        MoveDown,
        OpenSelected,
        RenameSelected,
        UndoBatchRename,
        DeleteSelected,
        DeletePermanent,
        OpenQuickJump,
        TogglePreview,
        ToggleSettings,
        DismissOverlay,
    ]
);

/// Platform primary modifier: `cmd-` on macOS, `ctrl-` on Windows/Linux.
macro_rules! main_key {
    ($key:literal) => {
        if cfg!(target_os = "macos") {
            concat!("cmd-", $key)
        } else {
            concat!("ctrl-", $key)
        }
    };
}

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        // Global window & overlay shortcuts.
        KeyBinding::new(main_key!("t"), NewTab, None),
        KeyBinding::new(main_key!("w"), CloseTab, None),
        KeyBinding::new("ctrl-tab", NextTab, None),
        KeyBinding::new("f3", ToggleSplit, None),
        KeyBinding::new("f6", FocusOtherPane, None),
        KeyBinding::new(main_key!("1"), SetListView, None),
        KeyBinding::new(main_key!("2"), SetColumnView, None),
        KeyBinding::new(main_key!("l"), EditPath, None),
        KeyBinding::new(main_key!("f"), SearchHere, None),
        KeyBinding::new(main_key!("shift-f"), SearchEverywhere, None),
        KeyBinding::new("alt-left", GoBack, None),
        KeyBinding::new("alt-right", GoForward, None),
        KeyBinding::new("alt-up", GoUp, None),
        KeyBinding::new(main_key!("p"), OpenQuickJump, None),
        KeyBinding::new(main_key!(","), ToggleSettings, None),
        KeyBinding::new("escape", DismissOverlay, None),
        // File-list shortcuts: strictly scoped to the `FileList` key context (A2).
        KeyBinding::new("f5", CopyToOtherPane, Some("FileList")),
        KeyBinding::new("backspace", GoUp, Some("FileList")),
        KeyBinding::new("up", MoveUp, Some("FileList")),
        KeyBinding::new("down", MoveDown, Some("FileList")),
        KeyBinding::new("enter", OpenSelected, Some("FileList")),
        KeyBinding::new("f2", RenameSelected, Some("FileList")),
        KeyBinding::new(main_key!("z"), UndoBatchRename, Some("FileList")),
        KeyBinding::new("space", TogglePreview, Some("FileList")),
        KeyBinding::new("delete", DeleteSelected, Some("FileList")),
        KeyBinding::new(main_key!("backspace"), DeleteSelected, Some("FileList")),
        KeyBinding::new("shift-delete", DeletePermanent, Some("FileList")),
        KeyBinding::new(main_key!("shift-backspace"), DeletePermanent, Some("FileList")),
    ]);
}

pub fn settings_dir_name(version: &str) -> String {
    if cfg!(feature = "dev") || crate::updates::is_dev_build(version) {
        "com.ks.koshexplorer.dev".to_owned()
    } else {
        "com.ks.koshexplorer".to_owned()
    }
}

/// The inline line under "Check for updates" and whether it is a warning (`None`: nothing yet).
pub(crate) fn update_status_line(l: Language, status: &crate::updates::Status) -> (Option<String>, bool) {
    use crate::updates::Status;
    match status {
        Status::Idle => (None, false),
        Status::DevBuild => (Some(t(l, UiKey::UpdateDevBuild).to_owned()), false),
        Status::Checking => (Some(t(l, UiKey::UpdateChecking).to_owned()), false),
        Status::UpToDate => (
            Some(t(l, UiKey::UpdateUpToDate).replace("{version}", crate::updates::VERSION)),
            false,
        ),
        Status::Available(f) => {
            (Some(t(l, UiKey::UpdateAvailable).replace("{version}", &f.version)), false)
        }
        Status::CouldNotCheck => (Some(t(l, UiKey::UpdateCouldNotCheck).to_owned()), true),
        Status::Downloading(f) => {
            (Some(t(l, UiKey::UpdateDownloading).replace("{version}", &f.version)), false)
        }
        Status::Installing => (Some(t(l, UiKey::UpdateInstalling).to_owned()), false),
        Status::InstallFailed(_) => (Some(t(l, UiKey::UpdateInstallFailed).to_owned()), true),
    }
}

pub fn settings_path() -> Option<PathBuf> {
    let base = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support"))
    } else {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share"))
    }?;
    Some(base.join(settings_dir_name(crate::updates::VERSION)).join("settings.cfg"))
}

pub struct KoshWindow {
    pub state: ExplorerState,
    pub focus: FocusHandle,
    pub settings_file: Option<PathBuf>,
    /// Tracks how many virtualized rows were drawn in the most recent render (tested < 80 for 100k rows).
    pub last_drawn_rows: Cell<usize>,
    left_size_cancel: Arc<AtomicBool>,
    right_size_cancel: Arc<AtomicBool>,
    search_cancel: Arc<AtomicBool>,
    quick_cancel: Arc<AtomicBool>,
    preview_cancel: Arc<AtomicBool>,
    left_load_gen: u64,
    right_load_gen: u64,
    search_gen: u64,
    quick_gen: u64,
    indexed_roots: HashSet<PathBuf>,
    finder: Option<Arc<FileIndexFinder>>,
    /// Skip real disk reads in synthetic unit/UI tests.
    skip_disk_io: bool,
    /// Inline status of the manual "Check for updates" action in Settings.
    pub(crate) update_status: crate::updates::Status,
}

impl KoshWindow {
    pub fn new(
        initial_dir: PathBuf,
        settings: Settings,
        settings_file: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_with_finder(initial_dir, settings, settings_file, None, window, cx)
    }

    pub fn new_with_finder(
        initial_dir: PathBuf,
        settings: Settings,
        settings_file: Option<PathBuf>,
        finder: Option<Arc<FileIndexFinder>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        let mut state = ExplorerState::new(initial_dir.clone(), settings);
        state.drives = list_drives();
        let mut this = Self {
            state,
            focus,
            settings_file,
            last_drawn_rows: Cell::new(0),
            left_size_cancel: Arc::new(AtomicBool::new(false)),
            right_size_cancel: Arc::new(AtomicBool::new(false)),
            search_cancel: Arc::new(AtomicBool::new(false)),
            quick_cancel: Arc::new(AtomicBool::new(false)),
            preview_cancel: Arc::new(AtomicBool::new(false)),
            left_load_gen: 0,
            right_load_gen: 0,
            search_gen: 0,
            quick_gen: 0,
            indexed_roots: HashSet::new(),
            finder,
            skip_disk_io: false,
            update_status: crate::updates::Status::Idle,
        };
        window.focus(&this.focus, cx);
        this.load_pane(false, initial_dir, cx);
        this
    }

    #[cfg(test)]
    pub(crate) fn new_synthetic(
        initial_dir: PathBuf,
        entries: Vec<Entry>,
        settings: Settings,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        let mut state = ExplorerState::new(initial_dir.clone(), settings);
        state
            .left_data
            .set_entries(initial_dir, entries, state.settings.sort, state.settings.show_hidden);
        Self {
            state,
            focus,
            settings_file: None,
            last_drawn_rows: Cell::new(0),
            left_size_cancel: Arc::new(AtomicBool::new(false)),
            right_size_cancel: Arc::new(AtomicBool::new(false)),
            search_cancel: Arc::new(AtomicBool::new(false)),
            quick_cancel: Arc::new(AtomicBool::new(false)),
            preview_cancel: Arc::new(AtomicBool::new(false)),
            left_load_gen: 0,
            right_load_gen: 0,
            search_gen: 0,
            quick_gen: 0,
            indexed_roots: HashSet::new(),
            finder: None,
            skip_disk_io: true,
            update_status: crate::updates::Status::Idle,
        }
    }

    fn save_settings(&mut self) {
        self.state.sync_saved_tabs();
        let Some(path) = &self.settings_file else { return };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(path, self.state.settings.encode());
    }

    /// Returns true whenever any text input or overlay is active (blocks file-list shortcuts: A2).
    pub fn has_text_input_or_overlay(&self) -> bool {
        self.state.search_open
            || self.state.path_editing
            || self.state.quick_open
            || self.state.modal.is_some()
            || self.state.settings_open
            || self.state.context_menu.is_some()
    }

    /// Writes one anonymized diagnostic [`ledger::EventCode`] to `fault-journal.jsonl` if enabled (A7).
    pub(crate) fn record_fault(&self, code: ledger::EventCode) {
        if !self.state.settings.journal_enabled {
            return;
        }
        let Some(app_data_dir) =
            ledger::app_data_dir_from_settings_file(self.settings_file.as_deref())
        else {
            return;
        };
        let _ = ledger::record_fault_event(
            &app_data_dir,
            true,
            code,
            ledger::now_unix_secs(),
        );
    }

    pub(crate) fn record_report_faults(&self, report: &ops::Report) {
        for item in &report.skipped {
            if let Some(code) = event_code_for_skip_reason(&item.reason) {
                self.record_fault(code);
            }
        }
        if report.skipped.is_empty() && report.space_missing.is_some() {
            self.record_fault(ledger::EventCode::OpDiskFull);
        }
        if report.skipped.is_empty() && report.drive_lost {
            self.record_fault(ledger::EventCode::OpDriveRemoved);
        }
    }

    pub(crate) fn finish_job_report(&mut self, report: ops::Report, cx: &mut Context<Self>) {
        self.state.active_op = None;
        self.record_report_faults(&report);
        let lang = self.state.settings.language;
        self.state.status_notice = Some(format_job_report_notice(lang, &report));
        self.reload_active(cx);
        if self.state.tabs.right.is_some() {
            let lp = self.state.tabs.left.current().path.clone();
            let rp = self.state.tabs.right.as_ref().map(|r| r.current().path.clone());
            self.load_pane(false, lp, cx);
            if let Some(rp) = rp {
                self.load_pane(true, rp, cx);
            }
        }
        cx.notify();
    }

    /// Handles a watcher event, recording `WatchOverflowRescan` and reloading on overflow (A7).
    pub fn handle_watch_event(
        &mut self,
        event: kosh_core::drives::WatchEvent,
        cx: &mut Context<Self>,
    ) {
        if matches!(event, kosh_core::drives::WatchEvent::Overflow(_)) {
            self.record_fault(ledger::EventCode::WatchOverflowRescan);
            self.reload_active(cx);
        }
    }

    fn sync_fault_journal_toggle(&self) {
        if self.skip_disk_io {
            return;
        }
        let Some(app_data_dir) =
            ledger::app_data_dir_from_settings_file(self.settings_file.as_deref())
        else {
            return;
        };
        let _ = ledger::sync_fault_journal_toggle(
            &app_data_dir,
            self.state.settings.journal_enabled,
            ledger::now_unix_secs(),
        );
    }

    pub(crate) fn submit_user_note(&mut self, cx: &mut Context<Self>) {
        if self.state.note_text.trim().is_empty() {
            return;
        }
        let Some(app_data_dir) =
            ledger::app_data_dir_from_settings_file(self.settings_file.as_deref())
        else {
            self.state.note_status = Some((UiKey::SettingsNoteError, true));
            cx.notify();
            return;
        };
        match ledger::save_user_note(
            &app_data_dir,
            self.state.note_kind,
            crate::updates::VERSION,
            ledger::SETTINGS_SCREEN_ID,
            &self.state.note_text,
            ledger::now_unix_secs(),
        ) {
            Ok(_) => {
                self.state.note_text.clear();
                self.state.note_input_focused = false;
                self.state.note_status = Some((UiKey::SettingsNoteSaved, false));
            }
            Err(_) => {
                self.state.note_status = Some((UiKey::SettingsNoteError, true));
            }
        }
        cx.notify();
    }

    /// Settings > "Check for updates": asks `updates.json` and GitHub releases in the background
    /// and shows the answer inline. Source and DEV builds never check production releases.
    pub(crate) fn check_for_updates(&mut self, cx: &mut Context<Self>) {
        use crate::updates::{self, Memory, Status};
        if self.update_status.is_busy() {
            return;
        }
        self.update_status = Status::on_manual_check(updates::VERSION);
        cx.notify();
        if self.update_status != Status::Checking || self.skip_disk_io {
            return;
        }
        let memory = Memory::from_settings(&self.state.settings, updates::VERSION);
        cx.spawn(async move |this, cx| {
            let learned = cx
                .background_executor()
                .spawn(async move { updates::check_now(&memory, std::time::SystemTime::now()) })
                .await;
            let _ = this.update(cx, |this, cx| {
                let mut memory = Memory::from_settings(&this.state.settings, updates::VERSION);
                memory.learn(learned.clone());
                memory.store(&mut this.state.settings);
                this.save_settings();
                this.update_status = Status::after(&learned);
                cx.notify();
            });
        })
        .detach();
    }

    /// Settings > "Download and install": downloads, verifies the suite signature and SHA-256,
    /// installs, then quits so the new version can start.
    pub(crate) fn install_update(&mut self, cx: &mut Context<Self>) {
        use crate::updates::{self, Status};
        let (Status::Available(found) | Status::InstallFailed(found)) = self.update_status.clone() else {
            return;
        };
        let Some(dir) = self
            .settings_file
            .as_ref()
            .and_then(|p| p.parent())
            .map(|d| d.join("updates"))
        else {
            self.update_status = Status::InstallFailed(found);
            cx.notify();
            return;
        };
        self.update_status = Status::Downloading(found.clone());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let wanted = found.clone();
            let result = cx
                .background_executor()
                .spawn(async move { updates::download_and_install(&wanted, &dir) })
                .await;
            let quit_after = match result {
                Ok(handed) => Some(handed.quit_after),
                Err(_) => None,
            };
            let _ = this.update(cx, |this, cx| {
                this.update_status = match quit_after {
                    Some(_) => Status::Installing,
                    None => Status::InstallFailed(found),
                };
                cx.notify();
            });
            if let Some(wait) = quit_after {
                cx.background_executor().timer(wait).await;
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
    }

    /// Starts an async pane load generation and cancels any previous walk for that pane (C2).
    pub fn begin_pane_load(&mut self, right: bool) -> (u64, Arc<AtomicBool>) {
        let req_gen = if right {
            self.right_load_gen = self.right_load_gen.wrapping_add(1);
            self.right_load_gen
        } else {
            self.left_load_gen = self.left_load_gen.wrapping_add(1);
            self.left_load_gen
        };
        let prev_cancel = if right {
            std::mem::replace(&mut self.right_size_cancel, Arc::new(AtomicBool::new(false)))
        } else {
            std::mem::replace(&mut self.left_size_cancel, Arc::new(AtomicBool::new(false)))
        };
        prev_cancel.store(true, Ordering::Relaxed);
        let cancel = if right {
            self.right_size_cancel.clone()
        } else {
            self.left_size_cancel.clone()
        };
        (req_gen, cancel)
    }

    pub fn is_pane_load_current(&self, right: bool, req_gen: u64) -> bool {
        if right {
            self.right_load_gen == req_gen
        } else {
            self.left_load_gen == req_gen
        }
    }

    /// Applies a finished folder listing only if `req_gen` is still the active load for that pane (C2).
    #[allow(clippy::too_many_arguments)]
    pub fn finish_pane_load(
        &mut self,
        right: bool,
        req_gen: u64,
        path: PathBuf,
        listed: std::io::Result<Vec<kosh_core::fsys::Entry>>,
        indexed_sums: Option<Vec<(std::ffi::OsString, u64)>>,
        sort: kosh_core::sort::SortOrder,
        show_hidden: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.is_pane_load_current(right, req_gen) {
            return false;
        }
        let data = self.state.pane_data_mut(right);
        match listed {
            Ok(entries) => {
                data.set_entries(path.clone(), entries, sort, show_hidden);
                if let Some(sums) = indexed_sums {
                    data.apply_indexed_folder_sizes(sums);
                }
            }
            Err(e) => {
                if let Some(code) = event_code_for_io_error(&e) {
                    self.record_fault(code);
                }
                let data = self.state.pane_data_mut(right);
                data.path = path.clone();
                data.rows.clear();
                data.load_error = Some(e.to_string());
            }
        }
        if self.state.active_view() == ViewMode::Columns && !right {
            self.refresh_columns_sync();
        }
        if self.state.preview_open {
            self.refresh_preview(cx);
        }
        cx.notify();
        true
    }

    /// Applies a background folder-size update only if `req_gen` is still current for that pane (C2).
    pub fn apply_folder_size_if_current(
        &mut self,
        right: bool,
        req_gen: u64,
        name: std::ffi::OsString,
        bytes: u64,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.is_pane_load_current(right, req_gen) {
            return false;
        }
        self.state
            .pane_data_mut(right)
            .update_folder_size(name, bytes, false);
        cx.notify();
        true
    }

    /// Marks folder sizing done only if `req_gen` is still current for that pane (C2).
    pub fn mark_pane_sizing_done_if_current(
        &mut self,
        right: bool,
        req_gen: u64,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.is_pane_load_current(right, req_gen) {
            return false;
        }
        self.state.pane_data_mut(right).mark_sizing_done();
        cx.notify();
        true
    }

    /// Starts an async search generation and cancels any previous search task (C2).
    pub fn begin_search(&mut self) -> (u64, Arc<AtomicBool>) {
        self.search_gen = self.search_gen.wrapping_add(1);
        let prev = std::mem::replace(&mut self.search_cancel, Arc::new(AtomicBool::new(false)));
        prev.store(true, Ordering::Relaxed);
        (self.search_gen, self.search_cancel.clone())
    }

    /// Applies search hits only if `req_gen` is still the latest active search request (C2).
    pub fn finish_search(
        &mut self,
        req_gen: u64,
        hits: Vec<SearchHit>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.search_gen != req_gen {
            return false;
        }
        self.state.search_hits = hits;
        self.state.search_running = false;
        cx.notify();
        true
    }

    /// Starts an async Quick-Open (`Cmd+P`) generation and cancels any previous task (C2).
    pub fn begin_quick_search(&mut self) -> (u64, Arc<AtomicBool>) {
        self.quick_gen = self.quick_gen.wrapping_add(1);
        let prev = std::mem::replace(&mut self.quick_cancel, Arc::new(AtomicBool::new(false)));
        prev.store(true, Ordering::Relaxed);
        (self.quick_gen, self.quick_cancel.clone())
    }

    /// Applies Quick-Open hits only if `req_gen` is still the latest active request (C2).
    pub fn finish_quick_search(
        &mut self,
        req_gen: u64,
        hits: Vec<SearchHit>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.quick_gen != req_gen {
            return false;
        }
        self.state.quick_hits = hits;
        self.state.quick_cursor = 0;
        cx.notify();
        true
    }

    /// Registers and politely scans `root` in the background, deduplicated per root (C1).
    fn schedule_index_root(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        if self.skip_disk_io {
            return;
        }
        let Some(finder) = self.finder.clone() else {
            return;
        };
        if self.indexed_roots.iter().any(|existing| root.starts_with(existing)) {
            return;
        }
        self.indexed_roots.insert(root.clone());
        cx.background_executor()
            .spawn(async move {
                if finder.is_scanned(&root) {
                    return;
                }
                let _ = finder.ensure_root_scanned(&root, Pace::Quiet);
            })
            .detach();
    }

    fn load_pane(&mut self, right: bool, path: PathBuf, cx: &mut Context<Self>) {
        let (req_gen, size_cancel) = self.begin_pane_load(right);
        if self.skip_disk_io {
            self.state.pane_data_mut(right).path = path;
            cx.notify();
            return;
        }
        self.schedule_index_root(path.clone(), cx);
        let sort = self.state.settings.sort;
        let show_hidden = self.state.settings.show_hidden;
        let target = path.clone();
        let finder = self.finder.clone();

        cx.spawn(async move |this, cx| {
            let (listed, indexed_sums) = cx
                .background_executor()
                .spawn(async move {
                    let listed = RealFs.list(&target);
                    // Instant O(1) WizTree recursive folder sizes from `ks-file-index` `Dir.sums`.
                    let sums = finder.as_ref().and_then(|f| f.folder_children_sizes(&target));
                    (listed, sums)
                })
                .await;
            if size_cancel.load(Ordering::Relaxed) {
                return;
            }
            let has_indexed_sums = indexed_sums.is_some();
            let folders: Vec<(std::ffi::OsString, PathBuf)> = if has_indexed_sums {
                Vec::new()
            } else {
                match &listed {
                    Ok(entries) => entries
                        .iter()
                        .filter(|e| e.kind == Kind::Folder && !e.cloud_only)
                        .map(|e| (e.name.clone(), path.join(&e.name)))
                        .collect(),
                    Err(_) => Vec::new(),
                }
            };
            let applied = this
                .update(cx, |this, cx| {
                    this.finish_pane_load(right, req_gen, path, listed, indexed_sums, sort, show_hidden, cx)
                })
                .unwrap_or(false);
            if !applied {
                return;
            }

            // Background growing folder sizes fallback (unindexed roots only): never follows links or cloud placeholders (F7, F16).
            if !folders.is_empty() {
                for (name, fpath) in folders {
                    if size_cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    let cancel_inner = size_cancel.clone();
                    let bytes = cx
                        .background_executor()
                        .spawn(async move { count_folder_bytes(&fpath, &cancel_inner) })
                        .await;
                    if size_cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    let keep = this
                        .update(cx, |this, cx| {
                            this.apply_folder_size_if_current(right, req_gen, name, bytes, cx)
                        })
                        .unwrap_or(false);
                    if !keep {
                        return;
                    }
                }
                let _ = this.update(cx, |this, cx| {
                    this.mark_pane_sizing_done_if_current(right, req_gen, cx);
                });
            }
        })
        .detach();
    }

    fn refresh_columns_sync(&mut self) {
        let cur = self.state.tabs.active_pane().current().path.clone();
        let mut chain = Vec::new();
        let mut p = Some(cur.as_path());
        while let Some(dir) = p {
            chain.push(dir.to_path_buf());
            p = dir.parent();
        }
        chain.reverse();
        let keep = chain.len().saturating_sub(3);
        let levels: Vec<_> = chain[keep..]
            .iter()
            .filter_map(|dir| {
                let mut entries = RealFs.list(dir).ok()?;
                if !self.state.settings.show_hidden {
                    entries.retain(|e| !e.hidden);
                }
                kosh_core::sort::sort_entries(&mut entries, self.state.settings.sort);
                let rows = entries
                    .into_iter()
                    .map(crate::state::RowData::from_entry)
                    .collect();
                Some((dir.clone(), rows))
            })
            .collect();
        self.state.column_levels = levels;
    }

    pub fn navigate_active(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.state.search_open = false;
        self.state.path_editing = false;
        self.state.context_menu = None;
        self.state.path_input = path.to_string_lossy().into_owned();
        let right = self.state.tabs.right_focused && self.state.tabs.right.is_some();
        self.state.tabs.active_pane_mut().current_mut().navigate(path.clone());
        self.save_settings();
        self.load_pane(right, path, cx);
    }

    fn reload_active(&mut self, cx: &mut Context<Self>) {
        let right = self.state.tabs.right_focused && self.state.tabs.right.is_some();
        let path = self.state.tabs.active_pane().current().path.clone();
        self.load_pane(right, path, cx);
    }

    fn run_search(&mut self, cx: &mut Context<Self>) {
        let raw = self.state.search_query.trim().to_owned();
        let (req_gen, cancel) = self.begin_search();
        if raw.is_empty() {
            self.state.search_hits.clear();
            self.state.search_running = false;
            cx.notify();
            return;
        }
        let scope = self.state.search_scope;
        let query = SearchQuery::parse(&raw, scope);
        let root = match scope {
            SearchScope::ThisFolder => self.state.tabs.active_pane().current().path.clone(),
            SearchScope::Everywhere => std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(PathBuf::from)
                .unwrap_or_else(|| self.state.tabs.active_pane().current().path.clone()),
        };
        let finder = self.finder.clone();
        let show_hidden = self.state.settings.show_hidden;
        let mut query = query;
        query.show_hidden = show_hidden;
        self.state.search_running = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let cancel_bg = cancel.clone();
            let hits = cx
                .background_executor()
                .spawn(async move {
                    if let Some(idx) = finder {
                        idx.search(&query, &root, 500, &cancel_bg)
                    } else {
                        let walker = WalkFinder { fs: &RealFs };
                        walker.search(&query, &root, 500, &cancel_bg)
                    }
                })
                .await;
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let _ = this.update(cx, |this, cx| {
                this.finish_search(req_gen, hits, cx);
            });
        })
        .detach();
    }

    pub fn run_quick_search(&mut self, cx: &mut Context<Self>) {
        let raw = self.state.quick_query.trim().to_owned();
        let (req_gen, cancel) = self.begin_quick_search();
        self.state.quick_cursor = 0;

        if self.skip_disk_io || raw.is_empty() || self.finder.is_none() {
            // Instant local filter over current folder rows when synthetic, empty query, or unindexed.
            let q = raw.to_lowercase();
            let dir = self.state.active_data().path.clone();
            let mut hits: Vec<SearchHit> = self
                .state
                .active_data()
                .rows
                .iter()
                .filter(|r| q.is_empty() || r.display_name.to_lowercase().contains(&q))
                .take(QUICK_RESULT_LIMIT)
                .map(|r| SearchHit {
                    name: r.os_name.clone(),
                    place: dir.clone(),
                    kind: r.kind,
                    len: r.len,
                    modified: r.modified,
                    connected: true,
                    cloud_only: r.cloud_only,
                })
                .collect();
            if self.skip_disk_io || raw.is_empty() || hits.len() >= QUICK_RESULT_LIMIT {
                self.state.quick_hits = hits;
                cx.notify();
                return;
            }
            // When unindexed and a query is typed, also run a bounded live walk in the background.
            let active_dir = dir;
            let show_hidden = self.state.settings.show_hidden;
            self.state.quick_hits = std::mem::take(&mut hits);
            cx.notify();
            cx.spawn(async move |this, cx| {
                let cancel_bg = cancel.clone();
                let walked = cx
                    .background_executor()
                    .spawn(async move {
                        bounded_quick_walk(
                            &RealFs,
                            &active_dir,
                            &raw,
                            show_hidden,
                            QUICK_RESULT_LIMIT,
                            QUICK_WALK_MAX_DIRS,
                            &cancel_bg,
                        )
                    })
                    .await;
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                let _ = this.update(cx, |this, cx| {
                    this.finish_quick_search(req_gen, walked, cx);
                });
            })
            .detach();
            return;
        }

        let active_dir = self.state.active_data().path.clone();
        self.schedule_index_root(active_dir.clone(), cx);
        let finder = self.finder.clone();
        let show_hidden = self.state.settings.show_hidden;
        cx.spawn(async move |this, cx| {
            let cancel_bg = cancel.clone();
            let hits = cx
                .background_executor()
                .spawn(async move {
                    let Some(f) = finder else {
                        return Vec::new();
                    };
                    let mut indexed = f.search_quick(&raw, show_hidden, QUICK_RESULT_LIMIT, &cancel_bg);
                    if !cancel_bg.load(Ordering::Relaxed)
                        && indexed.len() < QUICK_RESULT_LIMIT
                        && !f.is_scanned(&active_dir)
                    {
                        // Index scan is still in progress or not yet ready: fall back to a bounded live walk.
                        let walked = bounded_quick_walk(
                            &RealFs,
                            &active_dir,
                            &raw,
                            show_hidden,
                            QUICK_RESULT_LIMIT,
                            QUICK_WALK_MAX_DIRS,
                            &cancel_bg,
                        );
                        merge_quick_hits(&mut indexed, walked, QUICK_RESULT_LIMIT);
                    }
                    indexed
                })
                .await;
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let _ = this.update(cx, |this, cx| {
                this.finish_quick_search(req_gen, hits, cx);
            });
        })
        .detach();
    }

    fn refresh_preview(&mut self, cx: &mut Context<Self>) {
        if !self.state.preview_open {
            return;
        }
        let prev = std::mem::replace(&mut self.preview_cancel, Arc::new(AtomicBool::new(false)));
        prev.store(true, Ordering::Relaxed);
        let target = {
            let d = self.state.active_data();
            d.rows.get(d.cursor).map(|r| {
                let (bytes, _) = d.effective_size(r);
                (d.path.join(&r.os_name), r.kind, r.cloud_only, bytes)
            })
        };
        let Some((path, kind, cloud_only, bytes)) = target else {
            self.state.preview = PreviewContent::Empty;
            cx.notify();
            return;
        };
        if self.skip_disk_io {
            let name = path
                .file_name()
                .map(kosh_core::names::display_name)
                .unwrap_or_default();
            self.state.preview = if cloud_only {
                PreviewContent::CloudOnly { bytes }
            } else if kind == Kind::Folder {
                PreviewContent::Folder {
                    path,
                    name,
                    bytes,
                    items: None,
                }
            } else {
                PreviewContent::Binary { path, name, bytes }
            };
            cx.notify();
            return;
        }
        let cancel = self.preview_cancel.clone();
        let cancel_bg = cancel.clone();
        let finder = self.finder.clone();
        cx.spawn(async move |this, cx| {
            let content = cx
                .background_executor()
                .spawn(async move {
                    if cancel_bg.load(Ordering::Relaxed) {
                        return PreviewContent::Empty;
                    }
                    let (final_bytes, folder_items) = if kind == Kind::Folder {
                        if let Some((b, files, folders)) =
                            finder.as_ref().and_then(|f| f.folder_size(&path))
                        {
                            (b, Some(files.saturating_add(folders)))
                        } else {
                            (bytes, None)
                        }
                    } else {
                        (bytes, None)
                    };
                    preview::load_preview(&path, kind, cloud_only, final_bytes, folder_items)
                })
                .await;
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let _ = this.update(cx, |this, cx| {
                this.state.preview = content;
                cx.notify();
            });
        })
        .detach();
    }

    fn start_job(&mut self, kind: OpKind, job: Job, item_count: u64, bytes_total: u64, cx: &mut Context<Self>) {
        if self.state.active_op.is_some() {
            return;
        }
        let paused = Arc::new(AtomicBool::new(false));
        let cancel = Arc::new(AtomicBool::new(false));
        self.state.active_op = Some(ActiveOp {
            kind,
            item_count,
            bytes_done: 0,
            bytes_total,
            started_at: Instant::now(),
            paused: paused.clone(),
            cancel: cancel.clone(),
        });
        cx.notify();

        let (prog_tx, prog_rx) = mpsc::channel::<u64>();
        let (q_tx, q_rx) = mpsc::channel::<(Question, mpsc::Sender<Answer>)>();
        let (done_tx, done_rx) = mpsc::channel::<ops::Report>();

        std::thread::spawn(move || {
            let mut decide = |q: Question| {
                let (ans_tx, ans_rx) = mpsc::channel();
                if q_tx.send((q, ans_tx)).is_err() {
                    return Answer::Cancel;
                }
                ans_rx.recv().unwrap_or(Answer::Cancel)
            };
            let mut progress = |info: &ops::ProgressInfo| {
                while paused.load(Ordering::Relaxed) && !cancel.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(60));
                }
                let _ = prog_tx.send(info.bytes_done);
                !cancel.load(Ordering::Relaxed)
            };
            let report = ops::run(&RealFs, job, &cancel, &mut decide, &mut progress);
            let _ = done_tx.send(report);
        });

        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(80))
                    .await;
                let keep = this.update(cx, |this, cx| {
                    while let Ok(bytes) = prog_rx.try_recv() {
                        if let Some(op) = &mut this.state.active_op {
                            op.bytes_done = bytes;
                        }
                    }
                    if this.state.modal.is_none()
                        && let Ok((q, resp)) = q_rx.try_recv()
                    {
                        this.state.modal = Some(ModalState::from_question(q, Some(resp)));
                    }
                    if let Ok(report) = done_rx.try_recv() {
                        this.finish_job_report(report, cx);
                        return false;
                    }
                    cx.notify();
                    true
                });
                if !matches!(keep, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    fn answer_modal(&mut self, action: ModalAction, cx: &mut Context<Self>) {
        let Some(modal) = self.state.modal.take() else { return };
        match modal {
            ModalState::Question { apply_all, responder, .. } => {
                let ans = match action {
                    ModalAction::Replace => Answer::Replace { apply_all },
                    ModalAction::KeepBoth => Answer::KeepBoth { apply_all },
                    ModalAction::Skip => Answer::Skip { apply_all },
                    ModalAction::Confirm => Answer::Confirm,
                    ModalAction::Cancel => Answer::Cancel,
                };
                if let Some(tx) = responder {
                    let _ = tx.send(ans);
                }
            }
            ModalState::BatchRename { ref plan, .. } => {
                if action == ModalAction::Confirm {
                    if plan.iter().any(|p| p.issue.is_some()) {
                        self.state.status_notice =
                            Some(t(self.state.settings.language, UiKey::BatchRenameInvalid).into());
                        self.state.modal = Some(modal);
                        cx.notify();
                        return;
                    }
                    let lang = self.state.settings.language;
                    match batch_rename::execute_batch_rename(&RealFs, plan) {
                        Ok(undo_batch) => {
                            let count = undo_batch.pairs.len();
                            if count == 0 {
                                self.state.status_notice =
                                    Some(t(lang, UiKey::BatchRenameNothing).into());
                            } else {
                                self.state.undo_stack.push(undo_batch);
                                self.state.status_notice = Some(
                                    t(lang, UiKey::OperationDone)
                                        .replace("{count}", &count.to_string()),
                                );
                            }
                            self.reload_active(cx);
                        }
                        Err(e) => {
                            if let Some(code) = event_code_for_io_error(&e) {
                                self.record_fault(code);
                            }
                            self.state.status_notice = Some(e.to_string());
                        }
                    }
                }
            }
            ModalState::Prompt { kind, value } => {
                if action == ModalAction::Confirm && !value.trim().is_empty() {
                    let win_rules = cfg!(windows);
                    match kind {
                        PromptKind::NewFolder => {
                            let parent = self.state.tabs.active_pane().current().path.clone();
                            self.start_job(
                                OpKind::Copy,
                                Job::CreateFolder {
                                    parent,
                                    name: value,
                                    windows_rules: win_rules,
                                },
                                1,
                                0,
                                cx,
                            );
                        }
                        PromptKind::Rename { source, .. } => {
                            self.start_job(
                                OpKind::Move,
                                Job::Rename {
                                    source,
                                    new_name: value,
                                    windows_rules: win_rules,
                                },
                                1,
                                0,
                                cx,
                            );
                        }
                    }
                }
            }
        }
        cx.notify();
    }

    fn handle_key_down(&mut self, ev: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(modal) = &mut self.state.modal {
            match modal {
                ModalState::Prompt { value, .. } => {
                    let ks = &ev.keystroke;
                    if ks.key == "backspace" && !ks.modifiers.control && !ks.modifiers.platform {
                        value.pop();
                        cx.notify();
                    } else if ks.key == "enter" {
                        self.answer_modal(ModalAction::Confirm, cx);
                    } else if ks.key == "escape" {
                        self.answer_modal(ModalAction::Cancel, cx);
                    } else if let Some(s) = &ks.key_char
                        && !ks.modifiers.control
                        && !ks.modifiers.platform
                    {
                        value.push_str(s);
                        cx.notify();
                    }
                }
                ModalState::BatchRename { opts, start_text, active_field, .. } => {
                    let ks = &ev.keystroke;
                    if ks.key == "tab" {
                        *active_field = active_field.next();
                        cx.notify();
                        return;
                    }
                    if ks.key == "enter" {
                        self.answer_modal(ModalAction::Confirm, cx);
                        return;
                    }
                    if ks.key == "escape" {
                        self.answer_modal(ModalAction::Cancel, cx);
                        return;
                    }
                    let buf = match active_field {
                        BatchField::Find => &mut opts.find,
                        BatchField::Replace => &mut opts.replace,
                        BatchField::Prefix => &mut opts.prefix,
                        BatchField::Suffix => &mut opts.suffix,
                        BatchField::StartNumber => start_text,
                    };
                    if ks.key == "backspace" && !ks.modifiers.control && !ks.modifiers.platform {
                        buf.pop();
                        modal.recompute_batch_plan();
                        cx.notify();
                    } else if let Some(s) = &ks.key_char
                        && !ks.modifiers.control
                        && !ks.modifiers.platform
                        && s != "\n"
                        && s != "\r"
                        && (*active_field != BatchField::StartNumber
                            || s.chars().all(|ch| ch.is_ascii_digit()))
                    {
                        buf.push_str(s);
                        modal.recompute_batch_plan();
                        cx.notify();
                    }
                }
                ModalState::Question { .. } => {}
            }
            return;
        }
        if self.state.settings_open && self.state.note_input_focused {
            let ks = &ev.keystroke;
            if ks.key == "backspace" && !ks.modifiers.control && !ks.modifiers.platform {
                self.state.note_text.pop();
                self.state.note_status = None;
                cx.notify();
            } else if ks.key == "enter" {
                self.submit_user_note(cx);
            } else if ks.key == "escape" {
                self.state.note_input_focused = false;
                cx.notify();
            } else if let Some(s) = &ks.key_char
                && !ks.modifiers.control
                && !ks.modifiers.platform
                && s != "\n"
                && s != "\r"
            {
                self.state.note_text.push_str(s);
                self.state.note_status = None;
                cx.notify();
            }
            return;
        }
        if self.state.quick_open {
            let ks = &ev.keystroke;
            if ks.key == "backspace" && !ks.modifiers.control && !ks.modifiers.platform {
                self.state.quick_query.pop();
                self.run_quick_search(cx);
            } else if ks.key == "down" {
                if !self.state.quick_hits.is_empty() {
                    self.state.quick_cursor =
                        (self.state.quick_cursor + 1).min(self.state.quick_hits.len() - 1);
                    cx.notify();
                }
            } else if ks.key == "up" {
                self.state.quick_cursor = self.state.quick_cursor.saturating_sub(1);
                cx.notify();
            } else if ks.key == "enter" {
                if let Some(hit) = self.state.quick_hits.get(self.state.quick_cursor).cloned() {
                    let target = hit.path();
                    self.begin_quick_search();
                    self.state.quick_open = false;
                    self.state.quick_query.clear();
                    if hit.kind == Kind::Folder {
                        self.navigate_active(target, cx);
                    } else {
                        open_with_os(&target);
                        cx.notify();
                    }
                }
            } else if ks.key == "escape" {
                self.begin_quick_search();
                self.state.quick_open = false;
                self.state.quick_query.clear();
                cx.notify();
            } else if let Some(s) = &ks.key_char
                && !ks.modifiers.control
                && !ks.modifiers.platform
                && s != "\n"
                && s != "\r"
            {
                self.state.quick_query.push_str(s);
                self.run_quick_search(cx);
            }
            return;
        }
        if self.state.path_editing {
            let ks = &ev.keystroke;
            if ks.key == "backspace" && !ks.modifiers.control && !ks.modifiers.platform {
                self.state.path_input.pop();
                cx.notify();
            } else if ks.key == "enter" {
                let target = PathBuf::from(self.state.path_input.trim());
                self.state.path_editing = false;
                if target.is_dir() {
                    self.navigate_active(target, cx);
                } else {
                    self.state.status_notice =
                        Some(t(self.state.settings.language, UiKey::ErrorOpenFolder).into());
                    cx.notify();
                }
            } else if let Some(s) = &ks.key_char
                && !ks.modifiers.control
                && !ks.modifiers.platform
            {
                self.state.path_input.push_str(s);
                cx.notify();
            }
            return;
        }
        if self.state.search_open {
            let ks = &ev.keystroke;
            if ks.key == "backspace" && !ks.modifiers.control && !ks.modifiers.platform {
                self.state.search_query.pop();
                self.run_search(cx);
            } else if let Some(s) = &ks.key_char
                && !ks.modifiers.control
                && !ks.modifiers.platform
                && s != "\n"
                && s != "\r"
            {
                self.state.search_query.push_str(s);
                self.run_search(cx);
            }
            return;
        }
        // Type-to-jump inside list mode (section 3, item 7).
        let ks = &ev.keystroke;
        if !ks.modifiers.control
            && !ks.modifiers.platform
            && !ks.modifiers.alt
            && let Some(ch) = ks.key_char.as_deref().and_then(|s| s.chars().next())
            && !ch.is_control()
        {
            self.state.type_jump_char(ch);
            cx.notify();
        }
    }

    // ---- Action handlers ----

    fn on_new_tab(&mut self, _: &NewTab, _: &mut Window, cx: &mut Context<Self>) {
        let cur = self.state.tabs.active_pane().current().path.clone();
        self.state.tabs.active_pane_mut().new_tab(cur.clone());
        self.save_settings();
        let right = self.state.tabs.right_focused && self.state.tabs.right.is_some();
        self.load_pane(right, cur, cx);
    }

    fn on_close_tab(&mut self, _: &CloseTab, _: &mut Window, cx: &mut Context<Self>) {
        let idx = self.state.tabs.active_pane().active;
        if self.state.tabs.active_pane_mut().close_tab(idx) {
            self.save_settings();
            self.reload_active(cx);
        }
    }

    fn on_next_tab(&mut self, _: &NextTab, _: &mut Window, cx: &mut Context<Self>) {
        self.state.tabs.active_pane_mut().next_tab();
        self.reload_active(cx);
    }

    fn on_toggle_split(&mut self, _: &ToggleSplit, _: &mut Window, cx: &mut Context<Self>) {
        self.state.tabs.toggle_split();
        if let Some(r) = &self.state.tabs.right {
            let p = r.current().path.clone();
            self.load_pane(true, p, cx);
        }
        cx.notify();
    }

    fn on_focus_other(&mut self, _: &FocusOtherPane, _: &mut Window, cx: &mut Context<Self>) {
        self.state.tabs.focus_other_pane();
        cx.notify();
    }

    fn on_copy_to_other(&mut self, _: &CopyToOtherPane, _: &mut Window, cx: &mut Context<Self>) {
        if self.has_text_input_or_overlay() {
            return;
        }
        let Some(dest) = self.state.tabs.other_pane_path().cloned() else { return };
        let sources = self.state.active_data().selected_paths();
        if sources.is_empty() {
            return;
        }
        let bytes = self.state.active_data().selected_bytes();
        let count = sources.len() as u64;
        self.start_job(
            OpKind::Copy,
            Job::Copy {
                sources,
                dest_dir: dest,
                windows_rules: cfg!(windows),
            },
            count,
            bytes,
            cx,
        );
    }

    fn on_set_list(&mut self, _: &SetListView, _: &mut Window, cx: &mut Context<Self>) {
        self.state.set_view(ViewMode::List);
        self.save_settings();
        cx.notify();
    }

    fn on_set_columns(&mut self, _: &SetColumnView, _: &mut Window, cx: &mut Context<Self>) {
        self.state.set_view(ViewMode::Columns);
        self.save_settings();
        if !self.skip_disk_io {
            self.refresh_columns_sync();
        }
        cx.notify();
    }

    fn on_edit_path(&mut self, _: &EditPath, _: &mut Window, cx: &mut Context<Self>) {
        self.state.search_open = false;
        self.state.path_editing = true;
        self.state.path_input = self
            .state
            .tabs
            .active_pane()
            .current()
            .path
            .to_string_lossy()
            .into_owned();
        cx.notify();
    }

    fn on_search_here(&mut self, _: &SearchHere, _: &mut Window, cx: &mut Context<Self>) {
        self.state.path_editing = false;
        self.state.search_open = true;
        self.state.search_scope = SearchScope::ThisFolder;
        self.run_search(cx);
    }

    fn on_search_everywhere(&mut self, _: &SearchEverywhere, _: &mut Window, cx: &mut Context<Self>) {
        self.state.path_editing = false;
        self.state.search_open = true;
        self.state.search_scope = SearchScope::Everywhere;
        self.run_search(cx);
    }

    fn on_go_back(&mut self, _: &GoBack, _: &mut Window, cx: &mut Context<Self>) {
        if self.state.tabs.active_pane_mut().current_mut().go_back() {
            self.reload_active(cx);
        }
    }

    fn on_go_forward(&mut self, _: &GoForward, _: &mut Window, cx: &mut Context<Self>) {
        if self.state.tabs.active_pane_mut().current_mut().go_forward() {
            self.reload_active(cx);
        }
    }

    fn on_go_up(&mut self, _: &GoUp, _: &mut Window, cx: &mut Context<Self>) {
        if self.has_text_input_or_overlay() {
            return;
        }
        if self.state.tabs.active_pane_mut().current_mut().go_up() {
            self.reload_active(cx);
        }
    }

    fn on_move_up(&mut self, _: &MoveUp, _: &mut Window, cx: &mut Context<Self>) {
        if self.has_text_input_or_overlay() {
            return;
        }
        self.state.active_data_mut().move_cursor(-1);
        if self.state.preview_open {
            self.refresh_preview(cx);
        } else {
            cx.notify();
        }
    }

    fn on_move_down(&mut self, _: &MoveDown, _: &mut Window, cx: &mut Context<Self>) {
        if self.has_text_input_or_overlay() {
            return;
        }
        self.state.active_data_mut().move_cursor(1);
        if self.state.preview_open {
            self.refresh_preview(cx);
        } else {
            cx.notify();
        }
    }

    fn on_open_selected(&mut self, _: &OpenSelected, _: &mut Window, cx: &mut Context<Self>) {
        if self.has_text_input_or_overlay() {
            return;
        }
        let target = {
            let d = self.state.active_data();
            d.rows
                .get(d.cursor)
                .map(|r| (d.path.join(&r.os_name), r.is_folder_like()))
        };
        if let Some((path, is_folder)) = target {
            if is_folder {
                self.navigate_active(path, cx);
            } else {
                open_with_os(&path);
            }
        }
    }

    fn on_rename(&mut self, _: &RenameSelected, _: &mut Window, cx: &mut Context<Self>) {
        if self.has_text_input_or_overlay() {
            return;
        }
        let selected_paths = self.state.active_data().selected_paths();
        if selected_paths.len() > 1 {
            let existing: HashSet<std::ffi::OsString> = self
                .state
                .active_data()
                .rows
                .iter()
                .map(|r| r.os_name.clone())
                .collect();
            self.state.modal = Some(ModalState::batch_rename(selected_paths, existing));
            cx.notify();
            return;
        }
        let target = {
            let d = self.state.active_data();
            d.rows
                .get(d.cursor)
                .map(|r| (d.path.join(&r.os_name), r.display_name.clone()))
        };
        if let Some((source, name)) = target {
            self.state.modal = Some(ModalState::Prompt {
                kind: PromptKind::Rename {
                    source,
                    original: name.clone(),
                },
                value: name,
            });
            cx.notify();
        }
    }

    fn on_undo_batch_rename(&mut self, _: &UndoBatchRename, _: &mut Window, cx: &mut Context<Self>) {
        if self.has_text_input_or_overlay() {
            return;
        }
        let Some(batch) = self.state.undo_stack.pop() else { return };
        let lang = self.state.settings.language;
        match batch_rename::undo_batch_rename(&RealFs, &batch) {
            Ok(count) => {
                self.state.status_notice = Some(
                    t(lang, UiKey::BatchRenameUndoDone).replace("{count}", &count.to_string()),
                );
                self.reload_active(cx);
            }
            Err(e) => {
                if let Some(code) = event_code_for_io_error(&e) {
                    self.record_fault(code);
                }
                self.state.status_notice = Some(e.to_string());
                cx.notify();
            }
        }
    }

    fn on_open_quick_jump(&mut self, _: &OpenQuickJump, _: &mut Window, cx: &mut Context<Self>) {
        self.state.context_menu = None;
        self.state.path_editing = false;
        self.state.quick_open = !self.state.quick_open;
        if self.state.quick_open {
            self.state.quick_query.clear();
            self.run_quick_search(cx);
        } else {
            cx.notify();
        }
    }

    fn on_toggle_preview(&mut self, _: &TogglePreview, _: &mut Window, cx: &mut Context<Self>) {
        if self.has_text_input_or_overlay() {
            return;
        }
        self.state.preview_open = !self.state.preview_open;
        if self.state.preview_open {
            self.refresh_preview(cx);
        } else {
            self.state.preview = PreviewContent::Empty;
            cx.notify();
        }
    }

    fn on_delete(&mut self, _: &DeleteSelected, _: &mut Window, cx: &mut Context<Self>) {
        if self.has_text_input_or_overlay() {
            return;
        }
        let sources = self.state.active_data().selected_paths();
        if sources.is_empty() {
            return;
        }
        let count = sources.len() as u64;
        self.start_job(
            OpKind::Delete,
            Job::Delete {
                sources,
                permanent: false,
            },
            count,
            0,
            cx,
        );
    }

    fn on_delete_permanent(&mut self, _: &DeletePermanent, _: &mut Window, cx: &mut Context<Self>) {
        if self.has_text_input_or_overlay() {
            return;
        }
        let sources = self.state.active_data().selected_paths();
        if sources.is_empty() {
            return;
        }
        let count = sources.len() as u64;
        self.start_job(
            OpKind::Delete,
            Job::Delete {
                sources,
                permanent: true,
            },
            count,
            0,
            cx,
        );
    }

    fn on_toggle_settings(&mut self, _: &ToggleSettings, _: &mut Window, cx: &mut Context<Self>) {
        self.state.settings_open = !self.state.settings_open;
        if !self.state.settings_open {
            self.state.note_input_focused = false;
        }
        cx.notify();
    }

    fn on_dismiss(&mut self, _: &DismissOverlay, _: &mut Window, cx: &mut Context<Self>) {
        if self.state.context_menu.take().is_some() {
            cx.notify();
        } else if self.state.quick_open {
            self.begin_quick_search();
            self.state.quick_open = false;
            self.state.quick_query.clear();
            cx.notify();
        } else if self.state.modal.is_some() {
            self.answer_modal(ModalAction::Cancel, cx);
        } else if self.state.settings_open {
            if self.state.note_input_focused {
                self.state.note_input_focused = false;
            } else {
                self.state.settings_open = false;
            }
            cx.notify();
        } else if self.state.path_editing {
            self.state.path_editing = false;
            cx.notify();
        } else if self.state.search_open {
            self.begin_search();
            self.state.search_open = false;
            self.state.search_query.clear();
            self.state.search_hits.clear();
            self.state.search_running = false;
            cx.notify();
        } else if self.state.preview_open {
            self.state.preview_open = false;
            self.state.preview = PreviewContent::Empty;
            cx.notify();
        }
    }

    // ---- Rendering ----

    fn render_tab_bar(&self, l: Language, c: Colors, cx: &mut Context<Self>) -> Stateful<Div> {
        let pane = self.state.tabs.active_pane();
        let active = pane.active;
        let tabs = pane.tabs.iter().enumerate().map(|(i, tab)| {
            let title = tab_title(&tab.path);
            let is_on = i == active;
            let p_clone = tab.path.clone();
            div()
                .id(ElementId::Name(format!("tab-{i}").into()))
                .role(Role::Tab)
                .aria_label(title.clone())
                .h_full()
                .min_w(px(140.))
                .max_w(px(220.))
                .px_3()
                .flex()
                .items_center()
                .gap_2()
                .border_r_1()
                .border_color(c.hairline)
                .bg(if is_on { c.bg } else { c.raised })
                .text_color(if is_on { c.text } else { c.subtle })
                .when(is_on, |d| d.font_weight(gpui::FontWeight::MEDIUM))
                .cursor_pointer()
                .child(div().flex_1().min_w_0().truncate().child(title))
                .child(
                    div()
                        .id(ElementId::Name(format!("tab-close-{i}").into()))
                        .role(Role::Button)
                        .aria_label(t(l, UiKey::Core(CoreKey::CloseTab)))
                        .p(px(2.))
                        .rounded(px(4.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .hover(|s| s.bg(c.raised))
                        .focus_visible(|s| s.border_2().border_color(c.accent))
                        .cursor_pointer()
                        .child(icons::icon(Icon::X, 12., c.muted))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if this.state.tabs.active_pane_mut().close_tab(i) {
                                this.save_settings();
                                this.reload_active(cx);
                            }
                            cx.stop_propagation();
                        })),
                )
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(move |this, _, _, cx| {
                        if this.state.tabs.active_pane_mut().close_tab(i) {
                            this.save_settings();
                            this.reload_active(cx);
                        }
                        cx.stop_propagation();
                    }),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.state.tabs.active_pane_mut().active = i;
                    let right = this.state.tabs.right_focused && this.state.tabs.right.is_some();
                    this.load_pane(right, p_clone.clone(), cx);
                }))
        });

        div()
            .id("tab-bar")
            .role(Role::TabList)
            .aria_label(t(l, UiKey::Core(CoreKey::AppName)))
            .flex_none()
            .h(px(TABBAR_HEIGHT_PX))
            .flex()
            .items_stretch()
            .bg(c.raised)
            .border_b_1()
            .border_color(c.hairline)
            .children(tabs)
            .child(
                icon_btn("tab-new", Icon::Plus, t(l, UiKey::Core(CoreKey::NewTab)), false, c)
                    .on_click(
                        cx.listener(|this, _, window, cx| this.on_new_tab(&NewTab, window, cx)),
                    ),
            )
            .child(div().flex_1())
            .child(
                icon_btn(
                    "quick-open-btn",
                    Icon::Palette,
                    t(l, UiKey::QuickOpen),
                    self.state.quick_open,
                    c,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.on_open_quick_jump(&OpenQuickJump, window, cx)
                })),
            )
            .child(
                icon_btn(
                    "settings-btn",
                    Icon::Menu,
                    t(l, UiKey::Core(CoreKey::Settings)),
                    self.state.settings_open,
                    c,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.on_toggle_settings(&ToggleSettings, window, cx)
                })),
            )
    }

    fn render_way_bar(&self, l: Language, c: Colors, cx: &mut Context<Self>) -> Div {
        let tab = self.state.tabs.active_pane().current();
        let view = tab.view;
        let split = self.state.tabs.right.is_some();
        let folder_name = tab_title(&tab.path);

        let center: AnyElement = if self.state.path_editing {
            div()
                .id("path-input")
                .role(Role::TextInput)
                .aria_label(t(l, UiKey::EditPathPrompt))
                .flex_1()
                .h(px(32.))
                .px_3()
                .rounded(px(8.))
                .border_2()
                .border_color(c.accent)
                .bg(c.surface)
                .flex()
                .items_center()
                .text_color(c.text)
                .child(self.state.path_input.clone())
                .into_any_element()
        } else if self.state.search_open {
            let scope = self.state.search_scope;
            // Polish #3: visible inline "This folder / Everywhere" toggle in search mode.
            div()
                .flex_1()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .id("search-scope-toggle")
                        .role(Role::Group)
                        .aria_label(t(l, UiKey::Core(CoreKey::SearchPlaceholder)))
                        .flex()
                        .items_center()
                        .p(px(2.))
                        .rounded(px(8.))
                        .border_1()
                        .border_color(c.border)
                        .bg(c.surface)
                        .child(scope_pill(
                            "scope-this-folder",
                            tc(l, CoreKey::ScopeThisFolder),
                            scope == SearchScope::ThisFolder,
                            c,
                            cx.listener(|this, _, _, cx| {
                                this.state.search_scope = SearchScope::ThisFolder;
                                this.run_search(cx);
                            }),
                        ))
                        .child(scope_pill(
                            "scope-everywhere",
                            tc(l, CoreKey::ScopeEverywhere),
                            scope == SearchScope::Everywhere,
                            c,
                            cx.listener(|this, _, _, cx| {
                                this.state.search_scope = SearchScope::Everywhere;
                                this.run_search(cx);
                            }),
                        )),
                )
                .into_any_element()
        } else {
            let raw = tab.path.to_string_lossy().into_owned();
            let list = crumbs::parse(&raw);
            let last = list.len().saturating_sub(1);
            let mut row = div()
                .id("breadcrumbs")
                .role(Role::Group)
                .aria_label(raw)
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap_1()
                .overflow_hidden();
            for (i, cr) in list.into_iter().enumerate() {
                let target = PathBuf::from(&cr.path);
                let is_last = i == last;
                if i > 0 {
                    row = row.child(icons::icon(Icon::ChevronRight, 12., c.muted));
                }
                row = row.child(
                    div()
                        .id(ElementId::Name(format!("crumb-{i}").into()))
                        .role(Role::Button)
                        .aria_label(cr.label.clone())
                        .px_2()
                        .py_1()
                        .rounded(px(6.))
                        .text_color(if is_last { c.text } else { c.subtle })
                        .when(is_last, |d| d.font_weight(gpui::FontWeight::MEDIUM))
                        .hover(|s| s.bg(c.raised))
                        .cursor_pointer()
                        .child(cr.label)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.navigate_active(target.clone(), cx);
                        })),
                );
            }
            row.on_click(cx.listener(|this, _, window, cx| {
                this.on_edit_path(&EditPath, window, cx)
            }))
            .into_any_element()
        };

        let search_box = div()
            .id("search-box")
            .role(Role::Search)
            .aria_label(t(l, UiKey::SearchHint).replace("{folder}", &folder_name))
            .h(px(32.))
            .w(px(if self.state.search_open { 340. } else { 240. }))
            .px_3()
            .rounded(px(8.))
            .bg(c.surface)
            .when(self.state.search_open, |d| d.border_2().border_color(c.accent))
            .when(!self.state.search_open, |d| d.border_1().border_color(c.border))
            .flex()
            .items_center()
            .gap_2()
            .cursor_pointer()
            .focus_visible(|s| s.border_2().border_color(c.accent))
            .child(icons::icon(Icon::Search, 14., c.muted))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(if self.state.search_query.is_empty() {
                        c.muted
                    } else {
                        c.text
                    })
                    .child(if self.state.search_query.is_empty() {
                        t(l, UiKey::SearchHint).replace("{folder}", &folder_name)
                    } else {
                        self.state.search_query.clone()
                    }),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(c.muted)
                    .child(if self.state.search_open {
                        "Esc"
                    } else if cfg!(target_os = "macos") {
                        "⌘F"
                    } else {
                        "Ctrl+F"
                    }),
            )
            .on_click(cx.listener(|this, _, window, cx| {
                this.on_search_here(&SearchHere, window, cx)
            }));

        div()
            .flex_none()
            .h(px(WAYBAR_HEIGHT_PX))
            .px_3()
            .border_b_1()
            .border_color(c.hairline)
            .flex()
            .items_center()
            .gap_1()
            .child(
                icon_btn("nav-back", Icon::Back, t(l, UiKey::Back), false, c).on_click(
                    cx.listener(|this, _, window, cx| this.on_go_back(&GoBack, window, cx)),
                ),
            )
            .child(
                icon_btn("nav-fwd", Icon::Forward, t(l, UiKey::Forward), false, c).on_click(
                    cx.listener(|this, _, window, cx| this.on_go_forward(&GoForward, window, cx)),
                ),
            )
            .child(
                icon_btn("nav-up", Icon::Up, t(l, UiKey::Up), false, c).on_click(
                    cx.listener(|this, _, window, cx| this.on_go_up(&GoUp, window, cx)),
                ),
            )
            .child(center)
            .child(
                icon_btn(
                    "view-list",
                    Icon::ListView,
                    t(l, UiKey::ListView),
                    view == ViewMode::List,
                    c,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.on_set_list(&SetListView, window, cx)
                })),
            )
            .child(
                icon_btn(
                    "view-cols",
                    Icon::ColumnsView,
                    t(l, UiKey::ColumnView),
                    view == ViewMode::Columns,
                    c,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.on_set_columns(&SetColumnView, window, cx)
                })),
            )
            .child(
                icon_btn("view-split", Icon::Split, tc(l, CoreKey::SplitPane), split, c).on_click(
                    cx.listener(|this, _, window, cx| {
                        this.on_toggle_split(&ToggleSplit, window, cx)
                    }),
                ),
            )
            .child(
                icon_btn(
                    "view-preview",
                    Icon::Eye,
                    t(l, UiKey::Preview),
                    self.state.preview_open,
                    c,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.on_toggle_preview(&TogglePreview, window, cx)
                })),
            )
            .child(div().pl_2().child(search_box))
    }

    fn render_sidebar(&self, l: Language, c: Colors, cx: &mut Context<Self>) -> Stateful<Div> {
        let cur = &self.state.tabs.active_pane().current().path;
        let quick = self.state.quick_access.iter().enumerate().map(|(i, item)| {
            let label = item.label(l);
            let on = &item.path == cur;
            let target = item.path.clone();
            div()
                .id(ElementId::Name(format!("qa-{i}").into()))
                .role(Role::Button)
                .aria_label(label.clone())
                .h(px(32.))
                .px_2()
                .rounded(px(6.))
                .flex()
                .items_center()
                .gap_2()
                .when(on, |d| d.bg(c.sel).text_color(c.text))
                .when(!on, |d| d.text_color(c.subtle).hover(|s| s.bg(c.raised)))
                .focus_visible(|s| s.border_2().border_color(c.accent))
                .cursor_pointer()
                .child(icons::icon(Icon::Folder, 14., if on { c.accent } else { c.muted }))
                .child(div().flex_1().min_w_0().truncate().child(label))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.navigate_active(target.clone(), cx);
                }))
        });

        let drives = self.state.drives.iter().enumerate().map(|(i, d)| {
            let free_str = if d.connected {
                t(l, UiKey::FreeSpace).replace("{free}", &format_bytes(d.free_bytes))
            } else {
                tc(l, CoreKey::NotConnected).to_owned()
            };
            let used_pct = if d.connected && d.total_bytes > 0 {
                ((d.total_bytes.saturating_sub(d.free_bytes)) as f32 / d.total_bytes as f32)
                    .clamp(0.0, 1.0)
            } else {
                0.0
            };
            let mount = d.mount.clone();
            div()
                .id(ElementId::Name(format!("drive-{i}").into()))
                .role(Role::Button)
                .aria_label(format!("{}. {free_str}", d.label))
                .px_2()
                .py_1()
                .rounded(px(6.))
                .flex()
                .flex_col()
                .gap_1()
                .text_color(if d.connected { c.text } else { c.subtle })
                .when(d.connected, |el| {
                    el.cursor_pointer()
                        .hover(|s| s.bg(c.raised))
                        .focus_visible(|s| s.border_2().border_color(c.accent))
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(icons::icon(Icon::Drive, 14., if d.connected { c.subtle } else { c.muted }))
                        .child(div().flex_1().min_w_0().truncate().text_size(px(13.)).child(d.label.clone())),
                )
                .child(div().text_size(px(12.)).text_color(c.subtle).child(free_str))
                .child(if d.connected {
                    div()
                        .h(px(4.))
                        .w_full()
                        .rounded(px(2.))
                        .bg(c.bar_track)
                        .child(div().h_full().w(relative(used_pct)).rounded(px(2.)).bg(c.subtle))
                } else {
                    // Dashed bar for remembered disconnected drives.
                    div()
                        .h(px(5.))
                        .w_full()
                        .rounded(px(2.))
                        .border_1()
                        .border_color(c.border)
                })
                .when_some(mount.filter(|_| d.connected), |el, m| {
                    el.on_click(cx.listener(move |this, _, _, cx| {
                        this.navigate_active(m.clone(), cx);
                    }))
                })
        });

        div()
            .id("sidebar")
            .role(Role::Navigation)
            .aria_label(tc(l, CoreKey::QuickAccess))
            .flex_none()
            .w(px(SIDEBAR_WIDTH_PX))
            .h_full()
            .border_r_1()
            .border_color(c.hairline)
            .p_3()
            .flex()
            .flex_col()
            .gap_5()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .px_2()
                            .text_size(px(12.))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(c.muted)
                            .child(tc(l, CoreKey::QuickAccess)),
                    )
                    .children(quick),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .px_2()
                            .text_size(px(12.))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(c.muted)
                            .child(tc(l, CoreKey::Drives)),
                    )
                    .children(drives),
            )
    }

    fn render_list_pane(
        &self,
        right: bool,
        split: bool,
        l: Language,
        c: Colors,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let data = self.state.pane_data(right);
        let active = (self.state.tabs.right_focused && self.state.tabs.right.is_some()) == right;
        let bar_track_w = if split {
            SIZE_BAR_TRACK_SPLIT_PX
        } else {
            SIZE_BAR_TRACK_PX
        };
        let row_count = data.rows.len();
        let max_size = data.max_size.max(1);
        let pad_for_pill = self.state.needs_pill_bottom_padding(right);
        // Reserve 3 virtualized rows (96 px) at the bottom when the floating pill overlaps.
        let list_count = if pad_for_pill && row_count > 0 {
            row_count + 3
        } else {
            row_count
        };

        let sort = data.sort;
        let arrow = |by: SortBy| {
            if sort.by == by {
                if sort.descending { " ↓" } else { " ↑" }
            } else {
                ""
            }
        };

        let header = div()
            .flex_none()
            .h(px(HEADER_HEIGHT_PX))
            .px_4()
            .border_b_1()
            .border_color(c.hairline)
            .flex()
            .items_center()
            .text_size(px(12.))
            .text_color(c.subtle)
            .child(
                div()
                    .id(ElementId::Name(format!("col-name-{right}").into()))
                    .role(Role::Button)
                    .aria_label(tc(l, CoreKey::ColName))
                    .flex_1()
                    .min_w_0()
                    .cursor_pointer()
                    .when(sort.by == SortBy::Name, |d| d.text_color(c.text))
                    .child(format!("{}{}", tc(l, CoreKey::ColName), arrow(SortBy::Name)))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.state.toggle_sort(SortBy::Name);
                        this.save_settings();
                        cx.notify();
                    })),
            )
            // Vertical ledger rule continues through header.
            .child(
                div()
                    .flex_none()
                    .w(px(bar_track_w))
                    .h_full()
                    .border_r_1()
                    .border_color(c.border),
            )
            .child(
                div()
                    .id(ElementId::Name(format!("col-size-{right}").into()))
                    .role(Role::Button)
                    .aria_label(tc(l, CoreKey::ColSize))
                    .flex_none()
                    .w(px(SIZE_COL_PX))
                    .pr_2()
                    .flex()
                    .justify_end()
                    .cursor_pointer()
                    .when(sort.by == SortBy::Size, |d| d.text_color(c.text))
                    .child(format!("{}{}", tc(l, CoreKey::ColSize), arrow(SortBy::Size)))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.state.toggle_sort(SortBy::Size);
                        this.save_settings();
                        cx.notify();
                    })),
            )
            .when(!split, |d| {
                d.child(
                    div()
                        .id(ElementId::Name(format!("col-kind-{right}").into()))
                        .role(Role::Button)
                        .aria_label(tc(l, CoreKey::ColKind))
                        .flex_none()
                        .w(px(KIND_COL_PX))
                        .pl_3()
                        .cursor_pointer()
                        .when(sort.by == SortBy::Kind, |d| d.text_color(c.text))
                        .child(format!("{}{}", tc(l, CoreKey::ColKind), arrow(SortBy::Kind)))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.state.toggle_sort(SortBy::Kind);
                            this.save_settings();
                            cx.notify();
                        })),
                )
            })
            .child(
                div()
                    .id(ElementId::Name(format!("col-date-{right}").into()))
                    .role(Role::Button)
                    .aria_label(tc(l, CoreKey::ColDate))
                    .flex_none()
                    .w(px(DATE_COL_PX))
                    .pl_3()
                    .cursor_pointer()
                    .when(sort.by == SortBy::Modified, |d| d.text_color(c.text))
                    .child(format!("{}{}", tc(l, CoreKey::ColDate), arrow(SortBy::Modified)))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.state.toggle_sort(SortBy::Modified);
                        this.save_settings();
                        cx.notify();
                    })),
            );

        let pane_list_id = if right { "list-right" } else { "list-left" };
        let list_body: AnyElement = if let Some(err) = &data.load_error {
            div()
                .flex_1()
                .p_6()
                .text_color(c.warning)
                .child(format!("{} {err}", t(l, UiKey::ErrorOpenFolder)))
                .into_any_element()
        } else if row_count == 0 {
            div()
                .flex_1()
                .flex()
                .px_4()
                .child(
                    div()
                        .flex_1()
                        .pt_6()
                        .text_color(c.muted)
                        .child(t(l, UiKey::EmptyFolder)),
                )
                .child(
                    div()
                        .w(px(bar_track_w))
                        .h_full()
                        .border_r_1()
                        .border_color(c.border),
                )
                .child(div().w(px(SIZE_COL_PX + DATE_COL_PX + if split { 0. } else { KIND_COL_PX })))
                .into_any_element()
        } else {
            uniform_list(
                pane_list_id,
                list_count,
                cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                    let data = this.state.pane_data(right);
                    let mut out = Vec::with_capacity(range.len());
                    for i in range {
                        let Some(row) = data.rows.get(i) else {
                            // Bottom spacer row for floating progress pill (Polish #2).
                            out.push(
                                div()
                                    .id(ElementId::Name(format!("spacer-{right}-{i}").into()))
                                    .h(px(ROW_HEIGHT_PX))
                                    .into_any_element(),
                            );
                            continue;
                        };
                        if !right {
                            this.last_drawn_rows
                                .set(this.last_drawn_rows.get().saturating_add(1));
                        }
                        let selected = data.selected.contains(&i);
                        let is_cursor = data.cursor == i;
                        let (bytes, growing) = data.effective_size(row);
                        let frac = (bytes as f32 / max_size as f32).clamp(0.0, 1.0);
                        let bar_w = if bytes == 0 {
                            0.0
                        } else {
                            (frac * (bar_track_w - 6.0)).max(2.0)
                        };
                        let size_text = if row.cloud_only {
                            t(l, UiKey::CloudOnly).to_owned()
                        } else {
                            format_size(bytes, growing)
                        };
                        let kind_label = t(l, row.kind_key());
                        let date_text = ExplorerState::format_date(row.modified);
                        let full_path = data.path.join(&row.os_name);
                        let full_path_ctx = full_path.clone();
                        let is_folder = row.is_folder_like();
                        let name_display = row.display_name.clone();
                        let ext = row.ext.clone();
                        let aria = format!("{name_display}. {kind_label}. {size_text}. {date_text}");

                        let el = div()
                            .id(ElementId::Name(format!("row-{right}-{i}").into()))
                            .role(Role::ListItem)
                            .aria_label(aria)
                            .h(px(ROW_HEIGHT_PX))
                            .px_4()
                            .flex()
                            .items_center()
                            .when(selected, |d| d.bg(c.sel))
                            .when(is_cursor && active, |d| d.border_l_2().border_color(c.accent))
                            .cursor_pointer()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(icons::icon(
                                        kind_icon_for(row.kind, row.to_folder, row.cloud_only, row.ext.as_deref()),
                                        15.,
                                        if is_folder { c.accent } else { c.subtle },
                                    ))
                                    .child(div().flex_1().min_w_0().truncate().child(name_display.clone())),
                            )
                            // Single vertical size rule with bar growing LEFT from the rule.
                            .child(
                                div()
                                    .flex_none()
                                    .w(px(bar_track_w))
                                    .h_full()
                                    .border_r_1()
                                    .border_color(c.border)
                                    .flex()
                                    .items_center()
                                    .justify_end()
                                    .when(bar_w > 0.0, |d| {
                                        d.child(
                                            div()
                                                .h(px(10.))
                                                .w(px(bar_w))
                                                .rounded_l(px(2.))
                                                .bg(if selected { c.accent } else { c.bar }),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .w(px(SIZE_COL_PX))
                                    .pr_2()
                                    .flex()
                                    .justify_end()
                                    .text_color(if growing { c.subtle } else { c.text })
                                    .child(size_text),
                            )
                            .when(!split, |d| {
                                d.child(
                                    div()
                                        .flex_none()
                                        .w(px(KIND_COL_PX))
                                        .pl_3()
                                        .truncate()
                                        .text_color(c.subtle)
                                        .child(kind_label),
                                )
                            })
                            .child(
                                div()
                                    .flex_none()
                                    .w(px(DATE_COL_PX))
                                    .pl_3()
                                    .truncate()
                                    .text_color(c.subtle)
                                    .child(date_text),
                            )
                            .on_click(cx.listener(move |this, ev: &gpui::ClickEvent, _, cx| {
                                this.state.tabs.right_focused = right && this.state.tabs.right.is_some();
                                this.state.context_menu = None;
                                let mods = ev.modifiers();
                                if mods.shift {
                                    this.state.pane_data_mut(right).select_range_to(i);
                                } else if mods.platform || mods.control {
                                    this.state.pane_data_mut(right).toggle_select(i);
                                } else {
                                    this.state.pane_data_mut(right).select_only(i);
                                }
                                if ev.click_count() >= 2 {
                                    if is_folder {
                                        this.navigate_active(full_path.clone(), cx);
                                    } else {
                                        open_with_os(&full_path);
                                    }
                                } else if this.state.preview_open {
                                    this.refresh_preview(cx);
                                }
                                cx.notify();
                            }))
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(move |this, _, _, cx| {
                                    this.state.tabs.right_focused =
                                        right && this.state.tabs.right.is_some();
                                    this.state.pane_data_mut(right).select_only(i);
                                    this.state.context_menu = Some(ContextMenuState {
                                        path: full_path_ctx.clone(),
                                        name: name_display.clone(),
                                        is_folder,
                                        ext: ext.clone(),
                                        right_pane: right,
                                    });
                                    cx.notify();
                                }),
                            )
                            .into_any_element();
                        out.push(el);
                    }
                    out
                }),
            )
            .flex_1()
            .min_h_0()
            .when(pad_for_pill, |d| d.pb(px(PILL_SCROLL_PAD_PX)))
            .into_any_element()
        };

        // Double-ruled ledger sum footer (polish #1: appends `+` until folder sizing completes).
        let sum_text = format_sum(data.total_size, data.sizing_complete);
        let count_text = t(l, UiKey::ItemsCount).replace("{count}", &row_count.to_string());
        let sum_row = div()
            .flex_none()
            .flex()
            .flex_col()
            .border_t_1()
            .border_color(c.border)
            .child(div().h(px(2.)).w_full().border_b_1().border_color(c.border))
            .child(
                div()
                    .h(px(SUM_HEIGHT_PX))
                    .px_4()
                    .flex()
                    .items_center()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .child(div().flex_1().min_w_0().truncate().child(count_text))
                    .child(
                        div()
                            .flex_none()
                            .w(px(bar_track_w))
                            .h_full()
                            .border_r_1()
                            .border_color(c.border),
                    )
                    .child(
                        div()
                            .flex_none()
                            .w(px(SIZE_COL_PX))
                            .pr_2()
                            .flex()
                            .justify_end()
                            .child(sum_text),
                    )
                    .when(!data.sizing_complete, |d| {
                        d.child(
                            div()
                                .pl_3()
                                .text_size(px(12.))
                                .text_color(c.subtle)
                                .child(t(l, UiKey::SizingCount)),
                        )
                    })
                    .when(data.indexed_sizes && data.sizing_complete, |d| {
                        d.child(
                            div()
                                .pl_3()
                                .text_size(px(12.))
                                .text_color(c.accent)
                                .child(t(l, UiKey::IndexedBadge)),
                        )
                    }),
            );

        div()
            .id(ElementId::Name(format!("pane-{right}").into()))
            .role(Role::Region)
            .aria_label(tab_title(&data.path))
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .when(right, |d| d.border_l_1().border_color(c.border))
            .when(split, |d| {
                d.child(
                    div()
                        .id(ElementId::Name(format!("pane-head-{right}").into()))
                        .flex_none()
                        .h(px(36.))
                        .px_4()
                        .border_b_1()
                        .border_color(c.hairline)
                        .when(active, |h| h.border_t_2().border_color(c.accent))
                        .flex()
                        .items_center()
                        .text_color(if active { c.text } else { c.subtle })
                        .cursor_pointer()
                        .child(tab_title(&data.path))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.state.tabs.right_focused = right;
                            cx.notify();
                        })),
                )
            })
            .child(header)
            .child(list_body)
            .child(sum_row)
    }

    fn render_columns_view(&self, l: Language, c: Colors, cx: &mut Context<Self>) -> Stateful<Div> {
        let cols = self.state.column_levels.iter().enumerate().map(|(ci, (dir, rows))| {
            let title = tab_title(dir);
            let dir_base = dir.clone();
            let items = rows.iter().take(200).enumerate().map(|(ri, row)| {
                let target = dir_base.join(&row.os_name);
                let is_folder = row.is_folder_like();
                let name = row.display_name.clone();
                div()
                    .id(ElementId::Name(format!("cc-{ci}-{ri}").into()))
                    .role(Role::ListItem)
                    .aria_label(name.clone())
                    .h(px(30.))
                    .px_3()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .hover(|s| s.bg(c.raised))
                    .cursor_pointer()
                    .child(icons::icon(
                        kind_icon_for(row.kind, row.to_folder, row.cloud_only, row.ext.as_deref()),
                        14.,
                        if is_folder { c.accent } else { c.subtle },
                    ))
                    .child(div().flex_1().min_w_0().truncate().child(name))
                    .when(is_folder, |d| d.child(icons::icon(Icon::ChevronRight, 12., c.muted)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if is_folder {
                            this.navigate_active(target.clone(), cx);
                        } else {
                            open_with_os(&target);
                        }
                    }))
            });
            div()
                .id(ElementId::Name(format!("col-level-{ci}").into()))
                .role(Role::Region)
                .aria_label(title.clone())
                .flex_1()
                .min_w(px(200.))
                .h_full()
                .border_r_1()
                .border_color(c.hairline)
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex_none()
                        .h(px(HEADER_HEIGHT_PX))
                        .px_3()
                        .border_b_1()
                        .border_color(c.hairline)
                        .flex()
                        .items_center()
                        .text_size(px(12.))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(c.subtle)
                        .child(title),
                )
                .child(
                    div()
                        .id(ElementId::Name(format!("col-scroll-{ci}").into()))
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .children(items),
                )
        });
        div()
            .id("columns-view")
            .role(Role::Group)
            .aria_label(t(l, UiKey::ColumnView))
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .children(cols)
    }

    fn render_search_results(&self, l: Language, c: Colors, cx: &mut Context<Self>) -> Stateful<Div> {
        let filters = [
            (SearchFilter::All, UiKey::SearchFound),
            (SearchFilter::Folders, UiKey::Core(CoreKey::KindFolder)),
            (SearchFilter::Films, UiKey::Core(CoreKey::KindFilms)),
            (SearchFilter::Images, UiKey::Core(CoreKey::KindImages)),
            (SearchFilter::Music, UiKey::Core(CoreKey::KindMusic)),
            (SearchFilter::Documents, UiKey::Core(CoreKey::KindDocuments)),
            (SearchFilter::Archives, UiKey::Core(CoreKey::KindArchives)),
        ];
        let chips = filters.into_iter().map(|(f, key)| {
            let on = self.state.search_filter == f;
            let label = if f == SearchFilter::All {
                t(l, key).replace("{count}", &self.state.search_hits.len().to_string())
            } else {
                t(l, key).to_owned()
            };
            div()
                .id(ElementId::Name(format!("sf-{f:?}").into()))
                .role(Role::RadioButton)
                .aria_label(label.clone())
                .px_3()
                .py_1()
                .rounded(px(6.))
                .when(on, |d| d.bg(c.raised).text_color(c.text))
                .when(!on, |d| d.text_color(c.subtle).hover(|s| s.bg(c.raised)))
                .cursor_pointer()
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.state.search_filter = f;
                    cx.notify();
                }))
        });

        let hits = self.state.filtered_search_hits();
        let any_offline = hits.iter().any(|h| !h.connected);
        let rows = hits.iter().enumerate().map(|(i, h)| {
            let name = h.display_name();
            let place = h.place.to_string_lossy().into_owned();
            let size_text = if h.cloud_only {
                t(l, UiKey::CloudOnly).to_owned()
            } else {
                format_bytes(h.len)
            };
            let connected = h.connected;
            let target = h.path();
            let is_folder = h.kind == Kind::Folder;
            div()
                .id(ElementId::Name(format!("hit-{i}").into()))
                .role(Role::ListItem)
                .aria_label(format!("{name}. {place}. {size_text}"))
                .h(px(ROW_HEIGHT_PX))
                .px_4()
                .flex()
                .items_center()
                .gap_3()
                .when(connected, |d| d.cursor_pointer().hover(|s| s.bg(c.sel)))
                .when(!connected, |d| d.text_color(c.subtle))
                .child(icons::icon(
                    kind_icon_for(
                        h.kind,
                        h.kind == Kind::Folder,
                        h.cloud_only,
                        kosh_core::names::real_extension(&h.name).as_deref(),
                    ),
                    14.,
                    if h.kind == Kind::Folder { c.accent } else { c.subtle },
                ))
                .child(div().flex_1().min_w_0().truncate().child(name))
                .child(
                    div()
                        .w(px(280.))
                        .truncate()
                        .text_color(c.subtle)
                        .when(!connected, |d| {
                            d.child(format!("{} · ", tc(l, CoreKey::NotConnected)))
                        })
                        .child(place),
                )
                .child(
                    div()
                        .w(px(SIZE_COL_PX))
                        .flex()
                        .justify_end()
                        .child(size_text),
                )
                .when(connected, |d| {
                    d.on_click(cx.listener(move |this, _, _, cx| {
                        if is_folder {
                            this.navigate_active(target.clone(), cx);
                        } else {
                            open_with_os(&target);
                        }
                    }))
                })
        });

        div()
            .id("search-results")
            .role(Role::Region)
            .aria_label(tc(l, CoreKey::SearchPlaceholder))
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .h(px(40.))
                    .px_3()
                    .border_b_1()
                    .border_color(c.hairline)
                    .flex()
                    .items_center()
                    .gap_1()
                    .children(chips),
            )
            .child(
                div()
                    .id("search-hits-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .when(hits.is_empty(), |d| {
                        d.p_6().text_color(c.muted).child(t(l, UiKey::SearchEmpty))
                    })
                    .children(rows),
            )
            .when(any_offline, |d| {
                d.child(
                    div()
                        .flex_none()
                        .px_4()
                        .py_1()
                        .border_t_1()
                        .border_color(c.hairline)
                        .text_size(px(12.))
                        .text_color(c.warning)
                        .child(t(l, UiKey::ResultsFromAwayDrive)),
                )
            })
    }

    fn render_footer(&self, l: Language, c: Colors) -> Stateful<Div> {
        let data = self.state.active_data();
        let left_text = if let Some(note) = &self.state.status_notice {
            note.clone()
        } else if !data.selected.is_empty() {
            t(l, UiKey::SelectedSummary)
                .replace("{count}", &data.selected.len().to_string())
                .replace("{size}", &format_bytes(data.selected_bytes()))
        } else {
            t(l, UiKey::ItemsCount).replace("{count}", &data.rows.len().to_string())
        };
        let right_text = if self.state.tabs.right.is_some() {
            t(l, UiKey::StatusSplitHint).to_owned()
        } else if let Some((drive, free)) = self.state.active_drive_free() {
            t(l, UiKey::StatusFreeOn)
                .replace("{free}", &format_bytes(free))
                .replace("{drive}", &drive)
        } else {
            String::new()
        };

        div()
            .id("status-footer")
            .role(Role::Status)
            .aria_label(format!("{left_text}. {right_text}"))
            .flex_none()
            .h(px(FOOTER_HEIGHT_PX))
            .px_4()
            .border_t_1()
            .border_color(c.hairline)
            .flex()
            .items_center()
            .justify_between()
            .text_size(px(12.))
            .text_color(c.subtle)
            .child(left_text)
            .child(right_text)
    }

    fn render_progress_pill(&self, l: Language, c: Colors, cx: &mut Context<Self>) -> Option<AnyElement> {
        let op = self.state.active_op.as_ref()?;
        let paused = op.is_paused();
        let title = op.title(l);
        let subtitle = if paused {
            t(l, UiKey::PillPaused).to_owned()
        } else {
            t(l, UiKey::PillProgress)
                .replace("{done}", &format_bytes(op.bytes_done))
                .replace("{total}", &format_bytes(op.bytes_total))
                .replace("{speed}", &op.speed_text())
        };
        let frac = op.fraction();
        let paused_flag = op.paused.clone();
        let cancel_flag = op.cancel.clone();

        Some(
            div()
                .id("progress-pill")
                .role(Role::Status)
                .aria_label(format!("{title}. {subtitle}"))
                .absolute()
                .right(px(16.))
                .bottom(px(40.))
                .w(px(400.))
                .p_3()
                .rounded(px(12.))
                .border_1()
                .border_color(c.border)
                .bg(c.surface)
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(div().flex_1().font_weight(gpui::FontWeight::MEDIUM).child(title))
                        .child(
                            icon_btn(
                                "pill-pause",
                                if paused { Icon::Play } else { Icon::Pause },
                                tc(l, if paused { CoreKey::Resume } else { CoreKey::Pause }),
                                false,
                                c,
                            )
                            .on_click(cx.listener(move |_, _, _, cx| {
                                let now = paused_flag.load(Ordering::Relaxed);
                                paused_flag.store(!now, Ordering::Relaxed);
                                cx.notify();
                            })),
                        )
                        .child(
                            icon_btn("pill-cancel", Icon::X, tc(l, CoreKey::Cancel), false, c)
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cancel_flag.store(true, Ordering::Relaxed);
                                    cx.notify();
                                })),
                        ),
                )
                .child(div().text_size(px(12.)).text_color(c.subtle).child(subtitle))
                .child(
                    div()
                        .h(px(4.))
                        .w_full()
                        .rounded(px(2.))
                        .bg(c.bar_track)
                        .child(div().h_full().w(relative(frac)).rounded(px(2.)).bg(c.accent)),
                )
                .into_any_element(),
        )
    }

    fn render_context_menu(&self, l: Language, c: Colors, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.state.context_menu.as_ref()?;
        let path = menu.path.clone();
        let name = menu.name.clone();
        let is_folder = menu.is_folder;
        let ks_items = self.state.ks_context_actions(is_folder, menu.ext.as_deref());

        let item = |id: &'static str, label: &'static str| {
            div()
                .id(id)
                .role(Role::MenuItem)
                .aria_label(label)
                .h(px(30.))
                .px_3()
                .rounded(px(6.))
                .flex()
                .items_center()
                .cursor_pointer()
                .hover(|s| s.bg(c.raised))
                .child(label)
        };

        let p_open = path.clone();
        let p_tab = path.clone();
        let p_other = path.clone();
        let p_copy = path.clone();
        let p_cut = path.clone();
        let p_path = path.clone();
        let p_ren = path.clone();
        let n_ren = name.clone();
        let p_del = path.clone();

        let panel = div()
            .id("context-menu")
            .role(Role::Menu)
            .aria_label(name)
            .absolute()
            .top(px(120.))
            .left(px(260.))
            .w(px(240.))
            .p_1()
            .rounded(px(10.))
            .border_1()
            .border_color(c.border)
            .bg(c.surface)
            .flex()
            .flex_col()
            .child(item("ctx-open", t(l, UiKey::Open)).on_click(cx.listener(move |this, _, _, cx| {
                this.state.context_menu = None;
                if is_folder {
                    this.navigate_active(p_open.clone(), cx);
                } else {
                    open_with_os(&p_open);
                }
            })))
            .when(is_folder, |d| {
                d.child(item("ctx-new-tab", t(l, UiKey::OpenInNewTab)).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.state.context_menu = None;
                        this.state.tabs.active_pane_mut().new_tab(p_tab.clone());
                        this.save_settings();
                        this.reload_active(cx);
                    },
                )))
                .child(item("ctx-other-pane", t(l, UiKey::OpenInOtherPane)).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.state.context_menu = None;
                        if this.state.tabs.right.is_none() {
                            this.state.tabs.toggle_split();
                        }
                        if let Some(r) = &mut this.state.tabs.right {
                            r.current_mut().navigate(p_other.clone());
                        }
                        this.load_pane(true, p_other.clone(), cx);
                    },
                )))
            })
            .child(div().my_1().h(px(1.)).bg(c.hairline))
            .child(item("ctx-cut", t(l, UiKey::Cut)).on_click(cx.listener(move |this, _, _, cx| {
                this.state.context_menu = None;
                this.state.clipboard = Some(ClipboardOp::Cut(vec![p_cut.clone()]));
                cx.notify();
            })))
            .child(item("ctx-copy", tc(l, CoreKey::Copy)).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.state.context_menu = None;
                    this.state.clipboard = Some(ClipboardOp::Copy(vec![p_copy.clone()]));
                    cx.notify();
                },
            )))
            .when(self.state.clipboard.is_some(), |d| {
                d.child(item("ctx-paste", tc(l, CoreKey::Paste)).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.state.context_menu = None;
                        let Some(clip) = this.state.clipboard.clone() else { return };
                        let dest = this.state.tabs.active_pane().current().path.clone();
                        let (kind, sources, is_move) = match clip {
                            ClipboardOp::Copy(s) => (OpKind::Copy, s, false),
                            ClipboardOp::Cut(s) => (OpKind::Move, s, true),
                        };
                        let count = sources.len() as u64;
                        let job = if is_move {
                            Job::Move { sources, dest_dir: dest, windows_rules: cfg!(windows) }
                        } else {
                            Job::Copy { sources, dest_dir: dest, windows_rules: cfg!(windows) }
                        };
                        if is_move {
                            this.state.clipboard = None;
                        }
                        this.start_job(kind, job, count, 0, cx);
                    },
                )))
            })
            .child(item("ctx-copy-path", t(l, UiKey::CopyPath)).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.state.context_menu = None;
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                        p_path.to_string_lossy().into_owned(),
                    ));
                    this.state.status_notice = Some(t(l, UiKey::CopiedPath).into());
                    cx.notify();
                },
            )))
            .child(div().my_1().h(px(1.)).bg(c.hairline))
            .child(item("ctx-rename", tc(l, CoreKey::Rename)).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.state.context_menu = None;
                    this.state.modal = Some(ModalState::Prompt {
                        kind: PromptKind::Rename {
                            source: p_ren.clone(),
                            original: n_ren.clone(),
                        },
                        value: n_ren.clone(),
                    });
                    cx.notify();
                },
            )))
            .child(item("ctx-new-folder", t(l, UiKey::NewFolder)).on_click(cx.listener(
                |this, _, _, cx| {
                    this.state.context_menu = None;
                    this.state.modal = Some(ModalState::Prompt {
                        kind: PromptKind::NewFolder,
                        value: String::new(),
                    });
                    cx.notify();
                },
            )))
            .child(item("ctx-delete", tc(l, CoreKey::Delete)).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.state.context_menu = None;
                    this.start_job(
                        OpKind::Delete,
                        Job::Delete { sources: vec![p_del.clone()], permanent: false },
                        1,
                        0,
                        cx,
                    );
                },
            )))
            .when(!ks_items.is_empty() || is_folder, |d| {
                let mut d = d.child(div().my_1().h(px(1.)).bg(c.hairline));
                for key in ks_items {
                    let target = path.clone();
                    let label = t(l, key);
                    let id = match key {
                        UiKey::OpenInKarya => "ctx-ks-karya",
                        UiKey::OpenInAgni => "ctx-ks-agni",
                        UiKey::PlayInJaiPlayer => "ctx-ks-jai",
                        UiKey::ExtractPotliZip => "ctx-ks-potli-extract",
                        UiKey::PackPotliZip => "ctx-ks-potli-pack",
                        _ => "ctx-ks-other",
                    };
                    d = d.child(item(id, label).on_click(cx.listener(move |this, _, _, cx| {
                        this.state.context_menu = None;
                        launch_ks_handoff(key, &target);
                        cx.notify();
                    })));
                }
                if is_folder && !self.state.ks_apps.agni_forge {
                    let target = path.clone();
                    d = d.child(item("ctx-os-terminal", t(l, UiKey::OpenTerminalHere)).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.state.context_menu = None;
                            open_os_terminal(&target);
                            cx.notify();
                        }),
                    ));
                }
                d
            });

        Some(panel.into_any_element())
    }

    fn render_modal(&self, l: Language, c: Colors, cx: &mut Context<Self>) -> Option<AnyElement> {
        let modal = self.state.modal.as_ref()?;
        let body: Div = match modal {
            ModalState::BatchRename { opts, start_text, active_field, plan, .. } => {
                let count = plan.len();
                let has_issue = plan.iter().any(|p| p.issue.is_some());
                let field_box = |id: &'static str, field: BatchField, label: &'static str, val: &str| {
                    let active = *active_field == field;
                    div()
                        .id(id)
                        .role(Role::TextInput)
                        .aria_label(label)
                        .flex()
                        .flex_col()
                        .gap_1()
                        .flex_1()
                        .min_w(px(90.))
                        .child(div().text_size(px(12.)).text_color(c.subtle).child(label))
                        .child(
                            div()
                                .h(px(32.))
                                .px_2()
                                .rounded(px(6.))
                                .border_1()
                                .border_color(if active { c.accent } else { c.border })
                                .when(active, |d| d.border_2())
                                .bg(c.bg)
                                .flex()
                                .items_center()
                                .text_color(c.text)
                                .truncate()
                                .child(val.to_owned()),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(ModalState::BatchRename { active_field, .. }) =
                                &mut this.state.modal
                            {
                                *active_field = field;
                            }
                            cx.notify();
                        }))
                };
                let counter_on = opts.append_counter;
                let preview_rows = plan.iter().take(10).enumerate().map(|(idx, item)| {
                    let issue_label = item.issue.map(|iss| match iss {
                        PlanIssue::InvalidName(_) => t(l, UiKey::BatchRenameInvalid),
                        PlanIssue::DuplicateTarget => t(l, UiKey::BatchRenameDuplicate),
                        PlanIssue::ExistingCollision => t(l, UiKey::BatchRenameCollision),
                    });
                    div()
                        .id(ElementId::Name(format!("br-row-{idx}").into()))
                        .h(px(28.))
                        .px_2()
                        .border_b_1()
                        .border_color(c.hairline)
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_size(px(12.))
                        .child(div().flex_1().min_w_0().truncate().text_color(c.subtle).child(item.old_name.clone()))
                        .child(icons::icon(Icon::ChevronRight, 11., c.muted))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(if issue_label.is_some() { c.warning } else { c.text })
                                .child(item.new_name.clone()),
                        )
                        .when_some(issue_label, |d, msg| {
                            d.child(div().flex_none().text_color(c.warning).child(msg))
                        })
                });
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .text_size(px(18.))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .line_height(relative(COMPACT_LINE))
                            .child(t(l, UiKey::BatchRename).replace("{count}", &count.to_string())),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(field_box("br-find", BatchField::Find, t(l, UiKey::BatchRenameFind), &opts.find))
                            .child(field_box("br-replace", BatchField::Replace, t(l, UiKey::BatchRenameReplace), &opts.replace)),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(field_box("br-prefix", BatchField::Prefix, t(l, UiKey::BatchRenamePrefix), &opts.prefix))
                            .child(field_box("br-suffix", BatchField::Suffix, t(l, UiKey::BatchRenameSuffix), &opts.suffix))
                            .child(field_box("br-start", BatchField::StartNumber, t(l, UiKey::BatchRenameStart), start_text)),
                    )
                    .child(
                        div()
                            .id("br-counter")
                            .role(Role::CheckBox)
                            .aria_label(t(l, UiKey::BatchRenameCounter))
                            .flex()
                            .items_center()
                            .gap_2()
                            .cursor_pointer()
                            .child(
                                div()
                                    .w(px(16.))
                                    .h(px(16.))
                                    .rounded(px(4.))
                                    .border_1()
                                    .border_color(if counter_on { c.accent } else { c.border })
                                    .when(counter_on, |b| b.bg(c.accent).flex().items_center().justify_center().child(icons::icon(Icon::Check, 11., c.on_accent))),
                            )
                            .child(div().text_size(px(13.)).child(t(l, UiKey::BatchRenameCounter)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(modal) = &mut this.state.modal {
                                    if let ModalState::BatchRename { opts, .. } = modal {
                                        opts.append_counter = !opts.append_counter;
                                    }
                                    modal.recompute_batch_plan();
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .max_h(px(220.))
                            .overflow_hidden()
                            .rounded(px(8.))
                            .border_1()
                            .border_color(c.hairline)
                            .bg(c.bg)
                            .flex()
                            .flex_col()
                            .children(preview_rows),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(btn("modal-cancel", tc(l, CoreKey::Cancel), false, c).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.answer_modal(ModalAction::Cancel, cx)
                                }),
                            ))
                            .child(
                                btn("modal-ok", t(l, UiKey::BatchRenameApply), !has_issue, c)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.answer_modal(ModalAction::Confirm, cx)
                                    })),
                            ),
                    )
            }
            ModalState::Prompt { kind, value } => {
                let title = match kind {
                    PromptKind::NewFolder => t(l, UiKey::NewFolderPrompt).to_owned(),
                    PromptKind::Rename { original, .. } => {
                        t(l, UiKey::RenamePrompt).replace("{name}", original)
                    }
                };
                div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(div().text_size(px(18.)).font_weight(gpui::FontWeight::MEDIUM).child(title))
                    .child(
                        div()
                            .id("modal-input")
                            .role(Role::TextInput)
                            .h(px(36.))
                            .px_3()
                            .rounded(px(8.))
                            .border_2()
                            .border_color(c.accent)
                            .bg(c.bg)
                            .flex()
                            .items_center()
                            .child(value.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(btn("modal-cancel", tc(l, CoreKey::Cancel), false, c).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.answer_modal(ModalAction::Cancel, cx)
                                }),
                            ))
                            .child(btn("modal-ok", tc(l, CoreKey::Confirm), true, c).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.answer_modal(ModalAction::Confirm, cx)
                                }),
                            )),
                    )
            }
            ModalState::Question { question, apply_all, focused_action, .. } => {
                let (title, body_text, show_conflict_choices) = match question {
                    Question::Conflict { source_name, .. } => (
                        t(l, UiKey::ConflictTitle).replace("{name}", source_name),
                        t(l, UiKey::ConflictBody).to_owned(),
                        true,
                    ),
                    Question::ConfirmReadOnly { name, .. } => (
                        name.clone(),
                        tc(l, CoreKey::ReadOnlyWarning).to_owned(),
                        false,
                    ),
                    Question::ConfirmPermanentDelete { first_name, no_bin, .. } => (
                        first_name.clone(),
                        tc(
                            l,
                            if *no_bin {
                                CoreKey::NoRecycleBinWarning
                            } else {
                                CoreKey::PermanentDeleteWarning
                            },
                        )
                        .to_owned(),
                        false,
                    ),
                    Question::ConfirmHydrate { name, len } => (
                        name.clone(),
                        format!(
                            "{} ({})",
                            tc(l, CoreKey::CloudHydrateWarning),
                            format_bytes(*len)
                        ),
                        false,
                    ),
                };
                let allows_all = modal.allows_apply_all();
                let all_checked = *apply_all;
                let primary_is_cancel = *focused_action == ModalAction::Cancel;
                div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(div().text_size(px(18.)).font_weight(gpui::FontWeight::MEDIUM).child(title))
                    .child(div().text_color(c.subtle).line_height(relative(BODY_LINE)).child(body_text))
                    .when(allows_all, |d| {
                        d.child(
                            div()
                                .id("modal-apply-all")
                                .role(Role::CheckBox)
                                .aria_label(tc(l, CoreKey::ApplyAll))
                                .flex()
                                .items_center()
                                .gap_2()
                                .cursor_pointer()
                                .child(
                                    div()
                                        .w(px(16.))
                                        .h(px(16.))
                                        .rounded(px(4.))
                                        .border_1()
                                        .border_color(if all_checked { c.accent } else { c.border })
                                        .when(all_checked, |b| b.bg(c.accent)),
                                )
                                .child(tc(l, CoreKey::ApplyAll))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(ModalState::Question { apply_all, .. }) =
                                        &mut this.state.modal
                                    {
                                        *apply_all = !*apply_all;
                                    }
                                    cx.notify();
                                })),
                        )
                    })
                    .child(if show_conflict_choices {
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(btn("modal-skip", tc(l, CoreKey::Skip), false, c).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.answer_modal(ModalAction::Skip, cx)
                                }),
                            ))
                            .child(btn("modal-replace", tc(l, CoreKey::Replace), false, c).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.answer_modal(ModalAction::Replace, cx)
                                }),
                            ))
                            .child(btn("modal-stop", t(l, UiKey::StopCopying), false, c).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.answer_modal(ModalAction::Cancel, cx)
                                }),
                            ))
                            .child(
                                btn("modal-keep-both", tc(l, CoreKey::KeepBoth), true, c).on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.answer_modal(ModalAction::KeepBoth, cx)
                                    }),
                                ),
                            )
                    } else {
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                btn("modal-confirm", tc(l, CoreKey::Confirm), !primary_is_cancel, c)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.answer_modal(ModalAction::Confirm, cx)
                                    })),
                            )
                            // Safe button (Cancel) gets primary focus by default (F11, F12, F14, F16).
                            .child(
                                btn("modal-cancel", tc(l, CoreKey::Cancel), primary_is_cancel, c)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.answer_modal(ModalAction::Cancel, cx)
                                    })),
                            )
                    })
            }
        };

        Some(
            div()
                .id("modal-veil")
                .role(Role::Dialog)
                .aria_label(tc(l, CoreKey::AppName))
                .absolute()
                .inset_0()
                .bg(c.veil)
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .w(px(560.))
                        .p_6()
                        .rounded(px(12.))
                        .border_1()
                        .border_color(c.border)
                        .bg(c.surface)
                        .child(body),
                )
                .into_any_element(),
        )
    }

    fn render_settings(&self, l: Language, c: Colors, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.state.settings_open {
            return None;
        }
        let s = &self.state.settings;
        let toggle_row = |id: &'static str, label: &'static str, on: bool| {
            div()
                .id(id)
                .role(Role::CheckBox)
                .aria_label(label)
                .py_2()
                .border_b_1()
                .border_color(c.hairline)
                .flex()
                .items_center()
                .justify_between()
                .cursor_pointer()
                .child(label)
                .child(
                    div()
                        .px_2()
                        .py_1()
                        .rounded(px(6.))
                        .border_1()
                        .border_color(if on { c.accent } else { c.border })
                        .when(on, |d| d.bg(c.sel).text_color(c.accent))
                        .text_size(px(12.))
                        .child(t(l, if on { UiKey::On } else { UiKey::Off })),
                )
        };
        Some(
            div()
                .id("settings-drawer")
                .role(Role::Dialog)
                .aria_label(tc(l, CoreKey::Settings))
                .absolute()
                .top(px(TABBAR_HEIGHT_PX))
                .right_0()
                .bottom(px(FOOTER_HEIGHT_PX))
                .w(px(360.))
                .border_l_1()
                .border_color(c.border)
                .bg(c.surface)
                .overflow_y_scroll()
                .p_5()
                .flex()
                .flex_col()
                .gap_3()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(16.))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .child(tc(l, CoreKey::Settings)),
                        )
                        .child(
                            icon_btn("settings-close", Icon::X, t(l, UiKey::SettingsClose), false, c)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.state.settings_open = false;
                                    this.state.note_input_focused = false;
                                    cx.notify();
                                })),
                        ),
                )
                .child(
                    div()
                        .id("setting-lang")
                        .role(Role::Button)
                        .aria_label(t(l, UiKey::SettingsLanguage))
                        .py_2()
                        .border_b_1()
                        .border_color(c.hairline)
                        .flex()
                        .items_center()
                        .justify_between()
                        .cursor_pointer()
                        .child(t(l, UiKey::SettingsLanguage))
                        .child(t(
                            l,
                            if l == Language::Hindi {
                                UiKey::LanguageHindi
                            } else {
                                UiKey::LanguageEnglish
                            },
                        ))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.state.settings.language = match this.state.settings.language {
                                Language::English => Language::Hindi,
                                Language::Hindi => Language::English,
                            };
                            this.save_settings();
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .id("setting-theme")
                        .role(Role::Button)
                        .aria_label(t(l, UiKey::SettingsTheme))
                        .py_2()
                        .border_b_1()
                        .border_color(c.hairline)
                        .flex()
                        .items_center()
                        .justify_between()
                        .cursor_pointer()
                        .child(t(l, UiKey::SettingsTheme))
                        .child(theme_label(l, s.theme))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.state.settings.theme = match this.state.settings.theme {
                                Theme::System => Theme::Light,
                                Theme::Light => Theme::Dark,
                                Theme::Dark => Theme::System,
                            };
                            this.save_settings();
                            cx.notify();
                        })),
                )
                .child(
                    toggle_row("setting-hidden", t(l, UiKey::SettingsShowHidden), s.show_hidden)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.state.settings.show_hidden = !this.state.settings.show_hidden;
                            this.save_settings();
                            this.reload_active(cx);
                        })),
                )
                .child(
                    toggle_row(
                        "setting-hotkey",
                        t(l, UiKey::SettingsGlobalHotkey),
                        s.global_hotkey,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.state.settings.global_hotkey = !this.state.settings.global_hotkey;
                        this.save_settings();
                        cx.notify();
                    })),
                )
                .child(
                    toggle_row(
                        "setting-journal",
                        t(l, UiKey::SettingsJournal),
                        s.journal_enabled,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.state.settings.journal_enabled = !this.state.settings.journal_enabled;
                        this.save_settings();
                        this.sync_fault_journal_toggle();
                        cx.notify();
                    })),
                )
                .child(
                    toggle_row(
                        "setting-auto-updates",
                        t(l, UiKey::SettingsAutoUpdates),
                        s.auto_check_updates,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.state.settings.auto_check_updates =
                            !this.state.settings.auto_check_updates;
                        this.save_settings();
                        cx.notify();
                    })),
                )
                .child(
                    toggle_row(
                        "setting-tailscale-picker",
                        t(l, UiKey::SettingsTailscalePeerPicker),
                        s.tailscale_peer_picker,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.state.settings.tailscale_peer_picker =
                            !this.state.settings.tailscale_peer_picker;
                        this.save_settings();
                        cx.notify();
                    })),
                )
                .child(self.render_note_section(l, c, cx))
                .child(self.render_update_row(l, c, cx))
                .child(
                    div()
                        .pt_2()
                        .text_size(px(12.))
                        .text_color(c.muted)
                        .child(
                            t(l, UiKey::SettingsVersion)
                                .replace("{version}", crate::updates::VERSION),
                        ),
                )
                .into_any_element(),
        )
    }

    /// Offline Spec 96 "Note an issue or idea" form saved to `<app_data_dir>/ledger/user-notes.jsonl`.
    fn render_note_section(&self, l: Language, c: Colors, cx: &mut Context<Self>) -> AnyElement {
        let selected_kind = self.state.note_kind;
        let can_save = !self.state.note_text.trim().is_empty();
        let focused = self.state.note_input_focused;
        let display_text = if self.state.note_text.is_empty() {
            t(l, UiKey::SettingsNotePlaceholder).to_owned()
        } else {
            self.state.note_text.clone()
        };
        let is_placeholder = self.state.note_text.is_empty();

        let kind_chip = |id: &'static str, kind: NoteKind, label_key: UiKey, cx: &mut Context<Self>| {
            let active = selected_kind == kind;
            div()
                .id(id)
                .role(Role::RadioButton)
                .aria_label(t(l, label_key))
                .px_2()
                .py_1()
                .rounded(px(6.))
                .border_1()
                .border_color(if active { c.accent } else { c.border })
                .when(active, |d| d.bg(c.sel).text_color(c.accent))
                .when(!active, |d| d.text_color(c.subtle))
                .text_size(px(12.))
                .cursor_pointer()
                .child(t(l, label_key))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.state.note_kind = kind;
                    this.state.note_status = None;
                    cx.notify();
                }))
        };

        let mut section = div()
            .id("setting-note-section")
            .py_2()
            .border_b_1()
            .border_color(c.hairline)
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_size(px(13.))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .child(t(l, UiKey::SettingsNoteTitle)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(kind_chip("setting-note-kind-bug", NoteKind::Bug, UiKey::SettingsNoteBug, cx))
                    .child(kind_chip("setting-note-kind-ux", NoteKind::UxPolish, UiKey::SettingsNoteUxPolish, cx))
                    .child(kind_chip("setting-note-kind-idea", NoteKind::Idea, UiKey::SettingsNoteIdea, cx)),
            )
            .child(
                div()
                    .id("setting-note-input")
                    .role(Role::TextInput)
                    .aria_label(t(l, UiKey::SettingsNoteTitle))
                    .min_h(px(34.))
                    .px_2()
                    .py_1()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(if focused { c.accent } else { c.border })
                    .bg(c.bg)
                    .text_size(px(12.))
                    .text_color(if is_placeholder { c.muted } else { c.text })
                    .cursor_text()
                    .child(display_text)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.state.note_input_focused = true;
                        this.state.note_status = None;
                        window.focus(&this.focus, cx);
                        cx.notify();
                    })),
            )
            .child(
                div().flex().items_center().gap_2().child(
                    div()
                        .id("setting-note-save")
                        .role(Role::Button)
                        .aria_label(t(l, UiKey::SettingsNoteSave))
                        .px_3()
                        .py_1()
                        .rounded(px(6.))
                        .border_1()
                        .border_color(if can_save { c.accent } else { c.border })
                        .text_size(px(12.))
                        .text_color(if can_save { c.accent } else { c.muted })
                        .when(can_save, |d| d.cursor_pointer())
                        .child(t(l, UiKey::SettingsNoteSave))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.submit_user_note(cx);
                        })),
                ),
            );

        if let Some((status_key, warn)) = self.state.note_status {
            section = section.child(
                div()
                    .id("setting-note-status")
                    .role(Role::Status)
                    .aria_label(t(l, status_key))
                    .text_size(px(12.))
                    .text_color(if warn { c.warning } else { c.subtle })
                    .child(t(l, status_key)),
            );
        }

        section.into_any_element()
    }

    /// The "Check for updates" button, its inline status line and, when a newer release is found,
    /// the "Download and install" action.
    fn render_update_row(&self, l: Language, c: Colors, cx: &mut Context<Self>) -> AnyElement {
        use crate::updates::Status;
        let busy = self.update_status.is_busy();
        let button = |id: &'static str, label: &'static str, enabled: bool| {
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(label)
                .px_3()
                .py_1()
                .rounded(px(6.))
                .border_1()
                .border_color(if enabled { c.accent } else { c.border })
                .text_size(px(12.))
                .text_color(if enabled { c.accent } else { c.muted })
                .when(enabled, |d| d.cursor_pointer())
                .child(label)
        };
        let (line, warn) = update_status_line(l, &self.update_status);
        let mut row = div()
            .py_2()
            .border_b_1()
            .border_color(c.hairline)
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div().flex().items_center().justify_between().gap_2().child(
                    button("setting-check-updates", t(l, UiKey::SettingsCheckUpdates), !busy)
                        .on_click(cx.listener(|this, _, _, cx| this.check_for_updates(cx))),
                ),
            );
        if let Some(line) = line {
            row = row.child(
                div()
                    .id("setting-update-status")
                    .role(Role::Status)
                    .aria_label(line.clone())
                    .text_size(px(12.))
                    .line_height(relative(BODY_LINE))
                    .text_color(if warn { c.warning } else { c.subtle })
                    .child(line),
            );
        }
        if matches!(self.update_status, Status::Available(_) | Status::InstallFailed(_)) {
            row = row.child(
                div().flex().child(
                    button("setting-install-update", t(l, UiKey::UpdateInstall), true)
                        .on_click(cx.listener(|this, _, _, cx| this.install_update(cx))),
                ),
            );
        }
        row.into_any_element()
    }

    fn render_preview_pane(&self, l: Language, c: Colors, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.state.preview_open {
            return None;
        }
        let handoff_path = self.state.active_data().rows.get(self.state.active_data().cursor).map(|r| {
            let d = self.state.active_data();
            (d.path.join(&r.os_name), r.is_folder_like(), r.ext.clone())
        });
        let content_el: AnyElement = match &self.state.preview {
            PreviewContent::Empty => div()
                .text_color(c.muted)
                .line_height(relative(BODY_LINE))
                .child(t(l, UiKey::PreviewEmpty))
                .into_any_element(),
            PreviewContent::CloudOnly { bytes } => div()
                .flex()
                .flex_col()
                .gap_2()
                .child(icons::icon(Icon::Cloud, 24., c.warning))
                .child(div().text_color(c.warning).line_height(relative(BODY_LINE)).child(t(l, UiKey::CloudOnly)))
                .child(div().text_size(px(12.)).text_color(c.subtle).child(format_bytes(*bytes)))
                .into_any_element(),
            PreviewContent::Folder { name, bytes, items, .. } => {
                let mut col = div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(icons::icon(Icon::Folder, 20., c.accent))
                            .child(div().font_weight(gpui::FontWeight::MEDIUM).truncate().child(name.clone())),
                    )
                    .child(div().text_size(px(13.)).text_color(c.subtle).child(format_bytes(*bytes)));
                if let Some(n) = items {
                    col = col.child(
                        div()
                            .text_size(px(12.))
                            .text_color(c.muted)
                            .child(t(l, UiKey::PreviewFolderItems).replace("{count}", &n.to_string())),
                    );
                }
                col.into_any_element()
            }
            PreviewContent::Text { name, content, truncated, bytes, .. } => div()
                .flex()
                .flex_col()
                .gap_2()
                .flex_1()
                .min_h_0()
                .child(div().font_weight(gpui::FontWeight::MEDIUM).truncate().child(name.clone()))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(c.muted)
                        .child(if *truncated {
                            format!("{} · {}", format_bytes(*bytes), t(l, UiKey::PreviewTruncated))
                        } else {
                            format_bytes(*bytes)
                        }),
                )
                .child(
                    div()
                        .id("preview-text-scroll")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .p_2()
                        .rounded(px(6.))
                        .border_1()
                        .border_color(c.hairline)
                        .bg(c.bg)
                        .text_size(px(12.))
                        .line_height(relative(BODY_LINE))
                        .text_color(c.text)
                        .child(content.clone()),
                )
                .into_any_element(),
            PreviewContent::Image { path, name, width, height, bytes } => div()
                .flex()
                .flex_col()
                .gap_2()
                .child(div().font_weight(gpui::FontWeight::MEDIUM).truncate().child(name.clone()))
                .child(
                    div()
                        .w_full()
                        .max_h(px(220.))
                        .rounded(px(8.))
                        .border_1()
                        .border_color(c.hairline)
                        .bg(c.bg)
                        .overflow_hidden()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(img(path.clone()).max_w_full().max_h(px(220.))),
                )
                .when_some((*width).zip(*height), |d, (w, h)| {
                    d.child(
                        div()
                            .text_size(px(12.))
                            .text_color(c.subtle)
                            .child(format!("{}: {w} × {h} px", t(l, UiKey::PreviewDimensions))),
                    )
                })
                .child(div().text_size(px(12.)).text_color(c.muted).child(format_bytes(*bytes)))
                .into_any_element(),
            PreviewContent::Archive { name, entries, has_more, bytes, .. } => div()
                .flex()
                .flex_col()
                .gap_2()
                .flex_1()
                .min_h_0()
                .child(div().font_weight(gpui::FontWeight::MEDIUM).truncate().child(name.clone()))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(c.subtle)
                        .child(format!("{} · {}", t(l, UiKey::PreviewArchiveEntries), format_bytes(*bytes))),
                )
                .child(
                    div()
                        .id("preview-archive-scroll")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .children(entries.iter().map(|e| {
                            div()
                                .text_size(px(12.))
                                .text_color(c.text)
                                .truncate()
                                .child(e.clone())
                        }))
                        .when(*has_more, |d| {
                            d.child(div().text_size(px(12.)).text_color(c.muted).child(t(l, UiKey::PreviewArchiveMore)))
                        }),
                )
                .into_any_element(),
            PreviewContent::Media { name, summary, bytes, .. } => {
                let mut col = div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(icons::icon(Icon::Film, 18., c.accent))
                            .child(div().font_weight(gpui::FontWeight::MEDIUM).truncate().child(name.clone())),
                    )
                    .child(div().text_size(px(12.)).text_color(c.muted).child(format_bytes(*bytes)));
                if let Some(s) = summary {
                    col = col.child(div().text_size(px(12.)).text_color(c.subtle).child(s.format.clone()));
                    if let Some(ms) = s.duration_ms {
                        col = col.child(
                            div()
                                .text_size(px(13.))
                                .text_color(c.text)
                                .child(format!("{}: {}", t(l, UiKey::PreviewDuration), preview::format_duration(ms))),
                        );
                    }
                    if let (Some(w), Some(h)) = (s.width, s.height) {
                        col = col.child(
                            div()
                                .text_size(px(13.))
                                .text_color(c.text)
                                .child(format!("{}: {w} × {h}", t(l, UiKey::PreviewDimensions))),
                        );
                    }
                    if let Some(vc) = &s.video_codec {
                        col = col.child(
                            div()
                                .text_size(px(12.))
                                .text_color(c.subtle)
                                .child(format!("{}: {vc}", t(l, UiKey::PreviewVideoCodec))),
                        );
                    }
                    if let Some(ac) = &s.audio_codec {
                        col = col.child(
                            div()
                                .text_size(px(12.))
                                .text_color(c.subtle)
                                .child(format!("{}: {ac}", t(l, UiKey::PreviewAudioCodec))),
                        );
                    }
                } else {
                    col = col.child(
                        div()
                            .text_size(px(12.))
                            .text_color(c.muted)
                            .child(t(l, UiKey::PreviewMediaUnknown)),
                    );
                }
                col.into_any_element()
            }
            PreviewContent::Binary { name, bytes, .. } => div()
                .flex()
                .flex_col()
                .gap_2()
                .child(div().font_weight(gpui::FontWeight::MEDIUM).truncate().child(name.clone()))
                .child(div().text_size(px(12.)).text_color(c.muted).child(t(l, UiKey::PreviewBinary)))
                .child(div().text_size(px(12.)).text_color(c.subtle).child(format_bytes(*bytes)))
                .into_any_element(),
        };

        let handoffs = handoff_path.map(|(path, is_folder, ext)| {
            let ks_keys = self.state.ks_context_actions(is_folder, ext.as_deref());
            let mut row = div().flex().flex_wrap().gap_1().pt_2().border_t_1().border_color(c.hairline);
            for key in ks_keys {
                let target = path.clone();
                let label = t(l, key);
                row = row.child(
                    div()
                        .id(ElementId::Name(format!("pv-ks-{key:?}").into()))
                        .role(Role::Button)
                        .aria_label(label)
                        .px_2()
                        .py_1()
                        .rounded(px(6.))
                        .border_1()
                        .border_color(c.border)
                        .text_size(px(12.))
                        .hover(|s| s.bg(c.raised))
                        .cursor_pointer()
                        .child(label)
                        .on_click(cx.listener(move |_, _, _, _| {
                            launch_ks_handoff(key, &target);
                        })),
                );
            }
            if is_folder && !self.state.ks_apps.agni_forge {
                let target = path.clone();
                row = row.child(
                    div()
                        .id("pv-os-term")
                        .role(Role::Button)
                        .aria_label(t(l, UiKey::OpenTerminalHere))
                        .px_2()
                        .py_1()
                        .rounded(px(6.))
                        .border_1()
                        .border_color(c.border)
                        .text_size(px(12.))
                        .hover(|s| s.bg(c.raised))
                        .cursor_pointer()
                        .child(t(l, UiKey::OpenTerminalHere))
                        .on_click(cx.listener(move |_, _, _, _| {
                            open_os_terminal(&target);
                        })),
                );
            }
            row
        });

        Some(
            div()
                .id("preview-pane")
                .role(Role::Region)
                .aria_label(t(l, UiKey::Preview))
                .flex_none()
                .w(px(300.))
                .h_full()
                .border_l_1()
                .border_color(c.border)
                .bg(c.surface)
                .p_4()
                .flex()
                .flex_col()
                .gap_3()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(12.))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(c.muted)
                                .child(t(l, UiKey::Preview)),
                        )
                        .child(
                            icon_btn("preview-close", Icon::X, t(l, UiKey::Close), false, c)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.state.preview_open = false;
                                    this.state.preview = PreviewContent::Empty;
                                    cx.notify();
                                })),
                        ),
                )
                .child(div().flex_1().min_h_0().flex().flex_col().child(content_el))
                .children(handoffs)
                .into_any_element(),
        )
    }

    fn render_quick_open(&self, l: Language, c: Colors, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.state.quick_open {
            return None;
        }
        let cursor = self.state.quick_cursor;
        let rows = self.state.quick_hits.iter().enumerate().map(|(i, h)| {
            let name = h.display_name();
            let place = h.place.to_string_lossy().into_owned();
            let is_on = i == cursor;
            let target = h.path();
            let is_folder = h.kind == Kind::Folder;
            div()
                .id(ElementId::Name(format!("qo-{i}").into()))
                .role(Role::ListItem)
                .aria_label(format!("{name}. {place}"))
                .h(px(ROW_HEIGHT_PX))
                .px_3()
                .rounded(px(6.))
                .flex()
                .items_center()
                .gap_2()
                .when(is_on, |d| d.bg(c.sel).border_l_2().border_color(c.accent))
                .when(!is_on, |d| d.hover(|s| s.bg(c.raised)))
                .cursor_pointer()
                .child(icons::icon(
                    kind_icon_for(
                        h.kind,
                        is_folder,
                        h.cloud_only,
                        kosh_core::names::real_extension(&h.name).as_deref(),
                    ),
                    14.,
                    if is_folder { c.accent } else { c.subtle },
                ))
                .child(div().flex_1().min_w_0().truncate().child(name))
                .child(div().w(px(200.)).truncate().text_size(px(12.)).text_color(c.muted).child(place))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.begin_quick_search();
                    this.state.quick_open = false;
                    this.state.quick_query.clear();
                    if is_folder {
                        this.navigate_active(target.clone(), cx);
                    } else {
                        open_with_os(&target);
                        cx.notify();
                    }
                }))
        });

        Some(
            div()
                .id("quick-open-veil")
                .role(Role::Dialog)
                .aria_label(t(l, UiKey::QuickOpen))
                .absolute()
                .inset_0()
                .bg(c.veil)
                .flex()
                .items_start()
                .justify_center()
                .pt(px(84.))
                .child(
                    div()
                        .w(px(620.))
                        .p_4()
                        .rounded(px(12.))
                        .border_1()
                        .border_color(c.border)
                        .bg(c.surface)
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(
                            div()
                                .h(px(36.))
                                .px_3()
                                .rounded(px(8.))
                                .border_2()
                                .border_color(c.accent)
                                .bg(c.bg)
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(icons::icon(Icon::Search, 14., c.muted))
                                .child(
                                    div()
                                        .flex_1()
                                        .truncate()
                                        .text_color(if self.state.quick_query.is_empty() {
                                            c.muted
                                        } else {
                                            c.text
                                        })
                                        .child(if self.state.quick_query.is_empty() {
                                            t(l, UiKey::QuickOpenPlaceholder).to_owned()
                                        } else {
                                            self.state.quick_query.clone()
                                        }),
                                )
                                .child(div().text_size(px(12.)).text_color(c.muted).child("Esc")),
                        )
                        .child(
                            div()
                                .id("quick-open-list")
                                .max_h(px(340.))
                                .overflow_y_scroll()
                                .flex()
                                .flex_col()
                                .when(self.state.quick_hits.is_empty(), |d| {
                                    d.p_4().text_color(c.muted).child(t(l, UiKey::QuickOpenEmpty))
                                })
                                .children(rows),
                        ),
                )
                .into_any_element(),
        )
    }
}

impl Render for KoshWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.last_drawn_rows.set(0);
        let l = self.state.settings.language;
        let system_dark = matches!(
            window.appearance(),
            gpui::WindowAppearance::Dark | gpui::WindowAppearance::VibrantDark
        );
        let c = Colors::resolve(self.state.settings.theme, system_dark);
        let split = self.state.tabs.right.is_some();

        let main_area: AnyElement = if self.state.search_open {
            self.render_search_results(l, c, cx).into_any_element()
        } else if self.state.active_view() == ViewMode::Columns && !split {
            self.render_columns_view(l, c, cx).into_any_element()
        } else {
            let mut panes = div().flex_1().min_w_0().h_full().flex();
            panes = panes.child(self.render_list_pane(false, split, l, c, cx));
            if split {
                panes = panes.child(self.render_list_pane(true, true, l, c, cx));
            }
            panes.into_any_element()
        };

        div()
            .id("kosh-root")
            .track_focus(&self.focus)
            .key_context(if self.has_text_input_or_overlay() {
                "OverlayInput"
            } else {
                "FileList"
            })
            .size_full()
            .bg(c.bg)
            .text_color(c.text)
            .font(ui_font())
            .text_size(px(14.))
            .line_height(relative(COMPACT_LINE))
            .relative()
            .flex()
            .flex_col()
            .on_action(cx.listener(Self::on_new_tab))
            .on_action(cx.listener(Self::on_close_tab))
            .on_action(cx.listener(Self::on_next_tab))
            .on_action(cx.listener(Self::on_toggle_split))
            .on_action(cx.listener(Self::on_focus_other))
            .on_action(cx.listener(Self::on_copy_to_other))
            .on_action(cx.listener(Self::on_set_list))
            .on_action(cx.listener(Self::on_set_columns))
            .on_action(cx.listener(Self::on_edit_path))
            .on_action(cx.listener(Self::on_search_here))
            .on_action(cx.listener(Self::on_search_everywhere))
            .on_action(cx.listener(Self::on_go_back))
            .on_action(cx.listener(Self::on_go_forward))
            .on_action(cx.listener(Self::on_go_up))
            .on_action(cx.listener(Self::on_move_up))
            .on_action(cx.listener(Self::on_move_down))
            .on_action(cx.listener(Self::on_open_selected))
            .on_action(cx.listener(Self::on_rename))
            .on_action(cx.listener(Self::on_undo_batch_rename))
            .on_action(cx.listener(Self::on_delete))
            .on_action(cx.listener(Self::on_delete_permanent))
            .on_action(cx.listener(Self::on_open_quick_jump))
            .on_action(cx.listener(Self::on_toggle_preview))
            .on_action(cx.listener(Self::on_toggle_settings))
            .on_action(cx.listener(Self::on_dismiss))
            .on_key_down(cx.listener(Self::handle_key_down))
            .child(self.render_tab_bar(l, c, cx))
            .child(self.render_way_bar(l, c, cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(self.render_sidebar(l, c, cx))
                    .child(main_area)
                    .children(self.render_preview_pane(l, c, cx)),
            )
            .child(self.render_footer(l, c))
            .children(self.render_progress_pill(l, c, cx))
            .children(self.render_context_menu(l, c, cx))
            .children(self.render_settings(l, c, cx))
            .children(self.render_quick_open(l, c, cx))
            .children(self.render_modal(l, c, cx))
    }
}

struct TextTooltip {
    text: &'static str,
    colors: Colors,
}

impl Render for TextTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded(px(6.))
            .border_1()
            .border_color(self.colors.border)
            .bg(self.colors.surface)
            .text_size(px(12.))
            .line_height(relative(COMPACT_LINE))
            .text_color(self.colors.text)
            .child(self.text)
    }
}

fn icon_btn(
    id: &'static str,
    which: Icon,
    label: &'static str,
    active: bool,
    c: Colors,
) -> Stateful<Div> {
    let fg = if active { c.text } else { c.subtle };
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .w(px(32.))
        .h(px(32.))
        .rounded(px(8.))
        .flex()
        .items_center()
        .justify_center()
        .when(active, |d| d.bg(c.raised).text_color(c.text))
        .when(!active, |d| d.text_color(c.subtle).hover(|s| s.bg(c.raised)))
        .focus_visible(|s| s.border_2().border_color(c.accent))
        .tooltip(move |_, cx| {
            let view: AnyView = cx.new(|_| TextTooltip { text: label, colors: c }).into();
            view
        })
        .cursor_pointer()
        .child(icons::icon(which, 16., fg))
}

fn scope_pill(
    id: &'static str,
    label: &'static str,
    active: bool,
    c: Colors,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::RadioButton)
        .aria_label(label)
        .px_3()
        .h(px(26.))
        .rounded(px(6.))
        .flex()
        .items_center()
        .text_size(px(12.))
        .when(active, |d| d.bg(c.sel).text_color(c.accent).font_weight(gpui::FontWeight::MEDIUM))
        .when(!active, |d| d.text_color(c.subtle).hover(|s| s.bg(c.raised)))
        .cursor_pointer()
        .child(label)
        .on_click(on_click)
}

fn btn(id: &'static str, label: &'static str, primary: bool, c: Colors) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .h(px(36.))
        .px_4()
        .rounded(px(8.))
        .flex()
        .items_center()
        .cursor_pointer()
        .when(primary, |d| {
            d.bg(c.accent)
                .text_color(c.on_accent)
                .font_weight(gpui::FontWeight::MEDIUM)
        })
        .when(!primary, |d| {
            d.border_1()
                .border_color(c.border)
                .text_color(c.text)
                .hover(|s| s.bg(c.raised))
        })
        .child(label)
}

/// Counts folder bytes without following links or cloud placeholders (F7, F16).
fn count_folder_bytes(root: &Path, cancel: &AtomicBool) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![root.to_path_buf()];
    let mut seen = 0usize;
    while let Some(dir) = stack.pop() {
        if cancel.load(Ordering::Relaxed) || seen > 50_000 {
            break;
        }
        let Ok(entries) = RealFs.list(&dir) else { continue };
        for e in entries {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            seen += 1;
            if e.cloud_only || e.kind == Kind::Link {
                continue;
            }
            if e.kind == Kind::Folder {
                stack.push(dir.join(&e.name));
            } else {
                total = total.saturating_add(e.len);
            }
        }
    }
    total
}

fn list_drives() -> Vec<DriveEntry> {
    kosh_platform::list_drives()
        .into_iter()
        .map(|d| DriveEntry {
            id: d.id,
            label: d.label,
            mount: Some(d.mount),
            total_bytes: d.total_bytes,
            free_bytes: d.free_bytes,
            removable: d.removable,
            connected: true,
        })
        .collect()
}

pub fn event_code_for_skip_reason(reason: &ops::SkipReason) -> Option<ledger::EventCode> {
    use ledger::EventCode;
    use ops::SkipReason;
    match reason {
        SkipReason::DiskFull { .. } => Some(EventCode::OpDiskFull),
        SkipReason::DriveRemoved => Some(EventCode::OpDriveRemoved),
        SkipReason::VerifyMismatch => Some(EventCode::OpVerifyMismatch),
        SkipReason::SourceChanged => Some(EventCode::OpSourceChanged),
        SkipReason::PermissionDenied => Some(EventCode::OpPermissionDenied),
        SkipReason::InUse => Some(EventCode::OpInUse),
        SkipReason::LinkNotPermitted => Some(EventCode::OpLinkNotPermitted),
        SkipReason::AppExecLink => Some(EventCode::OpAppExecLinkSkipped),
        SkipReason::CloudDeclined => Some(EventCode::OpCloudHydrateDeclined),
        SkipReason::ReadOnlyDeclined => Some(EventCode::OpReadOnlyDeclined),
        SkipReason::InvalidName(_) => Some(EventCode::OpInvalidName),
        SkipReason::Io(std::io::ErrorKind::PermissionDenied) => Some(EventCode::OpPermissionDenied),
        SkipReason::Io(std::io::ErrorKind::StorageFull) => Some(EventCode::OpDiskFull),
        SkipReason::Io(std::io::ErrorKind::InvalidInput) => Some(EventCode::OpInvalidName),
        _ => None,
    }
}

/// Bounded breadth-first live walk fallback for Quick-Open (`Cmd+P`) when the index is not ready (C1).
/// Never follows symlinks/junctions (F7) and never opens cloud-only placeholders (F16).
pub fn bounded_quick_walk(
    fs: &dyn Fs,
    root: &Path,
    raw_query: &str,
    show_hidden: bool,
    limit: usize,
    max_dirs: usize,
    cancel: &AtomicBool,
) -> Vec<SearchHit> {
    if limit == 0 || max_dirs == 0 || cancel.load(Ordering::Relaxed) {
        return Vec::new();
    }
    let trimmed = raw_query.trim();
    let mut query = SearchQuery::parse(trimmed, SearchScope::ThisFolder);
    query.show_hidden = show_hidden;
    let mut out = Vec::new();
    let mut queue = VecDeque::new();
    queue.push_back(root.to_path_buf());
    let mut visited_dirs = 0usize;

    while let Some(dir) = queue.pop_front() {
        if cancel.load(Ordering::Relaxed) || out.len() >= limit || visited_dirs >= max_dirs {
            break;
        }
        visited_dirs += 1;
        let Ok(entries) = fs.list(&dir) else { continue };
        let place_str = dir.to_string_lossy();
        for entry in entries {
            if cancel.load(Ordering::Relaxed) || out.len() >= limit {
                break;
            }
            if !show_hidden && entry.hidden {
                continue;
            }
            let name_str = entry.name.to_string_lossy();
            if trimmed.is_empty() || query.matches(&name_str, &place_str) {
                out.push(SearchHit {
                    name: entry.name.clone(),
                    place: dir.clone(),
                    kind: entry.kind,
                    len: entry.len,
                    modified: entry.modified,
                    connected: true,
                    cloud_only: entry.cloud_only,
                });
            }
            // F7: Never follow links/junctions while walking.
            if entry.kind == Kind::Folder && visited_dirs + queue.len() < max_dirs {
                queue.push_back(dir.join(&entry.name));
            }
        }
    }
    out
}

fn merge_quick_hits(target: &mut Vec<SearchHit>, extra: Vec<SearchHit>, limit: usize) {
    if target.len() >= limit || extra.is_empty() {
        return;
    }
    let mut seen: HashSet<PathBuf> = target.iter().map(SearchHit::path).collect();
    for hit in extra {
        if target.len() >= limit {
            break;
        }
        if seen.insert(hit.path()) {
            target.push(hit);
        }
    }
}

pub fn event_code_for_io_error(err: &std::io::Error) -> Option<ledger::EventCode> {
    use ledger::EventCode;
    if matches!(err.raw_os_error(), Some(28 | 112 | 39)) {
        return Some(EventCode::OpDiskFull);
    }
    if matches!(err.raw_os_error(), Some(36 | 63 | 123 | 206)) {
        return Some(EventCode::OpInvalidName);
    }
    match err.kind() {
        std::io::ErrorKind::PermissionDenied => Some(EventCode::OpPermissionDenied),
        std::io::ErrorKind::StorageFull => Some(EventCode::OpDiskFull),
        std::io::ErrorKind::InvalidInput => Some(EventCode::OpInvalidName),
        _ => None,
    }
}

fn open_with_os(path: &Path) {
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("/usr/bin/open").arg(path).spawn();
    #[cfg(windows)]
    {
        let _ = kosh_platform::open_with_os(path);
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = std::process::Command::new("xdg-open").arg(path).spawn();
}

fn launch_ks_handoff(key: UiKey, path: &Path) {
    let app_name = match key {
        UiKey::OpenInKarya => "Karya Code",
        UiKey::OpenInAgni => "Agni Forge",
        UiKey::PlayInJaiPlayer => "JaiPlayer",
        UiKey::ExtractPotliZip | UiKey::PackPotliZip => "Potli Zip",
        _ => return,
    };
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("/usr/bin/open")
        .args(["-a", app_name])
        .arg(path)
        .spawn();
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            let exe = PathBuf::from(local)
                .join("Programs")
                .join(app_name)
                .join(format!("{app_name}.exe"));
            if exe.exists() {
                let _ = std::process::Command::new(exe)
                    .creation_flags(CREATE_NO_WINDOW)
                    .arg(path)
                    .spawn();
            }
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = (app_name, path);
    }
}

fn open_os_terminal(dir: &Path) {
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("/usr/bin/open")
        .args(["-a", "Terminal"])
        .arg(dir)
        .spawn();
    #[cfg(windows)]
    {
        let _ = kosh_platform::open_os_terminal(dir);
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = dir;
    }
}

pub(crate) fn format_job_report_notice(lang: Language, report: &ops::Report) -> String {
    if report.cancelled {
        return t(lang, UiKey::OperationCancelled).into();
    }
    let done = report.completed.to_string();
    let skipped = report.skipped.len().to_string();
    let renamed = report.renamed.len().to_string();
    match (report.skipped.is_empty(), report.renamed.is_empty()) {
        (true, true) => t(lang, UiKey::OperationDone).replace("{count}", &done),
        (true, false) => t(lang, UiKey::OperationDoneRenamed)
            .replace("{done}", &done)
            .replace("{renamed}", &renamed),
        (false, true) => t(lang, UiKey::OperationSkipped)
            .replace("{done}", &done)
            .replace("{skipped}", &skipped),
        (false, false) => t(lang, UiKey::OperationSkippedRenamed)
            .replace("{done}", &done)
            .replace("{skipped}", &skipped)
            .replace("{renamed}", &renamed),
    }
}
