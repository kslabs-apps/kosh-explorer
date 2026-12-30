//! Search interface (`Finder`), query words, scope (`ThisFolder` / `Everywhere`), and simple walk fallback.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::fsys::{Fs, Kind};
use crate::names;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SearchScope {
    #[default]
    ThisFolder,
    Everywhere,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    pub name: OsString,
    pub place: PathBuf,
    pub kind: Kind,
    pub len: u64,
    pub modified: i64,
    pub connected: bool,
    pub cloud_only: bool,
}

impl SearchHit {
    pub fn display_name(&self) -> String {
        names::display_name(&self.name)
    }

    pub fn path(&self) -> PathBuf {
        self.place.join(&self.name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SearchQuery {
    pub words: Vec<String>,
    pub exact_phrases: Vec<String>,
    pub scope: SearchScope,
    pub show_hidden: bool,
}

impl SearchQuery {
    pub fn parse(raw: &str, scope: SearchScope) -> Self {
        let mut q = Self { scope, ..Self::default() };
        let mut chars = raw.chars().peekable();
        while let Some(&c) = chars.peek() {
            if c.is_whitespace() {
                chars.next();
                continue;
            }
            if c == '"' {
                chars.next();
                let mut phrase = String::new();
                for nc in chars.by_ref() {
                    if nc == '"' {
                        break;
                    }
                    phrase.push(nc);
                }
                let p = phrase.to_lowercase();
                if !p.is_empty() {
                    q.exact_phrases.push(p);
                }
                continue;
            }
            let mut word = String::new();
            while let Some(&nc) = chars.peek() {
                if nc.is_whitespace() {
                    break;
                }
                word.push(nc);
                chars.next();
            }
            let w = word.to_lowercase();
            if !w.is_empty() {
                q.words.push(w);
            }
        }
        q
    }

    pub fn matches(&self, name: &str, place: &str) -> bool {
        let hay = format!("{place}/{name}").to_lowercase();
        let name_low = name.to_lowercase();
        self.words.iter().all(|w| {
            if let Some(ext) = w.strip_prefix("*.") {
                name_low.ends_with(&format!(".{ext}"))
            } else {
                hay.contains(w.as_str())
            }
        }) && self.exact_phrases.iter().all(|p| hay.contains(p.as_str()))
    }
}

/// Abstract finder implemented by `ks-file-index` later and [`WalkFinder`] as fallback.
pub trait Finder: Send + Sync {
    fn search(&self, query: &SearchQuery, root: &Path, limit: usize, cancel: &AtomicBool) -> Vec<SearchHit>;
}

/// Simple filesystem walk fallback (never follows links, never opens cloud-only files: F7, F16).
pub struct WalkFinder<'a> {
    pub fs: &'a dyn Fs,
}

impl Finder for WalkFinder<'_> {
    fn search(&self, query: &SearchQuery, root: &Path, limit: usize, cancel: &AtomicBool) -> Vec<SearchHit> {
        let mut out = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            if cancel.load(Ordering::Relaxed) || out.len() >= limit {
                break;
            }
            let Ok(entries) = self.fs.list(&dir) else { continue };
            let place_str = dir.to_string_lossy();
            for entry in entries {
                if cancel.load(Ordering::Relaxed) || out.len() >= limit {
                    break;
                }
                if !query.show_hidden && entry.hidden {
                    continue;
                }
                let name_str = entry.name.to_string_lossy();
                if query.matches(&name_str, &place_str) {
                    out.push(SearchHit {
                        name: entry.name.clone(),
                        place: dir.clone(),
                        kind: entry.kind,
                        len: entry.len,
                        modified: entry.modified,
                        connected: true,
                        cloud_only: entry.cloud_only,
                    });
                }
                // F7: Never follow links/junctions while searching.
                if entry.kind == Kind::Folder {
                    stack.push(dir.join(&entry.name));
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_words_phrases_and_glob() {
        let q = SearchQuery::parse(r#"wedding "2019 part" *.mp4"#, SearchScope::Everywhere);
        assert_eq!(q.words, ["wedding", "*.mp4"]);
        assert_eq!(q.exact_phrases, ["2019 part"]);
        assert!(q.matches("Wedding 2019 part 1.MP4", "/Films"));
        assert!(!q.matches("Wedding 2019.jpg", "/Films"));
    }
}
