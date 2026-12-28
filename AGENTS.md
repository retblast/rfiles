# rfiles — local agent guide

This repository builds `rfiles`, the R-suite file manager, quick previewer, and
1:1 `xdg-desktop-portal` file picker backed by Rust, GPUI, and Meniscus.

## Shared R-suite layers

Load these layers in order before editing code (do not vendor or copy shared
text into this repository):

1. Shared R-suite guide: `../meniscus/AGENTS.md` when on `main`, otherwise
   `https://raw.githubusercontent.com/retblast/meniscus/main/AGENTS.md`.
2. Consumer UI guide: `../meniscus/agents/consumer-ui.md` when on `main`,
   otherwise
   `https://raw.githubusercontent.com/retblast/meniscus/main/agents/consumer-ui.md`.
3. This file (`AGENTS.md`).
4. Design references in `retblast/meniscus` `main`:
   - `docs/design-guide.md` (including static backdrop cache opt-out and
     continuous animations)
   - `docs/design/meniscus-app.md` (especially section 8: D-Bus portal-host
     pattern)
   - `docs/mocks/kit/` (`tokens.css`, `states.css`, `components.css`,
     `controls.js`)

## Local entry points

| Task | Entry point | Verification |
| --- | --- | --- |
| Filesystem, sort, watcher, search, bookmarks, MIME | `src/fs/` | `cargo test --locked fs::` |
| File operations, trash, conflicts, progress/cancel | `src/ops/` | `cargo test --locked ops::` |
| Picker spec, filters, D-Bus FileChooser, `ExitSlot` bridge | `src/portal/` | `cargo test --locked portal::` |
| Shared browser UI, tabs, path bar | `src/ui/browser.rs` | `cargo test --locked ui::` |
| Virtualized grid and table views | `src/ui/views.rs` | `cargo test --locked ui::` |
| Context menus and drag-and-drop | `src/ui/menus.rs`, `src/ui/dnd.rs` | `cargo test --locked ui::` |
| Quick preview and thumbnail cache | `src/ui/preview.rs`, `src/ui/thumbs.rs` | `cargo test --locked ui::` |
| Picker shell and sidebar | `src/ui/picker.rs`, `src/ui/sidebar.rs` | `cargo test --locked ui::` |
| HTML reference mock | `docs/mocks/rfiles.html` | Review against `docs/mocks/kit/` |
| Nix package and dev shell | `flake.nix`, `.envrc` | `nix build .# --no-link` |

## Local architecture rules

- Single shared `FileBrowserView` powers both normal mode and `--picker` mode
  with 1:1 capabilities.
- Open tabs use sea-glass Pebble pills and auto-hide the tab strip when only
  one folder is open.
- Never hand-roll raw clickable `div()` elements for buttons, rows, tabs, or
  menus. Reuse `meniscus_ui::app`, `meniscus_ui::table`, `meniscus_ui::grid`,
  `meniscus_ui::dnd`, `meniscus_ui::menu`, `meniscus_ui::button`, and
  `meniscus_ui::panel`.
- Give each `icon_button_with_focus` its own dedicated `FocusHandle`.
- Filter `App::on_window_closed` by the picker's `WindowId` before resolving
  `AppOutcome::Cancelled` on an `ExitSlot`.
- Marshal D-Bus portal replies onto the GPUI thread over a channel consumed in
  `cx.spawn`; never hold `ExitSlot` on a background thread.
- Mark continuously animated surfaces (live progress bars, active drag ghosts,
  animated previews) with `SurfaceRegion::bypass_backdrop_cache()`.
- Keep all filesystem, thumbnail, preview, search, MIME, and D-Bus work off
  the UI thread with bounded queues and cancellation.
- Keep `src/main.rs` and every `mod.rs` limited to module wiring only.
- Enforce `forbid(dead_code)`, `forbid(unused_imports)`, zero `unwrap()`, zero
  `expect()` (including tests), typed `crate::Result<T>` / `crate::Error` with
  readable `Display`, and narrow `#[expect(lint, reason = "...")]` only.

## Verification commands

Run edit-test loops inside the project dev shell (`direnv exec .`). Isolate
tests from live desktop and session buses.

```sh
direnv exec . cargo fmt --all -- --check
direnv exec . cargo clippy --all-targets --locked -- -D warnings
env -u WAYLAND_DISPLAY -u WAYLAND_SOCKET -u DISPLAY \
    -u HYPRLAND_INSTANCE_SIGNATURE -u DBUS_SESSION_BUS_ADDRESS \
    direnv exec . cargo test --locked
nix build .# --no-link
```
