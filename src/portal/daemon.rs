//! `org.freedesktop.impl.portal.FileChooser` D-Bus skeleton.
//!
//! Methods parse portal options into a [`PickerSpec`], spawn the current
//! executable with `--picker`, read `file://` URI lines from its stdout,
//! and reply with the portal `(response, result)` pair: `0` with `uris`
//! (plus `current_filter` when set) on success, `1` with an empty map on
//! cancellation or any failure.

use super::filter::parse_portal_filters;
use super::spec::{PickerMode, PickerSelection, PickerSpec};
use crate::{Error, Result};
use std::collections::HashMap;
use std::process::Command;
use zbus::{
    connection::Builder,
    zvariant::{OwnedValue, Value},
};

const INTERFACE: &str = "org.freedesktop.impl.portal.FileChooser";
const BUS_NAME: &str = "org.freedesktop.impl.portal.desktop.rfiles";
const OBJECT_PATH: &str = "/org/freedesktop/impl/portal/desktop/rfiles";

fn option_string(options: &HashMap<String, OwnedValue>, key: &str) -> Option<String> {
    match options.get(key).map(|v| &**v) {
        Some(Value::Str(s)) => Some(s.as_str().to_owned()),
        _ => None,
    }
}

fn option_bool(options: &HashMap<String, OwnedValue>, key: &str) -> Option<bool> {
    match options.get(key).map(|v| &**v) {
        Some(Value::Bool(b)) => Some(*b),
        _ => None,
    }
}

type RawPortalFilter = (String, Vec<(u32, String)>);

fn option_filters(options: &HashMap<String, OwnedValue>) -> Option<Vec<RawPortalFilter>> {
    let Value::Array(items) = options.get("filters").map(|v| &**v)? else {
        return None;
    };
    let mut filters = Vec::new();
    for item in items.iter() {
        let Value::Structure(structure) = item else {
            continue;
        };
        let [Value::Str(name), Value::Array(patterns)] = structure.fields() else {
            continue;
        };
        let mut parsed = Vec::new();
        for pattern in patterns.iter() {
            let Value::Structure(pstruct) = pattern else {
                continue;
            };
            let [Value::U32(kind), Value::Str(value)] = pstruct.fields() else {
                continue;
            };
            parsed.push((*kind, value.as_str().to_owned()));
        }
        filters.push((name.as_str().to_owned(), parsed));
    }
    Some(filters)
}

