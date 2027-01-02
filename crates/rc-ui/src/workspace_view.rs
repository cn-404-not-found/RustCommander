use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use flume::{Receiver, Sender};
use gpui::{
    canvas, div, img, prelude::*, px, relative, rgba, uniform_list, AnyElement, App, Bounds,
    ClipboardItem, Context, Entity, ExternalPaths, FocusHandle, Focusable, Image, ImageFormat,
    Modifiers, MouseButton, NavigationDirection, Pixels, Point, ScrollStrategy, SharedString,
    StyleRefinement, Subscription, UniformListScrollHandle, Window, WindowBounds,
};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::scroll::{Scrollbar, ScrollbarMode};
use gpui_component::Icon;
use gpui_kit_assets::IconName;
use rc_core::{
    archive_stem, atomic_write_toml, calculate_items_size_with_progress,
    collapse_breadcrumb_segments, compress_to_zip_with_progress, default_zip_output_path,
    detect_archive_format, extract_archive_with_progress, folder_size_cancellable_sync,
    format_entry_attributes, format_entry_type, hits_to_virtual_entries,
    rank_and_dedup_quick_jump_hits, rename_stem_range, resolve_drop_intent, t, AppConfig,
    ArchiveError, ArchiveProgress, BuiltinSearchEngine, ColumnKind, ConflictInfo, DirectoryWatcher,
    DragButton, DragModifiers, DropIntent, DropTargetKind, FolderSizeStats, HitTestMode,
    HotlistConfig, KeymapConfig, LayoutPreset, Locale, PaneId, PaneNode, PaneState, PaneTabManager,
    PaneTreeModel, PersistedPaneTabs, PersistedTabs, PortablePaths, QuickFilter, QuickJumpEngine,
    QuickJumpHit, QuickJumpScope, SearchEvent, SearchHit, SearchQuery, SortDirection, SortField,
    SortSpec, SplitDir, TabCloseResult, TabColor, TabId, TabLockMode, TabState, TabWidthMode,
    TextKey, ThemeMode, TransferControl, TransferEngine, TransferEvent, TransferJob, TransferKind,
    TransferProgress, TransferStatus, WatchEvent,
};
#[cfg(windows)]
use rc_platform::start_external_file_drag;
#[cfg(target_os = "macos")]
use rc_platform::start_external_file_drag_in_window;
use rc_platform::{
    create_desktop_shortcuts, detect_index_backend, extract_native_icon, is_default_file_manager,
    launch_sendto_target, list_drives, list_sendto_targets, native_icon_cache_key, open_default,
    open_terminal_at, read_file_clipboard, restore_default_file_manager, reveal_in_system_explorer,
    search_index, sendto_folder_path, set_default_file_manager, show_native_context_menu_ex,
    trash_paths, user_documents_dir, write_file_clipboard, ClipboardFiles, ClipboardOp, DriveInfo,
    DriveKind, IndexBackend, InstanceMessage, NativeIconData, SendToKind, SendToTarget,
};
#[cfg(any(windows, target_os = "macos"))]
use rc_platform::{show_file_properties, ExternalDragResult};
use rc_vfs::{
    EntryKind, FileEntry, FileFlags, FileSystem, LocalFs, ReadDirOptions, VfsPath, VirtualListFs,
};

use crate::pane_view::{
    breadcrumb_segments, entry_icon_name, format_modified, format_size, DragFeedbackState,
    DragVisualMode, FileDragPayload, TabDragPayload,
};
use crate::theme::{sync_component_theme, tab_color_hsla, Palette};

#[derive(Debug, Clone, PartialEq, Eq)]
enum DragHoverTarget {
    Pane(PaneId),
    Subfolder(PaneId, PathBuf),
    ParentDir(PaneId, PathBuf),
    Tab(PaneId, TabId),
    Breadcrumb(PaneId, PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DragHoverState {
    target: DragHoverTarget,
    target_pane: PaneId,
    target_dir: PathBuf,
    target_kind: DropTargetKind,
    target_label: String,
    mode: DragVisualMode,
    same_pane: bool,
}

fn is_path_equal_or_descendant(candidate: &Path, root: &Path) -> bool {
    if rc_vfs::paths_equal(candidate, root) {
        return true;
    }
    #[cfg(windows)]
    {
        let c_raw = candidate.to_string_lossy();
        let r_raw = root.to_string_lossy();
        let c = rc_vfs::strip_extended_path_prefix(&c_raw)
            .replace('/', "\\")
            .to_lowercase();
        let r = rc_vfs::strip_extended_path_prefix(&r_raw)
            .replace('/', "\\")
            .to_lowercase();
        let r_trimmed = r.trim_end_matches('\\');
        if c.trim_end_matches('\\') == r_trimmed {
            return true;
        }
        c.strip_prefix(r_trimmed)
            .is_some_and(|rest| rest.starts_with('\\'))
    }
    #[cfg(not(windows))]
    {
        candidate.starts_with(root)
    }
}

fn is_valid_paths_drop(paths: &[PathBuf], dst: &Path) -> bool {
    !paths.is_empty()
        && !paths
            .iter()
            .any(|src| is_path_equal_or_descendant(dst, src) || rc_vfs::same_parent(src, dst))
}

fn is_valid_folder_drop(payload: &FileDragPayload, dst: &Path) -> bool {
    is_valid_paths_drop(&payload.paths, dst)
}

fn drag_modifiers_from(modifiers: Modifiers) -> DragModifiers {
    DragModifiers {
        shift: modifiers.shift,
        ctrl: modifiers.control || modifiers.platform,
    }
}

fn is_offscreen_coord(x: f32, y: f32) -> bool {
    !x.is_finite()
        || !y.is_finite()
        || x <= -30000.0
        || y <= -30000.0
        || x.abs() > 32768.0
        || y.abs() > 32768.0
}

fn drop_intent_to_mode(intent: &DropIntent) -> DragVisualMode {
    match intent {
        DropIntent::Copy(_) => DragVisualMode::Copy,
        DropIntent::Move(_) => DragVisualMode::Move,
        DropIntent::ContextMenu(_) => DragVisualMode::Menu,
        DropIntent::Ignored => DragVisualMode::None,
    }
}

fn validate_item_name(name: &str) -> Result<(), &'static str> {
    if name.is_empty() || name == "." || name == ".." {
        return Err("Invalid name");
    }
    if name.contains('/') || name.contains('\\') || name.contains('\0') {
        return Err("Name cannot contain path separators");
    }
    if cfg!(windows) {
        if name
            .chars()
            .any(|c| matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
            || name.ends_with('.')
            || name.ends_with(' ')
        {
            return Err("Name contains invalid Windows characters");
        }
        let stem = name.split('.').next().unwrap_or(name).to_ascii_uppercase();
        if matches!(
            stem.as_str(),
            "CON"
                | "PRN"
                | "AUX"
                | "NUL"
                | "COM1"
                | "COM2"
                | "COM3"
                | "COM4"
                | "COM5"
                | "COM6"
                | "COM7"
                | "COM8"
                | "COM9"
                | "LPT1"
                | "LPT2"
                | "LPT3"
                | "LPT4"
                | "LPT5"
                | "LPT6"
                | "LPT7"
                | "LPT8"
                | "LPT9"
        ) {
            return Err("Name is reserved by Windows");
        }
    }
    Ok(())
}

fn expand_address_input(raw: &str) -> String {
    let trimmed = raw.trim();
    let unquoted = if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    };
    if unquoted == "~" || unquoted.starts_with("~/") || unquoted.starts_with("~\\") {
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
        if let Some(h) = home {
            let mut pb = PathBuf::from(h);
            let rest = unquoted[1..].trim_start_matches(['/', '\\']);
            if !rest.is_empty() {
                pb.push(rest);
            }
            return pb.to_string_lossy().into_owned();
        }
    }
    unquoted.to_string()
}

fn drop_target_label(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

fn drive_kind_label(locale: Locale, kind: DriveKind) -> &'static str {
    match kind {
        DriveKind::Fixed => t(locale, TextKey::DriveKindFixed),
        DriveKind::Removable => t(locale, TextKey::DriveKindRemovable),
        DriveKind::Network => t(locale, TextKey::DriveKindNetwork),
        DriveKind::Optical => t(locale, TextKey::DriveKindOptical),
        DriveKind::RamDisk => t(locale, TextKey::DriveKindRamDisk),
        DriveKind::Root => t(locale, TextKey::DriveKindRoot),
        DriveKind::Unknown => t(locale, TextKey::DriveKindUnknown),
    }
}

fn localized_tab_title(tab: &TabState, locale: Locale) -> String {
    if let Some(alias) = tab.alias.as_deref().filter(|s| !s.is_empty()) {
        return alias.to_string();
    }
    let name_of = |p: &VfsPath| -> String {
        if matches!(p, VfsPath::Drives) {
            t(locale, TextKey::ThisPc).to_string()
        } else {
            p.display_name()
        }
    };
    if tab.lock_mode.is_locked() {
        if let Some(root) = &tab.locked_root {
            let root_name = name_of(root);
            if tab.lock_mode == TabLockMode::LockedAllowDirChange && tab.current_path != *root {
                return format!("{} ({})", root_name, name_of(&tab.current_path));
            }
            return root_name;
        }
    }
    name_of(&tab.current_path)
}

fn apply_drop_highlight(
    style: StyleRefinement,
    intent: &DropIntent,
    pal: Palette,
) -> StyleRefinement {
    match intent {
        DropIntent::Copy(_) => style
            .border_2()
            .border_color(pal.drop_copy_border)
            .bg(pal.drop_copy_bg)
            .rounded(px(4.0)),
        DropIntent::Move(_) => style
            .border_2()
            .border_color(pal.drop_move_border)
            .bg(pal.drop_move_bg)
            .rounded(px(4.0)),
        DropIntent::ContextMenu(_) => style
            .border_2()
            .border_color(pal.accent)
            .bg(pal.bg_row_selected)
            .rounded(px(4.0)),
        DropIntent::Ignored => style,
    }
}

fn drop_mode_border_bg(mode: DragVisualMode, pal: Palette) -> (gpui::Hsla, gpui::Hsla) {
    match mode {
        DragVisualMode::Copy => (pal.drop_copy_border, pal.drop_copy_bg),
        DragVisualMode::Move => (pal.drop_move_border, pal.drop_move_bg),
        DragVisualMode::Menu => (pal.accent, pal.bg_row_selected),
        DragVisualMode::None => (rgba(0x00000000).into(), rgba(0x00000000).into()),
    }
}

fn drop_action_badge(mode: DragVisualMode, locale: Locale, fs: f32, pal: Palette) -> gpui::Div {
    let (bg, label) = match mode {
        DragVisualMode::Copy => (pal.drop_copy_badge_bg, t(locale, TextKey::DragCopyHere)),
        DragVisualMode::Move => (pal.drop_move_badge_bg, t(locale, TextKey::DragMoveHere)),
        DragVisualMode::Menu => (pal.accent, t(locale, TextKey::DragMenu)),
        DragVisualMode::None => (pal.bg_button, ""),
    };
    div()
        .px(px(6.0))
        .py(px(1.0))
        .rounded(px(4.0))
        .bg(bg)
        .text_size(px((fs - 1.5).max(10.0)))
        .text_color(pal.badge_text)
        .whitespace_nowrap()
        .child(label)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum QuickJumpAction {
    Open,
    Locate,
    NewTab,
    OppositePane,
    CopyPath,
    OpenTerminal,
    RevealInSystem,
}

impl QuickJumpAction {
    pub const ALL: [Self; 7] = [
        Self::Open,
        Self::Locate,
        Self::NewTab,
        Self::OppositePane,
        Self::CopyPath,
        Self::OpenTerminal,
        Self::RevealInSystem,
    ];
}

pub(crate) fn index_backend_to_engine(backend: IndexBackend) -> QuickJumpEngine {
    match backend {
        IndexBackend::Everything => QuickJumpEngine::Everything,
        IndexBackend::Spotlight => QuickJumpEngine::Spotlight,
        IndexBackend::Plocate => QuickJumpEngine::Plocate,
    }
}

fn quick_jump_hit_from_path(
    path: PathBuf,
    is_dir: bool,
    current_dir: Option<&Path>,
) -> QuickJumpHit {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| path.to_string_lossy().into_owned());
    let parent_display = path
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let in_current_tree = current_dir.is_some_and(|dir| path.starts_with(dir) && path != dir);
    QuickJumpHit {
        name,
        path,
        parent_display,
        is_dir,
        in_current_tree,
    }
}

#[derive(Debug)]
pub(crate) enum UiMessage {
    DirLoaded {
        pane: PaneId,
        generation: u64,
        expected_path: VfsPath,
        result: Result<Vec<FileEntry>, String>,
    },
    DrivesLoaded(Vec<DriveInfo>),
    FolderSizeReady {
        generation: u64,
        path: PathBuf,
        size: u64,
    },
    FolderSizeProgress {
        generation: u64,
        stats: FolderSizeStats,
        done: bool,
        cancelled: bool,
    },
    NativeIconReady {
        key: String,
        icon: Option<Arc<Image>>,
    },
    ArchiveProgress {
        generation: u64,
        progress: ArchiveProgress,
    },
    ArchiveFinished {
        generation: u64,
        target_dir: PathBuf,
        output_path: Option<PathBuf>,
        message: String,
        is_error: bool,
        cancelled: bool,
    },
    PruneCutPaths(Vec<PathBuf>),
    ToastClear {
        token: u64,
    },
    DeleteFinished {
        pane: PaneId,
        paths: Vec<PathBuf>,
        message: Option<String>,
        is_error: bool,
    },
    SendToDone {
        message: String,
        is_error: bool,
    },
    Transfer(TransferEvent),
    Search {
        generation: u64,
        event: SearchEvent,
    },
    SearchEngineInfo {
        generation: u64,
        engine: QuickJumpEngine,
    },
    QuickJumpResults {
        generation: u64,
        hits: Vec<QuickJumpHit>,
        engine: QuickJumpEngine,
        done: bool,
    },
    FsChanged(PathBuf),
    IncomingInstancePaths(InstanceMessage),
}

#[derive(Debug, Clone)]
pub(crate) enum ContextMenuKind {
    Item { target: PathBuf, is_dir: bool },
    BlankArea,
    Tab { tab_index: usize },
    ColumnHeader,
}

#[derive(Debug, Clone)]
pub(crate) enum ActiveModal {
    None,
    Conflict {
        info: ConflictInfo,
        respond: Sender<rc_core::ConflictDecision>,
        apply_to_all: bool,
    },
    Search {
        hits: Vec<SearchHit>,
        searching: bool,
        scanned: usize,
        matched: usize,
        case_sensitive: bool,
        use_regex: bool,
        include_subdirs: bool,
        engine: Option<QuickJumpEngine>,
        error: Option<String>,
    },
    QuickJump {
        scope: QuickJumpScope,
        hits: Vec<QuickJumpHit>,
        selected_idx: usize,
        searching: bool,
        engine: Option<QuickJumpEngine>,
        action_menu_open: bool,
        action_idx: usize,
    },
    Settings {
        active_tab: usize, // 0 = fonts/theme, 1 = behavior/list, 2 = tools
    },
    Rename {
        pane: PaneId,
        target_path: PathBuf,
        is_dir: bool,
        stem_selected: bool,
    },
    NewItem {
        pane: PaneId,
        is_dir: bool,
    },
    AddressBar {
        pane: PaneId,
    },
    TabAlias {
        pane: PaneId,
        tab_index: usize,
        color: TabColor,
    },
    Hotlist,
    ContextMenu {
        pane: PaneId,
        kind: ContextMenuKind,
        position: Point<Pixels>,
    },
    RightDragMenu {
        sources: Vec<PathBuf>,
        target_dir: PathBuf,
    },
    ConfirmDelete {
        pane: PaneId,
        paths: Vec<PathBuf>,
        permanent: bool,
    },
    About {
        active_tab: usize, // 0 = Info, 1 = Shortcuts
    },
    Properties {
        path: PathBuf,
        entry: FileEntry,
        folder_size: Option<u64>,
        measuring: bool,
    },
    FolderSize {
        targets: Vec<PathBuf>,
        display_label: String,
        stats: FolderSizeStats,
        calculating: bool,
        cancelled: bool,
    },
    TabDropMenu {
        source_pane: PaneId,
        source_index: usize,
        target_pane: PaneId,
        target_index: usize,
        position: Point<Pixels>,
    },
    ConfirmCloseLockedTab {
        pane: PaneId,
        tab_index: usize,
        title: String,
    },
    SendToMenu {
        pane: PaneId,
        paths: Vec<PathBuf>,
        targets: Vec<SendToTarget>,
        position: Point<Pixels>,
    },
    LayoutPicker {
        position: Point<Pixels>,
    },
    MultiRename,
    MaskSelect {
        pane: PaneId,
        select: bool,
    },
    TransferConfirm {
        kind: TransferKind,
        sources: Vec<PathBuf>,
        dst_dir: PathBuf,
    },
    SyncChecklist,
}

pub(crate) struct PaneUiState {
    pub scroll: UniformListScrollHandle,
    pub x_scroll: gpui::ScrollHandle,
    pub last_loaded_path: Option<VfsPath>,
    pub dir_reload_gen: u64,
    pub pending_select_cursor: bool,
}

impl PaneUiState {
    pub(crate) fn new() -> Self {
        Self {
            scroll: UniformListScrollHandle::new(),
            x_scroll: gpui::ScrollHandle::new(),
            last_loaded_path: None,
            dir_reload_gen: 0,
            pending_select_cursor: false,
        }
    }
}

type PaneListBounds = Arc<RwLock<HashMap<PaneId, Bounds<Pixels>>>>;
type SplitBoundsMap = Arc<RwLock<HashMap<u32, Bounds<Pixels>>>>;

#[derive(Debug, Clone)]
struct MarqueeState {
    pane: PaneId,
    origin: Point<Pixels>,
    origin_content_y: f32,
    current: Point<Pixels>,
    active: bool,
    additive: bool,
    toggle: bool,
    base_selection: HashSet<PathBuf>,
}

pub struct RustCommanderWorkspace {
    pub config: AppConfig,
    pub paths: PortablePaths,
    pub hotlist: HotlistConfig,
    pub keymap: KeymapConfig,
    pub model: PaneTreeModel,
    pub virtual_lists: VirtualListFs,
    pub drives: Vec<DriveInfo>,
    pub persist_enabled: bool,
    pub(crate) focus_handle: FocusHandle,
    rt: tokio::runtime::Handle,
    msg_tx: Sender<UiMessage>,
    msg_rx: Receiver<UiMessage>,
    _watcher: Option<DirectoryWatcher>,
    pub(crate) active_transfer: Option<(TransferProgress, TransferControl)>,
    active_transfer_sources: Vec<PathBuf>,
    active_archive: Option<(ArchiveProgress, Arc<AtomicBool>)>,
    archive_gen: u64,
    pub(crate) toast: Option<(String, bool, u64)>,
    toast_token: u64,
    pub(crate) transfer_queue: VecDeque<(TransferKind, Vec<PathBuf>, PathBuf, Option<String>)>,
    pub(crate) transfer_minimized: bool,
    pub(crate) multi_rename: Option<crate::tc_features::MultiRenameState>,
    pub(crate) last_rename_undo: Option<rc_core::RenameUndoBatch>,
    pub(crate) last_mask_spec: String,
    pub(crate) dir_compare: Option<crate::tc_features::DirCompareState>,
    pub(crate) recording_keymap_action: Option<rc_core::Action>,
    pub(crate) keymap_pending_conflict:
        Option<(rc_core::Action, rc_core::KeyStroke, rc_core::Action)>,
    next_job_id: u64,
    cut_paths: HashSet<PathBuf>,
    pub(crate) folder_size_cancel: Option<Arc<AtomicBool>>,
    folder_size_gen: u64,
    props_measure_cancel: Option<Arc<AtomicBool>>,
    props_measure_gen: u64,
    pending_conflicts: VecDeque<(ConflictInfo, Sender<rc_core::ConflictDecision>)>,
    pub(crate) search_cancel: Option<Arc<AtomicBool>>,
    search_gen: u64,
    pub(crate) search_scroll: UniformListScrollHandle,
    pub(crate) quick_jump_cancel: Option<Arc<AtomicBool>>,
    quick_jump_gen: u64,
    pub(crate) quick_jump_scroll: UniformListScrollHandle,
    pub(crate) quick_jump_pos: Option<(f32, f32)>,
    pub(crate) modal_pos: Option<(f32, f32)>,
    /// `(offset_x, offset_y, card_w, is_quick_jump)` while dragging a modal titlebar.
    pub(crate) dragging_modal: Option<(f32, f32, f32, bool)>,
    pub(crate) modal: ActiveModal,
    pub(crate) status_note: String,
    item_click_consumed_pos: Option<Point<Pixels>>,
    pending_item_click: Option<(PaneId, usize, PathBuf, bool)>,
    last_empty_click: Option<(PaneId, Instant, Point<Pixels>)>,
    last_item_click: Option<(PaneId, PathBuf, Instant)>,
    #[cfg_attr(not(windows), allow(dead_code))]
    external_drag_dispatched: bool,
    drag_hover: Option<DragHoverState>,
    drag_hover_candidate: Option<DragHoverState>,
    drag_active_feedback: Option<Arc<RwLock<DragFeedbackState>>>,
    drag_active_source: Option<(PaneId, MouseButton)>,
    created_at: Instant,
    pane_ui: HashMap<PaneId, PaneUiState>,
    pane_list_bounds: PaneListBounds,
    split_bounds: SplitBoundsMap,
    marquee: Option<MarqueeState>,
    marquee_finished_at: Option<Instant>,
    resizing_split: Option<(u32, SplitDir)>,
    /// `(pane, target_col, start_x, start_w)` where `None` is the `Name` column.
    resizing_column: Option<(PaneId, Option<ColumnKind>, f32, f32)>,
    /// `(pane, col, start_x, active, target_insert_slot)` while dragging a column header.
    dragging_column: Option<(PaneId, ColumnKind, f32, bool, Option<usize>)>,
    pub(crate) pending_sync_filter: bool,
    pending_activate_window: bool,
    pub(crate) app_icon: Arc<Image>,
    native_icon_cache: HashMap<String, Option<Arc<Image>>>,
    native_icon_order: VecDeque<String>,
    native_icon_inflight: HashSet<String>,
    pub(crate) default_fm_active: bool,
    // Native IME-capable inputs (gpui-component)
    pub(crate) quick_jump_input: Entity<InputState>,
    pub(crate) search_root_input: Entity<InputState>,
    pub(crate) search_name_input: Entity<InputState>,
    pub(crate) search_content_input: Entity<InputState>,
    pub(crate) modal_text_input: Entity<InputState>,
    pub(crate) quick_filter_input: Entity<InputState>,
    pub(crate) settings_ui_font_input: Entity<InputState>,
    pub(crate) settings_list_font_input: Entity<InputState>,
    pub(crate) settings_everything_input: Entity<InputState>,
    pub(crate) settings_terminal_input: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

fn native_icon_to_gpui_image(data: NativeIconData) -> Option<Arc<Image>> {
    match data {
        NativeIconData::Png(bytes) => Some(Arc::new(Image::from_bytes(ImageFormat::Png, bytes))),
        NativeIconData::Rgba {
            width,
            height,
            pixels,
        } => {
            use image::ImageEncoder;
            let mut png_bytes = Vec::new();
            let enc = image::codecs::png::PngEncoder::new(&mut png_bytes);
            enc.write_image(&pixels, width, height, image::ExtendedColorType::Rgba8)
                .ok()?;
            Some(Arc::new(Image::from_bytes(ImageFormat::Png, png_bytes)))
        }
    }
}

fn calculate_column_drop_slot(
    visible_cols: &[(ColumnKind, f32)],
    dragged: ColumnKind,
    dx: f32,
) -> Option<usize> {
    let from_idx = visible_cols.iter().position(|(c, _)| *c == dragged)?;
    let mut centers = Vec::with_capacity(visible_cols.len());
    let mut cursor = 0.0_f32;
    for &(_, w) in visible_cols {
        let span = 6.0 + w;
        centers.push(cursor + span * 0.5);
        cursor += span;
    }
    let virtual_x = centers[from_idx] + dx;
    let slot = centers
        .iter()
        .position(|&c| virtual_x < c)
        .unwrap_or(visible_cols.len());
    Some(slot)
}

impl Focusable for RustCommanderWorkspace {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl RustCommanderWorkspace {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        mut config: AppConfig,
        paths: PortablePaths,
        hotlist: HotlistConfig,
        mut keymap: KeymapConfig,
        persisted_tabs: PersistedTabs,
        initial_paths: Vec<PathBuf>,
        initial_select: bool,
        initial_new_tab: bool,
        incoming_rx: Option<std::sync::mpsc::Receiver<InstanceMessage>>,
        persist_enabled: bool,
        rt: tokio::runtime::Handle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let migrated = config.migrate_if_needed();
        config.clamp_metrics();
        keymap.fill_missing_defaults();
        sync_component_theme(config.theme, Some(window), cx);

        let default_dir = std::env::current_dir()
            .ok()
            .filter(|p| p != Path::new("/"))
            .or_else(|| {
                std::env::var_os("HOME")
                    .or_else(|| std::env::var_os("USERPROFILE"))
                    .map(PathBuf::from)
            })
            .unwrap_or_else(|| PathBuf::from("/"));
        let initial_fallbacks: Vec<VfsPath> = initial_paths
            .iter()
            .map(|p| {
                VfsPath::Local(if initial_select || p.is_file() {
                    p.parent()
                        .map(PathBuf::from)
                        .unwrap_or_else(|| default_dir.clone())
                } else {
                    p.clone()
                })
            })
            .collect();
        let all_init_paths = initial_paths;
        let sort_spec = SortSpec {
            dirs_first: config.dirs_first,
            ..SortSpec::default()
        };
        let show_hidden = config.show_hidden;
        let mut panes = std::collections::BTreeMap::new();
        for (idx, (key, pt)) in persisted_tabs.panes.iter().enumerate() {
            if let Some(id) = PaneId::from_key(key) {
                let fallback = initial_fallbacks
                    .get(idx)
                    .cloned()
                    .unwrap_or_else(|| VfsPath::Local(default_dir.clone()));
                let mgr = PaneTabManager::from_persisted(pt.tabs.clone(), pt.active, fallback);
                panes.insert(id, PaneState::new(mgr, sort_spec, show_hidden));
            }
        }
        let tree_leaves = config.layout_tree.visible_panes();
        for (idx, id) in tree_leaves.iter().enumerate() {
            panes.entry(*id).or_insert_with(|| {
                let fallback = initial_fallbacks
                    .get(idx)
                    .cloned()
                    .unwrap_or_else(|| VfsPath::Local(default_dir.clone()));
                PaneState::new(PaneTabManager::new(fallback), sort_spec, show_hidden)
            });
        }
        let model = PaneTreeModel::new_from_layout(
            panes,
            config.layout_tree.clone(),
            config.layout_preset,
            persisted_tabs.active_pane,
            persisted_tabs.last_active_pane,
            config.maximized_pane,
            |_id| {
                PaneState::new(
                    PaneTabManager::new(VfsPath::Local(default_dir.clone())),
                    sort_spec,
                    show_hidden,
                )
            },
        );
        config.record_layout_state(model.preset, &model.root, model.maximized);
        let mut pane_ui = HashMap::new();
        for id in model.all_pane_ids() {
            pane_ui.insert(id, PaneUiState::new());
        }

        let (msg_tx, msg_rx) = flume::unbounded();
        let watcher = match DirectoryWatcher::new(Duration::from_millis(150)) {
            Ok((w, wrx)) => {
                let tx = msg_tx.clone();
                std::thread::spawn(move || {
                    while let Ok(WatchEvent::Changed(dir)) = wrx.recv() {
                        let _ = tx.send(UiMessage::FsChanged(dir));
                    }
                });
                Some(w)
            }
            Err(e) => {
                tracing::warn!(error = %e, "directory watcher unavailable");
                None
            }
        };

        if let Some(rx) = incoming_rx {
            let tx = msg_tx.clone();
            std::thread::spawn(move || {
                while let Ok(msg) = rx.recv() {
                    let _ = tx.send(UiMessage::IncomingInstancePaths(msg));
                }
            });
        }

