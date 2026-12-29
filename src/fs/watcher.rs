use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime};

use async_channel::Receiver;

use crate::Result;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SnapshotKind {
    File,
    Dir,
    Symlink,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotItem {
    pub path: PathBuf,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub kind: SnapshotKind,
    pub symlink_target: Option<PathBuf>,
}

pub type Snapshot = Vec<SnapshotItem>;

fn snapshot(dir: &Path) -> std::io::Result<Snapshot> {
    let mut items: Snapshot = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        let kind = if meta.is_symlink() {
            SnapshotKind::Symlink
        } else if meta.is_dir() {
            SnapshotKind::Dir
        } else if meta.is_file() {
            SnapshotKind::File
        } else {
            SnapshotKind::Other
        };
        let symlink_target = if kind == SnapshotKind::Symlink {
            fs::read_link(&path).ok()
        } else {
            None
        };
        items.push(SnapshotItem {
            path,
            size: meta.len(),
            modified: meta.modified().ok(),
            kind,
            symlink_target,
        });
    }
    items.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(items)
}

type StopFlag = Arc<(Mutex<bool>, Condvar)>;

pub struct DirWatcher {
    dir: PathBuf,
    cancel: Arc<AtomicBool>,
    stop_flag: StopFlag,
    handle: Option<JoinHandle<()>>,
    rx: Receiver<()>,
}

impl DirWatcher {
    pub fn new(dir: PathBuf, interval: Duration) -> Result<Self> {
        let (sender, rx) = async_channel::bounded(16);
        let cancel = Arc::new(AtomicBool::new(false));
        let thread_cancel = Arc::clone(&cancel);
        let stop_flag: StopFlag = Arc::new((Mutex::new(false), Condvar::new()));
        let thread_stop = Arc::clone(&stop_flag);
        let watched_dir = dir.clone();
        let builder = std::thread::Builder::new().name("rfiles-dir-watcher".to_owned());
        let handle = builder
            .spawn(move || {
                // Initial snapshot on the worker thread, never on the
                // caller (UI) thread.
                let mut previous = match snapshot(&dir) {
                    Ok(items) => items,
                    Err(err) => {
                        log::warn!(
                            "dir watcher: initial snapshot of {} failed: {err}",
                            dir.display()
                        );
                        Vec::new()
                    }
                };
                loop {
                    let stopped = match thread_stop.0.lock() {
                        Ok(guard) => guard,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                    if thread_cancel.load(Ordering::Relaxed) || *stopped {
                        break;
                    }
                    let wait = thread_stop
                        .1
                        .wait_timeout(stopped, interval)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let should_stop = thread_cancel.load(Ordering::Relaxed) || *wait.0;
                    // Drop the stop-flag guard before touching the
                    // filesystem so snapshot() cannot block stop().
                    drop(wait);
                    if should_stop {
                        break;
                    }
                    // Preserve previous snapshot on transient errors.
                    match snapshot(&dir) {
                        Ok(current) if current != previous => {
                            previous = current;
                            let _ = sender.try_send(());
                        }
                        Ok(_) => {}
                        Err(err) => {
                            log::warn!("dir watcher: snapshot of {} failed: {err}", dir.display());
                        }
                    }
                }
            })
            .map_err(crate::Error::io)?;
        Ok(Self {
            dir: watched_dir,
            cancel,
            stop_flag,
            handle: Some(handle),
            rx,
        })
    }

    pub fn watched_dir(&self) -> &Path {
        &self.dir
    }

    pub fn refresh_rx(&self) -> &Receiver<()> {
        &self.rx
    }

    fn shutdown(&mut self) {
        // Non-blocking: signal the worker and detach its handle. Never
        // join() here; this runs on the UI thread via Drop/stop().
        self.cancel.store(true, Ordering::Relaxed);
        if let Ok(mut stopped) = self.stop_flag.0.lock() {
            *stopped = true;
        }
        self.stop_flag.1.notify_all();
        self.handle.take();
    }

    pub fn stop(mut self) {
        self.shutdown();
    }
}

impl Drop for DirWatcher {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn watcher_reports_change() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("rfiles-watch-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let watcher = DirWatcher::new(dir.clone(), Duration::from_millis(10))?;
        // Let the worker take its initial snapshot before mutating.
        std::thread::sleep(Duration::from_millis(100));
        fs::write(dir.join("new.txt"), b"hi").map_err(crate::Error::io)?;
        let result = recv_with_timeout(&watcher.rx, Duration::from_secs(2));
        assert!(result);
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn watcher_no_change_no_event() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("rfiles-watch-quiet-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let watcher = DirWatcher::new(dir.clone(), Duration::from_millis(10))?;
        assert!(!recv_with_timeout(&watcher.rx, Duration::from_millis(50)));
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn stop_returns_immediately_with_long_interval() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("rfiles-watch-stop-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let watcher = DirWatcher::new(dir.clone(), Duration::from_millis(750))?;
        let started = Instant::now();
        watcher.stop();
        assert!(started.elapsed() < Duration::from_millis(500));
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn snapshot_errors_on_missing_dir_and_includes_symlink() -> Result<()> {
        let missing =
            std::env::temp_dir().join(format!("rfiles-watch-missing-{}", std::process::id()));
        assert!(snapshot(&missing).is_err());
        let dir = std::env::temp_dir().join(format!("rfiles-watch-snap-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        fs::write(dir.join("real.txt"), b"hi").map_err(crate::Error::io)?;
        std::os::unix::fs::symlink(dir.join("real.txt"), dir.join("link.txt"))
            .map_err(crate::Error::io)?;
        let items = snapshot(&dir).map_err(crate::Error::io)?;
        let link = items
            .iter()
            .find(|item| item.path.file_name().is_some_and(|name| name == "link.txt"));
        let Some(link) = link else {
            return Err(crate::Error::config("link entry missing from snapshot"));
        };
        assert_eq!(link.kind, SnapshotKind::Symlink);
        assert_eq!(link.symlink_target, Some(dir.join("real.txt")));
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    fn recv_with_timeout(rx: &Receiver<()>, timeout: Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            match rx.try_recv() {
                Ok(()) => return true,
                Err(async_channel::TryRecvError::Closed) => return false,
                Err(async_channel::TryRecvError::Empty) => {
                    if std::time::Instant::now() >= deadline {
                        return false;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
    }
}
