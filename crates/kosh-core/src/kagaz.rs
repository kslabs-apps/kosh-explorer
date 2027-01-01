//! Kosh Kagaz (`कागज़`): 100% offline watched-folder receipt, PDF, and document indexer.
//!
//! Safety & privacy guarantees:
//! - `#![forbid(unsafe_code)]` (inherited from `kosh-core`) and zero external dependencies.
//! - NEVER logs file paths, raw text, or extracted financial amounts.
//! - F7: never follows symlinks or junctions when ingesting folders.
//! - F16: never reads or hydrates cloud-only placeholders.
//! - Exact integer paise (`i64`) arithmetic everywhere — zero floating-point currency.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};

use crate::fsys::{Fs, Kind};
use crate::names;
use crate::search::SearchHit;

/// Supported document extensions eligible for offline Kagaz indexing.
pub const SUPPORTED_EXTENSIONS: &[&str] = &[
    "pdf", "png", "jpg", "jpeg", "webp", "txt", "md", "csv", "html", "htm",
];

/// Returns `true` when the filename extension is supported by Kosh Kagaz.
pub fn is_supported_extension(name: &OsString) -> bool {
    names::real_extension(name)
        .is_some_and(|ext| SUPPORTED_EXTENSIONS.contains(&ext.as_str()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocKind {
    Receipt,
    Invoice,
    IdDocument,
    Pdf,
    Text,
}

impl DocKind {
    pub fn as_str(self) -> &'static str {
        match self {
            DocKind::Receipt => "receipt",
            DocKind::Invoice => "invoice",
            DocKind::IdDocument => "id_document",
            DocKind::Pdf => "pdf",
            DocKind::Text => "text",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineItem {
    pub description: String,
    pub amount_paise: i64,
}

/// Extracted receipt/document record aligned with Dhan Khata's CSV bridge schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Receipt {
    pub doc_id: String,
    pub date: Option<String>,
    pub merchant: Option<String>,
    pub amount_paise: i64,
    pub currency: String,
    pub category: String,
    pub kind: DocKind,
    pub line_items: Vec<LineItem>,
    pub source_name: String,
}

/// Error returned by an [`OcrBackend`]. Never carries raw file paths or document text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KagazError {
    Unavailable,
    UnsupportedFormat,
    Io,
    TooLarge,
    InvalidText,
}

impl fmt::Display for KagazError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            KagazError::Unavailable => f.write_str("OCR backend unavailable"),
            KagazError::UnsupportedFormat => f.write_str("unsupported document format"),
            KagazError::Io => f.write_str("document read failed"),
            KagazError::TooLarge => f.write_str("document exceeds size limit"),
            KagazError::InvalidText => f.write_str("document text could not be decoded"),
        }
    }
}

/// Platform OCR / text-extraction boundary implemented by `kosh-platform` or offline mocks.
pub trait OcrBackend: Send + Sync {
    fn backend_name(&self) -> &'static str;
    fn extract_text(&self, path: &Path) -> Result<String, KagazError>;
}

/// Indexed document entry stored inside [`KagazIndex`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KagazRecord {
    pub receipt: Receipt,
    pub normalized_md: String,
    pub place: PathBuf,
    pub os_name: OsString,
    pub size_bytes: u64,
    pub modified: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IngestStats {
    pub scanned: usize,
    pub indexed: usize,
    pub skipped: usize,
    pub failed: usize,
}

/// In-memory offline document & receipt index supporting instant search and RFC 4180 CSV export.
#[derive(Debug, Default)]
pub struct KagazIndex {
    records: BTreeMap<String, KagazRecord>,
    /// Tracks `(size_bytes, modified)` fingerprints keyed by opaque `doc_id` to skip unchanged files.
    fingerprints: BTreeMap<String, (u64, i64)>,
}

impl KagazIndex {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn records(&self) -> impl Iterator<Item = &KagazRecord> {
        self.records.values()
    }

    /// Indexes a single document's already-extracted text directly (useful for tests/bridges).
    pub fn insert_text(
        &mut self,
        doc_id: String,
        place: PathBuf,
        os_name: OsString,
        size_bytes: u64,
        modified: i64,
        raw_text: &str,
    ) {
        let source_name = names::display_name(&os_name);
        let normalized_md = normalize_to_markdown(raw_text);
        let receipt = extract_receipt(&doc_id, &source_name, &normalized_md);
        self.fingerprints.insert(doc_id.clone(), (size_bytes, modified));
        self.records.insert(
            doc_id,
            KagazRecord {
                receipt,
                normalized_md,
                place,
                os_name,
                size_bytes,
                modified,
            },
        );
    }

