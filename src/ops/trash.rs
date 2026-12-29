use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use chrono::{DateTime, NaiveDateTime, Utc};

use crate::{Error, Result};

/// One entry in a FreeDesktop Trash location.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashEntry {
    pub id: String,
    pub original_path: PathBuf,
    pub trash_file: PathBuf,
    pub info_path: PathBuf,
    pub deleted_at: DateTime<Utc>,
}

/// Default Trash root: `$XDG_DATA_HOME/Trash` or `~/.local/share/Trash`.
pub fn trash_root() -> Result<PathBuf> {
    if let Some(data_home) = std::env::var_os("XDG_DATA_HOME")
        && !data_home.is_empty()
    {
        return Ok(PathBuf::from(data_home).join("Trash"));
    }
    match std::env::var_os("HOME") {
        Some(home) if !home.is_empty() => Ok(PathBuf::from(home).join(".local/share/Trash")),
        _ => Err(Error::config(
            "HOME is not set and XDG_DATA_HOME is not set",
        )),
    }
}

pub fn move_to_trash(src: &Path) -> Result<TrashEntry> {
    move_to_trash_in(src, &trash_root()?)
}

/// Move `src` into `trash_root` following the FreeDesktop Trash spec 1.0.
pub fn move_to_trash_in(src: &Path, trash_root: &Path) -> Result<TrashEntry> {
    let metadata = fs::symlink_metadata(src).map_err(|e| Error::io_path(src, e))?;
    let original_path = absolute_path(src)?;
    let files_dir = trash_root.join("files");
    let info_dir = trash_root.join("info");
    fs::create_dir_all(&files_dir).map_err(|e| Error::io_path(&files_dir, e))?;
    fs::create_dir_all(&info_dir).map_err(|e| Error::io_path(&info_dir, e))?;

    let base = src
        .file_name()
        .map_or_else(|| "trash".to_string(), |n| n.to_string_lossy().into_owned());
    let mut id = base.clone();
    let mut n = 1_u32;
    while info_dir.join(format!("{id}.trashinfo")).exists() || files_dir.join(&id).exists() {
        n += 1;
        id = format!("{base}.{n}");
    }

    let deleted_at = Utc::now();
    let (info_path, trash_file, id) = loop {
        let info_path = info_dir.join(format!("{id}.trashinfo"));
        let trash_file = files_dir.join(&id);
        match write_trashinfo(&info_path, &original_path, deleted_at) {
            Ok(()) => break (info_path, trash_file, id),
            Err(Error::AlreadyExists { .. }) => {
                n += 1;
                id = format!("{base}.{n}");
            }
            Err(err) => return Err(err),
        }
    };

    let moved = fs::rename(src, &trash_file)
        .or_else(|_| copy_and_remove(src, &trash_file, metadata.is_dir()));
    if let Err(err) = moved {
        let _ = fs::remove_file(&info_path);
        return Err(err);
    }
    Ok(TrashEntry {
        id,
        original_path,
        trash_file,
        info_path,
        deleted_at,
    })
}

pub fn list_trash_in(trash_root: &Path) -> Result<Vec<TrashEntry>> {
    let info_dir = trash_root.join("info");
    let Ok(entries) = fs::read_dir(&info_dir) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        if path.extension().and_then(std::ffi::OsStr::to_str) != Some("trashinfo") {
            continue;
        }
        if let Ok(parsed) = parse_trashinfo(&path, trash_root) {
            out.push(parsed);
        }
    }
    out.sort_by_key(|a| a.deleted_at);
    Ok(out)
}

pub fn validate_trash_id(id: &str) -> Result<()> {
    let valid = !id.is_empty()
        && id != "."
        && id != ".."
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if !valid {
        return Err(Error::invalid_path(id, "invalid trash id"));
    }
    Ok(())
}

pub fn restore_from_trash_in(id: &str, trash_root: &Path) -> Result<PathBuf> {
    validate_trash_id(id)?;
    let info_path = trash_root.join("info").join(format!("{id}.trashinfo"));
    // Stay under trash_root.
    if !info_path.starts_with(trash_root)
        || !trash_root.join("files").join(id).starts_with(trash_root)
    {
        return Err(Error::invalid_path(id, "trash id escapes trash root"));
    }
    let entry = parse_trashinfo(&info_path, trash_root)?;
    if entry.original_path.exists() || fs::symlink_metadata(&entry.original_path).is_ok() {
        return Err(Error::AlreadyExists {
            path: entry.original_path,
        });
    }
    let metadata = fs::symlink_metadata(&entry.trash_file)
        .map_err(|e| Error::io_path(&entry.trash_file, e))?;
    if let Some(parent) = entry.original_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| Error::io_path(parent, e))?;
    }
    let moved = fs::rename(&entry.trash_file, &entry.original_path)
        .or_else(|_| copy_and_remove(&entry.trash_file, &entry.original_path, metadata.is_dir()));
    moved?;
    let _ = fs::remove_file(&info_path);
    Ok(entry.original_path)
}

