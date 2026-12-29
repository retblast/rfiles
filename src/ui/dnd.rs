//! Drag-and-drop payloads, `text/uri-list` encoding, and drop-target visuals.

use std::path::{Path, PathBuf};

use gpui::{AnyElement, IntoElement, Rgba};

use meniscus_ui::dnd::{
    DragGhostSpec, DropTargetState, drag_ghost_card, drop_target_background,
    drop_target_border_color,
};
use meniscus_ui::theme::Tokens;

/// Payload carried by an in-flight file drag.
///
/// `is_move` distinguishes a move drag from a copy drag. The drag ghost
/// renders with `SurfaceRegion::bypass_backdrop_cache()` at the call site
/// because it moves continuously; see [`render_drag_ghost`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DragPayload {
    pub paths: Vec<PathBuf>,
    pub is_move: bool,
}

impl DragPayload {
    pub fn new(paths: Vec<PathBuf>, is_move: bool) -> Self {
        Self { paths, is_move }
    }
}

fn is_unreserved(byte: u8) -> bool {
    matches!(byte, b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/')
}

fn percent_encode(bytes: &[u8]) -> String {
    let mut out = String::new();
    for &byte in bytes {
        if is_unreserved(byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn absolutize(path: &Path) -> PathBuf {
    if path.is_absolute() {
        return path.to_path_buf();
    }
    match std::env::current_dir() {
        Ok(cwd) => cwd.join(path),
        Err(_) => PathBuf::from("/").join(path),
    }
}

/// Encode paths as an RFC 2483 `text/uri-list` payload.
///
/// Each path becomes a `file://` URI with percent-encoded spaces,
/// Unicode, `#`, `%`, `?`, and other non-unreserved bytes. URIs are
/// joined with CRLF and the payload ends with a trailing CRLF.
pub fn encode_file_uri_list(paths: &[PathBuf]) -> String {
    let mut out = String::new();
    for path in paths {
        out.push_str("file://");
        out.push_str(&percent_encode(
            absolutize(path).as_os_str().as_encoded_bytes(),
        ));
        out.push_str("\r\n");
    }
    out
}

fn percent_decode(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3])
                .ok()
                .and_then(|text| u8::from_str_radix(text, 16).ok());
            if let Some(byte) = hex {
                out.push(byte);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    out
}

fn parse_file_uri(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    // Drop an authority component (`file://host/path`); keep only the path.
    let path_part = match rest.strip_prefix('/') {
        Some(path) => path,
        None => rest.rsplit_once('/').map_or("", |(_, path)| path),
    };
    let decoded = percent_decode(path_part);
    Some(PathBuf::from(format!(
        "/{}",
        String::from_utf8_lossy(&decoded)
    )))
}

/// Parse an RFC 2483 `text/uri-list` payload.
///
/// Lines may end with CRLF or LF. Blank lines and `#` comment lines are
/// skipped. Only `file:` URIs are returned; other schemes are ignored.
/// Percent-escapes are decoded as UTF-8 (lossy on invalid sequences).
pub fn parse_file_uri_list(raw: &str) -> Vec<PathBuf> {
    raw.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(parse_file_uri)
        .collect()
}

/// Return `(border, background)` colors for a drop target in `state`.
pub fn drop_target_visuals(state: DropTargetState, tokens: &Tokens) -> (Rgba, Rgba) {
    (
        drop_target_border_color(state, tokens),
        drop_target_background(state, tokens),
    )
}

/// Render the drag ghost for `payload`.
///
/// The caller must mark the ghost's surface with
/// `SurfaceRegion::bypass_backdrop_cache()`: the ghost follows the pointer
/// continuously, so retaining a cached backdrop for it would smear.
pub fn render_drag_ghost(payload: &DragPayload, tokens: &Tokens) -> AnyElement {
    let label = payload
        .paths
        .first()
        .and_then(|p| p.file_name())
        .map_or_else(
            || "Files".to_owned(),
            |name| name.to_string_lossy().into_owned(),
        );
    drag_ghost_card(DragGhostSpec::new(label).count(payload.paths.len()), tokens).into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_spaces_unicode_and_reserved_chars() {
        let paths = vec![
            PathBuf::from("/tmp/my file.txt"),
            PathBuf::from("/tmp/café #1?.txt"),
            PathBuf::from("/tmp/100%.txt"),
        ];
        let encoded = encode_file_uri_list(&paths);
        assert_eq!(
            encoded,
            "file:///tmp/my%20file.txt\r\nfile:///tmp/caf%C3%A9%20%231%3F.txt\r\nfile:///tmp/100%25.txt\r\n"
        );
    }

    #[test]
    fn round_trips_encoded_paths() {
        let paths = vec![
            PathBuf::from("/tmp/my file.txt"),
            PathBuf::from("/tmp/café #1?.txt"),
            PathBuf::from("/tmp/100%.txt"),
        ];
        assert_eq!(parse_file_uri_list(&encode_file_uri_list(&paths)), paths);
    }

    #[test]
    fn parses_lf_comments_and_blank_lines() {
        let raw = "# comment\r\n\r\nfile:///tmp/a%20b.txt\nfile:///tmp/c.txt\r\n";
        assert_eq!(
            parse_file_uri_list(raw),
            vec![PathBuf::from("/tmp/a b.txt"), PathBuf::from("/tmp/c.txt")]
        );
    }

    #[test]
    fn ignores_non_file_uris_and_empty_input() {
        assert!(parse_file_uri_list("").is_empty());
        assert_eq!(
            parse_file_uri_list("https://example.com/x\nfile:///tmp/ok.txt\n"),
            vec![PathBuf::from("/tmp/ok.txt")]
        );
    }

    #[test]
    fn decodes_trailing_percent_escapes() {
        // The guard `index + 2 < bytes.len()` requires index + 3 <= len,
        // so an escape ending exactly at the last byte still decodes.
        assert_eq!(
            parse_file_uri_list("file:///tmp/%41%42"),
            vec![PathBuf::from("/tmp/AB")]
        );
        assert_eq!(
            parse_file_uri_list("file:///tmp/100%25"),
            vec![PathBuf::from("/tmp/100%")]
        );
        // Incomplete or non-hex escapes stay literal.
        assert_eq!(
            parse_file_uri_list("file:///tmp/a%4"),
            vec![PathBuf::from("/tmp/a%4")]
        );
        assert_eq!(
            parse_file_uri_list("file:///tmp/a%4G"),
            vec![PathBuf::from("/tmp/a%4G")]
        );
    }

    #[test]
    fn drag_payload_new_preserves_fields() {
        let payload = DragPayload::new(vec![PathBuf::from("/tmp/a.txt")], true);
        assert_eq!(payload.paths, vec![PathBuf::from("/tmp/a.txt")]);
        assert!(payload.is_move);
    }
}