    /// Walks `folder` offline without following symlinks (F7) or reading cloud-only files (F16).
    pub fn ingest_folder(
        &mut self,
        fs: &dyn Fs,
        folder: &Path,
        ocr: &dyn OcrBackend,
        max_files: usize,
    ) -> IngestStats {
        let mut stats = IngestStats::default();
        let mut stack = vec![folder.to_path_buf()];

        while let Some(dir) = stack.pop() {
            if stats.scanned >= max_files {
                break;
            }
            let Ok(entries) = fs.list(&dir) else { continue };
            for entry in entries {
                if stats.scanned >= max_files {
                    break;
                }
                if entry.hidden {
                    continue;
                }
                // F7: Never follow links/junctions.
                if entry.kind == Kind::Link {
                    continue;
                }
                if entry.kind == Kind::Folder {
                    stack.push(dir.join(&entry.name));
                    continue;
                }
                if entry.kind != Kind::File || !is_supported_extension(&entry.name) {
                    continue;
                }
                stats.scanned += 1;

                // F16: Never hydrate or open cloud-only placeholders.
                if entry.cloud_only {
                    stats.skipped += 1;
                    continue;
                }

                let full_path = dir.join(&entry.name);
                let doc_id = opaque_doc_id(&full_path);
                let fp = (entry.len, entry.modified);
                if self.fingerprints.get(&doc_id) == Some(&fp) {
                    stats.skipped += 1;
                    continue;
                }

                match ocr.extract_text(&full_path) {
                    Ok(raw_text) => {
                        self.insert_text(
                            doc_id,
                            dir.clone(),
                            entry.name,
                            entry.len,
                            entry.modified,
                            &raw_text,
                        );
                        stats.indexed += 1;
                    }
                    Err(_) => {
                        stats.failed += 1;
                    }
                }
            }
        }
        stats
    }

    /// Instant case-insensitive multi-word search across receipt fields and normalized text.
    pub fn search(&self, raw_query: &str, limit: usize) -> Vec<&KagazRecord> {
        if limit == 0 {
            return Vec::new();
        }
        let terms: Vec<String> = raw_query
            .split_whitespace()
            .map(|t| t.to_lowercase())
            .filter(|t| !t.is_empty())
            .collect();
        let mut out = Vec::new();
        for rec in self.records.values() {
            if out.len() >= limit {
                break;
            }
            if terms.is_empty() || record_matches(rec, &terms) {
                out.push(rec);
            }
        }
        out
    }

    /// Returns matching records as [`SearchHit`] entries ready to merge with `ks-file-index`.
    pub fn search_hits(&self, raw_query: &str, limit: usize) -> Vec<SearchHit> {
        self.search(raw_query, limit)
            .into_iter()
            .map(|rec| SearchHit {
                name: rec.os_name.clone(),
                place: rec.place.clone(),
                kind: Kind::File,
                len: rec.size_bytes,
                modified: rec.modified,
                connected: true,
                cloud_only: false,
            })
            .collect()
    }

    /// Exports all indexed receipts as strict RFC 4180 CSV (`\r\n`) for Dhan Khata import.
    /// Never includes full directory paths or raw document text.
    pub fn export_csv(&self) -> String {
        let mut out = String::from(
            "date,merchant,amount_paise,currency,category,doc_kind,line_items_count,source_name\r\n",
        );
        for rec in self.records.values() {
            let r = &rec.receipt;
            let row = [
                csv_field(r.date.as_deref().unwrap_or("")),
                csv_field(r.merchant.as_deref().unwrap_or("")),
                r.amount_paise.to_string(),
                csv_field(&r.currency),
                csv_field(&r.category),
                csv_field(r.kind.as_str()),
                r.line_items.len().to_string(),
                csv_field(&r.source_name),
            ];
            out.push_str(&row.join(","));
            out.push_str("\r\n");
        }
        out
    }
}

