use std::path::{Path, PathBuf};

use gpui::{AnyElement, ElementId, IntoElement, SharedString, div, prelude::*, px};
use meniscus_core::theme::Tokens;
use meniscus_ui::dnd::DropTargetState;
use meniscus_ui::icons::IconName;
use meniscus_ui::materials;
use meniscus_ui::row::Row;

/// An entry the user can pick from the sidebar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SidebarSelection {
    Bookmark(PathBuf),
    Volume(PathBuf),
    Trash,
}

impl SidebarSelection {
    pub fn path(&self) -> Option<PathBuf> {
        match self {
            Self::Bookmark(path) | Self::Volume(path) => Some(path.clone()),
            Self::Trash => trash_path(),
        }
    }
}

pub fn trash_path() -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME")?);
    let data_home =
        std::env::var_os("XDG_DATA_HOME").map_or_else(|| home.join(".local/share"), PathBuf::from);
    Some(data_home.join("Trash"))
}

pub fn selection_for_bookmark(bookmark: &crate::fs::bookmarks::Bookmark) -> SidebarSelection {
    SidebarSelection::Bookmark(bookmark.path.clone())
}

pub fn selection_for_volume(volume: &crate::fs::volumes::Volume) -> SidebarSelection {
    SidebarSelection::Volume(volume.mount_point.clone())
}

pub fn selection_for_path(path: &Path) -> Option<SidebarSelection> {
    if trash_path().is_some_and(|trash| trash == path) {
        Some(SidebarSelection::Trash)
    } else {
        Some(SidebarSelection::Bookmark(path.to_path_buf()))
    }
}

pub fn drop_state_for(path: &Path, drop_hover_path: Option<&Path>) -> DropTargetState {
    if drop_hover_path.is_some_and(|hover| hover == path) {
        DropTargetState::Valid
    } else {
        DropTargetState::Idle
    }
}

fn bookmark_icon(label: &str) -> IconName {
    match label.to_ascii_lowercase().as_str() {
        "home" => IconName::House,
        "desktop" => IconName::Monitor,
        "documents" => IconName::FileText,
        "downloads" => IconName::Download,
        "music" => IconName::Headphones,
        "pictures" => IconName::Image,
        "videos" => IconName::Video,
        "trash" => IconName::Trash,
        _ => IconName::Folder,
    }
}

fn section_label(text: &'static str, tokens: &Tokens) -> AnyElement {
    let muted = materials::bar_inks(tokens).1;
    div()
        .px(px(10.))
        .pt(px(10.))
        .pb(px(4.))
        .text_xs()
        .text_color(muted)
        .child(text)
        .into_any_element()
}

