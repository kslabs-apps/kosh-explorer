//! Signed app updates and macOS in-place self-updates (`ks_utility::app_update`).
//!
//! Delegates manifest checking, retry/backoff, Ed25519 signature verification,
//! SHA-256 checking, macOS swap/rollback confirmation, and Windows relaunch to
//! `ks-utility` (pinned at `v0.44.4` in the workspace `Cargo.toml`).

use std::path::Path;
use std::time::{Duration, SystemTime};

pub use ks_utility::app_update::curl::CurlTransport as Curl;
pub use ks_utility::app_update::engine::{
    CheckOutcome, DownloadResult, Handed, NetError, Page, Progress, Trouble, UpdateConfig,
    UpdateNet as Net, Verified,
};
use ks_utility::app_update::install::{self, InstallError, Trust};
use ks_utility::app_update::manifest::{Offer, safe_segment};
use ks_utility::app_update::{self, Platform, Repo, confirm, engine};

/// Version of this build (`0.0.0` unless injected by a release build or `KOSH_BUILD_VERSION`).
pub const VERSION: &str = match option_env!("KOSH_BUILD_VERSION") {
    Some(v) if !v.is_empty() => v,
    _ => env!("CARGO_PKG_VERSION"),
};
/// App key inside `updates.json` (`apps.<app>`).
pub const APP: &str = "kosh-explorer";
/// Human-readable app name (used for macOS quarantine attribution).
pub const APP_NAME: &str = if cfg!(feature = "dev") { "Kosh Explorer DEV" } else { "Kosh Explorer" };
/// macOS bundle ID / Windows app ID.
pub const APP_ID: &str = if cfg!(feature = "dev") { "com.ks.koshexplorer.dev" } else { "com.ks.koshexplorer" };
/// GitHub repository hosting releases.
pub const REPO: &str = "kslabs-apps/kosh-explorer";

const MAX_SUMS_BYTES: usize = 64 * 1024;
/// Larger than any Kosh Explorer installer so a wrong file cannot fill the disk.
const MAX_INSTALLER_BYTES: u64 = 256 << 20;

/// Parsed repository handle for `kslabs-apps/kosh-explorer`.
pub fn repo() -> Repo {
    Repo::parse(REPO).expect("constant repository name")
}

/// Shared `ks-utility` updater configuration for Kosh Explorer.
pub fn config() -> UpdateConfig {
    UpdateConfig {
        max_sums_bytes: MAX_SUMS_BYTES,
        max_installer_bytes: MAX_INSTALLER_BYTES,
        ..UpdateConfig::new(APP, "app", APP_NAME, repo())
    }
}

/// The trust anchor for Kosh Explorer updates (the suite's Ed25519 public keys).
pub fn trust() -> Trust {
    Trust::suite(APP_ID, VERSION)
}

/// Source (`0.0.0`) and DEV (`--features dev` or `X.Y.Z-dev+...`) builds never check or install production releases.
pub fn is_dev_build(version: &str) -> bool {
    cfg!(feature = "dev") || app_update::is_dev_build(version) || app_update::parse_version(version).is_none()
}

/// Conditional HTTP validator remembered from the last manifest check.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Seen {
    pub etag: String,
    pub by: String,
}

impl Seen {
    /// Rejects malformed ETags before sending them in `If-None-Match`.
    pub fn is_good(&self) -> bool {
        let quoted = self.etag.strip_prefix("W/").unwrap_or(&self.etag);
        quoted.len() > 2
            && self.etag.len() <= 200
            && quoted.starts_with('"')
            && quoted.ends_with('"')
            && self.etag.bytes().all(|b| b.is_ascii_graphic())
    }
}

/// The newer release found by the last update check.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Found {
    pub version: String,
    pub tag: String,
    pub asset: String,
    pub sha256: Option<String>,
    pub summary: Vec<String>,
}

impl Found {
    pub fn offer(&self) -> Offer {
        Offer {
            version: self.version.clone(),
            tag: self.tag.clone(),
            asset: self.asset.clone(),
            sha256: self.sha256.clone(),
            summary: self.summary.clone(),
        }
    }

    pub fn notes_url(&self) -> String {
        self.offer().release_page_url(&repo())
    }
}

