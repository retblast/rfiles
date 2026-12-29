//! Quick preview content loading and overlay rendering.
//!
//! Loading is synchronous in [`load_preview_sync`] so it can run on a
//! worker thread. [`spawn_preview_load`] pairs each result with a
//! generation counter; [`PreviewState::apply`] drops replies from older
//! generations.

use crate::ui::thumbs::{ThumbData, load_thumbnail_sync};
use gpui::{
    AnyElement, ClickEvent, IntoElement, ObjectFit, SharedString, StyledImage, Window, div, img,
    prelude::*, px,
};
use meniscus_core::theme::{BackdropRetention, Tokens};
use meniscus_ui::icons::{IconName, icon};
use meniscus_ui::theme::button::icon_button;
use meniscus_ui::theme::materials;
use meniscus_ui::theme::panel::frost_panel;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Maximum bytes read for a text preview.
pub const MAX_TEXT_BYTES: usize = 64 * 1024;
/// Maximum directory entries counted for a directory preview.
pub const MAX_DIRECTORY_ENTRIES: usize = 5_000;
/// Maximum dimension for an embedded image thumbnail.
pub const PREVIEW_THUMB_MAX_DIM: u32 = 256;

/// Loaded preview content for a single path.
pub enum PreviewContent {
    Loading,
    Image {
        width: u32,
        height: u32,
        size_bytes: u64,
        format_name: String,
        thumb: Option<ThumbData>,
    },
    Text {
        text: String,
        line_count: usize,
        truncated: bool,
        size_bytes: u64,
    },
    Directory {
        item_count: usize,
        dir_count: usize,
        total_bytes: u64,
        truncated: bool,
    },
    MediaMeta {
        mime: String,
        size_bytes: u64,
        note: String,
    },
    Error(String),
}

/// Mutable preview overlay state, owned by the UI layer.
pub struct PreviewState {
    pub open: bool,
    pub target_path: Option<PathBuf>,
    pub content: PreviewContent,
    /// Monotonic counter. Each new load bumps it; stale replies are dropped.
    pub generation: u64,
}

impl PreviewState {
    pub fn new() -> Self {
        Self {
            open: false,
            target_path: None,
            content: PreviewContent::Loading,
            generation: 0,
        }
    }

    /// Open the overlay for `path` and return the new generation.
    pub fn open(&mut self, path: impl Into<PathBuf>) -> u64 {
        self.open = true;
        self.target_path = Some(path.into());
        self.content = PreviewContent::Loading;
        self.generation = self.generation.saturating_add(1);
        self.generation
    }

    /// Close the overlay and drop pending replies.
    pub fn close(&mut self) {
        self.open = false;
        self.target_path = None;
        self.content = PreviewContent::Loading;
        self.generation = self.generation.saturating_add(1);
    }

    /// Apply a loaded reply only when it matches the current generation.
    pub fn apply(&mut self, generation: u64, content: PreviewContent) -> bool {
        if generation != self.generation || !self.open {
            return false;
        }
        self.content = content;
        true
    }
}

impl Default for PreviewState {
    fn default() -> Self {
        Self::new()
    }
}

/// Load preview content synchronously. Call off the UI thread.
pub fn load_preview_sync(path: &Path) -> PreviewContent {
    let Ok(metadata) = std::fs::metadata(path) else {
        return PreviewContent::Error(format!("Cannot read {}", path.display()));
    };
    if metadata.is_dir() {
        return load_directory_preview(path);
    }
    if !metadata.is_file() {
        return PreviewContent::MediaMeta {
            mime: "application/octet-stream".to_owned(),
            size_bytes: metadata.len(),
            note: "Special file; no preview available.".to_owned(),
        };
    }
    let size_bytes = metadata.len();
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if is_image_extension(&extension) {
        return load_image_preview(path, size_bytes);
    }
    if let Some(mime) = media_mime(&extension) {
        return PreviewContent::MediaMeta {
            mime: mime.to_owned(),
            size_bytes,
            note: "Media preview is metadata only.".to_owned(),
        };
    }
    load_text_preview(path, size_bytes)
}

