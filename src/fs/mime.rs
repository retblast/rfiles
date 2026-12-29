use std::env;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopApp {
    pub name: String,
    pub exec: String,
    pub desktop_id: String,
    pub mime_types: Vec<String>,
}

fn extension_mime(ext: &str) -> Option<&'static str> {
    Some(match ext.to_ascii_lowercase().as_str() {
        "txt" | "md" => "text/plain",
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "js" | "mjs" => "text/javascript",
        "json" => "application/json",
        "toml" => "text/plain",
        "rs" => "text/x-rust",
        "py" => "text/x-python",
        "c" | "h" => "text/x-c",
        "cpp" | "cc" => "text/x-c++",
        "sh" => "application/x-sh",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "mp3" => "audio/mpeg",
        "flac" => "audio/flac",
        "ogg" => "audio/ogg",
        "wav" => "audio/wav",
        "mp4" => "video/mp4",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "tar" => "application/x-tar",
        "gz" => "application/gzip",
        "desktop" => "application/x-desktop",
        _ => return None,
    })
}

pub fn detect_mime(path: &Path, is_dir: bool) -> &'static str {
    if is_dir {
        return "inode/directory";
    }
    path.extension()
        .and_then(std::ffi::OsStr::to_str)
        .and_then(extension_mime)
        .unwrap_or("application/octet-stream")
}

fn parse_key_value(section: &str, key: &str) -> Option<String> {
    section.lines().find_map(|line| {
        let (name, value) = line.split_once('=')?;
        if name.trim() == key {
            Some(value.trim().to_owned())
        } else {
            None
        }
    })
}

pub fn parse_desktop_entry(id: &str, content: &str) -> Option<DesktopApp> {
    if !content.starts_with("[Desktop Entry]") {
        return None;
    }
    // Parse only up to the next section header.
    let first_section = content.split("\n[").next().unwrap_or(content);
    if parse_key_value(first_section, "Type").as_deref() != Some("Application") {
        return None;
    }
    let name = parse_key_value(first_section, "Name")?;
    let exec = parse_key_value(first_section, "Exec")?;
    let mime_types = parse_key_value(first_section, "MimeType")
        .map(|value| {
            value
                .split(';')
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    Some(DesktopApp {
        name,
        exec,
        desktop_id: id.to_owned(),
        mime_types,
    })
}

pub fn find_handlers_for_mime(mime: &str) -> Vec<DesktopApp> {
    let dirs: Vec<PathBuf> = env::var_os("XDG_DATA_DIRS")
        .map(|value| env::split_paths(&value).collect())
        .unwrap_or_else(|| {
            vec![
                PathBuf::from("/usr/local/share"),
                PathBuf::from("/usr/share"),
            ]
        });
    let mut handlers = Vec::new();
    for dir in dirs {
        let Ok(entries) = fs::read_dir(dir.join("applications")) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(std::ffi::OsStr::to_str) != Some("desktop") {
                continue;
            }
            let Ok(content) = fs::read_to_string(&path) else {
                continue;
            };
            let id = path.file_stem().map_or_else(
                || path.display().to_string(),
                |stem| stem.to_string_lossy().into_owned(),
            );
            if let Some(app) = parse_desktop_entry(&id, &content)
                && app.mime_types.iter().any(|item| item == mime)
            {
                handlers.push(app);
            }
        }
    }
    handlers
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_known_extensions() {
        assert_eq!(detect_mime(Path::new("a.png"), false), "image/png");
        assert_eq!(detect_mime(Path::new("dir"), true), "inode/directory");
        assert_eq!(
            detect_mime(Path::new("x.unknown"), false),
            "application/octet-stream"
        );
    }

    #[test]
    fn parses_desktop_entry() {
        let app = parse_desktop_entry(
            "editor",
            "[Desktop Entry]\nType=Application\nName=Editor\nExec=editor %F\nMimeType=text/plain;application/json;\n",
        );
        assert_eq!(app.map(|a| a.name), Some("Editor".to_owned()));
    }

    #[test]
    fn rejects_non_application() {
        assert!(parse_desktop_entry("x", "[Desktop Entry]\nType=Link\nName=X\nExec=x\n").is_none());
    }
}
