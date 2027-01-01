use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use ks_utility::app_update::manifest::MANIFEST_URL;
use ks_utility::app_update::signature;

use super::*;

const MAC: Option<Platform> = Some(Platform::MacosArm64);
const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SUMS: &str =
    "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  kosh-explorer-v0.2.0-macos-arm64.dmg\n";
const BASE: &str = "https://github.com/kslabs-apps/kosh-explorer/releases/download/v0.2.0/";

#[derive(Default)]
struct FakeNet {
    bodies: Mutex<HashMap<String, Vec<u8>>>,
    asked: Mutex<Vec<String>>,
    etag: Mutex<Option<String>>,
}

impl FakeNet {
    fn put(&self, url: &str, body: impl Into<Vec<u8>>) {
        self.bodies.lock().unwrap().insert(url.into(), body.into());
    }

    #[cfg(not(feature = "dev"))]
    fn asked(&self) -> Vec<String> {
        std::mem::take(&mut *self.asked.lock().unwrap())
    }
}

impl Net for FakeNet {
    fn page(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        max: usize,
        _progress: &Progress,
    ) -> Result<Page, NetError> {
        self.asked.lock().unwrap().push(url.into());
        let body = self
            .bodies
            .lock()
            .unwrap()
            .get(url)
            .cloned()
            .ok_or_else(|| NetError::Io("offline".into()))?;
        assert!(body.len() <= max);
        let etag = self.etag.lock().unwrap().clone();
        let named = headers
            .iter()
            .find(|(k, _)| *k == "If-None-Match")
            .map(|(_, v)| *v);
        if named.is_some() && named == etag.as_deref() {
            return Ok(Page::not_modified(etag));
        }
        Ok(Page { status: 200, body, etag, retry_after: None, unchanged: false })
    }

    fn download(
        &self,
        url: &str,
        to: &Path,
        _resume_from: u64,
        most: u64,
        progress: &Progress,
    ) -> Result<DownloadResult, NetError> {
        let page = self.page(url, &[], most as usize, progress)?;
        progress.set_percent(100);
        std::fs::write(to, &page.body).map_err(|e| NetError::Io(e.to_string()))?;
        Ok(DownloadResult { bytes: page.body.len() as u64, resumed: false, restarted: false })
    }
}

fn manifest_with_v020() -> FakeNet {
    let net = FakeNet::default();
    let entry = |asset: &str| {
        format!(
            r#"{{"version":"0.2.0","tag":"v0.2.0","asset":"{asset}","sha256":"{SHA_A}"}}"#
        )
    };
    let app = format!(
        r#"{{"app":{{"macos":{},"windows":{}}},"summary":["Signed updates"]}}"#,
        entry("kosh-explorer-v0.2.0-macos-arm64.dmg"),
        entry("kosh-explorer-v0.2.0-windows-x64.msi"),
    );
    net.put(
        MANIFEST_URL,
        format!(r#"{{"schema":1,"generated":"2026-12-31T12:00:00Z","apps":{{"kosh-explorer":{app}}}}}"#),
    );
    net.put(&format!("{BASE}SHA256SUMS"), SUMS);
    net.put(&format!("{BASE}SHA256SUMS.sig"), "invalid-signature");
    net.put(
        &format!("{BASE}kosh-explorer-v0.2.0-macos-arm64.dmg"),
        b"not-a-real-dmg",
    );
    net
}

fn at(hours: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000 + hours * 3600)
}

