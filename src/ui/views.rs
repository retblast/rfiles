use std::time::SystemTime;

use chrono::{DateTime, Utc};
use gpui::{
    AnyElement, ClickEvent, IntoElement, MouseDownEvent, ScrollDelta, Window, div, prelude::*, px,
};
use meniscus_core::theme::Tokens;
use meniscus_ui::grid::{
    GridLayout, GridNavKey, compute_grid_layout, navigate_grid_index, virtualized_grid_viewport,
    visible_grid_range,
};
use meniscus_ui::icons::{self, IconName};
use meniscus_ui::materials;
use meniscus_ui::row::Row;
use meniscus_ui::table::{
    ColumnWidth, NavKey, SortDirection as TableSortDirection, SortState, TableColumn,
    navigate_list_index, sortable_header, virtualized_container, visible_row_range,
};
use std::rc::Rc;
use std::sync::Arc;

use crate::fs::entry::{FileEntry, FileKind};
use crate::fs::sort::{SortDirection, SortField, SortOptions};

const OVERSCAN_ROWS: usize = 3;
const LIST_PAGE_SIZE: usize = 10;
const GRID_PAGE_ROWS: usize = 3;

/// Display mode for the folder viewport.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ViewMode {
    #[default]
    List,
    Grid,
}

/// Geometry shared by the virtualized list and grid views.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewConfig {
    pub row_height_px: f32,
    pub cell_width_px: f32,
    pub cell_height_px: f32,
    pub gap_px: f32,
}

impl Default for ViewConfig {
    fn default() -> Self {
        Self {
            row_height_px: 34.0,
            cell_width_px: 132.0,
            cell_height_px: 108.0,
            gap_px: 10.0,
        }
    }
}

/// Number of grid columns that fit in `width_px` at the default cell size.
pub fn grid_columns_for_width(width_px: f32) -> usize {
    let config = ViewConfig::default();
    compute_grid_layout(
        width_px,
        config.cell_width_px,
        config.cell_height_px,
        config.gap_px,
        0,
    )
    .columns
    .max(1)
}

/// Inline rename state for a single entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InlineRenameState {
    pub index: usize,
    pub buffer: String,
    pub original_name: String,
}

impl InlineRenameState {
    pub fn new(index: usize, original_name: impl Into<String>) -> Self {
        let original_name = original_name.into();
        Self {
            index,
            buffer: original_name.clone(),
            original_name,
        }
    }

    pub fn commit(&self) -> Option<String> {
        let trimmed = self.buffer.trim();
        if trimmed.is_empty() || trimmed == self.original_name {
            None
        } else {
            Some(trimmed.to_owned())
        }
    }

    pub fn cancel(&mut self) {
        self.buffer = self.original_name.clone();
    }
}

/// Drag-select marquee geometry state.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MarqueeState {
    pub start_x: f32,
    pub start_y: f32,
    pub current_x: f32,
    pub current_y: f32,
    pub active: bool,
}

impl MarqueeState {
    pub fn start(&mut self, x: f32, y: f32) {
        self.start_x = x;
        self.start_y = y;
        self.current_x = x;
        self.current_y = y;
        self.active = true;
    }

    pub fn update(&mut self, x: f32, y: f32) {
        if self.active {
            self.current_x = x;
            self.current_y = y;
        }
    }

    pub fn finish(&mut self) {
        self.active = false;
    }

    pub fn normalized_rect(&self) -> (f32, f32, f32, f32) {
        let x0 = self.start_x.min(self.current_x);
        let y0 = self.start_y.min(self.current_y);
        let x1 = self.start_x.max(self.current_x);
        let y1 = self.start_y.max(self.current_y);
        (x0, y0, x1 - x0, y1 - y0)
    }

    pub fn intersects_rect(&self, x: f32, y: f32, width: f32, height: f32) -> bool {
        if !self.active {
            return false;
        }
        let (mx, my, mw, mh) = self.normalized_rect();
        x < mx + mw && x + width > mx && y < my + mh && y + height > my
    }
}

/// Human-readable file size using binary KiB/MiB/GiB units.
pub fn format_file_size(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let b = bytes as f64;
    if b < KIB {
        format!("{bytes} B")
    } else if b < MIB {
        format!("{:.1} KB", b / KIB)
    } else if b < GIB {
        format!("{:.1} MB", b / MIB)
    } else {
        format!("{:.1} GB", b / GIB)
    }
}

