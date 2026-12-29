//! File-type filters for the picker.

use crate::Result;
use std::fmt;

/// One pattern in a filter: a filename glob or a MIME type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FilterPattern {
    Glob(String),
    Mime(String),
}

impl fmt::Display for FilterPattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Glob(p) | Self::Mime(p) => f.write_str(p),
        }
    }
}

/// A named group of patterns. An entry matches when any pattern matches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileFilter {
    pub name: String,
    pub patterns: Vec<FilterPattern>,
}

impl FileFilter {
    /// Filter matching every file: a single `*` glob.
    pub fn all_files() -> Self {
        Self {
            name: "All files".to_owned(),
            patterns: vec![FilterPattern::Glob("*".to_owned())],
        }
    }

    /// True when `name` matches a glob pattern or `mime` matches a MIME pattern.
    pub fn matches_entry(&self, name: &str, mime: &str) -> bool {
        self.patterns.iter().any(|p| match p {
            FilterPattern::Glob(g) => glob_match(g, name),
            FilterPattern::Mime(m) => mime_matches(m, mime),
        })
    }
}

fn mime_matches(pattern: &str, mime: &str) -> bool {
    let (p, m) = (
        pattern.trim().to_ascii_lowercase(),
        mime.trim().to_ascii_lowercase(),
    );
    if p == "*" || p == "*/*" {
        return true;
    }
    if let Some((pt, ps)) = p.split_once('/')
        && let Some((mt, _)) = m.split_once('/')
    {
        return pt == mt && ps == "*";
    }
    p == m
}

/// Case-insensitive glob match supporting `*`, `?`, and `[a-z]` / `[!a]` classes.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().flat_map(char::to_lowercase).collect();
    let t: Vec<char> = text.chars().flat_map(char::to_lowercase).collect();
    glob_inner(&p, &t)
}

fn glob_inner(p: &[char], t: &[char]) -> bool {
    if p.is_empty() {
        return t.is_empty();
    }
    match p[0] {
        '*' => {
            let mut skip = 1;
            while skip < p.len() && p[skip] == '*' {
                skip += 1;
            }
            let rest = &p[skip..];
            (0..=t.len()).any(|k| glob_inner(rest, &t[k..]))
        }
        '?' if !t.is_empty() => glob_inner(&p[1..], &t[1..]),
        '[' if !t.is_empty() => match class_end(p) {
            Some(end) => {
                if class_matches(&p[1..end], t[0]) {
                    glob_inner(&p[end + 1..], &t[1..])
                } else {
                    false
                }
            }
            None => p[0] == t[0] && glob_inner(&p[1..], &t[1..]),
        },
        c if !t.is_empty() && c == t[0] => glob_inner(&p[1..], &t[1..]),
        _ => false,
    }
}

fn class_end(p: &[char]) -> Option<usize> {
    let start = if p.get(1) == Some(&'!') || p.get(1) == Some(&'^') {
        2
    } else {
        1
    };
    p.iter()
        .skip(start)
        .position(|&c| c == ']')
        .map(|pos| pos + start)
}

fn class_matches(class: &[char], ch: char) -> bool {
    let (negate, body) = match class.first() {
        Some('!') | Some('^') => (true, &class[1..]),
        _ => (false, class),
    };
    let mut matched = false;
    let mut i = 0;
    while i < body.len() {
        if i + 2 < body.len() && body[i + 1] == '-' {
            if body[i] <= ch && ch <= body[i + 2] {
                matched = true;
            }
            i += 3;
        } else {
            if body[i] == ch {
                matched = true;
            }
            i += 1;
        }
    }
    matched != negate
}