        let locale = config.locale;
        let quick_jump_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t(locale, TextKey::QuickJumpPlaceholder))
        });
        let search_root_input = cx.new(|cx| InputState::new(window, cx));
        let search_name_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t(locale, TextKey::SearchNamePlaceholder))
        });
        let search_content_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t(locale, TextKey::SearchContentPlaceholder))
        });
        let modal_text_input = cx.new(|cx| InputState::new(window, cx));
        let quick_filter_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t(locale, TextKey::SmartFilterPlaceholder))
        });
        let settings_ui_font_input = cx.new(|cx| InputState::new(window, cx));
        let settings_list_font_input = cx.new(|cx| InputState::new(window, cx));
        let settings_everything_input = cx.new(|cx| InputState::new(window, cx));
        let settings_terminal_input = cx.new(|cx| InputState::new(window, cx));

        let mut subs = Vec::new();
        subs.push(cx.subscribe_in(
            &quick_jump_input,
            window,
            |this, state, ev: &InputEvent, _window, cx| {
                if matches!(ev, InputEvent::Change) {
                    let query = state.read(cx).value().to_string();
                    this.on_quick_jump_query_changed(query, cx);
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &modal_text_input,
            window,
            |this, _state, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.submit_modal(window, cx);
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &search_name_input,
            window,
            |this, _state, ev: &InputEvent, _window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.start_search_from_inputs(cx);
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &search_content_input,
            window,
            |this, _state, ev: &InputEvent, _window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.start_search_from_inputs(cx);
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &search_root_input,
            window,
            |this, _state, ev: &InputEvent, _window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.start_search_from_inputs(cx);
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &quick_filter_input,
            window,
            |this, state, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => {
                    let q = state.read(cx).value().to_string();
                    this.model.active_pane_mut().set_quick_filter(q);
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    window.focus(&this.focus_handle, cx);
                    cx.notify();
                }
                _ => {}
            },
        ));
        subs.push(cx.subscribe_in(
            &settings_ui_font_input,
            window,
            |this, state, ev: &InputEvent, _window, cx| {
                if matches!(ev, InputEvent::Change) {
                    let v = state.read(cx).value().trim().to_string();
                    this.config.ui_font_family = if v.is_empty() {
                        AppConfig::default().ui_font_family
                    } else {
                        v
                    };
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &settings_list_font_input,
            window,
            |this, state, ev: &InputEvent, _window, cx| {
                if matches!(ev, InputEvent::Change) {
                    let v = state.read(cx).value().trim().to_string();
                    this.config.list_font_family = if v.is_empty() {
                        AppConfig::default().list_font_family
                    } else {
                        v
                    };
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &settings_everything_input,
            window,
            |this, state, ev: &InputEvent, _window, cx| {
                if matches!(ev, InputEvent::Change) {
                    let v = state.read(cx).value().trim().to_string();
                    this.config.everything_instance = if v.is_empty() { None } else { Some(v) };
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &settings_terminal_input,
            window,
            |this, state, ev: &InputEvent, _window, cx| {
                if matches!(ev, InputEvent::Change) {
                    let v = state.read(cx).value().trim().to_string();
                    this.config.custom_terminal = if v.is_empty() { None } else { Some(v) };
                }
            },
        ));

        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);

        subs.push(cx.observe_window_bounds(window, |this, window, _cx| {
            this.capture_window_bounds(window, false);
        }));
        subs.push(cx.on_app_quit(|this, _cx| {
            this.persist_state();
            async {}
        }));
        let ws_weak = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            let _ = ws_weak.update(cx, |this, _cx| {
                this.capture_window_bounds(window, true);
                this.persist_state();
            });
            true
        });

        let app_icon = Arc::new(Image::from_bytes(
            ImageFormat::Png,
            include_bytes!("../../rc-app/resources/icons/rust-commander-256.png").to_vec(),
        ));

        let async_rx = msg_rx.clone();
        cx.spawn(async move |this, cx| {
            while let Ok(msg) = async_rx.recv_async().await {
                if this
                    .update(cx, |ws, cx| {
                        ws.handle_message(msg);
                        ws.drain_messages();
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();

        let mut this = Self {
            config,
            paths,
            hotlist,
            keymap,
            model,
            virtual_lists: VirtualListFs::new(),
            drives: Vec::new(),
            persist_enabled,
            focus_handle,
            rt,
            msg_tx,
            msg_rx,
            _watcher: watcher,
            active_transfer: None,
            active_transfer_sources: Vec::new(),
            active_archive: None,
            archive_gen: 0,
            toast: None,
            toast_token: 0,
            transfer_queue: VecDeque::new(),
            transfer_minimized: false,
            multi_rename: None,
            last_rename_undo: None,
            last_mask_spec: "*.rs;*.toml".to_string(),
            dir_compare: None,
            recording_keymap_action: None,
            keymap_pending_conflict: None,
            next_job_id: 1,
            cut_paths: HashSet::new(),
            folder_size_cancel: None,
            folder_size_gen: 0,
            props_measure_cancel: None,
            props_measure_gen: 0,
            pending_conflicts: VecDeque::new(),
            search_cancel: None,
            search_gen: 0,
            search_scroll: UniformListScrollHandle::new(),
            quick_jump_cancel: None,
            quick_jump_gen: 0,
            quick_jump_scroll: UniformListScrollHandle::new(),
            quick_jump_pos: None,
            modal_pos: None,
            dragging_modal: None,
            modal: ActiveModal::None,
            status_note: String::new(),
            item_click_consumed_pos: None,
            pending_item_click: None,
            last_empty_click: None,
            last_item_click: None,
            external_drag_dispatched: false,
            drag_hover: None,
            drag_hover_candidate: None,
            drag_active_feedback: None,
            drag_active_source: None,
            created_at: Instant::now(),
            pane_ui,
            pane_list_bounds: Arc::new(RwLock::new(HashMap::new())),
            split_bounds: Arc::new(RwLock::new(HashMap::new())),
            marquee: None,
            marquee_finished_at: None,
            resizing_split: None,
            resizing_column: None,
            dragging_column: None,
            pending_sync_filter: false,
            pending_activate_window: false,
            app_icon,
            native_icon_cache: HashMap::new(),
            native_icon_order: VecDeque::new(),
            native_icon_inflight: HashSet::new(),
            default_fm_active: is_default_file_manager(),
            quick_jump_input,
            search_root_input,
            search_name_input,
            search_content_input,
            modal_text_input,
            quick_filter_input,
            settings_ui_font_input,
            settings_list_font_input,
            settings_everything_input,
            settings_terminal_input,
            _subscriptions: subs,
        };

        this.refresh_drives();
        let tree_panes = this.model.tree_panes();
        let mut loaded_panes: HashSet<PaneId> = HashSet::new();
        for (idx, path) in all_init_paths.into_iter().enumerate() {
            if let Some(&target_pane) = tree_panes.get(idx) {
                if this.open_external_path(target_pane, path, initial_select, initial_new_tab) {
                    loaded_panes.insert(target_pane);
                }
            } else {
                let first = tree_panes[0];
                if this.open_external_path(first, path, initial_select, true) {
                    loaded_panes.insert(first);
                }
            }
        }
        for id in tree_panes {
            if !loaded_panes.contains(&id) {
                this.reload_pane(id);
            }
        }
        this.sync_watched_dirs();
        if migrated {
            this.persist_state();
        }
        this
    }

    fn capture_window_bounds(&mut self, window: &Window, force: bool) {
        let early = self.created_at.elapsed() < Duration::from_millis(600);
        if !force && early {
            return;
        }
        let wb = window.window_bounds();
        // macOS GPUI's `window_bounds()` never returns `WindowBounds::Maximized`, so
        // also check `window.is_maximized()` to keep `RememberLast` accurate on macOS.
        let is_max = window.is_maximized();
        match wb {
            WindowBounds::Windowed(b) => {
                if is_max {
                    self.config.window_geometry.maximized = true;
                } else {
                    let x = f32::from(b.origin.x);
                    let y = f32::from(b.origin.y);
                    let w = f32::from(b.size.width);
                    let h = f32::from(b.size.height);
                    if is_offscreen_coord(x, y)
                        || !w.is_finite()
                        || !h.is_finite()
                        || w < 100.0
                        || h < 100.0
                    {
                        return;
                    }
                    if early && self.config.window_geometry.maximized {
                        return;
                    }
                    self.config.window_geometry.maximized = false;
                    self.config.window_geometry.x = Some(x);
                    self.config.window_geometry.y = Some(y);
                    self.config.window_geometry.width = w;
                    self.config.window_geometry.height = h;
                }
            }
            WindowBounds::Maximized(_) => {
                self.config.window_geometry.maximized = true;
            }
            WindowBounds::Fullscreen(_) => {
                // Leave maximized state and restore bounds untouched.
                return;
            }
        }
        self.config.clamp_metrics();
    }

    fn has_conflict_modal(&self) -> bool {
        matches!(self.modal, ActiveModal::Conflict { .. })
    }

    fn dismiss_context_menu(&mut self) {
        if matches!(
            self.modal,
            ActiveModal::ContextMenu { .. } | ActiveModal::LayoutPicker { .. }
        ) {
            self.modal = ActiveModal::None;
        }
    }

    pub(crate) fn cancel_modal_workers(&mut self) {
        if let Some(cancel) = self.quick_jump_cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.quick_jump_gen = self.quick_jump_gen.wrapping_add(1);
        if let Some(cancel) = self.folder_size_cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.folder_size_gen = self.folder_size_gen.wrapping_add(1);
        if let Some(cancel) = self.search_cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.search_gen = self.search_gen.wrapping_add(1);
        if let Some(cancel) = self.props_measure_cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.props_measure_gen = self.props_measure_gen.wrapping_add(1);
    }

    fn invalidate_folder_sizes_for(&mut self, paths: &[PathBuf]) {
        if paths.is_empty() {
            return;
        }
        for p in self.model.all_pane_ids() {
            let sizes = &mut self.model.pane_mut(p).folder_sizes;
            if sizes.is_empty() {
                continue;
            }
            sizes.retain(|cached, _| {
                !paths.iter().any(|target| {
                    cached == target || target.starts_with(cached) || cached.starts_with(target)
                })
            });
        }
    }

    fn spawn_prune_cut_paths(&self, candidates: Vec<PathBuf>) {
        if candidates.is_empty() {
            return;
        }
        let tx = self.msg_tx.clone();
        self.rt.spawn(async move {
            let gone = tokio::task::spawn_blocking(move || {
                candidates
                    .into_iter()
                    .filter(|p| std::fs::symlink_metadata(p).is_err())
                    .collect::<Vec<_>>()
            })
            .await
            .unwrap_or_default();
            if !gone.is_empty() {
                let _ = tx.send(UiMessage::PruneCutPaths(gone));
            }
        });
    }

    fn pane_ui(&self, pane: PaneId) -> &PaneUiState {
        self.pane_ui
            .get(&pane)
            .expect("PaneUiState must exist for PaneId")
    }

    fn pane_ui_mut(&mut self, pane: PaneId) -> &mut PaneUiState {
        self.pane_ui.entry(pane).or_insert_with(PaneUiState::new)
    }

    fn scroll_handle(&self, pane: PaneId) -> &UniformListScrollHandle {
        &self.pane_ui(pane).scroll
    }

    fn scroll_cursor_into_view(&self, pane: PaneId, strategy: ScrollStrategy) {
        let state = self.model.pane(pane);
        let entry_offset = usize::from(!matches!(state.current_path(), VfsPath::Drives));
        self.scroll_handle(pane)
            .scroll_to_item(state.cursor_index + entry_offset, strategy);
    }

    fn set_pending_select_flag(&mut self, pane: PaneId, value: bool) {
        self.pane_ui_mut(pane).pending_select_cursor = value;
    }

    fn take_pending_select_flag(&mut self, pane: PaneId) -> bool {
        std::mem::take(&mut self.pane_ui_mut(pane).pending_select_cursor)
    }

    pub(crate) fn reload_visible_panes(&mut self) {
        for id in self.model.visible_panes() {
            self.reload_pane(id);
        }
    }

    pub(crate) fn apply_layout_preset(&mut self, preset: LayoutPreset) {
        let default_path = self.model.active_pane().current_path().clone();
        let default_path = if matches!(default_path, VfsPath::VirtualList { .. }) {
            VfsPath::Drives
        } else {
            default_path
        };
        let sort_spec = SortSpec {
            dirs_first: self.config.dirs_first,
            ..SortSpec::default()
        };
        let show_hidden = self.config.show_hidden;
        let tree_override = self.config.preset_tree_snapshot(preset);
        let created = self.model.apply_preset(preset, tree_override, |_id| {
            PaneState::new(
                PaneTabManager::new(default_path.clone()),
                sort_spec,
                show_hidden,
            )
        });
        self.config
            .record_layout_state(self.model.preset, &self.model.root, self.model.maximized);
        for id in &created {
            self.pane_ui.entry(*id).or_insert_with(PaneUiState::new);
        }
        let valid_splits: HashSet<u32> = self.model.root.split_ids().into_iter().collect();
        if let Ok(mut g) = self.split_bounds.write() {
            g.retain(|k, _| valid_splits.contains(k));
        }
        let visible_panes: HashSet<PaneId> = self.model.visible_panes().into_iter().collect();
        if let Ok(mut g) = self.pane_list_bounds.write() {
            g.retain(|k, _| visible_panes.contains(k));
        }
        self.resizing_split = None;
        for id in self.model.visible_panes() {
            if created.contains(&id) || self.pane_ui(id).last_loaded_path.is_none() {
                self.reload_pane(id);
            }
        }
        self.pending_sync_filter = true;
        self.sync_watched_dirs();
        self.persist_state();
    }

    pub(crate) fn swap_active_with_target(&mut self) {
        let Some((a, b)) = self.model.swap_active_with_target() else {
            return;
        };
        let a_was_loading = self.model.pane(a).is_loading;
        let b_was_loading = self.model.pane(b).is_loading;
        let ui_a = self.pane_ui.remove(&a).unwrap_or_else(PaneUiState::new);
        let ui_b = self.pane_ui.remove(&b).unwrap_or_else(PaneUiState::new);
        self.pane_ui.insert(a, ui_b);
        self.pane_ui.insert(b, ui_a);
        self.pane_ui_mut(a).dir_reload_gen = self.pane_ui(a).dir_reload_gen.wrapping_add(1);
        self.pane_ui_mut(b).dir_reload_gen = self.pane_ui(b).dir_reload_gen.wrapping_add(1);
        if a_was_loading {
            self.reload_pane(a);
        }
        if b_was_loading {
            self.reload_pane(b);
        }
        self.pending_item_click = None;
        self.pending_sync_filter = true;
        self.sync_watched_dirs();
        self.persist_state();
    }

    fn render_split_divider(
        &self,
        split_id: u32,
        dir: SplitDir,
        pal: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_row = dir == SplitDir::Row;
        let id = SharedString::from(format!("split-divider-{split_id}"));
        let bar = if is_row {
            div()
                .id(id)
                .w(px(6.0))
                .h_full()
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .cursor_col_resize()
                .hover(|s| s.bg(pal.accent))
                .child(div().w(px(2.0)).h(px(32.0)).rounded_full().bg(pal.border))
        } else {
            div()
                .id(id)
                .h(px(6.0))
                .w_full()
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .cursor_row_resize()
                .hover(|s| s.bg(pal.accent))
                .child(div().h(px(2.0)).w(px(32.0)).rounded_full().bg(pal.border))
        };
        bar.on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, ev: &gpui::MouseDownEvent, _w, cx| {
                this.dismiss_context_menu();
                if ev.click_count >= 2 {
                    this.model.root.set_ratio(split_id, 0.5);
                    this.resizing_split = None;
                    this.persist_state();
                } else {
                    this.resizing_split = Some((split_id, dir));
                }
                cx.stop_propagation();
                cx.notify();
            }),
        )
        .into_any_element()
    }

    fn render_pane_node(
        &mut self,
        node: &PaneNode,
        pal: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match node {
            PaneNode::Leaf { pane } => self.render_pane(*pane, pal, cx).into_any_element(),
            PaneNode::Split {
                id,
                dir,
                ratio,
                first,
                second,
            } => {
                let split_id = *id;
                let split_dir = *dir;
                let r = ratio.clamp(rc_core::MIN_SPLIT_RATIO, rc_core::MAX_SPLIT_RATIO);
                let first_el = self.render_pane_node(first, pal, cx);
                let second_el = self.render_pane_node(second, pal, cx);
                let divider = self.render_split_divider(split_id, split_dir, pal, cx);
                let bounds_store = self.split_bounds.clone();
                let probe = canvas(
                    move |bounds, _w, _cx| {
                        if let Ok(mut g) = bounds_store.write() {
                            g.insert(split_id, bounds);
                        }
                    },
                    |_bounds, _state, _w, _cx| {},
                )
                .absolute()
                .inset_0();
                let container = match split_dir {
                    SplitDir::Row => div()
                        .relative()
                        .flex()
                        .flex_row()
                        .flex_1()
                        .min_w(px(0.0))
                        .min_h(px(0.0))
                        .w_full()
                        .h_full()
                        .child(
                            div()
                                .w(relative(r))
                                .min_w(px(0.0))
                                .min_h(px(0.0))
                                .h_full()
                                .child(first_el),
                        )
                        .child(divider)
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .min_h(px(0.0))
                                .h_full()
                                .child(second_el),
                        )
                        .child(probe),
                    SplitDir::Column => div()
                        .relative()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w(px(0.0))
                        .min_h(px(0.0))
                        .w_full()
                        .h_full()
                        .child(
                            div()
                                .h(relative(r))
                                .min_w(px(0.0))
                                .min_h(px(0.0))
                                .w_full()
                                .child(first_el),
                        )
                        .child(divider)
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .min_h(px(0.0))
                                .w_full()
                                .child(second_el),
                        )
                        .child(probe),
                };
                container.into_any_element()
            }
        }
    }

    pub(crate) fn open_external_path(
        &mut self,
        pane: PaneId,
        path: PathBuf,
        select: bool,
        new_tab: bool,
    ) -> bool {
        self.pending_item_click = None;
        if (select || path.is_file()) && path.parent().is_some() && path.file_name().is_some() {
            let parent = path.parent().unwrap().to_path_buf();
            if !parent.is_dir() {
                return false;
            }
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let target = VfsPath::Local(parent);
            self.model.set_active(pane);
            if new_tab {
                self.model.pane_mut(pane).tabs.open_tab(target, true);
            } else {
                self.model.pane_mut(pane).tabs.navigate(target);
            }
            let state = self.model.pane_mut(pane);
            state.pending_cursor_name = Some(name);
            state.clear_quick_filter();
            state.selected_paths.clear();
            state.selection_anchor = None;
            self.pending_sync_filter = true;
            self.set_pending_select_flag(pane, true);
            self.reload_pane(pane);
            self.sync_watched_dirs();
            self.persist_state();
            true
        } else if path.exists() {
            let target = VfsPath::Local(path);
            if new_tab {
                self.model.set_active(pane);
                self.model.pane_mut(pane).tabs.open_tab(target, true);
                let state = self.model.pane_mut(pane);
                state.pending_cursor_name = None;
                state.clear_quick_filter();
                state.selected_paths.clear();
                state.selection_anchor = None;
                self.pending_sync_filter = true;
                self.reload_pane(pane);
                self.sync_watched_dirs();
                self.persist_state();
            } else {
                self.navigate_pane(pane, target);
            }
            true
        } else {
            false
        }
    }

    fn drain_messages(&mut self) {
        while let Ok(msg) = self.msg_rx.try_recv() {
            self.handle_message(msg);
        }
    }

    fn handle_message(&mut self, msg: UiMessage) {
        match msg {
            UiMessage::DirLoaded {
                pane,
                generation,
                expected_path,
                result,
            } => {
                let expected_gen = self.pane_ui(pane).dir_reload_gen;
                if generation != expected_gen {
                    return;
                }
                let state = self.model.pane_mut(pane);
                if state.current_path() != &expected_path {
                    return;
                }
                state.is_loading = false;
                match result {
                    Ok(entries) => {
                        let had_pending = state.pending_cursor_name.is_some();
                        let prev_slot = &mut self.pane_ui_mut(pane).last_loaded_path;
                        let path_changed = prev_slot.as_ref() != Some(&expected_path);
                        let is_drives = matches!(expected_path, VfsPath::Drives);
                        *prev_slot = Some(expected_path);
                        let locale = self.config.locale;
                        let state = self.model.pane_mut(pane);
                        state.last_error = None;
                        if path_changed && !had_pending {
                            state.cursor_index = 0;
                            state.selection_anchor = None;
                        }
                        state.set_entries_with_locale(entries, locale);
                        if is_drives {
                            self.sort_drives_entries(pane);
                        }
                        self.refresh_dir_compare_if_active();
                        let should_select = self.take_pending_select_flag(pane);
                        if had_pending {
                            if should_select {
                                let pstate = self.model.pane_mut(pane);
                                if let Some(entry) = pstate.cursor_entry().cloned() {
                                    pstate.selected_paths.clear();
                                    pstate.selected_paths.insert(entry.path);
                                    pstate.selection_anchor = Some(pstate.cursor_index);
                                }
                            }
                            self.scroll_cursor_into_view(pane, ScrollStrategy::Center);
                        } else if path_changed {
                            self.scroll_handle(pane)
                                .scroll_to_item(0, ScrollStrategy::Top);
                        }
                    }
                    Err(err) => {
                        self.pane_ui_mut(pane).last_loaded_path = Some(expected_path);
                        let state = self.model.pane_mut(pane);
                        state.pending_cursor_name = None;
                        state.entries.clear();
                        state.visible_indices.clear();
                        state.selected_paths.clear();
                        state.selection_anchor = None;
                        state.cursor_index = 0;
                        state.last_error = Some(err);
                        self.set_pending_select_flag(pane, false);
                    }
                }
            }
            UiMessage::DrivesLoaded(drives) => {
                self.drives = drives;
                for p in self.model.all_pane_ids() {
                    if matches!(self.model.pane(p).current_path(), VfsPath::Drives) {
                        self.sort_drives_entries(p);
                    }
                }
            }
            UiMessage::FolderSizeReady {
                generation,
                path,
                size,
            } => {
                if generation != self.props_measure_gen {
                    return;
                }
                if let ActiveModal::Properties {
                    path: prop_path,
                    folder_size,
                    measuring,
                    ..
                } = &mut self.modal
                {
                    if prop_path == &path {
                        *folder_size = Some(size);
                        *measuring = false;
                    }
                }
                let locale = self.config.locale;
                for p in self.model.all_pane_ids() {
                    let ps = self.model.pane_mut(p);
                    ps.folder_sizes.insert(path.clone(), size);
                    if ps.sort_spec.field == SortField::Size {
                        let spec = ps.sort_spec;
                        ps.resort_with_locale(spec, locale);
                    }
                }
            }
            UiMessage::FolderSizeProgress {
                generation,
                stats,
                done,
                cancelled,
            } => {
                if generation == self.folder_size_gen {
                    let single_target = if let ActiveModal::FolderSize {
                        targets,
                        stats: cur_stats,
                        calculating,
                        cancelled: cur_cancelled,
                        ..
                    } = &mut self.modal
                    {
                        *cur_stats = stats;
                        *calculating = !done;
                        *cur_cancelled = cancelled;
                        if done && !cancelled && targets.len() == 1 {
                            Some(targets[0].clone())
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    if let Some(dir) = single_target {
                        let is_known_file = self
                            .model
                            .panes
                            .values()
                            .flat_map(|p| p.entries.iter())
                            .find(|e| e.path == dir)
                            .is_some_and(|e| !e.is_dir());
                        if !is_known_file && dir.is_dir() {
                            let locale = self.config.locale;
                            for p in self.model.all_pane_ids() {
                                let ps = self.model.pane_mut(p);
                                ps.folder_sizes.insert(dir.clone(), stats.bytes);
                                if ps.sort_spec.field == SortField::Size {
                                    let spec = ps.sort_spec;
                                    ps.resort_with_locale(spec, locale);
                                }
                            }
                        }
                    }
                }
            }
            UiMessage::NativeIconReady { key, icon } => {
                self.native_icon_inflight.remove(&key);
                if self.native_icon_cache.contains_key(&key) {
                    self.native_icon_cache.insert(key, icon);
                } else {
                    while self.native_icon_cache.len() >= 1024 {
                        if let Some(oldest) = self.native_icon_order.pop_front() {
                            self.native_icon_cache.remove(&oldest);
                        } else {
                            self.native_icon_cache.clear();
                            break;
                        }
                    }
                    self.native_icon_order.push_back(key.clone());
                    self.native_icon_cache.insert(key, icon);
                }
            }
            UiMessage::ArchiveProgress {
                generation,
                progress,
            } => {
                if generation == self.archive_gen {
                    if let Some((cur, _)) = &mut self.active_archive {
                        *cur = progress;
                    }
                }
            }
            UiMessage::ArchiveFinished {
                generation,
                target_dir,
                output_path,
                message,
                is_error,
                cancelled,
            } => {
                if generation != self.archive_gen {
                    return;
                }
                self.active_archive = None;
                self.status_note = message.clone();
                if !is_error && !cancelled {
                    self.invalidate_folder_sizes_for(std::slice::from_ref(&target_dir));
                    for p in self.model.all_pane_ids() {
                        let cur_local = self.model.pane(p).current_path().as_local();
                        if cur_local == Some(target_dir.as_path()) {
                            if let Some(out_path) = output_path.as_ref() {
                                if out_path.parent() == cur_local {
                                    if let Some(name) = out_path
                                        .file_name()
                                        .map(|n| n.to_string_lossy().into_owned())
                                    {
                                        let pstate = self.model.pane_mut(p);
                                        pstate.pending_cursor_name = Some(name);
                                        pstate.selected_paths.clear();
                                        pstate.selected_paths.insert(out_path.clone());
                                        pstate.selection_anchor = None;
                                        self.set_pending_select_flag(p, true);
                                    }
                                }
                            }
                            self.reload_pane(p);
                        }
                    }
                }
                self.show_toast(message, is_error && !cancelled);
            }
            UiMessage::PruneCutPaths(gone) => {
                for p in gone {
                    self.cut_paths.remove(&p);
                }
            }
            UiMessage::ToastClear { token } => {
                if self.toast.as_ref().is_some_and(|(_, _, t)| *t == token) {
                    self.toast = None;
                }
            }
            UiMessage::DeleteFinished {
                pane,
                paths,
                message,
                is_error,
            } => {
                self.virtual_lists.remove_in_memory(&paths);
                self.invalidate_folder_sizes_for(&paths);
                if is_error {
                    let candidates: Vec<PathBuf> = self
                        .cut_paths
                        .iter()
                        .filter(|p| paths.iter().any(|t| is_path_equal_or_descendant(p, t)))
                        .cloned()
                        .collect();
                    self.spawn_prune_cut_paths(candidates);
                } else {
                    self.cut_paths
                        .retain(|p| !paths.iter().any(|t| is_path_equal_or_descendant(p, t)));
                }
                if let Some(msg) = message {
                    self.status_note = msg.clone();
                    if is_error {
                        self.show_toast(msg, true);
                    }
                }
                self.reload_pane(pane);
                let src_local = self
                    .model
                    .pane(pane)
                    .current_path()
                    .as_local()
                    .map(Path::to_path_buf);
                for other in self.model.visible_panes() {
                    if other == pane {
                        continue;
                    }
                    if let Some(other_local) = self.model.pane(other).current_path().as_local() {
                        let same_dir = src_local.as_deref() == Some(other_local);
                        let inside_deleted = paths.iter().any(|p| other_local.starts_with(p));
                        if same_dir || inside_deleted {
                            self.reload_pane(other);
                        }
                    } else if matches!(
                        self.model.pane(other).current_path(),
                        VfsPath::VirtualList { .. }
                    ) {
                        self.reload_pane(other);
                    }
                }
            }
            UiMessage::SendToDone { message, is_error } => {
                self.status_note = message.clone();
                self.show_toast(message, is_error);
            }
            UiMessage::Transfer(ev) => match ev {
                TransferEvent::Progress(prog) => {
                    if let Some((cur, ctrl)) = &mut self.active_transfer {
                        if cur.job_id == prog.job_id {
                            *cur = prog;
                            let _ = ctrl;
                        }
                    }
                }
                TransferEvent::Conflict { info, respond } => {
                    let can_replace = matches!(
                        self.modal,
                        ActiveModal::None
                            | ActiveModal::ContextMenu { .. }
                            | ActiveModal::LayoutPicker { .. }
                    );
                    if can_replace {
                        self.modal_pos = None;
                        self.modal = ActiveModal::Conflict {
                            info,
                            respond,
                            apply_to_all: false,
                        };
                    } else {
                        self.pending_conflicts.push_back((info, respond));
                    }
                }
                TransferEvent::Finished(prog) => {
                    let locale = self.config.locale;
                    self.pending_conflicts
                        .retain(|(info, _)| info.job_id != prog.job_id);
                    let close_conflict = matches!(
                        &self.modal,
                        ActiveModal::Conflict { info, .. } if info.job_id == prog.job_id
                    );
                    if close_conflict {
                        self.dragging_modal = None;
                        self.modal_pos = None;
                        if let Some((info, respond)) = self.pending_conflicts.pop_front() {
                            self.modal = ActiveModal::Conflict {
                                info,
                                respond,
                                apply_to_all: false,
                            };
                        } else {
                            self.modal = ActiveModal::None;
                        }
                    }
                    let moved_sources = std::mem::take(&mut self.active_transfer_sources);
                    if !moved_sources.is_empty() {
                        self.invalidate_folder_sizes_for(&moved_sources);
                    }
                    if prog.kind == TransferKind::Move && !moved_sources.is_empty() {
                        if prog.status == TransferStatus::Completed {
                            self.cut_paths.retain(|p| {
                                !moved_sources
                                    .iter()
                                    .any(|src| is_path_equal_or_descendant(p, src))
                            });
                        } else {
                            let candidates: Vec<PathBuf> = self
                                .cut_paths
                                .iter()
                                .filter(|p| {
                                    moved_sources
                                        .iter()
                                        .any(|src| is_path_equal_or_descendant(p, src))
                                })
                                .cloned()
                                .collect();
                            self.spawn_prune_cut_paths(candidates);
                        }
                    }
                    self.status_note = match prog.status {
                        TransferStatus::Completed => format!(
                            "{} ({})",
                            t(locale, TextKey::StatusDoneFiles),
                            prog.files_done
                        ),
                        TransferStatus::Cancelled => t(locale, TextKey::StatusCancelled).into(),
                        TransferStatus::Failed => {
                            self.transfer_minimized = false;
                            let msg = prog
                                .error
                                .clone()
                                .unwrap_or_else(|| t(locale, TextKey::StatusFailed).into());
                            self.show_toast(msg.clone(), true);
                            msg
                        }
                        _ => String::new(),
                    };
                    self.active_transfer = None;
                    self.reload_visible_panes();
                    if let Some((nk, ns, nd, nmask)) = self.transfer_queue.pop_front() {
                        self.launch_transfer_now(nk, ns, nd, nmask);
                    }
                }
            },
            UiMessage::SearchEngineInfo { generation, engine } => {
                if generation != self.search_gen {
                    return;
                }
                if let ActiveModal::Search { engine: flag, .. } = &mut self.modal {
                    *flag = Some(engine);
                }
            }
            UiMessage::QuickJumpResults {
                generation,
                hits,
                engine,
                done,
            } => {
                if generation != self.quick_jump_gen {
                    return;
                }
                if let ActiveModal::QuickJump {
                    hits: cur_hits,
                    selected_idx,
                    searching,
                    engine: cur_engine,
                    action_menu_open,
                    action_idx,
                    ..
                } = &mut self.modal
                {
                    let prev_path = cur_hits.get(*selected_idx).map(|h| h.path.clone());
                    *cur_hits = hits;
                    *cur_engine = Some(engine);
                    if done {
                        *searching = false;
                    }
                    if let Some(new_idx) = prev_path
                        .as_deref()
                        .and_then(|p| cur_hits.iter().position(|h| h.path == p))
                    {
                        *selected_idx = new_idx;
                    } else {
                        *selected_idx = 0;
                        *action_menu_open = false;
                        *action_idx = 0;
                    }
                }
            }
            UiMessage::Search {
                generation,
                event: ev,
            } => {
                if generation != self.search_gen {
                    return;
                }
                if let ActiveModal::Search {
                    hits,
                    searching,
                    scanned,
                    matched,
                    error,
                    ..
                } = &mut self.modal
                {
                    match ev {
                        SearchEvent::Hit(h) => {
                            hits.push(h);
                            *matched = hits.len();
                        }
                        SearchEvent::Done {
                            scanned: sc,
                            matched: mc,
                        } => {
                            *searching = false;
                            *scanned = sc;
                            *matched = mc;
                            self.status_note = format!("Search done: {mc} / {sc}");
                        }
                        SearchEvent::Error(e) => {
                            *searching = false;
                            *error = Some(e.clone());
                            self.status_note = e;
                        }
                    }
                }
            }
            UiMessage::FsChanged(dir) => {
                for id in self.model.visible_panes() {
                    if self.model.pane(id).current_path().as_local() == Some(dir.as_path()) {
                        self.reload_pane(id);
                    }
                }
            }
            UiMessage::IncomingInstancePaths(msg) => {
                self.pending_activate_window = true;
                let mut iter = msg.paths.into_iter();
                if let Some(first) = iter.next() {
                    self.open_external_path(self.model.active, first, msg.select, msg.new_tab);
                    for extra in iter {
                        self.open_external_path(self.model.active, extra, false, true);
                    }
                }
            }
        }
    }

    pub(crate) fn close_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let was_settings = matches!(self.modal, ActiveModal::Settings { .. });
        self.cancel_modal_workers();
        self.multi_rename = None;
        self.recording_keymap_action = None;
        self.keymap_pending_conflict = None;
        if was_settings {
            self.persist_state();
        }
        self.dragging_modal = None;
        self.modal_pos = None;
        if let Some((info, respond)) = self.pending_conflicts.pop_front() {
            self.modal = ActiveModal::Conflict {
                info,
                respond,
                apply_to_all: false,
            };
        } else {
            self.modal = ActiveModal::None;
            window.focus(&self.focus_handle, cx);
        }
    }

    fn any_input_focused(&self, window: &Window, cx: &App) -> bool {
        self.quick_jump_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
            || self
                .search_root_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
            || self
                .search_name_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
            || self
                .search_content_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
            || self
                .modal_text_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
            || self
                .quick_filter_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
            || self
                .settings_ui_font_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
            || self
                .settings_list_font_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
            || self
                .settings_everything_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
            || self
                .settings_terminal_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
    }

    fn refresh_drives(&self) {
        let tx = self.msg_tx.clone();
        self.rt.spawn_blocking(move || {
            let _ = tx.send(UiMessage::DrivesLoaded(list_drives()));
        });
    }

    pub(crate) fn sync_watched_dirs(&mut self) {
        let mut dirs = Vec::new();
        for id in self.model.visible_panes() {
            if let Some(p) = self.model.pane(id).current_path().as_local() {
                if !dirs.iter().any(|d| d == p) {
                    dirs.push(p.to_path_buf());
                }
            }
        }
        if let Some(w) = &mut self._watcher {
            w.set_watched_dirs(dirs);
        }
    }

    pub(crate) fn reload_pane(&mut self, pane: PaneId) {
        let gen_slot = &mut self.pane_ui_mut(pane).dir_reload_gen;
        *gen_slot = gen_slot.wrapping_add(1);
        let generation = *gen_slot;
        let state = self.model.pane_mut(pane);
        state.is_loading = true;
        let expected_path = state.current_path().clone();
        let include_hidden = state.show_hidden;
        let tx = self.msg_tx.clone();
        let vfs = self.virtual_lists.clone();

        self.rt.spawn(async move {
            let opts = ReadDirOptions { include_hidden };
            let res = match &expected_path {
                VfsPath::Local(_) => LocalFs::new().read_dir(&expected_path, opts).await,
                VfsPath::Drives => {
                    let tx_drives = tx.clone();
                    tokio::task::spawn_blocking(move || {
                        let drives = list_drives();
                        let entries: Vec<FileEntry> = drives
                            .iter()
                            .map(|d| FileEntry {
                                name: d.label.clone(),
                                stem: d.label.clone(),
                                extension: format!("{:?}", d.kind),
                                path: d.path.clone(),
                                kind: EntryKind::Dir,
                                size: d.free_bytes.unwrap_or(0),
                                modified: None,
                                created: None,
                                accessed: None,
                                unix_mode: None,
                                flags: FileFlags::empty(),
                            })
                            .collect();
                        let _ = tx_drives.send(UiMessage::DrivesLoaded(drives));
                        Ok(entries)
                    })
                    .await
                    .map_err(|e| rc_vfs::VfsError::Join(e.to_string()))
                    .and_then(|r| r)
                }
                VfsPath::VirtualList { .. } => vfs.read_dir(&expected_path, opts).await,
            };
            let _ = tx.send(UiMessage::DirLoaded {
                pane,
                generation,
                expected_path,
                result: res.map_err(|e| e.to_string()),
            });
        });
    }

    pub(crate) fn focus_pane(&mut self, pane: PaneId) -> bool {
        if self.model.set_active(pane) {
            self.pending_sync_filter = true;
            true
        } else {
            false
        }
    }

    pub(crate) fn navigate_pane(&mut self, pane: PaneId, target: VfsPath) {
        self.navigate_pane_inner(pane, target, true);
    }

    pub(crate) fn navigate_pane_background(&mut self, pane: PaneId, target: VfsPath) {
        self.navigate_pane_inner(pane, target, false);
    }

    fn navigate_pane_inner(&mut self, pane: PaneId, target: VfsPath, focus: bool) {
        if focus {
            self.model.set_active(pane);
        }
        self.pending_item_click = None;
        self.set_pending_select_flag(pane, false);
        let state = self.model.pane_mut(pane);
        if let Some(local) = target.as_local() {
            state.remember_drive_path(local);
        }
        state.tabs.navigate(target);
        state.pending_cursor_name = None;
        state.clear_quick_filter();
        state.selected_paths.clear();
        state.selection_anchor = None;
        if focus || self.model.active == pane {
            self.pending_sync_filter = true;
        }
        self.reload_pane(pane);
        self.sync_watched_dirs();
        self.persist_state();
    }

    pub(crate) fn navigate_up(&mut self, pane: PaneId) {
        self.focus_pane(pane);
        self.pending_item_click = None;
        self.set_pending_select_flag(pane, false);
        if self
            .model
            .pane_mut(pane)
            .navigate_up_with_restore()
            .is_some()
        {
            self.pending_sync_filter = true;
            self.reload_pane(pane);
            self.sync_watched_dirs();
            self.persist_state();
        }
    }

    fn go_back(&mut self, pane: PaneId) {
        self.pending_item_click = None;
        self.set_pending_select_flag(pane, false);
        if self.model.pane_mut(pane).tabs.go_back().is_some() {
            let state = self.model.pane_mut(pane);
            state.selected_paths.clear();
            state.selection_anchor = None;
            state.pending_cursor_name = None;
            if self.model.active == pane {
                self.pending_sync_filter = true;
            }
            self.reload_pane(pane);
            self.sync_watched_dirs();
        }
    }

    fn go_forward(&mut self, pane: PaneId) {
        self.pending_item_click = None;
        self.set_pending_select_flag(pane, false);
        if self.model.pane_mut(pane).tabs.go_forward().is_some() {
            let state = self.model.pane_mut(pane);
            state.selected_paths.clear();
            state.selection_anchor = None;
            state.pending_cursor_name = None;
            if self.model.active == pane {
                self.pending_sync_filter = true;
            }
            self.reload_pane(pane);
            self.sync_watched_dirs();
        }
    }

    pub(crate) fn persist_state(&self) {
        // Prune virtual lists no longer referenced by any open tab, closed tab history,
        // or their back/forward stacks so Ctrl+Shift+T / Cmd+Shift+T keeps search results.
        let mut live_ids = HashSet::new();
        for ps in self.model.panes.values() {
            for t in ps.tabs.tabs().iter().chain(ps.tabs.closed_history().iter()) {
                for vfs_path in std::iter::once(&t.current_path)
                    .chain(t.back_stack.iter())
                    .chain(t.forward_stack.iter())
                {
                    if let VfsPath::VirtualList { id, .. } = vfs_path {
                        live_ids.insert(id.clone());
                    }
                }
            }
        }
        self.virtual_lists.retain_ids(&live_ids);

        if !self.persist_enabled {
            return;
        }
        let mut cfg_snapshot = self.config.clone();
        cfg_snapshot.record_layout_state(self.model.preset, &self.model.root, self.model.maximized);
        if let Err(err) = atomic_write_toml(&self.paths.config_file(), &cfg_snapshot) {
            tracing::warn!(error = %err, "failed to persist config.toml");
        }
        // Never persist ephemeral in-memory VirtualList tabs across restarts.
        // If a locked tab is temporarily viewing a VirtualList, save it snapped back to its
        // locked_root — or unlock it if the locked_root itself was an ephemeral VirtualList.
        let sanitize_tabs = |mgr: &PaneTabManager| -> (Vec<TabState>, usize) {
            let mut kept = Vec::new();
            let mut new_active = 0usize;
            for (i, t) in mgr.tabs().iter().enumerate() {
                let mut tab_copy = t.clone();
                if tab_copy
                    .locked_root
                    .as_ref()
                    .is_some_and(|r| matches!(r, VfsPath::VirtualList { .. }))
                {
                    tab_copy.lock_mode = TabLockMode::Unlocked;
                    tab_copy.locked_root = None;
                }
                if matches!(tab_copy.current_path, VfsPath::VirtualList { .. }) {
                    if tab_copy.lock_mode.is_locked() {
                        if let Some(root) = tab_copy.locked_root.clone() {
                            tab_copy.current_path = root;
                        } else {
                            continue;
                        }
                    } else {
                        continue;
                    }
                }
                if i == mgr.active_index() {
                    new_active = kept.len();
                }
                kept.push(tab_copy);
            }
            if kept.is_empty() {
                kept.push(TabState::new(TabId(1), VfsPath::Drives));
                new_active = 0;
            }
            (kept, new_active)
        };
        let mut persisted_panes = std::collections::BTreeMap::new();
        for (&id, ps) in &self.model.panes {
            let (tabs, active) = sanitize_tabs(&ps.tabs);
            persisted_panes.insert(id.as_key(), PersistedPaneTabs { active, tabs });
        }
        let tabs = PersistedTabs {
            version: PersistedTabs::CURRENT_VERSION,
            active_pane: self.model.active,
            last_active_pane: self.model.last_active,
            panes: persisted_panes,
        };
        if let Err(err) = atomic_write_toml(&self.paths.tabs_file(), &tabs) {
            tracing::warn!(error = %err, "failed to persist tabs.toml");
        }
        if let Err(err) = atomic_write_toml(&self.paths.hotlist_file(), &self.hotlist) {
            tracing::warn!(error = %err, "failed to persist hotlist.toml");
        }
    }

    pub(crate) fn start_transfer(
        &mut self,
        kind: TransferKind,
        sources: Vec<PathBuf>,
        dst_dir: PathBuf,
    ) {
        self.start_transfer_with_mask(kind, sources, dst_dir, None);
    }

    pub(crate) fn start_transfer_with_mask(
        &mut self,
        kind: TransferKind,
        sources: Vec<PathBuf>,
        dst_dir: PathBuf,
        mask_filter: Option<String>,
    ) {
        if sources.is_empty() {
            return;
        }
        if self.active_transfer.is_some() {
            self.transfer_queue
                .push_back((kind, sources, dst_dir, mask_filter));
            self.status_note = format!(
                "{} ({}: {})",
                t(self.config.locale, TextKey::StatusTransferQueued),
                t(self.config.locale, TextKey::StatusQueuePending),
                self.transfer_queue.len()
            );
            return;
        }
        self.launch_transfer_now(kind, sources, dst_dir, mask_filter);
    }

    pub(crate) fn enqueue_transfer(
        &mut self,
        kind: TransferKind,
        sources: Vec<PathBuf>,
        dst_dir: PathBuf,
        mask_filter: Option<String>,
    ) {
        if sources.is_empty() {
            return;
        }
        if self.active_transfer.is_some() {
            self.transfer_queue
                .push_back((kind, sources, dst_dir, mask_filter));
            self.status_note = format!(
                "{} ({}: {})",
                t(self.config.locale, TextKey::StatusTransferQueued),
                t(self.config.locale, TextKey::StatusQueuePending),
                self.transfer_queue.len()
            );
        } else {
            self.launch_transfer_now(kind, sources, dst_dir, mask_filter);
        }
    }

    fn launch_transfer_now(
        &mut self,
        kind: TransferKind,
        sources: Vec<PathBuf>,
        dst_dir: PathBuf,
        mask_filter: Option<String>,
    ) {
        self.transfer_minimized = false;
        let job_id = self.next_job_id;
        self.next_job_id += 1;
        let ctrl = TransferControl::new();
        self.active_transfer_sources = if kind == TransferKind::Move {
            sources.clone()
        } else {
            Vec::new()
        };
        let rx = TransferEngine::spawn_job(
            TransferJob {
                id: job_id,
                kind,
                sources,
                destination_dir: dst_dir,
                mask_filter,
            },
            ctrl.clone(),
        );
        self.active_transfer = Some((
            TransferProgress {
                job_id,
                kind,
                status: TransferStatus::Pending,
                current_file: None,
                bytes_done: 0,
                bytes_total: 0,
                files_done: 0,
                files_total: 0,
                bytes_per_sec: 0,
                error: None,
            },
            ctrl,
        ));
        let tx = self.msg_tx.clone();
        std::thread::spawn(move || {
            let mut saw_finished = false;
            while let Ok(ev) = rx.recv() {
                if matches!(ev, TransferEvent::Finished(_)) {
                    saw_finished = true;
                }
                if tx.send(UiMessage::Transfer(ev)).is_err() {
                    return;
                }
            }
            if !saw_finished {
                let _ = tx.send(UiMessage::Transfer(TransferEvent::Finished(
                    TransferProgress {
                        job_id,
                        kind,
                        status: TransferStatus::Failed,
                        current_file: None,
                        bytes_done: 0,
                        bytes_total: 0,
                        files_done: 0,
                        files_total: 0,
                        bytes_per_sec: 0,
                        error: Some("Transfer worker exited unexpectedly".into()),
                    },
                )));
            }
        });
    }

    fn sync_drag_feedback(&self) {
        let Some(fb) = &self.drag_active_feedback else {
            return;
        };
        if let Ok(mut guard) = fb.write() {
            if let Some(hover) = &self.drag_hover {
                guard.mode = hover.mode;
                guard.target_label = Some(hover.target_label.clone());
                guard.same_pane = hover.same_pane;
            } else {
                *guard = DragFeedbackState::default();
            }
        }
    }

    fn recompute_drag_hover_intent(&mut self, modifiers: Modifiers) {
        let Some((src_pane, src_button)) = self.drag_active_source else {
            return;
        };
        let button = if src_button == MouseButton::Right {
            DragButton::Right
        } else {
            DragButton::Left
        };
        let mods = drag_modifiers_from(modifiers);
        if let Some(hover) = &mut self.drag_hover {
            let intent = resolve_drop_intent(
                src_pane,
                hover.target_pane,
                hover.target_dir.clone(),
                &hover.target_kind,
                button,
                mods,
            );
            hover.mode = drop_intent_to_mode(&intent);
            hover.same_pane = src_pane == hover.target_pane;
        }
        self.sync_drag_feedback();
    }

    fn clear_drag_hover(&mut self) {
        if let Some(fb) = &self.drag_active_feedback {
            if let Ok(mut guard) = fb.write() {
                *guard = DragFeedbackState::default();
            }
        }
        self.drag_hover = None;
        self.drag_hover_candidate = None;
        self.drag_active_feedback = None;
        self.drag_active_source = None;
        self.pending_item_click = None;
    }

    fn set_drag_hover_candidate(
        &mut self,
        payload: &FileDragPayload,
        target: DragHoverTarget,
        target_pane: PaneId,
        target_dir: PathBuf,
        target_kind: DropTargetKind,
        modifiers: Modifiers,
    ) {
        let button = if payload.button == MouseButton::Right {
            DragButton::Right
        } else {
            DragButton::Left
        };
        let mods = drag_modifiers_from(modifiers);
        let intent = resolve_drop_intent(
            payload.source_pane,
            target_pane,
            target_dir.clone(),
            &target_kind,
            button,
            mods,
        );
        let mode = drop_intent_to_mode(&intent);
        if mode == DragVisualMode::None {
            return;
        }
        let target_label = drop_target_label(&target_dir);
        self.drag_hover_candidate = Some(DragHoverState {
            target,
            target_pane,
            target_dir,
            target_kind,
            target_label,
            mode,
            same_pane: payload.source_pane == target_pane,
        });
    }

    fn handle_drop(
        &mut self,
        payload: &FileDragPayload,
        target_pane: PaneId,
        target_dir: PathBuf,
        target_kind: DropTargetKind,
        modifiers: Modifiers,
    ) {
        self.pending_item_click = None;
        self.clear_drag_hover();
        if !is_valid_folder_drop(payload, &target_dir) {
            return;
        }
        let button = if payload.button == MouseButton::Right {
            DragButton::Right
        } else {
            DragButton::Left
        };
        let mods = drag_modifiers_from(modifiers);
        match resolve_drop_intent(
            payload.source_pane,
            target_pane,
            target_dir,
            &target_kind,
            button,
            mods,
        ) {
            DropIntent::Copy(dst) => {
                self.start_transfer(TransferKind::Copy, payload.paths.clone(), dst)
            }
            DropIntent::Move(dst) => {
                self.start_transfer(TransferKind::Move, payload.paths.clone(), dst)
            }
            DropIntent::ContextMenu(dst) => {
                if !self.has_conflict_modal() {
                    self.modal = ActiveModal::RightDragMenu {
                        sources: payload.paths.clone(),
                        target_dir: dst,
                    };
                }
            }
            DropIntent::Ignored => {}
        }
    }

    fn handle_external_drop(&mut self, paths: &[PathBuf], dst: PathBuf) {
        self.pending_item_click = None;
        self.clear_drag_hover();
        if !is_valid_paths_drop(paths, &dst) {
            return;
        }
        self.start_transfer(TransferKind::Copy, paths.to_vec(), dst);
    }

    pub(crate) fn copy_or_cut_clipboard(&mut self, op: ClipboardOp) {
        if matches!(self.model.active_pane().current_path(), VfsPath::Drives) {
            return;
        }
        let paths = self.model.active_pane().effective_selection();
        if paths.is_empty() {
            return;
        }
        match write_file_clipboard(&ClipboardFiles {
            op,
            paths: paths.clone(),
        }) {
            Ok(()) => {
                if op == ClipboardOp::Cut {
                    self.cut_paths = paths.into_iter().collect();
                } else {
                    self.cut_paths.clear();
                }
                self.status_note = t(self.config.locale, TextKey::StatusClipboardUpdated).into()
            }
            Err(e) => self.status_note = e.to_string(),
        }
    }

    pub(crate) fn paste_clipboard(&mut self) {
        let Some(dst_dir) = self
            .model
            .active_pane()
            .current_path()
            .as_local()
            .map(PathBuf::from)
        else {
            return;
        };
        let Ok(Some(files)) = read_file_clipboard() else {
            return;
        };
        let kind = match files.op {
            ClipboardOp::Copy => TransferKind::Copy,
            ClipboardOp::Cut => TransferKind::Move,
        };
        self.start_transfer(kind, files.paths, dst_dir);
    }

    pub(crate) fn delete_selected(&mut self, permanent: bool) {
        if matches!(self.model.active_pane().current_path(), VfsPath::Drives) {
            return;
        }
        let paths = self.model.active_pane().effective_selection();
        if paths.is_empty() {
            return;
        }
        let pane = self.model.active;
        if permanent || self.config.confirm_trash_delete {
            if self.has_conflict_modal() {
                return;
            }
            self.cancel_modal_workers();
            self.modal_pos = None;
            self.modal = ActiveModal::ConfirmDelete {
                pane,
                paths,
                permanent,
            };
        } else {
            self.execute_delete(pane, paths, false);
        }
    }

    pub(crate) fn execute_delete(&mut self, pane: PaneId, paths: Vec<PathBuf>, permanent: bool) {
        for p in &paths {
            self.model.pane_mut(pane).selected_paths.remove(p);
        }
        let tx = self.msg_tx.clone();
        self.rt.spawn(async move {
            let paths_job = paths.clone();
            let res = tokio::task::spawn_blocking(move || {
                if permanent {
                    let mut errors = Vec::new();
                    for p in &paths_job {
                        let meta = std::fs::symlink_metadata(p);
                        let is_real_dir = meta
                            .as_ref()
                            .map(|m| m.file_type().is_dir())
                            .unwrap_or(false);
                        let r = if is_real_dir {
                            rc_vfs::LocalFs::remove_dir_all_sync(p)
                        } else {
                            rc_vfs::LocalFs::remove_file_sync(p)
                        };
                        if let Err(e) = r {
                            errors.push(format!("{}: {e}", p.display()));
                        }
                    }
                    if errors.is_empty() {
                        Ok(())
                    } else {
                        Err(errors.join("; "))
                    }
                } else {
                    trash_paths(&paths_job).map_err(|e| e.to_string())
                }
            })
            .await
            .map_err(|e| e.to_string())
            .and_then(|r| r);
            let (message, is_error) = match res {
                Ok(()) => (None, false),
                Err(e) => (Some(e), true),
            };
            let _ = tx.send(UiMessage::DeleteFinished {
                pane,
                paths,
                message,
                is_error,
            });
        });
    }

    pub(crate) fn open_rename_modal(
        &mut self,
        pane: PaneId,
        entry: &FileEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_conflict_modal() {
            return;
        }
        self.cancel_modal_workers();
        let name = entry.name.clone();
        let range = rename_stem_range(&name, entry.is_dir());
        self.modal_text_input.update(cx, |s, cx| {
            s.set_value(name, window, cx);
            s.set_selected_range(range.start..range.end, cx);
            s.focus(window, cx);
        });
        self.modal_pos = None;
        self.modal = ActiveModal::Rename {
            pane,
            target_path: entry.path.clone(),
            is_dir: entry.is_dir(),
            stem_selected: true,
        };
    }

    pub(crate) fn open_new_item_modal(
        &mut self,
        pane: PaneId,
        is_dir: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_conflict_modal() {
            return;
        }
        self.cancel_modal_workers();
        self.modal_text_input.update(cx, |s, cx| {
            s.set_value("", window, cx);
            s.focus(window, cx);
        });
        self.modal_pos = None;
        self.modal = ActiveModal::NewItem { pane, is_dir };
    }

    pub(crate) fn open_address_bar(
        &mut self,
        pane: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_conflict_modal() {
            return;
        }
        self.cancel_modal_workers();
        let text = self.model.pane(pane).current_path().display_path();
        self.modal_text_input.update(cx, |s, cx| {
            s.set_value(text, window, cx);
            s.select_all(window, cx);
            s.focus(window, cx);
        });
        self.modal_pos = None;
        self.modal = ActiveModal::AddressBar { pane };
    }

    pub(crate) fn open_tab_alias_modal(
        &mut self,
        pane: PaneId,
        tab_index: usize,
        alias: String,
        color: TabColor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_conflict_modal() {
            return;
        }
        self.cancel_modal_workers();
        self.modal_text_input.update(cx, |s, cx| {
            s.set_value(alias, window, cx);
            s.select_all(window, cx);
            s.focus(window, cx);
        });
        self.modal_pos = None;
        self.modal = ActiveModal::TabAlias {
            pane,
            tab_index,
            color,
        };
    }

    pub(crate) fn open_settings_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_conflict_modal() {
            return;
        }
        self.cancel_modal_workers();
        self.default_fm_active = is_default_file_manager();
        let ui_f = self.config.ui_font_family.clone();
        let list_f = self.config.list_font_family.clone();
        let ev_inst = self.config.everything_instance.clone().unwrap_or_default();
        let term = self.config.custom_terminal.clone().unwrap_or_default();
        self.settings_ui_font_input
            .update(cx, |s, cx| s.set_value(ui_f, window, cx));
        self.settings_list_font_input
            .update(cx, |s, cx| s.set_value(list_f, window, cx));
        self.settings_everything_input
            .update(cx, |s, cx| s.set_value(ev_inst, window, cx));
        self.settings_terminal_input
            .update(cx, |s, cx| s.set_value(term, window, cx));
        self.modal_pos = None;
        self.modal = ActiveModal::Settings { active_tab: 0 };
    }

    pub(crate) fn open_quick_jump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_conflict_modal() {
            return;
        }
        self.cancel_modal_workers();
        let detected = detect_index_backend(self.config.everything_instance.as_deref())
            .map(index_backend_to_engine);
        self.modal = ActiveModal::QuickJump {
            scope: QuickJumpScope::AllDrives,
            hits: Vec::new(),
            selected_idx: 0,
            searching: false,
            engine: detected,
            action_menu_open: false,
            action_idx: 0,
        };
        self.quick_jump_input.update(cx, |s, cx| {
            s.set_value("", window, cx);
            s.focus(window, cx);
        });
    }

    fn collect_current_pane_quick_hits(&self, query: &str) -> Vec<QuickJumpHit> {
        let cur_dir = self.model.active_pane().current_path().as_local();
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        self.model
            .active_pane()
            .entries
            .iter()
            .filter(|e| QuickFilter::matches(&e.name, trimmed))
            .take(40)
            .map(|e| quick_jump_hit_from_path(e.path.clone(), e.is_dir(), cur_dir))
            .collect()
    }

    fn on_quick_jump_query_changed(&mut self, query: String, cx: &mut Context<Self>) {
        if !matches!(self.modal, ActiveModal::QuickJump { .. }) {
            return;
        }
        if let Some(prev) = self.quick_jump_cancel.take() {
            prev.store(true, Ordering::Relaxed);
        }
        self.quick_jump_gen += 1;
        let my_gen = self.quick_jump_gen;
        let trimmed = query.trim().to_string();
        if trimmed.is_empty() {
            if let ActiveModal::QuickJump {
                hits,
                selected_idx,
                searching,
                action_menu_open,
                action_idx,
                ..
            } = &mut self.modal
            {
                hits.clear();
                *selected_idx = 0;
                *searching = false;
                *action_menu_open = false;
                *action_idx = 0;
            }
            return;
        }

        let in_mem = self.collect_current_pane_quick_hits(&trimmed);
        if let ActiveModal::QuickJump {
            hits,
            selected_idx,
            searching,
            action_menu_open,
            action_idx,
            ..
        } = &mut self.modal
        {
            *hits = in_mem;
            *selected_idx = 0;
            *searching = true;
            *action_menu_open = false;
            *action_idx = 0;
        }
        self.quick_jump_scroll
            .scroll_to_item(0, ScrollStrategy::Top);

        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(90))
                .await;
            let _ = this.update(cx, |ws, cx| {
                if ws.quick_jump_gen == my_gen && matches!(ws.modal, ActiveModal::QuickJump { .. })
                {
                    ws.launch_quick_jump_worker(my_gen, cx);
                }
            });
        })
        .detach();
    }

    pub(crate) fn set_quick_jump_scope(
        &mut self,
        scope: QuickJumpScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(prev) = self.quick_jump_cancel.take() {
            prev.store(true, Ordering::Relaxed);
        }
        self.quick_jump_gen = self.quick_jump_gen.wrapping_add(1);
        let query = self.quick_jump_input.read(cx).value().trim().to_string();
        let seeded_hits = if query.is_empty() {
            Vec::new()
        } else {
            self.collect_current_pane_quick_hits(&query)
        };
        if let ActiveModal::QuickJump {
            scope: cur_scope,
            hits,
            selected_idx,
            searching,
            action_menu_open,
            action_idx,
            ..
        } = &mut self.modal
        {
            *cur_scope = scope;
            *hits = seeded_hits;
            *selected_idx = 0;
            *searching = !query.is_empty();
            *action_menu_open = false;
            *action_idx = 0;
        }
        self.quick_jump_scroll
            .scroll_to_item(0, ScrollStrategy::Top);
        self.quick_jump_input
            .update(cx, |s, cx| s.focus(window, cx));
        if !query.is_empty() {
            let g = self.quick_jump_gen;
            self.launch_quick_jump_worker(g, cx);
        }
    }

    pub(crate) fn launch_quick_jump_worker(&mut self, generation: u64, cx: &mut Context<Self>) {
        let query = self.quick_jump_input.read(cx).value().trim().to_string();
        if query.is_empty() {
            return;
        }
        let scope = match &self.modal {
            ActiveModal::QuickJump { scope, .. } => *scope,
            _ => return,
        };
        if let Some(prev) = self.quick_jump_cancel.take() {
            prev.store(true, Ordering::Relaxed);
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.quick_jump_cancel = Some(cancel.clone());
        if let ActiveModal::QuickJump { searching, .. } = &mut self.modal {
            *searching = true;
        }

        let current_dir = self
            .model
            .active_pane()
            .current_path()
            .as_local()
            .map(PathBuf::from);
        #[cfg(windows)]
        let drive_or_home = current_dir
            .as_deref()
            .and_then(|p| p.ancestors().last().map(PathBuf::from));
        #[cfg(not(windows))]
        let drive_or_home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .or_else(|| current_dir.clone());

        let in_mem = self.collect_current_pane_quick_hits(&query);
        let ev_inst = self.config.everything_instance.clone();
        let tx = self.msg_tx.clone();

        std::thread::spawn(move || {
            let scope_path = match scope {
                QuickJumpScope::AllDrives => None,
                QuickJumpScope::CurrentDir => current_dir.as_deref(),
                QuickJumpScope::CurrentDrive => drive_or_home.as_deref(),
            };

            let indexed_res: Option<(IndexBackend, Vec<QuickJumpHit>)> = if scope
                == QuickJumpScope::AllDrives
            {
                let mut combined = Vec::new();
                let mut used_backend = None;
                if let Some(cur) = current_dir.as_deref() {
                    if let Some((backend, local_hits)) = search_index(
                        &query,
                        Some(cur),
                        false,
                        false,
                        40,
                        ev_inst.as_deref(),
                        &cancel,
                    ) {
                        used_backend = Some(backend);
                        for h in local_hits {
                            combined.push(quick_jump_hit_from_path(
                                h.path,
                                h.is_dir,
                                current_dir.as_deref(),
                            ));
                        }
                    }
                }
                if !cancel.load(Ordering::Relaxed) {
                    if let Some((backend, global_hits)) =
                        search_index(&query, None, false, false, 160, ev_inst.as_deref(), &cancel)
                    {
                        used_backend = Some(backend);
                        for h in global_hits {
                            combined.push(quick_jump_hit_from_path(
                                h.path,
                                h.is_dir,
                                current_dir.as_deref(),
                            ));
                        }
                    }
                }
                used_backend.map(|b| (b, combined))
            } else {
                search_index(
                    &query,
                    scope_path,
                    false,
                    false,
                    150,
                    ev_inst.as_deref(),
                    &cancel,
                )
                .map(|(b, list)| {
                    let mapped = list
                        .into_iter()
                        .map(|h| quick_jump_hit_from_path(h.path, h.is_dir, current_dir.as_deref()))
                        .collect();
                    (b, mapped)
                })
            };

            if cancel.load(Ordering::Relaxed) {
                return;
            }

            if let Some((backend, mut raw_hits)) = indexed_res {
                raw_hits.extend(in_mem);
                let ranked =
                    rank_and_dedup_quick_jump_hits(raw_hits, current_dir.as_deref(), &query, 150);
                let _ = tx.send(UiMessage::QuickJumpResults {
                    generation,
                    hits: ranked,
                    engine: index_backend_to_engine(backend),
                    done: true,
                });
                return;
            }

            // Fallback to built-in multi-threaded walker when no index engine is available.
            let walk_root = match scope {
                QuickJumpScope::CurrentDir => current_dir.clone(),
                QuickJumpScope::CurrentDrive | QuickJumpScope::AllDrives => {
                    drive_or_home.clone().or_else(|| current_dir.clone())
                }
            }
            .unwrap_or_else(|| PathBuf::from("/"));

            let q = SearchQuery {
                root: walk_root,
                name_pattern: query.clone(),
                content_pattern: None,
                use_regex: false,
                case_sensitive: false,
                include_subdirs: true,
                max_results: 120,
            };
            let rx = BuiltinSearchEngine::spawn(q, cancel.clone());
            let mut collected = in_mem;
            while let Ok(ev) = rx.recv() {
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                match ev {
                    SearchEvent::Hit(h) => {
                        let is_dir = h.entry.is_dir();
                        collected.push(quick_jump_hit_from_path(
                            h.entry.path,
                            is_dir,
                            current_dir.as_deref(),
                        ));
                        if collected.len() % 15 == 0 {
                            let snap = rank_and_dedup_quick_jump_hits(
                                collected.clone(),
                                current_dir.as_deref(),
                                &query,
                                120,
                            );
                            let _ = tx.send(UiMessage::QuickJumpResults {
                                generation,
                                hits: snap,
                                engine: QuickJumpEngine::Builtin,
                                done: false,
                            });
                        }
                    }
                    SearchEvent::Done { .. } | SearchEvent::Error(_) => break,
                }
            }
            if !cancel.load(Ordering::Relaxed) {
                let ranked =
                    rank_and_dedup_quick_jump_hits(collected, current_dir.as_deref(), &query, 120);
                let _ = tx.send(UiMessage::QuickJumpResults {
                    generation,
                    hits: ranked,
                    engine: QuickJumpEngine::Builtin,
                    done: true,
                });
            }
        });
    }

    pub(crate) fn execute_quick_jump_action(
        &mut self,
        path: PathBuf,
        is_dir: bool,
        action: QuickJumpAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let q = self.quick_jump_input.read(cx).value().to_string();
        if !q.trim().is_empty() {
            self.config.record_recent_search(&q);
            self.persist_state();
        }
        let pane = self.model.active;
        let locale = self.config.locale;
        match action {
            QuickJumpAction::Open => {
                if is_dir {
                    self.navigate_pane(pane, VfsPath::Local(path));
                } else if let Err(e) = open_default(&path) {
                    let msg = e.to_string();
                    self.status_note = msg.clone();
                    self.show_toast(msg, true);
                }
            }
            QuickJumpAction::Locate => {
                self.open_external_path(pane, path, true, false);
            }
            QuickJumpAction::NewTab => {
                self.open_external_path(pane, path, !is_dir, true);
            }
            QuickJumpAction::OppositePane => {
                if let Some(opp) = self.model.target_pane_for(pane) {
                    if is_dir {
                        self.navigate_pane_background(opp, VfsPath::Local(path));
                    } else {
                        self.open_external_path(opp, path, true, false);
                    }
                }
            }
            QuickJumpAction::CopyPath => {
                cx.write_to_clipboard(ClipboardItem::new_string(
                    path.to_string_lossy().into_owned(),
                ));
                self.status_note = t(locale, TextKey::StatusPathCopied).into();
            }
            QuickJumpAction::OpenTerminal => {
                let dir = if is_dir {
                    path.as_path()
                } else {
                    path.parent().unwrap_or(&path)
                };
                if let Err(e) = open_terminal_at(dir, self.config.custom_terminal.as_deref()) {
                    self.status_note = e.to_string();
                }
            }
            QuickJumpAction::RevealInSystem => {
                if let Err(e) = reveal_in_system_explorer(&path) {
                    self.status_note = e.to_string();
                }
            }
        }
        self.close_modal(window, cx);
    }

    pub(crate) fn open_global_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_conflict_modal() {
            return;
        }
        self.cancel_modal_workers();
        let root_str = self
            .model
            .active_pane()
            .current_path()
            .as_local()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.search_root_input
            .update(cx, |s, cx| s.set_value(root_str, window, cx));
        self.search_name_input
            .update(cx, |s, cx| s.focus(window, cx));
        self.search_scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.modal_pos = None;
        self.modal = ActiveModal::Search {
            hits: Vec::new(),
            searching: false,
            scanned: 0,
            matched: 0,
            case_sensitive: false,
            use_regex: false,
            include_subdirs: true,
            engine: detect_index_backend(self.config.everything_instance.as_deref())
                .map(index_backend_to_engine),
            error: None,
        };
    }

    pub(crate) fn start_search_from_inputs(&mut self, cx: &mut Context<Self>) {
        let root_raw = self.search_root_input.read(cx).value().trim().to_string();
        let name_query = self.search_name_input.read(cx).value().to_string();
        let content_query = self.search_content_input.read(cx).value().to_string();
        let (case_sensitive, use_regex, include_subdirs) = match &self.modal {
            ActiveModal::Search {
                case_sensitive,
                use_regex,
                include_subdirs,
                ..
            } => (*case_sensitive, *use_regex, *include_subdirs),
            _ => (false, false, true),
        };
        if let Some(prev) = self.search_cancel.take() {
            prev.store(true, Ordering::Relaxed);
        }
        self.search_gen = self.search_gen.wrapping_add(1);
        let generation = self.search_gen;
        let cancel = Arc::new(AtomicBool::new(false));
        self.search_cancel = Some(cancel.clone());

        let expanded_root = expand_address_input(&root_raw);
        let root = if expanded_root.is_empty() {
            self.model
                .active_pane()
                .current_path()
                .as_local()
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/"))
        } else {
            let p = PathBuf::from(&expanded_root);
            if p.is_relative() {
                if let Some(base) = self.model.active_pane().current_path().as_local() {
                    base.join(p)
                } else {
                    p
                }
            } else {
                p
            }
        };

        if !root.is_dir() {
            let msg = if self.config.locale == Locale::ZhCn {
                format!("搜索路径不是有效文件夹: {}", root.display())
            } else {
                format!("Search root is not a valid directory: {}", root.display())
            };
            self.status_note = msg.clone();
            self.search_scroll.scroll_to_item(0, ScrollStrategy::Top);
            self.modal = ActiveModal::Search {
                hits: Vec::new(),
                searching: false,
                scanned: 0,
                matched: 0,
                case_sensitive,
                use_regex,
                include_subdirs,
                engine: None,
                error: Some(msg),
            };
            return;
        }

        let everything_instance = self.config.everything_instance.clone();
        let tx = self.msg_tx.clone();
        let q = SearchQuery {
            root,
            name_pattern: name_query.clone(),
            content_pattern: if content_query.trim().is_empty() {
                None
            } else {
                Some(content_query)
            },
            use_regex,
            case_sensitive,
            include_subdirs,
            max_results: 3_000,
        };

        self.search_scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.modal = ActiveModal::Search {
            hits: Vec::new(),
            searching: true,
            scanned: 0,
            matched: 0,
            case_sensitive,
            use_regex,
            include_subdirs,
            engine: None,
            error: None,
        };

        std::thread::spawn(move || {
            let can_use_index =
                q.content_pattern.is_none() && q.include_subdirs && !name_query.trim().is_empty();
            if can_use_index {
                if let Some((backend, found)) = search_index(
                    &name_query,
                    Some(&q.root),
                    q.case_sensitive,
                    q.use_regex,
                    q.max_results,
                    everything_instance.as_deref(),
                    &cancel,
                ) {
                    let _ = tx.send(UiMessage::SearchEngineInfo {
                        generation,
                        engine: index_backend_to_engine(backend),
                    });
                    let count = found.len();
                    let mut sent = 0usize;
                    for item in found {
                        if cancel.load(Ordering::Relaxed) {
                            break;
                        }
                        if let Ok(entry) = LocalFs::stat_sync(&item.path) {
                            sent += 1;
                            let _ = tx.send(UiMessage::Search {
                                generation,
                                event: SearchEvent::Hit(SearchHit {
                                    entry,
                                    matched_line: None,
                                    matched_preview: None,
                                }),
                            });
                        }
                    }
                    if !cancel.load(Ordering::Relaxed) {
                        let _ = tx.send(UiMessage::Search {
                            generation,
                            event: SearchEvent::Done {
                                scanned: count,
                                matched: sent,
                            },
                        });
                    }
                    return;
                }
            }
            let _ = tx.send(UiMessage::SearchEngineInfo {
                generation,
                engine: QuickJumpEngine::Builtin,
            });
            let rx = BuiltinSearchEngine::spawn(q, cancel);
            while let Ok(ev) = rx.recv() {
                if tx
                    .send(UiMessage::Search {
                        generation,
                        event: ev,
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
    }

    pub(crate) fn stop_search(&mut self) {
        if let Some(cancel) = self.search_cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.search_gen = self.search_gen.wrapping_add(1);
        if let Some(cancel) = self.quick_jump_cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.quick_jump_gen = self.quick_jump_gen.wrapping_add(1);
        if let ActiveModal::Search { searching, .. } = &mut self.modal {
            *searching = false;
        }
        if let ActiveModal::QuickJump { searching, .. } = &mut self.modal {
            *searching = false;
        }
    }

    pub(crate) fn feed_search_to_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let ActiveModal::Search { hits, .. } = &self.modal {
            if hits.is_empty() {
                return;
            }
            let name_q = self.search_name_input.read(cx).value().trim().to_string();
            let content_q = self
                .search_content_input
                .read(cx)
                .value()
                .trim()
                .to_string();
            let query = if !name_q.is_empty() {
                name_q
            } else {
                content_q
            };
            let id = format!("search-{}", uuid::Uuid::new_v4());
            let title = if query.is_empty() {
                if self.config.locale == Locale::ZhCn {
                    "搜索结果".into()
                } else {
                    "Results".into()
                }
            } else if self.config.locale == Locale::ZhCn {
                format!("搜索: {query}")
            } else {
                format!("Search: {query}")
            };
            let entries = hits_to_virtual_entries(hits.clone());
            self.virtual_lists.insert(&id, entries);
            self.close_modal(window, cx);
            self.navigate_pane(self.model.active, VfsPath::VirtualList { id, title });
        }
    }

    pub(crate) fn submit_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let value = self.modal_text_input.read(cx).value().trim().to_string();
        let modal = std::mem::replace(&mut self.modal, ActiveModal::None);
        match modal {
            ActiveModal::Rename {
                pane,
                target_path,
                is_dir,
                stem_selected,
            } => {
                if !value.is_empty() {
                    if let Err(reason) = validate_item_name(&value) {
                        self.modal = ActiveModal::Rename {
                            pane,
                            target_path,
                            is_dir,
                            stem_selected,
                        };
                        self.modal_text_input
                            .update(cx, |s, cx| s.focus(window, cx));
                        self.show_toast(reason.into(), true);
                        return;
                    } else if let Some(parent) = target_path.parent() {
                        let new_path = parent.join(&value);
                        let same_case_only = cfg!(windows)
                            && target_path
                                .file_name()
                                .map(|n| n.to_string_lossy().eq_ignore_ascii_case(&value))
                                .unwrap_or(false);
                        if !same_case_only
                            && new_path != target_path
                            && std::fs::symlink_metadata(&new_path).is_ok()
                        {
                            self.modal = ActiveModal::Rename {
                                pane,
                                target_path,
                                is_dir,
                                stem_selected,
                            };
                            self.modal_text_input
                                .update(cx, |s, cx| s.focus(window, cx));
                            self.show_toast(
                                if self.config.locale == Locale::ZhCn {
                                    format!("已存在同名文件或文件夹: {value}")
                                } else {
                                    format!("Target already exists: {value}")
                                },
                                true,
                            );
                            return;
                        } else {
                            match std::fs::rename(&target_path, &new_path) {
                                Ok(()) => {
                                    self.invalidate_folder_sizes_for(&[
                                        target_path.clone(),
                                        new_path.clone(),
                                    ]);
                                    self.virtual_lists.rename_in_memory(&target_path, &new_path);
                                    let updated_cuts: Vec<PathBuf> = self
                                        .cut_paths
                                        .iter()
                                        .filter(|p| is_path_equal_or_descendant(p, &target_path))
                                        .cloned()
                                        .collect();
                                    for old_p in updated_cuts {
                                        self.cut_paths.remove(&old_p);
                                        if let Ok(rel) = old_p.strip_prefix(&target_path) {
                                            self.cut_paths.insert(new_path.join(rel));
                                        } else {
                                            self.cut_paths.insert(new_path.clone());
                                        }
                                    }
                                    self.model.pane_mut(pane).pending_cursor_name = Some(value);
                                    self.reload_pane(pane);
                                    for other in self.model.visible_panes() {
                                        if other == pane {
                                            continue;
                                        }
                                        let other_path =
                                            self.model.pane(other).current_path().clone();
                                        if other_path.as_local() == Some(parent)
                                            || matches!(other_path, VfsPath::VirtualList { .. })
                                        {
                                            self.reload_pane(other);
                                        }
                                    }
                                }
                                Err(e) => {
                                    let msg = e.to_string();
                                    self.modal = ActiveModal::Rename {
                                        pane,
                                        target_path,
                                        is_dir,
                                        stem_selected,
                                    };
                                    self.modal_text_input
                                        .update(cx, |s, cx| s.focus(window, cx));
                                    self.status_note = msg.clone();
                                    self.show_toast(msg, true);
                                    return;
                                }
                            }
                        }
                    }
                }
                self.close_modal(window, cx);
            }
            ActiveModal::NewItem { pane, is_dir } => {
                if !value.is_empty() {
                    if let Err(reason) = validate_item_name(&value) {
                        self.modal = ActiveModal::NewItem { pane, is_dir };
                        self.modal_text_input
                            .update(cx, |s, cx| s.focus(window, cx));
                        self.show_toast(reason.into(), true);
                        return;
                    } else if let Some(base) = self
                        .model
                        .pane(pane)
                        .current_path()
                        .as_local()
                        .map(Path::to_path_buf)
                    {
                        let target = base.join(&value);
                        let res = if is_dir {
                            std::fs::create_dir(&target)
                        } else {
                            std::fs::OpenOptions::new()
                                .write(true)
                                .create_new(true)
                                .open(&target)
                                .map(|_| ())
                        };
                        match res {
                            Ok(()) => {
                                self.model.pane_mut(pane).pending_cursor_name = Some(value);
                                self.reload_pane(pane);
                                for other in self.model.visible_panes() {
                                    if other != pane
                                        && self.model.pane(other).current_path().as_local()
                                            == Some(base.as_path())
                                    {
                                        self.reload_pane(other);
                                    }
                                }
                            }
                            Err(e) => {
                                let msg = e.to_string();
                                self.modal = ActiveModal::NewItem { pane, is_dir };
                                self.modal_text_input
                                    .update(cx, |s, cx| s.focus(window, cx));
                                self.status_note = msg.clone();
                                self.show_toast(msg, true);
                                return;
                            }
                        }
                    }
                }
                self.close_modal(window, cx);
            }
            ActiveModal::AddressBar { pane } => {
                if !value.is_empty() {
                    let expanded = expand_address_input(&value);
                    let lower = expanded.to_ascii_lowercase();
                    if lower == "computer://" || lower == "this pc" || expanded == "此电脑" {
                        self.navigate_pane(pane, VfsPath::Drives);
                    } else if lower.starts_with("search://") {
                        // Ignore echoing current virtual-list URI back into address bar.
                    } else {
                        let raw_p = PathBuf::from(&expanded);
                        let p = if raw_p.is_relative() {
                            if let Some(base) = self.model.pane(pane).current_path().as_local() {
                                base.join(raw_p)
                            } else {
                                raw_p
                            }
                        } else {
                            raw_p
                        };
                        if p.is_file() {
                            self.open_external_path(pane, p, true, false);
                        } else if p.exists() {
                            self.navigate_pane(pane, VfsPath::Local(p));
                        } else {
                            let msg = if self.config.locale == Locale::ZhCn {
                                format!("路径不存在: {}", p.display())
                            } else {
                                format!("Path not found: {}", p.display())
                            };
                            self.modal = ActiveModal::AddressBar { pane };
                            self.modal_text_input
                                .update(cx, |s, cx| s.focus(window, cx));
                            self.status_note = msg.clone();
                            self.show_toast(msg, true);
                            return;
                        }
                    }
                }
                self.close_modal(window, cx);
            }
            ActiveModal::TabAlias {
                pane,
                tab_index,
                color,
            } => {
                if let Some(tab_id) = self
                    .model
                    .pane(pane)
                    .tabs
                    .tabs()
                    .get(tab_index)
                    .map(|t| t.id)
                {
                    if let Some(tab) = self.model.pane_mut(pane).tabs.tab_by_id_mut(tab_id) {
                        tab.alias = if value.is_empty() { None } else { Some(value) };
                        tab.color = color;
                    }
                    self.persist_state();
                }
                self.close_modal(window, cx);
            }
            ActiveModal::MaskSelect { pane, select } => {
                self.apply_mask_selection(pane, &value, select);
                self.close_modal(window, cx);
            }
            ActiveModal::TransferConfirm {
                kind,
                sources,
                dst_dir,
            } => {
                let mask_opt = (!value.is_empty()).then_some(value);
                self.start_transfer_with_mask(kind, sources, dst_dir, mask_opt);
                self.close_modal(window, cx);
            }
            other => {
                self.modal = other;
            }
        }
    }

    fn open_cursor_entry(&mut self, pane: PaneId) {
        let is_drives = matches!(self.model.pane(pane).current_path(), VfsPath::Drives);
        if let Some(entry) = self.model.pane(pane).cursor_entry().cloned() {
            if entry.is_dir() {
                let target = if is_drives {
                    let other_path = self
                        .model
                        .target_pane_for(pane)
                        .and_then(|tp| self.model.pane(tp).current_path().as_local())
                        .map(PathBuf::from);
                    self.model
                        .pane(pane)
                        .resolve_drive_switch_target(&entry.path, other_path.as_deref())
                } else {
                    entry.path
                };
                self.navigate_pane(pane, VfsPath::Local(target));
            } else if let Err(e) = open_default(&entry.path) {
                let msg = e.to_string();
                self.status_note = msg.clone();
                self.show_toast(msg, true);
            }
        }
    }

    pub(crate) fn queue_native_icons_for_entries(&mut self, entries: &[FileEntry]) {
        if !self.config.use_native_icons {
            return;
        }
        let mut dispatched = 0usize;
        for entry in entries {
            if dispatched >= 64 {
                break;
            }
            let key = native_icon_cache_key(&entry.path, entry.is_dir(), &entry.extension);
            if self.native_icon_cache.contains_key(&key) || self.native_icon_inflight.contains(&key)
            {
                continue;
            }
            self.native_icon_inflight.insert(key.clone());
            let path = entry.path.clone();
            let is_dir = entry.is_dir();
            let ext = entry.extension.clone();
            let tx = self.msg_tx.clone();
            dispatched += 1;
            self.rt.spawn(async move {
                let icon = tokio::task::spawn_blocking(move || {
                    extract_native_icon(&path, is_dir, &ext).and_then(native_icon_to_gpui_image)
                })
                .await
                .ok()
                .flatten();
                let _ = tx.send(UiMessage::NativeIconReady { key, icon });
            });
        }
    }

    pub(crate) fn handle_cross_pane_tab_drop(
        &mut self,
        src_pane: PaneId,
        src_idx: usize,
        dst_pane: PaneId,
        dst_idx: usize,
        position: Point<Pixels>,
        mods: Modifiers,
    ) {
        if src_pane == dst_pane {
            return;
        }
        if mods.control || mods.platform {
            self.transfer_tab_between_panes(src_pane, src_idx, dst_pane, dst_idx, false);
        } else if mods.shift {
            self.transfer_tab_between_panes(src_pane, src_idx, dst_pane, dst_idx, true);
        } else {
            if !self.has_conflict_modal() {
                self.modal = ActiveModal::TabDropMenu {
                    source_pane: src_pane,
                    source_index: src_idx,
                    target_pane: dst_pane,
                    target_index: dst_idx,
                    position,
                };
            }
        }
    }

    pub(crate) fn transfer_tab_between_panes(
        &mut self,
        src_pane: PaneId,
        src_idx: usize,
        dst_pane: PaneId,
        dst_idx: usize,
        want_move: bool,
    ) {
        let locale = self.config.locale;
        let Some(src_tab) = self.model.pane(src_pane).tabs.tabs().get(src_idx).cloned() else {
            return;
        };
        let src_len = self.model.pane(src_pane).tabs.tabs().len();
        let can_move = src_len > 1;

        self.model
            .pane_mut(dst_pane)
            .tabs
            .insert_cloned_tab_with_history(&src_tab, dst_idx, true, want_move && can_move);

        if want_move {
            if can_move {
                let _ = self
                    .model
                    .pane_mut(src_pane)
                    .tabs
                    .remove_tab_for_transfer(src_idx, true);
                self.status_note = t(locale, TextKey::TabDropMovedNote).into();
                self.reload_pane(src_pane);
            } else {
                self.status_note = t(locale, TextKey::TabDropFallbackCopyLast).into();
            }
        } else {
            self.status_note = t(locale, TextKey::TabDropCopiedNote).into();
        }

        self.model.set_active(dst_pane);
        self.model.pane_mut(src_pane).clear_selection();
        self.model.pane_mut(dst_pane).clear_selection();
        self.pending_sync_filter = true;
        self.reload_pane(dst_pane);
        self.sync_watched_dirs();
        self.persist_state();
    }

    pub(crate) fn request_close_tab(&mut self, pane: PaneId, index: usize) {
        self.pending_item_click = None;
        let tabs = self.model.pane(pane).tabs.tabs();
        if tabs.len() <= 1 || index >= tabs.len() {
            return;
        }
        // Read everything we need from `tabs` before the first `&mut self` call, so the
        // immutable borrow of `self.model` ends here.
        let locked = tabs[index].lock_mode.is_locked();
        let title = localized_tab_title(&tabs[index], self.config.locale);
        if locked {
            if self.has_conflict_modal() {
                return;
            }
            self.cancel_modal_workers();
            self.modal_pos = None;
            self.modal = ActiveModal::ConfirmCloseLockedTab {
                pane,
                tab_index: index,
                title,
            };
            return;
        }
        if let TabCloseResult::Closed(_) = self.model.pane_mut(pane).tabs.close_tab(index) {
            let state = self.model.pane_mut(pane);
            state.clear_selection();
            state.pending_cursor_name = None;
            self.pending_sync_filter = true;
            self.reload_pane(pane);
            self.sync_watched_dirs();
            self.persist_state();
        }
    }

    pub(crate) fn show_toast(&mut self, message: String, is_error: bool) {
        self.toast_token = self.toast_token.wrapping_add(1);
        let token = self.toast_token;
        self.toast = Some((message, is_error, token));
        let tx = self.msg_tx.clone();
        self.rt.spawn(async move {
            tokio::time::sleep(Duration::from_secs(3)).await;
            let _ = tx.send(UiMessage::ToastClear { token });
        });
    }

    pub(crate) fn open_sendto_submenu(
        &mut self,
        pane: PaneId,
        target: Option<PathBuf>,
        position: Point<Pixels>,
    ) {
        if self.has_conflict_modal() {
            return;
        }
        let paths: Vec<PathBuf> = {
            let pstate = self.model.pane(pane);
            let sel = pstate.explicit_selection_in_order();
            if !sel.is_empty() {
                sel
            } else if let Some(t) = target {
                vec![t]
            } else {
                Vec::new()
            }
        };
        if paths.is_empty() {
            return;
        }
        let targets = list_sendto_targets();
        self.modal = ActiveModal::SendToMenu {
            pane,
            paths,
            targets,
            position,
        };
    }

    pub(crate) fn invoke_sendto_item(
        &mut self,
        pane: PaneId,
        paths: Vec<PathBuf>,
        target: SendToTarget,
    ) {
        let locale = self.config.locale;
        match target.kind {
            SendToKind::CompressedFolder => {
                if let Some(first) = paths.first().cloned() {
                    self.compress_selection_to_zip_with_sources(pane, paths, first);
                }
            }
            SendToKind::DesktopShortcut => {
                let tx = self.msg_tx.clone();
                let ok_msg = t(locale, TextKey::SendToShortcutsCreated).to_string();
                self.rt.spawn(async move {
                    let res = tokio::task::spawn_blocking(move || create_desktop_shortcuts(&paths))
                        .await
                        .map_err(|e| e.to_string())
                        .and_then(|r| r.map_err(|e| e.to_string()));
                    match res {
                        Ok(()) => {
                            let _ = tx.send(UiMessage::SendToDone {
                                message: ok_msg,
                                is_error: false,
                            });
                        }
                        Err(e) => {
                            let _ = tx.send(UiMessage::SendToDone {
                                message: e,
                                is_error: true,
                            });
                        }
                    }
                });
            }
            SendToKind::DocumentsFolder => {
                if let Some(docs) = user_documents_dir() {
                    self.start_transfer(TransferKind::Copy, paths, docs);
                } else {
                    self.show_toast("Documents folder not found".into(), true);
                }
            }
            SendToKind::ExecutableOrLink | SendToKind::Other => {
                match launch_sendto_target(&target.path, &paths) {
                    Ok(()) => {
                        self.show_toast(
                            format!("{}: {}", t(locale, TextKey::CtxSendTo), target.display_name),
                            false,
                        );
                    }
                    Err(e) => {
                        let msg = e.to_string();
                        self.status_note = msg.clone();
                        self.show_toast(msg, true);
                    }
                }
            }
        }
    }

    pub(crate) fn open_sendto_folder(&mut self) {
        if let Some(dir) = sendto_folder_path() {
            if let Err(e) = open_default(&dir) {
                let msg = e.to_string();
                self.status_note = msg.clone();
                self.show_toast(msg, true);
            }
        }
    }

    pub(crate) fn compress_selection_to_zip(&mut self, pane: PaneId, target: PathBuf) {
        let sources: Vec<PathBuf> = {
            let pstate = self.model.pane(pane);
            let sel = pstate.explicit_selection_in_order();
            if !sel.is_empty() && sel.contains(&target) {
                sel
            } else {
                vec![target.clone()]
            }
        };
        self.compress_selection_to_zip_with_sources(pane, sources, target);
    }

    pub(crate) fn compress_selection_to_zip_with_sources(
        &mut self,
        pane: PaneId,
        sources: Vec<PathBuf>,
        _fallback_target: PathBuf,
    ) {
        let locale = self.config.locale;
        if self.active_archive.is_some() {
            self.show_toast(
                if locale == Locale::ZhCn {
                    "已有压缩/解压任务正在进行中，请稍候".into()
                } else {
                    "Another archive operation is already in progress".into()
                },
                true,
            );
            return;
        }
        let Some(dst_dir) = self
            .model
            .pane(pane)
            .current_path()
            .as_local()
            .map(PathBuf::from)
        else {
            let msg: String = if locale == Locale::ZhCn {
                "当前视图不是本地文件夹，无法创建压缩包".into()
            } else {
                "Cannot create archive in a non-local view".into()
            };
            self.status_note = msg.clone();
            self.show_toast(msg, true);
            return;
        };
        let target_dir = dst_dir.clone();
        let out_zip = default_zip_output_path(&sources, &dst_dir);
        let out_name = out_zip
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.archive_gen = self.archive_gen.wrapping_add(1);
        let generation = self.archive_gen;
        let cancel = Arc::new(AtomicBool::new(false));
        self.active_archive = Some((
            ArchiveProgress {
                is_compress: true,
                archive_name: out_name.clone(),
                current_file: String::new(),
                bytes_done: 0,
                bytes_total: 0,
                files_done: 0,
                files_total: 0,
                indeterminate: false,
            },
            cancel.clone(),
        ));
        self.status_note = format!("{}: {out_name}", t(locale, TextKey::StatusCompressing));
        let tx = self.msg_tx.clone();
        let tx_prog = tx.clone();
        let out_zip_ret = out_zip.clone();
        self.rt.spawn(async move {
            let res = tokio::task::spawn_blocking(move || {
                compress_to_zip_with_progress(&sources, &out_zip, &cancel, move |progress| {
                    let _ = tx_prog.send(UiMessage::ArchiveProgress {
                        generation,
                        progress,
                    });
                })
            })
            .await
            .map_err(|e| ArchiveError::CommandFailed(e.to_string()))
            .and_then(|r| r);
            let (output_path, message, is_error, cancelled) = match res {
                Ok(_) => (
                    Some(out_zip_ret),
                    format!("{}: {out_name}", t(locale, TextKey::StatusCompressedDone)),
                    false,
                    false,
                ),
                Err(ArchiveError::Cancelled) => (
                    None,
                    t(locale, TextKey::ArchiveCancelled).to_string(),
                    false,
                    true,
                ),
                Err(e) => (None, e.to_string(), true, false),
            };
            let _ = tx.send(UiMessage::ArchiveFinished {
                generation,
                target_dir,
                output_path,
                message,
                is_error,
                cancelled,
            });
        });
    }

    pub(crate) fn extract_archive_file(&mut self, archive_path: PathBuf, into_subfolder: bool) {
        let locale = self.config.locale;
        if self.active_archive.is_some() {
            self.show_toast(
                if locale == Locale::ZhCn {
                    "已有压缩/解压任务正在进行中，请稍候".into()
                } else {
                    "Another archive operation is already in progress".into()
                },
                true,
            );
            return;
        }
        let Some(parent) = archive_path.parent().map(PathBuf::from) else {
            return;
        };
        if detect_archive_format(&archive_path).is_none() {
            return;
        }
        let target_dir = parent.clone();
        let dst_dir = if into_subfolder {
            parent.join(archive_stem(&archive_path))
        } else {
            parent
        };
        let archive_name = archive_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let dst_label = dst_dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| dst_dir.to_string_lossy().into_owned());
        let select_target = if into_subfolder {
            Some(dst_dir.clone())
        } else {
            None
        };
        self.archive_gen = self.archive_gen.wrapping_add(1);
        let generation = self.archive_gen;
        let cancel = Arc::new(AtomicBool::new(false));
        self.active_archive = Some((
            ArchiveProgress {
                is_compress: false,
                archive_name,
                current_file: String::new(),
                bytes_done: 0,
                bytes_total: 0,
                files_done: 0,
                files_total: 0,
                indeterminate: false,
            },
            cancel.clone(),
        ));
        self.status_note = t(locale, TextKey::StatusExtracting).into();
        let tx = self.msg_tx.clone();
        let tx_prog = tx.clone();
        self.rt.spawn(async move {
            let res = tokio::task::spawn_blocking(move || {
                extract_archive_with_progress(&archive_path, &dst_dir, &cancel, move |progress| {
                    let _ = tx_prog.send(UiMessage::ArchiveProgress {
                        generation,
                        progress,
                    });
                })
            })
            .await
            .map_err(|e| ArchiveError::CommandFailed(e.to_string()))
            .and_then(|r| r);
            let (output_path, message, is_error, cancelled) = match res {
                Ok(_) => (
                    select_target,
                    format!("{}: {dst_label}", t(locale, TextKey::StatusExtractedDone)),
                    false,
                    false,
                ),
                Err(ArchiveError::Cancelled) => (
                    None,
                    t(locale, TextKey::ArchiveCancelled).to_string(),
                    false,
                    true,
                ),
                Err(e) => (None, e.to_string(), true, false),
            };
            let _ = tx.send(UiMessage::ArchiveFinished {
                generation,
                target_dir,
                output_path,
                message,
                is_error,
                cancelled,
            });
        });
    }

    fn update_marquee_selection(&mut self, cur_pos: Point<Pixels>) {
        let Some(mut m) = self.marquee.clone() else {
            return;
        };
        if matches!(self.model.pane(m.pane).current_path(), VfsPath::Drives) {
            self.marquee = None;
            return;
        }
        m.current = cur_pos;
        let dx = f32::from(m.current.x) - f32::from(m.origin.x);
        let dy = f32::from(m.current.y) - f32::from(m.origin.y);
        if !m.active && (dx.abs() >= 5.0 || dy.abs() >= 5.0) {
            m.active = true;
            self.last_empty_click = None;
        }
        if m.active {
            let bounds_opt = self
                .pane_list_bounds
                .read()
                .ok()
                .and_then(|g| g.get(&m.pane).copied());
            if let Some(bounds) = bounds_opt {
                let row_h = self.config.row_height.max(1.0);
                let top_y = f32::from(bounds.top());
                let bot_y = f32::from(bounds.bottom());
                let cur_y = f32::from(m.current.y);
                let base_handle = self.scroll_handle(m.pane).0.borrow().base_handle.clone();
                let mut offset = base_handle.offset();
                let max_off = base_handle.max_offset();
                if cur_y < top_y + 24.0 && f32::from(offset.y) < 0.0 {
                    let ny = (f32::from(offset.y) + row_h * 0.6).min(0.0);
                    offset.y = px(ny);
                    base_handle.set_offset(offset);
                } else if cur_y > bot_y - 24.0 && -f32::from(offset.y) < f32::from(max_off.y) {
                    let ny = (f32::from(offset.y) - row_h * 0.6).max(-f32::from(max_off.y));
                    offset.y = px(ny);
                    base_handle.set_offset(offset);
                }

                let scroll_y = (-f32::from(base_handle.offset().y)).max(0.0);
                let cur_content_y = cur_y - top_y + scroll_y;
                let min_y = m.origin_content_y.min(cur_content_y);
                let max_y = m.origin_content_y.max(cur_content_y);
                let is_drives = matches!(self.model.pane(m.pane).current_path(), VfsPath::Drives);
                let entry_offset = if is_drives { 0usize } else { 1usize };

                let pstate = self.model.pane_mut(m.pane);
                let mut next_sel = if m.additive {
                    m.base_selection.clone()
                } else {
                    HashSet::new()
                };
                let mut last_hit = None;
                for (i, &raw_idx) in pstate.visible_indices.iter().enumerate() {
                    let row_top = (entry_offset + i) as f32 * row_h;
                    let row_bot = row_top + row_h;
                    if row_bot > min_y && row_top < max_y {
                        let path = pstate.entries[raw_idx].path.clone();
                        if m.toggle && m.base_selection.contains(&path) {
                            next_sel.remove(&path);
                        } else {
                            next_sel.insert(path);
                        }
                        last_hit = Some(i);
                    }
                }
                pstate.selected_paths = next_sel;
                if let Some(hit) = last_hit {
                    pstate.cursor_index = hit;
                }
            }
        }
        self.marquee = Some(m);
    }

    pub(crate) fn open_native_menu_for_selection(&mut self, pane: PaneId, target: Option<PathBuf>) {
        let paths: Vec<PathBuf> = {
            let pstate = self.model.pane(pane);
            let sel = pstate.explicit_selection_in_order();
            if !sel.is_empty() {
                sel
            } else if let Some(t) = target {
                vec![t]
            } else {
                Vec::new()
            }
        };
        if paths.is_empty() {
            return;
        }
        let _ = show_native_context_menu_ex(0, &paths, None, 0, 0, false);
    }

    pub(crate) fn open_native_menu_for_bg(&mut self, pane: PaneId, extended_verbs: bool) {
        if let Some(dir) = self.model.pane(pane).current_path().as_local() {
            let _ = show_native_context_menu_ex(0, &[], Some(dir), 0, 0, extended_verbs);
        }
    }

    pub(crate) fn open_default_fm_enable(&mut self) {
        match std::env::current_exe() {
            Ok(exe) => match set_default_file_manager(&exe) {
                Ok(()) => {
                    self.default_fm_active = true;
                    self.status_note =
                        t(self.config.locale, TextKey::SettingsDefaultFmEnabledNote).into();
                }
                Err(e) => self.status_note = e.to_string(),
            },
            Err(e) => self.status_note = e.to_string(),
        }
    }

    pub(crate) fn open_default_fm_restore(&mut self) {
        match restore_default_file_manager() {
            Ok(()) => {
                self.default_fm_active = false;
                self.status_note =
                    t(self.config.locale, TextKey::SettingsDefaultFmRestoredNote).into();
            }
            Err(e) => self.status_note = e.to_string(),
        }
    }

    pub(crate) fn measure_folder(&mut self, path: PathBuf) {
        if let Some(prev) = self.props_measure_cancel.take() {
            prev.store(true, Ordering::Relaxed);
        }
        self.props_measure_gen = self.props_measure_gen.wrapping_add(1);
        let generation = self.props_measure_gen;
        let cancel = Arc::new(AtomicBool::new(false));
        self.props_measure_cancel = Some(cancel.clone());
        let tx = self.msg_tx.clone();
        self.rt.spawn(async move {
            let path_job = path.clone();
            let size_opt = tokio::task::spawn_blocking(move || {
                folder_size_cancellable_sync(&path_job, &cancel)
            })
            .await
            .ok()
            .flatten();
            if let Some(size) = size_opt {
                let _ = tx.send(UiMessage::FolderSizeReady {
                    generation,
                    path,
                    size,
                });
            }
        });
    }

    pub(crate) fn cancel_folder_size_modal(&mut self) {
        if let Some(cancel) = self.folder_size_cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.folder_size_gen = self.folder_size_gen.wrapping_add(1);
        if let ActiveModal::FolderSize {
            calculating,
            cancelled,
            ..
        } = &mut self.modal
        {
            if *calculating {
                *calculating = false;
                *cancelled = true;
            }
        }
    }

    pub(crate) fn start_folder_size_calculation(&mut self, targets: Vec<PathBuf>) {
        if let Some(prev) = self.folder_size_cancel.take() {
            prev.store(true, Ordering::Relaxed);
        }
        self.folder_size_gen = self.folder_size_gen.wrapping_add(1);
        let generation = self.folder_size_gen;
        let locale = self.config.locale;
        let display_label = if targets.len() == 1 {
            targets[0].to_string_lossy().into_owned()
        } else {
            format!(
                "{} ({})",
                t(locale, TextKey::FolderSizeItemsSelected),
                targets.len()
            )
        };
        let cancel = Arc::new(AtomicBool::new(false));
        self.folder_size_cancel = Some(cancel.clone());
        // Preserve modal position when recalculating inside an already-open FolderSize modal.
        if !matches!(self.modal, ActiveModal::FolderSize { .. }) {
            self.modal_pos = None;
        }
        self.modal = ActiveModal::FolderSize {
            targets: targets.clone(),
            display_label,
            stats: FolderSizeStats::default(),
            calculating: true,
            cancelled: false,
        };
        let tx = self.msg_tx.clone();
        let tx_prog = tx.clone();
        self.rt.spawn(async move {
            let (stats, cancelled) =
                calculate_items_size_with_progress(targets, cancel, move |partial| {
                    let _ = tx_prog.send(UiMessage::FolderSizeProgress {
                        generation,
                        stats: partial,
                        done: false,
                        cancelled: false,
                    });
                })
                .await;
            let _ = tx.send(UiMessage::FolderSizeProgress {
                generation,
                stats,
                done: true,
                cancelled,
            });
        });
    }

    pub(crate) fn open_folder_size_modal(
        &mut self,
        pane: PaneId,
        explicit_targets: Option<Vec<PathBuf>>,
    ) {
        if self.has_conflict_modal()
            || matches!(self.model.pane(pane).current_path(), VfsPath::Drives)
        {
            return;
        }
        let targets = if let Some(list) = explicit_targets {
            if list.is_empty() {
                return;
            }
            list
        } else {
            let selected = self.model.pane(pane).explicit_selection_in_order();
            if !selected.is_empty() {
                selected
            } else if let Some(entry) = self.model.pane(pane).cursor_entry() {
                if entry.is_dir() {
                    vec![entry.path.clone()]
                } else {
                    self.status_note =
                        t(self.config.locale, TextKey::FolderSizeSelectDirHint).into();
                    return;
                }
            } else {
                self.status_note = t(self.config.locale, TextKey::FolderSizeSelectDirHint).into();
                return;
            }
        };
        if !matches!(self.modal, ActiveModal::FolderSize { .. }) {
            self.cancel_modal_workers();
        }
        self.start_folder_size_calculation(targets);
    }

    fn handle_item_left_mouse_down(
        &mut self,
        pane: PaneId,
        idx: usize,
        path: PathBuf,
        is_dir: bool,
        ev: &gpui::MouseDownEvent,
    ) {
        self.dismiss_context_menu();
        self.item_click_consumed_pos = Some(ev.position);
        self.marquee = None;
        if self.model.active != pane {
            self.pending_sync_filter = true;
        }
        self.model.set_active(pane);
        self.model.pane_mut(pane).cursor_index = idx;
        let now = Instant::now();
        let is_double = ev.click_count >= 2
            || self
                .last_item_click
                .as_ref()
                .is_some_and(|(p, prev_path, t)| {
                    *p == pane
                        && *prev_path == path
                        && now.duration_since(*t) <= Duration::from_millis(450)
                });
        if is_double {
            self.pending_item_click = None;
            self.last_item_click = None;
            if is_dir {
                let is_drives = matches!(self.model.pane(pane).current_path(), VfsPath::Drives);
                let target = if is_drives {
                    let other_path = self
                        .model
                        .target_pane_for(pane)
                        .and_then(|tp| self.model.pane(tp).current_path().as_local())
                        .map(PathBuf::from);
                    self.model
                        .pane(pane)
                        .resolve_drive_switch_target(&path, other_path.as_deref())
                } else {
                    path
                };
                self.navigate_pane(pane, VfsPath::Local(target));
            } else if let Err(e) = open_default(&path) {
                let msg = e.to_string();
                self.status_note = msg.clone();
                self.show_toast(msg, true);
            }
            return;
        }
        let is_drives = matches!(self.model.pane(pane).current_path(), VfsPath::Drives);
        let pstate = self.model.pane_mut(pane);
        if is_drives {
            self.pending_item_click = None;
            pstate.selected_paths.clear();
            pstate.selected_paths.insert(path.clone());
            pstate.selection_anchor = Some(idx);
        } else if ev.modifiers.shift {
            self.pending_item_click = None;
            pstate.select_range_to(idx, ev.modifiers.control || ev.modifiers.platform);
        } else if ev.modifiers.control || ev.modifiers.platform {
            if pstate.selected_paths.contains(&path) {
                // Defer Ctrl-deselect until mouse_up so Ctrl+drag keeps the whole multi-selection.
                self.pending_item_click = Some((pane, idx, path.clone(), true));
            } else {
                self.pending_item_click = None;
                pstate.selected_paths.insert(path.clone());
                pstate.selection_anchor = Some(idx);
            }
        } else if pstate.selected_paths.contains(&path) && pstate.selected_paths.len() > 1 {
            // Defer collapsing multi-selection until mouse_up so dragging any selected item drags all of them.
            self.pending_item_click = Some((pane, idx, path.clone(), false));
        } else {
            self.pending_item_click = None;
            pstate.selected_paths.clear();
            pstate.selected_paths.insert(path.clone());
            pstate.selection_anchor = Some(idx);
        }
        self.last_item_click = Some((pane, path, now));
    }

    fn handle_empty_space_mouse_down(
        &mut self,
        pane: PaneId,
        pos: Point<Pixels>,
        click_count: usize,
        modifiers: Modifiers,
    ) {
        if let Some(finished_at) = self.marquee_finished_at.take() {
            if finished_at.elapsed() < Duration::from_millis(50) {
                return;
            }
        }
        if self.item_click_consumed_pos.take() == Some(pos) {
            return;
        }
        if self.model.active != pane {
            self.pending_sync_filter = true;
        }
        self.model.set_active(pane);
        let now = Instant::now();
        let is_double = click_count >= 2
            || self
                .last_empty_click
                .is_some_and(|(prev_pane, prev_time, prev_pos)| {
                    prev_pane == pane
                        && now.duration_since(prev_time) <= Duration::from_millis(450)
                        && (f32::from(pos.x) - f32::from(prev_pos.x)).abs() <= 8.0
                        && (f32::from(pos.y) - f32::from(prev_pos.y)).abs() <= 8.0
                });
        if is_double {
            self.last_empty_click = None;
            self.navigate_up(pane);
        } else {
            if !modifiers.control && !modifiers.platform && !modifiers.shift {
                self.model.pane_mut(pane).clear_selection();
            }
            self.last_empty_click = Some((pane, now, pos));
        }
    }

    pub(crate) fn copy_smart_path(&mut self, cx: &mut Context<Self>) {
        let locale = self.config.locale;
        let selected = self.model.active_pane().explicit_selection_in_order();
        if !selected.is_empty() {
            let text = selected
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("\n");
            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
            self.status_note = if selected.len() == 1 {
                format!("{}: {text}", t(locale, TextKey::StatusCopiedSelectedPaths))
            } else {
                format!(
                    "{} ({})",
                    t(locale, TextKey::StatusCopiedSelectedPaths),
                    selected.len()
                )
            };
        } else if let Some(dir) = self.model.active_pane().current_path().as_local() {
            let text = dir.to_string_lossy().into_owned();
            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
            self.status_note = format!("{}: {text}", t(locale, TextKey::StatusCopiedDirPath));
        }
    }

    pub(crate) fn open_properties(&mut self, pane: PaneId, path: PathBuf, cx: &mut Context<Self>) {
        if self.has_conflict_modal() {
            return;
        }
        #[cfg(windows)]
        {
            if let Ok(true) = show_file_properties(&path) {
                return;
            }
            self.open_in_app_properties(pane, path);
            let _ = cx;
        }
        #[cfg(target_os = "macos")]
        {
            // On macOS, Finder "Get Info" runs `osascript`; keep it off the UI thread so the
            // window never freezes while AppleScript launches.
            let entity = cx.entity().clone();
            let path_bg = path.clone();
            let (tx, rx) = flume::bounded::<bool>(1);
            std::thread::spawn(move || {
                let opened = matches!(show_file_properties(&path_bg), Ok(true));
                let _ = tx.send(opened);
            });
            cx.spawn(async move |_weak, cx| {
                let opened = rx.recv_async().await.unwrap_or(false);
                if !opened {
                    let _ = entity.update(cx, |ws, cx| {
                        ws.open_in_app_properties(pane, path);
                        cx.notify();
                    });
                }
            })
            .detach();
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let _ = cx;
            self.open_in_app_properties(pane, path);
        }
    }

    fn open_in_app_properties(&mut self, pane: PaneId, path: PathBuf) {
        match LocalFs::stat_sync(&path) {
            Ok(entry) => {
                self.cancel_modal_workers();
                let cached = if entry.is_dir() {
                    self.model.pane(pane).folder_sizes.get(&path).copied()
                } else {
                    Some(entry.size)
                };
                let measuring = entry.is_dir() && cached.is_none();
                self.modal_pos = None;
                self.modal = ActiveModal::Properties {
                    path: path.clone(),
                    entry,
                    folder_size: cached,
                    measuring,
                };
                if measuring {
                    self.measure_folder(path);
                }
            }
            Err(e) => self.status_note = e.to_string(),
        }
    }

    fn sort_drives_entries(&mut self, pane: PaneId) {
        let locale = self.config.locale;
        let drives = &self.drives;
        let pstate = self.model.pane_mut(pane);
        let current_path = pstate.cursor_entry().map(|e| e.path.clone());
        let spec = pstate.sort_spec;
        pstate.entries.sort_by(|a, b| {
            let da = drives.iter().find(|d| d.path == a.path);
            let db = drives.iter().find(|d| d.path == b.path);
            let cmp = match spec.field {
                SortField::Extension => {
                    let la = da
                        .map(|d| drive_kind_label(locale, d.kind))
                        .unwrap_or(&a.extension);
                    let lb = db
                        .map(|d| drive_kind_label(locale, d.kind))
                        .unwrap_or(&b.extension);
                    la.to_lowercase()
                        .cmp(&lb.to_lowercase())
                        .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                }
                SortField::Size => {
                    let fa = da.and_then(|d| d.free_bytes).unwrap_or(0);
                    let fb = db.and_then(|d| d.free_bytes).unwrap_or(0);
                    fa.cmp(&fb)
                        .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                }
                SortField::Modified => {
                    let ta = da.and_then(|d| d.total_bytes).unwrap_or(0);
                    let tb = db.and_then(|d| d.total_bytes).unwrap_or(0);
                    ta.cmp(&tb)
                        .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                }
                _ => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
            };
            if spec.direction == SortDirection::Desc {
                cmp.reverse()
            } else {
                cmp
            }
        });
        pstate.selection_anchor = None;
        pstate.rebuild_visible_indices();
        if let Some(target_path) = current_path {
            if let Some(pos) = pstate
                .visible_indices
                .iter()
                .position(|&idx| pstate.entries[idx].path == target_path)
            {
                pstate.cursor_index = pos;
                return;
            }
        }
        if pstate.visible_indices.is_empty() {
            pstate.cursor_index = 0;
        } else {
            pstate.cursor_index = pstate.cursor_index.min(pstate.visible_indices.len() - 1);
        }
    }

    pub(crate) fn sort_by(&mut self, pane: PaneId, field: SortField) {
        let mut spec = self.model.pane(pane).sort_spec;
        spec.direction = if spec.field == field && spec.direction == SortDirection::Asc {
            SortDirection::Desc
        } else {
            SortDirection::Asc
        };
        spec.field = field;
        if matches!(self.model.pane(pane).current_path(), VfsPath::Drives) {
            self.model.pane_mut(pane).sort_spec = spec;
            self.sort_drives_entries(pane);
        } else {
            self.model
                .pane_mut(pane)
                .resort_with_locale(spec, self.config.locale);
        }
    }

    fn render_sidebar(&self, pal: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = self.config.locale;
        let ui_fs = self.config.ui_font_size;
        let drives = self.drives.clone();
        let hotlist = self.hotlist.items.clone();

        div()
            .id("rc-sidebar")
            .flex()
            .flex_col()
            .w(px(184.0))
            .h_full()
            .p(px(6.0))
            .gap(px(3.0))
            .bg(pal.bg_header)
            .border_r_1()
            .border_color(pal.border)
            .overflow_y_scroll()
            .child(
                div()
                    .text_size(px(ui_fs - 1.0))
                    .text_color(pal.text_muted)
                    .px(px(4.0))
                    .child(t(locale, TextKey::DrivesSection)),
            )
            .children(drives.into_iter().enumerate().map(|(i, d)| {
                let p = d.path.clone();
                div()
                    .id(SharedString::from(format!("sb-drv-{i}")))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .px(px(6.0))
                    .py(px(3.0))
                    .rounded(px(3.0))
                    .hover(|s| s.bg(pal.bg_row_hover))
                    .cursor_pointer()
                    .text_size(px(ui_fs))
                    .text_color(pal.text_primary)
                    .child(
                        Icon::new(IconName::HardDrive)
                            .size(px(ui_fs))
                            .text_color(pal.text_secondary),
                    )
                    .child(SharedString::from(d.label))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _ev, _w, cx| {
                            this.navigate_pane(this.model.active, VfsPath::Local(p.clone()));
                            cx.notify();
                        }),
                    )
            }))
            .child(
                div()
                    .mt(px(8.0))
                    .text_size(px(ui_fs - 1.0))
                    .text_color(pal.text_muted)
                    .px(px(4.0))
                    .child(t(locale, TextKey::HotlistSection)),
            )
            .children(hotlist.into_iter().enumerate().map(|(i, item)| {
                let p = item.path.clone();
                div()
                    .id(SharedString::from(format!("sb-hl-{i}")))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .px(px(6.0))
                    .py(px(3.0))
                    .rounded(px(3.0))
                    .hover(|s| s.bg(pal.bg_row_hover))
                    .cursor_pointer()
                    .text_size(px(ui_fs))
                    .text_color(pal.text_primary)
                    .child(
                        Icon::new(IconName::Folder)
                            .size(px(ui_fs))
                            .text_color(pal.folder_icon),
                    )
                    .child(SharedString::from(item.title))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _ev, _w, cx| {
                            this.navigate_pane(this.model.active, VfsPath::Local(p.clone()));
                            cx.notify();
                        }),
                    )
            }))
    }

    fn render_pane(
        &mut self,
        pane: PaneId,
        pal: Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let is_active = self.model.active == pane;
        let locale = self.config.locale;
        let hit_mode = self.config.hit_test_mode;
        let pane_cols = self.config.columns(pane);
        let name_col_w = pane_cols.name_width();
        let visible_cols: Vec<(ColumnKind, f32)> = pane_cols
            .visible_columns
            .iter()
            .copied()
            .map(|c| (c, pane_cols.column_width(c)))
            .collect();
        let total_cols_w: f32 =
            8.0 + name_col_w + 6.0 + visible_cols.iter().map(|(_, w)| w + 6.0).sum::<f32>() + 8.0;
        let show_ext_col = pane_cols.is_column_visible(ColumnKind::Extension);
        let row_h = self.config.row_height;
        let ui_fs = self.config.ui_font_size;
        let list_fs = self.config.list_font_size;
        let list_font = SharedString::from(self.config.list_font_family.clone());
        let icon_sz = (list_fs + 2.0).min(row_h - 4.0).max(12.0);

        let state = self.model.pane(pane);
        let tabs_snapshot = state.tabs.tabs().to_vec();
        let active_tab_idx = state.tabs.active_index();
        let can_back = state.tabs.can_go_back();
        let can_forward = state.tabs.can_go_forward();
        let cur_vfs = state.current_path().clone();
        let is_drives_view = matches!(cur_vfs, VfsPath::Drives);
        let sort_spec = state.sort_spec;
        let bread_segs = breadcrumb_segments(&cur_vfs);
        let visible_entries: Vec<FileEntry> = state.visible_entries().cloned().collect();
        let cursor_idx = state.cursor_index;
        let selected = state.selected_paths.clone();
        let selected_in_order = state.explicit_selection_in_order();
        let folder_sizes = state.folder_sizes.clone();
        let filter_text = state.quick_filter().to_string();
        let error_text = state.last_error.clone();
        let loading = state.is_loading;
        let scroll_handle = self.scroll_handle(pane).clone();
        let x_scroll = self.pane_ui(pane).x_scroll.clone();
        let drag_hover_snapshot = self.drag_hover.clone();
        let drives_snapshot = self.drives.clone();
        let cut_paths_snapshot = self.cut_paths.clone();
        let tab_width_mode = self.config.tab_width_mode;
        let tab_fixed_width = self.config.tab_fixed_width;
        let tab_multi_row = self.config.tab_multi_row;
        let use_native_icons = self.config.use_native_icons;
        if use_native_icons && !is_drives_view {
            self.queue_native_icons_for_entries(&visible_entries);
        }
        let native_icon_snapshot: HashMap<String, Arc<Image>> = if use_native_icons {
            self.native_icon_cache
                .iter()
                .filter_map(|(k, v)| v.as_ref().map(|img| (k.clone(), img.clone())))
                .collect()
        } else {
            HashMap::new()
        };
        let row_icon_cache = native_icon_snapshot;
        let tab_row_h = (ui_fs + 16.0).max(28.0);

        // Tab bar (TC-style adaptive width + optional multi-row wrapping + drag reorder)
        let mut tabs_wrap = div()
            .id(SharedString::from(format!("tabs-wrap-{pane:?}")))
            .flex()
            .flex_row()
            .flex_1()
            .min_w(px(0.0))
            .when(tab_multi_row, |d| d.flex_wrap())
            .when(!tab_multi_row, |d| d.overflow_x_scroll());

        for (idx, tab) in tabs_snapshot.iter().enumerate() {
            let is_cur = idx == active_tab_idx;
            let tab_id = tab.id;
            let drop_dir = tab.current_path.as_local().map(PathBuf::from);
            let title = localized_tab_title(tab, locale);
            let title_for_drag = title.clone();
            let lock_mode = tab.lock_mode;
            let dot_color = tab_color_hsla(tab.color);
            let tab_hover_mode = drag_hover_snapshot.as_ref().and_then(|h| {
                if h.target == DragHoverTarget::Tab(pane, tab_id) {
                    Some(h.mode)
                } else {
                    None
                }
            });
            let (tab_border, tab_hover_bg) = match tab_hover_mode {
                Some(m) => drop_mode_border_bg(m, pal),
                None => (rgba(0x00000000).into(), pal.bg_tab_inactive),
            };
            let tab_is_menu_hover = tab_hover_mode == Some(DragVisualMode::Menu);
            let drop_dir_can = drop_dir.clone();
            let drop_dir_over = drop_dir.clone();
            let drop_dir_move = drop_dir.clone();
            let drop_dir_ext = drop_dir.clone();

            let mut item = div()
                .id(SharedString::from(format!("tab-{pane:?}-{}", tab_id.0)))
                .relative()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .px(px(8.0))
                .h(px(tab_row_h))
                .overflow_hidden()
                .map(|d| match tab_width_mode {
                    TabWidthMode::AutoFill => {
                        d.flex_1()
                            .min_w(px(if tab_multi_row { 96.0 } else { 52.0 }))
                    }
                    TabWidthMode::Fixed => d.w(px(tab_fixed_width)).flex_shrink_0(),
                    TabWidthMode::Compact => d.flex_shrink_0().max_w(px(220.0)),
                })
                .bg(if tab_hover_mode.is_some() {
                    tab_hover_bg
                } else if is_cur && is_active {
                    pal.bg_tab_active
                } else if is_cur {
                    pal.bg_tab_active_inactive_pane
                } else {
                    pal.bg_tab_inactive
                })
                .when(tab_hover_mode.is_some(), |d| {
                    d.border_2().border_color(tab_border)
                })
                .when(tab_hover_mode.is_none(), |d| {
                    d.border_r_1()
                        .border_color(pal.border)
                        .when(tab_multi_row && !is_cur, |d| {
                            d.border_b_1().border_color(pal.border)
                        })
                })
                .text_size(px(ui_fs))
                .text_color(if tab_is_menu_hover {
                    pal.text_on_selected
                } else if is_cur && is_active {
                    pal.text_tab_active
                } else if is_cur {
                    pal.text_tab_active_inactive_pane
                } else {
                    pal.text_tab_inactive
                })
                .cursor_pointer()
                .when(is_cur && is_active, |d| {
                    d.child(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .right_0()
                            .h(px(2.5))
                            .bg(pal.accent),
                    )
                })
                .when(is_cur && !is_active, |d| {
                    d.child(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .right_0()
                            .h(px(1.5))
                            .bg(pal.border_tab_active_inactive_pane),
                    )
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _ev, _w, cx| {
                        this.dismiss_context_menu();
                        this.pending_item_click = None;
                        if this.model.active != pane {
                            this.pending_sync_filter = true;
                        }
                        this.model.set_active(pane);
                        if this.model.pane_mut(pane).tabs.click_tab_header(idx) {
                            let state = this.model.pane_mut(pane);
                            state.selected_paths.clear();
                            state.selection_anchor = None;
                            state.pending_cursor_name = None;
                            this.pending_sync_filter = true;
                            this.reload_pane(pane);
                            this.sync_watched_dirs();
                            this.persist_state();
                        }
                        cx.notify();
                    }),
                )
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(move |this, _ev, _w, cx| {
                        this.request_close_tab(pane, idx);
                        cx.notify();
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, ev: &gpui::MouseDownEvent, _w, cx| {
                        if this.has_conflict_modal() {
                            cx.stop_propagation();
                            return;
                        }
                        if this.model.active != pane {
                            this.pending_sync_filter = true;
                        }
                        this.model.set_active(pane);
                        this.modal = ActiveModal::ContextMenu {
                            pane,
                            kind: ContextMenuKind::Tab { tab_index: idx },
                            position: ev.position,
                        };
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
                .on_drag(
                    TabDragPayload {
                        pane,
                        tab_id,
                        from_index: idx,
                        title: title_for_drag,
                    },
                    |p, _pos, _w, cx| cx.new(|_| p.clone()),
                )
                .can_drop(move |any, _w, _cx| {
                    if let Some(tp) = any.downcast_ref::<TabDragPayload>() {
                        return tp.pane != pane || tp.from_index != idx;
                    }
                    if let Some(dst_check) = &drop_dir_can {
                        if let Some(fp) = any.downcast_ref::<FileDragPayload>() {
                            return is_valid_folder_drop(fp, dst_check);
                        }
                        if let Some(ep) = any.downcast_ref::<ExternalPaths>() {
                            return is_valid_paths_drop(ep.paths(), dst_check);
                        }
                    }
                    false
                })
                .drag_over::<TabDragPayload>(move |style, payload, window, _cx| {
                    if payload.pane == pane && payload.from_index != idx {
                        style.border_l_2().border_color(pal.accent)
                    } else if payload.pane != pane {
                        let mods = window.modifiers();
                        let col = if mods.control || mods.platform {
                            pal.drop_copy_border
                        } else if mods.shift {
                            pal.drop_move_border
                        } else {
                            pal.accent
                        };
                        style.border_2().border_color(col)
                    } else {
                        style
                    }
                })
                .when_some(drop_dir_over, |d, dst_over| {
                    d.drag_over::<FileDragPayload>(move |style, payload, window, _cx| {
                        let button = if payload.button == MouseButton::Right {
                            DragButton::Right
                        } else {
                            DragButton::Left
                        };
                        let intent = resolve_drop_intent(
                            payload.source_pane,
                            pane,
                            dst_over.clone(),
                            &DropTargetKind::TabHeader(tab_id),
                            button,
                            drag_modifiers_from(window.modifiers()),
                        );
                        apply_drop_highlight(style, &intent, pal)
                    })
                    .drag_over::<ExternalPaths>(
                        move |style, _paths, _w, _cx| {
                            style
                                .border_2()
                                .border_color(pal.drop_copy_border)
                                .bg(pal.drop_copy_bg)
                                .rounded(px(4.0))
                        },
                    )
                })
                .when_some(drop_dir_move, |d, dst_move| {
                    d.on_drag_move::<FileDragPayload>(cx.listener(
                        move |this, ev: &gpui::DragMoveEvent<FileDragPayload>, _w, cx| {
                            if ev.bounds.contains(&ev.event.position) {
                                let payload = ev.drag(cx);
                                if is_valid_folder_drop(payload, &dst_move) {
                                    this.set_drag_hover_candidate(
                                        payload,
                                        DragHoverTarget::Tab(pane, tab_id),
                                        pane,
                                        dst_move.clone(),
                                        DropTargetKind::TabHeader(tab_id),
                                        ev.event.modifiers,
                                    );
                                }
                            }
                        },
                    ))
                })
                .on_drop(
                    cx.listener(move |this, payload: &TabDragPayload, window, cx| {
                        if payload.pane == pane {
                            // Drop indicator sits on the LEFT edge of `idx`; adjust target when dragging right.
                            let target = if payload.from_index < idx {
                                idx.saturating_sub(1)
                            } else {
                                idx
                            };
                            if target != payload.from_index
                                && this
                                    .model
                                    .pane_mut(pane)
                                    .tabs
                                    .move_tab(payload.from_index, target)
                            {
                                this.persist_state();
                                cx.notify();
                            }
                        } else {
                            this.handle_cross_pane_tab_drop(
                                payload.pane,
                                payload.from_index,
                                pane,
                                idx,
                                window.mouse_position(),
                                window.modifiers(),
                            );
                            cx.notify();
                        }
                    }),
                )
                .on_drop(
                    cx.listener(move |this, payload: &FileDragPayload, window, cx| {
                        if let Some(dir) = drop_dir.clone() {
                            this.handle_drop(
                                payload,
                                pane,
                                dir,
                                DropTargetKind::TabHeader(tab_id),
                                window.modifiers(),
                            );
                            cx.notify();
                        }
                    }),
                )
                .when_some(drop_dir_ext, |d, dir_ext| {
                    d.on_drop(cx.listener(move |this, ext: &ExternalPaths, _w, cx| {
                        this.handle_external_drop(ext.paths(), dir_ext.clone());
                        cx.notify();
                    }))
                });

            if let Some(c) = dot_color {
                item = item.child(
                    div()
                        .flex_shrink_0()
                        .w(px(6.0))
                        .h(px(6.0))
                        .rounded_full()
                        .bg(c),
                );
            }
            if lock_mode == TabLockMode::Locked {
                item = item.child(
                    Icon::new(IconName::Lock)
                        .flex_shrink_0()
                        .size(px((ui_fs).max(11.0)))
                        .text_color(pal.warning),
                );
            } else if lock_mode == TabLockMode::LockedAllowDirChange {
                item = item.child(
                    Icon::new(IconName::LockOpen)
                        .flex_shrink_0()
                        .size(px((ui_fs).max(11.0)))
                        .text_color(pal.accent),
                );
            }
            item = item.child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(SharedString::from(title)),
            );
            if !lock_mode.is_locked() && tabs_snapshot.len() > 1 {
                item = item.child(
                    div()
                        .id(SharedString::from(format!("tab-x-{pane:?}-{}", tab_id.0)))
                        .flex_shrink_0()
                        .ml(px(2.0))
                        .p(px(1.0))
                        .rounded(px(3.0))
                        .hover(|s| s.bg(pal.bg_button_hover))
                        .cursor_pointer()
                        .child(
                            Icon::new(IconName::X)
                                .size(px((ui_fs - 1.5).max(10.0)))
                                .text_color(pal.text_muted),
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _ev, _w, cx| {
                                cx.stop_propagation();
                                this.dismiss_context_menu();
                                this.request_close_tab(pane, idx);
                                cx.notify();
                            }),
                        ),
                );
            }
            tabs_wrap = tabs_wrap.child(item);
        }

        let append_tab_idx = tabs_snapshot.len();
        let tab_bar = div()
            .id(SharedString::from(format!("tab-bar-{pane:?}")))
            .flex()
            .flex_row()
            .items_stretch()
            .w_full()
            .min_h(px(tab_row_h))
            .bg(pal.bg_tab_inactive)
            .border_b_1()
            .border_color(pal.border)
            .can_drop(move |any, _w, _cx| {
                any.downcast_ref::<TabDragPayload>().is_some_and(|tp| {
                    tp.pane != pane || (append_tab_idx >= 2 && tp.from_index != append_tab_idx - 1)
                })
            })
            .drag_over::<TabDragPayload>(move |style, payload, window, _cx| {
                if payload.pane != pane {
                    let mods = window.modifiers();
                    let col = if mods.control || mods.platform {
                        pal.drop_copy_border
                    } else if mods.shift {
                        pal.drop_move_border
                    } else {
                        pal.accent
                    };
                    style.border_2().border_color(col)
                } else if append_tab_idx >= 2 && payload.from_index != append_tab_idx - 1 {
                    style.border_r_2().border_color(pal.accent)
                } else {
                    style
                }
            })
            .on_drop(
                cx.listener(move |this, payload: &TabDragPayload, window, cx| {
                    if payload.pane != pane {
                        this.handle_cross_pane_tab_drop(
                            payload.pane,
                            payload.from_index,
                            pane,
                            append_tab_idx,
                            window.mouse_position(),
                            window.modifiers(),
                        );
                        cx.notify();
                    } else {
                        let tabs_len = this.model.pane(pane).tabs.tabs().len();
                        if tabs_len >= 2 {
                            let target = tabs_len - 1;
                            if target != payload.from_index
                                && this
                                    .model
                                    .pane_mut(pane)
                                    .tabs
                                    .move_tab(payload.from_index, target)
                            {
                                this.persist_state();
                                cx.notify();
                            }
                        }
                    }
                }),
            )
            .child(tabs_wrap)
            .child(
                div()
                    .id(SharedString::from(format!("new-tab-{pane:?}")))
                    .w(px(28.0))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .border_l_1()
                    .border_color(pal.border)
                    .hover(|s| s.bg(pal.bg_button_hover))
                    .text_color(pal.text_secondary)
                    .cursor_pointer()
                    .child("+")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _ev, _w, cx| {
                            this.dismiss_context_menu();
                            this.pending_item_click = None;
                            let cur = this.model.pane(pane).current_path().clone();
                            let state = this.model.pane_mut(pane);
                            state.tabs.open_tab(cur, true);
                            state.selected_paths.clear();
                            state.selection_anchor = None;
                            state.pending_cursor_name = None;
                            this.model.set_active(pane);
                            this.pending_sync_filter = true;
                            this.reload_pane(pane);
                            this.persist_state();
                            cx.notify();
                        }),
                    ),
            );

        let visible_pane_count = self.model.visible_panes().len();
        let is_target_pane =
            !is_active && visible_pane_count >= 3 && self.model.target_pane() == Some(pane);
        let is_maximized_pane = self.model.maximized == Some(pane);
        // Breadcrumb bar
        let nav_icon_sz = (ui_fs).max(12.0);
        let mut bread = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(2.0))
            .w_full()
            .h(px((ui_fs + 14.0).max(26.0)))
            .px(px(6.0))
            .bg(if is_active {
                pal.bg_header_active
            } else {
                pal.bg_header
            })
            .border_b_1()
            .border_color(pal.border)
            .overflow_hidden()
            .when(visible_pane_count >= 3, |d| {
                let badge_label = if is_target_pane {
                    format!("#{} →", pane.display_number())
                } else {
                    format!("#{}", pane.display_number())
                };
                d.child(
                    div()
                        .id(SharedString::from(format!("pane-badge-{}", pane.0)))
                        .flex_shrink_0()
                        .px(px(5.0))
                        .py(px(1.0))
                        .mr(px(2.0))
                        .rounded(px(3.0))
                        .border_1()
                        .border_color(if is_active || is_target_pane {
                            pal.accent
                        } else {
                            pal.border
                        })
                        .bg(if is_active {
                            pal.accent
                        } else if is_target_pane {
                            pal.bg_button_active
                        } else {
                            pal.bg_button
                        })
                        .text_size(px((ui_fs - 2.0).max(9.5)))
                        .text_color(if is_active {
                            pal.bg_window
                        } else if is_target_pane {
                            pal.accent
                        } else {
                            pal.text_secondary
                        })
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _ev, _w, cx| {
                                if this.focus_pane(pane) && this.model.maximized.is_some() {
                                    this.persist_state();
                                }
                                cx.notify();
                            }),
                        )
                        .child(SharedString::from(badge_label)),
                )
            })
            .when(is_maximized_pane, |d| {
                d.child(
                    div()
                        .id(SharedString::from(format!("pane-restore-{}", pane.0)))
                        .flex_shrink_0()
                        .px(px(6.0))
                        .py(px(1.0))
                        .mr(px(3.0))
                        .rounded(px(3.0))
                        .bg(pal.bg_button_active)
                        .border_1()
                        .border_color(pal.accent)
                        .text_size(px((ui_fs - 2.0).max(9.5)))
                        .text_color(pal.accent)
                        .cursor_pointer()
                        .hover(|s| s.bg(pal.bg_button_hover))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _ev, _w, cx| {
                                this.model.set_maximized(None);
                                this.persist_state();
                                cx.stop_propagation();
                                cx.notify();
                            }),
                        )
                        .child(t(locale, TextKey::LayoutRestoreSplit)),
                )
            })
            .child(
                div()
                    .id(SharedString::from(format!("nav-back-{pane:?}")))
                    .p(px(3.0))
                    .rounded(px(3.0))
                    .when(can_back, |d| {
                        d.hover(|s| s.bg(pal.bg_button_hover)).cursor_pointer()
                    })
                    .child(
                        Icon::new(IconName::ArrowLeft)
                            .size(px(nav_icon_sz))
                            .text_color(if can_back {
                                pal.text_primary
                            } else {
                                pal.text_muted
                            }),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _ev, _w, cx| {
                            if can_back {
                                this.go_back(pane);
                                cx.notify();
                            }
                        }),
                    ),
            )
            .child(
                div()
                    .id(SharedString::from(format!("nav-fwd-{pane:?}")))
                    .p(px(3.0))
                    .rounded(px(3.0))
                    .when(can_forward, |d| {
                        d.hover(|s| s.bg(pal.bg_button_hover)).cursor_pointer()
                    })
                    .child(
                        Icon::new(IconName::ArrowRight)
                            .size(px(nav_icon_sz))
                            .text_color(if can_forward {
                                pal.text_primary
                            } else {
                                pal.text_muted
                            }),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _ev, _w, cx| {
                            if can_forward {
                                this.go_forward(pane);
                                cx.notify();
                            }
                        }),
                    ),
            )
            .child(
                div()
                    .id(SharedString::from(format!("nav-up-{pane:?}")))
                    .p(px(3.0))
                    .mr(px(2.0))
                    .rounded(px(3.0))
                    .when(!is_drives_view, |d| {
                        d.hover(|s| s.bg(pal.bg_button_hover)).cursor_pointer()
                    })
                    .child(
                        Icon::new(IconName::ArrowUp)
                            .size(px(nav_icon_sz))
                            .text_color(if !is_drives_view {
                                pal.text_primary
                            } else {
                                pal.text_muted
                            }),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _ev, _w, cx| {
                            if !is_drives_view {
                                this.navigate_up(pane);
                                cx.notify();
                            }
                        }),
                    ),
            )
            .child(
                div()
                    .id(SharedString::from(format!("bc-root-{pane:?}")))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .px(px(4.0))
                    .rounded(px(3.0))
                    .text_size(px(ui_fs))
                    .text_color(if is_drives_view {
                        pal.accent
                    } else {
                        pal.text_primary
                    })
                    .hover(|s| s.bg(pal.bg_button_hover))
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _ev, _w, cx| {
                            this.navigate_pane(pane, VfsPath::Drives);
                            cx.notify();
                        }),
                    )
                    .child(
                        Icon::new(IconName::HardDrive)
                            .size(px((ui_fs).max(11.0)))
                            .text_color(if is_drives_view {
                                pal.accent
                            } else {
                                pal.text_secondary
                            }),
                    )
                    .child(t(locale, TextKey::ThisPc)),
            );

        let (bc_ellipsis_jump, collapsed_segs) = collapse_breadcrumb_segments(&bread_segs, 4);
        for (i, (label, seg_path)) in collapsed_segs.into_iter().enumerate() {
            if i == 1 {
                if let Some(jump_path) = bc_ellipsis_jump.clone() {
                    bread = bread
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(ui_fs - 1.0))
                                .text_color(pal.text_muted)
                                .child(">"),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("bc-ell-{pane:?}")))
                                .flex_shrink_0()
                                .px(px(4.0))
                                .rounded(px(3.0))
                                .text_size(px(ui_fs))
                                .text_color(pal.text_secondary)
                                .hover(|s| s.bg(pal.bg_button_hover))
                                .cursor_pointer()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _ev, _w, cx| {
                                        this.navigate_pane(pane, VfsPath::Local(jump_path.clone()));
                                        cx.notify();
                                    }),
                                )
                                .child("…"),
                        );
                }
            }
            let nav_path = seg_path.clone();
            let drop_path = seg_path.clone();
            let drop_ext = seg_path.clone();
            let drop_can = seg_path.clone();
            let drop_over = seg_path.clone();
            let drop_move = seg_path.clone();
            let has_path = !seg_path.as_os_str().is_empty();
            let bc_hover_mode = drag_hover_snapshot.as_ref().and_then(|h| {
                if h.target == DragHoverTarget::Breadcrumb(pane, seg_path.clone()) {
                    Some(h.mode)
                } else {
                    None
                }
            });
            let (bc_border, bc_hover_bg) = match bc_hover_mode {
                Some(m) => drop_mode_border_bg(m, pal),
                None => (rgba(0x00000000).into(), rgba(0x00000000).into()),
            };
            let bc_is_menu_hover = bc_hover_mode == Some(DragVisualMode::Menu);
            bread = bread.child(
                div()
                    .flex_shrink_0()
                    .text_size(px(ui_fs - 1.0))
                    .text_color(pal.text_muted)
                    .child(">"),
            );
            bread = bread.child(
                div()
                    .id(SharedString::from(format!("bc-{pane:?}-{i}")))
                    .flex_shrink_0()
                    .max_w(px(150.0))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .px(px(4.0))
                    .rounded(px(3.0))
                    .border_2()
                    .border_color(bc_border)
                    .when(bc_hover_mode.is_some(), |d| d.bg(bc_hover_bg))
                    .text_size(px(ui_fs))
                    .text_color(if bc_is_menu_hover {
                        pal.text_on_selected
                    } else {
                        pal.text_primary
                    })
                    .hover(|s| s.bg(pal.bg_button_hover))
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _ev, _w, cx| {
                            if !nav_path.as_os_str().is_empty() {
                                this.navigate_pane(pane, VfsPath::Local(nav_path.clone()));
                                cx.notify();
                            }
                        }),
                    )
                    .when(has_path, |d| {
                        d.can_drop(move |any, _w, _cx| {
                            if let Some(p) = any.downcast_ref::<FileDragPayload>() {
                                return is_valid_folder_drop(p, &drop_can);
                            }
                            if let Some(ep) = any.downcast_ref::<ExternalPaths>() {
                                return is_valid_paths_drop(ep.paths(), &drop_can);
                            }
                            false
                        })
                        .drag_over::<FileDragPayload>(move |style, payload, window, _cx| {
                            let button = if payload.button == MouseButton::Right {
                                DragButton::Right
                            } else {
                                DragButton::Left
                            };
                            let intent = resolve_drop_intent(
                                payload.source_pane,
                                pane,
                                drop_over.clone(),
                                &DropTargetKind::Breadcrumb(drop_over.clone()),
                                button,
                                drag_modifiers_from(window.modifiers()),
                            );
                            apply_drop_highlight(style, &intent, pal)
                        })
                        .drag_over::<ExternalPaths>(move |style, _paths, _w, _cx| {
                            style
                                .border_2()
                                .border_color(pal.drop_copy_border)
                                .bg(pal.drop_copy_bg)
                                .rounded(px(4.0))
                        })
                        .on_drag_move::<FileDragPayload>(cx.listener(
                            move |this, ev: &gpui::DragMoveEvent<FileDragPayload>, _w, cx| {
                                if ev.bounds.contains(&ev.event.position) {
                                    let payload = ev.drag(cx);
                                    if is_valid_folder_drop(payload, &drop_move) {
                                        this.set_drag_hover_candidate(
                                            payload,
                                            DragHoverTarget::Breadcrumb(pane, drop_move.clone()),
                                            pane,
                                            drop_move.clone(),
                                            DropTargetKind::Breadcrumb(drop_move.clone()),
                                            ev.event.modifiers,
                                        );
                                    }
                                }
                            },
                        ))
                    })
                    .on_drop(
                        cx.listener(move |this, payload: &FileDragPayload, window, cx| {
                            if !drop_path.as_os_str().is_empty() {
                                this.handle_drop(
                                    payload,
                                    pane,
                                    drop_path.clone(),
                                    DropTargetKind::Breadcrumb(drop_path.clone()),
                                    window.modifiers(),
                                );
                                cx.notify();
                            }
                        }),
                    )
                    .on_drop(cx.listener(move |this, ext: &ExternalPaths, _w, cx| {
                        if !drop_ext.as_os_str().is_empty() {
                            this.handle_external_drop(ext.paths(), drop_ext.clone());
                            cx.notify();
                        }
                    }))
                    .child(SharedString::from(label)),
            );
        }

        let pane_drop_mode = drag_hover_snapshot.as_ref().and_then(|h| {
            if h.target == DragHoverTarget::Pane(pane) {
                Some(h.mode)
            } else {
                None
            }
        });
        let copy_path_opt = cur_vfs.as_local().map(PathBuf::from);

        bread = bread
            .child(
                div()
                    .id(SharedString::from(format!("bc-edit-{pane:?}")))
                    .flex_1()
                    .min_w(px(16.0))
                    .h_full()
                    .cursor_text()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _ev, window, cx| {
                            this.open_address_bar(pane, window, cx);
                            cx.notify();
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, ev: &gpui::MouseDownEvent, _w, cx| {
                            if this.has_conflict_modal() {
                                cx.stop_propagation();
                                return;
                            }
                            if !matches!(this.model.pane(pane).current_path(), VfsPath::Drives) {
                                this.focus_pane(pane);
                                this.modal = ActiveModal::ContextMenu {
                                    pane,
                                    kind: ContextMenuKind::BlankArea,
                                    position: ev.position,
                                };
                                cx.stop_propagation();
                                cx.notify();
                            }
                        }),
                    ),
            )
            .when_some(pane_drop_mode, |d, m| {
                d.child(drop_action_badge(m, locale, ui_fs, pal))
            })
            .when_some(copy_path_opt, |d, cp| {
                d.child(
                    div()
                        .id(SharedString::from(format!("bc-copy-{pane:?}")))
                        .flex_shrink_0()
                        .p(px(3.0))
                        .ml(px(2.0))
                        .rounded(px(3.0))
                        .hover(|s| s.bg(pal.bg_button_hover))
                        .cursor_pointer()
                        .child(
                            Icon::new(IconName::Clipboard)
                                .size(px((ui_fs).max(11.0)))
                                .text_color(pal.text_secondary),
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _ev, _w, cx| {
                                cx.stop_propagation();
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    cp.to_string_lossy().into_owned(),
                                ));
                                this.status_note = t(locale, TextKey::StatusPathCopied).into();
                                cx.notify();
                            }),
                        ),
                )
            });

        // Sortable column headers
        let col_label = |base: &'static str, field: SortField| -> SharedString {
            if sort_spec.field == field {
                let arrow = if sort_spec.direction == SortDirection::Asc {
                    " ↑"
                } else {
                    " ↓"
                };
                SharedString::from(format!("{base}{arrow}"))
            } else {
                SharedString::from(base)
            }
        };
        let header_h = (list_fs + 11.0).max(24.0);
        let mut header = div()
            .id(SharedString::from(format!("hdr-{pane:?}")))
            .relative()
            .flex()
            .flex_row()
            .items_center()
            .w_full()
            .h(px(header_h))
            .pl(px(8.0))
            .pr(px(8.0))
            .overflow_hidden()
            .font_family(list_font.clone())
            .bg(pal.bg_header)
            .border_b_1()
            .border_color(pal.border)
            .text_size(px((list_fs - 1.5).max(10.0)))
            .text_color(pal.text_secondary)
            .when(!is_drives_view, |d| {
                d.on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, ev: &gpui::MouseDownEvent, _w, cx| {
                        if this.has_conflict_modal() {
                            cx.stop_propagation();
                            return;
                        }
                        this.focus_pane(pane);
                        this.modal = ActiveModal::ContextMenu {
                            pane,
                            kind: ContextMenuKind::ColumnHeader,
                            position: ev.position,
                        };
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
            })
            .child(
                div()
                    .id(SharedString::from(format!("hdr-name-{pane:?}")))
                    .when(is_drives_view, |d| d.flex_1().min_w(px(64.0)))
                    .when(!is_drives_view, |d| d.w(px(name_col_w)).flex_shrink_0())
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .cursor_pointer()
                    .when(sort_spec.field == SortField::Name, |d| {
                        d.text_color(pal.text_primary)
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _ev, _w, cx| {
                            this.dismiss_context_menu();
                            this.sort_by(pane, SortField::Name);
                            cx.notify();
                        }),
                    )
                    .child(col_label(
                        if is_drives_view {
                            t(locale, TextKey::DrivesSection)
                        } else {
                            t(locale, TextKey::ColName)
                        },
                        SortField::Name,
                    )),
            );

        if is_drives_view {
            header = header
                .child(
                    div()
                        .id(SharedString::from(format!("hdr-ext-{pane:?}")))
                        .w(px(90.0))
                        .flex_shrink_0()
                        .cursor_pointer()
                        .when(sort_spec.field == SortField::Extension, |d| {
                            d.text_color(pal.text_primary)
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _ev, _w, cx| {
                                this.dismiss_context_menu();
                                this.sort_by(pane, SortField::Extension);
                                cx.notify();
                            }),
                        )
                        .child(col_label(
                            t(locale, TextKey::ColDriveType),
                            SortField::Extension,
                        )),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("hdr-size-{pane:?}")))
                        .w(px(86.0))
                        .flex_shrink_0()
                        .text_right()
                        .cursor_pointer()
                        .when(sort_spec.field == SortField::Size, |d| {
                            d.text_color(pal.text_primary)
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _ev, _w, cx| {
                                this.dismiss_context_menu();
                                this.sort_by(pane, SortField::Size);
                                cx.notify();
                            }),
                        )
                        .child(col_label(t(locale, TextKey::ColDriveFree), SortField::Size)),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("hdr-mod-{pane:?}")))
                        .w(px(126.0))
                        .flex_shrink_0()
                        .pl(px(8.0))
                        .cursor_pointer()
                        .when(sort_spec.field == SortField::Modified, |d| {
                            d.text_color(pal.text_primary)
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _ev, _w, cx| {
                                this.dismiss_context_menu();
                                this.sort_by(pane, SortField::Modified);
                                cx.notify();
                            }),
                        )
                        .child(col_label(
                            t(locale, TextKey::ColDriveTotal),
                            SortField::Modified,
                        )),
                );
        } else {
            let drag_col_state = self
                .dragging_column
                .filter(|(dp, _, _, active, _)| *dp == pane && *active);
            let drag_from_idx = drag_col_state
                .and_then(|(_, dc, _, _, _)| visible_cols.iter().position(|(c, _)| *c == dc));
            let drag_insert_slot = drag_col_state.and_then(|(_, _, _, _, slot)| slot);
            let is_name_rsz = self
                .resizing_column
                .is_some_and(|(rp, rc, _, _)| rp == pane && rc.is_none());
            let show_insert_at_zero =
                drag_insert_slot == Some(0) && drag_from_idx.is_some_and(|fi| fi != 0);

            // Name column right resize divider (left-anchored: resizes ONLY Name).
            header = header.child(
                div()
                    .id(SharedString::from(format!("hdr-rsz-{pane:?}-name")))
                    .w(px(6.0))
                    .h_full()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_col_resize()
                    .when(is_name_rsz, |d| d.bg(pal.accent))
                    .hover(|s| s.bg(pal.accent))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &gpui::MouseDownEvent, _w, cx| {
                            this.dismiss_context_menu();
                            if ev.click_count >= 2 {
                                this.config
                                    .columns_mut(pane)
                                    .set_name_width(rc_core::DEFAULT_NAME_COLUMN_WIDTH);
                                this.resizing_column = None;
                                this.persist_state();
                            } else {
                                this.dragging_column = None;
                                this.resizing_column =
                                    Some((pane, None, f32::from(ev.position.x), name_col_w));
                            }
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    )
                    .child(if show_insert_at_zero {
                        div().w(px(2.5)).h_full().bg(pal.accent)
                    } else {
                        div().w(px(1.0)).h(px(12.0)).bg(pal.border)
                    }),
            );

            for (col_idx, &(col, col_w)) in visible_cols.iter().enumerate() {
                let sf = col.sort_field();
                let is_right_align = col == ColumnKind::Size;
                let lbl = col_label(column_title(locale, col), sf);
                let is_active_rsz = self
                    .resizing_column
                    .is_some_and(|(rp, rc, _, _)| rp == pane && rc == Some(col));
                let is_dragged_col = drag_col_state.is_some_and(|(_, dc, _, _, _)| dc == col);
                let show_insert_after = drag_insert_slot == Some(col_idx + 1)
                    && drag_from_idx.is_some_and(|fi| col_idx + 1 != fi && col_idx + 1 != fi + 1);
                header = header
                    .child(
                        div()
                            .id(SharedString::from(format!("hdr-{pane:?}-{col:?}")))
                            .w(px(col_w))
                            .flex_shrink_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .when(is_right_align, |d| d.text_right().pr(px(4.0)))
                            .when(!is_right_align, |d| d.pl(px(4.0)))
                            .when(is_dragged_col, |d| d.opacity(0.5).bg(pal.bg_button_active))
                            .cursor_pointer()
                            .when(sort_spec.field == sf, |d| d.text_color(pal.text_primary))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, ev: &gpui::MouseDownEvent, _w, cx| {
                                    this.dismiss_context_menu();
                                    this.resizing_column = None;
                                    this.dragging_column = Some((
                                        pane,
                                        col,
                                        f32::from(ev.position.x),
                                        false,
                                        Some(col_idx),
                                    ));
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            )
                            .child(lbl),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("hdr-rsz-{pane:?}-{col:?}")))
                            .w(px(6.0))
                            .h_full()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_col_resize()
                            .when(is_active_rsz, |d| d.bg(pal.accent))
                            .hover(|s| s.bg(pal.accent))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, ev: &gpui::MouseDownEvent, _w, cx| {
                                    this.dismiss_context_menu();
                                    if ev.click_count >= 2 {
                                        this.config
                                            .columns_mut(pane)
                                            .set_column_width(col, col.default_width());
                                        this.resizing_column = None;
                                        this.persist_state();
                                    } else {
                                        this.dragging_column = None;
                                        this.resizing_column = Some((
                                            pane,
                                            Some(col),
                                            f32::from(ev.position.x),
                                            col_w,
                                        ));
                                    }
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            )
                            .child(if show_insert_after {
                                div().w(px(2.5)).h_full().bg(pal.accent)
                            } else {
                                div().w(px(1.0)).h(px(12.0)).bg(pal.border)
                            }),
                    );
            }
            header = header.child(div().flex_1().min_w(px(0.0)));
        }

        // Virtualized file list (+1 row for `..` and 2 scrollable trailing blank rows in folder views)
        let has_parent_row = !is_drives_view;
        let trailing_blank_rows = if is_drives_view { 0 } else { 2 };
        let entry_offset = usize::from(has_parent_row);
        let entry_end = entry_offset + visible_entries.len();
        let row_count = entry_end + trailing_blank_rows;
        let parent_drop_dir = cur_vfs
            .as_local()
            .and_then(|p| p.parent().filter(|parent| *parent != p))
            .map(PathBuf::from);
        let list_entries = visible_entries;
        let list_sizes = folder_sizes;
        let pane_drop_dir = cur_vfs.as_local().map(PathBuf::from);
        let pane_drop_dir_move = pane_drop_dir.clone();
        let entity = cx.entity().clone();
        let row_font = list_font;
        let row_hover_snapshot = drag_hover_snapshot;
        let row_drives = drives_snapshot;
        let row_cols = visible_cols;
        let row_compare_map: Option<HashMap<PathBuf, rc_core::CompareStatus>> =
            self.dir_compare.as_ref().and_then(|cmp| {
                if pane == cmp.left_pane {
                    Some(cmp.result.left_statuses.clone())
                } else if pane == cmp.right_pane {
                    Some(cmp.result.right_statuses.clone())
                } else {
                    None
                }
            });
        let row_icon_sz = (list_fs + 2.0).min(row_h - 6.0).max(12.0);
        let _ = icon_sz;

        let list = uniform_list(
            SharedString::from(format!("list-{pane:?}")),
            row_count,
            move |range, _window, _cx| {
                let mut rows = Vec::with_capacity(range.len());
                for r in range {
                    let bg = if r % 2 == 1 {
                        pal.bg_row_alt
                    } else {
                        pal.bg_panel
                    };
                    if has_parent_row && r == 0 {
                        let ent = entity.clone();
                        let ent_up_drop = entity.clone();
                        let ent_up_move = entity.clone();
                        let up_drop_dir = parent_drop_dir.clone();
                        let up_drop_ext = parent_drop_dir.clone();
                        let up_drop_can = parent_drop_dir.clone();
                        let up_drop_over = parent_drop_dir.clone();
                        let up_drop_move = parent_drop_dir.clone();
                        let ent_up_ext = entity.clone();
                        let up_hover_mode = row_hover_snapshot.as_ref().and_then(|h| {
                            if let (Some(pd), DragHoverTarget::ParentDir(hp, hpath)) =
                                (&parent_drop_dir, &h.target)
                            {
                                if *hp == pane && hpath == pd {
                                    return Some(h.mode);
                                }
                            }
                            None
                        });
                        let (up_border, up_hover_bg) = match up_hover_mode {
                            Some(m) => drop_mode_border_bg(m, pal),
                            None => (rgba(0x00000000).into(), bg),
                        };
                        let up_is_menu_hover = up_hover_mode == Some(DragVisualMode::Menu);
                        rows.push(
                            div()
                                .id(SharedString::from(format!("row-up-{pane:?}")))
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .w_full()
                                .h(px(row_h))
                                .px(px(4.0))
                                .rounded(px(4.0))
                                .border_2()
                                .border_color(up_border)
                                .font_family(row_font.clone())
                                .bg(if up_hover_mode.is_some() {
                                    up_hover_bg
                                } else {
                                    bg
                                })
                                .text_size(px(list_fs))
                                .text_color(if up_is_menu_hover {
                                    pal.text_on_selected
                                } else {
                                    pal.text_secondary
                                })
                                .hover(|s| s.bg(pal.bg_row_hover))
                                .cursor_pointer()
                                .on_mouse_down(MouseButton::Left, move |ev, window, cx| {
                                    ent.update(cx, |this, cx| {
                                        this.dismiss_context_menu();
                                        this.pending_item_click = None;
                                        this.marquee = None;
                                        window.focus(&this.focus_handle, cx);
                                        this.item_click_consumed_pos = Some(ev.position);
                                        this.focus_pane(pane);
                                        let now = Instant::now();
                                        let up_marker = PathBuf::from("..");
                                        let is_double = ev.click_count >= 2
                                            || this.last_item_click.as_ref().is_some_and(
                                                |(p, path, t)| {
                                                    *p == pane
                                                        && *path == up_marker
                                                        && now.duration_since(*t)
                                                            <= Duration::from_millis(450)
                                                },
                                            );
                                        if is_double {
                                            this.last_item_click = None;
                                            this.navigate_up(pane);
                                        } else {
                                            this.last_item_click = Some((pane, up_marker, now));
                                        }
                                        cx.notify();
                                    });
                                    cx.stop_propagation();
                                })
                                .when_some(up_drop_can, |d, dst_check| {
                                    d.can_drop(move |any, _w, _cx| {
                                        if let Some(p) = any.downcast_ref::<FileDragPayload>() {
                                            return is_valid_folder_drop(p, &dst_check);
                                        }
                                        if let Some(ep) = any.downcast_ref::<ExternalPaths>() {
                                            return is_valid_paths_drop(ep.paths(), &dst_check);
                                        }
                                        false
                                    })
                                })
                                .when_some(up_drop_over, |d, dst_over| {
                                    d.drag_over::<FileDragPayload>(
                                        move |style, payload, window, _cx| {
                                            let button = if payload.button == MouseButton::Right {
                                                DragButton::Right
                                            } else {
                                                DragButton::Left
                                            };
                                            let intent = resolve_drop_intent(
                                                payload.source_pane,
                                                pane,
                                                dst_over.clone(),
                                                &DropTargetKind::Subfolder(dst_over.clone()),
                                                button,
                                                drag_modifiers_from(window.modifiers()),
                                            );
                                            apply_drop_highlight(style, &intent, pal)
                                        },
                                    )
                                    .drag_over::<ExternalPaths>(move |style, _paths, _w, _cx| {
                                        style
                                            .border_2()
                                            .border_color(pal.drop_copy_border)
                                            .bg(pal.drop_copy_bg)
                                            .rounded(px(4.0))
                                    })
                                })
                                .when_some(up_drop_move, |d, dst_move| {
                                    d.on_drag_move::<FileDragPayload>(
                                        move |ev: &gpui::DragMoveEvent<FileDragPayload>, _w, cx| {
                                            if ev.bounds.contains(&ev.event.position) {
                                                let payload = ev.drag(cx).clone();
                                                if is_valid_folder_drop(&payload, &dst_move) {
                                                    let dst_c = dst_move.clone();
                                                    let mods = ev.event.modifiers;
                                                    ent_up_move.update(cx, |this, _cx| {
                                                        this.set_drag_hover_candidate(
                                                            &payload,
                                                            DragHoverTarget::ParentDir(
                                                                pane,
                                                                dst_c.clone(),
                                                            ),
                                                            pane,
                                                            dst_c.clone(),
                                                            DropTargetKind::Subfolder(dst_c),
                                                            mods,
                                                        );
                                                    });
                                                }
                                            }
                                        },
                                    )
                                })
                                .when_some(up_drop_dir, |d, dst| {
                                    d.on_drop(move |payload: &FileDragPayload, window, cx| {
                                        let dst_c = dst.clone();
                                        let mods = window.modifiers();
                                        ent_up_drop.update(cx, |this, cx| {
                                            this.handle_drop(
                                                payload,
                                                pane,
                                                dst_c.clone(),
                                                DropTargetKind::Subfolder(dst_c),
                                                mods,
                                            );
                                            cx.notify();
                                        });
                                    })
                                })
                                .when_some(up_drop_ext, |d, dst| {
                                    d.on_drop(move |ext: &ExternalPaths, _w, cx| {
                                        let dst_c = dst.clone();
                                        let paths = ext.paths().to_vec();
                                        ent_up_ext.update(cx, |this, cx| {
                                            this.handle_external_drop(&paths, dst_c);
                                            cx.notify();
                                        });
                                    })
                                })
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .justify_between()
                                        .when(is_drives_view, |d| d.flex_1().min_w(px(64.0)))
                                        .when(!is_drives_view, |d| {
                                            d.w(px(name_col_w)).flex_shrink_0()
                                        })
                                        .overflow_hidden()
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .gap(px(6.0))
                                                .child(
                                                    Icon::new(IconName::ArrowUp)
                                                        .size(px(row_icon_sz - 1.0))
                                                        .text_color(pal.text_muted),
                                                )
                                                .child(".."),
                                        )
                                        .when_some(up_hover_mode, |d, m| {
                                            d.child(drop_action_badge(m, locale, list_fs, pal))
                                        }),
                                )
                                .into_any_element(),
                        );
                        continue;
                    }
                    if r >= entry_end {
                        rows.push(
                            div()
                                .id(SharedString::from(format!("row-blank-{pane:?}-{r}")))
                                .w_full()
                                .h(px(row_h))
                                .bg(pal.bg_panel)
                                .into_any_element(),
                        );
                        continue;
                    }
                    let idx = r - entry_offset;
                    let entry = &list_entries[idx];
                    let is_sel = selected.contains(&entry.path);
                    let is_active_sel = is_sel && is_active;
                    let is_inactive_sel = is_sel && !is_active;
                    let is_cur = is_active && idx == cursor_idx;
                    let is_cursor_only = !is_sel && is_cur;
                    let is_cut = cut_paths_snapshot.contains(&entry.path);
                    let row_hover_mode = if entry.is_dir() {
                        row_hover_snapshot.as_ref().and_then(|h| {
                            if h.target == DragHoverTarget::Subfolder(pane, entry.path.clone()) {
                                Some(h.mode)
                            } else {
                                None
                            }
                        })
                    } else {
                        None
                    };
                    let is_hidden_or_sys = !is_drives_view
                        && (entry.is_hidden() || entry.flags.contains(FileFlags::SYSTEM));
                    let cmp_status = row_compare_map
                        .as_ref()
                        .and_then(|m| m.get(&entry.path).copied())
                        .filter(|s| *s != rc_core::CompareStatus::Same);
                    let (cmp_bg, cmp_fg) = match cmp_status {
                        Some(s) => {
                            let (b, f) = crate::tc_features::compare_status_tint(s, pal);
                            (Some(b), Some(f))
                        }
                        None => (None, None),
                    };
                    let (row_border, row_hover_bg) = match row_hover_mode {
                        Some(m) => drop_mode_border_bg(m, pal),
                        None => (rgba(0x00000000).into(), bg),
                    };
                    let row_bg = if row_hover_mode.is_some() {
                        row_hover_bg
                    } else if is_active_sel {
                        pal.bg_row_selected
                    } else if is_inactive_sel {
                        pal.bg_row_selected_inactive
                    } else if is_cursor_only {
                        pal.bg_row_hover
                    } else if let Some(cbg) = cmp_bg {
                        cbg
                    } else {
                        bg
                    };
                    let row_bg_hover = if row_hover_mode.is_some() {
                        row_hover_bg
                    } else if is_active_sel {
                        pal.bg_row_selected_hover
                    } else if is_inactive_sel {
                        pal.bg_row_selected_inactive_hover
                    } else {
                        pal.bg_row_hover
                    };
                    let drive_info = if is_drives_view {
                        row_drives.iter().find(|d| d.path == entry.path)
                    } else {
                        None
                    };
                    let native_icon_img = if !is_drives_view && use_native_icons {
                        let key =
                            native_icon_cache_key(&entry.path, entry.is_dir(), &entry.extension);
                        row_icon_cache.get(&key).cloned()
                    } else {
                        None
                    };
                    let icon_name = if is_drives_view {
                        IconName::HardDrive
                    } else {
                        entry_icon_name(entry)
                    };
                    let row_is_menu_hover = row_hover_mode == Some(DragVisualMode::Menu);
                    let row_uses_on_selected = is_active_sel || row_is_menu_hover;
                    let icon_color = if row_uses_on_selected {
                        if is_drives_view || !entry.is_dir() {
                            pal.text_on_selected
                        } else {
                            pal.folder_icon_on_selected
                        }
                    } else if is_drives_view {
                        pal.accent
                    } else if entry.is_dir() {
                        pal.folder_icon
                    } else {
                        pal.file_icon
                    };
                    let name_text_color = if row_uses_on_selected {
                        pal.text_on_selected
                    } else if let Some(cfg) = cmp_fg {
                        cfg
                    } else if is_hidden_or_sys {
                        pal.text_muted
                    } else {
                        pal.text_primary
                    };
                    let meta_text_color = if row_uses_on_selected {
                        pal.text_on_selected_muted
                    } else {
                        pal.text_secondary
                    };
                    let mod_text_color = if row_uses_on_selected {
                        pal.text_on_selected_muted
                    } else {
                        pal.text_muted
                    };
                    let display_name = if !is_drives_view && show_ext_col && !entry.is_dir() {
                        entry.stem.clone()
                    } else {
                        entry.name.clone()
                    };
                    let ext_str = if is_drives_view {
                        drive_info
                            .map(|d| drive_kind_label(locale, d.kind).to_string())
                            .unwrap_or_else(|| entry.extension.clone())
                    } else {
                        entry.extension.clone()
                    };
                    let size_str = if is_drives_view {
                        drive_info
                            .and_then(|d| d.free_bytes)
                            .map(format_size)
                            .unwrap_or_else(|| "-".into())
                    } else if entry.is_dir() {
                        list_sizes
                            .get(&entry.path)
                            .map(|&s| format_size(s))
                            .unwrap_or_else(|| "<DIR>".into())
                    } else {
                        format_size(entry.size)
                    };
                    let mod_str = if is_drives_view {
                        drive_info
                            .and_then(|d| d.total_bytes)
                            .map(format_size)
                            .unwrap_or_else(|| "-".into())
                    } else {
                        format_modified(entry.modified)
                    };

                    let path_click = entry.path.clone();
                    let path_drag = entry.path.clone();
                    let path_drop = entry.path.clone();
                    let path_drop_ext = entry.path.clone();
                    let path_drop_can = entry.path.clone();
                    let path_drop_over = entry.path.clone();
                    let path_drop_move = entry.path.clone();
                    let path_ctx = entry.path.clone();
                    let is_dir = entry.is_dir();
                    let ent_click = entity.clone();
                    let ent_drop = entity.clone();
                    let ent_drop_ext = entity.clone();
                    let ent_move = entity.clone();
                    let ent_ctx = entity.clone();
                    let ent_row_click = entity.clone();
                    let path_row_click = entry.path.clone();
                    let make_drag_payload = || FileDragPayload {
                        source_pane: pane,
                        paths: if selected.contains(&path_drag) {
                            selected_in_order.clone()
                        } else {
                            vec![path_drag.clone()]
                        },
                        button: MouseButton::Left,
                        locale,
                        feedback: Arc::new(RwLock::new(DragFeedbackState::default())),
                    };
                    let (name_drag, row_drag) = if is_drives_view {
                        (None, None)
                    } else if hit_mode == HitTestMode::FullRow {
                        // Attach once on the full row so dragging even unselected metadata columns works.
                        (None, Some(make_drag_payload()))
                    } else {
                        (Some(make_drag_payload()), None)
                    };

                    let path_ctx_name = entry.path.clone();
                    let ent_ctx_name = entity.clone();
                    let attach_item_drag =
                        |d: gpui::Stateful<gpui::Div>, payload: FileDragPayload| {
                            let d = d.on_drag(payload, |p, _pos, _w, cx| cx.new(|_| p.clone()));
                            // On macOS outbound drags go exclusively through our AppKit
                            // `NSDraggingSession` in `rc-root`'s `on_drag_move` so Trash,
                            // Finder, and external apps never contend with a second session.
                            #[cfg(all(not(windows), not(target_os = "macos")))]
                            let d = d.external_drag_payload(|p: &FileDragPayload, _w, _cx| {
                                let entries = p.paths.iter().map(|path| {
                                    let is_d = std::fs::symlink_metadata(path)
                                        .map(|m| m.is_dir())
                                        .unwrap_or(false);
                                    (path.clone(), is_d)
                                });
                                Some(gpui::ExternalDragPayload::Files(gpui::FileDragPaths::new(
                                    entries,
                                )))
                            });
                            d
                        };

                    let name_zone = div()
                        .id(SharedString::from(format!("nm-{pane:?}-{idx}")))
                        .flex()
                        .flex_row()
                        .items_center()
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .gap(px(6.0))
                        .when(hit_mode == HitTestMode::NameOnly, |d| {
                            d.cursor_pointer()
                                .on_mouse_down(MouseButton::Left, move |ev, window, cx| {
                                    let path_c = path_click.clone();
                                    ent_click.update(cx, |this, cx| {
                                        window.focus(&this.focus_handle, cx);
                                        this.handle_item_left_mouse_down(
                                            pane, idx, path_c, is_dir, ev,
                                        );
                                        cx.notify();
                                    });
                                    cx.stop_propagation();
                                })
                                .on_mouse_down(MouseButton::Right, move |ev, _w, cx| {
                                    if is_drives_view {
                                        return;
                                    }
                                    let p = path_ctx_name.clone();
                                    let shift = ev.modifiers.shift;
                                    let pos = ev.position;
                                    ent_ctx_name.update(cx, |this, cx| {
                                        if this.has_conflict_modal() {
                                            return;
                                        }
                                        if this.model.active != pane {
                                            this.pending_sync_filter = true;
                                        }
                                        this.model.set_active(pane);
                                        let pstate = this.model.pane_mut(pane);
                                        pstate.cursor_index = idx;
                                        if !pstate.selected_paths.contains(&p) {
                                            pstate.selected_paths.clear();
                                            pstate.selected_paths.insert(p.clone());
                                        }
                                        if shift {
                                            #[cfg(windows)]
                                            {
                                                this.open_native_menu_for_selection(pane, Some(p));
                                                return;
                                            }
                                        }
                                        this.modal = ActiveModal::ContextMenu {
                                            pane,
                                            kind: ContextMenuKind::Item { target: p, is_dir },
                                            position: pos,
                                        };
                                        cx.notify();
                                    });
                                    cx.stop_propagation();
                                })
                        })
                        .when_some(name_drag, attach_item_drag)
                        .child(if let Some(nimg) = native_icon_img {
                            img(nimg)
                                .flex_shrink_0()
                                .w(px(row_icon_sz))
                                .h(px(row_icon_sz))
                                .when(is_hidden_or_sys, |d| d.opacity(0.55))
                                .into_any_element()
                        } else {
                            Icon::new(icon_name)
                                .flex_shrink_0()
                                .size(px(row_icon_sz))
                                .text_color(icon_color)
                                .when(is_hidden_or_sys, |d| d.opacity(0.55))
                                .into_any_element()
                        })
                        .when(is_hidden_or_sys, |d| {
                            d.child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px((list_fs - 2.0).max(9.0)))
                                    .text_color(pal.danger)
                                    .child("!"),
                            )
                        })
                        .child(
                            div()
                                .min_w(px(0.0))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(px(list_fs))
                                .text_color(name_text_color)
                                .child(SharedString::from(display_name)),
                        );

                    let trailing_zone = div()
                        .id(SharedString::from(format!("tr-{pane:?}-{idx}")))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_end()
                        .flex_1()
                        .min_w(px(0.0))
                        .when(row_hover_mode.is_some(), |d| d.flex_shrink_0())
                        .h_full()
                        .pr(px(8.0))
                        .when_some(row_hover_mode, |d, m| {
                            d.child(drop_action_badge(m, locale, list_fs, pal))
                        });

                    let name_wrap = div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .when(is_drives_view, |d| d.flex_1().min_w(px(64.0)))
                        .when(!is_drives_view, |d| d.w(px(name_col_w)).flex_shrink_0())
                        .overflow_hidden()
                        .child(name_zone)
                        .child(trailing_zone);

                    let mut row_div = div()
                        .id(SharedString::from(format!("row-{pane:?}-{idx}")))
                        .relative()
                        .flex()
                        .flex_row()
                        .items_center()
                        .w_full()
                        .h(px(row_h))
                        .pl(px(4.0))
                        .pr(px(4.0))
                        .overflow_hidden()
                        .rounded(px(4.0))
                        .border_2()
                        .border_color(row_border)
                        .font_family(row_font.clone())
                        .bg(row_bg)
                        .when(is_cut, |d| d.opacity(0.45))
                        .when(row_hover_mode.is_none(), |d| {
                            d.hover(move |s| s.bg(row_bg_hover))
                        })
                        .when(is_cursor_only, |d| {
                            d.child(
                                div()
                                    .absolute()
                                    .left_0()
                                    .top(px(2.0))
                                    .bottom(px(2.0))
                                    .w(px(2.5))
                                    .rounded_full()
                                    .bg(pal.accent),
                            )
                        })
                        .when(hit_mode == HitTestMode::FullRow, |d| {
                            d.cursor_pointer()
                                .on_mouse_down(MouseButton::Left, move |ev, window, cx| {
                                    let p = path_row_click.clone();
                                    ent_row_click.update(cx, |this, cx| {
                                        window.focus(&this.focus_handle, cx);
                                        this.handle_item_left_mouse_down(pane, idx, p, is_dir, ev);
                                        cx.notify();
                                    });
                                    cx.stop_propagation();
                                })
                                .on_mouse_down(MouseButton::Right, move |ev, _w, cx| {
                                    if is_drives_view {
                                        return;
                                    }
                                    let p = path_ctx.clone();
                                    let shift = ev.modifiers.shift;
                                    let pos = ev.position;
                                    ent_ctx.update(cx, |this, cx| {
                                        if this.has_conflict_modal() {
                                            return;
                                        }
                                        if this.model.active != pane {
                                            this.pending_sync_filter = true;
                                        }
                                        this.model.set_active(pane);
                                        let pstate = this.model.pane_mut(pane);
                                        pstate.cursor_index = idx;
                                        if !pstate.selected_paths.contains(&p) {
                                            pstate.selected_paths.clear();
                                            pstate.selected_paths.insert(p.clone());
                                        }
                                        if shift {
                                            #[cfg(windows)]
                                            {
                                                this.open_native_menu_for_selection(pane, Some(p));
                                                return;
                                            }
                                        }
                                        this.modal = ActiveModal::ContextMenu {
                                            pane,
                                            kind: ContextMenuKind::Item { target: p, is_dir },
                                            position: pos,
                                        };
                                        cx.notify();
                                    });
                                    cx.stop_propagation();
                                })
                        })
                        .when_some(row_drag, attach_item_drag)
                        .when(is_dir, |d| {
                            d.can_drop(move |any, _w, _cx| {
                                if let Some(p) = any.downcast_ref::<FileDragPayload>() {
                                    return is_valid_folder_drop(p, &path_drop_can);
                                }
                                if let Some(ep) = any.downcast_ref::<ExternalPaths>() {
                                    return is_valid_paths_drop(ep.paths(), &path_drop_can);
                                }
                                false
                            })
                            .drag_over::<FileDragPayload>(move |style, payload, window, _cx| {
                                let button = if payload.button == MouseButton::Right {
                                    DragButton::Right
                                } else {
                                    DragButton::Left
                                };
                                let intent = resolve_drop_intent(
                                    payload.source_pane,
                                    pane,
                                    path_drop_over.clone(),
                                    &DropTargetKind::Subfolder(path_drop_over.clone()),
                                    button,
                                    drag_modifiers_from(window.modifiers()),
                                );
                                apply_drop_highlight(style, &intent, pal)
                            })
                            .drag_over::<ExternalPaths>(move |style, _paths, _w, _cx| {
                                style
                                    .border_2()
                                    .border_color(pal.drop_copy_border)
                                    .bg(pal.drop_copy_bg)
                                    .rounded(px(4.0))
                            })
                            .on_drag_move::<FileDragPayload>(
                                move |ev: &gpui::DragMoveEvent<FileDragPayload>, _w, cx| {
                                    if ev.bounds.contains(&ev.event.position) {
                                        let payload = ev.drag(cx).clone();
                                        if is_valid_folder_drop(&payload, &path_drop_move) {
                                            let dst_c = path_drop_move.clone();
                                            let mods = ev.event.modifiers;
                                            ent_move.update(cx, |this, _cx| {
                                                this.set_drag_hover_candidate(
                                                    &payload,
                                                    DragHoverTarget::Subfolder(pane, dst_c.clone()),
                                                    pane,
                                                    dst_c.clone(),
                                                    DropTargetKind::Subfolder(dst_c),
                                                    mods,
                                                );
                                            });
                                        }
                                    }
                                },
                            )
                            .on_drop(move |payload: &FileDragPayload, window, cx| {
                                let dst = path_drop.clone();
                                let mods = window.modifiers();
                                ent_drop.update(cx, |this, cx| {
                                    this.handle_drop(
                                        payload,
                                        pane,
                                        dst.clone(),
                                        DropTargetKind::Subfolder(dst),
                                        mods,
                                    );
                                    cx.notify();
                                });
                            })
                            .on_drop(
                                move |ext: &ExternalPaths, _w, cx| {
                                    let dst = path_drop_ext.clone();
                                    let paths = ext.paths().to_vec();
                                    ent_drop_ext.update(cx, |this, cx| {
                                        this.handle_external_drop(&paths, dst);
                                        cx.notify();
                                    });
                                },
                            )
                        })
                        .child(name_wrap);

                    if is_drives_view {
                        row_div = row_div
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .w(px(90.0))
                                    .text_size(px((list_fs - 1.0).max(10.0)))
                                    .text_color(meta_text_color)
                                    .child(SharedString::from(ext_str)),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .w(px(86.0))
                                    .text_right()
                                    .text_size(px((list_fs - 1.0).max(10.0)))
                                    .text_color(meta_text_color)
                                    .child(SharedString::from(size_str)),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .w(px(126.0))
                                    .pl(px(8.0))
                                    .text_size(px((list_fs - 1.5).max(10.0)))
                                    .text_color(mod_text_color)
                                    .child(SharedString::from(mod_str)),
                            );
                    } else {
                        row_div = row_div.child(div().w(px(6.0)).flex_shrink_0());
                        for &(col, col_w) in &row_cols {
                            let (cell_text, is_right, color) = match col {
                                ColumnKind::Extension => (ext_str.clone(), false, meta_text_color),
                                ColumnKind::Size => (size_str.clone(), true, meta_text_color),
                                ColumnKind::Modified => (mod_str.clone(), false, mod_text_color),
                                ColumnKind::Created => {
                                    (format_modified(entry.created), false, mod_text_color)
                                }
                                ColumnKind::Accessed => {
                                    (format_modified(entry.accessed), false, mod_text_color)
                                }
                                ColumnKind::Type => {
                                    (format_entry_type(entry, locale), false, meta_text_color)
                                }
                                ColumnKind::Attributes => {
                                    (format_entry_attributes(entry), false, mod_text_color)
                                }
                                ColumnKind::ParentPath => (
                                    entry
                                        .path
                                        .parent()
                                        .map(|p| p.to_string_lossy().into_owned())
                                        .unwrap_or_default(),
                                    false,
                                    mod_text_color,
                                ),
                            };
                            let fs = match col {
                                ColumnKind::Modified
                                | ColumnKind::Created
                                | ColumnKind::Accessed
                                | ColumnKind::Attributes
                                | ColumnKind::ParentPath => (list_fs - 1.5).max(10.0),
                                _ => (list_fs - 1.0).max(10.0),
                            };
                            row_div = row_div
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .w(px(col_w))
                                        .when(is_right, |d| d.text_right().pr(px(4.0)))
                                        .when(!is_right, |d| d.pl(px(4.0)))
                                        .text_size(px(fs))
                                        .text_color(color)
                                        .child(SharedString::from(cell_text)),
                                )
                                .child(div().w(px(6.0)).flex_shrink_0());
                        }
                        row_div = row_div.child(div().flex_1().min_w(px(0.0)));
                    }

                    rows.push(row_div.into_any_element());
                }
                rows
            },
        )
        .track_scroll(&scroll_handle)
        .flex_1()
        .w_full()
        .h_full();

        let (pane_drop_border, _) = match pane_drop_mode {
            Some(m) => drop_mode_border_bg(m, pal),
            None => (rgba(0x00000000).into(), rgba(0x00000000).into()),
        };

        let list_area = div()
            .id(SharedString::from(format!("list-area-{pane:?}")))
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .overflow_hidden()
            .border_2()
            .border_color(pane_drop_border)
            .on_drag_move::<FileDragPayload>(cx.listener(
                move |this, ev: &gpui::DragMoveEvent<FileDragPayload>, _w, cx| {
                    if ev.bounds.contains(&ev.event.position) {
                        if let Some(dst) = pane_drop_dir_move.clone() {
                            let payload = ev.drag(cx);
                            if is_valid_folder_drop(payload, &dst) {
                                this.set_drag_hover_candidate(
                                    payload,
                                    DragHoverTarget::Pane(pane),
                                    pane,
                                    dst,
                                    DropTargetKind::EmptyArea,
                                    ev.event.modifiers,
                                );
                            }
                        }
                    }
                },
            ))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &gpui::MouseDownEvent, window, cx| {
                    this.pending_item_click = None;
                    window.focus(&this.focus_handle, cx);
                    if matches!(
                        this.modal,
                        ActiveModal::ContextMenu { .. } | ActiveModal::LayoutPicker { .. }
                    ) {
                        // Dismissing a context menu must not clear selection or start a marquee.
                        this.modal = ActiveModal::None;
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                    if !matches!(this.model.pane(pane).current_path(), VfsPath::Drives) {
                        let origin_content_y = this
                            .pane_list_bounds
                            .read()
                            .ok()
                            .and_then(|g| g.get(&pane).copied())
                            .map(|b| {
                                let scroll_y = (-f32::from(
                                    this.scroll_handle(pane).0.borrow().base_handle.offset().y,
                                ))
                                .max(0.0);
                                f32::from(ev.position.y) - f32::from(b.top()) + scroll_y
                            })
                            .unwrap_or(0.0);
                        let is_ctrl = ev.modifiers.control || ev.modifiers.platform;
                        let is_shift = ev.modifiers.shift;
                        this.marquee = Some(MarqueeState {
                            pane,
                            origin: ev.position,
                            origin_content_y,
                            current: ev.position,
                            active: false,
                            additive: is_ctrl || is_shift,
                            toggle: is_ctrl && !is_shift,
                            base_selection: this.model.pane(pane).selected_paths.clone(),
                        });
                    } else {
                        this.marquee = None;
                    }
                    this.handle_empty_space_mouse_down(
                        pane,
                        ev.position,
                        ev.click_count,
                        ev.modifiers,
                    );
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, ev: &gpui::MouseDownEvent, _w, cx| {
                    if this.has_conflict_modal() {
                        cx.stop_propagation();
                        return;
                    }
                    if !matches!(this.model.pane(pane).current_path(), VfsPath::Drives) {
                        this.focus_pane(pane);
                        if ev.modifiers.shift {
                            #[cfg(windows)]
                            {
                                this.open_native_menu_for_bg(pane, true);
                                cx.stop_propagation();
                                return;
                            }
                        }
                        this.modal = ActiveModal::ContextMenu {
                            pane,
                            kind: ContextMenuKind::BlankArea,
                            position: ev.position,
                        };
                        cx.stop_propagation();
                        cx.notify();
                    }
                }),
            )
            .child(list);

        let bounds_store = self.pane_list_bounds.clone();
        let bounds_probe = canvas(
            move |bounds, _w, _cx| {
                if let Ok(mut g) = bounds_store.write() {
                    g.insert(pane, bounds);
                }
            },
            |_bounds, _state, _w, _cx| {},
        )
        .absolute()
        .inset_0();

        let marquee_overlay = self.marquee.as_ref().and_then(|m| {
            if m.pane != pane || !m.active {
                return None;
            }
            let b = self
                .pane_list_bounds
                .read()
                .ok()
                .and_then(|g| g.get(&pane).copied())?;
            let x0 = f32::from(m.origin.x).min(f32::from(m.current.x));
            let y0 = f32::from(m.origin.y).min(f32::from(m.current.y));
            let x1 = f32::from(m.origin.x).max(f32::from(m.current.x));
            let y1 = f32::from(m.origin.y).max(f32::from(m.current.y));
            let rel_x = (x0 - f32::from(b.left())).max(0.0);
            let rel_y = (y0 - f32::from(b.top())).max(0.0);
            let w = (x1.min(f32::from(b.right())) - (f32::from(b.left()) + rel_x)).max(1.0);
            let h = (y1.min(f32::from(b.bottom())) - (f32::from(b.top()) + rel_y)).max(1.0);
            let mut fill = pal.accent;
            fill.a = 0.16;
            Some(
                div()
                    .absolute()
                    .left(px(rel_x))
                    .top(px(rel_y))
                    .w(px(w))
                    .h(px(h))
                    .bg(fill)
                    .border_1()
                    .border_color(pal.accent),
            )
        });

        let inner_list_wrap = div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .overflow_hidden()
            .child(list_area)
            .child(bounds_probe)
            .when_some(marquee_overlay, |d, m| d.child(m));

        // Share one horizontal scroll container between header and rows so they stay
        // pixel-aligned while scrolling; place the vertical scrollbar in a dedicated
        // right-side gutter with `viewport_from_layout()` so wide columns never push
        // it off-screen or let it steal/overlap row width when scrolling.
        let x_viewport_w = f32::from(x_scroll.bounds().size.width);
        let show_hscroll = !is_drives_view
            && (x_scroll.max_offset().x > px(1.0)
                || (x_viewport_w > 1.0 && total_cols_w > x_viewport_w + 1.0));
        let list_wrap = div()
            .flex()
            .flex_row()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .w_full()
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(px(0.0))
                    .min_h(px(0.0))
                    .overflow_hidden()
                    .child(
                        div()
                            .id(SharedString::from(format!("tbl-xscroll-{pane:?}")))
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w(px(0.0))
                            .min_h(px(0.0))
                            .overflow_hidden()
                            .when(!is_drives_view, |d| {
                                d.overflow_x_scroll()
                                    .restrict_scroll_to_axis()
                                    .track_scroll(&x_scroll)
                            })
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_h(px(0.0))
                                    .w_full()
                                    .when(!is_drives_view, |d| d.min_w(px(total_cols_w)))
                                    .child(header)
                                    .child(inner_list_wrap),
                            ),
                    )
                    .when(show_hscroll, |d| {
                        d.child(
                            div().relative().w_full().h(px(16.0)).flex_shrink_0().child(
                                Scrollbar::horizontal(&x_scroll)
                                    .id(SharedString::from(format!("hscroll-{pane:?}")))
                                    .viewport_from_layout()
                                    .mode(ScrollbarMode::Always),
                            ),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_shrink_0()
                    .w(px(16.0))
                    .h_full()
                    .child(
                        div()
                            .w_full()
                            .h(px(header_h))
                            .flex_shrink_0()
                            .bg(pal.bg_header)
                            .border_b_1()
                            .border_color(pal.border),
                    )
                    .child(
                        div().relative().flex_1().min_h(px(0.0)).w_full().child(
                            Scrollbar::vertical(&scroll_handle)
                                .id(SharedString::from(format!("vscroll-{pane:?}")))
                                .viewport_from_layout()
                                .mode(ScrollbarMode::Always),
                        ),
                    )
                    .when(show_hscroll, |d| {
                        d.child(div().w_full().h(px(16.0)).flex_shrink_0())
                    }),
            );

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .h_full()
            .overflow_hidden()
            .bg(pal.bg_panel)
            .border_1()
            .border_color(pal.border)
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Back),
                cx.listener(move |this, _ev, _w, cx| {
                    this.go_back(pane);
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Forward),
                cx.listener(move |this, _ev, _w, cx| {
                    this.go_forward(pane);
                    cx.notify();
                }),
            )
            .on_drop(cx.listener(move |this, ext: &ExternalPaths, _w, cx| {
                if let Some(dst) = pane_drop_dir.clone() {
                    this.handle_external_drop(ext.paths(), dst);
                    cx.notify();
                }
            }))
            .on_drop(
                cx.listener(move |this, payload: &FileDragPayload, window, cx| {
                    if let Some(dst) = this
                        .model
                        .pane(pane)
                        .current_path()
                        .as_local()
                        .map(PathBuf::from)
                    {
                        this.handle_drop(
                            payload,
                            pane,
                            dst,
                            DropTargetKind::EmptyArea,
                            window.modifiers(),
                        );
                        cx.notify();
                    }
                }),
            )
            .child(tab_bar)
            .child(bread)
            .child(list_wrap)
            .when_some(error_text, |d, err| {
                d.child(
                    div()
                        .px(px(8.0))
                        .py(px(3.0))
                        .bg(pal.danger)
                        .text_size(px(ui_fs - 1.0))
                        .text_color(pal.badge_text)
                        .child(SharedString::from(err)),
                )
            })
            .when(loading, |d| {
                d.child(
                    div()
                        .px(px(8.0))
                        .py(px(2.0))
                        .bg(pal.bg_header)
                        .text_size(px(ui_fs - 1.0))
                        .text_color(pal.accent)
                        .child(t(locale, TextKey::StatusLoading)),
                )
            })
            .when(!loading && !filter_text.is_empty(), |d| {
                d.child(
                    div()
                        .px(px(8.0))
                        .py(px(2.0))
                        .bg(pal.bg_header)
                        .text_size(px(ui_fs - 1.0))
                        .text_color(pal.accent)
                        .child(SharedString::from(format!(
                            "{}: {filter_text}",
                            t(locale, TextKey::StatusFilterPrefix)
                        ))),
                )
            })
    }
}