fn entry_row(
    id: SharedString,
    label: String,
    icon: IconName,
    selected: bool,
    drop_state: DropTargetState,
    tokens: &Tokens,
    on_click: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> AnyElement {
    let row = Row::new(id, label)
        .leading_icon(icon)
        .full_width(true)
        .selected(selected)
        .on_click(on_click)
        .build(tokens);
    if drop_state == DropTargetState::Idle {
        return div().flex_shrink_0().child(row).into_any_element();
    }
    let (border, bg) = crate::ui::dnd::drop_target_visuals(drop_state, tokens);
    div()
        .flex_shrink_0()
        .rounded(px(tokens.radii.button))
        .border_1()
        .border_color(border)
        .bg(bg)
        .child(row)
        .into_any_element()
}

#[expect(
    clippy::too_many_arguments,
    reason = "sidebar renderer takes window and app for dispatch"
)]
pub fn render_sidebar(
    id: impl Into<SharedString>,
    bookmarks: &[crate::fs::bookmarks::Bookmark],
    volumes: &[crate::fs::volumes::Volume],
    active_dir: &Path,
    drop_hover_path: Option<&Path>,
    tokens: &Tokens,
    window: &mut gpui::Window,
    cx: &mut gpui::App,
) -> AnyElement {
    render_sidebar_interactive(
        id,
        bookmarks,
        volumes,
        active_dir,
        drop_hover_path,
        tokens,
        window,
        cx,
        |_, _, _| {},
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "sidebar renderer takes window and app for dispatch"
)]
pub fn render_sidebar_interactive(
    id: impl Into<SharedString>,
    bookmarks: &[crate::fs::bookmarks::Bookmark],
    volumes: &[crate::fs::volumes::Volume],
    active_dir: &Path,
    drop_hover_path: Option<&Path>,
    tokens: &Tokens,
    window: &mut gpui::Window,
    cx: &mut gpui::App,
    on_select: impl Fn(SidebarSelection, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
) -> AnyElement {
    let _ = (window, cx);
    let mut column = div()
        .id(ElementId::from(id.into()))
        .flex()
        .flex_col()
        .size_full()
        .gap(px(2.))
        .px(px(8.))
        .py(px(6.))
        .border_r_1()
        .border_color(materials::bar_edge(tokens))
        .child(section_label("PLACES", tokens));

    let trash = trash_path();
    for (index, bookmark) in bookmarks.iter().enumerate() {
        if bookmark.label.eq_ignore_ascii_case("trash")
            || trash.as_deref() == Some(bookmark.path.as_path())
        {
            continue;
        }
        let selection = selection_for_bookmark(bookmark);
        let on_select = on_select.clone();
        column = column.child(entry_row(
            SharedString::from(format!("sidebar-bookmark-{index}")),
            bookmark.label.clone(),
            bookmark_icon(&bookmark.label),
            active_dir == bookmark.path.as_path(),
            drop_state_for(&bookmark.path, drop_hover_path),
            tokens,
            move |_, window, cx| on_select(selection.clone(), window, cx),
        ));
    }

    if let Some(trash) = trash_path() {
        let on_select = on_select.clone();
        column = column.child(entry_row(
            SharedString::from("sidebar-trash"),
            "Trash".to_owned(),
            IconName::Trash,
            active_dir == trash.as_path(),
            drop_state_for(&trash, drop_hover_path),
            tokens,
            move |_, window, cx| on_select(SidebarSelection::Trash, window, cx),
        ));
    }

    if !volumes.is_empty() {
        column = column.child(section_label("VOLUMES", tokens));
        for (index, volume) in volumes.iter().enumerate() {
            let selection = selection_for_volume(volume);
            let on_select = on_select.clone();
            column = column.child(entry_row(
                SharedString::from(format!("sidebar-volume-{index}")),
                volume.label.clone(),
                IconName::HardDrive,
                active_dir == volume.mount_point.as_path(),
                drop_state_for(&volume.mount_point, drop_hover_path),
                tokens,
                move |_, window, cx| on_select(selection.clone(), window, cx),
            ));
        }
    }

    column.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::bookmarks::Bookmark;
    use crate::fs::volumes::Volume;

    #[test]
    fn bookmark_and_volume_selections_keep_paths() {
        let bookmark = Bookmark {
            label: "Docs".to_owned(),
            path: PathBuf::from("/tmp/docs"),
        };
        assert_eq!(
            selection_for_bookmark(&bookmark),
            SidebarSelection::Bookmark(PathBuf::from("/tmp/docs"))
        );

        let volume = Volume {
            label: "Data".to_owned(),
            mount_point: PathBuf::from("/mnt/data"),
            device: "/dev/sda1".to_owned(),
            fs_type: "ext4".to_owned(),
            is_removable: true,
        };
        assert_eq!(
            selection_for_volume(&volume),
            SidebarSelection::Volume(PathBuf::from("/mnt/data"))
        );
    }

    #[test]
    fn drop_state_only_valid_for_hovered_path() {
        let hovered = Path::new("/tmp/target");
        assert_eq!(
            drop_state_for(hovered, Some(hovered)),
            DropTargetState::Valid
        );
        assert_eq!(
            drop_state_for(Path::new("/tmp/other"), Some(hovered)),
            DropTargetState::Idle
        );
        assert_eq!(drop_state_for(hovered, None), DropTargetState::Idle);
    }

    #[test]
    fn selection_for_path_round_trips_plain_path() {
        assert_eq!(
            selection_for_path(Path::new("/tmp/plain")),
            Some(SidebarSelection::Bookmark(PathBuf::from("/tmp/plain")))
        );
    }
}
