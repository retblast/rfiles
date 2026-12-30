use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use gpui::{
    AnyElement, App, Context, FocusHandle, IntoElement, SharedString, UiSnapshotIpcHandle,
    WeakEntity, Window, div, prelude::*, px,
};
use meniscus_core::theme::Tokens;
use meniscus_ui::app::{AppConfig, AppContext, AppHost, MeniscusApp, run_app};
use meniscus_ui::button;
use meniscus_ui::compositor;
use meniscus_ui::controls;
use meniscus_ui::icons::{self, IconName};
use meniscus_ui::materials;
use meniscus_ui::menu::{MenuEntry, MenuItemKind, MenuState};
use meniscus_ui::panel;
use meniscus_ui::tab::TabStyle;
use meniscus_ui::tab_group::{GroupedTabEntry, GroupedTabPane, GroupedTabStrip, grouped_tabs};
use meniscus_ui::toast::ToastData;

use crate::fs::bookmarks::{self, Bookmark};
use crate::fs::entry::{self, FileEntry, FileKind};
use crate::fs::mime;
use crate::fs::search::{SearchHandle, SearchHit, SearchQuery};
use crate::fs::sort::{self, SortDirection, SortField, SortOptions};
use crate::fs::volumes::{self, Volume};
use crate::fs::watcher::DirWatcher;
use crate::ops::conflict::ConflictPolicy;
use crate::ops::engine::{self, OpHandle, OpJob};
use crate::ui::dnd::{self, DragPayload};
use crate::ui::menus;
use crate::ui::preview::{self, PreviewState};
use crate::ui::sidebar;
use crate::ui::thumbs::ThumbCache;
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

/// User action dispatched from browser controls to `FileBrowserView`.
#[derive(Clone, Debug, PartialEq)]
pub enum BrowserAction {
    Back,
    Forward,
    Up,
    ToggleHidden,
    ToggleViewMode,
    NewTab,
    SelectTab(usize),
    CloseTab(usize),
    NavigateTo(PathBuf),
    ClosePreview,
    CloseMenu,
    DismissToast,
    SelectEntry(usize),
    OpenEntry(usize),
    ContextMenu(usize),
    SortBy(SortField),
    SetViewMode(ViewMode),
    ScrollBy(f32),
    MenuAction(menus::FileMenuAction),
    ToggleSubmenu(usize),
}

/// Toggle a top-level submenu in `state`, closing it if already open.
pub fn toggle_menu_submenu(state: &mut MenuState, index: usize) {
    if state.open_path == [index] {
        state.open_path.clear();
    } else {
        state.open_path = vec![index];
    }
    state.active_index = Some(index);
}

/// Clamp a scroll offset to `[0, max(0, content_height - viewport_height)]`.
pub fn clamp_scroll_offset(
    offset: f32,
    entry_count: usize,
    mode: ViewMode,
    viewport_height: f32,
    columns: usize,
) -> f32 {
    let (row_height, row_count) = match mode {
        ViewMode::List => (34.0, entry_count),
        ViewMode::Grid => (
            views::ViewConfig::default().cell_height_px + views::ViewConfig::default().gap_px,
            entry_count.div_ceil(columns.max(1)),
        ),
    };
    let content_height = row_count as f32 * row_height;
    let max = (content_height - viewport_height.max(0.0)).max(0.0);
    offset.clamp(0.0, max)
}

/// Resolve a menu selection path (top-level, then child) to a file action.
pub fn menu_path_to_action(entries: &[MenuEntry], path: &[usize]) -> Option<menus::FileMenuAction> {
    let mut level = entries;
    let mut id: Option<&str> = None;
    for &index in path {
        let entry = level.get(index)?;
        if entry.disabled || entry.kind == MenuItemKind::Separator {
            return None;
        }
        id = Some(entry.id.as_ref());
        level = &entry.children;
    }
    let id = id?;
    Some(match id {
        "open" => menus::FileMenuAction::Open,
        "rename" => menus::FileMenuAction::Rename,
        "duplicate" => menus::FileMenuAction::Duplicate,
        "copy" => menus::FileMenuAction::Copy,
        "cut" => menus::FileMenuAction::Cut,
        "paste" => menus::FileMenuAction::Paste,
        "move-to-trash" => menus::FileMenuAction::MoveToTrash,
        "delete-permanent" => menus::FileMenuAction::DeletePermanent,
        "properties" => menus::FileMenuAction::Properties,
        "new-folder" => menus::FileMenuAction::NewFolder,
        _ if id.starts_with("open-with:") => {
            menus::FileMenuAction::OpenWith(id.strip_prefix("open-with:")?.to_owned())
        }
        _ => return None,
    })
}

/// Async directory-load result inbox: `(generation, listing result)`.
type LoadInbox = Arc<Mutex<Option<(u64, crate::Result<entry::DirListing>)>>>;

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
    /// Generation of the most recent search; only hits from this
    /// generation are applied to the active tab.
    active_search_generation: Option<u64>,
    search_generation: u64,
    active_op: Option<OpHandle>,
    preview_rx: Option<async_channel::Receiver<(u64, preview::PreviewContent)>>,
    focus_handles: Option<BrowserFocusHandles>,
    load_generation: u64,
    load_requested: bool,
    load_spawned_for: Option<u64>,
    load_inbox: LoadInbox,
    preview_inbox: Arc<Mutex<Vec<(u64, preview::PreviewContent)>>>,
    preview_spawned_for: Option<u64>,
    /// Monotonic id for preview loads; guards replies independently of
    /// `preview.generation` so closing/respawning cannot reuse an id.
    preview_load_id: u64,
    last_view_height_px: f32,
    last_view_width_px: f32,
    op_inbox: Arc<Mutex<Vec<engine::OpProgress>>>,
    op_spawned: bool,
    search_inbox: Arc<Mutex<Vec<SearchHit>>>,
    search_spawned: bool,
    watcher_inbox: Arc<Mutex<Vec<()>>>,
    watcher_spawned: bool,
    /// Keeps the opt-in UI snapshot socket server alive; dropping it
    /// stops the server and removes the socket file.
    _snapshot_ipc: Option<UiSnapshotIpcHandle>,
}

