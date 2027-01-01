//! Platform OCR adapter & `ks-file-index` bridge for Kosh Kagaz (`कागज़`).
//!
//! - Zero startup cost (D118 `< 150 ms`): nothing runs until a user explicitly triggers indexing.
//! - Plain text/Markdown/CSV/HTML read directly (bounded to 4 MiB).
//! - Uncompressed text PDFs extract literal `BT ... ET` `Tj`/`TJ` strings offline with zero subprocesses.
//! - Image/scanned PDF OCR hooks cleanly into macOS Vision / Windows WinRT OCR when enabled, and
//!   falls back gracefully to [`KagazError::Unavailable`] without crashing or logging paths.

use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use kosh_core::kagaz::{KagazError, KagazIndex, OcrBackend};
use kosh_core::names;
use kosh_core::search::{Finder, SearchHit, SearchQuery};

use crate::FileIndexFinder;

/// Maximum bytes read directly from a single document file (4 MiB).
pub const MAX_DOC_BYTES: u64 = 4 * 1024 * 1024;

/// Deterministic offline mock OCR backend for unit tests and air-gapped fallback.
#[derive(Debug, Clone, Default)]
pub struct MockOcr {
    entries: BTreeMap<PathBuf, String>,
    fallback: Option<String>,
}

impl MockOcr {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_text(mut self, path: PathBuf, text: impl Into<String>) -> Self {
        self.entries.insert(path, text.into());
        self
    }

    pub fn with_fallback(mut self, text: impl Into<String>) -> Self {
        self.fallback = Some(text.into());
        self
    }
}

impl OcrBackend for MockOcr {
    fn backend_name(&self) -> &'static str {
        "mock-ocr"
    }

    fn extract_text(&self, path: &Path) -> Result<String, KagazError> {
        if let Some(text) = self.entries.get(path) {
            return Ok(text.clone());
        }
        self.fallback.clone().ok_or(KagazError::Unavailable)
    }
}

/// Cross-platform offline document extractor & OCR adapter.
#[derive(Debug, Clone, Copy, Default)]
pub struct PlatformOcr {
    /// When `false`, skips spawning OS OCR helpers and handles text/text-PDF only.
    pub allow_native_ocr: bool,
}

impl PlatformOcr {
    pub fn offline_text_only() -> Self {
        Self { allow_native_ocr: false }
    }

    pub fn with_native_ocr() -> Self {
        Self { allow_native_ocr: true }
    }
}

impl OcrBackend for PlatformOcr {
    fn backend_name(&self) -> &'static str {
        #[cfg(target_os = "macos")]
        {
            if self.allow_native_ocr {
                "macos-vision"
            } else {
                "text-pdf-offline"
            }
        }
        #[cfg(target_os = "windows")]
        {
            if self.allow_native_ocr {
                "windows-winrt-ocr"
            } else {
                "text-pdf-offline"
            }
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            "text-pdf-offline"
        }
    }

    fn extract_text(&self, path: &Path) -> Result<String, KagazError> {
        let ext = path
            .file_name()
            .and_then(names::real_extension)
            .unwrap_or_default();

        match ext.as_str() {
            "txt" | "md" | "csv" | "html" | "htm" => read_bounded_utf8(path),
            "pdf" => {
                let bytes = read_bounded_bytes(path)?;
                let extracted = extract_pdf_literal_text(&bytes);
                if !extracted.trim().is_empty() {
                    return Ok(extracted);
                }
                if self.allow_native_ocr {
                    return run_native_ocr(path);
                }
                Err(KagazError::Unavailable)
            }
            "png" | "jpg" | "jpeg" | "webp" => {
                if self.allow_native_ocr {
                    run_native_ocr(path)
                } else {
                    Err(KagazError::Unavailable)
                }
            }
            _ => Err(KagazError::UnsupportedFormat),
        }
    }
}

fn read_bounded_bytes(path: &Path) -> Result<Vec<u8>, KagazError> {
    let f = File::open(path).map_err(|_| KagazError::Io)?;
    let len = f.metadata().map_err(|_| KagazError::Io)?.len();
    if len > MAX_DOC_BYTES {
        return Err(KagazError::TooLarge);
    }
    let mut buf = Vec::with_capacity(len.min(64 * 1024) as usize);
    f.take(MAX_DOC_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|_| KagazError::Io)?;
    if buf.len() as u64 > MAX_DOC_BYTES {
        return Err(KagazError::TooLarge);
    }
    Ok(buf)
}

