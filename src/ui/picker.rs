use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{AnyElement, Context, IntoElement, WeakEntity, Window, div, prelude::*, px};
use meniscus_core::theme::Tokens;
use meniscus_ui::app::{AppConfig, AppContext, AppHost, AppOutcome, ExitSlot, MeniscusApp};
use meniscus_ui::button;
use meniscus_ui::compositor;
use meniscus_ui::controls;
use meniscus_ui::fonts;
use meniscus_ui::icons;
use meniscus_ui::panel;

use crate::portal::bridge::PickerBridge;
use crate::portal::filter::FileFilter;
use crate::portal::spec::{PickerMode, PickerSelection, PickerSpec};
use crate::ui::browser::{ActionDispatch, BrowserAction, FileBrowserView};

/// Picker chrome state layered over the shared [`FileBrowserView`].
#[derive(Clone, Debug)]
pub struct PickerState {
    pub spec: PickerSpec,
    pub filename_input: String,
    pub active_filter: usize,
    pub show_all_files: bool,
    pub overwrite_confirm: bool,
}

impl PickerState {
    pub fn new(spec: PickerSpec) -> Self {
        let filename_input = spec.current_name.clone().unwrap_or_default();
        let active_filter = spec.active_filter;
        Self {
            spec,
            filename_input,
            active_filter,
            show_all_files: false,
            overwrite_confirm: false,
        }
    }

    pub fn effective_filter(&self) -> FileFilter {
        if self.show_all_files {
            return FileFilter::all_files();
        }
        self.spec
            .filters
            .get(self.active_filter)
            .cloned()
            .unwrap_or_else(FileFilter::all_files)
    }

    pub fn accept_selection(
        &self,
        current_dir: &Path,
        selected_paths: &[PathBuf],
    ) -> Option<PickerSelection> {
        let paths = match self.spec.mode {
            PickerMode::SaveFile | PickerMode::SaveFiles => {
                let trimmed = self.filename_input.trim();
                if trimmed.is_empty() {
                    return None;
                }
                vec![current_dir.join(trimmed)]
            }
            PickerMode::SelectFolder | PickerMode::SelectFolders => {
                if selected_paths.is_empty() {
                    vec![current_dir.to_path_buf()]
                } else {
                    selected_paths.to_vec()
                }
            }
            PickerMode::OpenFile | PickerMode::OpenFiles => {
                if selected_paths.is_empty() {
                    return None;
                }
                if self.spec.multiple {
                    selected_paths.to_vec()
                } else {
                    vec![selected_paths[0].clone()]
                }
            }
        };
        let current_filter =
            (!self.show_all_files && !self.spec.filters.is_empty()).then_some(self.active_filter);
        Some(PickerSelection {
            paths,
            current_filter,
        })
    }
}

/// Build the bottom picker bar with filename input, active filter label, Cancel, and Accept.
pub fn build_picker_bar(
    state: &PickerState,
    tokens: &Tokens,
    on_cancel: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
    on_accept: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    let filter = state.effective_filter();
    let filename_field = controls::field("picker-filename-field".into(), false, tokens)
        .flex_1()
        .flex()
        .items_center()
        .h(px(34.))
        .px(px(10.))
        .child(div().text_sm().child(if state.filename_input.is_empty() {
            "Enter filename...".to_owned()
        } else {
            state.filename_input.clone()
        }));

    let cancel_btn = button::button(
        "picker-cancel",
        "Cancel",
        "Cancel",
        None,
        true,
        tokens,
        on_cancel,
    );
    let accept_label = if state.overwrite_confirm {
        "Replace".to_owned()
    } else {
        state
            .spec
            .accept_label
            .clone()
            .unwrap_or_else(|| "Select".to_owned())
    };
    let accept_btn = button::droplet(
        "picker-accept",
        accept_label.clone(),
        accept_label,
        button::Tone::Accent,
        None,
        true,
        tokens,
        on_accept,
    );

    div()
        .flex()
        .items_center()
        .gap(px(8.))
        .px(px(12.))
        .py(px(10.))
        .child(filename_field)
        .child(div().text_xs().child(filter.name))
        .child(cancel_btn)
        .child(accept_btn)
        .into_any_element()
}