#[cfg(not(feature = "dev"))]
#[test]
fn dev_build_never_checks_and_trust_uses_suite_keys() {
    assert!(is_dev_build("0.0.0"));
    assert!(is_dev_build("0.1.0-dev+abc1234"));
    assert!(is_dev_build("not-a-version"));
    assert!(!is_dev_build("0.1.0"));
    assert_eq!(APP_NAME, "Kosh Explorer");
    assert_eq!(APP_ID, "com.ks.koshexplorer");
    assert_eq!(crate::window::settings_dir_name("0.0.0"), "com.ks.koshexplorer.dev");
    assert_eq!(crate::window::settings_dir_name("0.1.0-dev+abc1234"), "com.ks.koshexplorer.dev");
    assert_eq!(crate::window::settings_dir_name("0.1.0"), "com.ks.koshexplorer");

    let off = Memory::default();
    assert!(!off.is_due("0.1.0", at(0)));
    let on = Memory { automatic: true, ..Memory::default() };
    assert!(on.is_due("0.1.0", at(0)));
    assert!(!on.is_due("0.0.0", at(0)));
    assert!(!on.is_due("0.1.0-dev+123", at(0)));

    let t = trust();
    assert_eq!(t.bundle_id, "com.ks.koshexplorer");
    assert_eq!(t.public_keys.len(), signature::SUITE_PUBLIC_KEYS.len());
    assert_eq!(repo().latest_release_page_url(), "https://github.com/kslabs-apps/kosh-explorer/releases/latest");
}

#[cfg(feature = "dev")]
#[test]
fn dev_feature_forces_dev_identity_even_for_release_version() {
    assert!(is_dev_build("0.0.0"));
    assert!(is_dev_build("0.1.0-dev+abc1234"));
    assert!(is_dev_build("not-a-version"));
    assert!(is_dev_build("0.1.0"));
    assert_eq!(APP_NAME, "Kosh Explorer DEV");
    assert_eq!(APP_ID, "com.ks.koshexplorer.dev");
    assert_eq!(crate::window::settings_dir_name("0.0.0"), "com.ks.koshexplorer.dev");
    assert_eq!(crate::window::settings_dir_name("0.1.0"), "com.ks.koshexplorer.dev");

    let on = Memory { automatic: true, ..Memory::default() };
    assert!(!on.is_due("0.1.0", at(0)));
    assert!(!on.is_due("0.0.0", at(0)));
    assert_eq!(Status::on_manual_check("0.1.0"), Status::DevBuild);

    let t = trust();
    assert_eq!(t.bundle_id, "com.ks.koshexplorer.dev");
    assert_eq!(t.public_keys.len(), signature::SUITE_PUBLIC_KEYS.len());
}

#[cfg(not(feature = "dev"))]
#[test]
fn check_finds_update_and_honors_backoff_and_etag() {
    let net = manifest_with_v020();
    *net.etag.lock().unwrap() = Some("\"v1\"".into());
    let mut mem = Memory { automatic: true, ..Memory::default() };

    let learned = check(&net, &mem, "0.1.0", MAC, false, at(0));
    assert_eq!(learned.answer, Answer::Available);
    assert_eq!(learned.found.as_ref().map(|f| f.version.as_str()), Some("0.2.0"));
    assert_eq!(
        learned.seen.as_ref().map(|s| s.etag.as_str()),
        Some("\"v1\"")
    );
    mem.learn(learned);
    assert!(!mem.is_due("0.1.0", at(71)));
    assert!(mem.is_due("0.1.0", at(73)));

    // 304 keeps the known offer.
    let rechecked = check(&net, &mem, "0.1.0", MAC, false, at(73));
    assert_eq!(rechecked.answer, Answer::Available);
    assert_eq!(rechecked.found.as_ref().map(|f| f.version.as_str()), Some("0.2.0"));

    // Offline automatic check backs off for 1 day and keeps known update.
    let offline = FakeNet::default();
    let failed = check(&offline, &mem, "0.1.0", MAC, false, at(80));
    assert_eq!(failed.answer, Answer::CouldNotCheck);
    assert_eq!(offline.asked(), vec![MANIFEST_URL.to_owned()]);
    mem.learn(failed);
    assert!(mem.known("0.1.0").is_some());
    assert!(!mem.is_due("0.1.0", at(103)));
    assert!(mem.is_due("0.1.0", at(105)));

    // Already on 0.2.0 -> up to date.
    assert_eq!(check(&net, &mem, "0.2.0", MAC, true, at(0)).answer, Answer::UpToDate);
}

