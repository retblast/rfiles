use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use gpui::{
    AnyElement, App, Context, FocusHandle, IntoElement, SharedString, Window, div, prelude::*, px,
};
use meniscus_core::theme::Tokens;
use meniscus_ui::app::{AppConfig, AppContext, AppHost, MeniscusApp, run_app};
use meniscus_ui::button;
use meniscus_ui::compositor;
use meniscus_ui::controls;
use meniscus_ui::icons::{self, IconName};
use meniscus_ui::materials;
use meniscus_ui::menu::MenuState;
use meniscus_ui::panel;
use meniscus_ui::toast::{ToastData, toast_card};

use crate::fs::bookmarks::{self, Bookmark};
use crate::fs::entry::{self, FileEntry};
use crate::fs::mime;
use crate::fs::search::{SearchHandle, SearchQuery};
use crate::fs::sort::{self, SortDirection, SortField, SortOptions};
use crate::fs::volumes::{self, Volume};
use crate::fs::watcher::DirWatcher;
use crate::ops::conflict::ConflictPolicy;
use crate::ops::engine::{self, OpHandle, OpJob};
use crate::ui::dnd::{self, DragPayload};
use crate::ui::menus;
use crate::ui::preview::{self, PreviewState};
use crate::ui::sidebar;
use crate::ui::thumbs::{ThumbCache, ThumbKey};
use crate::ui::views::{self, ViewMode};

/// Dedicated focus handles for toolbar icon buttons.
pub struct BrowserFocusHandles {
    pub back: FocusHandle,
    pub forward: FocusHandle,
    pub up: FocusHandle,
    pub view_toggle: FocusHandle,
    pub new_tab: FocusHandle,
    pub hidden_toggle: FocusHandle,
}

impl BrowserFocusHandles {
    pub fn new(cx: &mut App) -> Self {
        Self {
            back: cx.focus_handle(),
            forward: cx.focus_handle(),
            up: cx.focus_handle(),
            view_toggle: cx.focus_handle(),
            new_tab: cx.focus_handle(),
            hidden_toggle: cx.focus_handle(),
        }
    }
}

/// State for a single open folder tab.
#[derive(Clone, Debug)]
pub struct BrowserTab {
    pub id: u64,
    pub title: String,
    pub dir: PathBuf,
    pub history: Vec<PathBuf>,
    pub history_index: usize,
    pub entries: Vec<FileEntry>,
    pub selected_indices: Vec<usize>,
    pub focused_index: Option<usize>,
    pub scroll_offset_px: f32,
}

impl BrowserTab {
    pub fn new(id: u64, dir: PathBuf) -> Self {
        let title = dir_title(&dir);
        Self {
            id,
            title,
            history: vec![dir.clone()],
            history_index: 0,
            dir,
            entries: Vec::new(),
            selected_indices: Vec::new(),
            focused_index: None,
            scroll_offset_px: 0.0,
        }
    }

    pub fn can_go_back(&self) -> bool {
        self.history_index > 0
    }

    pub fn can_go_forward(&self) -> bool {
        self.history_index + 1 < self.history.len()
    }

    pub fn selected_paths(&self) -> Vec<PathBuf> {
        self.selected_indices
            .iter()
            .filter_map(|idx| self.entries.get(*idx).map(|e| e.path.clone()))
            .collect()
    }

    pub fn focused_entry(&self) -> Option<&FileEntry> {
        self.focused_index.and_then(|idx| self.entries.get(idx))
    }
}

/// Breadcrumb vs editable `Ctrl+L` path bar state.
#[derive(Clone, Debug)]
pub struct PathBarState {
    pub editing: bool,
    pub buffer: String,
}

impl PathBarState {
    pub fn new(dir: &Path) -> Self {
        Self {
            editing: false,
            buffer: dir.display().to_string(),
        }
    }

    pub fn begin_edit(&mut self, current_dir: &Path) {
        self.editing = true;
        self.buffer = current_dir.display().to_string();
    }

    pub fn cancel_edit(&mut self, current_dir: &Path) {
        self.editing = false;
        self.buffer = current_dir.display().to_string();
    }

    pub fn sync_dir(&mut self, current_dir: &Path) {
        if !self.editing {
            self.buffer = current_dir.display().to_string();
        }
    }
}