thread_local! {
    /// Spec and exit slot handed from [`run_picker`] to [`PickerApp::init`].
    ///
    /// `run_picker` stashes one pair here before opening the window; `init`
    /// takes it, so the app, the window-close handler, and the outcome
    /// channel all share the exact same [`ExitSlot`] and spec. Falls back
    /// to CLI-derived spec and a fresh slot when unset (direct launch).
    static PENDING_PICKER: RefCell<Option<(PickerSpec, ExitSlot<PickerSelection>)>> =
        const { RefCell::new(None) };
}

/// 1:1 File picker app wrapping [`FileBrowserView`] and resolving via [`ExitSlot`].
pub struct PickerApp {
    browser: FileBrowserView,
    picker: PickerState,
    exit_slot: ExitSlot<PickerSelection>,
}

impl PickerApp {
    pub fn new(spec: PickerSpec, exit_slot: ExitSlot<PickerSelection>) -> Self {
        let initial_dir = spec.initial_dir.clone();
        Self {
            browser: FileBrowserView::new(initial_dir),
            picker: PickerState::new(spec),
            exit_slot,
        }
    }

    pub fn resolve_cancel(&self) -> bool {
        self.exit_slot.resolve(AppOutcome::Cancelled)
    }

    /// Resolve with `Accepted` when `accept_selection` yields a selection.
    pub fn resolve_accept(&self, current_dir: &Path, selected_paths: &[PathBuf]) -> bool {
        match self.picker.accept_selection(current_dir, selected_paths) {
            Some(selection) => self.exit_slot.resolve(AppOutcome::Accepted(selection)),
            None => false,
        }
    }
}

impl MeniscusApp for PickerApp {
    fn config() -> AppConfig {
        AppConfig::default()
            .with_app_id("org.rsuite.rfiles.picker")
            .with_title("Select File")
            .with_default_size(px(1080.), px(700.))
    }

    fn init(_ctx: &mut AppContext, _window: &mut Window, _cx: &mut Context<AppHost<Self>>) -> Self {
        let handed_off = PENDING_PICKER.with(|pending| pending.borrow_mut().take());
        match handed_off {
            Some((spec, slot)) => Self::new(spec, slot),
            None => {
                let spec = PickerSpec::from_args(&std::env::args().skip(1).collect::<Vec<_>>());
                Self::new(spec, ExitSlot::new())
            }
        }
    }

    fn render_content(
        &mut self,
        ctx: &mut AppContext,
        window: &mut Window,
        cx: &mut Context<AppHost<Self>>,
    ) -> AnyElement {
        let tokens = ctx.tokens().clone();
        compositor::configure_window(window, &tokens, true);
        // 1:1 parity with normal mode: render through
        // `render_browser_with_actions` and forward every
        // `BrowserAction` back into `apply_action` via a weak entity.
        let weak: WeakEntity<AppHost<Self>> = cx.entity().downgrade();
        let dispatch: ActionDispatch = Rc::new(move |action: BrowserAction, cx| {
            let _ = weak.update(cx, |host, cx| {
                if host.app_mut().browser.apply_action(action) {
                    cx.notify();
                }
            });
        });
        let browser_el = self
            .browser
            .render_browser_with_actions(&tokens, window, cx, dispatch);
        let cancel_slot = self.exit_slot.clone();
        let accept_picker = self.picker.clone();
        let accept_slot = self.exit_slot.clone();
        let accept_dir = self.browser.current_dir();
        let accept_selected = self
            .browser
            .active_tab()
            .map_or_else(Vec::new, |tab| tab.selected_paths());
        let bar = build_picker_bar(
            &self.picker,
            &tokens,
            move |_, _, _| {
                let _ = cancel_slot.resolve(AppOutcome::Cancelled);
            },
            move |_, _, _| {
                if let Some(selection) =
                    accept_picker.accept_selection(&accept_dir, &accept_selected)
                {
                    if accept_slot.resolve(AppOutcome::Accepted(selection)) {
                        log::info!("Picker accepted");
                    }
                } else {
                    log::info!("Picker accept ignored: no valid selection");
                }
            },
        );
        let body = div()
            .flex()
            .flex_col()
            .size_full()
            .child(div().flex_1().min_h_0().child(browser_el))
            .child(bar);
        panel::window_shell("rfiles-picker-window", body, &tokens).into_any_element()
    }
}

