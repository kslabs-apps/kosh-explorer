//! Platform implementation of [`kosh_core::fsys::Fs`], fast folder listing, drives, and watchers.
//!
//! This is the ONLY crate in Kosh Explorer permitted to use `unsafe`. Every `unsafe` block states its invariant.

use std::io;
use std::path::{Path, PathBuf};

use kosh_core::fsys::{Bin, Entry, Fs, Meta, ReparseKind, Volume};
#[cfg(unix)]
use kosh_core::fsys::Tick;
#[cfg(unix)]
use ks_utility::sha256::Sha256;

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;
mod finder;
pub mod kagaz;
pub mod tailscale;

pub use finder::FileIndexFinder;
pub use ks_file_index::Pace;
pub use kagaz::{MockOcr, PlatformOcr, extract_pdf_literal_text, search_with_kagaz};
pub use tailscale::list_tailscale_peers;
#[cfg(unix)]
pub use unix::{RealFs, is_clone_fallback_errno, is_macos_nocache_supported, list_drives};
#[cfg(target_os = "macos")]
pub use unix::trash_item_returning_path;
#[cfg(windows)]
pub use windows::{RealFs, list_drives, open_os_terminal, open_with_os};

/// Win32 `SW_SHOWNORMAL` show command for `ShellExecuteW`.
pub const SW_SHOWNORMAL: i32 = 1;
/// Win32 `CREATE_NEW_CONSOLE` creation flag for direct `cmd.exe` spawning.
pub const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;

/// Verified shell-free Win32 `ShellExecuteW` launch specification (B1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsShellOpenSpec {
    pub operation: &'static str,
    pub file: PathBuf,
    pub parameters: Option<String>,
    pub show_cmd: i32,
}

/// Verified shell-free Win32 terminal launch specification (B1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsTerminalSpec {
    pub program: &'static str,
    pub args: Vec<&'static str>,
    pub current_dir: PathBuf,
    pub creation_flags: u32,
}

/// Builds the Win32 `ShellExecuteW` request for opening `path` with zero `cmd.exe` parsing.
pub fn windows_shell_open_spec(path: &Path) -> WindowsShellOpenSpec {
    WindowsShellOpenSpec {
        operation: "open",
        file: path.to_path_buf(),
        parameters: None,
        show_cmd: SW_SHOWNORMAL,
    }
}

/// Builds the direct `cmd.exe` launch request using `.current_dir(dir)` and `CREATE_NEW_CONSOLE`
/// (never `/C start` or `/K cd /D`).
pub fn windows_terminal_spec(dir: &Path) -> WindowsTerminalSpec {
    WindowsTerminalSpec {
        program: "cmd.exe",
        args: Vec::new(),
        current_dir: dir.to_path_buf(),
        creation_flags: CREATE_NEW_CONSOLE,
    }
}

/// Pure-Rust media metadata summary extracted via `ks_utility::media::probe` (zero subprocess).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaSummary {
    pub format: String,
    pub duration_ms: Option<u64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
}

/// Probes a video/audio container file using pure-Rust `ks_utility::media::probe::probe_file`.
/// Returns `None` cleanly for unsupported containers, unreadable files, or malformed headers.
pub fn probe_media_summary(path: &Path) -> Option<MediaSummary> {
    use ks_utility::media::TrackType;
    let info = ks_utility::media::probe_file(path).ok()?;
    let duration_ms = info
        .duration_us
        .filter(|&us| us > 0)
        .map(|us| (us / 1_000) as u64);
    let video = info.tracks_of(TrackType::Video).next();
    let audio = info.tracks_of(TrackType::Audio).next();
    let (width, height) = video
        .and_then(|t| t.video.as_ref())
        .map(|v| (Some(v.width), Some(v.height)))
        .unwrap_or((None, None));
    Some(MediaSummary {
        format: info.container.name().to_owned(),
        duration_ms,
        width,
        height,
        video_codec: video.map(|t| t.codec.name().to_owned()),
        audio_codec: audio.map(|t| t.codec.name().to_owned()),
    })
}

/// Real mounted drive metadata reported by the OS (no guessed totals).
#[derive(Debug, Clone)]
pub struct DriveInfo {
    pub id: u64,
    pub label: String,
    pub mount: PathBuf,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub removable: bool,
}

/// Helper verifying `path` is safe for automated tests (refuses anything outside `aiDevTest`).
pub fn assert_ai_dev_test_path(path: &Path) -> io::Result<()> {
    if !path.to_string_lossy().contains("aiDevTest") {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "refused path outside aiDevTest",
        ));
    }
    Ok(())
}

/// Streams a file through SHA-256 without loading it into memory.
#[cfg(unix)]
pub(crate) fn stream_hash_reader(
    reader: &mut dyn io::Read,
    tick: Tick<'_>,
) -> io::Result<[u8; 32]> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut done = 0u64;
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        done = done.saturating_add(n as u64);
        if !tick(done) {
            return Err(io::Error::from(io::ErrorKind::Interrupted));
        }
    }
    Ok(hasher.finish())
}

/// Re-exports core trait types for callers.
pub fn _type_check<T: Fs>(_t: &T) {
    let _ = (Bin::Yes, ReparseKind::None, core::marker::PhantomData::<(Entry, Meta, Volume, PathBuf)>);
}