fn decode_file_uri(uri: &str) -> std::path::PathBuf {
    let rest = uri.strip_prefix("file://").unwrap_or(uri);
    let rest = if let Some(path) = rest.strip_prefix("localhost/") {
        // `file://localhost/path` -> `/path`.
        format!("/{path}")
    } else if let Some(path) = rest.strip_prefix("localhost") {
        path.to_owned()
    } else {
        rest.to_owned()
    };
    std::path::PathBuf::from(percent_decode(&rest))
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            out.push((hi * 16 + lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Build a `PickerSpec` for `mode` from portal `options`. Unrecognised or
/// mistyped options keep the defaults; unparsable filters fall back to
/// the all-files filter.
fn spec_from_options(mode: PickerMode, options: &HashMap<String, OwnedValue>) -> PickerSpec {
    let mut spec = PickerSpec {
        mode,
        ..PickerSpec::default()
    };
    if let Some(title) = option_string(options, "title") {
        spec.title = title;
    }
    spec.accept_label = option_string(options, "accept_label");
    if let Some(folder) = option_string(options, "current_folder") {
        spec.initial_dir = Some(if folder.starts_with("file://") {
            decode_file_uri(&folder)
        } else {
            folder.into()
        });
    }
    spec.current_name = option_string(options, "current_name");
    if let Some(filters) = option_filters(options)
        && let Ok(parsed) = parse_portal_filters(&filters)
    {
        spec.filters = parsed;
    }
    spec.directory_only = option_bool(options, "directory").unwrap_or_else(|| mode.is_directory());
    spec.multiple = option_bool(options, "multiple").unwrap_or_else(|| mode.is_multiple());
    spec
}

/// Build the portal `(response, result)` pair for a picker outcome.
/// `None` or an empty selection is cancellation: `(1, {})`. A selection
/// yields `(0, {"uris": [...], "current_filter": n?})`.
pub fn build_portal_response(
    outcome: Option<PickerSelection>,
) -> (u32, HashMap<String, OwnedValue>) {
    let Some(selection) = outcome else {
        return (1, HashMap::new());
    };
    if selection.paths.is_empty() {
        return (1, HashMap::new());
    }
    let uris: Vec<String> = selection
        .paths
        .iter()
        .map(|path| format!("file://{}", percent_encode_path(path)))
        .collect();
    let mut result = HashMap::new();
    let Ok(value) = OwnedValue::try_from(Value::from(uris)) else {
        log::error!("failed to convert picker uris to OwnedValue");
        return (1, HashMap::new());
    };
    result.insert("uris".to_owned(), value);
    if let Some(filter) = selection.current_filter {
        result.insert("current_filter".to_owned(), OwnedValue::from(filter as u32));
    }
    (0, result)
}

/// Spawn the picker on a named thread and await its URI lines via a
/// bounded channel, so the async D-Bus handler does not block the executor.
/// Any spawn, non-zero exit, or empty output is treated as cancellation.
async fn run_picker(spec: &PickerSpec) -> Option<PickerSelection> {
    let args = spec.to_cli_args();
    let (sender, receiver) = async_channel::bounded(1);
    let handle = std::thread::Builder::new()
        .name("rfiles-picker".to_owned())
        .spawn(move || {
            let exe = match std::env::current_exe() {
                Ok(exe) => exe,
                Err(err) => {
                    log::error!("failed to resolve current executable: {err}");
                    return;
                }
            };
            let joined = match Command::new(exe).args(&args).output() {
                Ok(output) => output,
                Err(err) => {
                    log::error!("failed to spawn picker subprocess: {err}");
                    return;
                }
            };
            if !joined.status.success() {
                log::error!(
                    "picker subprocess exited with status {}: {}",
                    joined.status,
                    String::from_utf8_lossy(&joined.stderr)
                );
                return;
            }
            let stdout = String::from_utf8_lossy(&joined.stdout);
            let selection = PickerSelection::parse_uri_lines(&stdout);
            if selection.paths.is_empty() {
                return;
            }
            let _ = sender.send_blocking(selection);
        });
    if let Err(err) = handle {
        log::error!("failed to spawn picker thread: {err}");
        return None;
    }
    receiver.recv().await.ok()
}

fn percent_encode_path(path: &std::path::Path) -> String {
    #[cfg(unix)]
    let bytes: &[u8] = std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str());
    #[cfg(not(unix))]
    let bytes: &[u8] = path.to_string_lossy().as_bytes();
    let mut out = String::new();
    for &b in bytes {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[zbus::interface(name = "org.freedesktop.impl.portal.FileChooser")]
impl FileChooserPortal {
    async fn open_file(
        &self,
        _handle_token: String,
        options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let spec = spec_from_options(PickerMode::OpenFile, &options);
        build_portal_response(run_picker(&spec).await)
    }

    async fn open_files(
        &self,
        _handle_token: String,
        options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let spec = spec_from_options(PickerMode::OpenFiles, &options);
        build_portal_response(run_picker(&spec).await)
    }

    async fn save_file(
        &self,
        _handle_token: String,
        options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let spec = spec_from_options(PickerMode::SaveFile, &options);
        build_portal_response(run_picker(&spec).await)
    }

    async fn save_files(
        &self,
        _handle_token: String,
        options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let spec = spec_from_options(PickerMode::SaveFiles, &options);
        build_portal_response(run_picker(&spec).await)
    }

    async fn select_folder(
        &self,
        _handle_token: String,
        options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let spec = spec_from_options(PickerMode::SelectFolder, &options);
        build_portal_response(run_picker(&spec).await)
    }

    async fn select_folders(
        &self,
        _handle_token: String,
        options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let spec = spec_from_options(PickerMode::SelectFolders, &options);
        build_portal_response(run_picker(&spec).await)
    }
}

struct FileChooserPortal;

async fn run_async() -> Result<()> {
    if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none() {
        return Err(Error::portal(
            "DBUS_SESSION_BUS_ADDRESS is unset; cannot connect to the session bus",
        ));
    }
    let connection = Builder::session()
        .map_err(|e| Error::portal(format!("failed to build session connection: {e}")))?
        .serve_at(OBJECT_PATH, FileChooserPortal)
        .map_err(|e| Error::portal(format!("failed to serve {INTERFACE}: {e}")))?
        .build()
        .await
        .map_err(|e| Error::portal(format!("failed to connect to session bus: {e}")))?;
    connection
        .request_name(BUS_NAME)
        .await
        .map_err(|e| Error::portal(format!("failed to claim bus name {BUS_NAME}: {e}")))?;
    log::info!("FileChooser portal listening as {BUS_NAME} at {OBJECT_PATH}");
    // Keep the connection alive until the process exits.
    std::future::pending::<()>().await;
    Ok(())
}

/// Run the FileChooser portal daemon. Blocks until the process ends
/// or a fatal D-Bus error occurs. Returns a readable error when no
/// session bus is available.
pub fn run_daemon() -> Result<()> {
    futures_lite::future::block_on(run_async())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn options(entries: Vec<(&str, OwnedValue)>) -> HashMap<String, OwnedValue> {
        entries
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect()
    }

    #[test]
    fn parses_open_file_options() {
        let opts = options(vec![
            ("title", OwnedValue::from(zbus::zvariant::Str::from("Open"))),
            (
                "accept_label",
                OwnedValue::from(zbus::zvariant::Str::from("Choose")),
            ),
            ("multiple", OwnedValue::from(true)),
            ("directory", OwnedValue::from(false)),
            (
                "current_folder",
                OwnedValue::from(zbus::zvariant::Str::from("/tmp/docs")),
            ),
            (
                "current_name",
                OwnedValue::from(zbus::zvariant::Str::from("a.txt")),
            ),
        ]);
        let spec = spec_from_options(PickerMode::OpenFile, &opts);
        assert_eq!(spec.title, "Open");
        assert_eq!(spec.accept_label.as_deref(), Some("Choose"));
        assert!(spec.multiple);
        assert!(!spec.directory_only);
        assert_eq!(spec.initial_dir, Some(PathBuf::from("/tmp/docs")));
        assert_eq!(spec.current_name.as_deref(), Some("a.txt"));
    }

    #[test]
    fn current_folder_file_uri_decoding() {
        let cases = [
            ("file:///tmp/docs", "/tmp/docs"),
            ("file://localhost/tmp/docs", "/tmp/docs"),
            ("file:///tmp/a%20b", "/tmp/a b"),
            ("file://localhost/tmp/caf%C3%A9", "/tmp/café"),
            ("/plain/path", "/plain/path"),
        ];
        for (input, expected) in cases {
            let opts = options(vec![(
                "current_folder",
                OwnedValue::from(zbus::zvariant::Str::from(input)),
            )]);
            let spec = spec_from_options(PickerMode::OpenFile, &opts);
            assert_eq!(spec.initial_dir, Some(PathBuf::from(expected)), "{input}");
        }
    }

    #[test]
    fn mode_defaults_apply_without_options() {
        let spec = spec_from_options(PickerMode::SaveFiles, &HashMap::new());
        assert_eq!(spec.mode, PickerMode::SaveFiles);
        assert!(spec.multiple);
        assert!(!spec.directory_only);
        assert_eq!(spec.filters.len(), 1);
    }

    #[test]
    fn response_cancelled_on_none_and_empty() {
        assert_eq!(build_portal_response(None).0, 1);
        assert!(build_portal_response(None).1.is_empty());
        let empty = PickerSelection {
            paths: vec![],
            current_filter: None,
        };
        assert_eq!(build_portal_response(Some(empty)).0, 1);
    }

    #[test]
    fn response_ok_includes_uris_and_filter() {
        let selection = PickerSelection {
            paths: vec![PathBuf::from("/tmp/a b.txt")],
            current_filter: Some(2),
        };
        let (code, result) = build_portal_response(Some(selection));
        assert_eq!(code, 0);
        match result.get("uris").map(|v| &**v) {
            Some(Value::Array(items)) => {
                assert_eq!(items.len(), 1);
                let first = match items.first() {
                    Some(Value::Str(s)) => Some(s.as_str()),
                    _ => None,
                };
                assert_eq!(first, Some("file:///tmp/a%20b.txt"));
            }
            other => panic!("expected uris array, got {other:?}"),
        }
        assert_eq!(
            result.get("current_filter").map(|v| &**v),
            Some(&Value::U32(2))
        );
    }

    #[test]
    fn response_ok_omits_filter_when_unset() {
        let (code, result) = build_portal_response(Some(PickerSelection::single("/tmp/x.txt")));
        assert_eq!(code, 0);
        assert!(result.contains_key("uris"));
        assert!(!result.contains_key("current_filter"));
    }
}
