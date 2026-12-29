//! `org.freedesktop.impl.portal.FileChooser` D-Bus skeleton.
//!
//! Methods return the portal `(response, result)` pair. Until a picker
//! UI is wired in, they log the request and answer with response `1`
//! (cancelled) and an empty result map, so clients fail cleanly
//! instead of hanging. Real handling should spawn a picker, marshal
//! its `AppOutcome` onto the GPUI thread, and only then reply.

use crate::{Error, Result};
use std::collections::HashMap;
use zbus::{connection::Builder, zvariant::OwnedValue};

const INTERFACE: &str = "org.freedesktop.impl.portal.FileChooser";
const BUS_NAME: &str = "org.freedesktop.impl.portal.desktop.rfiles";
const OBJECT_PATH: &str = "/org/freedesktop/impl/portal/desktop/rfiles";

#[zbus::interface(name = "org.freedesktop.impl.portal.FileChooser")]
impl FileChooserPortal {
    async fn open_file(
        &self,
        handle_token: String,
        options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        log::warn!(
            "FileChooser OpenFile (token {handle_token}, {} options) not yet wired to a picker",
            options.len()
        );
        (1, HashMap::new())
    }

    async fn save_file(
        &self,
        handle_token: String,
        options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        log::warn!(
            "FileChooser SaveFile (token {handle_token}, {} options) not yet wired to a picker",
            options.len()
        );
        (1, HashMap::new())
    }

    async fn save_files(
        &self,
        handle_token: String,
        options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        log::warn!(
            "FileChooser SaveFiles (token {handle_token}, {} options) not yet wired to a picker",
            options.len()
        );
        (1, HashMap::new())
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