fn read_bounded_utf8(path: &Path) -> Result<String, KagazError> {
    let bytes = read_bounded_bytes(path)?;
    String::from_utf8(bytes).map_err(|_| KagazError::InvalidText)
}

/// Lightweight pure-Rust extractor for uncompressed PDF literal text strings (`(text) Tj` / `[(text)] TJ`).
pub fn extract_pdf_literal_text(bytes: &[u8]) -> String {
    let mut out = String::new();
    let mut i = 0;
    let mut in_text_block = false;

    while i < bytes.len() {
        if !in_text_block {
            if bytes[i..].starts_with(b"BT") && is_pdf_delim_after(bytes, i + 2) {
                in_text_block = true;
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if bytes[i..].starts_with(b"ET") && is_pdf_delim_after(bytes, i + 2) {
            in_text_block = false;
            out.push('\n');
            i += 2;
            continue;
        }
        if bytes[i] == b'(' {
            let (decoded, next) = parse_pdf_literal_string(bytes, i + 1);
            if !decoded.is_empty() {
                if !out.is_empty() && !out.ends_with('\n') && !out.ends_with(' ') {
                    out.push(' ');
                }
                out.push_str(&decoded);
            }
            i = next;
            continue;
        }
        i += 1;
    }
    out.trim().to_owned()
}

fn is_pdf_delim_after(bytes: &[u8], idx: usize) -> bool {
    bytes
        .get(idx)
        .is_none_or(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n' | b'/' | b'(' | b'['))
}

fn parse_pdf_literal_string(bytes: &[u8], mut i: usize) -> (String, usize) {
    let mut out = String::new();
    let mut depth = 1usize;
    while i < bytes.len() && depth > 0 {
        let b = bytes[i];
        i += 1;
        match b {
            b'\\' if i < bytes.len() => {
                let esc = bytes[i];
                i += 1;
                match esc {
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'(' | b')' | b'\\' => out.push(esc as char),
                    _ => out.push(esc as char),
                }
            }
            b'(' => {
                depth += 1;
                out.push('(');
            }
            b')' => {
                depth -= 1;
                if depth > 0 {
                    out.push(')');
                }
            }
            b'\r' | b'\n' => out.push(' '),
            c if c.is_ascii_graphic() || c == b' ' => out.push(c as char),
            _ => {}
        }
    }
    (out, i)
}

#[cfg(target_os = "macos")]
fn run_native_ocr(path: &Path) -> Result<String, KagazError> {
    // Optional macOS Vision hook: invokes the bundled/system swift Vision runner only if installed.
    // Never logs file paths or OCR output.
    let helper = std::env::var_os("KOSH_VISION_OCR_BIN")
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .ok_or(KagazError::Unavailable)?;
    let output = std::process::Command::new(helper)
        .arg(path)
        .output()
        .map_err(|_| KagazError::Unavailable)?;
    if !output.status.success() {
        return Err(KagazError::Unavailable);
    }
    String::from_utf8(output.stdout).map_err(|_| KagazError::InvalidText)
}

#[cfg(target_os = "windows")]
fn run_native_ocr(path: &Path) -> Result<String, KagazError> {
    // Optional Windows WinRT OCR hook: delegates to a local helper binary if present.
    // Never logs file paths or OCR output.
    let helper = std::env::var_os("KOSH_WINRT_OCR_BIN")
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .ok_or(KagazError::Unavailable)?;
    let output = std::process::Command::new(helper)
        .arg(path)
        .output()
        .map_err(|_| KagazError::Unavailable)?;
    if !output.status.success() {
        return Err(KagazError::Unavailable);
    }
    String::from_utf8(output.stdout).map_err(|_| KagazError::InvalidText)
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn run_native_ocr(_path: &Path) -> Result<String, KagazError> {
    Err(KagazError::Unavailable)
}

/// Combines `ks-file-index` filename hits with `Kosh Kagaz` full-text receipt hits without duplicates.
pub fn search_with_kagaz(
    finder: &FileIndexFinder,
    kagaz: &KagazIndex,
    query: &SearchQuery,
    raw_query: &str,
    root: &Path,
    limit: usize,
    cancel: &AtomicBool,
) -> Vec<SearchHit> {
    let mut hits = finder.search(query, root, limit, cancel);
    if hits.len() >= limit {
        return hits;
    }
    let mut seen: HashSet<PathBuf> = hits.iter().map(SearchHit::path).collect();
    for kh in kagaz.search_hits(raw_query, limit) {
        if hits.len() >= limit {
            break;
        }
        let p = kh.path();
        if p.starts_with(root) && seen.insert(p) {
            hits.push(kh);
        }
    }
    hits
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    use kosh_core::kagaz::IngestStats;
    use kosh_core::search::SearchScope;
    use ks_file_index::Pace;

    use crate::{RealFs, assert_ai_dev_test_path};

    struct TempRoot(PathBuf);
    impl TempRoot {
        fn new(label: &str) -> Self {
            let home = std::env::var("HOME")
                .or_else(|_| std::env::var("USERPROFILE"))
                .expect("HOME/USERPROFILE set");
            let d = PathBuf::from(home)
                .join("aiDevTest/kosh-kagaz-tests")
                .join(format!("{label}-{}", std::process::id()));
            assert_ai_dev_test_path(&d).expect("safe aiDevTest path");
            let _ = fs::remove_dir_all(&d);
            fs::create_dir_all(&d).unwrap();
            Self(d)
        }
    }
    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn extracts_uncompressed_pdf_text_and_handles_missing_native_ocr() {
        let pdf = b"%PDF-1.4\n1 0 obj\n<< /Length 64 >>\nstream\nBT\n(Fresh Mart) Tj\n(Total: Rs. 250.00) Tj\nET\nendstream\nendobj\n";
        let text = extract_pdf_literal_text(pdf);
        assert!(text.contains("Fresh Mart"));
        assert!(text.contains("Total: Rs. 250.00"));

        let root = TempRoot::new("pdf");
        let pdf_path = root.0.join("sample.pdf");
        fs::write(&pdf_path, pdf).unwrap();

        let ocr = PlatformOcr::offline_text_only();
        assert_eq!(ocr.extract_text(&pdf_path).unwrap(), text);

        let img_path = root.0.join("scan.png");
        fs::write(&img_path, b"not-a-real-png").unwrap();
        assert_eq!(ocr.extract_text(&img_path), Err(KagazError::Unavailable));
    }

    #[test]
    fn bridges_kagaz_full_text_search_with_file_index_finder() {
        let root = TempRoot::new("bridge");
        let data = root.0.join("index-data");
        let tree = root.0.join("docs");
        fs::create_dir_all(&tree).unwrap();
        let receipt_path = tree.join("scan-0042.pdf");
        fs::write(&receipt_path, b"%PDF-1.4\nBT (Apollo Pharmacy) (Date: 2026-12-22) (Total: INR 540.00) ET\n").unwrap();
        fs::write(tree.join("notes.txt"), b"shopping list").unwrap();

        let finder = FileIndexFinder::open(&data).unwrap();
        finder.add_and_scan_root(&tree, Pace::Fast).unwrap();

        let mut kagaz = KagazIndex::new();
        let stats = kagaz.ingest_folder(&RealFs, &tree, &PlatformOcr::offline_text_only(), 50);
        assert_eq!(stats, IngestStats { scanned: 2, indexed: 2, skipped: 0, failed: 0 });

        let q = SearchQuery::parse("apollo", SearchScope::Everywhere);
        let cancel = AtomicBool::new(false);
        // Filename alone does not contain "apollo", so combined search finds it via Kagaz!
        assert!(finder.search(&q, &tree, 10, &cancel).is_empty());
        let combined = search_with_kagaz(&finder, &kagaz, &q, "apollo", &tree, 10, &cancel);
        assert_eq!(combined.len(), 1);
        assert_eq!(combined[0].name, "scan-0042.pdf");

        let csv = kagaz.export_csv();
        assert!(csv.contains("Apollo Pharmacy"));
        assert!(csv.contains(",54000,INR,medical,"));

        finder.close().unwrap();
    }

    #[test]
    fn mock_ocr_is_deterministic_offline() {
        let p = PathBuf::from("/receipts/bill.png");
        let mock = MockOcr::new().with_text(p.clone(), "Cafe Brew\nTotal: ₹120.00");
        assert_eq!(mock.backend_name(), "mock-ocr");
        assert_eq!(mock.extract_text(&p).unwrap(), "Cafe Brew\nTotal: ₹120.00");
        assert_eq!(
            mock.extract_text(Path::new("/receipts/other.png")),
            Err(KagazError::Unavailable)
        );
    }
}