impl FileBrowserView {
    pub fn new(initial_dir: Option<PathBuf>) -> Self {
        let dir = initial_dir.unwrap_or_else(default_start_dir);
        let tab = BrowserTab::new(1, dir.clone());
        let sort_opts = SortOptions {
            field: SortField::Name,
            direction: SortDirection::Asc,
            dirs_first: true,
        };
        // Directory loading is async: request a load and let
        // `render_browser_with_actions` spawn it via `entry::read_dir_async`.
        let mut loaded_bookmarks = bookmarks::default_xdg_places();
        match bookmarks::load_bookmarks() {
            Ok(extra) => {
                for item in extra {
                    if !loaded_bookmarks.iter().any(|b| b.path == item.path) {
                        loaded_bookmarks.push(item);
                    }
                }
            }
            Err(err) => log::warn!("failed to load bookmarks: {err}"),
        }
        let loaded_volumes = match volumes::list_volumes() {
            Ok(volumes) => volumes,
            Err(err) => {
                log::warn!("failed to list volumes: {err}");
                Vec::new()
            }
        };
        let watcher = match DirWatcher::new(dir.clone(), Duration::from_millis(750)) {
            Ok(watcher) => Some(watcher),
            Err(err) => {
                log::warn!(
                    "failed to start directory watcher for {}: {err}",
                    dir.display()
                );
                None
            }
        };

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
            error_message: None,
            thumb_cache: ThumbCache::new(128, 32 * 1024 * 1024),
            watcher,
            active_search: None,
            active_search_generation: None,
            search_generation: 0,
            active_op: None,
            preview_rx: None,
            focus_handles: None,
            load_generation: 0,
            load_requested: true,
            load_spawned_for: None,
            load_inbox: Arc::new(Mutex::new(None)),
            preview_inbox: Arc::new(Mutex::new(Vec::new())),
            preview_spawned_for: None,
            preview_load_id: 0,
            last_view_height_px: 160.0,
            last_view_width_px: 200.0,
            op_inbox: Arc::new(Mutex::new(Vec::new())),
            op_spawned: false,
            search_inbox: Arc::new(Mutex::new(Vec::new())),
            search_spawned: false,
            watcher_inbox: Arc::new(Mutex::new(Vec::new())),
            watcher_spawned: false,
            _snapshot_ipc: None,
        }
    }

    /// Start the opt-in UI snapshot socket when `GPUI_UI_SNAPSHOT_SOCKET`
    /// is set to a non-empty path. Does nothing when unset or empty.
    pub fn start_snapshot_ipc(&mut self, window: &mut Window, cx: &mut App) {
        let Ok(path) = std::env::var("GPUI_UI_SNAPSHOT_SOCKET") else {
            return;
        };
        if path.is_empty() {
            return;
        }
        window.set_ui_snapshot_enabled(true);
        match window.start_ui_snapshot_socket(PathBuf::from(&path), cx) {
            Ok(handle) => {
                self._snapshot_ipc = Some(handle);
                log::info!("UI snapshot socket listening at {path}");
            }
            Err(err) => {
                log::warn!("Failed to start UI snapshot socket at {path}: {err}");
            }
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

    /// Point the watcher at the active tab's directory, recreating it
    /// only when the directory changed. No-op when already watching it.
    pub fn sync_active_tab_watcher(&mut self) {
        let dir = self.current_dir();
        if self
            .watcher
            .as_ref()
            .is_some_and(|w| w.watched_dir() == dir.as_path())
        {
            return;
        }
        if let Some(prev) = self.watcher.take() {
            prev.stop();
        }
        self.watcher = match DirWatcher::new(dir, Duration::from_millis(750)) {
            Ok(watcher) => {
                self.watcher_spawned = false;
                Some(watcher)
            }
            Err(err) => {
                log::warn!("failed to start directory watcher: {err}");
                None
            }
        };
    }

    pub fn new_tab(&mut self, dir: PathBuf) {
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let tab = BrowserTab::new(id, dir);
        self.tabs.push(tab);
        self.active_tab = self.tabs.len().saturating_sub(1);
        self.sync_active_tab_watcher();
        self.refresh_active_tab();
    }

    pub fn close_tab(&mut self, index: usize) {
        if self.tabs.len() <= 1 || index >= self.tabs.len() {
            return;
        }
        self.tabs.remove(index);
        if index < self.active_tab {
            self.active_tab = self.active_tab.saturating_sub(1);
        } else if self.active_tab >= self.tabs.len() {
            self.active_tab = self.tabs.len().saturating_sub(1);
        }
        let dir = self.current_dir();
        self.path_bar.sync_dir(&dir);
        self.sync_active_tab_watcher();
        self.refresh_active_tab();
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
        self.sync_active_tab_watcher();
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
            self.sync_active_tab_watcher();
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
            self.sync_active_tab_watcher();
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

    /// Close the preview overlay and drop any pending load reply.
    pub fn close_preview(&mut self) {
        self.preview_rx = None;
        self.preview_spawned_for = None;
        self.preview_load_id = self.preview_load_id.saturating_add(1);
        self.preview.close();
    }

    pub fn toggle_preview_for_selected(&mut self) {
        if self.preview.open {
            self.close_preview();
            return;
        }
        if let Some(entry) = self.active_tab().and_then(BrowserTab::focused_entry) {
            let path = entry.path.clone();
            let _ = self.preview.open(path.clone());
            self.preview_load_id = self.preview_load_id.saturating_add(1);
            let load_id = self.preview_load_id;
            self.preview_rx = Some(preview::spawn_preview_load(path, load_id));
            self.preview_spawned_for = None;
        }
    }

    pub fn start_search(&mut self, pattern: impl Into<String>) {
        let pattern = pattern.into();
        self.search_query = pattern.clone();
        // Retire any previous search before starting a new one. Taking
        // the handle drops it, which cancels and joins the worker, so
        // stale hits cannot arrive after the replacement starts.
        if let Some(prev) = self.active_search.take() {
            prev.cancel();
        }
        self.search_generation = self.search_generation.saturating_add(1);
        self.active_search_generation = None;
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
                self.active_search_generation = Some(self.search_generation);
                self.active_search = Some(handle);
                self.search_spawned = false;
                self.status_message = Some("Searching...".to_owned());
            }
            Err(err) => {
                self.error_message = Some(err.to_string());
            }
        }
    }

    pub fn start_op(&mut self, job: OpJob) {
        // Cancel the previous operation before replacing it so two
        // operations never run concurrently against the same view.
        if let Some(prev) = self.active_op.take() {
            prev.cancel
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        let handle = engine::spawn_op(job, ConflictPolicy::default());
        self.active_op = Some(handle);
        self.op_spawned = false;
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

    /// Apply a dispatched UI action. Returns `true` when state changed.
    pub fn apply_action(&mut self, action: BrowserAction) -> bool {
        match action {
            BrowserAction::Back => self.go_back(),
            BrowserAction::Forward => self.go_forward(),
            BrowserAction::Up => self.go_up(),
            BrowserAction::ToggleHidden => {
                self.toggle_hidden();
                true
            }
            BrowserAction::ToggleViewMode => {
                self.toggle_view_mode();
                true
            }
            BrowserAction::NewTab => {
                let dir = self.current_dir();
                self.new_tab(dir);
                true
            }
            BrowserAction::CloseTab(index) => {
                if self.tabs.len() > 1 && index < self.tabs.len() {
                    self.close_tab(index);
                    true
                } else {
                    false
                }
            }
            BrowserAction::SelectTab(index) => {
                if index < self.tabs.len() {
                    self.active_tab = index;
                    let dir = self.current_dir();
                    self.path_bar.sync_dir(&dir);
                    self.sync_active_tab_watcher();
                    self.refresh_active_tab();
                    true
                } else {
                    false
                }
            }
            BrowserAction::NavigateTo(path) => {
                self.navigate_to(path);
                true
            }
            BrowserAction::ClosePreview => {
                if self.preview.open {
                    self.close_preview();
                    true
                } else {
                    false
                }
            }
            BrowserAction::CloseMenu => {
                if self.menu_open {
                    self.menu_open = false;
                    true
                } else {
                    false
                }
            }
            BrowserAction::DismissToast => {
                if self.status_message.is_some() {
                    self.status_message = None;
                    true
                } else {
                    false
                }
            }
            BrowserAction::SelectEntry(index) => {
                if let Some(tab) = self.active_tab_mut()
                    && index < tab.entries.len()
                {
                    tab.focused_index = Some(index);
                    tab.selected_indices = vec![index];
                    true
                } else {
                    false
                }
            }
            BrowserAction::OpenEntry(index) => {
                if let Some(tab) = self.active_tab_mut()
                    && index < tab.entries.len()
                {
                    tab.focused_index = Some(index);
                    tab.selected_indices = vec![index];
                }
                match self.active_tab().and_then(BrowserTab::focused_entry) {
                    Some(entry) if entry.kind == FileKind::Dir => {
                        let path = entry.path.clone();
                        self.navigate_to(path);
                        true
                    }
                    Some(_) => {
                        self.toggle_preview_for_selected();
                        true
                    }
                    None => false,
                }
            }
            BrowserAction::ContextMenu(index) => {
                if let Some(tab) = self.active_tab_mut()
                    && index < tab.entries.len()
                {
                    tab.focused_index = Some(index);
                    tab.selected_indices = vec![index];
                    self.menu_open = true;
                    true
                } else {
                    false
                }
            }
            BrowserAction::SortBy(field) => {
                if self.sort.field == field {
                    self.sort.direction = match self.sort.direction {
                        SortDirection::Asc => SortDirection::Desc,
                        SortDirection::Desc => SortDirection::Asc,
                    };
                } else {
                    self.sort.field = field;
                    self.sort.direction = SortDirection::Asc;
                }
                self.refresh_active_tab();
                true
            }
            BrowserAction::SetViewMode(mode) => {
                if self.view_mode != mode {
                    self.view_mode = mode;
                    true
                } else {
                    false
                }
            }
            BrowserAction::ScrollBy(delta) => {
                let (mode, viewport) = (self.view_mode, self.last_view_height_px);
                let columns = views::grid_columns_for_width(self.last_view_width_px);
                let Some(tab) = self.active_tab_mut() else {
                    return false;
                };
                let next = clamp_scroll_offset(
                    tab.scroll_offset_px + delta,
                    tab.entries.len(),
                    mode,
                    viewport,
                    columns,
                );
                let changed = next != tab.scroll_offset_px;
                tab.scroll_offset_px = next;
                changed
            }
            BrowserAction::MenuAction(menu_action) => {
                self.menu_open = false;
                self.handle_menu_action(menu_action);
                true
            }
            BrowserAction::ToggleSubmenu(index) => {
                toggle_menu_submenu(&mut self.menu_state, index);
                true
            }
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
                    let name = src
                        .file_name()
                        .map_or_else(|| "copy".to_owned(), |n| n.to_string_lossy().into_owned());
                    let dst = self.current_dir().join(name);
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
                    let name = src
                        .file_name()
                        .map_or_else(|| "item".to_owned(), |n| n.to_string_lossy().into_owned());
                    let dst = self.current_dir().join(name);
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
                self.close_preview();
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

    /// Request an async directory load for the active tab. The actual
    /// `entry::read_dir_async` spawn happens in
    /// `render_browser_with_actions`, which has `&mut App`. A generation
    /// guard drops results from superseded loads.
    pub fn refresh_active_tab(&mut self) {
        self.load_generation = self.load_generation.saturating_add(1);
        self.load_requested = true;
    }

    fn spawn_dir_load_if_needed(&mut self, cx: &App) {
        if !self.load_requested || self.load_spawned_for == Some(self.load_generation) {
            return;
        }
        let generation = self.load_generation;
        let dir = self.current_dir();
        let show_hidden = self.show_hidden;
        match entry::read_dir_async(dir.clone(), show_hidden, Arc::new(AtomicBool::new(false))) {
            Ok(rx) => {
                self.load_spawned_for = Some(generation);
                let inbox = Arc::clone(&self.load_inbox);
                cx.spawn(async move |cx| match rx.recv().await {
                    Ok(result) => {
                        if let Ok(mut guard) = inbox.lock() {
                            *guard = Some((generation, result));
                        }
                        cx.update(|cx| cx.refresh_windows());
                    }
                    Err(err) => log::warn!("directory load task ended: {err}"),
                })
                .detach();
            }
            Err(err) => {
                self.load_requested = false;
                self.load_spawned_for = Some(generation);
                log::warn!(
                    "failed to start directory load for {}: {err}",
                    dir.display()
                );
                self.error_message = Some(err.to_string());
            }
        }
    }

    fn apply_load_result(&mut self) {
        let Some((generation, result)) = (if let Ok(mut guard) = self.load_inbox.lock() {
            guard.take()
        } else {
            None
        }) else {
            return;
        };
        if generation != self.load_generation {
            return;
        }
        self.load_requested = false;
        match result {
            Ok(mut listing) => {
                let sort_opts = self.sort;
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
                log::warn!("directory load failed: {err}");
                self.error_message = Some(err.to_string());
                // Clear stale state so the UI never shows the previous
                // directory's entries under a failed load.
                if let Some(tab) = self.active_tab_mut() {
                    tab.entries.clear();
                    tab.selected_indices.clear();
                    tab.focused_index = None;
                }
            }
        }
    }

    fn spawn_watcher_drain_if_needed(&mut self, cx: &App) {
        if self.watcher_spawned {
            return;
        }
        let Some(watcher) = &self.watcher else {
            return;
        };
        self.watcher_spawned = true;
        let rx = watcher.refresh_rx().clone();
        let inbox = Arc::clone(&self.watcher_inbox);
        cx.spawn(async move |cx| {
            while rx.recv().await.is_ok() {
                if let Ok(mut guard) = inbox.lock() {
                    guard.push(());
                }
                cx.update(|cx| cx.refresh_windows());
            }
        })
        .detach();
    }

    fn spawn_preview_drain_if_needed(&mut self, cx: &App) {
        let Some(rx) = &self.preview_rx else {
            return;
        };
        if self.preview_spawned_for == Some(self.preview_load_id) {
            return;
        }
        self.preview_spawned_for = Some(self.preview_load_id);
        let rx = rx.clone();
        let inbox = Arc::clone(&self.preview_inbox);
        cx.spawn(async move |cx| {
            while let Ok(item) = rx.recv().await {
                if let Ok(mut guard) = inbox.lock() {
                    guard.push(item);
                }
                cx.update(|cx| cx.refresh_windows());
            }
        })
        .detach();
    }

    fn spawn_op_drain_if_needed(&mut self, cx: &App) {
        if self.op_spawned {
            return;
        }
        let Some(op) = &self.active_op else {
            return;
        };
        self.op_spawned = true;
        let rx = op.progress.clone();
        let inbox = Arc::clone(&self.op_inbox);
        cx.spawn(async move |cx| {
            while let Ok(item) = rx.recv().await {
                if let Ok(mut guard) = inbox.lock() {
                    guard.push(item);
                }
                cx.update(|cx| cx.refresh_windows());
            }
        })
        .detach();
    }

    fn spawn_search_drain_if_needed(&mut self, cx: &App) {
        if self.search_spawned {
            return;
        }
        let Some(search) = &self.active_search else {
            return;
        };
        self.search_spawned = true;
        let rx = search.rx.clone();
        let inbox = Arc::clone(&self.search_inbox);
        cx.spawn(async move |cx| {
            while let Ok(item) = rx.recv().await {
                if let Ok(mut guard) = inbox.lock() {
                    guard.push(item);
                }
                cx.update(|cx| cx.refresh_windows());
            }
        })
        .detach();
    }

    fn take_inbox<T>(inbox: &Arc<Mutex<Vec<T>>>) -> Vec<T> {
        if let Ok(mut guard) = inbox.lock() {
            std::mem::take(&mut *guard)
        } else {
            Vec::new()
        }
    }

    pub fn render_browser(
        &mut self,
        tokens: &Tokens,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        self.render_browser_with_actions(tokens, window, cx, Rc::new(|_, _| {}), None)
    }

    pub fn render_browser_with_actions(
        &mut self,
        tokens: &Tokens,
        window: &mut Window,
        cx: &mut App,
        dispatch: ActionDispatch,
        mut toast_sink: Option<&mut dyn FnMut(ToastData)>,
    ) -> AnyElement {
        // Spawn async drains once per source; results land in inboxes
        // and are applied below. No try_recv() polling in render.
        self.spawn_dir_load_if_needed(cx);
        self.spawn_watcher_drain_if_needed(cx);
        self.spawn_preview_drain_if_needed(cx);
        self.spawn_op_drain_if_needed(cx);
        self.spawn_search_drain_if_needed(cx);
        self.apply_load_result();
        if !Self::take_inbox(&self.watcher_inbox).is_empty() {
            self.refresh_active_tab();
        }
        for (load_id, content) in Self::take_inbox(&self.preview_inbox) {
            if load_id == self.preview_load_id {
                self.preview.apply(self.preview.generation, content);
            }
        }
        if self.focus_handles.is_none() {
            self.focus_handles = Some(BrowserFocusHandles::new(cx));
        }
        let mut op_done = false;
        for progress in Self::take_inbox(&self.op_inbox) {
            if progress.done {
                self.status_message = Some("Operation finished".to_owned());
                op_done = true;
            } else if let Some(err) = progress.error {
                self.error_message = Some(err);
            }
        }
        if op_done {
            self.active_op = None;
            self.op_spawned = false;
        }
        let search_current = self.active_search_generation == Some(self.search_generation);
        let drained = Self::take_inbox(&self.search_inbox);
        let hits: Vec<FileEntry> = if search_current {
            drained.into_iter().map(|hit| hit.entry).collect()
        } else {
            // Discard stale hits instead of leaving them queued, and
            // retire the stale search so no new drain is spawned.
            self.active_search = None;
            self.active_search_generation = None;
            self.search_spawned = false;
            Vec::new()
        };
        if !hits.is_empty()
            && let Some(tab) = self.active_tab_mut()
        {
            let mut seen: std::collections::HashSet<PathBuf> =
                tab.entries.iter().map(|e| e.path.clone()).collect();
            for hit in hits {
                if seen.insert(hit.path.clone()) {
                    tab.entries.push(hit);
                }
            }
        }
        // Route status/error through the host toast overlay.
        if let Some(sink) = &mut toast_sink {
            if let Some(msg) = self.status_message.take() {
                sink(ToastData {
                    app: "rfiles".into(),
                    summary: "Status".into(),
                    body: msg,
                    ..Default::default()
                });
            }
            if let Some(msg) = self.error_message.take() {
                sink(ToastData {
                    app: "rfiles".into(),
                    summary: "Error".into(),
                    body: msg,
                    ..Default::default()
                });
            }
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
                {
                    let d = dispatch.clone();
                    button::icon_button_with_focus(
                        "nav-back",
                        "Back",
                        icons::sized_icon(
                            IconName::ArrowLeft,
                            14.,
                            if can_back { inks.0 } else { inks.1 },
                        ),
                        None,
                        can_back,
                        tokens,
                        &h.back,
                        move |_, _, cx| d(BrowserAction::Back, cx),
                    )
                }
                .into_any_element(),
                {
                    let d = dispatch.clone();
                    button::icon_button_with_focus(
                        "nav-forward",
                        "Forward",
                        icons::sized_icon(
                            IconName::ArrowRight,
                            14.,
                            if can_forward { inks.0 } else { inks.1 },
                        ),
                        None,
                        can_forward,
                        tokens,
                        &h.forward,
                        move |_, _, cx| d(BrowserAction::Forward, cx),
                    )
                }
                .into_any_element(),
                {
                    let d = dispatch.clone();
                    let can_up = dir.parent().is_some();
                    button::icon_button_with_focus(
                        "nav-up",
                        "Up",
                        icons::sized_icon(
                            IconName::ArrowUp,
                            14.,
                            if can_up { inks.0 } else { inks.1 },
                        ),
                        None,
                        can_up,
                        tokens,
                        &h.up,
                        move |_, _, cx| d(BrowserAction::Up, cx),
                    )
                }
                .into_any_element(),
                {
                    let d = dispatch.clone();
                    let d_grid = dispatch.clone();
                    let is_grid = self.view_mode == ViewMode::Grid;
                    controls::segmented("rfiles-view-mode", tokens)
                        .with_choice("view-list", "List", !is_grid, move |_, _, cx| {
                            d(BrowserAction::SetViewMode(ViewMode::List), cx)
                        })
                        .with_choice("view-grid", "Grid", is_grid, move |_, _, cx| {
                            d_grid(BrowserAction::SetViewMode(ViewMode::Grid), cx)
                        })
                        .finish()
                        .into_any_element()
                },
                {
                    let d = dispatch.clone();
                    let hidden_icon = if self.show_hidden {
                        IconName::Eye
                    } else {
                        IconName::EyeOff
                    };
                    button::icon_button_with_focus(
                        "toggle-hidden",
                        "Show hidden files",
                        icons::sized_icon(hidden_icon, 14., inks.0),
                        Some(self.show_hidden),
                        true,
                        tokens,
                        &h.hidden_toggle,
                        move |_, _, cx| d(BrowserAction::ToggleHidden, cx),
                    )
                }
                .into_any_element(),
                {
                    let d = dispatch.clone();
                    button::icon_button_with_focus(
                        "new-tab",
                        "New tab",
                        icons::sized_icon(IconName::Plus, 14., inks.0),
                        None,
                        true,
                        tokens,
                        &h.new_tab,
                        move |_, _, cx| d(BrowserAction::NewTab, cx),
                    )
                }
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

        let mut path_field =
            controls::field("rfiles-path-bar".into(), self.path_bar.editing, tokens)
                .flex_1()
                .flex()
                .items_center()
                .gap(px(4.))
                .h(px(34.))
                .px(px(8.))
                .overflow_hidden();
        if self.path_bar.editing {
            path_field = path_field.child(div().text_sm().child(self.path_bar.buffer.clone()));
        } else {
            let mut accum = PathBuf::new();
            let mut segments: Vec<(String, PathBuf)> = Vec::new();
            for component in dir.components() {
                accum.push(component.as_os_str());
                let label = match component {
                    std::path::Component::RootDir => "/".to_owned(),
                    other => other.as_os_str().to_string_lossy().into_owned(),
                };
                segments.push((label, accum.clone()));
            }
            let last_idx = segments.len().saturating_sub(1);
            for (idx, (label, target)) in segments.into_iter().enumerate() {
                if idx > 0 {
                    path_field =
                        path_field.child(icons::sized_icon(IconName::ChevronRight, 12., inks.1));
                }
                let d = dispatch.clone();
                path_field = path_field.child(
                    meniscus_ui::row::Row::new(format!("crumb-{idx}"), label)
                        .full_width(false)
                        .selected(idx == last_idx)
                        .on_click(move |_, _, cx| d(BrowserAction::NavigateTo(target.clone()), cx))
                        .build(tokens),
                );
            }
        }

        let header = materials::ambient_chrome(
            div()
                .flex()
                .items_center()
                .gap(px(4.))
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
            let mut groups = Vec::new();
            for (idx, tab) in self.tabs.iter().enumerate() {
                let d = Rc::clone(&dispatch);
                let dc = Rc::clone(&dispatch);
                let pane_id = SharedString::from(format!("tab-{}", tab.id));
                let mut pane = GroupedTabPane::new(
                    pane_id,
                    tab.title.clone(),
                    Box::new(move |_, _, cx| d(BrowserAction::SelectTab(idx), cx)),
                );
                if self.tabs.len() > 1 {
                    pane.on_close = Some(Box::new(move |_, _, cx| {
                        dc(BrowserAction::CloseTab(idx), cx)
                    }));
                    pane.close_label = "Close tab".into();
                }
                groups.push(GroupedTabEntry {
                    id: SharedString::from(format!("group-{}", tab.id)),
                    panes: vec![pane],
                    on_close_group: None,
                    close_group_label: SharedString::default(),
                });
            }
            let strip =
                GroupedTabStrip::new("rfiles-tabs", "Tabs", groups, TabStyle::from_tokens(tokens))
                    .active(self.active_tab, 0)
                    .with_width(f32::from(window.viewport_size().width));
            root = root.child(grouped_tabs(strip, tokens, window, cx));
        }

        let d_sidebar = Rc::clone(&dispatch);
        let sidebar_el = sidebar::render_sidebar_interactive(
            "rfiles-sidebar",
            &self.bookmarks,
            &self.volumes,
            &dir,
            self.drop_hover_path.as_deref(),
            tokens,
            window,
            cx,
            move |selection, _, cx| {
                if let Some(path) = selection.path() {
                    d_sidebar(BrowserAction::NavigateTo(path), cx);
                }
            },
        );

        let viewport = window.viewport_size();
        let view_height = (f32::from(viewport.height) - 160.0).max(160.0);
        self.last_view_height_px = view_height;
        let view_width = (f32::from(viewport.width) - 280.0).max(200.0);
        self.last_view_width_px = view_width;
        let (entries, selected, focused, scroll_offset) = match self.active_tab() {
            Some(tab) => (
                tab.entries.as_slice(),
                tab.selected_indices.as_slice(),
                tab.focused_index,
                tab.scroll_offset_px,
            ),
            None => (&[][..], &[][..], None, 0.0),
        };

        let make_click = |dispatch: &ActionDispatch| {
            let d = dispatch.clone();
            std::rc::Rc::new(
                move |index: usize, event: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                    if event.click_count() >= 2 {
                        d(BrowserAction::OpenEntry(index), cx);
                    } else {
                        d(BrowserAction::SelectEntry(index), cx);
                    }
                },
            ) as views::RowClickHandler
        };
        let make_right = |dispatch: &ActionDispatch| {
            let d = dispatch.clone();
            std::rc::Rc::new(
                move |index: usize, _: &gpui::MouseDownEvent, _: &mut Window, cx: &mut App| {
                    d(BrowserAction::ContextMenu(index), cx)
                },
            ) as views::RowRightHandler
        };
        let make_scroll = |dispatch: &ActionDispatch| {
            let d = dispatch.clone();
            std::rc::Rc::new(move |delta: f32, _: &mut Window, cx: &mut App| {
                d(BrowserAction::ScrollBy(delta), cx)
            }) as views::ScrollHandler
        };
        let main_view = match self.view_mode {
            ViewMode::List => {
                let d_sort = dispatch.clone();
                views::render_list_view(
                    "rfiles-list-view",
                    entries,
                    self.sort,
                    selected,
                    focused,
                    scroll_offset,
                    view_height,
                    tokens,
                    make_click(&dispatch),
                    make_right(&dispatch),
                    std::rc::Rc::new(move |field: SortField, _: &mut Window, cx: &mut App| {
                        d_sort(BrowserAction::SortBy(field), cx)
                    }),
                    make_scroll(&dispatch),
                )
            }
            ViewMode::Grid => views::render_grid_view(
                "rfiles-grid-view",
                entries,
                selected,
                focused,
                view_width,
                view_height,
                scroll_offset,
                tokens,
                make_click(&dispatch),
                make_right(&dispatch),
                make_scroll(&dispatch),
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

        if self.preview.open || self.menu_open {
            let d_backdrop = Rc::clone(&dispatch);
            main_area = main_area.child(
                div()
                    .id("rfiles-overlay-backdrop")
                    .absolute()
                    .inset_0()
                    .on_click(move |_, _, cx| {
                        d_backdrop(BrowserAction::CloseMenu, cx);
                        d_backdrop(BrowserAction::ClosePreview, cx);
                    }),
            );
        }

        if self.preview.open {
            let d = Rc::clone(&dispatch);
            main_area = main_area.child(div().absolute().right(px(16.)).top(px(16.)).child(
                preview::render_preview_overlay(
                    "rfiles-quick-preview",
                    &self.preview,
                    tokens,
                    move |_, _, cx| d(BrowserAction::ClosePreview, cx),
                ),
            ));
        }

        if self.menu_open {
            let menu_el = if let Some(entry) = self.active_tab().and_then(BrowserTab::focused_entry)
            {
                let handlers = mime::find_handlers_for_mime(&entry.mime_hint);
                let items = menus::build_file_context_menu(&entry.name, &handlers, false);
                let d_select = Rc::clone(&dispatch);
                let d_toggle = Rc::clone(&dispatch);
                let items_for_select = items.clone();
                menus::render_file_menu(
                    "rfiles-context-menu",
                    &items,
                    &self.menu_state,
                    tokens,
                    move |path, _, cx| {
                        if let Some(action) = menu_path_to_action(&items_for_select, path) {
                            d_select(BrowserAction::MenuAction(action), cx);
                        }
                    },
                    move |index, _, cx| d_toggle(BrowserAction::ToggleSubmenu(index), cx),
                )
            } else {
                let items = menus::build_empty_dir_menu(false);
                menus::render_simple_menu("rfiles-empty-menu", items, tokens)
            };
            main_area = main_area.child(div().absolute().left(px(16.)).top(px(16.)).child(menu_el));
        }

        if let Some(payload) = &self.drag_payload {
            main_area = main_area.child(
                div()
                    .absolute()
                    .left(px(16.))
                    .bottom(px(16.))
                    .child(dnd::render_drag_ghost(payload, tokens)),
            );
        }
        // Status/error toasts are routed via `toast_sink` above; no
        // inline toast card is rendered here.

        let status = materials::ambient_chrome(
            div()
                .flex()
                .items_center()
                .justify_between()
                .w_full()
                .px(px(12.))
                .py(px(6.))
                .text_xs()
                .text_color(inks.1)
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
                .child("Space: Quick Preview · Ctrl+L: Path · Ctrl+A: Select All"),
            tokens.radii.container,
            tokens,
        )
        .w_full();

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

/// Callback type for dispatching [`BrowserAction`]s with GPUI [`App`] access.
pub type ActionDispatch = Rc<dyn Fn(BrowserAction, &mut App)>;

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

    fn init(_ctx: &mut AppContext, window: &mut Window, cx: &mut Context<AppHost<Self>>) -> Self {
        let initial = std::env::args()
            .skip(1)
            .find(|a| !a.starts_with('-'))
            .map(PathBuf::from);
        let mut view = FileBrowserView::new(initial);
        view.start_snapshot_ipc(window, cx);
        Self { view }
    }

    fn render_content(
        &mut self,
        ctx: &mut AppContext,
        window: &mut Window,
        cx: &mut Context<AppHost<Self>>,
    ) -> AnyElement {
        let tokens = ctx.tokens().clone();
        compositor::configure_window(window, &tokens, true);
        let weak: WeakEntity<AppHost<Self>> = cx.entity().downgrade();
        let dispatch: ActionDispatch = Rc::new(move |action, cx| {
            let _ = weak.update(cx, |host, cx| {
                if host.app_mut().view.apply_action(action) {
                    cx.notify();
                }
            });
        });
        let mut toast_sink = |data: ToastData| ctx.show_toast(data);
        let content = self.view.render_browser_with_actions(
            &tokens,
            window,
            cx,
            dispatch,
            Some(&mut toast_sink),
        );
        let keyed = div()
            .size_full()
            .on_key_down(cx.listener(|host, event: &gpui::KeyDownEvent, _, cx| {
                if browser_key_down(&mut host.app_mut().view, event) {
                    cx.notify();
                }
            }))
            .child(content);
        panel::window_shell("rfiles-window", keyed, &tokens).into_any_element()
    }
}

/// Shared keyboard handler for normal and picker modes.
pub fn browser_key_down(view: &mut FileBrowserView, event: &gpui::KeyDownEvent) -> bool {
    let key = event.keystroke.key.as_str();
    let ctrl = event.keystroke.modifiers.control;
    let alt = event.keystroke.modifiers.alt;
    view.handle_key(key, ctrl, alt)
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
    fn browser_action_dispatch_updates_view_state() {
        let mut view = FileBrowserView::new(Some(PathBuf::from("/tmp")));
        assert!(view.apply_action(BrowserAction::ToggleViewMode));
        assert_eq!(view.view_mode, ViewMode::Grid);
        assert!(view.apply_action(BrowserAction::ToggleViewMode));
        assert_eq!(view.view_mode, ViewMode::List);
        view.status_message = Some("hello".to_owned());
        assert!(view.apply_action(BrowserAction::DismissToast));
        assert!(view.status_message.is_none());
        assert!(view.apply_action(BrowserAction::NewTab));
        assert_eq!(view.tabs.len(), 2);
        assert!(view.apply_action(BrowserAction::SelectTab(0)));
        assert_eq!(view.active_tab, 0);
        assert!(!view.apply_action(BrowserAction::SelectTab(99)));
        assert!(!view.preview.open);
        let mut state = MenuState::default();
        toggle_menu_submenu(&mut state, 1);
        assert_eq!(state.open_path, vec![1]);
        toggle_menu_submenu(&mut state, 1);
        assert!(state.open_path.is_empty());
    }

    #[test]
    fn menu_path_resolves_top_level_and_submenu() {
        let entries = menus::build_file_context_menu("x", &[], true);
        assert_eq!(
            menu_path_to_action(&entries, &[0]),
            Some(menus::FileMenuAction::Open)
        );
        assert!(menu_path_to_action(&entries, &[]).is_none());
        assert!(menu_path_to_action(&entries, &[99]).is_none());
    }

    #[test]
    fn close_preview_drops_pending_receiver() {
        let dir =
            std::env::temp_dir().join(format!("rfiles-preview-rx-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join("sample.txt"), b"hello");
        let mut view = FileBrowserView::new(Some(dir.clone()));
        assert!(view.preview_rx.is_none());
        // Entries load async in render; seed one so a focused entry exists.
        view.tabs[0].entries.push(entry::FileEntry {
            path: dir.join("sample.txt"),
            name: "sample.txt".to_owned(),
            kind: entry::FileKind::File,
            size: 5,
            modified: None,
            is_hidden: false,
            is_symlink: false,
            symlink_target: None,
            mime_hint: "text/plain".to_owned(),
        });
        view.tabs[0].focused_index = Some(0);
        view.toggle_preview_for_selected();
        assert!(view.preview.open);
        assert!(view.preview_rx.is_some());
        view.close_preview();
        assert!(!view.preview.open);
        assert!(view.preview_rx.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn start_op_replaces_previous_handle() {
        let mut view = FileBrowserView::new(Some(PathBuf::from("/tmp")));
        view.start_op(OpJob::Mkdir {
            path: PathBuf::from("/tmp/rfiles-op-probe-1"),
        });
        assert!(view.active_op.is_some());
        assert!(
            view.active_op
                .as_ref()
                .is_some_and(|op| !op.cancel.load(std::sync::atomic::Ordering::Relaxed))
        );
        view.start_op(OpJob::Mkdir {
            path: PathBuf::from("/tmp/rfiles-op-probe-2"),
        });
        assert!(view.active_op.is_some());
    }

    #[test]
    fn empty_search_retires_previous_search() {
        let mut view = FileBrowserView::new(Some(PathBuf::from("/tmp")));
        view.start_search("needle");
        assert!(view.active_search.is_some());
        let generation = view.search_generation;
        view.start_search("");
        assert!(view.active_search.is_none());
        assert!(view.active_search_generation.is_none());
        assert_eq!(view.search_generation, generation + 1);
    }

    #[test]
    fn close_tab_left_of_active_shifts_selection() {
        let mut view = FileBrowserView::new(Some(PathBuf::from("/tmp")));
        view.new_tab(PathBuf::from("/"));
        view.new_tab(PathBuf::from("/var"));
        assert_eq!(view.active_tab, 2);
        view.close_tab(0);
        assert_eq!(view.active_tab, 1);
        assert_eq!(view.current_dir(), PathBuf::from("/var"));
        view.close_tab(0);
        assert_eq!(view.active_tab, 0);
        assert_eq!(view.current_dir(), PathBuf::from("/var"));
    }

    #[test]
    fn scroll_by_clamps_to_content_extent() {
        assert_eq!(
            clamp_scroll_offset(10_000.0, 10, ViewMode::List, 160.0, 1),
            10.0 * 34.0 - 160.0
        );
        assert_eq!(clamp_scroll_offset(-5.0, 10, ViewMode::List, 160.0, 1), 0.0);
        assert_eq!(clamp_scroll_offset(50.0, 2, ViewMode::List, 160.0, 1), 0.0);
        let mut view = FileBrowserView::new(Some(PathBuf::from("/tmp")));
        view.tabs[0].scroll_offset_px = 9999.0;
        view.last_view_height_px = 160.0;
        assert!(view.apply_action(BrowserAction::ScrollBy(100.0)));
        assert_eq!(view.tabs[0].scroll_offset_px, 0.0);
        assert!(!view.apply_action(BrowserAction::ScrollBy(100.0)));
    }

    #[test]
    fn grid_scroll_by_clamps_to_row_count_not_entry_count() {
        // 10 entries at 3 columns is 4 rows of 118 px (108 + 10 gap).
        let row_height = 118.0;
        assert_eq!(
            clamp_scroll_offset(10_000.0, 10, ViewMode::Grid, 160.0, 3),
            4.0 * row_height - 160.0
        );
        assert_eq!(
            clamp_scroll_offset(10_000.0, 9, ViewMode::Grid, 160.0, 3),
            3.0 * row_height - 160.0
        );
        assert_eq!(clamp_scroll_offset(-5.0, 10, ViewMode::Grid, 160.0, 3), 0.0);
        assert_eq!(clamp_scroll_offset(50.0, 3, ViewMode::Grid, 160.0, 3), 0.0);
        // Zero columns falls back to one column instead of dividing by zero.
        assert_eq!(
            clamp_scroll_offset(10_000.0, 2, ViewMode::Grid, 160.0, 0),
            2.0 * row_height - 160.0
        );
        assert_eq!(views::grid_columns_for_width(0.0), 1);
        assert!(views::grid_columns_for_width(500.0) > 1);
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