/// Human-readable modification time.
pub fn format_modified(time: Option<SystemTime>) -> String {
    match time {
        Some(t) => {
            let dt: DateTime<Utc> = t.into();
            dt.format("%Y-%m-%d %H:%M").to_string()
        }
        None => "—".to_owned(),
    }
}

fn entry_icon(entry: &FileEntry) -> IconName {
    if entry.kind == FileKind::Dir {
        return IconName::Folder;
    }
    let mime = entry.mime_hint.as_str();
    if mime.starts_with("image/") {
        IconName::Image
    } else if mime.starts_with("video/") {
        IconName::Video
    } else if mime.starts_with("audio/") {
        IconName::Headphones
    } else if mime.contains("zip")
        || mime.contains("gzip")
        || mime.contains("tar")
        || mime.contains("xz")
        || mime.contains("zstd")
    {
        IconName::FileArchive
    } else if mime.contains("rust")
        || mime.contains("json")
        || mime.contains("toml")
        || mime.contains("javascript")
        || mime.contains("python")
        || mime.contains("xml")
        || mime.contains("html")
        || mime.contains("css")
    {
        IconName::FileCode
    } else if mime.starts_with("text/") || mime == "application/pdf" {
        IconName::FileText
    } else {
        IconName::File
    }
}

fn list_columns() -> Vec<TableColumn> {
    vec![
        TableColumn::new("name", "Name")
            .width(ColumnWidth::Flex(1.0))
            .sortable(true),
        TableColumn::new("size", "Size")
            .width(ColumnWidth::Fixed(96.0))
            .align("right")
            .sortable(true),
        TableColumn::new("modified", "Modified")
            .width(ColumnWidth::Fixed(148.0))
            .align("right")
            .sortable(true),
    ]
}

fn table_sort_state(sort: SortOptions) -> SortState {
    let column_id = match sort.field {
        SortField::Name => "name",
        SortField::Size => "size",
        SortField::Modified => "modified",
        SortField::Type => "type",
    };
    let direction = match sort.direction {
        SortDirection::Asc => TableSortDirection::Ascending,
        SortDirection::Desc => TableSortDirection::Descending,
    };
    SortState {
        column_id: column_id.into(),
        direction,
    }
}

/// Click handler for a list/grid row: receives the row index and the
/// click event (inspect `click_count` for double-click).
pub type RowClickHandler = Rc<dyn Fn(usize, &ClickEvent, &mut Window, &mut gpui::App)>;
/// Right-click handler for a list/grid row.
pub type RowRightHandler = Rc<dyn Fn(usize, &MouseDownEvent, &mut Window, &mut gpui::App)>;
/// Sort handler invoked with the column's sort field.
pub type SortHandler = Rc<dyn Fn(SortField, &mut Window, &mut gpui::App)>;
/// Scroll handler invoked with a pixel delta (positive scrolls down).
pub type ScrollHandler = Rc<dyn Fn(f32, &mut Window, &mut gpui::App)>;

fn scroll_delta_px(delta: ScrollDelta, line_height_px: f32) -> f32 {
    match delta {
        ScrollDelta::Pixels(point) => -f32::from(point.y),
        ScrollDelta::Lines(point) => -point.y * line_height_px,
    }
}

fn list_row(
    index: usize,
    entry: &FileEntry,
    selected: &[usize],
    focused: Option<usize>,
    tokens: &Tokens,
    on_click: &RowClickHandler,
    on_right_click: &RowRightHandler,
) -> AnyElement {
    let is_selected = selected.contains(&index);
    let is_focused = focused == Some(index);
    let size_label = if entry.kind == FileKind::Dir {
        "Folder".to_owned()
    } else {
        format_file_size(entry.size)
    };
    let icon_ink = if entry.kind == FileKind::Dir {
        materials::to_rgba(tokens.colors.accent)
    } else {
        materials::to_rgba(tokens.colors.ink_2)
    };
    let click = on_click.clone();
    let right = on_right_click.clone();
    Row::new(format!("file-row-{index}"), entry.name.clone())
        .leading_icon(entry_icon(entry))
        .leading_icon_ink(icon_ink)
        .trailing_label(size_label)
        .trailing_hint(format_modified(entry.modified))
        .selected(is_selected || is_focused)
        .on_click(move |event, window, cx| click(index, event, window, cx))
        .on_right_click(move |event, window, cx| right(index, event, window, cx))
        .build(tokens)
}