impl From<Offer> for Found {
    fn from(o: Offer) -> Self {
        Self {
            version: o.version,
            tag: o.tag,
            asset: o.asset,
            sha256: o.sha256,
            summary: o.summary,
        }
    }
}

/// Persistent update-check state (stored without serde in `kosh_core::settings::Settings`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Memory {
    pub automatic: bool,
    pub last_success: Option<u64>,
    pub last_attempt: Option<u64>,
    pub found: Option<Found>,
    pub seen: Option<Seen>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Available,
    UpToDate,
    CouldNotCheck,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Learned {
    pub answer: Answer,
    pub at: u64,
    pub found: Option<Found>,
    pub seen: Option<Seen>,
}

impl Memory {
    /// Returns the remembered update only if it is newer than `version` and URL-safe.
    pub fn known(&self, version: &str) -> Option<&Found> {
        self.found.as_ref().filter(|f| {
            !is_dev_build(version)
                && app_update::is_newer(&f.version, version)
                && safe_segment(&f.tag)
                && safe_segment(&f.asset)
        })
    }

    /// True when automatic checks are due at `now` (3-day interval / 1-day failure backoff).
    pub fn is_due(&self, version: &str, now: SystemTime) -> bool {
        let at = |s: Option<u64>| s.and_then(|s| SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(s)));
        !is_dev_build(version)
            && app_update::check_due_after(
                self.automatic,
                version,
                at(self.last_success),
                at(self.last_attempt),
                now,
            )
    }

    /// Merges the outcome of one check without overwriting the user's `automatic` switch.
    pub fn learn(&mut self, learned: Learned) {
        self.last_attempt = Some(learned.at);
        if learned.answer != Answer::CouldNotCheck {
            self.last_success = Some(learned.at);
            self.found = learned.found;
            self.seen = learned.seen;
        }
    }
}

/// Checks `updates.json` (and GitHub releases when `asked` is true) using `ks_utility::app_update::engine`.
pub fn check(
    net: &dyn Net,
    memory: &Memory,
    version: &str,
    platform: Option<Platform>,
    asked: bool,
    now: SystemTime,
) -> Learned {
    let at = now.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let learned = |answer, found, seen| Learned { answer, at, found, seen };
    let Some(platform) = platform else {
        return learned(Answer::CouldNotCheck, None, None);
    };
    let before = memory.seen.as_ref().filter(|s| s.by == version && s.is_good());
    let known = memory.known(version).map(Found::offer);
    let result = engine::check(
        &config(),
        net,
        platform,
        version,
        known.as_ref(),
        before.map(|s| s.etag.as_str()),
        asked,
        now,
    );
    let seen = result
        .etag
        .map(|etag| Seen { etag, by: version.to_owned() })
        .filter(Seen::is_good);
    match result.outcome {
        CheckOutcome::Available(offer) => learned(Answer::Available, Some(offer.into()), seen),
        CheckOutcome::UpToDate => learned(Answer::UpToDate, None, seen),
        CheckOutcome::Busy { .. } | CheckOutcome::CouldNotCheck => {
            learned(Answer::CouldNotCheck, None, None)
        }
    }
}

/// Downloads `found` alongside `SHA256SUMS` + `SHA256SUMS.sig` and verifies signature and SHA-256.
pub fn download(
    net: &dyn Net,
    found: &Found,
    dir: &Path,
    public_keys: &[String],
    progress: &Progress,
) -> Result<Verified, Trouble> {
    let keys: Vec<&str> = public_keys.iter().map(String::as_str).collect();
    engine::download(&config(), net, &found.offer(), dir, &keys, progress)
}

/// Installs a verified update via `ks_utility::app_update::install::install_retrying`
/// (which delegates to `install_before_swap(..., retry_failed, &|_| {})`) with
/// `retry_failed = true` so explicit user retries succeed after a rolled-back Mac update:
/// replaces the `.app` in place on macOS (without Gatekeeper re-prompting) or launches the
/// Windows installer visibly after quitting.
pub fn install(update: &Verified, trust: &Trust) -> Result<Handed, Trouble> {
    install_with_fn(update, trust, |file, app_name, sums, signature, trust, retry_failed| {
        install::install_retrying(file, app_name, sums, signature, trust, retry_failed)
    })
}