/// Shared file browser view powering both normal mode and `--picker` mode 1:1.
pub struct FileBrowserView {
    pub tabs: Vec<BrowserTab>,
    pub active_tab: usize,
    pub next_tab_id: u64,
    pub view_mode: ViewMode,
    pub sort: SortOptions,
    pub show_hidden: bool,
    pub path_bar: PathBarState,
    pub search_query: String,
    pub preview: PreviewState,
    pub bookmarks: Vec<Bookmark>,
    pub volumes: Vec<Volume>,
    pub menu_open: bool,
    pub menu_state: MenuState,
    pub drag_payload: Option<DragPayload>,
    pub drop_hover_path: Option<PathBuf>,
    pub status_message: Option<String>,
    pub error_message: Option<String>,
    pub thumb_cache: ThumbCache,
    watcher: Option<DirWatcher>,
    active_search: Option<SearchHandle>,
    active_op: Option<OpHandle>,
    focus_handles: Option<BrowserFocusHandles>,
}

impl FileBrowserView {
    pub fn new(initial_dir: Option<PathBuf>) -> Self {
        let dir = initial_dir.unwrap_or_else(default_start_dir);
        let mut tab = BrowserTab::new(1, dir.clone());
        let cancel = AtomicBool::new(false);
        let sort_opts = SortOptions {
            field: SortField::Name,
            direction: SortDirection::Asc,
            dirs_first: true,
        };
        let error_message = match entry::read_dir_sync(&dir, false, &cancel) {
            Ok(mut listing) => {
                sort::sort_entries(&mut listing.entries, sort_opts);
                tab.entries = listing.entries;
                if !tab.entries.is_empty() {
                    tab.focused_index = Some(0);
                }
                None
            }
            Err(err) => Some(err.to_string()),
        };

        let mut loaded_bookmarks = bookmarks::default_xdg_places();
        if let Ok(extra) = bookmarks::load_bookmarks() {
            for item in extra {
                if !loaded_bookmarks.iter().any(|b| b.path == item.path) {
                    loaded_bookmarks.push(item);
                }
            }
        }
        let loaded_volumes = volumes::list_volumes().unwrap_or_default();
        let watcher = DirWatcher::new(dir.clone(), Duration::from_millis(750)).ok();

        Self {
            tabs: vec![tab],
            active_tab: 0,
            next_tab_id: 2,
            view_mode: ViewMode::default(),
            sort: sort_opts,
            show_hidden: false,
            path_bar: PathBarState::new(&dir),
            search_query: String::new(),
            preview: PreviewState::default(),
            bookmarks: loaded_bookmarks,
            volumes: loaded_volumes,
            menu_open: false,
            menu_state: MenuState::default(),
            drag_payload: None,
            drop_hover_path: None,
            status_message: None,
            error_message,
            thumb_cache: ThumbCache::new(128, 32 * 1024 * 1024),
            watcher,
            active_search: None,
            active_op: None,
            focus_handles: None,
        }
    }

    /// Auto-hide the tab strip when only one folder tab is open.
    pub fn show_tab_strip(&self) -> bool {
        self.tabs.len() > 1
    }

    pub fn active_tab(&self) -> Option<&BrowserTab> {
        self.tabs.get(self.active_tab)
    }

    pub fn active_tab_mut(&mut self) -> Option<&mut BrowserTab> {
        self.tabs.get_mut(self.active_tab)
    }

    pub fn current_dir(&self) -> PathBuf {
        self.active_tab()
            .map_or_else(default_start_dir, |t| t.dir.clone())
    }

    pub fn new_tab(&mut self, dir: PathBuf) {
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let tab = BrowserTab::new(id, dir);
        self.tabs.push(tab);
        self.active_tab = self.tabs.len().saturating_sub(1);
        self.refresh_active_tab();
    }

    pub fn close_tab(&mut self, index: usize) {
        if self.tabs.len() <= 1 || index >= self.tabs.len() {
            return;
        }
        self.tabs.remove(index);
        if self.active_tab >= self.tabs.len() {
            self.active_tab = self.tabs.len().saturating_sub(1);
        }
        let dir = self.current_dir();
        self.path_bar.sync_dir(&dir);
    }