#[expect(
    clippy::too_many_arguments,
    reason = "view renderer takes explicit virtualized viewport parameters"
)]
pub fn render_list_view(
    id: impl Into<gpui::SharedString>,
    entries: &[FileEntry],
    sort: SortOptions,
    selected: &[usize],
    focused: Option<usize>,
    scroll_offset_px: f32,
    viewport_height_px: f32,
    tokens: &Tokens,
    on_click: RowClickHandler,
    on_right_click: RowRightHandler,
    on_sort: SortHandler,
    on_scroll: ScrollHandler,
) -> AnyElement {
    let config = ViewConfig::default();
    let sort_state = table_sort_state(sort);
    let range = visible_row_range(
        entries.len(),
        config.row_height_px,
        viewport_height_px,
        scroll_offset_px,
        OVERSCAN_ROWS,
    );

    let mut header = div()
        .id(id.into())
        .flex()
        .items_center()
        .justify_between()
        .px(px(10.))
        .py(px(6.))
        .border_b_1()
        .border_color(materials::to_rgba(tokens.meniscus().paper.edge));
    for column in list_columns() {
        let sorted = sort_state.column_id == column.id;
        let field = match column.id.as_ref() {
            "name" => SortField::Name,
            "size" => SortField::Size,
            "modified" => SortField::Modified,
            _ => SortField::Type,
        };
        let handler = on_sort.clone();
        let header_el = sortable_header(column.label.clone(), sorted, sort_state.direction, || {});
        header = header.child(
            div()
                .id(format!("sort-{}", column.id))
                .on_click(move |_, window, cx| handler(field, window, cx))
                .child(header_el),
        );
    }

    let entries = Arc::new(entries.to_vec());
    let selected = Arc::new(selected.to_vec());
    let tokens = Arc::new(tokens.clone());
    let click = on_click.clone();
    let right = on_right_click.clone();
    let container = virtualized_container(range, move |index| match entries.get(index) {
        Some(entry) => list_row(index, entry, &selected, focused, &tokens, &click, &right),
        None => div().into_any_element(),
    });
    let row_height = config.row_height_px;
    div()
        .flex()
        .flex_col()
        .size_full()
        .child(header)
        .child(
            div()
                .flex_1()
                .min_h_0()
                .pt(px(4.))
                .on_scroll(move |event, window, cx| {
                    let delta = scroll_delta_px(event.delta, row_height);
                    on_scroll(delta, window, cx);
                })
                .child(container),
        )
        .into_any_element()
}

fn grid_cell(
    index: usize,
    entry: &FileEntry,
    selected: &[usize],
    focused: Option<usize>,
    tokens: &Tokens,
    on_click: &RowClickHandler,
    on_right_click: &RowRightHandler,
) -> AnyElement {
    let is_selected = selected.contains(&index);
    let is_focused = focused == Some(index);
    let icon_ink = if entry.kind == FileKind::Dir {
        materials::to_rgba(tokens.colors.accent)
    } else {
        materials::to_rgba(tokens.colors.ink_2)
    };
    let tile_bg = if is_selected || is_focused {
        materials::to_rgba(tokens.colors.selection)
    } else {
        materials::to_rgba(tokens.colors.paper_empty)
    };
    // Single label (the Row) and single tile surface: no duplicate
    // name child or border inside the leading tile.
    let tile = div()
        .flex()
        .items_center()
        .justify_center()
        .w(px(44.))
        .h(px(44.))
        .flex_shrink_0()
        .rounded(px(tokens.radii.button))
        .bg(tile_bg)
        .child(icons::sized_icon(entry_icon(entry), 24., icon_ink));
    let click = on_click.clone();
    let right = on_right_click.clone();
    let cell = Row::new(format!("file-cell-{index}"), entry.name.clone())
        .full_width(true)
        .leading(tile)
        .selected(is_selected || is_focused)
        .on_click(move |event, window, cx| click(index, event, window, cx))
        .on_right_click(move |event, window, cx| right(index, event, window, cx))
        .build(tokens);
    div()
        .w_full()
        .h(px(ViewConfig::default().cell_height_px))
        .overflow_hidden()
        .child(cell)
        .into_any_element()
}

