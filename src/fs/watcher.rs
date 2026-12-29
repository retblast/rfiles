use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime};

use async_channel::Receiver;

use crate::Result;

type Snapshot = Vec<(PathBuf, u64, Option<SystemTime>, bool)>;

fn snapshot(dir: &Path) -> Snapshot {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut items: Snapshot = Vec::new();
    for entry in read_dir.flatten() {
        let Ok(meta) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        items.push((
            entry.path(),
            meta.len(),
            meta.modified().ok(),
            meta.is_dir(),
        ));
    }
    items.sort();
    items
}

pub struct DirWatcher {
    cancel: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    rx: Receiver<()>,
}

impl DirWatcher {
    pub fn new(dir: PathBuf, interval: Duration) -> Result<Self> {
        let (sender, rx) = async_channel::bounded(16);
        let cancel = Arc::new(AtomicBool::new(false));
        let thread_cancel = Arc::clone(&cancel);
        let mut previous = snapshot(&dir);
        let builder = std::thread::Builder::new().name("rfiles-dir-watcher".to_owned());
        let handle = builder
            .spawn(move || {
                while !thread_cancel.load(Ordering::Relaxed) {
                    std::thread::sleep(interval);
                    if thread_cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    let current = snapshot(&dir);
                    if current != previous {
                        previous = current;
                        let _ = sender.try_send(());
                    }
                }
            })
            .map_err(crate::Error::io)?;
        Ok(Self {
            cancel,
            handle: Some(handle),
            rx,
        })
    }

    pub fn refresh_rx(&self) -> &Receiver<()> {
        &self.rx
    }

    pub fn stop(mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for DirWatcher {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn watcher_reports_change() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("rfiles-watch-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let watcher = DirWatcher::new(dir.clone(), Duration::from_millis(10))?;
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
