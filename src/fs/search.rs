use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use async_channel::Receiver;

use crate::Result;
use crate::fs::entry::{FileEntry, FileKind, read_dir_sync};

const IGNORED_DIRS: &[&str] = &[".git", "target", "node_modules", ".hg", ".svn"];
const MAX_DEPTH: usize = 64;
const SEND_RETRY_INTERVAL: Duration = Duration::from_millis(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchQuery {
    pub root: PathBuf,
    pub pattern: String,
    pub include_hidden: bool,
    pub max_results: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    pub entry: FileEntry,
    pub relative_path: PathBuf,
}

pub struct SearchHandle {
    cancel: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    pub rx: Receiver<SearchHit>,
}

impl SearchHandle {
    pub fn start(query: SearchQuery) -> Result<Self> {
        let (sender, rx) = async_channel::bounded(64);
        let cancel = Arc::new(AtomicBool::new(false));
        let thread_cancel = Arc::clone(&cancel);
        let builder = std::thread::Builder::new().name("rfiles-search".to_owned());
        let handle = builder
            .spawn(move || run_search(query, sender, thread_cancel))
            .map_err(crate::Error::io)?;
        Ok(Self {
            cancel,
            handle: Some(handle),
            rx,
        })
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Drop for SearchHandle {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn matches_lower(pattern_lower: &str, name: &str) -> bool {
    pattern_lower.is_empty() || name.to_lowercase().contains(pattern_lower)
}

#[cfg(unix)]
fn dir_identity(dir: &std::path::Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(dir)
        .ok()
        .map(|meta| (meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn dir_identity(_dir: &std::path::Path) -> Option<(u64, u64)> {
    None
}

fn send_hit(
    sender: &async_channel::Sender<SearchHit>,
    hit: SearchHit,
    cancel: &AtomicBool,
) -> bool {
    loop {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        match sender.try_send(hit.clone()) {
            Ok(()) => return true,
            Err(async_channel::TrySendError::Full(_)) => {
                std::thread::sleep(SEND_RETRY_INTERVAL);
            }
            Err(async_channel::TrySendError::Closed(_)) => return false,
        }
    }
}

fn run_search(
    query: SearchQuery,
    sender: async_channel::Sender<SearchHit>,
    cancel: Arc<AtomicBool>,
) {
    let pattern_lower = query.pattern.to_lowercase();
    let mut visited: HashSet<(u64, u64)> = HashSet::new();
    let mut stack: Vec<(PathBuf, usize)> = vec![(query.root.clone(), 0)];
    let mut found = 0usize;
    while let Some((dir, depth)) = stack.pop() {
        if cancel.load(Ordering::Relaxed) || found >= query.max_results {
            return;
        }
        if depth > MAX_DEPTH {
            continue;
        }
        if let Some(identity) = dir_identity(&dir)
            && !visited.insert(identity)
        {
            continue;
        }
        let Ok(listing) = read_dir_sync(&dir, query.include_hidden, &cancel) else {
            continue;
        };
        for entry in listing.entries {
            if cancel.load(Ordering::Relaxed) || found >= query.max_results {
                return;
            }
            let is_dir = entry.kind == FileKind::Dir;
            if is_dir && IGNORED_DIRS.contains(&entry.name.as_str()) {
                continue;
            }
            if matches_lower(&pattern_lower, &entry.name) {
                let relative = entry
                    .path
                    .strip_prefix(&query.root)
                    .map_or_else(|_| entry.path.clone(), PathBuf::from);
                if !send_hit(
                    &sender,
                    SearchHit {
                        entry: entry.clone(),
                        relative_path: relative,
                    },
                    &cancel,
                ) {
                    return;
                }
                found += 1;
            }
            if is_dir && depth < MAX_DEPTH {
                stack.push((entry.path, depth + 1));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::Duration;

    #[test]
    fn finds_match_and_skips_ignored() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("rfiles-search-{}", std::process::id()));
        let _ = fs::create_dir_all(dir.join("target"));
        let _ = fs::create_dir_all(dir.join("sub"));
        fs::write(dir.join("target").join("needle.txt"), b"x").map_err(crate::Error::io)?;
        fs::write(dir.join("sub").join("needle.txt"), b"x").map_err(crate::Error::io)?;
        fs::write(dir.join("other.txt"), b"x").map_err(crate::Error::io)?;
        let handle = SearchHandle::start(SearchQuery {
            root: dir.clone(),
            pattern: "needle".to_owned(),
            include_hidden: false,
            max_results: 10,
        })?;
        let hit = async_io_recv_timeout(&handle.rx, Duration::from_secs(2))?;
        assert_eq!(hit.relative_path, PathBuf::from("sub").join("needle.txt"));
        handle.cancel();
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn max_results_limits() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("rfiles-search-max-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        for i in 0..3 {
            fs::write(dir.join(format!("match{i}.txt")), b"x").map_err(crate::Error::io)?;
        }
        let handle = SearchHandle::start(SearchQuery {
            root: dir.clone(),
            pattern: "match".to_owned(),
            include_hidden: false,
            max_results: 1,
        })?;
        assert!(async_io_recv_timeout(&handle.rx, Duration::from_secs(2)).is_ok());
        handle.cancel();
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    fn async_io_recv_timeout<T>(rx: &Receiver<T>, timeout: Duration) -> Result<T> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            match rx.try_recv() {
                Ok(value) => return Ok(value),
                Err(async_channel::TryRecvError::Closed) => {
                    return Err(crate::Error::config("search channel closed"));
                }
                Err(async_channel::TryRecvError::Empty) => {
                    if std::time::Instant::now() >= deadline {
                        return Err(crate::Error::config("search timed out"));
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
    }
}