fn load_image_preview(path: &Path, size_bytes: u64) -> PreviewContent {
    let Ok(reader) = image::ImageReader::open(path) else {
        return PreviewContent::Error(format!("Cannot open image {}", path.display()));
    };
    let Ok(decoded) = reader.decode() else {
        return PreviewContent::Error(format!("Cannot decode image {}", path.display()));
    };
    let format_name = image_format_name(path).to_owned();
    let thumb = load_thumbnail_sync(path, PREVIEW_THUMB_MAX_DIM).ok();
    PreviewContent::Image {
        width: decoded.width(),
        height: decoded.height(),
        size_bytes,
        format_name,
        thumb,
    }
}

fn load_text_preview(path: &Path, size_bytes: u64) -> PreviewContent {
    let Ok(mut file) = File::open(path) else {
        return PreviewContent::Error(format!("Cannot open {}", path.display()));
    };
    let mut buffer = vec![0_u8; MAX_TEXT_BYTES + 1];
    let Ok(read) = file.read(&mut buffer) else {
        return PreviewContent::Error(format!("Cannot read {}", path.display()));
    };
    let truncated = read > MAX_TEXT_BYTES;
    let buffer = &buffer[..read.min(MAX_TEXT_BYTES)];
    if buffer.iter().take(8 * 1024).any(|byte| *byte == 0) {
        return PreviewContent::MediaMeta {
            mime: "application/octet-stream".to_owned(),
            size_bytes,
            note: "Binary file; text preview unavailable.".to_owned(),
        };
    }
    let Ok(text) = std::str::from_utf8(buffer) else {
        return PreviewContent::MediaMeta {
            mime: "application/octet-stream".to_owned(),
            size_bytes,
            note: "Binary file; text preview unavailable.".to_owned(),
        };
    };
    PreviewContent::Text {
        line_count: text.lines().count(),
        text: text.to_owned(),
        truncated,
        size_bytes,
    }
}

fn load_directory_preview(path: &Path) -> PreviewContent {
    let Ok(entries) = std::fs::read_dir(path) else {
        return PreviewContent::Error(format!("Cannot open directory {}", path.display()));
    };
    let mut item_count = 0_usize;
    let mut dir_count = 0_usize;
    let mut total_bytes = 0_u64;
    let mut truncated = false;
    for entry in entries {
        if item_count >= MAX_DIRECTORY_ENTRIES {
            truncated = true;
            break;
        }
        let Ok(entry) = entry else { continue };
        item_count += 1;
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if metadata.is_dir() {
            dir_count += 1;
        } else {
            total_bytes = total_bytes.saturating_add(metadata.len());
        }
    }
    PreviewContent::Directory {
        item_count,
        dir_count,
        total_bytes,
        truncated,
    }
}

fn is_image_extension(extension: &str) -> bool {
    matches!(extension, "png" | "jpg" | "jpeg" | "gif" | "webp")
}

fn image_format_name(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "png" => "PNG",
        "jpg" | "jpeg" => "JPEG",
        "gif" => "GIF",
        "webp" => "WebP",
        _ => "Image",
    }
}

fn media_mime(extension: &str) -> Option<&'static str> {
    match extension {
        "pdf" => Some("application/pdf"),
        "mp3" => Some("audio/mpeg"),
        "wav" => Some("audio/wav"),
        "flac" => Some("audio/flac"),
        "ogg" => Some("audio/ogg"),
        "mp4" => Some("video/mp4"),
        "webm" => Some("video/webm"),
        "mkv" => Some("video/x-matroska"),
        "mov" => Some("video/quicktime"),
        _ => None,
    }
}

/// Backdrop retention for a preview. Animated or media previews bypass
/// the backdrop cache; static previews keep the retained backdrop.
pub fn preview_backdrop_retention(content: &PreviewContent) -> BackdropRetention {
    match content {
        PreviewContent::MediaMeta { .. } => BackdropRetention::Bypass,
        PreviewContent::Loading => BackdropRetention::Bypass,
        PreviewContent::Image { .. }
        | PreviewContent::Text { .. }
        | PreviewContent::Directory { .. }
        | PreviewContent::Error(_) => BackdropRetention::Retained,
    }
}

