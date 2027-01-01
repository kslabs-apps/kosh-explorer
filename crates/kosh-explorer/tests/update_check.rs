//! Regression tests for the manual "Check for updates" action in Settings (public API).

use kosh_core::settings::{Language, Settings};
use kosh_explorer::strings::{UiKey, t};
use kosh_explorer::updates::{APP_ID, APP_NAME, Answer, Found, Learned, Memory, Status};
use kosh_explorer::window::settings_dir_name;

// issue: KE-002
#[test]
fn ke_002_manual_update_check_has_status_and_keeps_user_switch() {
    // Source (0.0.0) and DEV builds never check releases; a release build starts checking.
    assert_eq!(Status::on_manual_check("0.0.0"), Status::DevBuild);
    assert_eq!(Status::on_manual_check("0.1.0-dev+abc1234"), Status::DevBuild);
    if cfg!(feature = "dev") {
        assert_eq!(Status::on_manual_check("0.1.0"), Status::DevBuild);
        assert_eq!(APP_NAME, "Kosh Explorer DEV");
        assert_eq!(APP_ID, "com.ks.koshexplorer.dev");
        assert_eq!(settings_dir_name("0.1.0"), "com.ks.koshexplorer.dev");
        assert_eq!(settings_dir_name("0.0.0"), "com.ks.koshexplorer.dev");
    } else {
        assert_eq!(Status::on_manual_check("0.1.0"), Status::Checking);
        assert_eq!(APP_NAME, "Kosh Explorer");
        assert_eq!(APP_ID, "com.ks.koshexplorer");
        assert_eq!(settings_dir_name("0.1.0"), "com.ks.koshexplorer");
        assert_eq!(settings_dir_name("0.0.0"), "com.ks.koshexplorer.dev");
    }

    let found = Found { version: "0.2.0".into(), tag: "v0.2.0".into(), ..Found::default() };
    let available = Learned { answer: Answer::Available, at: 7, found: Some(found.clone()), seen: None };
    assert_eq!(Status::after(&available), Status::Available(found.clone()));
    let offline = Learned { answer: Answer::CouldNotCheck, at: 8, found: None, seen: None };
    assert_eq!(Status::after(&offline), Status::CouldNotCheck);
    assert!(Status::Downloading(found).is_busy());

    // A check stores its times in the settings but never flips the automatic switch.
    let mut s = Settings { auto_check_updates: false, ..Settings::default() };
    let mut memory = Memory::from_settings(&s, "0.1.0");
    memory.learn(offline);
    memory.store(&mut s);
    assert_eq!((s.last_update_attempt, s.last_update_success), (Some(8), None));
    assert!(!s.auto_check_updates);

    // The button exists in both languages.
    assert_eq!(t(Language::English, UiKey::SettingsCheckUpdates), "Check for updates");
    assert_eq!(t(Language::Hindi, UiKey::SettingsCheckUpdates), "अपडेट जांचें");
}
