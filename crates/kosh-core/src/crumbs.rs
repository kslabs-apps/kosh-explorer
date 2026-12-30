//! Breadcrumbs for Windows (`C:\...`), UNC (`\\server\share\...`), and Unix (`/...`) paths.

use crate::names;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Crumb {
    pub label: String,
    pub path: String,
}

pub fn parse(raw: &str) -> Vec<Crumb> {
    let clean = names::strip_windows_extended(raw.trim());
    if clean.is_empty() {
        return Vec::new();
    }

    // UNC path: \\server\share\a\b
    if let Some(rest) = clean.strip_prefix(r"\\") {
        let parts: Vec<&str> = rest.split('\\').filter(|s| !s.is_empty()).collect();
        if parts.len() >= 2 {
            let root = format!(r"\\{}\{}", parts[0], parts[1]);
            let mut out = vec![Crumb { label: root.clone(), path: root.clone() }];
            let mut acc = root;
            for p in &parts[2..] {
                acc.push('\\');
                acc.push_str(p);
                out.push(Crumb { label: (*p).to_owned(), path: acc.clone() });
            }
            return out;
        }
        return vec![Crumb { label: clean.clone(), path: clean }];
    }

    // Windows drive path: C:\a\b
    let b = clean.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        let drive = format!("{}:\\", b[0] as char);
        let mut out = vec![Crumb { label: format!("{}:", b[0] as char), path: drive.clone() }];
        let rest = clean[2..].trim_start_matches(['\\', '/']);
        let mut acc = drive;
        for part in rest.split(['\\', '/']).filter(|s| !s.is_empty()) {
            if !acc.ends_with('\\') {
                acc.push('\\');
            }
            acc.push_str(part);
            out.push(Crumb { label: part.to_owned(), path: acc.clone() });
        }
        return out;
    }

    // Unix path: /a/b/c
    if clean.starts_with('/') {
        let mut out = vec![Crumb { label: "/".into(), path: "/".into() }];
        let mut acc = String::new();
        for part in clean.split('/').filter(|s| !s.is_empty()) {
            acc.push('/');
            acc.push_str(part);
            out.push(Crumb { label: part.to_owned(), path: acc.clone() });
        }
        return out;
    }

    vec![Crumb { label: clean.clone(), path: clean }]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn breadcrumbs_for_windows_unc_and_unix() {
        let w = parse(r"C:\Projects\Docs\2026");
        assert_eq!(w.len(), 4);
        assert_eq!((w[0].label.as_str(), w[0].path.as_str()), ("C:", r"C:\"));
        assert_eq!(w[3].path, r"C:\Projects\Docs\2026");

        let u = parse(r"\\server\share\films\2019");
        assert_eq!(u.len(), 3);
        assert_eq!(u[0].path, r"\\server\share");
        assert_eq!(u[2].path, r"\\server\share\films\2019");

        let x = parse("/Users/dev/Documents");
        assert_eq!(x.len(), 4);
        assert_eq!(x[0].path, "/");
        assert_eq!(x[3].path, "/Users/dev/Documents");
    }
}