pub(crate) type RetryingInstaller =
    fn(&Path, &str, &[u8], Option<&str>, &Trust, bool) -> Result<install::Installation, InstallError>;

pub(crate) fn install_with_fn(
    update: &Verified,
    trust: &Trust,
    installer: RetryingInstaller,
) -> Result<Handed, Trouble> {
    match installer(
        &update.file,
        APP_NAME,
        &update.sums,
        Some(&update.signature),
        trust,
        true,
    ) {
        Ok(installation) => Ok(engine::handed_from(installation)),
        Err(InstallError::Refused(_)) => Err(Trouble::NotVerified),
        Err(InstallError::Io(e)) => Err(Trouble::Open(e.to_string())),
    }
}

/// Call as early as possible on process start so the macOS swap script sees `started <nonce>`.
pub fn on_start() {
    let _ = confirm::on_start();
}

/// Call once the first window has opened so the macOS swap script confirms the update.
pub fn confirm_startup() -> bool {
    confirm::confirm_startup()
}

/// Deletes already-installed downloaded installers from `dir` on release starts.
pub fn cleanup_old_downloads(dir: &Path, version: &str) -> usize {
    app_update::remove_installed_downloads(dir, version)
}

/// Returns the version that failed to start and was rolled back, if any.
pub fn rolled_back() -> Option<String> {
    engine::rolled_back(APP_ID, VERSION).filter(|v| !v.is_empty())
}

/// Clears any recorded rollback marker for this app.
pub fn clear_rolled_back() {
    engine::clear_rolled_back(APP_ID);
}

impl Memory {
    /// Rebuilds the update memory from the saved settings (the ETag belongs to this `version`).
    pub fn from_settings(s: &kosh_core::settings::Settings, version: &str) -> Memory {
        Memory {
            automatic: s.auto_check_updates,
            last_success: s.last_update_success,
            last_attempt: s.last_update_attempt,
            found: None,
            seen: s
                .update_etag
                .clone()
                .map(|etag| Seen { etag, by: version.to_owned() })
                .filter(Seen::is_good),
        }
    }

    /// Writes the check times and ETag back into the settings; the `automatic` switch stays the user's.
    pub fn store(&self, s: &mut kosh_core::settings::Settings) {
        s.last_update_success = self.last_success;
        s.last_update_attempt = self.last_attempt;
        s.update_etag = self.seen.as_ref().map(|seen| seen.etag.clone());
    }
}

/// What the Settings panel shows about a manual update check or install.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Status {
    #[default]
    Idle,
    /// Source and DEV builds never check production releases.
    DevBuild,
    Checking,
    UpToDate,
    Available(Found),
    CouldNotCheck,
    Downloading(Found),
    /// Handed to the system; the app quits on its own shortly.
    Installing,
    InstallFailed(Found),
}

impl Status {
    /// True while a check, download or install runs: the button must not start another.
    pub fn is_busy(&self) -> bool {
        matches!(self, Status::Checking | Status::Downloading(_) | Status::Installing)
    }

    /// The status a manual check starts with for this build `version`.
    pub fn on_manual_check(version: &str) -> Status {
        if is_dev_build(version) { Status::DevBuild } else { Status::Checking }
    }

    /// The status shown after a finished check.
    pub fn after(learned: &Learned) -> Status {
        match (learned.answer, &learned.found) {
            (Answer::Available, Some(found)) => Status::Available(found.clone()),
            (Answer::UpToDate, _) => Status::UpToDate,
            _ => Status::CouldNotCheck,
        }
    }
}

/// A manual check (`asked`: GitHub releases are also asked) over the system's curl, for this build.
pub fn check_now(memory: &Memory, now: SystemTime) -> Learned {
    check(&Curl::default(), memory, VERSION, Platform::current(), true, now)
}

/// Downloads, verifies (suite Ed25519 keys + SHA-256) and installs `found` from `dir`.
pub fn download_and_install(found: &Found, dir: &Path) -> Result<Handed, Trouble> {
    let trust = trust();
    std::fs::create_dir_all(dir).map_err(|e| Trouble::Open(e.to_string()))?;
    let verified = download(&Curl::default(), found, dir, &trust.public_keys, &Progress::new())?;
    install(&verified, &trust)
}

#[cfg(test)]
#[path = "updates_test.rs"]
pub(crate) mod tests;