/// Parse D-Bus portal filters.
///
/// Input is the flattened `(s, a(us))` form used by the xdg-desktop-portal
/// `FileChooser` API: a sequence of `(name, patterns)` pairs where each
/// pattern is `(u32 type, s value)` and type `0` is a glob, `1` is a MIME type.
/// Unknown types are skipped. An empty input yields the all-files filter.
pub fn parse_portal_filters(input: &[(String, Vec<(u32, String)>)]) -> Result<Vec<FileFilter>> {
    if input.is_empty() {
        return Ok(vec![FileFilter::all_files()]);
    }
    let mut filters = Vec::with_capacity(input.len());
    for (name, raw) in input {
        if name.trim().is_empty() {
            continue;
        }
        let mut patterns = Vec::new();
        for (kind, value) in raw {
            if value.trim().is_empty() {
                continue;
            }
            let pattern = match kind {
                0 => FilterPattern::Glob(value.clone()),
                1 => FilterPattern::Mime(value.clone()),
                _ => continue,
            };
            patterns.push(pattern);
        }
        if patterns.is_empty() {
            continue;
        }
        filters.push(FileFilter {
            name: name.clone(),
            patterns,
        });
    }
    if filters.is_empty() {
        return Ok(vec![FileFilter::all_files()]);
    }
    Ok(filters)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_star_and_question() {
        assert!(glob_match("*.rs", "main.rs"));
        assert!(!glob_match("*.rs", "main.rs.bak"));
        assert!(glob_match("?.rs", "a.rs"));
        assert!(!glob_match("?.rs", "ab.rs"));
        assert!(glob_match("*", "anything.txt"));
    }

    #[test]
    fn glob_case_insensitive_and_classes() {
        assert!(glob_match("*.RS", "Main.Rs"));
        assert!(glob_match("[a-c]*.txt", "b1.txt"));
        assert!(!glob_match("[a-c]*.txt", "d1.txt"));
        assert!(glob_match("[!a-c].txt", "d.txt"));
        assert!(!glob_match("[!a-c].txt", "b.txt"));
    }

    #[test]
    fn all_files_matches_anything() {
        let f = FileFilter::all_files();
        assert!(f.matches_entry("x.bin", "application/octet-stream"));
    }

    #[test]
    fn mime_and_glob_matching() {
        let f = FileFilter {
            name: "Images".into(),
            patterns: vec![
                FilterPattern::Glob("*.png".into()),
                FilterPattern::Mime("image/*".into()),
            ],
        };
        assert!(f.matches_entry("a.png", "text/plain"));
        assert!(f.matches_entry("a.jpg", "image/jpeg"));
        assert!(!f.matches_entry("a.jpg", "text/plain"));
    }

    #[test]
    fn parse_portal_filters_empty_is_all_files() {
        if let Ok(parsed) = parse_portal_filters(&[]) {
            assert_eq!(parsed, vec![FileFilter::all_files()]);
        } else {
            panic!("empty filters must parse");
        }
    }

    #[test]
    fn parse_portal_filters_skips_malformed_patterns_and_filters() {
        let input = vec![
            (
                "Good".to_owned(),
                vec![
                    (0, "*.txt".to_owned()),
                    (9, "x".to_owned()),
                    (0, "  ".to_owned()),
                ],
            ),
            ("Bad".to_owned(), vec![(9, "x".to_owned())]),
            (" ".to_owned(), vec![(0, "*.rs".to_owned())]),
            ("Images".to_owned(), vec![(1, "image/*".to_owned())]),
        ];
        let Ok(parsed) = parse_portal_filters(&input) else {
            panic!("malformed filters must not fail the whole list");
        };
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].name, "Good");
        assert_eq!(
            parsed[0].patterns,
            vec![FilterPattern::Glob("*.txt".to_owned())]
        );
        assert_eq!(parsed[1].name, "Images");
    }

    #[test]
    fn parse_portal_filters_converts_kinds() {
        let input = vec![(
            "Text".to_owned(),
            vec![
                (0, "*.txt".to_owned()),
                (1, "text/plain".to_owned()),
                (9, "x".to_owned()),
            ],
        )];
        if let Ok(parsed) = parse_portal_filters(&input) {
            assert_eq!(parsed.len(), 1);
            assert_eq!(parsed[0].patterns.len(), 2);
        } else {
            panic!("portal filters must parse");
        }
    }
}