pub fn empty_trash_in(trash_root: &Path) -> Result<()> {
    for sub in ["files", "info"] {
        let dir = trash_root.join(sub);
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries {
            let Ok(entry) = entry else { continue };
            let path = entry.path();
            let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
            let result = if is_dir {
                fs::remove_dir_all(&path)
            } else {
                fs::remove_file(&path)
            };
            result.map_err(|e| Error::io_path(&path, e))?;
        }
    }
    Ok(())
}

/// Percent-encode a path for a `.trashinfo` file. Slashes and
/// unreserved characters are kept; every other byte becomes `%XX`.
pub fn percent_encode_path(path: &Path) -> String {
    let mut out = String::new();
    for &byte in path.to_string_lossy().as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Decode a percent-encoded path from a `.trashinfo` file.
pub fn percent_decode_path(encoded: &str) -> Result<PathBuf> {
    let bytes = encoded.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(Error::invalid_path(encoded, "truncated percent escape"));
            }
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3])
                .map_err(|_| Error::invalid_path(encoded, "invalid percent escape"))?;
            let value = u8::from_str_radix(hex, 16)
                .map_err(|_| Error::invalid_path(encoded, "invalid percent escape"))?;
            out.push(value);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Ok(PathBuf::from(String::from_utf8_lossy(&out).into_owned()))
}

fn absolute_path(path: &Path) -> Result<PathBuf> {
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    let cwd = std::env::current_dir().map_err(Error::io)?;
    Ok(cwd.join(path))
}

fn write_trashinfo(
    info_path: &Path,
    original_path: &Path,
    deleted_at: DateTime<Utc>,
) -> Result<()> {
    let date = deleted_at.format("%Y-%m-%dT%H:%M:%S").to_string();
    let content = format!(
        "[Trash Info]\nPath={}\nDeletionDate={}\n",
        percent_encode_path(original_path),
        date
    );
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(info_path)
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                Error::AlreadyExists {
                    path: info_path.to_path_buf(),
                }
            } else {
                Error::io_path(info_path, e)
            }
        })?;
    file.write_all(content.as_bytes())
        .map_err(|e| Error::io_path(info_path, e))?;
    Ok(())
}

fn parse_trashinfo(info_path: &Path, trash_root: &Path) -> Result<TrashEntry> {
    let content = fs::read_to_string(info_path).map_err(|e| Error::io_path(info_path, e))?;
    let mut fields: BTreeMap<String, String> = BTreeMap::new();
    for line in content.lines() {
        if let Some((key, value)) = line.split_once('=') {
            fields.insert(key.trim().to_string(), value.trim().to_string());
        }
    }
    let Some(encoded) = fields.get("Path") else {
        return Err(Error::invalid_path(info_path, "missing Path"));
    };
    let original_path = percent_decode_path(encoded)?;
    let deleted_at = fields
        .get("DeletionDate")
        .and_then(|s| NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S").ok())
        .map(|naive| DateTime::<Utc>::from_naive_utc_and_offset(naive, Utc));
    let Some(deleted_at) = deleted_at else {
        return Err(Error::invalid_path(
            info_path,
            "missing or invalid DeletionDate",
        ));
    };
    let id = info_path.file_stem().map_or_else(
        || "unknown".to_string(),
        |s| s.to_string_lossy().into_owned(),
    );
    let trash_file = trash_root.join("files").join(&id);
    Ok(TrashEntry {
        id,
        original_path,
        trash_file,
        info_path: info_path.to_path_buf(),
        deleted_at,
    })
}

fn copy_and_remove(src: &Path, dst: &Path, is_dir: bool) -> Result<()> {
    if fs::symlink_metadata(src).is_ok_and(|m| m.file_type().is_symlink()) {
        let target = fs::read_link(src).map_err(|e| Error::io_path(src, e))?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, dst).map_err(|e| Error::io_path(dst, e))?;
        #[cfg(not(unix))]
        {
            let _ = target;
            return Err(Error::io_path(
                dst,
                std::io::Error::other("symlink not supported"),
            ));
        }
        fs::remove_file(src).map_err(|e| Error::io_path(src, e))?;
        return Ok(());
    }
    if is_dir {
        copy_dir(src, dst)?;
        fs::remove_dir_all(src).map_err(|e| Error::io_path(src, e))?;
    } else {
        fs::copy(src, dst).map_err(|e| Error::io_path(src, e))?;
        fs::remove_file(src).map_err(|e| Error::io_path(src, e))?;
    }
    Ok(())
}