    pub fn navigate_to(&mut self, dir: PathBuf) {
        if let Some(tab) = self.active_tab_mut() {
            if tab.history_index + 1 < tab.history.len() {
                tab.history.truncate(tab.history_index + 1);
            }
            tab.history.push(dir.clone());
            tab.history_index = tab.history.len().saturating_sub(1);
            tab.dir = dir.clone();
            tab.title = dir_title(&dir);
            tab.selected_indices.clear();
            tab.focused_index = None;
            tab.scroll_offset_px = 0.0;
        }
        self.path_bar.sync_dir(&dir);
        if let Some(prev) = self.watcher.take() {
            prev.stop();
        }
        self.watcher = DirWatcher::new(dir, Duration::from_millis(750)).ok();
        self.refresh_active_tab();
    }

    pub fn go_back(&mut self) -> bool {
        let target = if let Some(tab) = self.active_tab_mut() {
            if !tab.can_go_back() {
                return false;
            }
            tab.history_index -= 1;
            let dir = tab.history[tab.history_index].clone();
            tab.dir = dir.clone();
            tab.title = dir_title(&dir);
            tab.selected_indices.clear();
            tab.focused_index = None;
            Some(dir)
        } else {
            None
        };
        if let Some(dir) = target {
            self.path_bar.sync_dir(&dir);
            self.refresh_active_tab();
            true
        } else {
            false
        }
    }

    pub fn go_forward(&mut self) -> bool {
        let target = if let Some(tab) = self.active_tab_mut() {
            if !tab.can_go_forward() {
                return false;
            }
            tab.history_index += 1;
            let dir = tab.history[tab.history_index].clone();
            tab.dir = dir.clone();
            tab.title = dir_title(&dir);
            tab.selected_indices.clear();
            tab.focused_index = None;
            Some(dir)
        } else {
            None
        };
        if let Some(dir) = target {
            self.path_bar.sync_dir(&dir);
            self.refresh_active_tab();
            true
        } else {
            false
        }
    }

    pub fn go_up(&mut self) -> bool {
        let parent = self
            .active_tab()
            .and_then(|t| t.dir.parent().map(Path::to_path_buf));
        if let Some(dir) = parent {
            self.navigate_to(dir);
            true
        } else {
            false
        }
    }

    pub fn toggle_view_mode(&mut self) {
        self.view_mode = match self.view_mode {
            ViewMode::List => ViewMode::Grid,
            ViewMode::Grid => ViewMode::List,
        };
    }

    pub fn toggle_hidden(&mut self) {
        self.show_hidden = !self.show_hidden;
        self.refresh_active_tab();
    }

    pub fn select_all(&mut self) {
        if let Some(tab) = self.active_tab_mut() {
            tab.selected_indices = (0..tab.entries.len()).collect();
        }
    }

    pub fn toggle_preview_for_selected(&mut self) {
        if self.preview.open {
            self.preview.close();
            return;
        }
        if let Some(entry) = self.active_tab().and_then(BrowserTab::focused_entry) {
            let path = entry.path.clone();
            let generation = self.preview.open(path.clone());
            let _ = preview::spawn_preview_load(path, generation);
        }
    }

    pub fn start_search(&mut self, pattern: impl Into<String>) {
        let pattern = pattern.into();
        self.search_query = pattern.clone();
        if let Some(prev) = self.active_search.take() {
            prev.cancel();
        }
        if pattern.is_empty() {
            self.refresh_active_tab();
            return;
        }
        let query = SearchQuery {
            root: self.current_dir(),
            pattern,
            include_hidden: self.show_hidden,
            max_results: 500,
        };
        match SearchHandle::start(query) {
            Ok(handle) => {
                self.active_search = Some(handle);
                self.status_message = Some("Searching...".to_owned());
            }
            Err(err) => {
                self.error_message = Some(err.to_string());
            }
        }
    }

    pub fn start_op(&mut self, job: OpJob) {
        let handle = engine::spawn_op(job, ConflictPolicy::default());
        self.active_op = Some(handle);
        self.status_message = Some("Operation started...".to_owned());
    }

    pub fn cancel_active_op(&mut self) {
        if let Some(op) = self.active_op.take() {
            op.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            self.status_message = Some("Operation cancelled".to_owned());
        }
    }

    pub fn cycle_sort_field(&mut self) {
        self.sort.field = match self.sort.field {
            SortField::Name => SortField::Size,
            SortField::Size => SortField::Modified,
            SortField::Modified => SortField::Type,
            SortField::Type => SortField::Name,
        };
        self.refresh_active_tab();
    }

