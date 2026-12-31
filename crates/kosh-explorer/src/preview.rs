//! Zero-subprocess Quick-Preview loader for `Space` preview pane (Spec 83 §3.5).
//!
//! - Text / code: reads up to 64 KB UTF-8 safely (lossy fallback only on split tail bytes).
//! - Images: returns path for native GPUI `img(...)` rendering + parsed pixel dimensions (PNG/GIF/BMP/JPEG).
//! - Archives: peeks top 20 entry names from `.zip` local file headers (pure stdlib, bounds-checked).
//! - Media: pure-Rust `kosh_platform::probe_media_summary` (uses `ks_utility::media::probe`, zero FFmpeg).
//! - Cloud-only files (F16): NEVER opened or hydrated.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use kosh_core::fsys::Kind;
use kosh_core::names;
use kosh_platform::MediaSummary;

pub const TEXT_PREVIEW_LIMIT: usize = 64 * 1024;
pub const ARCHIVE_ENTRY_LIMIT: usize = 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewContent {
    Empty,
    CloudOnly {
        bytes: u64,
    },
    Folder {
        path: PathBuf,
        name: String,
        bytes: u64,
        items: Option<u64>,
    },
    Text {
        path: PathBuf,
        name: String,
        content: String,
        truncated: bool,
        bytes: u64,
    },
    Image {
        path: PathBuf,
        name: String,
        width: Option<u32>,
        height: Option<u32>,
        bytes: u64,
    },
    Archive {
        path: PathBuf,
        name: String,
        entries: Vec<String>,
        has_more: bool,
        bytes: u64,
    },
    Media {
        path: PathBuf,
        name: String,
        summary: Option<MediaSummary>,
        bytes: u64,
    },
    Binary {
        path: PathBuf,
        name: String,
        bytes: u64,
    },
}

/// Loads quick-preview metadata strictly without hydrating cloud placeholders or running subprocesses.
pub fn load_preview(
    path: &Path,
    kind: Kind,
    cloud_only: bool,
    known_bytes: u64,
    folder_items: Option<u64>,
) -> PreviewContent {
    let name = path
        .file_name()
        .map(names::display_name)
        .unwrap_or_else(|| path.to_string_lossy().into_owned());

    if cloud_only {
        return PreviewContent::CloudOnly { bytes: known_bytes };
    }
    if kind == Kind::Folder {
        return PreviewContent::Folder {
            path: path.to_path_buf(),
            name,
            bytes: known_bytes,
            items: folder_items,
        };
    }

    let ext = names::real_extension(path.file_name().unwrap_or_default());
    let ext_s = ext.as_deref().unwrap_or("");

    if matches!(ext_s, "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp") {
        let dims = read_image_dimensions(path);
        return PreviewContent::Image {
            path: path.to_path_buf(),
            name,
            width: dims.map(|d| d.0),
            height: dims.map(|d| d.1),
            bytes: known_bytes,
        };
    }

    if matches!(ext_s, "zip" | "jar" | "apk" | "docx" | "xlsx" | "pptx") {
        let (entries, has_more) = peek_zip_entries(path, ARCHIVE_ENTRY_LIMIT);
        return PreviewContent::Archive {
            path: path.to_path_buf(),
            name,
            entries,
            has_more,
            bytes: known_bytes,
        };
    }

    if matches!(
        ext_s,
        "mp4" | "mkv" | "mov" | "m4v" | "webm" | "m4a" | "avi" | "mp3" | "flac" | "wav" | "aac"
            | "ogg" | "opus"
    ) {
        let summary = kosh_platform::probe_media_summary(path);
        return PreviewContent::Media {
            path: path.to_path_buf(),
            name,
            summary,
            bytes: known_bytes,
        };
    }

    // Attempt bounded 64 KB UTF-8 text preview; fall back cleanly to Binary if NUL bytes found.
    let Ok(mut f) = File::open(path) else {
        return PreviewContent::Binary {
            path: path.to_path_buf(),
            name,
            bytes: known_bytes,
        };
    };
    let mut buf = vec![0u8; TEXT_PREVIEW_LIMIT + 1];
    let mut read_len = 0usize;
    while read_len < buf.len() {
        match f.read(&mut buf[read_len..]) {
            Ok(0) => break,
            Ok(n) => read_len += n,
            Err(_) => break,
        }
    }
    let truncated = read_len > TEXT_PREVIEW_LIMIT;
    let slice = &buf[..read_len.min(TEXT_PREVIEW_LIMIT)];

    if slice.contains(&0) {
        return PreviewContent::Binary {
            path: path.to_path_buf(),
            name,
            bytes: known_bytes,
        };
    }

    let content = match std::str::from_utf8(slice) {
        Ok(s) => s.to_owned(),
        Err(e) => {
            // If truncated right inside a multi-byte UTF-8 sequence, trim the incomplete tail cleanly.
            let valid = e.valid_up_to();
            if truncated && slice.len().saturating_sub(valid) < 4 {
                String::from_utf8_lossy(&slice[..valid]).into_owned()
            } else {
                return PreviewContent::Binary {
                    path: path.to_path_buf(),
                    name,
                    bytes: known_bytes,
                };
            }
        }
    };

    PreviewContent::Text {
        path: path.to_path_buf(),
        name,
        content,
        truncated,
        bytes: known_bytes,
    }
}

