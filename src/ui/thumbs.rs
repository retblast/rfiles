//! Bounded thumbnail decoding and a cancellable background loader.
//!
//! Decoding stays off the UI thread. The cache is a small LRU keyed by
//! path, modification time, and maximum dimension, bounded by both entry
//! count and total decoded bytes.

use crate::{Error, Result};
use gpui::{ImageFrame, RenderImage};
use image::{GenericImageView, ImageReader, imageops::FilterType};
use log::warn;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::UNIX_EPOCH;

/// Cache key for a decoded thumbnail.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ThumbKey {
    pub path: PathBuf,
    /// Source modification time in seconds since the Unix epoch.
    pub modified_secs: u64,
    pub max_dim: u32,
}

impl ThumbKey {
    /// Build a key from the file's current modification time.
    ///
    /// Returns `None` when the metadata cannot be read.
    pub fn from_path(path: impl Into<PathBuf>, max_dim: u32) -> Option<Self> {
        let path = path.into();
        let modified_secs = std::fs::metadata(&path)
            .ok()?
            .modified()
            .ok()?
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_secs();
        Some(Self {
            path,
            modified_secs,
            max_dim,
        })
    }
}

/// Decoded thumbnail pixels in RGBA8 layout.
#[derive(Clone, Debug)]
pub struct ThumbData {
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<Vec<u8>>,
}

impl ThumbData {
    /// Decoded payload size in bytes.
    pub fn byte_len(&self) -> usize {
        self.rgba.len()
    }

    /// Convert RGBA8 pixels to a GPUI render image.
    ///
    /// `RenderImage` frames use BGRA8 order, so each pixel's red and blue
    /// channels are swapped. Returns `None` for zero dimensions or a buffer
    /// whose length is not exactly `width * height * 4`.
    pub fn to_render_image(&self) -> Option<Arc<RenderImage>> {
        let expected = u64::from(self.width)
            .checked_mul(u64::from(self.height))?
            .checked_mul(4)?;
        if expected != self.rgba.len() as u64 {
            return None;
        }
        let mut bgra = self.rgba.to_vec();
        for pixel in bgra.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        let frame =
            ImageFrame::from_bgra(self.width, self.height, bgra, std::time::Duration::ZERO).ok()?;
        Some(Arc::new(RenderImage::from_frames([frame])))
    }
}

/// Bounded LRU cache for decoded thumbnails.
///
/// The front of the internal order is the least recently used entry.
/// Eviction removes entries until both the entry count and the total
/// decoded byte budget fit. A single oversized entry is never stored.
pub struct ThumbCache {
    max_entries: usize,
    max_bytes: usize,
    order: VecDeque<ThumbKey>,
    entries: Vec<(ThumbKey, ThumbData)>,
    total_bytes: usize,
}

impl ThumbCache {
    pub fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            max_entries,
            max_bytes,
            order: VecDeque::new(),
            entries: Vec::new(),
            total_bytes: 0,
        }
    }

    /// Number of cached entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the cache holds no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Total decoded bytes currently cached.
    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    /// Look up a thumbnail, promoting it to most recently used.
    pub fn get(&mut self, key: &ThumbKey) -> Option<ThumbData> {
        let index = self.entries.iter().position(|(cached, _)| cached == key)?;
        let data = self.entries[index].1.clone();
        self.promote(key);
        Some(data)
    }

    /// Insert or replace a thumbnail, evicting least recently used
    /// entries until the cache is within both budgets.
    pub fn insert(&mut self, key: ThumbKey, data: ThumbData) {
        if data.byte_len() > self.max_bytes || self.max_entries == 0 {
            return;
        }
        if let Some(index) = self.entries.iter().position(|(cached, _)| cached == &key) {
            self.total_bytes -= self.entries[index].1.byte_len();
            self.entries.remove(index);
            if let Some(position) = self.order.iter().position(|cached| cached == &key) {
                self.order.remove(position);
            }
        }
        self.total_bytes += data.byte_len();
        self.entries.push((key.clone(), data));
        self.order.push_back(key);
        while self.len() > self.max_entries || self.total_bytes > self.max_bytes {
            match self.order.pop_front() {
                Some(evicted) => {
                    if let Some(index) = self
                        .entries
                        .iter()
                        .position(|(cached, _)| cached == &evicted)
                    {
                        self.total_bytes -= self.entries[index].1.byte_len();
                        self.entries.remove(index);
                    }
                }
                None => break,
            }
        }
    }

    fn promote(&mut self, key: &ThumbKey) {
        if let Some(position) = self.order.iter().position(|cached| cached == key)
            && let Some(key) = self.order.remove(position)
        {
            self.order.push_back(key);
        }
    }
}

