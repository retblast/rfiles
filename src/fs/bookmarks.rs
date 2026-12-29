use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use crate::Result;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bookmark {
    pub label: String,
    pub path: PathBuf,
}

fn home_dir() -> Option<PathBuf> {
    env::var_os("HOME").map(PathBuf::from)
}

pub fn default_xdg_places() -> Vec<Bookmark> {
    let Some(home) = home_dir() else {
        return Vec::new();
    };
    let data_home = env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/share"));
    let mut places = Vec::new();
    let mut push = |label: &str, path: PathBuf| {
        places.push(Bookmark {
            label: label.to_owned(),
            path,
        })
    };
    push("Home", home.clone());
    push("Desktop", home.join("Desktop"));
    push("Documents", home.join("Documents"));
    push("Downloads", home.join("Downloads"));
    push("Music", home.join("Music"));
    push("Pictures", home.join("Pictures"));
    push("Videos", home.join("Videos"));
    push("Trash", data_home.join("Trash"));
    places
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push(hi * 16 + lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_encode(input: &str) -> String {
    let mut out = String::new();
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'/' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

pub fn parse_gtk_bookmarks(content: &str) -> Vec<Bookmark> {
    content
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            let (label, url) = line.split_once(char::is_whitespace)?;
            let url = url.trim();
            let path_str = url.strip_prefix("file://")?;
            if path_str.is_empty() {
                return None;
            }
            Some(Bookmark {
                label: label.to_owned(),
                path: PathBuf::from(percent_decode(path_str)),
            })
        })
        .collect()
}

pub fn format_gtk_bookmarks(bookmarks: &[Bookmark]) -> String {
    let mut out = String::new();
    for bookmark in bookmarks {
        out.push_str(&bookmark.label);
        out.push(' ');
        out.push_str(&format!(
            "file://{}",
            percent_encode(&bookmark.path.to_string_lossy())
        ));
        out.push('\n');
    }
    out
}

pub fn bookmarks_path() -> Result<PathBuf> {
    if let Some(config) = env::var_os("XDG_CONFIG_HOME") {
        return Ok(PathBuf::from(config).join("gtk-3.0").join("bookmarks"));
    }
    let home = home_dir()
        .ok_or_else(|| crate::Error::config("HOME is not set and XDG_CONFIG_HOME is not set"))?;
    Ok(home.join(".config").join("gtk-3.0").join("bookmarks"))
}

pub fn load_bookmarks() -> Result<Vec<Bookmark>> {
    let path = bookmarks_path()?;
    match fs::read_to_string(&path) {
        Ok(content) => Ok(parse_gtk_bookmarks(&content)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(source) => Err(crate::Error::io_path(&path, source)),
    }
}

pub fn save_bookmarks(bookmarks: &[Bookmark]) -> Result<()> {
    let path = bookmarks_path()?;
    if let Some(parent) = Path::new(&path).parent() {
        fs::create_dir_all(parent).map_err(|source| crate::Error::io_path(parent, source))?;
    }
    fs::write(&path, format_gtk_bookmarks(bookmarks))
        .map_err(|source| crate::Error::io_path(&path, source))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let bookmarks = vec![Bookmark {
            label: "Docs".to_owned(),
            path: PathBuf::from("/home/user/My Docs"),
        }];
        let text = format_gtk_bookmarks(&bookmarks);
        assert_eq!(parse_gtk_bookmarks(&text), bookmarks);
    }

    #[test]
    fn parse_ignores_comments_and_empty() {
        let parsed = parse_gtk_bookmarks("# comment\n\nHome file:///home/user\nbad line\n");
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].label, "Home");
        assert_eq!(parsed[0].path, PathBuf::from("/home/user"));
    }

    #[test]
    fn defaults_include_home_and_trash() {
        // Only assert shape when HOME is set; CI may unset it.
        if std::env::var_os("HOME").is_some() {
            let places = default_xdg_places();
            assert!(places.iter().any(|b| b.label == "Home"));
            assert!(places.iter().any(|b| b.label == "Trash"));
        }
    }
}