/// Formats milliseconds as `H:MM:SS` or `M:SS`.
pub fn format_duration(ms: u64) -> String {
    let total_secs = ms / 1000;
    let h = total_secs / 3600;
    let m = (total_secs % 3600) / 60;
    let s = total_secs % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Reads pixel `(width, height)` from PNG, GIF, BMP, or JPEG SOF headers without decoding pixels.
pub fn read_image_dimensions(path: &Path) -> Option<(u32, u32)> {
    let mut f = File::open(path).ok()?;
    let mut head = [0u8; 32];
    let n = f.read(&mut head).ok()?;
    let b = &head[..n];

    // PNG: 8-byte signature + IHDR length/type + u32 BE width + u32 BE height.
    if b.len() >= 24 && &b[0..8] == b"\x89PNG\r\n\x1a\n" && &b[12..16] == b"IHDR" {
        let w = u32::from_be_bytes([b[16], b[17], b[18], b[19]]);
        let h = u32::from_be_bytes([b[20], b[21], b[22], b[23]]);
        return (w > 0 && h > 0).then_some((w, h));
    }

    // GIF: GIF87a / GIF89a + u16 LE width + u16 LE height.
    if b.len() >= 10 && (&b[0..6] == b"GIF87a" || &b[0..6] == b"GIF89a") {
        let w = u16::from_le_bytes([b[6], b[7]]) as u32;
        let h = u16::from_le_bytes([b[8], b[9]]) as u32;
        return (w > 0 && h > 0).then_some((w, h));
    }

    // BMP: BM header + DIB header width/height at offset 18/22.
    if b.len() >= 26 && &b[0..2] == b"BM" {
        let w = i32::from_le_bytes([b[18], b[19], b[20], b[21]]).unsigned_abs();
        let h = i32::from_le_bytes([b[22], b[23], b[24], b[25]]).unsigned_abs();
        return (w > 0 && h > 0).then_some((w, h));
    }

    // JPEG: scan SOF0..SOF3 markers safely (bounded read).
    if b.len() >= 4 && b[0] == 0xFF && b[1] == 0xD8 {
        f.seek(SeekFrom::Start(2)).ok()?;
        let mut marker = [0u8; 2];
        for _ in 0..128 {
            if f.read_exact(&mut marker).is_err() {
                break;
            }
            if marker[0] != 0xFF {
                break;
            }
            while marker[1] == 0xFF {
                let mut next = [0u8; 1];
                if f.read_exact(&mut next).is_err() {
                    return None;
                }
                marker[1] = next[0];
            }
            let m = marker[1];
            if m == 0xD9 || m == 0xDA {
                break;
            }
            let mut len_buf = [0u8; 2];
            if f.read_exact(&mut len_buf).is_err() {
                break;
            }
            let seg_len = u16::from_be_bytes(len_buf) as usize;
            if seg_len < 2 {
                break;
            }
            if matches!(m, 0xC0..=0xC3) {
                let mut sof = [0u8; 5];
                if f.read_exact(&mut sof).is_err() {
                    return None;
                }
                let h = u16::from_be_bytes([sof[1], sof[2]]) as u32;
                let w = u16::from_be_bytes([sof[3], sof[4]]) as u32;
                return (w > 0 && h > 0).then_some((w, h));
            }
            f.seek(SeekFrom::Current((seg_len - 2) as i64)).ok()?;
        }
    }

    None
}

/// Peeks up to `limit` filenames from a `.zip` file using local file headers (`PK\x03\x04`).
/// Pure stdlib, zero external crates, strictly bounds-checked against malformed/untrusted files.
pub fn peek_zip_entries(path: &Path, limit: usize) -> (Vec<String>, bool) {
    let Ok(mut f) = File::open(path) else {
        return (Vec::new(), false);
    };
    let mut entries = Vec::new();
    let mut has_more = false;
    let mut hdr = [0u8; 30];

    for _ in 0..limit.saturating_add(1) {
        if f.read_exact(&mut hdr).is_err() {
            break;
        }
        if &hdr[0..4] != b"PK\x03\x04" {
            break;
        }
        let comp_size = u32::from_le_bytes([hdr[18], hdr[19], hdr[20], hdr[21]]) as u64;
        let name_len = u16::from_le_bytes([hdr[26], hdr[27]]) as usize;
        let extra_len = u16::from_le_bytes([hdr[28], hdr[29]]) as u64;
        if name_len > 1024 {
            break;
        }
        if entries.len() >= limit {
            has_more = true;
            break;
        }
        let mut name_buf = vec![0u8; name_len];
        if f.read_exact(&mut name_buf).is_err() {
            break;
        }
        let raw_name = String::from_utf8_lossy(&name_buf).into_owned();
        entries.push(names::display_name(raw_name.as_ref()));
        // Skip extra field + compressed payload to reach next header.
        let skip = extra_len.saturating_add(comp_size);
        if f.seek(SeekFrom::Current(skip as i64)).is_err() {
            break;
        }
    }

    (entries, has_more)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Write;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(label: &str) -> Self {
            let home = std::env::var("HOME")
                .or_else(|_| std::env::var("USERPROFILE"))
                .expect("HOME set");
            let d = PathBuf::from(home)
                .join("aiDevTest/kosh-preview-tests")
                .join(format!("{label}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&d);
            fs::create_dir_all(&d).unwrap();
            Self(d)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn text_preview_truncates_at_64kb_and_cloud_only_never_reads() {
        let dir = TempDir::new("text");
        let p = dir.0.join("big.txt");
        let big = "a".repeat(TEXT_PREVIEW_LIMIT + 512);
        fs::write(&p, big).unwrap();

        match load_preview(&p, Kind::File, false, (TEXT_PREVIEW_LIMIT + 512) as u64, None) {
            PreviewContent::Text { content, truncated, .. } => {
                assert!(truncated);
                assert_eq!(content.len(), TEXT_PREVIEW_LIMIT);
            }
            other => panic!("expected text preview, got {other:?}"),
        }

        // Cloud-only placeholder must return CloudOnly without touching disk.
        let ghost = dir.0.join("does-not-exist.txt");
        assert_eq!(
            load_preview(&ghost, Kind::File, true, 4096, None),
            PreviewContent::CloudOnly { bytes: 4096 }
        );
    }

    #[test]
    fn png_and_zip_headers_parse_cleanly() {
        let dir = TempDir::new("headers");

        // Minimal PNG header (1280x720).
        let png_path = dir.0.join("shot.png");
        let mut png = Vec::new();
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&1280u32.to_be_bytes());
        png.extend_from_slice(&720u32.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, 0]);
        fs::write(&png_path, png).unwrap();
        assert_eq!(read_image_dimensions(&png_path), Some((1280, 720)));

        // Synthetic ZIP with 22 stored entries -> returns top 20 + has_more = true.
        let zip_path = dir.0.join("pack.zip");
        let mut zf = File::create(&zip_path).unwrap();
        for i in 0..22 {
            let entry_name = format!("item-{i:02}.txt");
            let data = b"hi";
            zf.write_all(b"PK\x03\x04").unwrap();
            zf.write_all(&20u16.to_le_bytes()).unwrap(); // version
            zf.write_all(&0u16.to_le_bytes()).unwrap(); // flags
            zf.write_all(&0u16.to_le_bytes()).unwrap(); // store
            zf.write_all(&0u32.to_le_bytes()).unwrap(); // mod time/date
            zf.write_all(&0u32.to_le_bytes()).unwrap(); // crc32
            zf.write_all(&(data.len() as u32).to_le_bytes()).unwrap(); // comp size
            zf.write_all(&(data.len() as u32).to_le_bytes()).unwrap(); // uncomp size
            zf.write_all(&(entry_name.len() as u16).to_le_bytes()).unwrap();
            zf.write_all(&0u16.to_le_bytes()).unwrap(); // extra len
            zf.write_all(entry_name.as_bytes()).unwrap();
            zf.write_all(data).unwrap();
        }
        drop(zf);

        let (entries, has_more) = peek_zip_entries(&zip_path, ARCHIVE_ENTRY_LIMIT);
        assert_eq!(entries.len(), ARCHIVE_ENTRY_LIMIT);
        assert!(has_more);
        assert_eq!(entries[0], "item-00.txt");
        assert_eq!(entries[19], "item-19.txt");
        assert_eq!(format_duration(125_000), "2:05");
        assert_eq!(format_duration(3_725_000), "1:02:05");
    }
}