pub(crate) fn column_title(locale: Locale, col: ColumnKind) -> &'static str {
    match col {
        ColumnKind::Extension => t(locale, TextKey::ColExt),
        ColumnKind::Size => t(locale, TextKey::ColSize),
        ColumnKind::Modified => t(locale, TextKey::ColModified),
        ColumnKind::Created => t(locale, TextKey::ColCreated),
        ColumnKind::Accessed => t(locale, TextKey::ColAccessed),
        ColumnKind::Type => t(locale, TextKey::ColType),
        ColumnKind::Attributes => t(locale, TextKey::ColAttributes),
        ColumnKind::ParentPath => t(locale, TextKey::ColParentPath),
    }
}

pub(crate) fn primary_shortcut(key: &str) -> SharedString {
    #[cfg(target_os = "macos")]
    {
        SharedString::from(format!("⌘{key}"))
    }
    #[cfg(not(target_os = "macos"))]
    {
        SharedString::from(format!("Ctrl+{key}"))
    }
}

pub(crate) fn delete_shortcut() -> SharedString {
    #[cfg(target_os = "macos")]
    {
        SharedString::from("⌘⌫")
    }
    #[cfg(not(target_os = "macos"))]
    {
        SharedString::from("Del")
    }
}

pub(crate) fn ctx_divider(pal: Palette) -> impl IntoElement {
    div().w_full().h(px(1.0)).my(px(3.0)).bg(pal.border)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn ctx_menu_item(
    id: &'static str,
    icon: Option<IconName>,
    label: impl Into<SharedString>,
    shortcut: Option<SharedString>,
    checked: bool,
    ui_fs: f32,
    pal: Palette,
    handler: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let lead_icon = if checked {
        Some((IconName::Check, pal.accent))
    } else {
        icon.map(|ic| (ic, pal.text_secondary))
    };
    div()
        .id(id)
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .px(px(8.0))
        .py(px(5.0))
        .rounded(px(4.0))
        .hover(|s| s.bg(pal.bg_row_hover))
        .cursor_pointer()
        .text_size(px(ui_fs))
        .text_color(pal.text_primary)
        .child(
            div()
                .w(px(14.0))
                .flex()
                .items_center()
                .justify_center()
                .when_some(lead_icon, |d, (ic, col)| {
                    d.child(
                        Icon::new(ic)
                            .size(px((ui_fs + 1.0).max(12.0)))
                            .text_color(col),
                    )
                }),
        )
        .child(div().flex_1().child(label.into()))
        .when_some(shortcut, |d, sc| {
            d.child(
                div()
                    .pl(px(12.0))
                    .text_size(px((ui_fs - 1.5).max(10.0)))
                    .text_color(pal.text_muted)
                    .child(sc),
            )
        })
        .on_mouse_down(MouseButton::Left, move |ev, w, cx| {
            cx.stop_propagation();
            handler(ev, w, cx);
        })
}

pub(crate) fn menu_item(
    id: &'static str,
    label: &'static str,
    ui_fs: f32,
    pal: Palette,
    handler: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .px(px(8.0))
        .py(px(5.0))
        .rounded(px(4.0))
        .hover(|s| s.bg(pal.bg_row_hover))
        .cursor_pointer()
        .text_size(px(ui_fs))
        .text_color(pal.text_primary)
        .child(label)
        .on_mouse_down(MouseButton::Left, move |ev, w, cx| {
            cx.stop_propagation();
            handler(ev, w, cx);
        })
}

fn toolbar_btn(
    id: &'static str,
    label: &'static str,
    icon: Option<IconName>,
    active: bool,
    ui_fs: f32,
    pal: Palette,
    handler: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .flex()
        .flex_row()
        .flex_shrink_0()
        .items_center()
        .gap(px(4.0))
        .px(px(8.0))
        .py(px(3.0))
        .rounded(px(4.0))
        .bg(if active {
            pal.bg_button_active
        } else {
            pal.bg_button
        })
        .hover(|s| s.bg(pal.bg_button_hover))
        .cursor_pointer()
        .whitespace_nowrap()
        .text_size(px((ui_fs - 0.5).max(10.5)))
        .text_color(pal.text_primary)
        .when_some(icon, |d, ic| {
            d.child(
                Icon::new(ic)
                    .size(px((ui_fs + 1.0).max(12.0)))
                    .text_color(pal.text_secondary),
            )
        })
        .child(label)
        .on_mouse_down(MouseButton::Left, handler)
}

impl Render for RustCommanderWorkspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.drain_messages();
        if std::mem::take(&mut self.pending_activate_window) {
            #[cfg(windows)]
            {
                use raw_window_handle::{HasWindowHandle, RawWindowHandle};
                if let Ok(handle) = HasWindowHandle::window_handle(window) {
                    if let RawWindowHandle::Win32(win32) = handle.as_raw() {
                        rc_platform::bring_window_to_front(win32.hwnd.get());
                    } else {
                        window.activate_window();
                    }
                } else {
                    window.activate_window();
                }
            }
            #[cfg(not(windows))]
            window.activate_window();
            window.focus(&self.focus_handle, cx);
        }
        if std::mem::take(&mut self.pending_sync_filter) {
            let desired = self.model.active_pane().quick_filter().to_string();
            let cur_val = self.quick_filter_input.read(cx).value().to_string();
            if cur_val != desired {
                self.quick_filter_input
                    .update(cx, |s, cx| s.set_value(desired, window, cx));
            }
        }
        if !cx.has_active_drag()
            && (self.drag_hover.is_some() || self.drag_active_feedback.is_some())
        {
            self.clear_drag_hover();
        }
        let pal = Palette::for_mode(self.config.theme);
        let locale = self.config.locale;
        let ui_fs = self.config.ui_font_size;
        let ui_font = SharedString::from(self.config.ui_font_family.clone());

        let mut drives_row = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .flex_1()
            .min_w(px(180.0))
            .items_center()
            .gap(px(4.0))
            .child(
                div()
                    .id("drv-this-pc")
                    .flex()
                    .flex_row()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(4.0))
                    .px(px(7.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .whitespace_nowrap()
                    .bg(
                        if matches!(self.model.active_pane().current_path(), VfsPath::Drives) {
                            pal.bg_button_active
                        } else {
                            pal.bg_button
                        },
                    )
                    .hover(|s| s.bg(pal.bg_button_hover))
                    .cursor_pointer()
                    .text_size(px((ui_fs - 0.5).max(10.5)))
                    .text_color(pal.text_primary)
                    .child(
                        Icon::new(IconName::HardDrive)
                            .size(px((ui_fs).max(11.0)))
                            .text_color(pal.accent),
                    )
                    .child(t(locale, TextKey::ThisPc))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _ev, _w, cx| {
                            this.navigate_pane(this.model.active, VfsPath::Drives);
                            cx.notify();
                        }),
                    ),
            );
        for (i, d) in self.drives.clone().into_iter().enumerate() {
            let p = d.path.clone();
            drives_row = drives_row.child(
                div()
                    .id(SharedString::from(format!("drv-{i}")))
                    .flex()
                    .flex_row()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(4.0))
                    .px(px(7.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .whitespace_nowrap()
                    .bg(pal.bg_button)
                    .hover(|s| s.bg(pal.bg_button_hover))
                    .cursor_pointer()
                    .text_size(px((ui_fs - 0.5).max(10.5)))
                    .text_color(pal.text_primary)
                    .child(
                        Icon::new(IconName::HardDrive)
                            .size(px((ui_fs).max(11.0)))
                            .text_color(pal.text_secondary),
                    )
                    .child(SharedString::from(d.label))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _ev, _w, cx| {
                            this.navigate_pane(this.model.active, VfsPath::Local(p.clone()));
                            cx.notify();
                        }),
                    ),
            );
        }

        let active_pane_id = self.model.active;
        let show_sidebar = self.config.show_sidebar;
        let show_hidden = self.config.show_hidden;
        let ext_separate = self
            .config
            .columns(active_pane_id)
            .is_column_visible(ColumnKind::Extension);
        let name_only = self.config.hit_test_mode == HitTestMode::NameOnly;

        let menu_bar = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_start()
            .w_full()
            .min_h(px((ui_fs + 20.0).max(32.0)))
            .px(px(8.0))
            .py(px(3.0))
            .gap(px(4.0))
            .bg(pal.bg_header)
            .border_b_1()
            .border_color(pal.border)
            .child(toolbar_btn(
                "act-side",
                t(locale, TextKey::BtnSidebar),
                Some(IconName::PanelLeft),
                show_sidebar,
                ui_fs,
                pal,
                cx.listener(|this, _ev, _w, cx| {
                    this.config.show_sidebar = !this.config.show_sidebar;
                    this.persist_state();
                    cx.notify();
                }),
            ))
            .child(toolbar_btn(
                "act-hotlist",
                t(locale, TextKey::BtnHotlist),
                Some(IconName::Star),
                false,
                ui_fs,
                pal,
                cx.listener(|this, _ev, _w, cx| {
                    if !this.has_conflict_modal() {
                        this.cancel_modal_workers();
                        this.modal_pos = None;
                        this.modal = ActiveModal::Hotlist;
                        cx.notify();
                    }
                }),
            ))
            .child(toolbar_btn(
                "act-qjump",
                t(locale, TextKey::BtnQuickJump),
                Some(IconName::Zap),
                matches!(self.modal, ActiveModal::QuickJump { .. }),
                ui_fs,
                pal,
                cx.listener(|this, _ev, window, cx| {
                    this.open_quick_jump(window, cx);
                    cx.notify();
                }),
            ))
            .child(toolbar_btn(
                "act-search",
                t(locale, TextKey::BtnSearch),
                Some(IconName::Search),
                matches!(self.modal, ActiveModal::Search { .. }),
                ui_fs,
                pal,
                cx.listener(|this, _ev, window, cx| {
                    this.open_global_search(window, cx);
                    cx.notify();
                }),
            ))
            .child(toolbar_btn(
                "act-dirsize",
                t(locale, TextKey::BtnFolderSize),
                Some(IconName::ChartPie),
                false,
                ui_fs,
                pal,
                cx.listener(|this, _ev, _w, cx| {
                    this.open_folder_size_modal(this.model.active, None);
                    cx.notify();
                }),
            ))
            .child(toolbar_btn(
                "act-copypath",
                t(locale, TextKey::BtnCopyPathSmart),
                Some(IconName::ClipboardCopy),
                false,
                ui_fs,
                pal,
                cx.listener(|this, _ev, _w, cx| {
                    this.copy_smart_path(cx);
                    cx.notify();
                }),
            ))
            .child(toolbar_btn(
                "act-hidden",
                t(locale, TextKey::BtnToggleHidden),
                None,
                show_hidden,
                ui_fs,
                pal,
                cx.listener(|this, _ev, _w, cx| {
                    let v = !this.config.show_hidden;
                    this.config.show_hidden = v;
                    for ps in this.model.panes.values_mut() {
                        ps.show_hidden = v;
                    }
                    this.reload_visible_panes();
                    this.persist_state();
                    cx.notify();
                }),
            ))
            .child(toolbar_btn(
                "act-ext",
                t(locale, TextKey::BtnExtMode),
                None,
                ext_separate,
                ui_fs,
                pal,
                cx.listener(|this, _ev, _w, cx| {
                    let pane = this.model.active;
                    let cols = this.config.columns_mut(pane);
                    let next = !cols.is_column_visible(ColumnKind::Extension);
                    cols.set_column_visible(ColumnKind::Extension, next);
                    this.persist_state();
                    cx.notify();
                }),
            ))
            .child(toolbar_btn(
                "act-hit",
                t(locale, TextKey::BtnHitMode),
                None,
                name_only,
                ui_fs,
                pal,
                cx.listener(|this, _ev, _w, cx| {
                    this.config.hit_test_mode = match this.config.hit_test_mode {
                        HitTestMode::NameOnly => HitTestMode::FullRow,
                        HitTestMode::FullRow => HitTestMode::NameOnly,
                    };
                    this.persist_state();
                    cx.notify();
                }),
            ))
            .child(toolbar_btn(
                "act-split",
                t(locale, TextKey::BtnSplitLayout),
                Some(IconName::Columns2),
                self.model.maximized.is_some()
                    || self.model.visible_panes().len() >= 3
                    || matches!(self.modal, ActiveModal::LayoutPicker { .. }),
                ui_fs,
                pal,
                cx.listener(|this, ev: &gpui::MouseDownEvent, _w, cx| {
                    if !this.has_conflict_modal() {
                        if matches!(this.modal, ActiveModal::LayoutPicker { .. }) {
                            this.modal = ActiveModal::None;
                        } else {
                            this.modal = ActiveModal::LayoutPicker {
                                position: ev.position,
                            };
                        }
                        cx.stop_propagation();
                        cx.notify();
                    }
                }),
            ))
            .child(toolbar_btn(
                "act-compare",
                t(locale, TextKey::BtnCompareDirs),
                Some(IconName::Columns2),
                self.dir_compare.is_some(),
                ui_fs,
                pal,
                cx.listener(|this, _ev, _w, cx| {
                    this.toggle_dir_compare();
                    cx.notify();
                }),
            ))
            .when(self.dir_compare.is_some(), |d| {
                d.child(toolbar_btn(
                    "act-sync",
                    t(locale, TextKey::BtnSyncChecklist),
                    Some(IconName::ArrowRightLeft),
                    matches!(self.modal, ActiveModal::SyncChecklist),
                    ui_fs,
                    pal,
                    cx.listener(|this, _ev, _w, cx| {
                        this.modal_pos = None;
                        this.modal = ActiveModal::SyncChecklist;
                        cx.notify();
                    }),
                ))
            })
            .child(toolbar_btn(
                "act-theme",
                t(locale, TextKey::BtnTheme),
                None,
                false,
                ui_fs,
                pal,
                cx.listener(|this, _ev, window, cx| {
                    this.config.theme = match this.config.theme {
                        ThemeMode::Dark => ThemeMode::Light,
                        ThemeMode::Light => ThemeMode::Dark,
                    };
                    sync_component_theme(this.config.theme, Some(window), cx);
                    this.persist_state();
                    cx.notify();
                }),
            ))
            .child(toolbar_btn(
                "act-lang",
                t(locale, TextKey::BtnLang),
                None,
                false,
                ui_fs,
                pal,
                cx.listener(|this, _ev, window, cx| {
                    let next_locale = match this.config.locale {
                        Locale::ZhCn => Locale::EnUs,
                        Locale::EnUs => Locale::ZhCn,
                    };
                    this.config.locale = next_locale;
                    this.quick_jump_input.update(cx, |s, cx| {
                        s.set_placeholder(t(next_locale, TextKey::QuickJumpPlaceholder), window, cx)
                    });
                    this.search_name_input.update(cx, |s, cx| {
                        s.set_placeholder(
                            t(next_locale, TextKey::SearchNamePlaceholder),
                            window,
                            cx,
                        )
                    });
                    this.search_content_input.update(cx, |s, cx| {
                        s.set_placeholder(
                            t(next_locale, TextKey::SearchContentPlaceholder),
                            window,
                            cx,
                        )
                    });
                    this.quick_filter_input.update(cx, |s, cx| {
                        s.set_placeholder(
                            t(next_locale, TextKey::SmartFilterPlaceholder),
                            window,
                            cx,
                        )
                    });
                    this.persist_state();
                    cx.notify();
                }),
            ))
            .child(toolbar_btn(
                "act-settings",
                t(locale, TextKey::BtnSettings),
                Some(IconName::Settings),
                matches!(self.modal, ActiveModal::Settings { .. }),
                ui_fs,
                pal,
                cx.listener(|this, _ev, window, cx| {
                    this.open_settings_modal(window, cx);
                    cx.notify();
                }),
            ))
            .child(toolbar_btn(
                "act-about",
                t(locale, TextKey::BtnAbout),
                Some(IconName::Info),
                matches!(self.modal, ActiveModal::About { .. }),
                ui_fs,
                pal,
                cx.listener(|this, _ev, _w, cx| {
                    if !this.has_conflict_modal() {
                        this.cancel_modal_workers();
                        this.modal_pos = None;
                        this.modal = ActiveModal::About { active_tab: 0 };
                        cx.notify();
                    }
                }),
            ));

        let qf_input_bar = self.quick_filter_input.clone();
        let active_filter_text = self.model.active_pane().quick_filter().to_string();
        let active_shown = self.model.active_pane().visible_len();
        let active_total = self
            .model
            .active_pane()
            .entries
            .iter()
            .filter(|e| self.model.active_pane().show_hidden || !e.is_hidden())
            .count();
        let has_active_filter = !active_filter_text.trim().is_empty();

        let filter_box = div()
            .flex()
            .flex_row()
            .flex_shrink_0()
            .items_center()
            .gap(px(5.0))
            .w(px(270.0))
            .child(
                Icon::new(IconName::ListFilter)
                    .flex_shrink_0()
                    .size(px(14.0))
                    .text_color(if has_active_filter {
                        pal.accent
                    } else {
                        pal.text_muted
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .child(Input::new(&qf_input_bar).cleanable(true)),
            )
            .when(has_active_filter, |d| {
                d.child(
                    div()
                        .flex_shrink_0()
                        .px(px(5.0))
                        .py(px(1.0))
                        .rounded(px(999.0))
                        .bg(pal.bg_button_active)
                        .text_size(px((ui_fs - 2.0).max(9.5)))
                        .text_color(pal.accent)
                        .whitespace_nowrap()
                        .child(SharedString::from(format!("{active_shown}/{active_total}"))),
                )
            });

        let drive_bar = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .w_full()
            .min_h(px((ui_fs + 18.0).max(30.0)))
            .px(px(8.0))
            .py(px(3.0))
            .bg(pal.bg_window)
            .border_b_1()
            .border_color(pal.border)
            .child(drives_row)
            .child(filter_box);

        let toolbar = div()
            .flex()
            .flex_col()
            .w_full()
            .child(menu_bar)
            .child(drive_bar);

        let panes = div()
            .flex()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .w_full()
            .h_full()
            .p(px(4.0))
            .child(if let Some(max_pane) = self.model.maximized {
                self.render_pane(max_pane, pal, cx).into_any_element()
            } else {
                let root = self.model.root.clone();
                self.render_pane_node(&root, pal, cx)
            });

        let body = div()
            .flex()
            .flex_row()
            .flex_1()
            .w_full()
            .overflow_hidden()
            .when(self.config.show_sidebar, |d| {
                d.child(self.render_sidebar(pal, cx))
            })
            .child(panes);

        let active_pane = self.model.active_pane();
        let total_items = active_pane.visible_len();
        let (sel_count, sel_bytes) = active_pane.selected_stats();
        let mut status_parts = Vec::new();
        if sel_count > 0 {
            status_parts.push(format!(
                "{} {sel_count} / {total_items} {} ({})",
                t(locale, TextKey::StatusSelected),
                t(locale, TextKey::StatusItems),
                format_size(sel_bytes)
            ));
        } else {
            status_parts.push(format!("{total_items} {}", t(locale, TextKey::StatusItems)));
        }
        if let Some(cur_local) = active_pane.current_path().as_local() {
            let matching_drive = self
                .drives
                .iter()
                .filter(|d| cur_local.starts_with(&d.path))
                .max_by_key(|d| d.path.as_os_str().len());
            if let Some(drv) = matching_drive {
                if let (Some(free), Some(total)) = (drv.free_bytes, drv.total_bytes) {
                    status_parts.push(format!(
                        "{} {} / {}",
                        t(locale, TextKey::StatusFreeSpace),
                        format_size(free),
                        format_size(total)
                    ));
                }
            }
        }
        if !self.status_note.is_empty() {
            status_parts.push(self.status_note.clone());
        }
        let status_left = status_parts.join("  |  ");
        let mut status_bar = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .w_full()
            .min_h(px((ui_fs + 14.0).max(26.0)))
            .px(px(10.0))
            .py(px(2.0))
            .bg(pal.bg_header)
            .border_t_1()
            .border_color(pal.border)
            .text_size(px((ui_fs - 1.0).max(10.5)))
            .text_color(pal.text_secondary)
            .child(
                div()
                    .flex_1()
                    .min_w(px(120.0))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(SharedString::from(status_left)),
            );

        if let Some((prog, ctrl)) = self.active_transfer.clone() {
            let pct = if prog.bytes_total > 0 {
                ((prog.bytes_done as f64 / prog.bytes_total as f64) * 100.0).clamp(0.0, 100.0)
                    as u32
            } else {
                0
            };
            let op_label = match (locale, prog.kind) {
                (Locale::ZhCn, TransferKind::Copy) => "复制",
                (Locale::ZhCn, TransferKind::Move) => "移动",
                (Locale::EnUs, TransferKind::Copy) => "Copy",
                (Locale::EnUs, TransferKind::Move) => "Move",
            };
            let cur_name = prog
                .current_file
                .as_ref()
                .and_then(|p| p.file_name())
                .map(|n| {
                    let s = n.to_string_lossy().into_owned();
                    let chars: Vec<char> = s.chars().collect();
                    if chars.len() > 26 {
                        format!("{}…", chars[..25].iter().collect::<String>())
                    } else {
                        s
                    }
                })
                .unwrap_or_default();
            let q_len = self.transfer_queue.len();
            let q_suffix = if q_len > 0 {
                format!("  (+{q_len} {})", t(locale, TextKey::StatusQueuePending))
            } else {
                String::new()
            };
            let files_part = if prog.files_total > 0 {
                format!(" ({}/{})", prog.files_done, prog.files_total)
            } else {
                String::new()
            };
            let file_part = if cur_name.is_empty() {
                String::new()
            } else {
                format!(" {cur_name}")
            };
            let is_paused = ctrl.is_paused();
            let ctrl_toggle = ctrl.clone();
            let ctrl_cancel = ctrl;
            status_bar = status_bar.child(
                div()
                    .flex()
                    .flex_row()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(6.0))
                    .child(SharedString::from(format!(
                        "{op_label}{file_part}{files_part}: {pct}% ({}/s){q_suffix}",
                        format_size(prog.bytes_per_sec)
                    )))
                    .child(
                        div()
                            .id("tx-expand")
                            .cursor_pointer()
                            .text_color(pal.text_secondary)
                            .child(if self.transfer_minimized {
                                t(locale, TextKey::TransferExpand)
                            } else {
                                t(locale, TextKey::TransferMinimize)
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _ev, _w, cx| {
                                    this.transfer_minimized = !this.transfer_minimized;
                                    cx.notify();
                                }),
                            ),
                    )
                    .child(
                        div()
                            .id("tx-pause")
                            .cursor_pointer()
                            .text_color(pal.accent)
                            .child(if is_paused {
                                t(locale, TextKey::Resume)
                            } else {
                                t(locale, TextKey::Pause)
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |_this, _ev, _w, cx| {
                                    if ctrl_toggle.is_paused() {
                                        ctrl_toggle.resume();
                                    } else {
                                        ctrl_toggle.pause();
                                    }
                                    cx.notify();
                                }),
                            ),
                    )
                    .child(
                        div()
                            .id("tx-cancel")
                            .cursor_pointer()
                            .text_color(pal.danger)
                            .child(t(locale, TextKey::Cancel))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |_this, _ev, _w, cx| {
                                    ctrl_cancel.cancel();
                                    cx.notify();
                                }),
                            ),
                    ),
            );
        }

        if let Some((aprog, acancel)) = self.active_archive.clone() {
            let pct = if aprog.indeterminate {
                0
            } else if aprog.bytes_total > 0 {
                ((aprog.bytes_done as f64 / aprog.bytes_total as f64) * 100.0).clamp(0.0, 100.0)
                    as u32
            } else if aprog.files_total > 0 {
                ((aprog.files_done as f64 / aprog.files_total as f64) * 100.0).clamp(0.0, 100.0)
                    as u32
            } else {
                0
            };
            let op_label = t(
                locale,
                if aprog.is_compress {
                    TextKey::ArchiveLabelCompress
                } else {
                    TextKey::ArchiveLabelExtract
                },
            );
            let files_part = if aprog.files_total > 0 {
                format!(" ({}/{})", aprog.files_done, aprog.files_total)
            } else {
                String::new()
            };
            let bar_ratio = if aprog.indeterminate {
                0.35_f32
            } else {
                (pct as f32 / 100.0).clamp(0.0, 1.0)
            };
            let arc_name = {
                let chars: Vec<char> = aprog.archive_name.chars().collect();
                if chars.len() > 24 {
                    format!("{}…", chars[..23].iter().collect::<String>())
                } else {
                    aprog.archive_name.clone()
                }
            };
            let label_text = if aprog.indeterminate {
                format!("{op_label} {arc_name}...")
            } else {
                format!("{op_label} {arc_name}{files_part}: {pct}%")
            };
            status_bar = status_bar.child(
                div()
                    .flex()
                    .flex_row()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(8.0))
                    .child(SharedString::from(label_text))
                    .child(
                        div()
                            .w(px(108.0))
                            .h(px(6.0))
                            .rounded_full()
                            .bg(pal.border)
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(bar_ratio))
                                    .rounded_full()
                                    .bg(pal.accent),
                            ),
                    )
                    .child(
                        div()
                            .id("arc-cancel")
                            .cursor_pointer()
                            .text_color(pal.danger)
                            .child(t(locale, TextKey::Cancel))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |_this, _ev, _w, cx| {
                                    acancel.store(true, Ordering::Relaxed);
                                    cx.notify();
                                }),
                            ),
                    ),
            );
        }

        let toast_el = self.toast.as_ref().map(|(msg, is_error, _)| {
            let (bg, border, icon_name, icon_col) = if *is_error {
                (pal.bg_panel, pal.danger, IconName::Info, pal.danger)
            } else {
                (pal.bg_panel, pal.success, IconName::Check, pal.success)
            };
            div()
                .id("rc-toast")
                .absolute()
                .right(px(14.0))
                .bottom(px((ui_fs + 24.0).max(36.0)))
                .max_w(px(420.0))
                .px(px(12.0))
                .py(px(8.0))
                .rounded(px(8.0))
                .bg(bg)
                .border_1()
                .border_color(border)
                .shadow_lg()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _ev, _w, cx| {
                        this.toast = None;
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
                .child(
                    Icon::new(icon_name)
                        .flex_shrink_0()
                        .size(px(14.0))
                        .text_color(icon_col),
                )
                .child(
                    div()
                        .text_size(px(ui_fs - 0.5))
                        .text_color(pal.text_primary)
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(SharedString::from(msg.clone())),
                )
        });

        let tx_float_bar = self.render_transfer_floating_bar(pal, cx);
        let tc_modal = match self.modal.clone() {
            ActiveModal::MultiRename => self.render_multi_rename_modal(window, pal, cx),
            ActiveModal::MaskSelect { pane, select } => {
                Some(self.render_mask_modal(pane, select, window, pal, cx))
            }
            ActiveModal::TransferConfirm {
                kind,
                sources,
                dst_dir,
            } => Some(self.render_transfer_confirm_modal(kind, sources, dst_dir, window, pal, cx)),
            ActiveModal::SyncChecklist => Some(self.render_sync_checklist_modal(window, pal, cx)),
            _ => None,
        };
        let modal = self.render_modal(window, pal, cx);

        div()
            .id("rc-root")
            .track_focus(&self.focus_handle)
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .font_family(ui_font)
            .bg(pal.bg_window)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _ev, _w, cx| {
                    if matches!(
                        this.modal,
                        ActiveModal::ContextMenu { .. } | ActiveModal::LayoutPicker { .. }
                    ) {
                        this.modal = ActiveModal::None;
                        cx.notify();
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _ev, _w, cx| {
                    if matches!(
                        this.modal,
                        ActiveModal::ContextMenu { .. } | ActiveModal::LayoutPicker { .. }
                    ) {
                        this.modal = ActiveModal::None;
                        cx.notify();
                    }
                }),
            )
            .on_modifiers_changed(
                cx.listener(|this, ev: &gpui::ModifiersChangedEvent, _w, cx| {
                    if cx.has_active_drag() {
                        this.recompute_drag_hover_intent(ev.modifiers);
                        cx.notify();
                    }
                }),
            )
            .on_drag_move::<FileDragPayload>(cx.listener(
                |this, ev: &gpui::DragMoveEvent<FileDragPayload>, window, cx| {
                    this.drag_hover_candidate = None;
                    let payload = ev.drag(cx);
                    this.drag_active_feedback = Some(payload.feedback.clone());
                    this.drag_active_source = Some((payload.source_pane, payload.button));
                    #[cfg(any(windows, target_os = "macos"))]
                    {
                        let vp = window.viewport_size();
                        let px_pos = f32::from(ev.event.position.x);
                        let py_pos = f32::from(ev.event.position.y);
                        let left_viewport = px_pos < 0.0
                            || py_pos < 0.0
                            || px_pos > f32::from(vp.width)
                            || py_pos > f32::from(vp.height);
                        if left_viewport
                            && payload.button == MouseButton::Left
                            && !payload.paths.is_empty()
                            && !this.external_drag_dispatched
                        {
                            this.external_drag_dispatched = true;
                            let paths = payload.paths.clone();
                            let allow_move = ev.event.modifiers.shift;
                            this.pending_item_click = None;
                            this.clear_drag_hover();
                            cx.stop_active_drag(window);
                            let entity = cx.entity().clone();
                            #[cfg(windows)]
                            window.defer(cx, move |_w, cx| {
                                let res = start_external_file_drag(&paths, allow_move);
                                entity.update(cx, |ws, cx| {
                                    ws.external_drag_dispatched = false;
                                    if res == ExternalDragResult::Moved {
                                        ws.invalidate_folder_sizes_for(&paths);
                                        let candidates: Vec<PathBuf> = ws
                                            .cut_paths
                                            .iter()
                                            .filter(|p| {
                                                paths
                                                    .iter()
                                                    .any(|t| is_path_equal_or_descendant(p, t))
                                            })
                                            .cloned()
                                            .collect();
                                        ws.spawn_prune_cut_paths(candidates);
                                        ws.reload_visible_panes();
                                        cx.notify();
                                    }
                                });
                            });
                            #[cfg(target_os = "macos")]
                            window.defer(cx, move |w, cx| {
                                use raw_window_handle::{HasWindowHandle, RawWindowHandle};
                                let ns_view = match HasWindowHandle::window_handle(w)
                                    .ok()
                                    .map(|h| h.as_raw())
                                {
                                    Some(RawWindowHandle::AppKit(h)) => h.ns_view.as_ptr() as isize,
                                    _ => 0,
                                };
                                if ns_view == 0 {
                                    entity.update(cx, |ws, _cx| {
                                        ws.external_drag_dispatched = false;
                                    });
                                    return;
                                }
                                let (tx, rx) = flume::bounded::<ExternalDragResult>(1);
                                let started = start_external_file_drag_in_window(
                                    ns_view,
                                    &paths,
                                    allow_move,
                                    move |r| {
                                        let _ = tx.send(r);
                                    },
                                );
                                if !started {
                                    entity.update(cx, |ws, _cx| {
                                        ws.external_drag_dispatched = false;
                                    });
                                    return;
                                }
                                let entity_done = entity.clone();
                                let done_paths = paths.clone();
                                cx.spawn(async move |cx| {
                                    let res = rx
                                        .recv_async()
                                        .await
                                        .unwrap_or(ExternalDragResult::Cancelled);
                                    let _ = entity_done.update(cx, |ws, cx| {
                                        ws.external_drag_dispatched = false;
                                        if res == ExternalDragResult::Moved {
                                            ws.invalidate_folder_sizes_for(&done_paths);
                                            let candidates: Vec<PathBuf> = ws
                                                .cut_paths
                                                .iter()
                                                .filter(|p| {
                                                    done_paths
                                                        .iter()
                                                        .any(|t| is_path_equal_or_descendant(p, t))
                                                })
                                                .cloned()
                                                .collect();
                                            ws.spawn_prune_cut_paths(candidates);
                                            ws.reload_visible_panes();
                                            cx.notify();
                                        }
                                    });
                                })
                                .detach();
                            });
                        }
                    }
                    #[cfg(not(any(windows, target_os = "macos")))]
                    let _ = window;
                },
            ))
            .when(self.resizing_column.is_some(), |d| d.cursor_col_resize())
            .when(self.dragging_column.as_ref().is_some_and(|d| d.3), |d| {
                d.cursor_grabbing()
            })
            .on_mouse_move(cx.listener(|this, ev: &gpui::MouseMoveEvent, window, cx| {
                if let Some((dx, dy, card_w, is_qj)) = this.dragging_modal {
                    if ev.pressed_button != Some(MouseButton::Left) {
                        this.dragging_modal = None;
                        cx.notify();
                        return;
                    }
                    let vp = window.viewport_size();
                    let nx = (f32::from(ev.position.x) - dx)
                        .clamp(8.0, (f32::from(vp.width) - card_w - 8.0).max(8.0));
                    let ny = (f32::from(ev.position.y) - dy)
                        .clamp(8.0, (f32::from(vp.height) - 100.0).max(8.0));
                    if is_qj {
                        this.quick_jump_pos = Some((nx, ny));
                    } else {
                        this.modal_pos = Some((nx, ny));
                    }
                    cx.notify();
                    return;
                }
                if let Some((pane, col_opt, start_x, start_w)) = this.resizing_column {
                    if ev.pressed_button != Some(MouseButton::Left) {
                        this.resizing_column = None;
                        this.persist_state();
                        cx.notify();
                        return;
                    }
                    let dx = f32::from(ev.position.x) - start_x;
                    match col_opt {
                        None => this.config.columns_mut(pane).set_name_width(start_w + dx),
                        Some(col) => this
                            .config
                            .columns_mut(pane)
                            .set_column_width(col, start_w + dx),
                    }
                    cx.notify();
                    return;
                }
                if let Some((pane, col, start_x, active, _)) = this.dragging_column {
                    if ev.pressed_button != Some(MouseButton::Left) {
                        this.dragging_column = None;
                        cx.notify();
                        return;
                    }
                    let dx = f32::from(ev.position.x) - start_x;
                    let now_active = active || dx.abs() >= 6.0;
                    let target_slot = if now_active {
                        let pcols = this.config.columns(pane);
                        let vcols: Vec<(ColumnKind, f32)> = pcols
                            .visible_columns
                            .iter()
                            .copied()
                            .map(|c| (c, pcols.column_width(c)))
                            .collect();
                        calculate_column_drop_slot(&vcols, col, dx)
                    } else {
                        None
                    };
                    this.dragging_column = Some((pane, col, start_x, now_active, target_slot));
                    if now_active {
                        cx.notify();
                    }
                    return;
                }
                if let Some((split_id, split_dir)) = this.resizing_split {
                    if ev.pressed_button != Some(MouseButton::Left) {
                        this.resizing_split = None;
                        this.persist_state();
                        cx.notify();
                        return;
                    }
                    let bounds_opt = this
                        .split_bounds
                        .read()
                        .ok()
                        .and_then(|g| g.get(&split_id).copied());
                    if let Some(bounds) = bounds_opt {
                        let new_ratio = match split_dir {
                            SplitDir::Row => {
                                let avail = f32::from(bounds.size.width).max(1.0);
                                (f32::from(ev.position.x) - f32::from(bounds.left())) / avail
                            }
                            SplitDir::Column => {
                                let avail = f32::from(bounds.size.height).max(1.0);
                                (f32::from(ev.position.y) - f32::from(bounds.top())) / avail
                            }
                        };
                        this.model.root.set_ratio(split_id, new_ratio);
                        cx.notify();
                    }
                    return;
                }
                if let Some(m) = &this.marquee {
                    if cx.has_active_drag() || ev.pressed_button != Some(MouseButton::Left) {
                        if m.active {
                            this.marquee_finished_at = Some(Instant::now());
                        }
                        this.marquee = None;
                        cx.notify();
                        return;
                    }
                    let pos = ev.position;
                    this.update_marquee_selection(pos);
                    cx.notify();
                    return;
                }
                if cx.has_active_drag() && this.drag_hover != this.drag_hover_candidate {
                    this.drag_hover = this.drag_hover_candidate.clone();
                    this.sync_drag_feedback();
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _ev, _w, cx| {
                    let mut changed = false;
                    this.item_click_consumed_pos = None;
                    if let Some((p, idx, path, is_ctrl_toggle)) = this.pending_item_click.take() {
                        if !cx.has_active_drag() && this.marquee.as_ref().is_none_or(|m| !m.active)
                        {
                            let pstate = this.model.pane_mut(p);
                            if is_ctrl_toggle {
                                pstate.selected_paths.remove(&path);
                                pstate.selection_anchor = Some(idx);
                            } else {
                                pstate.selected_paths.clear();
                                pstate.selected_paths.insert(path);
                                pstate.selection_anchor = Some(idx);
                            }
                            changed = true;
                        }
                    }
                    if let Some(m) = this.marquee.take() {
                        if m.active {
                            this.marquee_finished_at = Some(Instant::now());
                        }
                        changed = true;
                    }
                    if this.dragging_modal.take().is_some() {
                        changed = true;
                    }
                    if this.resizing_column.take().is_some() {
                        this.persist_state();
                        changed = true;
                    }
                    if let Some((pane, col, _start_x, active, target_slot)) =
                        this.dragging_column.take()
                    {
                        if active {
                            if let Some(slot) = target_slot {
                                if this.config.columns_mut(pane).move_column(col, slot) {
                                    this.persist_state();
                                }
                            }
                        } else {
                            this.sort_by(pane, col.sort_field());
                        }
                        changed = true;
                    }
                    if this.resizing_split.take().is_some() {
                        this.persist_state();
                        changed = true;
                    }
                    if changed {
                        cx.notify();
                    }
                }),
            )
            .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, window, cx| {
                let key = ev.keystroke.key.as_str();
                let m = &ev.keystroke.modifiers;

                if this.capture_keymap_event(ev) {
                    cx.notify();
                    return;
                }

                if key == "escape" {
                    if matches!(this.modal, ActiveModal::Conflict { .. }) {
                        // Do not silently cancel an active transfer by dropping the conflict responder.
                        return;
                    }
                    if !matches!(this.modal, ActiveModal::None) {
                        this.stop_search();
                        this.close_modal(window, cx);
                    } else if this
                        .quick_filter_input
                        .read(cx)
                        .focus_handle(cx)
                        .is_focused(window)
                        || !this.model.active_pane().quick_filter().is_empty()
                    {
                        this.quick_filter_input
                            .update(cx, |s, cx| s.set_value("", window, cx));
                        this.model.active_pane_mut().set_quick_filter(String::new());
                        window.focus(&this.focus_handle, cx);
                    } else {
                        this.model.active_pane_mut().clear_selection();
                    }
                    cx.notify();
                    return;
                }

                // Confirm delete (trash or permanent) with Enter inside confirmation modal.
                if key == "enter" {
                    if let ActiveModal::ConfirmDelete {
                        pane,
                        paths,
                        permanent,
                    } = this.modal.clone()
                    {
                        this.execute_delete(pane, paths, permanent);
                        this.close_modal(window, cx);
                        cx.notify();
                        return;
                    }
                    if let ActiveModal::ConfirmCloseLockedTab {
                        pane, tab_index, ..
                    } = this.modal.clone()
                    {
                        if let TabCloseResult::Closed(_) =
                            this.model.pane_mut(pane).tabs.force_close_tab(tab_index)
                        {
                            this.pending_sync_filter = true;
                            this.reload_pane(pane);
                            this.sync_watched_dirs();
                            this.persist_state();
                        }
                        this.close_modal(window, cx);
                        cx.notify();
                        return;
                    }
                }

                // Special F2 toggle inside Rename modal: stem <-> full filename selection.
                if key == "f2" {
                    if let ActiveModal::Rename {
                        is_dir,
                        stem_selected,
                        ..
                    } = &mut this.modal
                    {
                        let toggle = !*stem_selected;
                        *stem_selected = toggle;
                        let is_dir = *is_dir;
                        this.modal_text_input.update(cx, |s, cx| {
                            let val = s.value().to_string();
                            if toggle {
                                let r = rename_stem_range(&val, is_dir);
                                s.set_selected_range(r.start..r.end, cx);
                            } else {
                                s.set_selected_range(0..val.len(), cx);
                            }
                        });
                        cx.notify();
                        return;
                    }
                }

                // On macOS, Cmd+Q must always quit even when a modal is open or input is focused.
                #[cfg(target_os = "macos")]
                if m.platform && !m.alt && !m.shift && key == "q" {
                    this.capture_window_bounds(window, true);
                    this.persist_state();
                    cx.quit();
                    return;
                }

                // Let native IME Input widgets handle all keys when focused or when a modal is open.
                if this.any_input_focused(window, cx) || !matches!(this.modal, ActiveModal::None) {
                    return;
                }

                let pane = this.model.active;
                let primary = (m.control || m.platform) && !m.alt;
                let is_altgr = m.control && m.alt && !m.platform;
                let is_drives = matches!(this.model.pane(pane).current_path(), VfsPath::Drives);
                if key == "f1" {
                    this.cancel_modal_workers();
                    this.modal_pos = None;
                    this.modal = ActiveModal::About { active_tab: 1 };
                } else if primary && key == "tab" {
                    let delta = if m.shift { -1 } else { 1 };
                    if this.model.pane_mut(pane).tabs.cycle_tab(delta) {
                        let state = this.model.pane_mut(pane);
                        state.selected_paths.clear();
                        state.selection_anchor = None;
                        state.pending_cursor_name = None;
                        this.pending_item_click = None;
                        this.pending_sync_filter = true;
                        this.reload_pane(pane);
                        this.sync_watched_dirs();
                        this.persist_state();
                    }
                } else if key == "tab" {
                    let delta = if m.shift { -1 } else { 1 };
                    let prev_active = this.model.active;
                    this.model.cycle_active(delta);
                    if this.model.active != prev_active {
                        this.pending_sync_filter = true;
                        if this.model.maximized.is_some() {
                            this.persist_state();
                        }
                    }
                } else if m.alt && m.shift && key == "enter" {
                    this.open_folder_size_modal(pane, None);
                } else if m.alt && !m.shift && key == "enter" {
                    if !is_drives {
                        if let Some(entry) = this.model.pane(pane).cursor_entry().cloned() {
                            this.open_properties(pane, entry.path, cx);
                        }
                    }
                } else if key == "enter" {
                    this.open_cursor_entry(pane);
                } else if cfg!(target_os = "macos") && m.platform && key == "backspace" {
                    this.delete_selected(m.shift);
                } else if key == "backspace" {
                    let mut q = this.model.pane(pane).quick_filter().to_string();
                    if !q.is_empty() {
                        q.pop();
                        this.model.pane_mut(pane).set_quick_filter(q);
                        this.pending_sync_filter = true;
                    } else {
                        this.navigate_up(pane);
                    }
                } else if key == "up" {
                    if m.shift && !is_drives {
                        this.model.pane_mut(pane).shift_move_cursor(-1);
                    } else {
                        let pstate = this.model.pane_mut(pane);
                        pstate.move_cursor(-1);
                        pstate.selection_anchor = Some(pstate.cursor_index);
                    }
                    this.scroll_cursor_into_view(pane, ScrollStrategy::Nearest);
                } else if key == "down" {
                    if m.shift && !is_drives {
                        this.model.pane_mut(pane).shift_move_cursor(1);
                    } else {
                        let pstate = this.model.pane_mut(pane);
                        pstate.move_cursor(1);
                        pstate.selection_anchor = Some(pstate.cursor_index);
                    }
                    this.scroll_cursor_into_view(pane, ScrollStrategy::Nearest);
                } else if key == "home" {
                    if m.shift && !is_drives {
                        this.model.pane_mut(pane).select_range_to(0, false);
                    } else {
                        let pstate = this.model.pane_mut(pane);
                        pstate.cursor_index = 0;
                        pstate.selection_anchor = Some(0);
                    }
                    this.scroll_cursor_into_view(pane, ScrollStrategy::Nearest);
                } else if key == "end" {
                    let last = this.model.pane(pane).visible_len().saturating_sub(1);
                    if m.shift && !is_drives {
                        this.model.pane_mut(pane).select_range_to(last, false);
                    } else {
                        let pstate = this.model.pane_mut(pane);
                        pstate.cursor_index = last;
                        pstate.selection_anchor = Some(last);
                    }
                    this.scroll_cursor_into_view(pane, ScrollStrategy::Nearest);
                } else if key == "pageup" {
                    if m.shift && !is_drives {
                        this.model.pane_mut(pane).shift_move_cursor(-20);
                    } else {
                        let pstate = this.model.pane_mut(pane);
                        pstate.move_cursor(-20);
                        pstate.selection_anchor = Some(pstate.cursor_index);
                    }
                    this.scroll_cursor_into_view(pane, ScrollStrategy::Nearest);
                } else if key == "pagedown" {
                    if m.shift && !is_drives {
                        this.model.pane_mut(pane).shift_move_cursor(20);
                    } else {
                        let pstate = this.model.pane_mut(pane);
                        pstate.move_cursor(20);
                        pstate.selection_anchor = Some(pstate.cursor_index);
                    }
                    this.scroll_cursor_into_view(pane, ScrollStrategy::Nearest);
                } else if key == "space" {
                    if !primary && !m.alt && !this.model.pane(pane).quick_filter().is_empty() {
                        let mut q = this.model.pane(pane).quick_filter().to_string();
                        q.push(' ');
                        this.model.pane_mut(pane).set_quick_filter(q);
                        this.pending_sync_filter = true;
                    } else if !is_drives {
                        let _ = this.model.pane_mut(pane).toggle_select_and_advance();
                        this.scroll_cursor_into_view(pane, ScrollStrategy::Nearest);
                    }
                } else if key == "f2" && m.shift && !primary && !m.alt {
                    this.toggle_dir_compare();
                } else if key == "f2" {
                    if !is_drives {
                        if let Some(entry) = this.model.pane(pane).cursor_entry().cloned() {
                            this.open_rename_modal(pane, &entry, window, cx);
                        }
                    }
                } else if key == "f4" && m.shift {
                    if !is_drives {
                        this.open_new_item_modal(pane, false, window, cx);
                    }
                } else if key == "f5" && !primary && !m.alt {
                    if !is_drives {
                        let srcs = this.model.active_pane().effective_selection();
                        if let Some(dst) = this
                            .model
                            .opposite_pane()
                            .and_then(|p| p.current_path().as_local())
                            .map(PathBuf::from)
                        {
                            this.open_transfer_confirm_modal(
                                TransferKind::Copy,
                                srcs,
                                dst,
                                window,
                                cx,
                            );
                        }
                    }
                } else if key == "f6" && !primary && !m.alt {
                    if !is_drives {
                        let srcs = this.model.active_pane().effective_selection();
                        if let Some(dst) = this
                            .model
                            .opposite_pane()
                            .and_then(|p| p.current_path().as_local())
                            .map(PathBuf::from)
                        {
                            this.open_transfer_confirm_modal(
                                TransferKind::Move,
                                srcs,
                                dst,
                                window,
                                cx,
                            );
                        }
                    }
                } else if primary && !m.shift && !m.alt && key == "m" {
                    if !is_drives {
                        this.open_multi_rename(pane, window, cx);
                    }
                } else if !primary && !m.alt && matches!(key, "numpad+" | "kp_add") {
                    this.open_mask_modal(pane, true, window, cx);
                } else if !primary && !m.alt && matches!(key, "numpad-" | "kp_subtract") {
                    this.open_mask_modal(pane, false, window, cx);
                } else if m.alt && !primary && (key == "=" || key == "+") {
                    this.select_same_extension(pane);
                } else if key == "f7" && !primary && !m.alt {
                    if !is_drives {
                        this.open_new_item_modal(pane, true, window, cx);
                    }
                } else if key == "delete" && !primary && !m.alt {
                    this.delete_selected(m.shift);
                } else if m.alt && key == "left" {
                    this.go_back(pane);
                } else if m.alt && key == "right" {
                    this.go_forward(pane);
                } else if primary && !m.shift && key == "left" {
                    if let Some(target) = this.model.target_pane_for(pane) {
                        if let Some(entry) = this.model.pane(target).cursor_entry().cloned() {
                            if entry.is_dir() {
                                this.navigate_pane(pane, VfsPath::Local(entry.path));
                            }
                        }
                    }
                } else if primary && !m.shift && key == "right" {
                    if let Some(target) = this.model.target_pane_for(pane) {
                        if let Some(entry) = this.model.pane(pane).cursor_entry().cloned() {
                            if entry.is_dir() {
                                this.navigate_pane_background(target, VfsPath::Local(entry.path));
                            }
                        }
                    }
                } else if primary && !m.shift && key == "," {
                    this.open_settings_modal(window, cx);
                } else if primary && key == "f" && !m.shift {
                    this.open_quick_jump(window, cx);
                } else if key == "/" && !primary && !m.alt {
                    let cur_q = this.model.pane(pane).quick_filter().to_string();
                    this.quick_filter_input.update(cx, |s, cx| {
                        s.set_value(cur_q, window, cx);
                        s.focus(window, cx);
                    });
                } else if primary && key == "f" && m.shift {
                    this.open_global_search(window, cx);
                } else if primary && !m.shift && key == "a" {
                    if !is_drives {
                        this.model.pane_mut(pane).select_all();
                    }
                } else if primary && !m.shift && key == "c" {
                    this.copy_or_cut_clipboard(ClipboardOp::Copy);
                } else if primary && !m.shift && key == "x" {
                    this.copy_or_cut_clipboard(ClipboardOp::Cut);
                } else if primary && !m.shift && key == "v" {
                    this.paste_clipboard();
                } else if primary && !m.shift && key == "d" {
                    this.cancel_modal_workers();
                    this.modal_pos = None;
                    this.modal = ActiveModal::Hotlist;
                } else if primary && !m.shift && key == "l" {
                    this.open_address_bar(pane, window, cx);
                } else if primary && key == "r" && !m.shift {
                    this.model.pane_mut(pane).folder_sizes.clear();
                    this.reload_pane(pane);
                } else if primary && key == "r" && m.shift {
                    let idx = this.model.pane(pane).tabs.active_index();
                    if this.model.pane_mut(pane).tabs.click_tab_header(idx) {
                        let state = this.model.pane_mut(pane);
                        state.selected_paths.clear();
                        state.selection_anchor = None;
                        state.pending_cursor_name = None;
                        this.pending_item_click = None;
                        this.pending_sync_filter = true;
                        this.reload_pane(pane);
                        this.sync_watched_dirs();
                        this.persist_state();
                    }
                } else if primary && !m.shift && key == "u" {
                    this.swap_active_with_target();
                } else if primary && m.shift && key == "m" {
                    this.model.toggle_maximize(pane);
                    this.persist_state();
                } else if primary && !m.shift && !m.alt && matches!(key, "1" | "2" | "3" | "4") {
                    let slot = match key {
                        "1" => PaneId::SLOT_1,
                        "2" => PaneId::SLOT_2,
                        "3" => PaneId::SLOT_3,
                        _ => PaneId::SLOT_4,
                    };
                    if this.focus_pane(slot) && this.model.maximized.is_some() {
                        this.persist_state();
                    }
                } else if primary && (key == "=" || key == "+") {
                    if let Some(target) = this.model.target_pane_for(pane) {
                        let cur = this.model.active_pane().current_path().clone();
                        this.navigate_pane_background(target, cur);
                    }
                } else if primary && !m.shift && key == "h" {
                    let v = !this.config.show_hidden;
                    this.config.show_hidden = v;
                    for ps in this.model.panes.values_mut() {
                        ps.show_hidden = v;
                    }
                    this.reload_visible_panes();
                    this.persist_state();
                } else if primary && key == "t" && !m.shift {
                    let p = this.model.pane(pane).current_path().clone();
                    let state = this.model.pane_mut(pane);
                    state.tabs.open_tab(p, true);
                    state.selected_paths.clear();
                    state.selection_anchor = None;
                    state.pending_cursor_name = None;
                    this.pending_item_click = None;
                    this.pending_sync_filter = true;
                    this.reload_pane(pane);
                    this.persist_state();
                } else if primary && key == "t" && m.shift {
                    if this.model.pane_mut(pane).tabs.reopen_closed_tab().is_some() {
                        let state = this.model.pane_mut(pane);
                        state.selected_paths.clear();
                        state.selection_anchor = None;
                        state.pending_cursor_name = None;
                        this.pending_item_click = None;
                        this.pending_sync_filter = true;
                        this.reload_pane(pane);
                        this.sync_watched_dirs();
                        this.persist_state();
                    }
                } else if primary && !m.shift && key == "w" {
                    let idx = this.model.pane(pane).tabs.active_index();
                    this.request_close_tab(pane, idx);
                } else if (!primary && !m.alt) || is_altgr {
                    if let Some(ch) = ev.keystroke.key_char.as_deref() {
                        if !ch.is_empty() && !ch.chars().any(|c| c.is_control()) {
                            let mut q = this.model.pane(pane).quick_filter().to_string();
                            q.push_str(ch);
                            this.model.pane_mut(pane).set_quick_filter(q);
                            this.pending_sync_filter = true;
                        }
                    }
                }
                cx.notify();
            }))
            .child(toolbar)
            .child(body)
            .child(status_bar)
            .when_some(tx_float_bar, |d, b| d.child(b))
            .when_some(toast_el, |d, t| d.child(t))
            .when_some(modal, |d, m| d.child(m))
            .when_some(tc_modal, |d, m| d.child(m))
    }
}