fn copy_dir(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst).map_err(|e| Error::io_path(dst, e))?;
    let entries = fs::read_dir(src).map_err(|e| Error::io_path(src, e))?;
    for entry in entries {
        let entry = entry.map_err(|e| Error::io_path(src, e))?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        let metadata = fs::symlink_metadata(&from).map_err(|e| Error::io_path(&from, e))?;
        if metadata.file_type().is_symlink() {
            let target = fs::read_link(&from).map_err(|e| Error::io_path(&from, e))?;
            #[cfg(unix)]
            std::os::unix::fs::symlink(&target, &to).map_err(|e| Error::io_path(&to, e))?;
            #[cfg(not(unix))]
            {
                let _ = target;
                return Err(Error::io_path(
                    &to,
                    std::io::Error::other("symlink not supported"),
                ));
            }
        } else if metadata.is_dir() {
            copy_dir(&from, &to)?;
        } else {
            fs::copy(&from, &to).map_err(|e| Error::io_path(&from, e))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir() -> Result<PathBuf> {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("rfiles-trash-test-{}-{n}", std::process::id()));
        fs::create_dir_all(&dir).map_err(|e| Error::io_path(&dir, e))?;
        Ok(dir)
    }

    fn cleanup(dir: &Path) {
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn percent_round_trip() {
        let path = Path::new("/home/user/my file #1.txt");
        match percent_decode_path(&percent_encode_path(path)) {
            Ok(decoded) => assert_eq!(decoded, path),
            Err(err) => panic!("decode failed: {err}"),
        }
        assert_eq!(percent_encode_path(Path::new("/a b")), "/a%20b");
    }

    #[test]
    fn move_and_restore_file() {
        match temp_dir() {
            Ok(dir) => {
                let root = dir.join("Trash");
                let src = dir.join("hello.txt");
                let _ = fs::write(&src, b"hi");
                match move_to_trash_in(&src, &root) {
                    Ok(entry) => {
                        assert!(!src.exists());
                        assert!(entry.trash_file.exists());
                        assert!(entry.info_path.exists());
                        match restore_from_trash_in(&entry.id, &root) {
                            Ok(restored) => {
                                assert_eq!(restored, src);
                                assert_eq!(fs::read(&src).map_or(0, |v| v.len()), 2);
                            }
                            Err(err) => panic!("restore failed: {err}"),
                        }
                    }
                    Err(err) => panic!("move failed: {err}"),
                }
                cleanup(&dir);
            }
            Err(_err) => (),
        }
    }

    #[test]
    fn list_and_empty() {
        match temp_dir() {
            Ok(dir) => {
                let root = dir.join("Trash");
                let src = dir.join("a.txt");
                let _ = fs::write(&src, b"a");
                match move_to_trash_in(&src, &root) {
                    Ok(_) => match list_trash_in(&root) {
                        Ok(entries) => {
                            assert_eq!(entries.len(), 1);
                            match empty_trash_in(&root) {
                                Ok(()) => assert_eq!(
                                    list_trash_in(&root).map(|v| v.len()).unwrap_or(usize::MAX),
                                    0
                                ),
                                Err(err) => panic!("empty failed: {err}"),
                            }
                        }
                        Err(err) => panic!("list failed: {err}"),
                    },
                    Err(err) => panic!("move failed: {err}"),
                }
                cleanup(&dir);
            }
            Err(_err) => (),
        }
    }

    #[test]
    fn trash_id_traversal_rejected() {
        let dir = Path::new("/tmp/rfiles-trash-test-root");
        for bad in [
            "",
            ".",
            "..",
            "../escape",
            "a/b",
            "a\\b",
            "a b",
            "a%2e%2e",
            "é",
        ] {
            assert!(
                restore_from_trash_in(bad, dir).is_err(),
                "id {bad:?} must be rejected"
            );
            assert!(validate_trash_id(bad).is_err());
        }
        assert!(validate_trash_id("hello.txt.2").is_ok());
        let _ = dir;
    }

    #[test]
    fn missing_source_errors() {
        match temp_dir() {
            Ok(dir) => {
                assert!(move_to_trash_in(&dir.join("nope"), &dir.join("Trash")).is_err());
                cleanup(&dir);
            }
            Err(_err) => (),
        }
    }
}
