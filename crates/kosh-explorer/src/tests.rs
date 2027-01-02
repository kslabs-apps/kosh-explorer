//! Automated tests for Kosh Explorer Step 4 (`69-kosh-explorer.md` §8).

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use gpui::{Size, TestAppContext, px};
use kosh_core::drives::{format_size, format_sum};
use kosh_core::fsys::{Entry, Kind, ReparseKind};
use kosh_core::ops::{Question, ReadOnlyAction};
use kosh_core::search::SearchScope;
use kosh_core::settings::{Language, Settings, Theme};
use kosh_core::sort::SortBy;
use kosh_core::tabs::ViewMode;
use kosh_core::text::Key as CoreKey;

use crate::state::{ActiveOp, ExplorerState, InstalledKsApps, ModalAction, ModalState, OpKind};
use crate::strings::{UiKey, t, tc};
use crate::theme::Colors;
use crate::window::{KoshWindow, bind_keys};

fn fake_entry(name: &str, kind: Kind, len: u64, modified: i64) -> Entry {
    Entry {
        name: OsString::from(name),
        kind,
        len,
        modified,
        hidden: name.starts_with('.'),
        to_folder: kind == Kind::Folder,
        cloud_only: false,
        readonly: false,
        reparse: ReparseKind::None,
    }
}

#[test]
fn en_hi_strings_have_complete_parity_and_fixed_disk_full_typo() {
    for &key in UiKey::ALL_EXTRA {
        let en = t(Language::English, key);
        let hi = t(Language::Hindi, key);
        assert!(!en.trim().is_empty(), "empty EN for {key:?}");
        assert!(!hi.trim().is_empty(), "empty HI for {key:?}");
    }
    assert_eq!(
        tc(Language::Hindi, CoreKey::DiskFullError),
        "चुने हुए ड्राइव में पर्याप्त जगह नहीं है।"
    );
    assert_eq!(tc(Language::Hindi, CoreKey::QuickAccess), "तुरंत खोलें");
    assert_eq!(tc(Language::Hindi, CoreKey::ColSize), "साइज़");
    assert_eq!(tc(Language::Hindi, CoreKey::KindImages), "तस्वीरें");
    assert_eq!(tc(Language::Hindi, CoreKey::ScopeThisFolder), "इस फ़ोल्डर में");
    assert_eq!(tc(Language::Hindi, CoreKey::ScopeEverywhere), "हर जगह");

    // Verify lang/hi.json matches natural Hindi wording & fixed diskFull wording.
    let hi_json = include_str!("../../../lang/hi.json");
    assert!(hi_json.contains("\"तुरंत खोलें\""));
    assert!(hi_json.contains("\"साइज़\""));
    assert!(hi_json.contains("\"तस्वीरें\""));
    assert!(
        hi_json.contains("चुने हुए ड्राइव में पर्याप्त जगह नहीं है।"),
        "lang/hi.json missing fixed diskFull wording"
    );
    assert!(!hi_json.contains("चुनें हुए ड्राइव"));
}

#[test]
fn polish_items_growing_sizes_and_pill_padding() {
    let mut state = ExplorerState::new(PathBuf::from("/aiDevTest/demo"), Settings::default());
    state.left_data.set_entries(
        PathBuf::from("/aiDevTest/demo"),
        vec![
            fake_entry("Clips", Kind::Folder, 0, 10),
            fake_entry("notes.txt", Kind::File, 1024, 11),
        ],
        state.settings.sort,
        false,
    );

    // Polish #1: folder size is growing until walk finishes; footer sum carries `+`.
    assert!(!state.left_data.sizing_complete);
    let (sz, growing) = state.left_data.effective_size(&state.left_data.rows[0]);
    assert_eq!(sz, 0);
    assert!(growing);
    assert_eq!(format_size(1024, true), "~1.0 KB…");
    assert_eq!(format_sum(1024, false), "1.0 KB+");

    state.left_data.update_folder_size(OsString::from("Clips"), 4096, true);
    assert_eq!(format_size(4096, true), "~4.0 KB…");
    assert_eq!(state.left_data.total_size, 5120);
    state.left_data.mark_sizing_done();
    assert!(state.left_data.sizing_complete);
    assert_eq!(format_sum(5120, true), "5.0 KB");

    // Polish #2: bottom scroll padding applies to single pane, or right pane only in split view.
    assert!(!state.needs_pill_bottom_padding(false));
    assert!(!state.needs_pill_bottom_padding(true));
    state.active_op = Some(ActiveOp {
        kind: OpKind::Copy,
        item_count: 2,
        bytes_done: 100,
        bytes_total: 1000,
        started_at: Instant::now(),
        paused: Arc::new(AtomicBool::new(false)),
        cancel: Arc::new(AtomicBool::new(false)),
    });
    assert!(state.needs_pill_bottom_padding(false), "single pane needs pill padding");
    state.tabs.toggle_split();
    assert!(!state.needs_pill_bottom_padding(false), "left pane does not need pill padding in split");
    assert!(state.needs_pill_bottom_padding(true), "right pane needs pill padding in split");
}