/// Load a preview on a named worker thread.
///
/// The returned receiver yields `(generation, content)` pairs. Callers
/// should pass the result to [`PreviewState::apply`].
pub fn spawn_preview_load(
    path: PathBuf,
    generation: u64,
) -> async_channel::Receiver<(u64, PreviewContent)> {
    let (sender, receiver) = async_channel::unbounded();
    let thread_sender = sender.clone();
    let spawned = std::thread::Builder::new()
        .name("rfiles-preview".to_owned())
        .spawn(move || {
            let content = load_preview_sync(&path);
            let _ = thread_sender.send_blocking((generation, content));
        });
    if spawned.is_err() {
        let _ = sender.send_blocking((
            generation,
            PreviewContent::Error("Preview worker failed to start.".to_owned()),
        ));
    }
    receiver
}

/// Render the preview overlay, or an empty element when closed.
pub fn render_preview_overlay(
    id: impl Into<SharedString>,
    state: &PreviewState,
    tokens: &Tokens,
    on_close: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    if !state.open {
        return div().into_any_element();
    }
    // Evaluate the backdrop retention policy for the current content on
    // every render so animated/media previews are flagged for cache
    // bypass. Element-level retention forwarding through GPUI is pending
    // upstream; the decision is logged here and `frost_panel` renders
    // the overlay regardless.
    let retention = preview_backdrop_retention(&state.content);
    log::debug!("preview backdrop retention: {retention:?}");
    let title = state
        .target_path
        .as_ref()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "Preview".to_owned());
    let ink = materials::frost_palette(tokens).1;
    let header = div()
        .flex()
        .items_center()
        .justify_between()
        .child(div().child(title))
        .child(icon_button(
            "preview-close",
            "Close preview",
            icon(IconName::X, ink),
            None,
            true,
            tokens,
            on_close,
        ));
    let body = preview_body(state);
    let content = div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .w(px(480.))
        .child(header)
        .child(body);
    frost_panel(id, 1.0, content, tokens).into_any_element()
}

