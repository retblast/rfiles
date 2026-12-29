use std::path::{Path, PathBuf};

use gpui::{AnyElement, ElementId, IntoElement, SharedString, div, prelude::*, px};
use meniscus_ui::dnd::DropTargetState;
use meniscus_ui::row::Row;
use meniscus_ui::theme::Tokens;

use crate::fs::bookmarks::Bookmark;
use crate::fs::volumes::Volume;

#[derive(Debug, Clone, PartialEq, Eq)]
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

pub fn selection_for_bookmark(bookmark: &Bookmark) -> SidebarSelection {
    SidebarSelection::Bookmark(bookmark.path.clone())
}

pub fn selection_for_volume(volume: &Volume) -> SidebarSelection {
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

fn entry_row(
    id: SharedString,
    label: String,
    secondary: Option<String>,
    selected: bool,
    drop_state: DropTargetState,
    tokens: &Tokens,
    on_click: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> AnyElement {
    let mut row = Row::new(id, label)
        .full_width(true)
        .selected(selected)
        .on_click(on_click);
    if let Some(secondary) = secondary {
        row = row.secondary(secondary);
    }
    let (border, bg) = crate::ui::dnd::drop_target_visuals(drop_state, tokens);
    div()
        .flex_shrink_0()
        .rounded(px(tokens.radii.button))
        .border_1()
        .border_color(border)
        .bg(bg)
        .child(row.build(tokens))
        .into_any_element()
}

pub fn render_sidebar_interactive<F>(
    id: impl Into<SharedString>,
    bookmarks: &[Bookmark],
    volumes: &[Volume],
    active_dir: &Path,
    drop_hover_path: Option<&Path>,
    tokens: &Tokens,
    on_select: F,
) -> AnyElement
where
    F: Fn(SidebarSelection) + Clone + 'static,
{
    let mut column = div()
        .id(ElementId::from(id.into()))
        .flex()
        .flex_col()
        .gap_1()
        .flex_shrink_0()
        .p_2();
    for (index, bookmark) in bookmarks.iter().enumerate() {
        let selection = selection_for_bookmark(bookmark);
        let callback = on_select.clone();
        column = column.child(entry_row(
            SharedString::from(format!("sidebar-bookmark-{index}")),
            bookmark.label.clone(),
            Some(bookmark.path.display().to_string()),
            active_dir == bookmark.path.as_path(),
            drop_state_for(&bookmark.path, drop_hover_path),
            tokens,
            move |_, _, _| callback(selection.clone()),
        ));
    }
    for (index, volume) in volumes.iter().enumerate() {
        let selection = selection_for_volume(volume);
        let callback = on_select.clone();
        column = column.child(entry_row(
            SharedString::from(format!("sidebar-volume-{index}")),
            volume.label.clone(),
            Some(volume.mount_point.display().to_string()),
            active_dir == volume.mount_point.as_path(),
            drop_state_for(&volume.mount_point, drop_hover_path),
            tokens,
            move |_, _, _| callback(selection.clone()),
        ));
    }
    if let Some(trash) = trash_path() {
        let callback = on_select;
        column = column.child(entry_row(
            SharedString::from("sidebar-trash"),
            "Trash".to_owned(),
            Some(trash.display().to_string()),
            active_dir == trash.as_path(),
            drop_state_for(&trash, drop_hover_path),
            tokens,
            move |_, _, _| callback(SidebarSelection::Trash),
        ));
    }
    column.into_any_element()
}

pub fn render_sidebar(
    id: impl Into<SharedString>,
    bookmarks: &[Bookmark],
    volumes: &[Volume],
    active_dir: &Path,
    drop_hover_path: Option<&Path>,
    tokens: &Tokens,
) -> AnyElement {
    render_sidebar_interactive(
        id,
        bookmarks,
        volumes,
        active_dir,
        drop_hover_path,
        tokens,
        |_| {},
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bookmark_and_volume_selections_keep_paths() {
        let bookmark = Bookmark {
            label: "Docs".to_owned(),
            path: PathBuf::from("/home/user/Documents"),
        };
        assert_eq!(
            selection_for_bookmark(&bookmark),
            SidebarSelection::Bookmark(PathBuf::from("/home/user/Documents"))
        );
        let volume = Volume {
            label: "Disk".to_owned(),
            mount_point: PathBuf::from("/media/Disk"),
            device: "/dev/sdb1".to_owned(),
            fs_type: "vfat".to_owned(),
            is_removable: true,
        };
        assert_eq!(
            selection_for_volume(&volume),
            SidebarSelection::Volume(PathBuf::from("/media/Disk"))
        );
    }

    #[test]
    fn drop_state_only_valid_for_hovered_path() {
        assert_eq!(
            drop_state_for(Path::new("/a"), Some(Path::new("/a"))),
            DropTargetState::Valid
        );
        assert_eq!(
            drop_state_for(Path::new("/a"), Some(Path::new("/b"))),
            DropTargetState::Idle
        );
        assert_eq!(drop_state_for(Path::new("/a"), None), DropTargetState::Idle);
    }

    #[test]
    fn selection_for_path_round_trips_plain_path() {
        match selection_for_path(Path::new("/home/user/Documents")) {
            Some(SidebarSelection::Bookmark(path)) => {
                assert_eq!(path, PathBuf::from("/home/user/Documents"))
            }
            _ => panic!("expected bookmark selection"),
        }
    }
}