#[test]
fn ks_labs_context_menu_shows_only_installed_apps() {
    let mut state = ExplorerState::new(PathBuf::from("/aiDevTest/demo"), Settings::default());
    state.ks_apps = InstalledKsApps::default();
    assert!(state.ks_context_actions(true, None).is_empty());
    assert!(state.ks_context_actions(false, Some("mp4")).is_empty());

    state.ks_apps = InstalledKsApps {
        karya_code: true,
        agni_forge: false,
        jaiplayer: true,
        potli_zip: true,
    };
    assert_eq!(
        state.ks_context_actions(true, None),
        [UiKey::OpenInKarya, UiKey::PackPotliZip]
    );
    assert_eq!(
        state.ks_context_actions(false, Some("mp4")),
        [UiKey::PlayInJaiPlayer, UiKey::PackPotliZip]
    );
    assert_eq!(
        state.ks_context_actions(false, Some("zip")),
        [UiKey::ExtractPotliZip]
    );
}

#[test]
fn safety_modals_default_to_safe_button_and_block_f14_apply_all() {
    let perm = ModalState::from_question(
        Question::ConfirmPermanentDelete { count: 3, first_name: "a.txt".into(), no_bin: true },
        None,
    );
    assert!(!perm.allows_apply_all());
    assert!(matches!(
        perm,
        ModalState::Question { focused_action: ModalAction::Cancel, .. }
    ));

    let ro = ModalState::from_question(
        Question::ConfirmReadOnly { name: "lock.txt".into(), action: ReadOnlyAction::Replace },
        None,
    );
    assert!(!ro.allows_apply_all(), "F14 must never allow apply-all");
    assert!(matches!(
        ro,
        ModalState::Question { focused_action: ModalAction::Cancel, .. }
    ));

    let conflict = ModalState::from_question(
        Question::Conflict {
            source_name: "a.mp4".into(),
            target_name: "a.mp4".into(),
            same_file: false,
            target_readonly: false,
        },
        None,
    );
    assert!(conflict.allows_apply_all());
    assert!(matches!(
        conflict,
        ModalState::Question { focused_action: ModalAction::KeepBoth, .. }
    ));
}

#[test]
fn bidi_spoofed_file_renders_marker_and_real_kind() {
    let mut state = ExplorerState::new(PathBuf::from("/aiDevTest/demo"), Settings::default());
    state.left_data.set_entries(
        PathBuf::from("/aiDevTest/demo"),
        vec![fake_entry("photo\u{202E}gpj.exe", Kind::File, 42, 0)],
        state.settings.sort,
        false,
    );
    let r = &state.left_data.rows[0];
    assert_eq!(r.display_name, "photo[U+202E]gpj.exe");
    assert_eq!(r.ext.as_deref(), Some("exe"));
    assert_eq!(r.kind_key(), UiKey::Core(CoreKey::KindFile));
}

#[test]
fn tailscale_peer_picker_defaults_off_and_kagaz_strings_present() {
    let defaults = Settings::default();
    assert!(!defaults.tailscale_peer_picker);
    let mut enabled = defaults;
    enabled.tailscale_peer_picker = true;
    assert!(Settings::decode(&enabled.encode()).tailscale_peer_picker);
    // Legacy settings without the key keep it disabled.
    assert!(!Settings::decode("language=hi\n").tailscale_peer_picker);

    for key in [
        UiKey::SettingsTailscalePeerPicker,
        UiKey::KagazTitle,
        UiKey::KagazExportCsv,
        UiKey::TailscaleTitle,
        UiKey::TailscaleUnavailable,
    ] {
        assert!(!t(Language::English, key).is_empty());
        assert!(!t(Language::Hindi, key).is_empty());
    }
}

#[test]
fn theme_palette_has_distinct_light_and_dark_surfaces() {
    let light = Colors::resolve(Theme::Light, true);
    let dark = Colors::resolve(Theme::Dark, false);
    assert!(!light.dark && dark.dark);
    assert_ne!(light.bg, dark.bg);
    assert_ne!(light.accent, dark.accent);
}