fn preview_body(state: &PreviewState) -> AnyElement {
    let body: AnyElement = match &state.content {
        PreviewContent::Loading => div().child("Loading preview...").into_any_element(),
        PreviewContent::Image {
            width,
            height,
            size_bytes,
            format_name,
            thumb,
        } => {
            let dimensions = format!("{width} × {height} · {format_name} · {size_bytes} bytes");
            let image = thumb.as_ref().and_then(|thumb| thumb.to_render_image());
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(div().child(dimensions))
                .children(image.map(|render_image| {
                    img(render_image)
                        .max_w(px(432.))
                        .max_h(px(320.))
                        .object_fit(ObjectFit::Contain)
                        .into_any_element()
                }))
                .into_any_element()
        }
        PreviewContent::Text {
            text,
            line_count,
            truncated,
            size_bytes,
        } => {
            let summary = format!(
                "{line_count} lines · {size_bytes} bytes{}",
                if *truncated { " · truncated" } else { "" }
            );
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(div().child(summary))
                .child(div().child(text.clone()))
                .into_any_element()
        }
        PreviewContent::Directory {
            item_count,
            dir_count,
            total_bytes,
            truncated,
        } => {
            let summary = format!(
                "{item_count} items · {dir_count} directories · {total_bytes} bytes{}",
                if *truncated { " · truncated" } else { "" }
            );
            div().child(summary).into_any_element()
        }
        PreviewContent::MediaMeta {
            mime,
            size_bytes,
            note,
        } => div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(div().child(format!("{mime} · {size_bytes} bytes")))
            .child(div().child(note.clone()))
            .into_any_element(),
        PreviewContent::Error(message) => div().child(message.clone()).into_any_element(),
    };
    body
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generation_drops_stale_replies() {
        let mut state = PreviewState::new();
        let first = state.open("/tmp/first.txt");
        let second = state.open("/tmp/second.txt");
        assert!(!state.apply(first, PreviewContent::Loading));
        assert!(state.apply(second, PreviewContent::Loading));
        assert_eq!(state.generation, second);
    }

    #[test]
    fn closed_state_rejects_replies() {
        let mut state = PreviewState::new();
        let generation = state.open("/tmp/file.txt");
        state.close();
        assert!(!state.apply(generation, PreviewContent::Loading));
        assert!(!state.open);
    }

    #[test]
    fn media_and_loading_bypass_backdrop_cache() {
        let media = PreviewContent::MediaMeta {
            mime: "video/mp4".into(),
            size_bytes: 1,
            note: "x".into(),
        };
        assert_eq!(
            preview_backdrop_retention(&PreviewContent::Loading),
            BackdropRetention::Bypass
        );
        assert_eq!(
            preview_backdrop_retention(&media),
            BackdropRetention::Bypass
        );
        let text = PreviewContent::Text {
            text: String::new(),
            line_count: 0,
            truncated: false,
            size_bytes: 0,
        };
        assert_eq!(
            preview_backdrop_retention(&text),
            BackdropRetention::Retained
        );
        let error = PreviewContent::Error("nope".into());
        assert_eq!(
            preview_backdrop_retention(&error),
            BackdropRetention::Retained
        );
    }

    #[test]
    fn missing_path_is_error() {
        assert!(matches!(
            load_preview_sync(Path::new("/nonexistent-rfiles-preview.txt")),
            PreviewContent::Error(_)
        ));
    }

    #[test]
    fn text_preview_is_bounded_and_counts_lines() {
        let dir = std::env::temp_dir().join(format!("rfiles-preview-text-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("notes.txt");
        let _ = std::fs::write(&path, "one\ntwo\nthree\n");
        let ok = match load_preview_sync(&path) {
            PreviewContent::Text {
                line_count,
                truncated,
                size_bytes,
                ..
            } => line_count == 3 && !truncated && size_bytes == 14,
            _ => false,
        };
        let _ = std::fs::remove_dir_all(&dir);
        assert!(ok, "expected bounded text preview with 3 lines");
    }

    #[test]
    fn directory_preview_counts_entries() {
        let dir = std::env::temp_dir().join(format!("rfiles-preview-dir-{}", std::process::id()));
        let _ = std::fs::create_dir_all(dir.join("sub"));
        let _ = std::fs::write(dir.join("a.txt"), b"hi");
        let ok = match load_preview_sync(&dir) {
            PreviewContent::Directory {
                item_count,
                dir_count,
                total_bytes,
                truncated,
            } => item_count == 2 && dir_count == 1 && total_bytes == 2 && !truncated,
            _ => false,
        };
        let _ = std::fs::remove_dir_all(&dir);
        assert!(ok, "expected directory preview counts");
    }

    #[test]
    fn pdf_falls_back_to_media_metadata() {
        let dir = std::env::temp_dir().join(format!("rfiles-preview-pdf-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("doc.pdf");
        let _ = std::fs::write(&path, b"%PDF-1.4");
        let ok = match load_preview_sync(&path) {
            PreviewContent::MediaMeta {
                mime, size_bytes, ..
            } => mime == "application/pdf" && size_bytes == 8,
            _ => false,
        };
        let _ = std::fs::remove_dir_all(&dir);
        assert!(ok, "expected media metadata for pdf");
    }

    #[test]
    fn spawn_returns_generation_and_content() {
        let receiver = spawn_preview_load(PathBuf::from("/nonexistent-rfiles-preview.txt"), 7);
        let ok = match receiver.recv_blocking() {
            Ok((generation, content)) => {
                generation == 7 && matches!(content, PreviewContent::Error(_))
            }
            Err(_) => false,
        };
        assert!(ok, "expected preview reply for generation 7");
    }
}