    pub fn save_current_bookmark(&mut self) {
        let dir = self.current_dir();
        let label = dir_title(&dir);
        if !self.bookmarks.iter().any(|b| b.path == dir) {
            self.bookmarks.push(Bookmark { label, path: dir });
        }
        if let Err(err) = bookmarks::save_bookmarks(&self.bookmarks) {
            self.error_message = Some(err.to_string());
        } else {
            self.status_message = Some("Bookmark saved".to_owned());
        }
    }

    pub fn handle_menu_action(&mut self, action: menus::FileMenuAction) {
        let selected = self
            .active_tab()
            .map_or_else(Vec::new, BrowserTab::selected_paths);
        let first = selected.first().cloned();
        match action {
            menus::FileMenuAction::Open => {
                if let Some(path) = first {
                    if path.is_dir() {
                        self.navigate_to(path);
                    } else {
                        self.toggle_preview_for_selected();
                    }
                }
            }
            menus::FileMenuAction::OpenWith(app_id) => {
                self.status_message = Some(format!("Open with {app_id}"));
            }
            menus::FileMenuAction::NewFolder => {
                self.start_op(OpJob::Mkdir {
                    path: self.current_dir().join("New Folder"),
                });
            }
            menus::FileMenuAction::Rename => {
                if let Some(src) = first {
                    let dst = src.with_file_name("renamed");
                    self.start_op(OpJob::Rename { src, dst });
                }
            }
            menus::FileMenuAction::Duplicate => {
                if let Some(src) = first {
                    self.start_op(OpJob::Duplicate { src });
                }
            }
            menus::FileMenuAction::Copy => {
                if let Some(src) = first {
                    let dst = self.current_dir().join(
                        src.file_name()
                            .unwrap_or_else(|| std::ffi::OsStr::new("copy")),
                    );
                    self.start_op(OpJob::Copy { src, dst });
                }
            }
            menus::FileMenuAction::Cut => {
                self.drag_payload = Some(DragPayload {
                    paths: selected,
                    is_move: true,
                });
            }
            menus::FileMenuAction::Paste => {
                if let Some(payload) = self.drag_payload.take()
                    && let Some(src) = payload.paths.first().cloned()
                {
                    let dst = self.current_dir().join(
                        src.file_name()
                            .unwrap_or_else(|| std::ffi::OsStr::new("item")),
                    );
                    if payload.is_move {
                        self.start_op(OpJob::Move { src, dst });
                    } else {
                        self.start_op(OpJob::Copy { src, dst });
                    }
                }
            }
            menus::FileMenuAction::MoveToTrash => {
                if let Some(path) = first {
                    self.start_op(OpJob::Trash { path });
                }
            }
            menus::FileMenuAction::DeletePermanent => {
                if let Some(path) = first {
                    self.start_op(OpJob::Delete { path });
                }
            }
            menus::FileMenuAction::Properties => {
                self.toggle_preview_for_selected();
            }
        }
    }

    pub fn apply_sidebar_selection(&mut self, selection: sidebar::SidebarSelection) {
        if let Some(path) = selection.path() {
            self.navigate_to(path);
        }
    }

    pub fn handle_key(&mut self, key: &str, ctrl: bool, alt: bool) -> bool {
        match (ctrl, alt, key) {
            (false, false, " ") => {
                self.toggle_preview_for_selected();
                true
            }
            (false, false, "escape") if self.preview.open => {
                self.preview.close();
                true
            }
            (false, false, "escape") if self.path_bar.editing => {
                let dir = self.current_dir();
                self.path_bar.cancel_edit(&dir);
                true
            }
            (false, false, "escape") if self.active_op.is_some() => {
                self.cancel_active_op();
                true
            }
            (true, false, "l") => {
                let dir = self.current_dir();
                self.path_bar.begin_edit(&dir);
                true
            }
            (true, false, "a") => {
                self.select_all();
                true
            }
            (true, false, "h") => {
                self.toggle_hidden();
                true
            }
            (true, false, "t") => {
                let dir = self.current_dir();
                self.new_tab(dir);
                true
            }
            (true, false, "w") => {
                self.close_tab(self.active_tab);
                true
            }
            (true, false, "f") => {
                self.start_search(self.search_query.clone());
                true
            }
            (true, false, "d") => {
                self.save_current_bookmark();
                true
            }
            (false, true, "left") => self.go_back(),
            (false, true, "right") => self.go_forward(),
            (false, true, "up") => self.go_up(),
            (true, false, "1") => {
                self.toggle_view_mode();
                true
            }
            (true, false, "s") => {
                self.cycle_sort_field();
                true
            }
            (false, false, "delete") => {
                self.handle_menu_action(menus::FileMenuAction::MoveToTrash);
                true
            }
            (false, false, "f2") => {
                self.handle_menu_action(menus::FileMenuAction::Rename);
                true
            }
            (true, false, "c") => {
                self.handle_menu_action(menus::FileMenuAction::Copy);
                true
            }
            (true, false, "x") => {
                self.handle_menu_action(menus::FileMenuAction::Cut);
                true
            }
            (true, false, "v") => {
                self.handle_menu_action(menus::FileMenuAction::Paste);
                true
            }
            (true, false, "n") => {
                self.handle_menu_action(menus::FileMenuAction::NewFolder);
                true
            }
            _ => false,
        }
    }