#[expect(
    clippy::too_many_arguments,
    reason = "view renderer takes explicit virtualized viewport parameters"
)]
pub fn render_grid_view(
    id: impl Into<gpui::SharedString>,
    entries: &[FileEntry],
    selected: &[usize],
    focused: Option<usize>,
    viewport_width_px: f32,
    viewport_height_px: f32,
    scroll_offset_px: f32,
    tokens: &Tokens,
    on_click: RowClickHandler,
    on_right_click: RowRightHandler,
    on_scroll: ScrollHandler,
) -> AnyElement {
    let config = ViewConfig::default();
    let layout = compute_grid_layout(
        viewport_width_px,
        config.cell_width_px,
        config.cell_height_px,
        config.gap_px,
        entries.len(),
    );
    let range = visible_grid_range(layout, viewport_height_px, scroll_offset_px, OVERSCAN_ROWS);

    let entries = Arc::new(entries.to_vec());
    let selected = Arc::new(selected.to_vec());
    let tokens = Arc::new(tokens.clone());
    let click = on_click.clone();
    let right = on_right_click.clone();
    let container =
        virtualized_grid_viewport(range, layout, move |index| match entries.get(index) {
            Some(entry) => grid_cell(index, entry, &selected, focused, &tokens, &click, &right),
            None => div().into_any_element(),
        });
    let row_height = config.cell_height_px + config.gap_px;
    div()
        .id(id.into())
        .size_full()
        .p(px(4.))
        .on_scroll(move |event, window, cx| {
            let delta = scroll_delta_px(event.delta, row_height);
            on_scroll(delta, window, cx);
        })
        .child(container.into_any_element())
        .into_any_element()
}

pub fn navigate_view_list(count: usize, current: Option<usize>, key: NavKey) -> Option<usize> {
    navigate_list_index(current, key, count, LIST_PAGE_SIZE)
}

pub fn navigate_view_grid(
    layout: GridLayout,
    current: Option<usize>,
    key: GridNavKey,
) -> Option<usize> {
    navigate_grid_index(current, key, layout, GRID_PAGE_ROWS)
}