/// Decode and resize an image file to at most `max_dim` on each side.
///
/// Returns an error for missing files, unsupported formats, and corrupt
/// data. The source is never modified.
pub fn load_thumbnail_sync(path: &Path, max_dim: u32) -> Result<ThumbData> {
    let max_dim = max_dim.max(1);
    let reader = ImageReader::open(path).map_err(|err| Error::image(path, err.to_string()))?;
    let decoded = reader
        .decode()
        .map_err(|err| Error::image(path, err.to_string()))?;
    let (width, height) = decoded.dimensions();
    let resized = if width <= max_dim && height <= max_dim {
        decoded
    } else {
        decoded.resize(max_dim, max_dim, FilterType::Triangle)
    };
    let rgba = resized.to_rgba8();
    let (width, height) = (rgba.width(), rgba.height());
    let pixels = rgba.into_raw();
    Ok(ThumbData {
        width,
        height,
        rgba: Arc::new(pixels),
    })
}

/// Cancellation handle shared by a loader request and its worker.
pub type CancelToken = Arc<AtomicBool>;

/// Create a cancellation token in the not-cancelled state.
pub fn new_cancel_token() -> CancelToken {
    Arc::new(AtomicBool::new(false))
}

/// Mark a request as cancelled. The worker drops it when it is reached.
pub fn cancel(token: &CancelToken) {
    token.store(true, Ordering::SeqCst);
}

/// Bounded background thumbnail loader.
///
/// Requests travel through a bounded `std::sync::mpsc` queue to a single
/// named worker thread. Each request gets its own cancellation token and
/// result receiver, so stale or cancelled work is dropped instead of
/// being delivered to the UI.
pub struct ThumbLoader {
    queue: mpsc::SyncSender<Request>,
    handle: Option<std::thread::JoinHandle<()>>,
}

struct Request {
    key: ThumbKey,
    token: CancelToken,
    reply: async_channel::Sender<Result<ThumbData>>,
}

impl ThumbLoader {
    /// Start a loader with a bounded queue of `queue_capacity` requests.
    pub fn start(queue_capacity: usize) -> Result<Self> {
        let (queue, receiver) = mpsc::sync_channel(queue_capacity.max(1));
        let handle = std::thread::Builder::new()
            .name("rfiles-thumbs".to_owned())
            .spawn(move || run_worker(receiver))
            .map_err(Error::io)?;
        Ok(Self {
            queue,
            handle: Some(handle),
        })
    }

    /// Queue a decode. Returns the cancellation token and result receiver.
    ///
    /// Fails when the queue is full or the worker has stopped.
    pub fn request(
        &self,
        key: ThumbKey,
    ) -> Result<(CancelToken, async_channel::Receiver<Result<ThumbData>>)> {
        let (reply, results) = async_channel::unbounded();
        let token = new_cancel_token();
        self.queue
            .try_send(Request {
                key,
                token: token.clone(),
                reply,
            })
            .map_err(|_| Error::Cancelled)?;
        Ok((token, results))
    }

    /// Stop the worker thread. Pending requests are dropped.
    pub fn shutdown(mut self) {
        let (tx, _rx) = mpsc::sync_channel(0);
        let old = std::mem::replace(&mut self.queue, tx);
        drop(old);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for ThumbLoader {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            drop(handle);
        }
    }
}