fn record_matches(rec: &KagazRecord, terms: &[String]) -> bool {
    let r = &rec.receipt;
    let mut hay = String::with_capacity(rec.normalized_md.len() + r.source_name.len() + 64);
    hay.push_str(&r.source_name);
    hay.push(' ');
    if let Some(m) = &r.merchant {
        hay.push_str(m);
        hay.push(' ');
    }
    if let Some(d) = &r.date {
        hay.push_str(d);
        hay.push(' ');
    }
    hay.push_str(&r.category);
    hay.push(' ');
    hay.push_str(&r.currency);
    hay.push(' ');
    hay.push_str(r.kind.as_str());
    hay.push(' ');
    for item in &r.line_items {
        hay.push_str(&item.description);
        hay.push(' ');
    }
    hay.push_str(&rec.normalized_md);
    let low = hay.to_lowercase();
    terms.iter().all(|t| low.contains(t.as_str()))
}

/// Generates a deterministic opaque FNV-1a 64-bit ID so raw paths never need logging or export.
pub fn opaque_doc_id(path: &Path) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in path.as_os_str().as_encoded_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("kgz-{h:016x}")
}

/// RFC 4180 field encoder with spreadsheet formula-injection neutralization for text fields.
/// Numeric columns (`amount_paise`, `line_items_count`) are formatted directly without this helper.
fn csv_field(value: &str) -> String {
    let safe = if value.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        format!("'{value}")
    } else {
        value.to_owned()
    };
    if safe.contains([',', '"', '\r', '\n']) {
        let escaped = safe.replace('"', "\"\"");
        format!("\"{escaped}\"")
    } else {
        safe
    }
}

/// `MarkItDown`-style text/HTML/table normalization into clean Markdown with zero external crates.
pub fn normalize_to_markdown(raw: &str) -> String {
    let stripped = if raw.contains('<') && raw.contains('>') {
        strip_html_basic(raw)
    } else {
        raw.to_owned()
    };
    let decoded = decode_html_entities(&stripped);

    let mut out_lines: Vec<String> = Vec::new();
    let mut table_buf: Vec<Vec<String>> = Vec::new();
    let mut prev_blank = false;

    for raw_line in decoded.lines() {
        let clean = strip_control_chars(raw_line);
        let trimmed = clean.trim();
        if trimmed.is_empty() {
            flush_table(&mut table_buf, &mut out_lines);
            if !prev_blank && !out_lines.is_empty() {
                out_lines.push(String::new());
                prev_blank = true;
            }
            continue;
        }
        prev_blank = false;

        if let Some(cols) = split_table_row(trimmed) {
            table_buf.push(cols);
        } else {
            flush_table(&mut table_buf, &mut out_lines);
            out_lines.push(collapse_spaces(trimmed));
        }
    }
    flush_table(&mut table_buf, &mut out_lines);

    while out_lines.last().is_some_and(String::is_empty) {
        out_lines.pop();
    }
    out_lines.join("\n")
}

