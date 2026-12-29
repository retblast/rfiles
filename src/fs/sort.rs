use std::cmp::Ordering;

use crate::fs::entry::{FileEntry, FileKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortField {
    #[default]
    Name,
    Size,
    Modified,
    Type,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortDirection {
    #[default]
    Asc,
    Desc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SortOptions {
    pub field: SortField,
    pub direction: SortDirection,
    pub dirs_first: bool,
}

impl Default for SortOptions {
    fn default() -> Self {
        Self {
            field: SortField::Name,
            direction: SortDirection::Asc,
            dirs_first: true,
        }
    }
}

fn kind_rank(kind: FileKind) -> u8 {
    match kind {
        FileKind::Dir => 0,
        FileKind::File => 1,
        FileKind::Symlink => 2,
        FileKind::Other => 3,
    }
}

fn next_token(s: &str) -> Option<(&str, bool)> {
    let mut chars = s.chars().peekable();
    let first = chars.next()?;
    let is_digit = first.is_ascii_digit();
    let mut token = String::new();
    token.push(first);
    while let Some(c) = chars.peek().copied() {
        if c.is_ascii_digit() != is_digit {
            break;
        }
        token.push(c);
        chars.next();
    }
    Some((&s[..token.len()], is_digit))
}

pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut rest_a = a;
    let mut rest_b = b;
    loop {
        match (next_token(rest_a), next_token(rest_b)) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some((ta, da)), Some((tb, db))) => {
                let cmp = if da && db {
                    let na = ta.trim_start_matches('0');
                    let nb = tb.trim_start_matches('0');
                    na.len()
                        .cmp(&nb.len())
                        .then_with(|| na.cmp(nb))
                        .then_with(|| ta.len().cmp(&tb.len()))
                } else {
                    ta.to_lowercase()
                        .cmp(&tb.to_lowercase())
                        .then_with(|| ta.cmp(tb))
                };
                if cmp != Ordering::Equal {
                    return cmp;
                }
                rest_a = &rest_a[ta.len()..];
                rest_b = &rest_b[tb.len()..];
            }
        }
    }
}

pub fn sort_entries(entries: &mut [FileEntry], options: SortOptions) {
    entries.sort_by(|a, b| {
        if options.dirs_first {
            let a_dir = a.kind == FileKind::Dir;
            let b_dir = b.kind == FileKind::Dir;
            if a_dir != b_dir {
                return if a_dir {
                    Ordering::Less
                } else {
                    Ordering::Greater
                };
            }
        }
        let field_cmp = match options.field {
            SortField::Name => natural_cmp(&a.name, &b.name),
            SortField::Size => a.size.cmp(&b.size),
            SortField::Modified => match (a.modified, b.modified) {
                (Some(x), Some(y)) => x.cmp(&y),
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
            },
            SortField::Type => kind_rank(a.kind)
                .cmp(&kind_rank(b.kind))
                .then_with(|| natural_cmp(&a.name, &b.name)),
        };
        if options.direction == SortDirection::Desc && options.field != SortField::Modified {
            // Modified keeps None last in both directions; other fields invert.
            field_cmp.reverse()
        } else if options.direction == SortDirection::Desc {
            match (a.modified, b.modified) {
                (Some(x), Some(y)) => y.cmp(&x),
                _ => field_cmp,
            }
        } else {
            field_cmp
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn entry(name: &str, size: u64, kind: FileKind) -> FileEntry {
        FileEntry {
            path: PathBuf::from(name),
            name: name.to_owned(),
            kind,
            size,
            modified: None,
            is_hidden: false,
            is_symlink: false,
            symlink_target: None,
            mime_hint: "text/plain".to_owned(),
        }
    }

    #[test]
    fn natural_numbers() {
        assert!(natural_cmp("file2", "file10") == Ordering::Less);
        assert!(natural_cmp("file10", "file2") == Ordering::Greater);
        assert!(natural_cmp("a", "A") == Ordering::Greater);
        assert_eq!(natural_cmp("same", "same"), Ordering::Equal);
    }

    #[test]
    fn dirs_first_and_desc() {
        let mut entries = vec![
            entry("b.txt", 1, FileKind::File),
            entry("dir", 0, FileKind::Dir),
            entry("a.txt", 2, FileKind::File),
        ];
        sort_entries(
            &mut entries,
            SortOptions {
                field: SortField::Name,
                direction: SortDirection::Desc,
                dirs_first: true,
            },
        );
        assert_eq!(entries[0].name, "dir");
        assert_eq!(entries[1].name, "b.txt");
        assert_eq!(entries[2].name, "a.txt");
    }

    #[test]
    fn sort_by_size() {
        let mut entries = vec![
            entry("big", 10, FileKind::File),
            entry("small", 1, FileKind::File),
        ];
        sort_entries(
            &mut entries,
            SortOptions {
                field: SortField::Size,
                direction: SortDirection::Asc,
                dirs_first: false,
            },
        );
        assert_eq!(entries[0].name, "small");
    }
}
