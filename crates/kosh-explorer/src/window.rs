//! Calm ledger GPUI window for Kosh Explorer (`69-kosh-explorer.md` §§1, 3, 5, 6, 8).
//!
//! - Virtualized list via `uniform_list` (draws `< 80` rows even for 100,000 files).
//! - Single vertical size rule + inline proportional bars + double-ruled sum footer.
//! - Polish #1: live growing folder sizes (`~…` / footer `…+`) without shifting the rule.
//! - Polish #2: bottom scroll padding in the right pane when the floating progress pill is visible.
//! - Polish #3: inline `This folder / Everywhere` scope toggle in search mode.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Context, Div, ElementId, FocusHandle, KeyBinding, KeyDownEvent, MouseButton,
    Role, Stateful, Window, actions, div, prelude::*, px, relative, uniform_list,
};
use kosh_core::crumbs;
use kosh_core::drives::{DriveEntry, format_bytes, format_size, format_sum};
use kosh_core::fsys::{Fs, Kind};
#[cfg(test)]
use kosh_core::fsys::Entry;
use kosh_core::ops::{self, Answer, Job, Question};
use kosh_core::search::{Finder, SearchQuery, SearchScope, WalkFinder};
use kosh_core::settings::{Language, Settings, Theme};
use kosh_core::sort::SortBy;
use kosh_core::tabs::ViewMode;
use kosh_core::text::Key as CoreKey;
use kosh_platform::RealFs;

use crate::state::{
    ActiveOp, ClipboardOp, ContextMenuState, ExplorerState, ModalAction, ModalState, OpKind,
    PromptKind, SearchFilter, tab_title, theme_label,
};
use crate::strings::{UiKey, t, tc};
use crate::theme::{
    Colors, DATE_COL_PX, FOOTER_HEIGHT_PX, HEADER_HEIGHT_PX, KIND_COL_PX, PILL_SCROLL_PAD_PX,
    ROW_HEIGHT_PX, SIDEBAR_WIDTH_PX, SIZE_BAR_TRACK_PX, SIZE_BAR_TRACK_SPLIT_PX, SIZE_COL_PX,
    SUM_HEIGHT_PX, TABBAR_HEIGHT_PX, WAYBAR_HEIGHT_PX, ui_font,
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
        DeleteSelected,
        DeletePermanent,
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
        KeyBinding::new(main_key!("t"), NewTab, None),
        KeyBinding::new(main_key!("w"), CloseTab, None),
        KeyBinding::new("ctrl-tab", NextTab, None),
        KeyBinding::new("f3", ToggleSplit, None),
        KeyBinding::new("f6", FocusOtherPane, None),
        KeyBinding::new("f5", CopyToOtherPane, None),
        KeyBinding::new(main_key!("1"), SetListView, None),
        KeyBinding::new(main_key!("2"), SetColumnView, None),
        KeyBinding::new(main_key!("l"), EditPath, None),
        KeyBinding::new(main_key!("f"), SearchHere, None),
        KeyBinding::new(main_key!("shift-f"), SearchEverywhere, None),
        KeyBinding::new("alt-left", GoBack, None),
        KeyBinding::new("alt-right", GoForward, None),
        KeyBinding::new("alt-up", GoUp, None),
        KeyBinding::new("backspace", GoUp, None),
        KeyBinding::new("up", MoveUp, None),
        KeyBinding::new("down", MoveDown, None),
        KeyBinding::new("enter", OpenSelected, None),
        KeyBinding::new("f2", RenameSelected, None),
        KeyBinding::new("delete", DeleteSelected, None),
        KeyBinding::new(main_key!("backspace"), DeleteSelected, None),
        KeyBinding::new("shift-delete", DeletePermanent, None),
        KeyBinding::new(main_key!("shift-backspace"), DeletePermanent, None),
        KeyBinding::new(main_key!(","), ToggleSettings, None),
        KeyBinding::new("escape", DismissOverlay, None),
    ]);
}

pub fn settings_path() -> Option<PathBuf> {
    let base = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support"))
    } else {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share"))
    }?;
    Some(base.join("com.ks.koshexplorer.dev").join("settings.cfg"))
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
    /// Skip real disk reads in synthetic unit/UI tests.
    skip_disk_io: bool,
}