/// Render `file://` URI lines for a selection, percent-encoding unsafe bytes.
/// Fallback when `PickerSelection::format_uri_lines` is not available yet.
pub fn uri_lines_for_selection(selection: &PickerSelection) -> Vec<String> {
    selection
        .paths
        .iter()
        .map(|path| {
            let mut uri = String::from("file://");
            for byte in path.as_os_str().as_encoded_bytes() {
                match byte {
                    b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                        uri.push(*byte as char);
                    }
                    _ => uri.push_str(&format!("%{byte:02X}")),
                }
            }
            uri
        })
        .collect()
}

/// Launch `rfiles --picker` and resolve `AppOutcome::Cancelled` when the picker window closes.
pub fn run_picker(spec: PickerSpec) {
    let (families, font_files) = fonts::FontPreferences::default().resolve_fontconfig_with_files();
    let title = spec.title.clone();
    gpui_platform::application()
        .with_assets(icons::Assets)
        .run(move |cx| {
            let text_system = std::sync::Arc::clone(cx.text_system());
            let installed = text_system.all_font_names();
            let font_file = fonts::resolve_emoji_font_file(font_files.emoji.as_deref());
            cx.set_global(families);
            let emoji_task = cx.background_executor().spawn(async move {
                fonts::load_emoji_fallback(&text_system, &installed, font_file.as_deref());
            });
            cx.spawn(async move |cx| {
                emoji_task.await;
                cx.update(|cx| cx.refresh_windows());
            })
            .detach();

            // One slot and spec shared by PickerApp (via PENDING_PICKER),
            // the window-close handler below, and the outcome channel.
            let slot = ExitSlot::new();
            PENDING_PICKER.with(|pending| {
                *pending.borrow_mut() = Some((spec.clone(), slot.clone()));
            });
            let (bridge, outcome_rx) = PickerBridge::with_slot(slot);
            let close_bridge = bridge.clone();
            let task = meniscus_ui::app::open_window::<PickerApp>(cx);
            cx.spawn(async move |cx| {
                if let Ok(handle) = task.await {
                    let picker_id = handle.window_id();
                    cx.update(|cx| {
                        cx.on_window_closed(move |_cx, closed_id| {
                            if crate::portal::bridge::should_cancel_on_close(&picker_id, &closed_id)
                            {
                                let _ = close_bridge.resolve(AppOutcome::Cancelled);
                            }
                        })
                        .detach();
                    });
                } else {
                    log::error!("Cannot open picker window '{title}'");
                }
            })
            .detach();

            cx.spawn(async move |_cx| {
                if let Ok(outcome) = outcome_rx.recv().await {
                    match outcome {
                        AppOutcome::Accepted(selection) => {
                            for line in uri_lines_for_selection(&selection) {
                                println!("{line}");
                            }
                        }
                        AppOutcome::Cancelled => {
                            log::info!("Picker cancelled");
                        }
                    }
                }
            })
            .detach();
            cx.activate(true);
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accept_save_file_joins_current_dir() {
        let spec = PickerSpec {
            mode: PickerMode::SaveFile,
            current_name: Some("notes.md".to_owned()),
            ..PickerSpec::default()
        };
        let state = PickerState::new(spec);
        let selection = state.accept_selection(Path::new("/tmp"), &[]);
        assert_eq!(
            selection.map(|s| s.paths),
            Some(vec![PathBuf::from("/tmp/notes.md")])
        );
    }

    #[test]
    fn accept_open_file_single_vs_multiple() {
        let single_spec = PickerSpec {
            mode: PickerMode::OpenFile,
            multiple: false,
            ..PickerSpec::default()
        };
        let state = PickerState::new(single_spec);
        let selected = vec![PathBuf::from("/a"), PathBuf::from("/b")];
        assert_eq!(
            state
                .accept_selection(Path::new("/"), &selected)
                .map(|s| s.paths),
            Some(vec![PathBuf::from("/a")])
        );

        let multi_spec = PickerSpec {
            mode: PickerMode::OpenFiles,
            multiple: true,
            ..PickerSpec::default()
        };
        let state = PickerState::new(multi_spec);
        assert_eq!(
            state
                .accept_selection(Path::new("/"), &selected)
                .map(|s| s.paths),
            Some(selected)
        );
    }

    #[test]
    fn picker_app_resolves_accept_and_cancel() {
        let spec = PickerSpec {
            mode: PickerMode::SaveFile,
            current_name: Some("notes.md".to_owned()),
            ..PickerSpec::default()
        };
        let slot = ExitSlot::new();
        let app = PickerApp::new(spec, slot.clone());
        assert!(app.resolve_accept(Path::new("/tmp"), &[]));
        assert_eq!(
            slot.outcome(),
            Some(AppOutcome::Accepted(PickerSelection {
                paths: vec![PathBuf::from("/tmp/notes.md")],
                current_filter: Some(0),
            }))
        );
        // Second resolution is idempotent.
        assert!(!app.resolve_cancel());

        let slot = ExitSlot::new();
        let app = PickerApp::new(PickerSpec::default(), slot.clone());
        assert!(app.resolve_cancel());
        assert_eq!(slot.outcome(), Some(AppOutcome::Cancelled));
    }

    #[test]
    fn picker_app_rejects_accept_without_selection() {
        let spec = PickerSpec {
            mode: PickerMode::OpenFile,
            ..PickerSpec::default()
        };
        let slot = ExitSlot::new();
        let app = PickerApp::new(spec, slot.clone());
        assert!(!app.resolve_accept(Path::new("/"), &[]));
        assert_eq!(slot.outcome(), None);
    }

    #[test]
    fn uri_lines_encode_paths() {
        let selection = PickerSelection {
            paths: vec![
                PathBuf::from("/tmp/plain.txt"),
                PathBuf::from("/tmp/my file#1.txt"),
            ],
            current_filter: None,
        };
        assert_eq!(
            uri_lines_for_selection(&selection),
            vec![
                "file:///tmp/plain.txt".to_owned(),
                "file:///tmp/my%20file%231.txt".to_owned(),
            ]
        );
    }

    #[test]
    fn pending_picker_handoff_shares_spec_and_slot() {
        let spec = PickerSpec {
            mode: PickerMode::SaveFile,
            current_name: Some("handoff.md".to_owned()),
            ..PickerSpec::default()
        };
        let slot = ExitSlot::new();
        PENDING_PICKER.with(|pending| {
            *pending.borrow_mut() = Some((spec.clone(), slot.clone()));
        });
        let handed = PENDING_PICKER.with(|pending| pending.borrow_mut().take());
        assert!(handed.is_some());
        if let Some((taken_spec, taken_slot)) = handed {
            assert_eq!(taken_spec, spec);
            let app = PickerApp::new(taken_spec, taken_slot);
            assert!(app.resolve_accept(Path::new("/tmp"), &[]));
            assert!(slot.is_resolved());
        }
        assert!(PENDING_PICKER.with(|pending| pending.borrow().is_none()));
    }

    #[test]
    fn show_all_files_overrides_active_filter() {
        let mut state = PickerState::new(PickerSpec::default());
        state.show_all_files = true;
        assert_eq!(state.effective_filter(), FileFilter::all_files());
    }
}