#[gpui::test]
fn virtualized_100k_rows_draws_under_80_rows(cx: &mut TestAppContext) {
    cx.update(bind_keys);
    let entries: Vec<Entry> = (0..100_000u32)
        .map(|i| fake_entry(&format!("file-{i:06}.txt"), Kind::File, u64::from(i + 1), 1_700_000_000))
        .collect();
    let (view, cx) = cx.add_window_view(|_window, cx| {
        KoshWindow::new_synthetic(PathBuf::from("/aiDevTest/big"), entries, Settings::default(), cx)
    });
    cx.update(|window, cx| {
        window.resize(Size::new(px(1280.), px(800.)));
        window.draw(cx).clear(cx);
    });
    let drawn = view.read_with(cx, |v, _| v.last_drawn_rows.get());
    assert!(
        drawn > 0 && drawn < 80,
        "expected virtualized list to draw between 1 and 79 rows for 100k files, drew {drawn}"
    );
}

#[gpui::test]
fn keyboard_navigation_tabs_split_search_and_type_to_jump(cx: &mut TestAppContext) {
    cx.update(bind_keys);
    let entries = vec![
        fake_entry("Alpha", Kind::Folder, 0, 10),
        fake_entry("Beta", Kind::Folder, 0, 11),
        fake_entry("notes.md", Kind::File, 200, 12),
        fake_entry("zebra.txt", Kind::File, 500, 13),
    ];
    let (view, cx) = cx.add_window_view(|window, cx| {
        let v = KoshWindow::new_synthetic(
            PathBuf::from("/aiDevTest/nav"),
            entries,
            Settings::default(),
            cx,
        );
        window.focus(&v.focus, cx);
        v
    });
    cx.update(|window, cx| {
        window.resize(Size::new(px(1280.), px(800.)));
        window.draw(cx).clear(cx);
    });

    // Focus starts on root.
    assert!(cx.update(|window, cx| window.focused(cx).is_some()));
    assert_eq!(view.read_with(cx, |v, _| v.state.tabs.left.tabs.len()), 1);

    let mod_key = if cfg!(target_os = "macos") { "cmd" } else { "ctrl" };

    // Ctrl/Cmd+T adds a tab; Ctrl+Tab switches; Ctrl/Cmd+W closes.
    cx.simulate_keystrokes(&format!("{mod_key}-t"));
    assert_eq!(view.read_with(cx, |v, _| v.state.tabs.left.tabs.len()), 2);
    cx.simulate_keystrokes("ctrl-tab");
    assert_eq!(view.read_with(cx, |v, _| v.state.tabs.left.active), 0);
    cx.simulate_keystrokes(&format!("{mod_key}-w"));
    assert_eq!(view.read_with(cx, |v, _| v.state.tabs.left.tabs.len()), 1);

    // F3 opens dual pane; F6 toggles active pane; F3 closes dual pane.
    cx.simulate_keystrokes("f3");
    assert!(view.read_with(cx, |v, _| v.state.tabs.right.is_some() && v.state.tabs.right_focused));
    cx.simulate_keystrokes("f6");
    assert!(view.read_with(cx, |v, _| !v.state.tabs.right_focused));
    cx.simulate_keystrokes("f3");
    assert!(view.read_with(cx, |v, _| v.state.tabs.right.is_none()));

    // Ctrl+2 switches to Column view, Ctrl+1 returns to List view.
    cx.simulate_keystrokes(&format!("{mod_key}-2"));
    assert_eq!(view.read_with(cx, |v, _| v.state.active_view()), ViewMode::Columns);
    cx.simulate_keystrokes(&format!("{mod_key}-1"));
    assert_eq!(view.read_with(cx, |v, _| v.state.active_view()), ViewMode::List);

    // Down/Up move cursor; typing jumps to prefix.
    cx.simulate_keystrokes("down");
    assert_eq!(view.read_with(cx, |v, _| v.state.left_data.cursor), 1);
    cx.simulate_keystrokes("up");
    assert_eq!(view.read_with(cx, |v, _| v.state.left_data.cursor), 0);
    view.update(cx, |v, _| {
        let idx = v.state.type_jump_char('z');
        assert_eq!(idx, Some(3));
    });

    // Polish #3: Ctrl+F -> ThisFolder, Ctrl+Shift+F -> Everywhere, Escape closes.
    cx.simulate_keystrokes(&format!("{mod_key}-f"));
    assert!(view.read_with(cx, |v, _| v.state.search_open && v.state.search_scope == SearchScope::ThisFolder));
    cx.simulate_keystrokes(&format!("{mod_key}-shift-f"));
    assert!(view.read_with(cx, |v, _| v.state.search_open && v.state.search_scope == SearchScope::Everywhere));
    cx.simulate_keystrokes("escape");
    assert!(view.read_with(cx, |v, _| !v.state.search_open));

    // Ctrl+L enters path editing, Escape exits.
    cx.simulate_keystrokes(&format!("{mod_key}-l"));
    assert!(view.read_with(cx, |v, _| v.state.path_editing));
    cx.simulate_keystrokes("escape");
    assert!(view.read_with(cx, |v, _| !v.state.path_editing));

    // Sort toggling works cleanly.
    view.update(cx, |v, _| v.state.toggle_sort(SortBy::Size));
    assert_eq!(view.read_with(cx, |v, _| v.state.settings.sort.by), SortBy::Size);
    assert!(view.read_with(cx, |v, _| v.state.settings.sort.descending));
    assert_eq!(
        view.read_with(cx, |v, _| v.state.left_data.rows[0].display_name.clone()),
        "zebra.txt"
    );

    // Quick-open palette (Cmd/Ctrl+P) & Space Quick-Preview toggle cleanly.
    cx.simulate_keystrokes(&format!("{mod_key}-p"));
    assert!(view.read_with(cx, |v, _| v.state.quick_open));
    cx.simulate_keystrokes("escape");
    assert!(view.read_with(cx, |v, _| !v.state.quick_open));

    cx.simulate_keystrokes("space");
    assert!(view.read_with(cx, |v, _| v.state.preview_open));
    cx.simulate_keystrokes("escape");
    assert!(view.read_with(cx, |v, _| !v.state.preview_open));
}

