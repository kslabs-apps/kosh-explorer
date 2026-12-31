//! File names: which are allowed, a free one for "Keep both", and the order in a list.

use std::ffi::{OsStr, OsString};

use unicode_segmentation::UnicodeSegmentation;

/// Why a name cannot be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadName {
    Empty,
    /// `.` and `..`
    Dots,
    Sign(char),
    /// Windows drops a dot or a space at the end without a word.
    End,
    /// `CON`, `NUL`, `COM1` and the like, also with an ending.
    Reserved,
    TooLong,
}

const LONGEST: usize = 255;

/// Checks a name that a person typed, for the system it is meant for.
pub fn check(name: &str, windows: bool) -> Result<(), BadName> {
    if name.trim().is_empty() {
        return Err(BadName::Empty);
    }
    if name == "." || name == ".." {
        return Err(BadName::Dots);
    }
    let bad = |c: char| c == '\0' || c == '/' || (windows && (c < ' ' || r#"\:*?"<>|"#.contains(c)));
    if let Some(c) = name.chars().find(|c| bad(*c)) {
        return Err(BadName::Sign(c));
    }
    if windows {
        if name.ends_with(['.', ' ']) {
            return Err(BadName::End);
        }
        let stem = name.split('.').next().unwrap_or(name).trim_end().to_ascii_uppercase();
        let numbered = |s: &str| ["COM", "LPT"].iter().any(|p| s.strip_prefix(p).is_some_and(|n| matches!(n, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")));
        if ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&stem.as_str()) || numbered(&stem) {
            return Err(BadName::Reserved);
        }
    }
    if units(name, windows) > LONGEST {
        return Err(BadName::TooLong);
    }
    Ok(())
}

fn units(name: &str, windows: bool) -> usize {
    if windows { name.encode_utf16().count() } else { name.len() }
}

/// Where the ending begins: `film.tar.gz` ends in `.tar.gz`, `.profile` has none.
pub fn ending_at(name: &str) -> usize {
    let Some(dot) = name.rfind('.').filter(|d| *d > 0) else { return name.len() };
    if let Some(inner) = name[..dot].rfind('.').filter(|d| *d > 0)
        && name[inner..dot].eq_ignore_ascii_case(".tar")
    {
        return inner;
    }
    dot
}

/// `film.mp4`, 2 → `film (2).mp4`. A folder has no ending. A name near the limit gives up signs of its stem.
pub fn numbered(name: &OsStr, number: u32, folder: bool, windows: bool) -> OsString {
    let Some(text) = name.to_str() else {
        let mut out = name.to_os_string();
        out.push(format!(" ({number})"));
        return out;
    };
    let (stem, ending) = text.split_at(if folder { text.len() } else { ending_at(text) });
    // `film (2).mp4` becomes `film (3).mp4`, not `film (2) (2).mp4`.
    let stem = match stem.strip_suffix(')').and_then(|s| s.rsplit_once(" (")) {
        Some((before, n)) if !before.is_empty() && n.len() < 5 && !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => before,
        _ => stem,
    };
    let tail = format!(" ({number}){ending}");
    let mut stem = stem;
    while units(stem, windows) + units(&tail, windows) > LONGEST {
        match stem.grapheme_indices(true).next_back() {
            Some((at, _)) if at > 0 => stem = &stem[..at],
            _ => break,
        }
    }
    format!("{stem}{tail}").into()
}

/// Shows hidden bidi override / direction characters visibly as `[U+XXXX]` (F17),
/// preventing spoofed filenames like `photo\u{202E}gpj.exe` from looking like pictures.
pub fn display_name(name: &OsStr) -> String {
    let text = name.to_string_lossy();
    let is_bidi = |c: char| {
        matches!(
            c,
            '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
        )
    };
    if !text.contains(is_bidi) {
        return text.into_owned();
    }
    let mut out = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        if is_bidi(c) {
            out.push_str(&format!("[U+{:04X}]", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

/// Real file extension in lowercase (without leading dot), never fooled by bidi overrides (F17).
pub fn real_extension(name: &OsStr) -> Option<String> {
    let text = name.to_string_lossy();
    let at = ending_at(&text);
    if at >= text.len() {
        return None;
    }
    let ext = text[at..].trim_start_matches('.');
    (!ext.is_empty()).then(|| ext.to_lowercase())
}

/// Converts a Windows path to extended-length `\\?\` or `\\?\UNC\` form so paths >260 chars work (F17).
/// Normalizes `/` to `\` because the Win32 `\\?\` prefix disables path normalization.
pub fn windows_extended_path(path: &str) -> String {
    if path.starts_with(r"\\?\") || path.starts_with(r"\\.\") {
        return path.replace('/', r"\");
    }
    if let Some(unc) = path.strip_prefix(r"\\") {
        format!(r"\\?\UNC\{}", unc.replace('/', r"\"))
    } else if path.len() >= 2 && path.as_bytes()[1] == b':' {
        format!(r"\\?\{}", path.replace('/', r"\"))
    } else {
        path.to_owned()
    }
}

/// Strips a `\\?\` or `\\?\UNC\` prefix for display or component comparison normalization (F4).
pub fn strip_windows_extended(path: &str) -> String {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = path.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        path.to_owned()
    }
}

/// Two names that differ only in the case of their letters.
pub fn only_case_differs(a: &OsStr, b: &OsStr) -> bool {
    a != b && a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

/// A key whose byte order is the order people expect: letter case does not count, and `file 2` is before `file 10`.
pub fn order_key(name: &OsStr) -> Box<[u8]> {
    let text = name.to_string_lossy();
    let mut key = Vec::with_capacity(text.len() + 6);
    let bytes = text.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        let b = bytes[at];
        if b.is_ascii_digit() {
            let end = bytes[at..].iter().position(|b| !b.is_ascii_digit()).map_or(bytes.len(), |n| at + n);
            let zeros = bytes[at..end].iter().take_while(|b| **b == b'0').count().min(end - at - 1);
            let digits = &bytes[at + zeros..end];
            // Longer numbers are larger; the length stands before the digits. A name has at most 255 signs.
            key.extend([b'0', digits.len().min(255) as u8]);
            key.extend(digits);
            at = end;
        } else if b.is_ascii() {
            key.push(b.to_ascii_lowercase());
            at += 1;
        } else {
            let c = text[at..].chars().next().expect("not at the end");
            let mut four = [0; 4];
            c.to_lowercase().for_each(|l| key.extend(l.encode_utf8(&mut four).as_bytes()));
            at += c.len_utf8();
        }
    }
    key.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_windows_cannot_hold_is_refused_there_only() {
        for (name, why) in [
            ("", BadName::Empty), ("  ", BadName::Empty), ("..", BadName::Dots), ("a/b", BadName::Sign('/')), ("a:b", BadName::Sign(':')), ("a\tb", BadName::Sign('\t')),
            ("end.", BadName::End), ("end ", BadName::End), ("CON", BadName::Reserved), ("con.txt", BadName::Reserved), ("Lpt9.tar.gz", BadName::Reserved), ("COM¹", BadName::Reserved),
        ] {
            assert_eq!(check(name, true), Err(why), "{name:?}");
        }
        for name in ["a:b", "end.", "CON", "a\\b"] {
            assert_eq!(check(name, false), Ok(()), "{name:?}");
        }
        for name in ["शादी 2019.mp4", ".profile", "COM10", "console", "a.b.c"] {
            assert_eq!((check(name, true), check(name, false)), (Ok(()), Ok(())), "{name:?}");
        }
        assert_eq!(check(&"अ".repeat(255), true), Ok(()));
        assert_eq!(check(&"अ".repeat(86), false), Err(BadName::TooLong));
        assert_eq!(check(&"a".repeat(256), true), Err(BadName::TooLong));
    }

    #[test]
    fn keep_both_finds_a_name_beside_the_old_one() {
        let n = |name: &str, number, folder| numbered(OsStr::new(name), number, folder, true).into_string().unwrap();
        assert_eq!(n("film.mp4", 2, false), "film (2).mp4");
        assert_eq!(n("film (2).mp4", 3, false), "film (3).mp4");
        assert_eq!(n("a.tar.gz", 2, false), "a (2).tar.gz");
        assert_eq!(n("v1.2", 2, true), "v1.2 (2)");
        assert_eq!(n(".profile", 2, false), ".profile (2)");
        assert_eq!(n("trip (Goa)", 2, true), "trip (Goa) (2)");
        assert_eq!(n("(2)", 2, true), "(2) (2)");
        let long = n(&format!("{}.mp4", "क्ष".repeat(83)), 2, false);
        assert!(check(&long, true).is_ok() && long.ends_with("क्ष (2).mp4"), "{long}");
    }

    #[test]
    fn names_are_ordered_as_people_expect() {
        let mut names = ["file 10", "File 2", "file 02b", "b", "A", "file", "घर", "कमल", "file 2", "1000", "9", "Ünder", "zebra"].map(OsStr::new).to_vec();
        names.sort_by_key(|n| order_key(n));
        let names: Vec<_> = names.iter().map(|n| n.to_str().unwrap()).collect();
        assert_eq!(names, ["9", "1000", "A", "b", "file", "File 2", "file 2", "file 02b", "file 10", "zebra", "Ünder", "कमल", "घर"]);
    }

    #[test]
    fn only_the_case() {
        assert!(only_case_differs(OsStr::new("Readme"), OsStr::new("README")));
        assert!(!only_case_differs(OsStr::new("Readme"), OsStr::new("Readme")));
        assert!(!only_case_differs(OsStr::new("Readme"), OsStr::new("Read me")));
    }

    #[test]
    fn bidi_override_is_shown_and_real_extension_wins_f17() {
        let spoof = OsStr::new("photo\u{202E}gpj.exe");
        assert_eq!(display_name(spoof), "photo[U+202E]gpj.exe");
        assert_eq!(real_extension(spoof).as_deref(), Some("exe"));

        let isolate = OsStr::new("a\u{2066}b\u{2069}.pdf");
        assert_eq!(display_name(isolate), "a[U+2066]b[U+2069].pdf");
        assert_eq!(real_extension(isolate).as_deref(), Some("pdf"));
        assert_eq!(real_extension(OsStr::new(".gitignore")), None);
    }

    #[test]
    fn windows_extended_paths_f17() {
        assert_eq!(windows_extended_path(r"C:\Work\file.txt"), r"\\?\C:\Work\file.txt");
        assert_eq!(windows_extended_path(r"C:\Work/sub\file.txt"), r"\\?\C:\Work\sub\file.txt"); // issue: KE-001
        assert_eq!(windows_extended_path(r"\\?\C:\Work"), r"\\?\C:\Work");
        assert_eq!(windows_extended_path(r"\\?\C:\Work/sub"), r"\\?\C:\Work\sub"); // issue: KE-001
        assert_eq!(windows_extended_path(r"\\server\share\dir"), r"\\?\UNC\server\share\dir");
        assert_eq!(windows_extended_path(r"\\server\share/dir"), r"\\?\UNC\server\share\dir"); // issue: KE-001
        assert_eq!(strip_windows_extended(r"\\?\UNC\server\share"), r"\\server\share");
        assert_eq!(strip_windows_extended(r"\\?\C:\Work"), r"C:\Work");
    }

    #[test]
    fn all_control_chars_and_reserved_names_refused_f15() {
        for c in '\x00'..='\x1F' {
            let s = format!("a{c}b");
            assert!(matches!(check(&s, true), Err(BadName::Sign(_))), "control char {c:?}");
        }
        for name in ["CON", "PRN", "AUX", "NUL", "COM1", "COM9", "LPT1", "LPT9", "CON.txt", "nul.mp4", "com3.tar.gz", "lpt9.png", "foo ", "bar."] {
            assert!(check(name, true).is_err(), "expected error for {name:?}");
        }
    }
}