fn strip_control_chars(s: &str) -> String {
    s.chars()
        .filter(|&c| {
            c == '\t'
                || (!c.is_control()
                    && !matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'))
        })
        .collect()
}

fn collapse_spaces(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_space = false;
    for ch in s.chars() {
        if ch == ' ' || ch == '\t' {
            if !in_space {
                out.push(' ');
                in_space = true;
            }
        } else {
            out.push(ch);
            in_space = false;
        }
    }
    out
}

fn split_table_row(line: &str) -> Option<Vec<String>> {
    // Already a Markdown separator row like `| --- | --- |`.
    if line.starts_with('|') && line.ends_with('|') && line.contains("---") {
        return None;
    }
    let low = line.to_ascii_lowercase();
    if low.starts_with("merchant:") || low.starts_with("vendor:") {
        return None;
    }
    if line.contains('\t') {
        let cols: Vec<String> = line
            .split('\t')
            .map(|c| collapse_spaces(c.trim()))
            .filter(|c| !c.is_empty())
            .collect();
        if cols.len() >= 2 {
            return Some(cols);
        }
    }
    if line.contains('|') {
        let cols: Vec<String> = line
            .trim_matches('|')
            .split('|')
            .map(|c| collapse_spaces(c.trim()))
            .filter(|c| !c.is_empty())
            .collect();
        if cols.len() >= 2 {
            return Some(cols);
        }
    }
    None
}

fn flush_table(buf: &mut Vec<Vec<String>>, out: &mut Vec<String>) {
    if buf.is_empty() {
        return;
    }
    let width = buf.iter().map(Vec::len).max().unwrap_or(0);
    if buf.len() == 1 || width < 2 {
        for row in buf.drain(..) {
            out.push(row.join(" | "));
        }
        return;
    }
    let header = &buf[0];
    out.push(format_md_row(header, width));
    let sep = (0..width).map(|_| "---").collect::<Vec<_>>().join(" | ");
    out.push(format!("| {sep} |"));
    for row in &buf[1..] {
        out.push(format_md_row(row, width));
    }
    buf.clear();
}

fn format_md_row(row: &[String], width: usize) -> String {
    let mut cols = Vec::with_capacity(width);
    for i in 0..width {
        cols.push(row.get(i).map(String::as_str).unwrap_or(""));
    }
    format!("| {} |", cols.join(" | "))
}

fn strip_html_basic(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let bytes = input.as_bytes();
    let mut in_table = false;
    let mut in_row = false;
    while i < bytes.len() {
        if bytes[i] == b'<'
            && let Some(rel_end) = input[i..].find('>')
        {
            let tag = input[i + 1..i + rel_end].trim().to_ascii_lowercase();
            let is_close = tag.starts_with('/');
            let name = tag
                .trim_start_matches('/')
                .split_whitespace()
                .next()
                .unwrap_or("");
            // Skip script/style blocks completely.
            if (name == "script" || name == "style") && !is_close {
                let close = format!("</{name}");
                if let Some(pos) = input[i..].to_ascii_lowercase().find(&close)
                    && let Some(end_close) = input[i + pos..].find('>')
                {
                    i += pos + end_close + 1;
                    continue;
                }
            }
            match name {
                "table" => {
                    in_table = !is_close;
                    in_row = false;
                    out.push('\n');
                }
                "tr" => {
                    if is_close {
                        in_row = false;
                        out.push('\n');
                    } else {
                        in_row = true;
                    }
                }
                "td" | "th" if !is_close => out.push('\t'),
                "br" | "p" | "div" | "li" | "h1" | "h2" | "h3" | "h4" => out.push('\n'),
                _ => {}
            }
            i += rel_end + 1;
            continue;
        }
        let ch = input[i..].chars().next().unwrap();
        if in_table && !in_row && ch.is_whitespace() {
            i += ch.len_utf8();
            continue;
        }
        if in_row && (ch == '\r' || ch == '\n') {
            out.push(' ');
            i += ch.len_utf8();
            continue;
        }
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn decode_html_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
        .replace("&#8377;", "₹")
        .replace("&rupee;", "₹")
}

/// Parses a monetary string into exact integer paise (minor units, `100 = 1.00`).
/// Supports Indian grouping (`1,23,456.78`), `₹`/`Rs.`/`INR`, `/-` suffixes, and negatives.
pub fn parse_amount_paise(raw: &str) -> Option<i64> {
    let mut s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let mut negative = false;
    if let Some(rest) = s.strip_prefix('-') {
        negative = true;
        s = rest.trim();
    } else if s.starts_with('(') && s.ends_with(')') {
        negative = true;
        s = s[1..s.len() - 1].trim();
    }

    // Strip common currency prefixes/suffixes.
    for prefix in ["₹", "INR", "inr", "Rs.", "rs.", "RS.", "Rs", "rs", "USD", "EUR", "$", "€"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim();
        }
    }
    if let Some(rest) = s.strip_prefix('-') {
        negative = true;
        s = rest.trim();
    }
    if let Some(rest) = s.strip_suffix("/-") {
        s = rest.trim();
    }

    // Retain only digits, commas, and a single decimal point.
    let cleaned: String = s
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == ',' || *c == '.')
        .filter(|c| *c != ',')
        .collect();
    if cleaned.is_empty() {
        return None;
    }

    let (whole_str, frac_str) = match cleaned.split_once('.') {
        Some((w, f)) => {
            if f.contains('.') {
                return None;
            }
            (w, f)
        }
        None => (cleaned.as_str(), ""),
    };
    if whole_str.is_empty() && frac_str.is_empty() {
        return None;
    }
    let whole: i64 = if whole_str.is_empty() {
        0
    } else {
        whole_str.parse().ok()?
    };
    let frac: i64 = match frac_str.len() {
        0 => 0,
        1 => frac_str.parse::<i64>().ok()? * 10,
        2 => frac_str.parse::<i64>().ok()?,
        _ => frac_str[..2].parse::<i64>().ok()?,
    };
    let paise = whole.checked_mul(100)?.checked_add(frac)?;
    Some(if negative { -paise } else { paise })
}

