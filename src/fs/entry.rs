use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use async_channel::Receiver;

use crate::Result;
use crate::fs::mime::detect_mime;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileKind {
    File,
    Dir,
    Symlink,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    pub path: PathBuf,
    pub name: String,
    pub kind: FileKind,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub is_hidden: bool,
    pub is_symlink: bool,
    pub symlink_target: Option<PathBuf>,
    pub mime_hint: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirListing {
    pub dir: PathBuf,
    pub entries: Vec<FileEntry>,
    pub skipped_count: usize,
}

fn is_hidden_name(name: &OsStr) -> bool {
    name.to_string_lossy().starts_with('.') && name != OsStr::new(".") && name != OsStr::new("..")
}

fn entry_from_path(path: PathBuf) -> Result<FileEntry> {
    let metadata =
        fs::symlink_metadata(&path).map_err(|source| crate::Error::io_path(&path, source))?;
    let is_symlink = metadata.file_type().is_symlink();
    let kind = if is_symlink {
        FileKind::Symlink
    } else if metadata.is_dir() {
        FileKind::Dir
    } else if metadata.is_file() {
        FileKind::File
    } else {
        FileKind::Other
    };
    let symlink_target = if is_symlink {
        fs::read_link(&path).ok()
    } else {
        None
    };
    let name = path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    let is_hidden = is_hidden_name(Path::new(&name).file_name().unwrap_or(OsStr::new("")));
    let mime_hint = detect_mime(&path, kind == FileKind::Dir).to_owned();
    Ok(FileEntry {
        path,
        name,
        kind,
        size: metadata.len(),
        modified: metadata.modified().ok(),
        is_hidden,
        is_symlink,
        symlink_target,
        mime_hint,
    })
}

pub fn read_dir_sync(dir: &Path, show_hidden: bool, cancel: &AtomicBool) -> Result<DirListing> {
    if cancel.load(Ordering::Relaxed) {
        return Err(crate::Error::Cancelled);
    }
    let read_dir = fs::read_dir(dir).map_err(|source| crate::Error::io_path(dir, source))?;
    let mut entries = Vec::new();
    let mut skipped_count = 0usize;
    for item in read_dir {
        if cancel.load(Ordering::Relaxed) {
            return Err(crate::Error::Cancelled);
        }
        let entry = match item {
            Ok(entry) => entry,
            Err(_) => {
                skipped_count += 1;
                continue;
            }
        };
        let path = entry.path();
        let name = entry.file_name();
        if !show_hidden && is_hidden_name(&name) {
            continue;
        }
        match entry_from_path(path) {
            Ok(file_entry) => entries.push(file_entry),
            Err(_) => skipped_count += 1,
        }
    }
    Ok(DirListing {
        dir: dir.to_path_buf(),
        entries,
        skipped_count,
    })
}

pub fn read_dir_async(
    dir: PathBuf,
    show_hidden: bool,
    cancel: Arc<AtomicBool>,
) -> Result<Receiver<Result<DirListing>>> {
    let (sender, receiver) = async_channel::bounded(1);
    let thread_dir = dir.clone();
    let builder = std::thread::Builder::new().name("rfiles-read-dir".to_owned());
    builder
        .spawn(move || {
            let result = read_dir_sync(&thread_dir, show_hidden, &cancel);
            let _ = sender.send_blocking(result);
        })
        .map_err(crate::Error::io)?;
    Ok(receiver)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn lists_visible_and_hidden() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("rfiles-entry-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        fs::write(dir.join("visible.txt"), b"hi").map_err(crate::Error::io)?;
        fs::write(dir.join(".hidden"), b"x").map_err(crate::Error::io)?;
        let flag = AtomicBool::new(false);
        let listing = read_dir_sync(&dir, false, &flag)?;
        assert_eq!(listing.entries.len(), 1);
        assert_eq!(listing.entries[0].kind, FileKind::File);
        assert_eq!(listing.entries[0].size, 2);
        let listing = read_dir_sync(&dir, true, &flag)?;
        assert_eq!(listing.entries.len(), 2);
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn cancelled_before_start() {
        let flag = AtomicBool::new(true);
        assert!(matches!(
            read_dir_sync(Path::new("/tmp"), false, &flag),
            Err(crate::Error::Cancelled)
        ));
    }

    #[test]
    fn async_delivers_listing() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("rfiles-entry-async-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        fs::write(dir.join("a.txt"), b"1").map_err(crate::Error::io)?;
        let receiver = read_dir_async(dir.clone(), false, Arc::new(AtomicBool::new(false)))?;
        let listing = receiver
            .recv_blocking()
            .map_err(|err| crate::Error::config(err.to_string()))??;
        assert_eq!(listing.entries.len(), 1);
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }
}