    pub fn refresh_active_tab(&mut self) {
        let dir = self.current_dir();
        let show_hidden = self.show_hidden;
        let sort_opts = self.sort;
        let cancel = AtomicBool::new(false);
        match entry::read_dir_sync(&dir, show_hidden, &cancel) {
            Ok(mut listing) => {
                sort::sort_entries(&mut listing.entries, sort_opts);
                if let Some(tab) = self.active_tab_mut() {
                    tab.entries = listing.entries;
                    if tab.focused_index.is_none() && !tab.entries.is_empty() {
                        tab.focused_index = Some(0);
                    }
                }
                self.error_message = None;
            }
            Err(err) => {
                self.error_message = Some(err.to_string());
            }
        }
        if let Some(tab) = self.active_tab()
            && let Some(first) = tab.entries.first()
            && let Some(key) = ThumbKey::from_path(first.path.clone(), 128)
        {
            let _ = self.thumb_cache.get(&key);
        }
    }

    pub fn poll_watcher(&mut self) {
        let changed = self
            .watcher
            .as_ref()
            .is_some_and(|w| w.refresh_rx().try_recv().is_ok());
        if changed {
            self.refresh_active_tab();
        }
    }

    pub fn render_browser(
        &mut self,
        tokens: &Tokens,
        _window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        self.poll_watcher();
        if self.focus_handles.is_none() {
            self.focus_handles = Some(BrowserFocusHandles::new(cx));
        }
        if let Some(op) = &self.active_op {
            while let Ok(progress) = op.progress.try_recv() {
                if progress.done {
                    self.status_message = Some("Operation finished".to_owned());
                } else if let Some(err) = progress.error {
                    self.error_message = Some(err);
                }
            }
        }
        let mut hits = Vec::new();
        if let Some(search) = &self.active_search {
            while let Ok(hit) = search.rx.try_recv() {
                hits.push(hit.entry);
            }
        }
        if !hits.is_empty()
            && let Some(tab) = self.active_tab_mut()
        {
            tab.entries.extend(hits);
        }

        let handles = self.focus_handles.as_ref();
        let inks = materials::bar_inks(tokens);
        let can_back = self.active_tab().is_some_and(BrowserTab::can_go_back);
        let can_forward = self.active_tab().is_some_and(BrowserTab::can_go_forward);
        let dir = self.current_dir();
        let (back_btn, forward_btn, up_btn, view_btn, hidden_btn, new_tab_btn): (
            AnyElement,
            AnyElement,
            AnyElement,
            AnyElement,
            AnyElement,
            AnyElement,
        ) = if let Some(h) = handles {
            (
                button::icon_button_with_focus(
                    "nav-back",
                    "Back",
                    icons::sized_icon(IconName::ArrowLeft, 15., inks.0),
                    None,
                    can_back,
                    tokens,
                    &h.back,
                    |_, _, _| {},
                )
                .into_any_element(),
                button::icon_button_with_focus(
                    "nav-forward",
                    "Forward",
                    icons::sized_icon(IconName::ChevronRight, 15., inks.0),
                    None,
                    can_forward,
                    tokens,
                    &h.forward,
                    |_, _, _| {},
                )
                .into_any_element(),
                button::icon_button_with_focus(
                    "nav-up",
                    "Up",
                    icons::sized_icon(IconName::ArrowLeft, 15., inks.0),
                    None,
                    dir.parent().is_some(),
                    tokens,
                    &h.up,
                    |_, _, _| {},
                )
                .into_any_element(),
                button::icon_button_with_focus(
                    "toggle-view",
                    "Toggle list or grid",
                    icons::sized_icon(IconName::Grid2x2, 15., inks.0),
                    Some(self.view_mode == ViewMode::Grid),
                    true,
                    tokens,
                    &h.view_toggle,
                    |_, _, _| {},
                )
                .into_any_element(),
                button::icon_button_with_focus(
                    "toggle-hidden",
                    "Show hidden files",
                    icons::sized_icon(IconName::Search, 15., inks.0),
                    Some(self.show_hidden),
                    true,
                    tokens,
                    &h.hidden_toggle,
                    |_, _, _| {},
                )
                .into_any_element(),
                button::icon_button_with_focus(
                    "new-tab",
                    "New tab",
                    icons::sized_icon(IconName::LayoutDashboard, 15., inks.0),
                    None,
                    true,
                    tokens,
                    &h.new_tab,
                    |_, _, _| {},
                )
                .into_any_element(),
            )
        } else {
            (
                div().into_any_element(),
                div().into_any_element(),
                div().into_any_element(),
                div().into_any_element(),
                div().into_any_element(),
                div().into_any_element(),
            )
        };

        let path_field = controls::field("rfiles-path-bar".into(), self.path_bar.editing, tokens)
            .flex_1()
            .flex()
            .items_center()
            .h(px(34.))
            .px(px(10.))
            .child(div().text_sm().child(self.path_bar.buffer.clone()));

        let header = materials::ambient_chrome(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .px(px(10.))
                .py(px(8.))
                .child(back_btn)
                .child(forward_btn)
                .child(up_btn)
                .child(path_field)
                .child(hidden_btn)
                .child(view_btn)
                .child(new_tab_btn),
            tokens.radii.container,
            tokens,
        );

        let mut root = div().flex().flex_col().size_full().child(header);

        // Auto-hide tab strip when only 1 folder is open.
        if self.show_tab_strip() {
            let mut strip = div()
                .id("rfiles-tab-strip")
                .flex()
                .items_center()
                .gap(px(6.))
                .px(px(12.))
                .py(px(6.));
            for (idx, tab) in self.tabs.iter().enumerate() {
                let selected = idx == self.active_tab;
                let label = format!("{} ({})", tab.title, tab.id);
                strip = strip.child(button::button(
                    SharedString::from(format!("tab-{idx}")),
                    label,
                    tab.title.clone(),
                    Some(selected),
                    true,
                    tokens,
                    |_, _, _| {},
                ));
            }
            root = root.child(strip);
        }

        let sidebar_el = sidebar::render_sidebar(
            "rfiles-sidebar",
            &self.bookmarks,
            &self.volumes,
            &dir,
            self.drop_hover_path.as_deref(),
            tokens,
        );

        let (entries, selected, focused, scroll_offset) = match self.active_tab() {
            Some(tab) => (
                tab.entries.as_slice(),
                tab.selected_indices.as_slice(),
                tab.focused_index,
                tab.scroll_offset_px,
            ),
            None => (&[][..], &[][..], None, 0.0),
        };

        let main_view = match self.view_mode {
            ViewMode::List => views::render_list_view(
                "rfiles-list-view",
                entries,
                self.sort,
                selected,
                focused,
                scroll_offset,
                600.0,
                tokens,
            ),
            ViewMode::Grid => views::render_grid_view(
                "rfiles-grid-view",
                entries,
                selected,
                focused,
                960.0,
                600.0,
                scroll_offset,
                tokens,
            ),
        };

        let mut main_area = div()
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .child(div().flex_1().min_h_0().p(px(10.)).child(main_view));

        if let Some(error) = &self.error_message {
            main_area = main_area.child(
                div()
                    .px(px(12.))
                    .py(px(6.))
                    .text_sm()
                    .text_color(materials::to_rgba(tokens.colors.danger))
                    .child(error.clone()),
            );
        }

        if self.preview.open {
            main_area = main_area.child(preview::render_preview_overlay(
                "rfiles-quick-preview",
                &self.preview,
                tokens,
                |_, _, _| {},
            ));
        }

        if self.menu_open {
            let menu_el = if let Some(entry) = self.active_tab().and_then(BrowserTab::focused_entry)
            {
                let handlers = mime::find_handlers_for_mime(&entry.mime_hint);
                let items = menus::build_file_context_menu(&entry.name, &handlers, false);
                menus::render_file_menu(
                    "rfiles-context-menu",
                    &items,
                    &self.menu_state,
                    tokens,
                    |_| {},
                    |_| {},
                )
            } else {
                let items = menus::build_empty_dir_menu(false);
                menus::render_simple_menu("rfiles-empty-menu", items, tokens)
            };
            main_area = main_area.child(menu_el);
        }

        if let Some(payload) = &self.drag_payload {
            main_area = main_area.child(dnd::render_drag_ghost(payload, tokens));
        }

        if let Some(msg) = &self.status_message {
            let data = ToastData {
                app: "rfiles".into(),
                summary: "Status".into(),
                body: msg.clone(),
                actions: Vec::new(),
            };
            main_area = main_area.child(toast_card(
                &data,
                tokens,
                cx,
                |_, _| {},
                |_, _, _| {},
                |_, _| {},
            ));
        }

        let status = div()
            .flex()
            .items_center()
            .justify_between()
            .px(px(12.))
            .py(px(6.))
            .text_xs()
            .child(format!(
                "{} items ({} selected){}",
                entries.len(),
                selected.len(),
                if self.search_query.is_empty() {
                    String::new()
                } else {
                    format!(" · filter: {}", self.search_query)
                }
            ))
            .child("Space: Quick Preview · Ctrl+L: Path · Ctrl+A: Select All");

        root.child(
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .child(div().w(px(220.)).flex_shrink_0().child(sidebar_el))
                .child(main_area),
        )
        .child(status)
        .into_any_element()
    }
}

