//! Context-menu builders and renderers for file and empty-directory entries.

use gpui::{AnyElement, IntoElement, SharedString};
use meniscus_ui::materials;
use meniscus_ui::menu::MenuItemKind;

use meniscus_ui::menu::{MenuEntry, MenuState, SimpleMenuItem, simple_menu_panel};
use meniscus_ui::theme::Tokens;

use crate::fs::mime::DesktopApp;

/// Action represented by a file context-menu entry.
///
/// The string in `OpenWith` is the handler's `desktop_id`, so the caller can
/// resolve it back to a [`DesktopApp`] without duplicating application data
/// in the menu entry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FileMenuAction {
    Open,
    OpenWith(String),
    NewFolder,
    Rename,
    Duplicate,
    Copy,
    Cut,
    Paste,
    MoveToTrash,
    DeletePermanent,
    Properties,
}

/// Build the context menu for a single file or folder entry.
///
/// Entry ids use stable, machine-readable forms such as `open`,
/// `open-with:<desktop_id>`, `rename`, and `paste`. The `Open With`
/// submenu is only included when `handlers` is non-empty. The `Paste`
/// entry is disabled when `can_paste` is `false`.
pub fn build_file_context_menu(
    entry_name: &str,
    handlers: &[DesktopApp],
    can_paste: bool,
) -> Vec<MenuEntry> {
    let _ = entry_name;
    let mut entries = vec![
        MenuEntry::action("open", "Open"),
        MenuEntry::separator(),
        MenuEntry::action("rename", "Rename"),
        MenuEntry::action("duplicate", "Duplicate"),
        MenuEntry::action("copy", "Copy"),
        MenuEntry::action("cut", "Cut"),
        MenuEntry::action("paste", "Paste").disabled(!can_paste),
        MenuEntry::separator(),
        MenuEntry::action("move-to-trash", "Move to Trash"),
        MenuEntry::action("delete-permanent", "Delete Permanently"),
        MenuEntry::separator(),
        MenuEntry::action("properties", "Properties"),
    ];
    if !handlers.is_empty() {
        let children = handlers
            .iter()
            .map(|app| MenuEntry::action(format!("open-with:{}", app.desktop_id), app.name.clone()))
            .collect();
        entries.insert(1, MenuEntry::submenu("open-with", "Open With", children));
    }
    entries
}

/// Build the context menu for an empty directory.
///
/// The `Paste` entry is disabled when `can_paste` is `false`.
pub fn build_empty_dir_menu(can_paste: bool) -> Vec<SimpleMenuItem> {
    vec![
        SimpleMenuItem::action("new-folder", "New Folder"),
        SimpleMenuItem::action("paste", "Paste").disabled(!can_paste),
        SimpleMenuItem::separator(),
        SimpleMenuItem::action("properties", "Properties"),
    ]
}

/// Render a file context menu.
///
/// `state.open_path` supplies the currently open submenu index and
/// `state.active_index` supplies the keyboard-active entry. Callbacks use
/// the same index-path convention as `meniscus_ui::menu::menu_panel`:
/// top-level selections pass `[index]`, submenu selections pass
/// `[submenu_index, child_index]`, and submenu toggles pass the
/// top-level index. Unlike `menu_panel`, handlers receive `Window` and
/// `App` so callers can dispatch and notify directly.
///
/// This renders rows directly instead of delegating to `menu_panel`,
/// because `menu_panel` discards `Window`/`App` in its callbacks.
pub fn render_file_menu(
    id: impl Into<SharedString>,
    entries: &[MenuEntry],
    state: &MenuState,
    tokens: &Tokens,
    on_select: impl Fn(&[usize], &mut gpui::Window, &mut gpui::App) + 'static,
    on_toggle_submenu: impl Fn(usize, &mut gpui::Window, &mut gpui::App) + 'static,
) -> AnyElement {
    use gpui::{div, prelude::*, px};
    use meniscus_ui::icons::IconName;
    use meniscus_ui::row::Row;
    use std::sync::Arc;
    let on_select = Arc::new(on_select);
    let on_toggle = Arc::new(on_toggle_submenu);
    let open_submenu = state.open_path.first().copied();
    let mut content = div().flex().flex_col().gap(px(2.));
    for (i, entry) in entries.iter().enumerate() {
        match entry.kind {
            MenuItemKind::Separator => {
                content = content.child(
                    div()
                        .h(px(1.))
                        .bg(materials::to_rgba(tokens.hairline))
                        .into_any_element(),
                );
                continue;
            }
            MenuItemKind::Submenu => {
                let callback = on_toggle.clone();
                let mut row = Row::new(format!("{}-{i}", entry.id), entry.label.clone())
                    .leading_icon(IconName::ChevronRight)
                    .selected(state.active_index == Some(i))
                    .disabled(entry.disabled);
                if !entry.disabled {
                    row = row.on_click(move |_, window, cx| callback(i, window, cx));
                }
                content = content.child(row.build(tokens));
                if open_submenu == Some(i) {
                    for (child_index, child) in entry.children.iter().enumerate() {
                        if child.kind == MenuItemKind::Separator {
                            continue;
                        }
                        let callback = on_select.clone();
                        let path = [i, child_index];
                        let mut row = Row::new(
                            format!("{}-{i}-{child_index}", entry.id),
                            child.label.clone(),
                        )
                        .disabled(child.disabled);
                        if !child.disabled && child.kind == MenuItemKind::Action {
                            row = row.on_click(move |_, window, cx| callback(&path, window, cx));
                        }
                        content = content.child(row.build(tokens));
                    }
                }
            }
            _ => {
                let callback = on_select.clone();
                let path = [i];
                let mut row = Row::new(format!("{}-{i}", entry.id), entry.label.clone())
                    .selected(state.active_index == Some(i))
                    .disabled(entry.disabled);
                if !entry.disabled {
                    row = row.on_click(move |_, window, cx| callback(&path, window, cx));
                }
                content = content.child(row.build(tokens));
            }
        }
    }
    meniscus_ui::panel::frost_panel(id, 1.0, content, tokens).into_any_element()
}

