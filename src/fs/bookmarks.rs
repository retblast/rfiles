use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::Result;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bookmark {
    pub label: String,
    pub path: PathBuf,
}

fn home_dir() -> Option<PathBuf> {
    env::var_os("HOME").map(PathBuf::from)
}

/// Absolute XDG variable value only; relative values are rejected per spec.
fn absolute_env(name: &str) -> Option<PathBuf> {
    let path = PathBuf::from(env::var_os(name)?);
    path.is_absolute().then_some(path)
}

pub fn default_xdg_places() -> Vec<Bookmark> {
    let Some(home) = home_dir() else {
        return Vec::new();
    };
    let data_home = absolute_env("XDG_DATA_HOME").unwrap_or_else(|| home.join(".local/share"));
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
            // Only local hosts: file:///path or file://localhost/path.
            let path_str = url
                .strip_prefix("file:///")
                .or_else(|| url.strip_prefix("file://localhost/"))?;
            if path_str.is_empty() {
                return None;
            }
            Some(Bookmark {
                label: label.to_owned(),
                path: PathBuf::from(format!("/{}", percent_decode(path_str))),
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
    if let Some(config) = absolute_env("XDG_CONFIG_HOME") {
        return Ok(config.join("gtk-3.0").join("bookmarks"));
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
        Err(source) => {
            log::warn!("failed to read bookmarks from {}: {source}", path.display());
            Err(crate::Error::io_path(&path, source))
        }
    }
}

pub fn save_bookmarks(bookmarks: &[Bookmark]) -> Result<()> {
    let path = bookmarks_path()?;
    save_bookmarks_to(&path, bookmarks)
}

fn save_bookmarks_to(path: &Path, bookmarks: &[Bookmark]) -> Result<()> {
    if fs::symlink_metadata(path)
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(false)
    {
        return Err(crate::Error::config(
            "refusing to overwrite a symlink bookmark file",
        ));
    }
    let Some(parent) = path.parent() else {
        return Err(crate::Error::config(
            "bookmark path has no parent directory",
        ));
    };
    fs::create_dir_all(parent).map_err(|source| crate::Error::io_path(parent, source))?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut attempt = 0u32;
    loop {
        let temp = parent.join(format!(
            ".bookmarks.tmp.{}-{stamp}-{attempt}",
            std::process::id()
        ));
        match OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(mut file) => {
                let result = write_and_rename(&mut file, &temp, path, bookmarks);
                if result.is_err() {
                    let _ = fs::remove_file(&temp);
                }
                return result;
            }
            Err(source) if source.kind() == std::io::ErrorKind::AlreadyExists => {
                attempt += 1;
                continue;
            }
            Err(source) => {
                return Err(crate::Error::io_path(&temp, source));
            }
        }
    }
}

fn write_and_rename(
    file: &mut File,
    temp: &Path,
    path: &Path,
    bookmarks: &[Bookmark],
) -> Result<()> {
    file.write_all(format_gtk_bookmarks(bookmarks).as_bytes())
        .map_err(|source| crate::Error::io_path(temp, source))?;
    file.sync_all()
        .map_err(|source| crate::Error::io_path(temp, source))?;
    fs::rename(temp, path).map_err(|source| crate::Error::io_path(path, source))?;
    Ok(())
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
    fn parse_accepts_localhost_and_rejects_remote_hosts() {
        let parsed = parse_gtk_bookmarks(
            "Local file://localhost/home/user\nRemote file://example.com/home/user\nOther file://host/path\n",
        );
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].label, "Local");
        assert_eq!(parsed[0].path, PathBuf::from("/home/user"));
    }

    #[test]
    fn defaults_include_home_and_trash() {
        if std::env::var_os("HOME").is_some() {
            let places = default_xdg_places();
            assert!(places.iter().any(|b| b.label == "Home"));
            assert!(places.iter().any(|b| b.label == "Trash"));
        }
    }

    #[test]
    fn atomic_save_writes_content_and_leaves_no_temp() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("rfiles-bookmarks-{}", std::process::id()));
        let path = dir.join("bookmarks");
        let bookmarks = vec![Bookmark {
            label: "Docs".to_owned(),
            path: PathBuf::from("/home/user/My Docs"),
        }];
        save_bookmarks_to(&path, &bookmarks)?;
        let written = fs::read_to_string(&path).map_err(crate::Error::io)?;
        assert_eq!(written, format_gtk_bookmarks(&bookmarks));
        assert_eq!(parse_gtk_bookmarks(&written), bookmarks);
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .map(|entries| entries.flatten().map(|e| e.path()).collect())
            .unwrap_or_default();
        assert_eq!(leftovers, vec![path.clone()]);
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn atomic_save_refuses_symlink_destination() -> Result<()> {
        let dir =
            std::env::temp_dir().join(format!("rfiles-bookmarks-symlink-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let target = dir.join("target");
        fs::write(&target, b"original").map_err(crate::Error::io)?;
        let link = dir.join("bookmarks");
        std::os::unix::fs::symlink(&target, &link).map_err(crate::Error::io)?;
        let err = save_bookmarks_to(&link, &[]).is_err();
        assert!(err);
        assert_eq!(
            fs::read_to_string(&target).map_err(crate::Error::io)?,
            "original"
        );
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }
}