impl KoshWindow {
    pub fn new(
        initial_dir: PathBuf,
        settings: Settings,
        settings_file: Option<PathBuf>,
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
            skip_disk_io: false,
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
            skip_disk_io: true,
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

    fn load_pane(&mut self, right: bool, path: PathBuf, cx: &mut Context<Self>) {
        if self.skip_disk_io {
            self.state.pane_data_mut(right).path = path;
            cx.notify();
            return;
        }
        let sort = self.state.settings.sort;
        let show_hidden = self.state.settings.show_hidden;
        let target = path.clone();

        // Cancel any previous folder-sizing walk for this pane.
        let prev_cancel = if right {
            std::mem::replace(&mut self.right_size_cancel, Arc::new(AtomicBool::new(false)))
        } else {
            std::mem::replace(&mut self.left_size_cancel, Arc::new(AtomicBool::new(false)))
        };
        prev_cancel.store(true, Ordering::Relaxed);
        let size_cancel = if right {
            self.right_size_cancel.clone()
        } else {
            self.left_size_cancel.clone()
        };

        cx.spawn(async move |this, cx| {
            let listed = cx
                .background_executor()
                .spawn(async move { RealFs.list(&target) })
                .await;
            let folders: Vec<(std::ffi::OsString, PathBuf)> = match &listed {
                Ok(entries) => entries
                    .iter()
                    .filter(|e| e.kind == Kind::Folder && !e.cloud_only)
                    .map(|e| (e.name.clone(), path.join(&e.name)))
                    .collect(),
                Err(_) => Vec::new(),
            };
            let _ = this.update(cx, |this, cx| {
                let data = this.state.pane_data_mut(right);
                match listed {
                    Ok(entries) => {
                        data.set_entries(path.clone(), entries, sort, show_hidden);
                    }
                    Err(e) => {
                        data.path = path.clone();
                        data.rows.clear();
                        data.load_error = Some(e.to_string());
                    }
                }
                if this.state.active_view() == ViewMode::Columns && !right {
                    this.refresh_columns_sync();
                }
                cx.notify();
            });

            // Background growing folder sizes (Polish #1): never follows links or cloud placeholders (F7, F16).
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
                    let _ = this.update(cx, |this, cx| {
                        this.state
                            .pane_data_mut(right)
                            .update_folder_size(name, bytes, false);
                        cx.notify();
                    });
                }
                let _ = this.update(cx, |this, cx| {
                    this.state.pane_data_mut(right).mark_sizing_done();
                    cx.notify();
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
        let prev = std::mem::replace(&mut self.search_cancel, Arc::new(AtomicBool::new(false)));
        prev.store(true, Ordering::Relaxed);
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
        let cancel = self.search_cancel.clone();
        self.state.search_running = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let hits = cx
                .background_executor()
                .spawn(async move {
                    let finder = WalkFinder { fs: &RealFs };
                    finder.search(&query, &root, 500, &cancel)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.state.search_hits = hits;
                this.state.search_running = false;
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
                        this.state.active_op = None;
                        let lang = this.state.settings.language;
                        this.state.status_notice = Some(if report.cancelled {
                            t(lang, UiKey::OperationCancelled).into()
                        } else if !report.skipped.is_empty() {
                            t(lang, UiKey::OperationSkipped)
                                .replace("{done}", &report.completed.to_string())
                                .replace("{skipped}", &report.skipped.len().to_string())
                        } else {
                            t(lang, UiKey::OperationDone)
                                .replace("{count}", &report.completed.to_string())
                        });
                        this.reload_active(cx);
                        if this.state.tabs.right.is_some() {
                            let lp = this.state.tabs.left.current().path.clone();
                            let rp = this.state
                                .tabs
                                .right
                                .as_ref()
                                .map(|r| r.current().path.clone());
                            this.load_pane(false, lp, cx);
                            if let Some(rp) = rp {
                                this.load_pane(true, rp, cx);
                            }
                        }
                        cx.notify();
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
            if let ModalState::Prompt { value, .. } = modal {
                let ks = &ev.keystroke;
                if ks.key == "backspace" {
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
                return;
            }
            return;
        }
        if self.state.path_editing {
            let ks = &ev.keystroke;
            if ks.key == "backspace" {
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
            if ks.key == "backspace" {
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
        if self.state.path_editing || self.state.search_open || self.state.modal.is_some() {
            return;
        }
        if self.state.tabs.active_pane_mut().current_mut().go_up() {
            self.reload_active(cx);
        }
    }

    fn on_move_up(&mut self, _: &MoveUp, _: &mut Window, cx: &mut Context<Self>) {
        self.state.active_data_mut().move_cursor(-1);
        cx.notify();
    }

    fn on_move_down(&mut self, _: &MoveDown, _: &mut Window, cx: &mut Context<Self>) {
        self.state.active_data_mut().move_cursor(1);
        cx.notify();
    }

    fn on_open_selected(&mut self, _: &OpenSelected, _: &mut Window, cx: &mut Context<Self>) {
        if self.state.modal.is_some() || self.state.path_editing {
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

    fn on_delete(&mut self, _: &DeleteSelected, _: &mut Window, cx: &mut Context<Self>) {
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
        cx.notify();
    }

    fn on_dismiss(&mut self, _: &DismissOverlay, _: &mut Window, cx: &mut Context<Self>) {
        if self.state.context_menu.take().is_some() {
            cx.notify();
        } else if self.state.modal.is_some() {
            self.answer_modal(ModalAction::Cancel, cx);
        } else if self.state.settings_open {
            self.state.settings_open = false;
            cx.notify();
        } else if self.state.path_editing {
            self.state.path_editing = false;
            cx.notify();
        } else if self.state.search_open {
            self.state.search_open = false;
            self.state.search_query.clear();
            self.state.search_hits.clear();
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
                        .text_size(px(12.))
                        .text_color(c.muted)
                        .px_1()
                        .cursor_pointer()
                        .child("×")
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
                icon_btn("tab-new", "+", t(l, UiKey::Core(CoreKey::NewTab)), false, c).on_click(
                    cx.listener(|this, _, window, cx| this.on_new_tab(&NewTab, window, cx)),
                ),
            )
            .child(div().flex_1())
            .child(
                icon_btn(
                    "settings-btn",
                    "≡",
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
                    row = row.child(div().text_color(c.muted).child("›"));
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
            .child(div().text_color(c.muted).child("⌕"))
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
                icon_btn("nav-back", "←", t(l, UiKey::Back), false, c).on_click(
                    cx.listener(|this, _, window, cx| this.on_go_back(&GoBack, window, cx)),
                ),
            )
            .child(
                icon_btn("nav-fwd", "→", t(l, UiKey::Forward), false, c).on_click(
                    cx.listener(|this, _, window, cx| this.on_go_forward(&GoForward, window, cx)),
                ),
            )
            .child(
                icon_btn("nav-up", "↑", t(l, UiKey::Up), false, c).on_click(
                    cx.listener(|this, _, window, cx| this.on_go_up(&GoUp, window, cx)),
                ),
            )
            .child(center)
            .child(
                icon_btn(
                    "view-list",
                    "▤",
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
                    "▥",
                    t(l, UiKey::ColumnView),
                    view == ViewMode::Columns,
                    c,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.on_set_columns(&SetColumnView, window, cx)
                })),
            )
            .child(
                icon_btn("view-split", "◫", tc(l, CoreKey::SplitPane), split, c).on_click(
                    cx.listener(|this, _, window, cx| {
                        this.on_toggle_split(&ToggleSplit, window, cx)
                    }),
                ),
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
                .cursor_pointer()
                .child(div().text_color(if on { c.accent } else { c.muted }).child("▸"))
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
                .when(d.connected, |el| el.cursor_pointer().hover(|s| s.bg(c.raised)))
                .child(div().truncate().text_size(px(13.)).child(d.label.clone()))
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
                                    .child(
                                        div()
                                            .flex_none()
                                            .text_color(if is_folder { c.accent } else { c.muted })
                                            .child(if is_folder {
                                                "▸"
                                            } else if row.kind == Kind::Link {
                                                "↗"
                                            } else {
                                                "·"
                                            }),
                                    )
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
                                this.state.pane_data_mut(right).select_only(i);
                                if ev.click_count() >= 2 {
                                    if is_folder {
                                        this.navigate_active(full_path.clone(), cx);
                                    } else {
                                        open_with_os(&full_path);
                                    }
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
                    .child(div().flex_1().min_w_0().truncate().child(name))
                    .when(is_folder, |d| d.child(div().text_color(c.muted).child("›")))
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
                                if paused { "▶" } else { "⏸" },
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
                            icon_btn("pill-cancel", "×", tc(l, CoreKey::Cancel), false, c)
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

        let mut panel = div()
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
            )));

        if !ks_items.is_empty() {
            panel = panel.child(div().my_1().h(px(1.)).bg(c.hairline));
            for (i, k) in ks_items.into_iter().enumerate() {
                let lbl = t(l, k);
                panel = panel.child(
                    div()
                        .id(ElementId::Name(format!("ctx-ks-{i}").into()))
                        .role(Role::MenuItem)
                        .aria_label(lbl)
                        .h(px(30.))
                        .px_3()
                        .rounded(px(6.))
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .hover(|s| s.bg(c.raised))
                        .child(lbl)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.state.context_menu = None;
                            cx.notify();
                        })),
                );
            }
        }
        panel = panel.child(div().my_1().h(px(1.)).bg(c.hairline)).child(
            item("ctx-more-sys", t(l, UiKey::MoreFromSystem)).on_click(cx.listener(
                |this, _, _, cx| {
                    this.state.context_menu = None;
                    cx.notify();
                },
            )),
        );
        Some(panel.into_any_element())
    }

    fn render_modal(&self, l: Language, c: Colors, cx: &mut Context<Self>) -> Option<AnyElement> {
        let modal = self.state.modal.as_ref()?;
        let body: Div = match modal {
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
                    .child(div().text_color(c.subtle).child(body_text))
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
                            icon_btn("settings-close", "×", t(l, UiKey::SettingsClose), false, c)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.state.settings_open = false;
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
                        cx.notify();
                    })),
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
            .size_full()
            .bg(c.bg)
            .text_color(c.text)
            .font(ui_font())
            .text_size(px(14.))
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
            .on_action(cx.listener(Self::on_delete))
            .on_action(cx.listener(Self::on_delete_permanent))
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
                    .child(main_area),
            )
            .child(self.render_footer(l, c))
            .children(self.render_progress_pill(l, c, cx))
            .children(self.render_context_menu(l, c, cx))
            .children(self.render_settings(l, c, cx))
            .children(self.render_modal(l, c, cx))
    }
}

fn icon_btn(
    id: &'static str,
    glyph: &'static str,
    label: &'static str,
    active: bool,
    c: Colors,
) -> Stateful<Div> {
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
        .cursor_pointer()
        .child(glyph)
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
    #[cfg(target_os = "macos")]
    {
        let mut out = Vec::new();
        if let Ok(entries) = std::fs::read_dir("/Volumes") {
            for (idx, ent) in entries.flatten().enumerate() {
                let p = ent.path();
                let name = ent.file_name().to_string_lossy().into_owned();
                let free = RealFs.volume(&p).map_or(0, |v| v.free);
                out.push(DriveEntry {
                    id: idx as u64 + 1,
                    label: name,
                    mount: Some(p),
                    total_bytes: free.saturating_mul(2),
                    free_bytes: free,
                    removable: idx > 0,
                    connected: true,
                });
            }
        }
        out
    }
    #[cfg(not(target_os = "macos"))]
    {
        let root = if cfg!(windows) { r"C:\" } else { "/" };
        let p = PathBuf::from(root);
        let free = RealFs.volume(&p).map_or(0, |v| v.free);
        vec![DriveEntry {
            id: 1,
            label: root.into(),
            mount: Some(p),
            total_bytes: free.saturating_mul(2),
            free_bytes: free,
            removable: false,
            connected: true,
        }]
    }
}

fn open_with_os(path: &Path) {
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("/usr/bin/open").arg(path).spawn();
    #[cfg(windows)]
    let _ = std::process::Command::new("cmd")
        .args(["/C", "start", ""])
        .arg(path)
        .spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = std::process::Command::new("xdg-open").arg(path).spawn();
}