/// Render a pointer-driven simple menu.
pub fn render_simple_menu(
    id: impl Into<SharedString>,
    items: Vec<SimpleMenuItem>,
    tokens: &Tokens,
) -> AnyElement {
    simple_menu_panel(id, items, tokens).into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn handler(id: &str, name: &str) -> DesktopApp {
        DesktopApp {
            name: name.to_owned(),
            exec: format!("{name} %F"),
            desktop_id: id.to_owned(),
            mime_types: vec!["text/plain".to_owned()],
        }
    }

    #[test]
    fn file_menu_has_core_actions_and_disabled_paste() {
        let entries = build_file_context_menu("notes.txt", &[], false);
        let ids: Vec<&str> = entries.iter().map(|entry| entry.id.as_ref()).collect();
        assert!(ids.contains(&"open"));
        assert!(ids.contains(&"rename"));
        assert!(ids.contains(&"duplicate"));
        assert!(ids.contains(&"copy"));
        assert!(ids.contains(&"cut"));
        assert!(ids.contains(&"paste"));
        assert!(ids.contains(&"move-to-trash"));
        assert!(ids.contains(&"delete-permanent"));
        assert!(ids.contains(&"properties"));
        assert!(!ids.contains(&"open-with"));
        let paste = entries.iter().find(|entry| entry.id.as_ref() == "paste");
        assert_eq!(paste.map(|entry| entry.disabled), Some(true));
    }

    #[test]
    fn file_menu_enables_paste_when_clipboard_available() {
        let entries = build_file_context_menu("notes.txt", &[], true);
        let paste = entries.iter().find(|entry| entry.id.as_ref() == "paste");
        assert_eq!(paste.map(|entry| entry.disabled), Some(false));
    }

    #[test]
    fn file_menu_open_with_submenu_lists_handlers() {
        let handlers = vec![
            handler("editor.desktop", "Editor"),
            handler("viewer.desktop", "Viewer"),
        ];
        let entries = build_file_context_menu("notes.txt", &handlers, true);
        let submenu = entries
            .iter()
            .find(|entry| entry.id.as_ref() == "open-with");
        let submenu = match submenu {
            Some(submenu) => submenu,
            None => panic!("expected Open With submenu"),
        };
        assert_eq!(submenu.label.as_ref(), "Open With");
        assert_eq!(submenu.children.len(), 2);
        assert_eq!(submenu.children[0].id.as_ref(), "open-with:editor.desktop");
        assert_eq!(submenu.children[0].label.as_ref(), "Editor");
        assert_eq!(submenu.children[1].id.as_ref(), "open-with:viewer.desktop");
        assert_eq!(submenu.children[1].label.as_ref(), "Viewer");
    }

    #[test]
    fn empty_dir_menu_has_new_folder_and_paste() {
        let items = build_empty_dir_menu(false);
        let ids: Vec<&str> = items.iter().map(|item| item.id.as_ref()).collect();
        assert_eq!(ids, vec!["new-folder", "paste", "", "properties"]);
        assert_eq!(
            items
                .iter()
                .find(|item| item.id.as_ref() == "paste")
                .map(|item| item.disabled),
            Some(true)
        );
        let enabled = build_empty_dir_menu(true);
        assert_eq!(
            enabled
                .iter()
                .find(|item| item.id.as_ref() == "paste")
                .map(|item| item.disabled),
            Some(false)
        );
    }

    #[test]
    fn file_menu_action_variants_are_distinct() {
        assert_ne!(FileMenuAction::Open, FileMenuAction::Rename);
        assert_eq!(
            FileMenuAction::OpenWith("editor.desktop".to_owned()),
            FileMenuAction::OpenWith("editor.desktop".to_owned())
        );
        assert_ne!(
            FileMenuAction::OpenWith("a.desktop".to_owned()),
            FileMenuAction::OpenWith("b.desktop".to_owned())
        );
    }
}