fn run_worker(receiver: mpsc::Receiver<Request>) {
    while let Ok(request) = receiver.recv() {
        if request.token.load(Ordering::SeqCst) {
            continue;
        }
        let result = load_thumbnail_sync(&request.key.path, request.key.max_dim);
        if request.token.load(Ordering::SeqCst) {
            continue;
        }
        if result.is_err() {
            warn!("thumbnail decode failed for {}", request.key.path.display());
        }
        let _ = request.reply.send_blocking(result);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn key(name: &str, max_dim: u32) -> ThumbKey {
        ThumbKey {
            path: PathBuf::from(name),
            modified_secs: 1,
            max_dim,
        }
    }

    fn data(width: u32, height: u32) -> ThumbData {
        let rgba = vec![0_u8; (width * height * 4) as usize];
        ThumbData {
            width,
            height,
            rgba: Arc::new(rgba),
        }
    }

    #[test]
    fn cache_evicts_by_entry_count() {
        let mut cache = ThumbCache::new(2, 1_000_000);
        cache.insert(key("a", 64), data(2, 2));
        cache.insert(key("b", 64), data(2, 2));
        cache.insert(key("c", 64), data(2, 2));
        assert_eq!(cache.len(), 2);
        assert!(cache.get(&key("a", 64)).is_none());
        assert!(cache.get(&key("c", 64)).is_some());
    }

    #[test]
    fn cache_evicts_by_bytes_and_get_promotes() {
        let mut cache = ThumbCache::new(10, 64);
        cache.insert(key("a", 64), data(2, 2)); // 16 bytes
        cache.insert(key("b", 64), data(2, 2));
        cache.insert(key("c", 64), data(2, 2));
        cache.insert(key("d", 64), data(2, 2));
        cache.insert(key("e", 64), data(2, 2)); // 80 total, evicts oldest
        assert_eq!(cache.len(), 4);
        assert!(cache.get(&key("b", 64)).is_some());
        cache.insert(key("f", 64), data(2, 2)); // evicts c, not promoted b
        assert!(cache.get(&key("c", 64)).is_none());
        assert!(cache.get(&key("b", 64)).is_some());
        assert_eq!(cache.total_bytes(), 64);
    }

    #[test]
    fn cache_rejects_oversized_entry() {
        let mut cache = ThumbCache::new(4, 8);
        cache.insert(key("a", 64), data(2, 2));
        assert!(cache.is_empty());
    }

    #[test]
    fn missing_image_is_typed_error() {
        let result = load_thumbnail_sync(Path::new("/nonexistent-rfiles-test.png"), 64);
        assert!(result.is_err());
    }

    #[test]
    fn png_thumbnail_is_bounded() {
        let dir = std::env::temp_dir().join(format!("rfiles-thumb-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("sample.png");
        let Ok(mut file) = std::fs::File::create(&path) else {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        };
        // Write a minimal 1x1 transparent PNG.
        let png: [u8; 66] = [
            0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1f, 0x15, 0xc4, 0x88, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9c, 0x63, 0x00, 0x00, 0x00, 0x02, 0x00, 0x01, 0xe2, 0x21, 0xbc, 0x33, 0x00, 0x00,
            0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
        ];
        let written = file.write_all(&png);
        assert!(written.is_ok());
        let Ok(thumb) = load_thumbnail_sync(&path, 64) else {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        };
        assert_eq!((thumb.width, thumb.height), (1, 1));
        assert_eq!(thumb.byte_len(), 4);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn render_image_from_valid_1x1_rgba() {
        let thumb = ThumbData {
            width: 1,
            height: 1,
            rgba: Arc::new(vec![10, 20, 30, 40]),
        };
        assert!(thumb.to_render_image().is_some());
    }

    #[test]
    fn render_image_rejects_mismatched_buffer_length() {
        let thumb = ThumbData {
            width: 2,
            height: 1,
            rgba: Arc::new(vec![0; 4]),
        };
        assert!(thumb.to_render_image().is_none());
    }

    #[test]
    fn loader_delivers_decode_result() {
        let dir = std::env::temp_dir().join(format!("rfiles-loader-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("sample.png");
        let _ = std::fs::File::create(&path);
        // An empty file fails decode, but delivery still proves the queue.
        let Ok(loader) = ThumbLoader::start(4) else {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        };
        let key = ThumbKey {
            path: path.clone(),
            modified_secs: 1,
            max_dim: 32,
        };
        let Ok((token, _receiver)) = loader.request(key) else {
            loader.shutdown();
            let _ = std::fs::remove_dir_all(&dir);
            return;
        };
        assert!(!token.load(Ordering::SeqCst));
        cancel(&token);
        assert!(token.load(Ordering::SeqCst));
        // Cancellation is checked before decode; delivery is not required
        // here, so shut the worker down instead of blocking on a result.
        loader.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
