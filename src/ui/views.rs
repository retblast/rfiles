//! Virtualized list and grid views over a directory listing.
//!
//! Both views render only the rows or cells in the visible range and
//! delegate geometry, navigation, and selection state to
//! `meniscus_ui::table` and `meniscus_ui::grid`. Rows are built with
//! `meniscus_ui::row::Row`; no clickable elements are hand-rolled here.

use std::sync::Arc;
use std::time::SystemTime;

use chrono::{DateTime, Utc};
use gpui::{AnyElement, IntoElement, div, prelude::*};
use meniscus_core::theme::Tokens;
use meniscus_ui::grid::{
    GridLayout, GridNavKey, compute_grid_layout, navigate_grid_index, virtualized_grid_viewport,
    visible_grid_range,
};
use meniscus_ui::row::Row;
use meniscus_ui::table::{
    NavKey, SortDirection, SortState, TableColumn, navigate_list_index, sortable_header,
    virtualized_container, visible_row_range,
};

use crate::fs::entry::FileEntry;
use crate::fs::sort::{SortDirection as FsSortDirection, SortField, SortOptions};

/// Overscan rows rendered beyond the viewport on each side.
const OVERSCAN_ROWS: usize = 3;
/// Page size used by [`navigate_view_list`] when no viewport is known.
const LIST_PAGE_SIZE: usize = 10;
/// Page size, in grid rows, used by [`navigate_view_grid`].
const GRID_PAGE_ROWS: usize = 1;

/// Layout mode for the file browser.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ViewMode {
    #[default]
    List,
    Grid,
}

/// Pixel geometry for the list and grid views.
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
            row_height_px: 28.0,
            cell_width_px: 120.0,
            cell_height_px: 96.0,
            gap_px: 8.0,
        }
    }
}

/// State for an inline rename being edited in a list or grid row.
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

    /// Return the trimmed new name when it differs from the original.
    pub fn commit(&mut self) -> Option<String> {
        let trimmed = self.buffer.trim().to_owned();
        if trimmed.is_empty() || trimmed == self.original_name {
            None
        } else {
            Some(trimmed)
        }
    }

    /// Discard edits and restore the buffer to the original name.
    pub fn cancel(&mut self) {
        self.buffer = self.original_name.clone();
    }
}

/// State for a rubber-band (marquee) selection drag.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MarqueeState {
    pub start_x: f32,
    pub start_y: f32,
    pub current_x: f32,
    pub current_y: f32,
    pub active: bool,
}

impl MarqueeState {
    pub fn start(x: f32, y: f32) -> Self {
        Self {
            start_x: x,
            start_y: y,
            current_x: x,
            current_y: y,
            active: true,
        }
    }

    pub fn update(&mut self, x: f32, y: f32) {
        if self.active {
            self.current_x = x;
            self.current_y = y;
        }
    }

    /// End the drag and return the normalized rectangle.
    pub fn finish(&mut self) -> (f32, f32, f32, f32) {
        self.active = false;
        self.normalized_rect()
    }

    /// Return `(min_x, min_y, width, height)` regardless of drag direction.
    pub fn normalized_rect(&self) -> (f32, f32, f32, f32) {
        let x = self.start_x.min(self.current_x);
        let y = self.start_y.min(self.current_y);
        (
            x,
            y,
            (self.start_x - self.current_x).abs(),
            (self.start_y - self.current_y).abs(),
        )
    }

    /// Whether the normalized rectangle overlaps `(x, y, width, height)`.
    pub fn intersects_rect(&self, x: f32, y: f32, width: f32, height: f32) -> bool {
        let (min_x, min_y, rect_width, rect_height) = self.normalized_rect();
        min_x < x + width && x < min_x + rect_width && min_y < y + height && y < min_y + rect_height
    }
}

/// Format a byte count as a human-readable size using 1024-based units.
pub fn format_file_size(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// Format a modification time as `YYYY-MM-DD HH:MM`, or an em dash when absent.
pub fn format_modified(time: Option<SystemTime>) -> String {
    match time {
        Some(time) => {
            let date_time = DateTime::<Utc>::from(time);
            date_time.format("%Y-%m-%d %H:%M").to_string()
        }
        None => "—".to_owned(),
    }
}

/// Map the filesystem sort options onto the table sort state.
fn table_sort_state(sort: SortOptions) -> SortState {
    let column_id = match sort.field {
        SortField::Name => "name",
        SortField::Size => "size",
        SortField::Modified => "modified",
        SortField::Type => "type",
    };
    SortState {
        column_id: column_id.into(),
        direction: match sort.direction {
            FsSortDirection::Asc => SortDirection::Ascending,
            FsSortDirection::Desc => SortDirection::Descending,
        },
    }
}

/// Column definitions for the list view, in display order.
fn list_columns() -> Vec<TableColumn> {
    vec![
        TableColumn::new("name", "Name").sortable(true),
        TableColumn::new("size", "Size")
            .sortable(true)
            .align("right")
            .width(meniscus_ui::table::ColumnWidth::Fixed(96.0)),
        TableColumn::new("modified", "Modified")
            .sortable(true)
            .align("right")
            .width(meniscus_ui::table::ColumnWidth::Fixed(140.0)),
        TableColumn::new("type", "Type")
            .sortable(true)
            .width(meniscus_ui::table::ColumnWidth::Fixed(96.0)),
    ]
}

/// Build one list row for the entry at `index`.
fn list_row(
    index: usize,
    entry: &FileEntry,
    selected: &[usize],
    focused: Option<usize>,
    tokens: &Tokens,
) -> AnyElement {
    let is_selected = selected.contains(&index);
    Row::new(format!("list-row-{index}"), entry.name.clone())
        .selected(is_selected)
        .secondary(format_file_size(entry.size))
        .trailing_label(format_modified(entry.modified))
        .aria_selected(is_selected || focused == Some(index))
        .build(tokens)
}

/// Render the virtualized list view with a sortable header.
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

    let mut header = div().id(id.into()).flex().items_center().gap_2();
    for column in list_columns() {
        let sorted = sort_state.column_id == column.id;
        header = header.child(sortable_header(
            column.label.clone(),
            sorted,
            sort_state.direction,
            || {},
        ));
    }

    let entries = Arc::new(entries.to_vec());
    let selected = Arc::new(selected.to_vec());
    let tokens = Arc::new(tokens.clone());
    let container = virtualized_container(range, move |index| match entries.get(index) {
        Some(entry) => list_row(index, entry, &selected, focused, &tokens),
        None => div().into_any_element(),
    });

    div()
        .flex_col()
        .child(header)
        .child(container.into_any_element())
        .into_any_element()
}