#[test]
fn indexed_folder_sizes_apply_instantly_and_typography_constants_meet_hindi_floor() {
    use crate::theme::{BODY_LINE, COMPACT_LINE, ROW_HEIGHT_PX};
    const {
        assert!(COMPACT_LINE >= 1.40);
        assert!(BODY_LINE >= 1.55);
        assert!(ROW_HEIGHT_PX >= 34.0);
    }

    let mut state = ExplorerState::new(PathBuf::from("/aiDevTest/indexed"), Settings::default());
    state.left_data.set_entries(
        PathBuf::from("/aiDevTest/indexed"),
        vec![
            fake_entry("Videos", Kind::Folder, 0, 10),
            fake_entry("notes.txt", Kind::File, 100, 11),
        ],
        state.settings.sort,
        false,
    );
    assert!(!state.left_data.sizing_complete);
    state
        .left_data
        .apply_indexed_folder_sizes(vec![(OsString::from("Videos"), 1_048_576)]);
    assert!(state.left_data.indexed_sizes);
    assert!(state.left_data.sizing_complete);
    assert_eq!(
        state.left_data.effective_size(&state.left_data.rows[0]),
        (1_048_576, false)
    );
    assert_eq!(state.left_data.max_size, 1_048_576);
    assert_eq!(state.left_data.total_size, 1_048_676);
}

// Manual "Check for updates" in Settings with inline status, EN + HI.
// issue: KE-002
#[gpui::test]
fn settings_check_for_updates_shows_inline_status(cx: &mut TestAppContext) {
    use crate::updates::{Found, Status};
    use crate::window::update_status_line;

    cx.update(bind_keys);
    let (view, cx) = cx.add_window_view(|_window, cx| {
        KoshWindow::new_synthetic(PathBuf::from("/aiDevTest/upd"), Vec::new(), Settings::default(), cx)
    });
    view.update(cx, |v, _| v.state.settings_open = true);
    cx.update(|window, cx| {
        window.resize(Size::new(px(1280.), px(800.)));
        window.draw(cx).clear(cx);
    });

    // Test builds are 0.0.0 (source/DEV): the check never reaches the network.
    view.update(cx, |v, cx| v.check_for_updates(cx));
    assert_eq!(view.read_with(cx, |v, _| v.update_status.clone()), Status::DevBuild);
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let found = Found { version: "0.2.0".into(), tag: "v0.2.0".into(), ..Found::default() };
    view.update(cx, |v, _| v.update_status = Status::Available(found.clone()));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    // A busy state blocks a second check.
    view.update(cx, |v, cx| {
        v.update_status = Status::Downloading(found.clone());
        v.check_for_updates(cx);
    });
    assert_eq!(view.read_with(cx, |v, _| v.update_status.clone()), Status::Downloading(found.clone()));

    let all = [
        Status::DevBuild,
        Status::Checking,
        Status::UpToDate,
        Status::Available(found.clone()),
        Status::CouldNotCheck,
        Status::Downloading(found.clone()),
        Status::Installing,
        Status::InstallFailed(found.clone()),
    ];
    for lang in [Language::English, Language::Hindi] {
        assert_eq!(update_status_line(lang, &Status::Idle), (None, false));
        for s in &all {
            let (line, warn) = update_status_line(lang, s);
            let line = line.expect("every non-idle status has a line");
            assert!(!line.contains('{'), "unfilled placeholder in {line}");
            assert!(!line.contains("अनुमति"));
            assert_eq!(warn, matches!(s, Status::CouldNotCheck | Status::InstallFailed(_)));
        }
        assert!(update_status_line(lang, &Status::Available(found.clone())).0.unwrap().contains("0.2.0"));
    }
    assert_eq!(t(Language::Hindi, UiKey::SettingsCheckUpdates), "अपडेट जांचें");
    let en = include_str!("../../../lang/en.json");
    let hi = include_str!("../../../lang/hi.json");
    for key in ["settings.checkUpdates", "updates.upToDate", "updates.install", "updates.installFailed"] {
        assert!(en.contains(key) && hi.contains(key), "{key} missing from lang/*.json");
    }
}