pub fn type_ahead_match(entries: &[FileEntry], ch: char, current: Option<usize>) -> Option<usize> {
    if entries.is_empty() {
        return None;
    }
    let needle = ch.to_ascii_lowercase();
    let start = current.map_or(0, |index| index.saturating_add(1) % entries.len());
    for offset in 0..entries.len() {
        let index = (start + offset) % entries.len();
        if let Some(first) = entries[index].name.chars().next()
            && first.to_ascii_lowercase() == needle
        {
            return Some(index);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::Duration;

    fn entry(name: &str, size: u64) -> FileEntry {
        FileEntry {
            path: PathBuf::from(format!("/tmp/{name}")),
            name: name.to_owned(),
            kind: FileKind::File,
            size,
            modified: None,
            is_hidden: false,
            is_symlink: false,
            symlink_target: None,
            mime_hint: "text/plain".to_owned(),
        }
    }

    #[test]
    fn file_size_formats_units() {
        assert_eq!(format_file_size(0), "0 B");
        assert_eq!(format_file_size(512), "512 B");
        assert_eq!(format_file_size(2048), "2.0 KB");
        assert_eq!(format_file_size(2 * 1024 * 1024), "2.0 MB");
        assert_eq!(format_file_size(3 * 1024 * 1024 * 1024), "3.0 GB");
    }

    #[test]
    fn modified_formats_and_missing() {
        assert_eq!(format_modified(None), "—");
        assert_eq!(
            format_modified(Some(SystemTime::UNIX_EPOCH + Duration::from_secs(3600))),
            "1970-01-01 01:00"
        );
    }

    #[test]
    fn view_defaults() {
        assert_eq!(ViewMode::default(), ViewMode::List);
        let config = ViewConfig::default();
        assert!(config.row_height_px > 0.0);
        assert!(config.cell_width_px > 0.0);
        assert!(config.cell_height_px > 0.0);
        assert!(config.gap_px >= 0.0);
    }

    #[test]
    fn visible_row_range_clamps_to_total() {
        let range = visible_row_range(5, 20.0, 100.0, 0.0, 3);
        assert_eq!(range.start, 0);
        assert_eq!(range.end, 5);
        let range = visible_row_range(5, 20.0, 100.0, 10_000.0, 3);
        assert_eq!(range.start, 2);
        assert_eq!(range.end, 5);
        let range = visible_row_range(0, 20.0, 100.0, 0.0, 3);
        assert_eq!(range.start, 0);
        assert_eq!(range.end, 0);
    }

    #[test]
    fn visible_grid_range_clamps_to_total() {
        let layout = compute_grid_layout(400.0, 100.0, 40.0, 8.0, 6);
        let range = visible_grid_range(layout, 100.0, 0.0, 3);
        assert_eq!(range.start, 0);
        assert_eq!(range.end, layout.rows);
        let range = visible_grid_range(layout, 100.0, 10_000.0, 3);
        assert_eq!(range.start, 0);
        assert_eq!(range.end, layout.rows);
    }

    #[test]
    fn list_navigation_clamps() {
        assert_eq!(navigate_view_list(0, None, NavKey::Down), None);
        assert_eq!(navigate_view_list(3, None, NavKey::Down), Some(1));
        assert_eq!(navigate_view_list(3, Some(0), NavKey::Up), Some(0));
        assert_eq!(navigate_view_list(3, Some(2), NavKey::Down), Some(2));
        assert_eq!(navigate_view_list(3, Some(1), NavKey::End), Some(2));
        assert_eq!(navigate_view_list(3, Some(1), NavKey::Home), Some(0));
    }

    #[test]
    fn grid_navigation_moves_by_columns() {
        let layout = compute_grid_layout(400.0, 100.0, 40.0, 8.0, 9);
        assert_eq!(layout.columns, 3);
        assert_eq!(navigate_view_grid(layout, None, GridNavKey::Right), Some(1));
        assert_eq!(
            navigate_view_grid(layout, Some(0), GridNavKey::Left),
            Some(0)
        );
        assert_eq!(
            navigate_view_grid(layout, Some(0), GridNavKey::Down),
            Some(layout.columns)
        );
        assert_eq!(
            navigate_view_grid(layout, Some(layout.columns), GridNavKey::Up),
            Some(0)
        );
        assert_eq!(
            navigate_view_grid(layout, Some(0), GridNavKey::End),
            Some(8)
        );
        assert_eq!(
            navigate_view_grid(layout, Some(8), GridNavKey::Right),
            Some(8)
        );
    }

    #[test]
    fn type_ahead_matches_and_wraps() {
        let entries = vec![
            entry("alpha", 1),
            entry("beta", 1),
            entry("apricot", 1),
            entry("Gamma", 1),
        ];
        assert_eq!(type_ahead_match(&entries, 'a', None), Some(0));
        assert_eq!(type_ahead_match(&entries, 'a', Some(0)), Some(2));
        assert_eq!(type_ahead_match(&entries, 'a', Some(2)), Some(0));
        assert_eq!(type_ahead_match(&entries, 'g', Some(2)), Some(3));
        assert_eq!(type_ahead_match(&entries, 'z', None), None);
        assert!(type_ahead_match(&[], 'a', None).is_none());
    }

    #[test]
    fn rename_commit_returns_trimmed_change_only() {
        let mut rename = InlineRenameState::new(1, "notes.txt");
        assert_eq!(rename.commit(), None);
        rename.buffer = "   ".to_owned();
        assert_eq!(rename.commit(), None);
        rename.buffer = "  renamed.txt  ".to_owned();
        assert_eq!(rename.commit(), Some("renamed.txt".to_owned()));
    }

    #[test]
    fn rename_cancel_restores_original() {
        let mut rename = InlineRenameState::new(0, "draft.md");
        rename.buffer = "other.md".to_owned();
        rename.cancel();
        assert_eq!(rename.buffer, "draft.md");
    }

    #[test]
    fn marquee_normalizes_any_drag_direction() {
        let mut marquee = MarqueeState::default();
        marquee.start(100.0, 80.0);
        marquee.update(20.0, 30.0);
        assert_eq!(marquee.normalized_rect(), (20.0, 30.0, 80.0, 50.0));
        marquee.finish();
        assert!(!marquee.active);
    }

    #[test]
    fn marquee_intersects_only_overlapping_rects() {
        let mut marquee = MarqueeState::default();
        assert!(!marquee.intersects_rect(0.0, 0.0, 10.0, 10.0));
        marquee.start(10.0, 10.0);
        marquee.update(50.0, 50.0);
        assert!(marquee.intersects_rect(40.0, 40.0, 20.0, 20.0));
        assert!(!marquee.intersects_rect(60.0, 60.0, 10.0, 10.0));
    }
}