/// Extracts structured receipt fields (date, merchant, integer-paise amount, currency, line items).
pub fn extract_receipt(doc_id: &str, source_name: &str, normalized_md: &str) -> Receipt {
    let currency = detect_currency(normalized_md);
    let date = extract_date(normalized_md);
    let merchant = extract_merchant(normalized_md, source_name);
    let line_items = extract_line_items(normalized_md);
    let total_amount = extract_total_amount(normalized_md)
        .unwrap_or_else(|| line_items.iter().map(|i| i.amount_paise).sum());
    let category = detect_category(merchant.as_deref().unwrap_or(""), normalized_md);
    let kind = detect_doc_kind(source_name, normalized_md, total_amount);

    Receipt {
        doc_id: doc_id.to_owned(),
        date,
        merchant,
        amount_paise: total_amount,
        currency,
        category,
        kind,
        line_items,
        source_name: source_name.to_owned(),
    }
}

fn detect_currency(text: &str) -> String {
    if text.contains('₹') || text.contains("INR") || text.contains("Rs.") || text.contains("Rs ") {
        "INR".to_owned()
    } else if text.contains('$') || text.contains("USD") {
        "USD".to_owned()
    } else if text.contains('€') || text.contains("EUR") {
        "EUR".to_owned()
    } else {
        "INR".to_owned()
    }
}

fn detect_doc_kind(source_name: &str, text: &str, amount_paise: i64) -> DocKind {
    let low = format!("{source_name} {text}").to_lowercase();
    if low.contains("aadhaar")
        || low.contains("passport")
        || low.contains("pan card")
        || low.contains("driving licence")
        || low.contains("driving license")
        || low.contains("voter id")
    {
        DocKind::IdDocument
    } else if low.contains("tax invoice") || low.contains("invoice") {
        DocKind::Invoice
    } else if amount_paise != 0
        || low.contains("receipt")
        || low.contains("total")
        || low.contains("gst")
    {
        DocKind::Receipt
    } else if source_name.to_ascii_lowercase().ends_with(".pdf") {
        DocKind::Pdf
    } else {
        DocKind::Text
    }
}

fn detect_category(merchant: &str, text: &str) -> String {
    let low = format!("{merchant} {text}").to_lowercase();
    if low.contains("mart")
        || low.contains("grocery")
        || low.contains("groceries")
        || low.contains("supermarket")
        || low.contains("milk")
        || low.contains("vegetables")
        || low.contains("bread")
    {
        "groceries".to_owned()
    } else if low.contains("electricity")
        || low.contains("power")
        || low.contains("broadband")
        || low.contains("wifi")
        || low.contains("water bill")
        || low.contains("gas bill")
    {
        "utilities".to_owned()
    } else if low.contains("flight")
        || low.contains("airline")
        || low.contains("rail")
        || low.contains("irctc")
        || low.contains("uber")
        || low.contains("ola")
        || low.contains("fuel")
        || low.contains("petrol")
    {
        "travel".to_owned()
    } else if low.contains("pharmacy")
        || low.contains("hospital")
        || low.contains("clinic")
        || low.contains("medical")
        || low.contains("doctor")
    {
        "medical".to_owned()
    } else if low.contains("cafe")
        || low.contains("coffee")
        || low.contains("restaurant")
        || low.contains("bakery")
        || low.contains("tea")
    {
        "dining".to_owned()
    } else if low.contains("tax") || low.contains("tds") || low.contains("gst return") {
        "tax".to_owned()
    } else {
        "other".to_owned()
    }
}

fn extract_date(text: &str) -> Option<String> {
    for token in text.split(|c: char| !c.is_ascii_digit() && c != '-' && c != '/') {
        if token.len() == 10 {
            let b = token.as_bytes();
            // YYYY-MM-DD or YYYY/MM/DD
            if b[0..4].iter().all(u8::is_ascii_digit)
                && (b[4] == b'-' || b[4] == b'/')
                && b[5..7].iter().all(u8::is_ascii_digit)
                && b[7] == b[4]
                && b[8..10].iter().all(u8::is_ascii_digit)
            {
                let y = &token[0..4];
                let m: u32 = token[5..7].parse().ok()?;
                let d: u32 = token[8..10].parse().ok()?;
                if (1..=12).contains(&m) && (1..=31).contains(&d) {
                    return Some(format!("{y}-{m:02}-{d:02}"));
                }
            }
            // DD/MM/YYYY or DD-MM-YYYY
            if b[0..2].iter().all(u8::is_ascii_digit)
                && (b[2] == b'-' || b[2] == b'/')
                && b[3..5].iter().all(u8::is_ascii_digit)
                && b[5] == b[2]
                && b[6..10].iter().all(u8::is_ascii_digit)
            {
                let d: u32 = token[0..2].parse().ok()?;
                let m: u32 = token[3..5].parse().ok()?;
                let y = &token[6..10];
                if (1..=12).contains(&m) && (1..=31).contains(&d) {
                    return Some(format!("{y}-{m:02}-{d:02}"));
                }
            }
        }
    }
    None
}

