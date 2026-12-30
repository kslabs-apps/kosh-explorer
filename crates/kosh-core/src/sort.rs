//! Natural sorting for folder rows.
//!
//! Default Name sort groups folders above files. Size sort orders purely by size (ledger view).

use std::cmp::Ordering;

use crate::fsys::{Entry, Kind};
use crate::names;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortBy {
    #[default]
    Name,
    Size,
    Kind,
    Modified,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SortOrder {
    pub by: SortBy,
    pub descending: bool,
}

/// Precomputed row sort key so sorting 100,000 rows allocates minimally.
pub fn sort_entries(entries: &mut [Entry], order: SortOrder) {
    match order.by {
        SortBy::Name => {
            let mut keyed: Vec<(bool, Box<[u8]>, usize)> = entries
                .iter()
                .enumerate()
                .map(|(i, e)| (e.kind == Kind::Folder || e.to_folder, names::order_key(&e.name), i))
                .collect();
            keyed.sort_unstable_by(|a, b| {
                // Folders grouped above files regardless of ascending/descending.
                b.0.cmp(&a.0).then_with(|| {
                    let ord = a.1.cmp(&b.1);
                    if order.descending { ord.reverse() } else { ord }
                })
            });
            apply_permutation(entries, &keyed.into_iter().map(|t| t.2).collect::<Vec<_>>());
        }
        SortBy::Size => {
            // Pure size order (no folder grouping), matching approved ledger mock-ups.
            entries.sort_unstable_by(|a, b| {
                let ord = a.len.cmp(&b.len);
                let ord = if order.descending { ord.reverse() } else { ord };
                if ord != Ordering::Equal {
                    ord
                } else {
                    names::order_key(&a.name).cmp(&names::order_key(&b.name))
                }
            });
        }
        SortBy::Kind => {
            entries.sort_unstable_by(|a, b| {
                let ka = if a.kind == Kind::Folder || a.to_folder {
                    String::new()
                } else {
                    names::real_extension(&a.name).unwrap_or_default()
                };
                let kb = if b.kind == Kind::Folder || b.to_folder {
                    String::new()
                } else {
                    names::real_extension(&b.name).unwrap_or_default()
                };
                let ord = ka.cmp(&kb);
                let ord = if order.descending { ord.reverse() } else { ord };
                if ord != Ordering::Equal {
                    ord
                } else {
                    names::order_key(&a.name).cmp(&names::order_key(&b.name))
                }
            });
        }
        SortBy::Modified => {
            entries.sort_unstable_by(|a, b| {
                let ord = a.modified.cmp(&b.modified);
                let ord = if order.descending { ord.reverse() } else { ord };
                if ord != Ordering::Equal {
                    ord
                } else {
                    names::order_key(&a.name).cmp(&names::order_key(&b.name))
                }
            });
        }
    }
}

fn apply_permutation<T>(data: &mut [T], perm: &[usize]) {
    let mut visited = vec![false; perm.len()];
    for i in 0..perm.len() {
        if visited[i] || perm[i] == i {
            continue;
        }
        let mut cur = i;
        while !visited[cur] {
            visited[cur] = true;
            let next = perm[cur];
            if next != i && !visited[next] {
                data.swap(cur, next);
            }
            cur = next;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsys::ReparseKind;
    use std::ffi::OsString;

    fn mk(name: &str, kind: Kind, len: u64, modified: i64) -> Entry {
        Entry {
            name: OsString::from(name),
            kind,
            len,
            modified,
            hidden: false,
            to_folder: kind == Kind::Folder,
            cloud_only: false,
            readonly: false,
            reparse: ReparseKind::None,
        }
    }

    #[test]
    fn name_groups_folders_and_size_is_pure() {
        let mut rows = vec![
            mk("file 10.txt", Kind::File, 500, 2),
            mk("Zebra", Kind::Folder, 100, 1),
            mk("file 2.txt", Kind::File, 900, 3),
            mk("Alpha", Kind::Folder, 50, 4),
        ];
        sort_entries(&mut rows, SortOrder { by: SortBy::Name, descending: false });
        let names: Vec<_> = rows.iter().map(|e| e.name.to_str().unwrap()).collect();
        assert_eq!(names, ["Alpha", "Zebra", "file 2.txt", "file 10.txt"]);

        sort_entries(&mut rows, SortOrder { by: SortBy::Size, descending: true });
        let sizes: Vec<_> = rows.iter().map(|e| e.len).collect();
        assert_eq!(sizes, [900, 500, 100, 50]);
    }

    #[test]
    fn sorts_100k_rows_cleanly() {
        let mut rows: Vec<Entry> = (0..100_000u32)
            .map(|i| mk(&format!("item_{}.bin", 100_000 - i), Kind::File, u64::from(i), i64::from(i)))
            .collect();
        sort_entries(&mut rows, SortOrder { by: SortBy::Size, descending: true });
        assert_eq!(rows[0].len, 99_999);
        assert_eq!(rows[99_999].len, 0);
    }
}