fn default_start_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

fn dir_title(dir: &Path) -> String {
    dir.file_name().map_or_else(
        || dir.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// Top-level `MeniscusApp` wrapper for normal file browsing.
pub struct BrowserApp {
    view: FileBrowserView,
}

impl MeniscusApp for BrowserApp {
    fn config() -> AppConfig {
        AppConfig::default()
            .with_app_id("org.rsuite.rfiles")
            .with_title("rfiles")
            .with_default_size(px(1200.), px(760.))
    }

    fn init(_ctx: &mut AppContext, _window: &mut Window, _cx: &mut Context<AppHost<Self>>) -> Self {
        let initial = std::env::args()
            .skip(1)
            .find(|a| !a.starts_with('-'))
            .map(PathBuf::from);
        Self {
            view: FileBrowserView::new(initial),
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
        let content = self.view.render_browser(&tokens, window, cx);
        let keyed = div()
            .size_full()
            .on_key_down(cx.listener(|host, event: &gpui::KeyDownEvent, _, cx| {
                let key = event.keystroke.key.as_str();
                let ctrl = event.keystroke.modifiers.control;
                let alt = event.keystroke.modifiers.alt;
                if host.app_mut().view.handle_key(key, ctrl, alt) {
                    cx.notify();
                }
            }))
            .child(content);
        panel::window_shell("rfiles-window", keyed, &tokens).into_any_element()
    }
}

/// Launch `rfiles` in normal file-manager mode.
pub fn run_browser(_initial_dir: Option<PathBuf>) {
    run_app::<BrowserApp>();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_strip_auto_hides_with_single_tab() {
        let mut view = FileBrowserView::new(Some(PathBuf::from("/tmp")));
        assert!(!view.show_tab_strip());
        view.new_tab(PathBuf::from("/"));
        assert!(view.show_tab_strip());
        view.close_tab(1);
        assert!(!view.show_tab_strip());
    }

    #[test]
    fn history_back_forward_and_up() {
        let mut view = FileBrowserView::new(Some(PathBuf::from("/tmp")));
        view.navigate_to(PathBuf::from("/"));
        assert!(view.go_back());
        assert_eq!(view.current_dir(), PathBuf::from("/tmp"));
        assert!(view.go_forward());
        assert_eq!(view.current_dir(), PathBuf::from("/"));
        view.navigate_to(PathBuf::from("/tmp"));
        assert!(view.go_up());
        assert_eq!(view.current_dir(), PathBuf::from("/"));
    }

    #[test]
    fn path_bar_toggles_edit_mode() {
        let dir = Path::new("/tmp/sample");
        let mut bar = PathBarState::new(dir);
        assert!(!bar.editing);
        bar.begin_edit(dir);
        assert!(bar.editing);
        bar.buffer = "/var".to_owned();
        bar.cancel_edit(dir);
        assert!(!bar.editing);
        assert_eq!(bar.buffer, "/tmp/sample");
    }
}