fn extract_merchant(text: &str, source_name: &str) -> Option<String> {
    for line in text.lines() {
        let t = line.trim().trim_matches('#').trim();
        if t.is_empty() || t.starts_with('|') {
            continue;
        }
        let low = t.to_lowercase();
        if let Some(rest) = low.strip_prefix("merchant:") {
            let start = t.len() - rest.len();
            let val = t[start..].trim();
            if !val.is_empty() {
                return Some(val.to_owned());
            }
        }
        if let Some(rest) = low.strip_prefix("vendor:") {
            let start = t.len() - rest.len();
            let val = t[start..].trim();
            if !val.is_empty() {
                return Some(val.to_owned());
            }
        }
    }
    // Fallback: first non-table, non-date header line.
    for line in text.lines() {
        let t = line.trim().trim_matches('#').trim();
        if t.is_empty()
            || t.starts_with('|')
            || t.len() < 3
            || t.len() > 64
            || t.to_lowercase().starts_with("date:")
            || t.to_lowercase().starts_with("total")
            || t.to_lowercase().starts_with("tax invoice")
            || t.to_lowercase().starts_with("receipt")
        {
            continue;
        }
        if t.chars().any(char::is_alphabetic) {
            return Some(t.to_owned());
        }
    }
    let stem = source_name
        .rsplit_once('.')
        .map(|(s, _)| s)
        .unwrap_or(source_name);
    (!stem.is_empty()).then(|| stem.to_owned())
}

fn extract_total_amount(text: &str) -> Option<i64> {
    // Prefer "grand total" / "net total" / "amount due" / "total" from bottom up.
    for line in text.lines().rev() {
        let low = line.to_lowercase();
        if low.contains("subtotal") || low.contains("sub-total") || low.contains("sub total") {
            continue;
        }
        if (low.contains("grand total")
            || low.contains("net total")
            || low.contains("amount paid")
            || low.contains("amount due")
            || low.contains("total"))
            && let Some(val) = last_amount_on_line(line)
        {
            return Some(val);
        }
    }
    None
}

fn extract_line_items(text: &str) -> Vec<LineItem> {
    let mut items = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.contains("---") {
            continue;
        }
        let low = trimmed.to_lowercase();
        if low.contains("total")
            || low.contains("subtotal")
            || low.contains("gst")
            || low.contains("tax")
            || low.contains("date:")
            || low.contains("amount paid")
        {
            continue;
        }
        if trimmed.starts_with('|') && trimmed.ends_with('|') {
            let cols: Vec<&str> = trimmed
                .trim_matches('|')
                .split('|')
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .collect();
            if cols.len() >= 2
                && let Some(paise) = parse_amount_paise(cols[cols.len() - 1])
                && paise != 0
                && !cols[0].eq_ignore_ascii_case("item")
                && !cols[0].eq_ignore_ascii_case("description")
            {
                items.push(LineItem {
                    description: cols[0].to_owned(),
                    amount_paise: paise,
                });
            }
        }
    }
    items
}