// Offline Spec 96 "Note an issue or idea" form in Settings + EN/HI strings.
// issue: S96-KE
#[gpui::test]
fn settings_note_form_saves_offline_user_note(cx: &mut TestAppContext) {
    use crate::ledger::{self, NoteKind, NoteStatus, UserNotesJournal};

    let tmp = std::env::temp_dir().join(format!("kosh-ui-note-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let cfg = tmp.join("settings.cfg");

    cx.update(bind_keys);
    let (view, cx) = cx.add_window_view(|_window, cx| {
        let mut w = KoshWindow::new_synthetic(
            PathBuf::from("/aiDevTest/ledger"),
            Vec::new(),
            Settings::default(),
            cx,
        );
        w.settings_file = Some(cfg.clone());
        w.state.settings_open = true;
        w
    });

    cx.update(|window, cx| {
        window.resize(Size::new(px(1280.), px(800.)));
        window.draw(cx).clear(cx);
    });

    view.update(cx, |v, cx| {
        v.state.note_kind = NoteKind::Idea;
        v.state.note_text = "Keyboard shortcut for split view".into();
        v.submit_user_note(cx);
    });

    assert_eq!(
        view.read_with(cx, |v, _| v.state.note_status),
        Some((UiKey::SettingsNoteSaved, false))
    );
    assert!(view.read_with(cx, |v, _| v.state.note_text.is_empty()));

    let reloaded = UserNotesJournal::load(&ledger::ledger_dir(&tmp)).unwrap();
    assert_eq!(reloaded.entries.len(), 1);
    assert_eq!(reloaded.entries[0].kind, NoteKind::Idea);
    assert_eq!(reloaded.entries[0].status, NoteStatus::Open);
    assert_eq!(reloaded.entries[0].app, "kosh-explorer");
    assert_eq!(reloaded.entries[0].screen_id, "settings");
    assert_eq!(reloaded.entries[0].text, "Keyboard shortcut for split view");

    // Verify EN/HI parity for note UI keys.
    assert_eq!(t(Language::English, UiKey::SettingsNoteTitle), "Note an issue or idea");
    assert_eq!(t(Language::Hindi, UiKey::SettingsNoteTitle), "दिक्कत या सुझाव लिखें");
    let en = include_str!("../../../lang/en.json");
    let hi = include_str!("../../../lang/hi.json");
    for key in [
        "settings.noteTitle",
        "settings.noteBug",
        "settings.noteUxPolish",
        "settings.noteIdea",
        "settings.notePlaceholder",
        "settings.noteSave",
        "settings.noteSaved",
        "settings.noteError",
    ] {
        assert!(en.contains(key) && hi.contains(key), "{key} missing from lang/*.json");
    }

    let _ = std::fs::remove_dir_all(&tmp);
}

// A1: selection and cursor stay pinned to filename across size/indexed/manual sorts.
// issue: KE-003
#[test]
fn ke_003_selection_and_cursor_follow_filename_across_size_sorts() {
    let dir = PathBuf::from("/aiDevTest/sort-remap");
    let mut state = ExplorerState::new(dir.clone(), Settings::default());
    let mut sort = state.settings.sort;
    sort.by = SortBy::Size;
    sort.descending = true;
    state.settings.sort = sort;

    state.left_data.set_entries(
        dir.clone(),
        vec![
            fake_entry("Alpha", Kind::Folder, 0, 10),
            fake_entry("Beta", Kind::Folder, 0, 11),
            fake_entry("big.txt", Kind::File, 1_000, 12),
            fake_entry("small.txt", Kind::File, 10, 13),
        ],
        sort,
        false,
    );

    // Before sizing finishes, folders have size 0, so order is: big.txt (0), small.txt (1), Alpha (2), Beta (3).
    let small_idx = state
        .left_data
        .rows
        .iter()
        .position(|r| r.os_name == "small.txt")
        .unwrap();
    let alpha_idx = state
        .left_data
        .rows
        .iter()
        .position(|r| r.os_name == "Alpha")
        .unwrap();
    state.left_data.selected.clear();
    state.left_data.selected.insert(small_idx);
    state.left_data.cursor = alpha_idx;

    // mark_sizing_done reorders rows so Alpha (5000) and Beta (2000) jump ahead of big.txt & small.txt.
    state
        .left_data
        .update_folder_size(OsString::from("Alpha"), 5_000, true);
    state
        .left_data
        .update_folder_size(OsString::from("Beta"), 2_000, true);
    state.left_data.mark_sizing_done();
    assert_eq!(state.left_data.selected_paths(), vec![dir.join("small.txt")]);
    assert_eq!(state.left_data.rows[state.left_data.cursor].os_name, "Alpha");

    // apply_indexed_folder_sizes reorders rows again (Beta becomes largest).
    state.left_data.apply_indexed_folder_sizes(vec![
        (OsString::from("Alpha"), 50),
        (OsString::from("Beta"), 9_000),
    ]);
    assert_eq!(state.left_data.selected_paths(), vec![dir.join("small.txt")]);
    assert_eq!(state.left_data.rows[state.left_data.cursor].os_name, "Alpha");

    // toggle_sort reorders rows by Name while keeping selection and cursor on the same filenames.
    state.toggle_sort(SortBy::Name);
    assert_eq!(state.left_data.selected_paths(), vec![dir.join("small.txt")]);
    assert_eq!(state.left_data.rows[state.left_data.cursor].os_name, "Alpha");
}

// A2: file-list shortcuts (especially delete) must not fire while typing in inputs/overlays.
// issue: KE-004
#[gpui::test]
fn ke_004_delete_and_list_shortcuts_do_not_fire_in_text_inputs(cx: &mut TestAppContext) {
    cx.update(bind_keys);
    let entries = vec![
        fake_entry("important.txt", Kind::File, 128, 10),
        fake_entry("other.txt", Kind::File, 64, 11),
    ];
    let (view, cx) = cx.add_window_view(|window, cx| {
        let mut v = KoshWindow::new_synthetic(
            PathBuf::from("/aiDevTest/keys"),
            entries,
            Settings::default(),
            cx,
        );
        v.state.left_data.select_only(0);
        window.focus(&v.focus, cx);
        v
    });
    let redraw = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, cx| {
            window.resize(Size::new(px(1280.), px(800.)));
            window.draw(cx).clear(cx);
        });
    };
    redraw(cx);

    let mod_key = if cfg!(target_os = "macos") { "cmd" } else { "ctrl" };

    // 1. Rename prompt: Delete / Cmd+Backspace / Shift+Delete / Space must never start a delete job.
    cx.simulate_keystrokes("f2");
    redraw(cx);
    assert!(view.read_with(cx, |v, _| v.state.modal.is_some()));
    cx.simulate_keystrokes(&format!("delete {mod_key}-backspace shift-delete space"));
    redraw(cx);
    assert!(
        view.read_with(cx, |v, _| v.state.active_op.is_none()),
        "delete key in rename prompt must not start a delete operation"
    );
    assert!(view.read_with(cx, |v, _| matches!(
        &v.state.modal,
        Some(ModalState::Prompt { value, .. }) if value == "important.txt "
    )));
    cx.simulate_keystrokes("escape");
    redraw(cx);

    // 2. Search bar: Delete / Cmd+Backspace / Shift+Delete / Space / Backspace must never delete or navigate.
    cx.simulate_keystrokes(&format!("{mod_key}-f"));
    redraw(cx);
    assert!(view.read_with(cx, |v, _| v.state.search_open));
    cx.simulate_keystrokes(&format!("a space delete {mod_key}-backspace shift-delete backspace"));
    redraw(cx);
    assert!(
        view.read_with(cx, |v, _| v.state.active_op.is_none()),
        "delete key in search bar must not start a delete operation"
    );
    assert!(view.read_with(cx, |v, _| v.state.search_open));
    assert_eq!(view.read_with(cx, |v, _| v.state.search_query.clone()), "a");
    cx.simulate_keystrokes("escape");
    redraw(cx);

    // 3. Path bar & Quick-Open: Delete shortcuts must never start a delete operation.
    cx.simulate_keystrokes(&format!("{mod_key}-l"));
    redraw(cx);
    cx.simulate_keystrokes(&format!("delete {mod_key}-backspace shift-delete"));
    redraw(cx);
    assert!(
        view.read_with(cx, |v, _| v.state.active_op.is_none()),
        "delete key in path bar must not start a delete operation"
    );
    cx.simulate_keystrokes("escape");
    redraw(cx);

    cx.simulate_keystrokes(&format!("{mod_key}-p"));
    redraw(cx);
    cx.simulate_keystrokes(&format!("delete {mod_key}-backspace shift-delete"));
    redraw(cx);
    assert!(
        view.read_with(cx, |v, _| v.state.active_op.is_none()),
        "delete key in quick-open must not start a delete operation"
    );

    // Direct action dispatch while overlay is active must also be refused by handlers.
    cx.update(|window, cx| {
        window.dispatch_action(Box::new(crate::window::DeleteSelected), cx);
        window.dispatch_action(Box::new(crate::window::DeletePermanent), cx);
    });
    assert!(
        view.read_with(cx, |v, _| v.state.active_op.is_none()),
        "direct DeleteSelected/DeletePermanent dispatch in overlay must be refused"
    );
}