/// Build one grid cell for the entry at `index`.
fn grid_cell(
    index: usize,
    entry: &FileEntry,
    selected: &[usize],
    focused: Option<usize>,
    tokens: &Tokens,
) -> AnyElement {
    let is_selected = selected.contains(&index);
    Row::new(format!("grid-cell-{index}"), entry.name.clone())
        .selected(is_selected)
        .secondary(format_file_size(entry.size))
        .aria_selected(is_selected || focused == Some(index))
        .build(tokens)
}

/// Render the virtualized grid view.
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
    let container =
        virtualized_grid_viewport(range, layout, move |index| match entries.get(index) {
            Some(entry) => grid_cell(index, entry, &selected, focused, &tokens),
            None => div().into_any_element(),
        });

    div()
        .id(id.into())
        .child(container.into_any_element())
        .into_any_element()
}

/// Move the list focus by `key`, clamped to `0..count`.
pub fn navigate_view_list(count: usize, current: Option<usize>, key: NavKey) -> Option<usize> {
    navigate_list_index(current, key, count, LIST_PAGE_SIZE)
}

/// Move the grid focus by `key`, clamped to the layout's item count.
pub fn navigate_view_grid(
    layout: GridLayout,
    current: Option<usize>,
    key: GridNavKey,
) -> Option<usize> {
    navigate_grid_index(current, key, layout, GRID_PAGE_ROWS)
}

/// Find the next entry whose name starts with `ch` (case-insensitive),
/// searching from after `current` and wrapping once. Returns `None` when
/// there is no match or the listing is empty.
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

    fn entry(name: &str, size: u64) -> FileEntry {
        FileEntry {
            path: PathBuf::from(name),
            name: name.to_owned(),
            kind: crate::fs::entry::FileKind::File,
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
        assert_eq!(format_file_size(1023), "1023 B");
        assert_eq!(format_file_size(1024), "1.0 KB");
        assert_eq!(format_file_size(1536), "1.5 KB");
        assert_eq!(format_file_size(1024 * 1024), "1.0 MB");
        assert_eq!(format_file_size(1024 * 1024 * 1024), "1.0 GB");
        assert_eq!(format_file_size(1024u64 * 1024 * 1024 * 1024), "1.0 TB");
    }

    #[test]
    fn modified_formats_and_missing() {
        assert_eq!(format_modified(None), "—");
        assert_eq!(
            format_modified(Some(SystemTime::UNIX_EPOCH)),
            "1970-01-01 00:00"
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
    fn rename_commit_returns_trimmed_change_only() {
        let mut state = InlineRenameState::new(2, "notes.md");
        assert_eq!(state.commit(), None);
        state.buffer = "  renamed.md  ".to_owned();
        assert_eq!(state.commit(), Some("renamed.md".to_owned()));
        state.buffer = "   ".to_owned();
        assert_eq!(state.commit(), None);
    }

    #[test]
    fn rename_cancel_restores_original() {
        let mut state = InlineRenameState::new(0, "a.txt");
        state.buffer = "b.txt".to_owned();
        state.cancel();
        assert_eq!(state.buffer, "a.txt");
        assert_eq!(state.commit(), None);
    }

    #[test]
    fn marquee_normalizes_any_drag_direction() {
        let mut marquee = MarqueeState::start(10.0, 20.0);
        assert!(marquee.active);
        marquee.update(4.0, 30.0);
        assert_eq!(marquee.normalized_rect(), (4.0, 20.0, 6.0, 10.0));
        assert_eq!(marquee.finish(), (4.0, 20.0, 6.0, 10.0));
        assert!(!marquee.active);
        marquee.update(100.0, 100.0);
        assert_eq!(marquee.normalized_rect(), (4.0, 20.0, 6.0, 10.0));
    }

    #[test]
    fn marquee_intersects_only_overlapping_rects() {
        let mut marquee = MarqueeState::start(0.0, 0.0);
        marquee.update(10.0, 10.0);
        assert!(marquee.intersects_rect(5.0, 5.0, 2.0, 2.0));
        assert!(!marquee.intersects_rect(10.0, 0.0, 5.0, 5.0));
        assert!(!marquee.intersects_rect(20.0, 20.0, 5.0, 5.0));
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
}