fn last_amount_on_line(line: &str) -> Option<i64> {
    for part in line
        .split(['|', '\t', ':', '='])
        .rev()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(paise) = parse_amount_paise(part) {
            return Some(paise);
        }
    }
    for tok in line.split_whitespace().rev() {
        if let Some(paise) = parse_amount_paise(tok) {
            return Some(paise);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsys::{Bin, Entry, Meta, ReparseKind, Tick, Volume};
    use std::io;
    use std::sync::Mutex;

    struct FakeFs {
        entries: Vec<(PathBuf, Vec<Entry>)>,
    }

    impl Fs for FakeFs {
        fn meta(&self, _: &Path) -> io::Result<Meta> {
            Err(io::Error::from(io::ErrorKind::NotFound))
        }
        fn list(&self, dir: &Path) -> io::Result<Vec<Entry>> {
            Ok(self
                .entries
                .iter()
                .find(|(p, _)| p == dir)
                .map(|(_, e)| e.clone())
                .unwrap_or_default())
        }
        fn real_path(&self, path: &Path) -> io::Result<PathBuf> {
            Ok(path.to_path_buf())
        }
        fn volume(&self, _: &Path) -> io::Result<Volume> {
            Err(io::Error::from(io::ErrorKind::NotFound))
        }
        fn create_folder(&self, _: &Path) -> io::Result<()> {
            Ok(())
        }
        fn copy_file_hashed(&self, _: &Path, _: &Path, _: Tick<'_>) -> io::Result<[u8; 32]> {
            Ok([0; 32])
        }
        fn sync_and_hash_uncached(&self, _: &Path, _: Tick<'_>) -> io::Result<[u8; 32]> {
            Ok([0; 32])
        }
        fn copy_link(&self, _: &Path, _: &Path) -> io::Result<()> {
            Ok(())
        }
        fn finish(&self, _: &Path, _: &Meta) -> io::Result<()> {
            Ok(())
        }
        fn rename_new(&self, _: &Path, _: &Path) -> io::Result<()> {
            Ok(())
        }
        fn replace(&self, _: &Path, _: &Path) -> io::Result<()> {
            Ok(())
        }
        fn set_readonly(&self, _: &Path, _: bool) -> io::Result<()> {
            Ok(())
        }
        fn remove_file(&self, _: &Path) -> io::Result<()> {
            Ok(())
        }
        fn remove_link(&self, _: &Path, _: ReparseKind) -> io::Result<()> {
            Ok(())
        }
        fn remove_folder(&self, _: &Path) -> io::Result<()> {
            Ok(())
        }
        fn bin(&self, _: &Path) -> Bin {
            Bin::Yes
        }
        fn recycle(&self, _: &Path) -> io::Result<()> {
            Ok(())
        }
    }

    struct StubOcr {
        calls: Mutex<usize>,
        text: &'static str,
    }

    impl OcrBackend for StubOcr {
        fn backend_name(&self) -> &'static str {
            "stub-ocr"
        }
        fn extract_text(&self, _: &Path) -> Result<String, KagazError> {
            *self.calls.lock().unwrap() += 1;
            Ok(self.text.to_owned())
        }
    }

    #[test]
    fn parses_exact_integer_paise_amounts() {
        assert_eq!(parse_amount_paise("₹1,234.50"), Some(123_450));
        assert_eq!(parse_amount_paise("Rs. 1,23,456.78"), Some(12_345_678));
        assert_eq!(parse_amount_paise("450/-"), Some(45_000));
        assert_eq!(parse_amount_paise("-₹25.5"), Some(-2_550));
        assert_eq!(parse_amount_paise("INR 99"), Some(9_900));
        assert_eq!(parse_amount_paise("($12.34)"), Some(-1_234));
        assert_eq!(parse_amount_paise("not-a-number"), None);
    }

    #[test]
    fn normalizes_html_and_tables_to_markdown_and_extracts_receipt() {
        let html = r#"
            <html><body>
            <h2>Fresh Mart, Indiranagar</h2>
            <p>Date: 15/12/2026</p>
            <table>
              <tr><th>Item</th><th>Amount</th></tr>
              <tr><td>Milk 1L</td><td>₹64.00</td></tr>
              <tr><td>Bread</td><td>₹45.50</td></tr>
              <tr><td>Grand Total</td><td>₹109.50</td></tr>
            </table>
            <script>alert("ignore")</script>
            </body></html>
        "#;
        let md = normalize_to_markdown(html);
        assert!(!md.contains("alert"));
        assert!(md.contains("| --- | --- |"));
        assert!(md.contains("| Milk 1L | ₹64.00 |"));

        let receipt = extract_receipt("kgz-1", "bill.html", &md);
        assert_eq!(receipt.date.as_deref(), Some("2026-12-15"));
        assert_eq!(receipt.merchant.as_deref(), Some("Fresh Mart, Indiranagar"));
        assert_eq!(receipt.amount_paise, 10_950);
        assert_eq!(receipt.currency, "INR");
        assert_eq!(receipt.category, "groceries");
        assert_eq!(receipt.kind, DocKind::Receipt);
        assert_eq!(receipt.line_items.len(), 2);
        assert_eq!(receipt.line_items[0].amount_paise, 6_400);
    }

    #[test]
    fn ingest_skips_symlinks_cloud_only_and_unchanged_and_exports_rfc4180_csv() {
        let root = PathBuf::from("/receipts");
        let fs = FakeFs {
            entries: vec![(
                root.clone(),
                vec![
                    Entry {
                        name: OsString::from("fresh,mart.pdf"),
                        kind: Kind::File,
                        len: 2048,
                        modified: 100,
                        hidden: false,
                        to_folder: false,
                        cloud_only: false,
                        readonly: false,
                        reparse: ReparseKind::None,
                    },
                    Entry {
                        name: OsString::from("cloud.pdf"),
                        kind: Kind::File,
                        len: 512,
                        modified: 101,
                        hidden: false,
                        to_folder: false,
                        cloud_only: true,
                        readonly: false,
                        reparse: ReparseKind::None,
                    },
                    Entry {
                        name: OsString::from("link.pdf"),
                        kind: Kind::Link,
                        len: 0,
                        modified: 102,
                        hidden: false,
                        to_folder: false,
                        cloud_only: false,
                        readonly: false,
                        reparse: ReparseKind::Symlink,
                    },
                ],
            )],
        };
        let ocr = StubOcr {
            calls: Mutex::new(0),
            text: "Merchant: \"Fresh, Mart\"\nDate: 2026-12-20\nMilk\t₹60.00\nTotal: ₹60.00",
        };
        let mut idx = KagazIndex::new();
        let s1 = idx.ingest_folder(&fs, &root, &ocr, 100);
        assert_eq!(s1, IngestStats { scanned: 2, indexed: 1, skipped: 1, failed: 0 });
        assert_eq!(*ocr.calls.lock().unwrap(), 1);

        // Second pass skips unchanged file by fingerprint.
        let s2 = idx.ingest_folder(&fs, &root, &ocr, 100);
        assert_eq!(s2, IngestStats { scanned: 2, indexed: 0, skipped: 2, failed: 0 });
        assert_eq!(*ocr.calls.lock().unwrap(), 1);

        assert_eq!(idx.search("milk", 10).len(), 1);
        assert_eq!(idx.search("nonexistent", 10).len(), 0);
        assert_eq!(idx.search_hits("fresh", 10).len(), 1);

        let csv = idx.export_csv();
        assert!(csv.ends_with("\r\n"));
        assert!(csv.starts_with(
            "date,merchant,amount_paise,currency,category,doc_kind,line_items_count,source_name\r\n"
        ));
        assert!(csv.contains("\"\"\"Fresh, Mart\"\"\""));
        assert!(csv.contains(",6000,INR,groceries,receipt,"));
        assert!(csv.contains("\"fresh,mart.pdf\""));
        assert!(!csv.contains("/receipts"));
    }

    #[test]
    fn csv_export_neutralizes_formula_injection_and_keeps_numeric_amounts_raw() {
        // Direct encoder checks cover control-char prefixes as well as formula starters.
        assert_eq!(csv_field("=CMD|' /C calc'!A0"), "'=CMD|' /C calc'!A0");
        assert_eq!(csv_field("+1+1"), "'+1+1");
        assert_eq!(csv_field("-2+3"), "'-2+3");
        assert_eq!(csv_field("@SUM(A1)"), "'@SUM(A1)");
        assert_eq!(csv_field("\tleadtab"), "'\tleadtab");
        assert_eq!(csv_field("\rleadcr"), "\"'\rleadcr\"");
        assert_eq!(csv_field("=a,\"b\""), "\"'=a,\"\"b\"\"\"");
        assert_eq!(csv_field("Fresh Mart"), "Fresh Mart");

        // End-to-end receipt export neutralizes OCR merchant and source_name while keeping integer paise raw.
        let mut idx = KagazIndex::new();
        idx.insert_text(
            "kgz-f0".into(),
            PathBuf::from("/receipts"),
            OsString::from("=evil.pdf"),
            128,
            200,
            "Merchant: =CMD|' /C calc'!A0\nDate: 2026-12-25\nTotal: -₹25.00",
        );
        idx.insert_text(
            "kgz-f1".into(),
            PathBuf::from("/receipts"),
            OsString::from("+bad,file.pdf"),
            128,
            201,
            "Merchant: @SUM(A1)\nDate: 2026-12-25\nTotal: ₹50.00",
        );
        let csv = idx.export_csv();
        assert!(csv.contains("'=CMD|' /C calc'!A0"));
        assert!(csv.contains("'=evil.pdf"));
        assert!(csv.contains("'@SUM(A1)"));
        assert!(csv.contains("\"'+bad,file.pdf\""));
        assert!(csv.contains(",-2500,INR,"));
    }
}