// B1: Windows file open & terminal launch never pass paths through `cmd /C start` or `/K cd /D`.
// issue: KE-007
#[test]
fn ke_007_windows_open_and_terminal_avoid_cmd_start_shell_metachars() {
    use std::path::Path;
    for raw in [
        r"C:\tmp\a&calc.txt",
        r"C:\tmp\%TEMP%\doc.txt",
        r"C:\tmp\a^b.txt",
    ] {
        let p = Path::new(raw);
        let open = kosh_platform::windows_shell_open_spec(p);
        assert_eq!(open.operation, "open");
        assert_eq!(open.file, p);
        assert!(open.parameters.is_none());
        assert_eq!(open.show_cmd, kosh_platform::SW_SHOWNORMAL);

        let term = kosh_platform::windows_terminal_spec(p);
        assert_eq!(term.program, "cmd.exe");
        assert!(term.args.is_empty(), "must never pass /C start or /K cd /D: {:?}", term.args);
        assert_eq!(term.current_dir, p);
        assert_eq!(term.creation_flags, kosh_platform::CREATE_NEW_CONSOLE);
        assert_eq!(term.creation_flags, 0x0000_0010);
    }
}

// A7: real error paths write anonymized EventCodes into fault-journal.jsonl (no paths/filenames).
// issue: KE-008
#[gpui::test]
fn ke_008_real_error_paths_write_anonymized_fault_journal(cx: &mut TestAppContext) {
    use crate::ledger::{self, EventCode, FAULT_JOURNAL_FILE, FaultJournal};
    use kosh_core::drives::WatchEvent;
    use kosh_core::ops::{self, Answer, Job};
    use kosh_platform::RealFs;

    let tmp = std::env::temp_dir().join(format!("kosh-a7-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let cfg = tmp.join("settings.cfg");
    let target_dir = tmp.join("secret-folder-name");
    std::fs::create_dir_all(&target_dir).unwrap();

    cx.update(bind_keys);
    let (view, cx) = cx.add_window_view(|_window, cx| {
        let mut w = KoshWindow::new_synthetic(
            target_dir.clone(),
            Vec::new(),
            Settings::default(),
            cx,
        );
        w.settings_file = Some(cfg.clone());
        w
    });

    // 1. Trigger a real invalid-name error via ops::run(&RealFs, CreateFolder) -> finish_job_report.
    let cancel = AtomicBool::new(false);
    let invalid_report = ops::run(
        &RealFs,
        Job::CreateFolder {
            parent: target_dir.clone(),
            name: "bad/name-secret.txt".into(),
            windows_rules: false,
        },
        &cancel,
        &mut |_| Answer::Cancel,
        &mut |_| true,
    );
    assert_eq!(invalid_report.skipped.len(), 1);
    view.update(cx, |v, cx| v.finish_job_report(invalid_report, cx));

    // 2. Trigger a real watcher-overflow event.
    view.update(cx, |v, cx| v.handle_watch_event(WatchEvent::Overflow(7), cx));

    // 3. Trigger a real PermissionDenied error on Unix by trying to delete/create inside a read-only dir.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let locked = target_dir.join("locked-dir");
        std::fs::create_dir_all(&locked).unwrap();
        let prev = std::fs::metadata(&locked).unwrap().permissions();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();
        let perm_report = ops::run(
            &RealFs,
            Job::CreateFolder {
                parent: locked.clone(),
                name: "child-secret".into(),
                windows_rules: false,
            },
            &cancel,
            &mut |_| Answer::Cancel,
            &mut |_| true,
        );
        std::fs::set_permissions(&locked, prev).unwrap();
        if !perm_report.skipped.is_empty() {
            view.update(cx, |v, cx| v.finish_job_report(perm_report, cx));
        }
    }

    let jpath = ledger::ledger_dir(&tmp).join(FAULT_JOURNAL_FILE);
    assert!(jpath.is_file(), "expected real fault journal file at {}", jpath.display());
    let raw = std::fs::read_to_string(&jpath).unwrap();
    assert!(!raw.contains("secret-folder-name"), "journal leaked folder name: {raw}");
    assert!(!raw.contains("bad/name-secret.txt"), "journal leaked filename: {raw}");
    assert!(!raw.contains("child-secret"), "journal leaked child name: {raw}");

    let loaded = FaultJournal::load(&ledger::ledger_dir(&tmp), ledger::now_unix_secs()).unwrap();
    let codes: Vec<EventCode> = loaded.entries.iter().map(|e| e.code).collect();
    assert!(codes.contains(&EventCode::OpInvalidName), "missing OpInvalidName in {codes:?}");
    assert!(
        codes.contains(&EventCode::WatchOverflowRescan),
        "missing WatchOverflowRescan in {codes:?}"
    );
    #[cfg(unix)]
    assert!(
        codes.contains(&EventCode::OpPermissionDenied) || std::env::var_os("USER").is_some_and(|u| u == "root"),
        "missing OpPermissionDenied in {codes:?}"
    );

    // Off switch stops recording real errors.
    let before = loaded.entries.len();
    view.update(cx, |v, cx| {
        v.state.settings.journal_enabled = false;
        v.handle_watch_event(WatchEvent::Overflow(8), cx);
    });
    let after = FaultJournal::load(&ledger::ledger_dir(&tmp), ledger::now_unix_secs()).unwrap();
    assert_eq!(after.entries.len(), before);

    let _ = std::fs::remove_dir_all(&tmp);
}

// issue: KE-012
#[test]
fn ke_012_s2_finish_job_report_notice_shows_renamed_and_skipped_counts() {
    use crate::window::format_job_report_notice;
    use kosh_core::ops::{RenamedItem, Report, SkipReason, SkippedItem};

    let renamed = vec![
        RenamedItem {
            source: PathBuf::from("/s1/a.txt"),
            from: PathBuf::from("/dst/a.txt"),
            to: PathBuf::from("/dst/a (2).txt"),
        },
        RenamedItem {
            source: PathBuf::from("/s2/a.txt"),
            from: PathBuf::from("/dst/a.txt"),
            to: PathBuf::from("/dst/a (3).txt"),
        },
    ];
    let skipped = vec![SkippedItem {
        path: PathBuf::from("/s3/lock.txt"),
        reason: SkipReason::InUse,
    }];

    // Normal done.
    let done_rep = Report { completed: 3, ..Report::default() };
    assert_eq!(format_job_report_notice(Language::English, &done_rep), "Done (3 item(s)).");
    assert_eq!(format_job_report_notice(Language::Hindi, &done_rep), "पूरा हुआ (3 आइटम)।");

    // Completed with renamed files.
    let ren_rep = Report { completed: 4, renamed: renamed.clone(), ..Report::default() };
    assert_eq!(
        format_job_report_notice(Language::English, &ren_rep),
        "4 completed (2 saved under a new name)."
    );
    assert_eq!(
        format_job_report_notice(Language::Hindi, &ren_rep),
        "4 पूरा हुआ (2 नए नाम से सेव हुए)।"
    );

    // Completed with skipped only.
    let skip_rep = Report { completed: 2, skipped: skipped.clone(), ..Report::default() };
    assert_eq!(format_job_report_notice(Language::English, &skip_rep), "Done (2 ok, 1 skipped).");
    assert_eq!(
        format_job_report_notice(Language::Hindi, &skip_rep),
        "पूरा हुआ (2 ठीक, 1 छोड़े गए)।"
    );

    // Completed with both skipped and renamed.
    let both_rep = Report { completed: 2, skipped, renamed, ..Report::default() };
    assert_eq!(
        format_job_report_notice(Language::English, &both_rep),
        "2 completed, 1 skipped (2 saved under a new name)."
    );
    assert_eq!(
        format_job_report_notice(Language::Hindi, &both_rep),
        "2 पूरा हुआ, 1 छोड़े गए (2 नए नाम से सेव हुए)।"
    );

    // Cancelled overrides counts.
    let cancel_rep = Report { cancelled: true, completed: 1, ..Report::default() };
    assert_eq!(format_job_report_notice(Language::English, &cancel_rep), "Operation cancelled.");
    assert_eq!(format_job_report_notice(Language::Hindi, &cancel_rep), "काम रद्द किया गया।");
}