#[test]
fn download_refuses_bad_signature_and_tampered_known_offer() {
    let net = manifest_with_v020();
    let found = Found {
        version: "0.2.0".into(),
        tag: "v0.2.0".into(),
        asset: "kosh-explorer-v0.2.0-macos-arm64.dmg".into(),
        sha256: Some(SHA_A.into()),
        summary: vec![],
    };
    let dir = std::env::temp_dir().join(format!("kosh-upd-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let keys: Vec<String> = signature::SUITE_PUBLIC_KEYS.iter().map(|k| (*k).to_owned()).collect();
    let err = download(&net, &found, &dir, &keys, &Progress::new()).unwrap_err();
    assert_eq!(err, Trouble::NotVerified);
    let _ = std::fs::remove_dir_all(&dir);

    let bad_mem = Memory {
        found: Some(Found {
            version: "9.0.0".into(),
            tag: "../escape".into(),
            asset: "kosh-explorer-v9.0.0-macos-arm64.dmg".into(),
            sha256: None,
            summary: vec![],
        }),
        ..Memory::default()
    };
    assert!(bad_mem.known("0.1.0").is_none());
}

#[test]
fn unsigned_install_is_refused_and_seen_validates_etag() {
    let dummy = std::env::temp_dir().join("kosh-unsigned.dmg");
    let v = Verified {
        file: dummy,
        sums: SUMS.as_bytes().to_vec(),
        signature: "not-valid-base64-sig".into(),
    };
    assert_eq!(install(&v, &trust()).unwrap_err(), Trouble::NotVerified);

    assert!(Seen { etag: "\"abc\"".into(), by: "0.1.0".into() }.is_good());
    assert!(Seen { etag: "W/\"abc\"".into(), by: "0.1.0".into() }.is_good());
    assert!(!Seen { etag: "abc\r\nX-Evil: 1".into(), by: "0.1.0".into() }.is_good());
}

// issue: KE-002
#[test]
fn manual_check_status_and_settings_memory_round_trip() {
    use kosh_core::settings::Settings;

    assert_eq!(Status::on_manual_check("0.0.0"), Status::DevBuild);
    assert_eq!(Status::on_manual_check("0.1.0-dev+abc1234"), Status::DevBuild);
    if cfg!(feature = "dev") {
        assert_eq!(Status::on_manual_check("0.1.0"), Status::DevBuild);
    } else {
        assert_eq!(Status::on_manual_check("0.1.0"), Status::Checking);
    }
    assert!(Status::Checking.is_busy() && Status::Installing.is_busy());
    assert!(!Status::Idle.is_busy() && !Status::CouldNotCheck.is_busy());

    let net = manifest_with_v020();
    let learned = check(&net, &Memory::default(), "0.1.0", MAC, true, at(0));
    match Status::after(&learned) {
        Status::Available(f) => assert_eq!(f.version, "0.2.0"),
        other => panic!("expected Available, got {other:?}"),
    }
    let offline = FakeNet::default();
    assert_eq!(
        Status::after(&check(&offline, &Memory::default(), "0.1.0", MAC, true, at(0))),
        Status::CouldNotCheck
    );
    assert_eq!(
        Status::after(&Learned { answer: Answer::UpToDate, at: 1, found: None, seen: None }),
        Status::UpToDate
    );

    let mut s = Settings { auto_check_updates: true, ..Settings::default() };
    s.update_etag = Some("\"e1\"".into());
    let mut mem = Memory::from_settings(&s, "0.1.0");
    assert!(mem.automatic);
    assert_eq!(mem.seen.as_ref().map(|x| x.by.as_str()), Some("0.1.0"));
    mem.learn(Learned { answer: Answer::UpToDate, at: 42, found: None, seen: None });
    mem.store(&mut s);
    assert_eq!((s.last_update_success, s.last_update_attempt, s.update_etag.clone()), (Some(42), Some(42), None));
    assert!(s.auto_check_updates, "storing never flips the user's switch");

    s.update_etag = Some("bad\r\netag".into());
    assert!(Memory::from_settings(&s, "0.1.0").seen.is_none());
}
