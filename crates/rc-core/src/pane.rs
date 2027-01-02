use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use rc_vfs::{split_name_ext, FileEntry, VfsPath};
use serde::{Deserialize, Serialize};

use crate::config::{Locale, SplitLayout};
use crate::i18n::{t, TextKey};
use crate::sort_filter::{sort_entries_with_sizes, QuickFilter, SortSpec};
use crate::tabs::{PaneTabManager, TabId};

pub const MIN_SPLIT_RATIO: f32 = 0.15;
pub const MAX_SPLIT_RATIO: f32 = 0.85;
const MAX_TREE_DEPTH: usize = 4;

/// Logical pane slot identifier (`0..=3` for presets; extensible for future free splits).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PaneId(pub u32);

impl PaneId {
    pub const SLOT_1: Self = Self(0);
    pub const SLOT_2: Self = Self(1);
    pub const SLOT_3: Self = Self(2);
    pub const SLOT_4: Self = Self(3);

    /// 1-based slot number displayed in UI badges (`#1`..`#4`).
    pub fn display_number(self) -> u32 {
        self.0 + 1
    }

    /// String map key safe for TOML tables (`"0"`, `"1"`, ...).
    pub fn as_key(self) -> String {
        self.0.to_string()
    }

    /// Parse a TOML table key back into a `PaneId`.
    pub fn from_key(key: &str) -> Option<Self> {
        key.parse::<u32>().ok().map(Self)
    }
}

/// Split axis using layout direction (matching CSS Flexbox `flex_row` / `flex_col`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SplitDir {
    /// Side by side (`first` on left, `second` on right, vertical divider bar).
    Row,
    /// Stacked (`first` on top, `second` on bottom, horizontal divider bar).
    Column,
}

/// Supported v1 multi-pane layout presets.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
#[serde(rename_all = "snake_case")]
pub enum LayoutPreset {
    /// `#1 | #2`
    #[default]
    DualColumns,
    /// `#1 / #2`
    DualRows,
    /// `(#1 | #2) / #3`
    Top2Bottom1,
    /// `#1 / (#2 | #3)`
    Top1Bottom2,
    /// `(#1 | #2) / (#3 | #4)`
    Quad,
}

impl LayoutPreset {
    pub const ALL: [Self; 5] = [
        Self::DualColumns,
        Self::DualRows,
        Self::Top2Bottom1,
        Self::Top1Bottom2,
        Self::Quad,
    ];

    pub fn from_legacy_split(split: SplitLayout) -> (Self, Option<PaneId>) {
        match split {
            SplitLayout::Vertical => (Self::DualColumns, None),
            SplitLayout::Horizontal => (Self::DualRows, None),
            SplitLayout::Single => (Self::DualColumns, Some(PaneId::SLOT_1)),
        }
    }

    pub fn pane_count(self) -> usize {
        match self {
            Self::DualColumns | Self::DualRows => 2,
            Self::Top2Bottom1 | Self::Top1Bottom2 => 3,
            Self::Quad => 4,
        }
    }

    pub fn as_key(self) -> &'static str {
        match self {
            Self::DualColumns => "dual_columns",
            Self::DualRows => "dual_rows",
            Self::Top2Bottom1 => "top2_bottom1",
            Self::Top1Bottom2 => "top1_bottom2",
            Self::Quad => "quad",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "dual_columns" => Some(Self::DualColumns),
            "dual_rows" => Some(Self::DualRows),
            "top2_bottom1" => Some(Self::Top2Bottom1),
            "top1_bottom2" => Some(Self::Top1Bottom2),
            "quad" => Some(Self::Quad),
            _ => None,
        }
    }
}

/// Recursive binary split tree describing pane arrangement and per-divider ratios.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PaneNode {
    Leaf {
        pane: PaneId,
    },
    Split {
        id: u32,
        dir: SplitDir,
        ratio: f32,
        first: Box<PaneNode>,
        second: Box<PaneNode>,
    },
}

pub fn clamp_split_ratio(ratio: f32) -> f32 {
    if ratio.is_finite() {
        ratio.clamp(MIN_SPLIT_RATIO, MAX_SPLIT_RATIO)
    } else {
        0.5
    }
}

impl PaneNode {
    pub fn leaf(pane: PaneId) -> Self {
        Self::Leaf { pane }
    }

    pub fn split(id: u32, dir: SplitDir, ratio: f32, first: Self, second: Self) -> Self {
        Self::Split {
            id,
            dir,
            ratio: clamp_split_ratio(ratio),
            first: Box::new(first),
            second: Box::new(second),
        }
    }

    pub fn from_preset(preset: LayoutPreset) -> Self {
        match preset {
            LayoutPreset::DualColumns => Self::split(
                1,
                SplitDir::Row,
                0.5,
                Self::leaf(PaneId::SLOT_1),
                Self::leaf(PaneId::SLOT_2),
            ),
            LayoutPreset::DualRows => Self::split(
                1,
                SplitDir::Column,
                0.5,
                Self::leaf(PaneId::SLOT_1),
                Self::leaf(PaneId::SLOT_2),
            ),
            LayoutPreset::Top2Bottom1 => Self::split(
                1,
                SplitDir::Column,
                0.5,
                Self::split(
                    2,
                    SplitDir::Row,
                    0.5,
                    Self::leaf(PaneId::SLOT_1),
                    Self::leaf(PaneId::SLOT_2),
                ),
                Self::leaf(PaneId::SLOT_3),
            ),
            LayoutPreset::Top1Bottom2 => Self::split(
                1,
                SplitDir::Column,
                0.5,
                Self::leaf(PaneId::SLOT_1),
                Self::split(
                    2,
                    SplitDir::Row,
                    0.5,
                    Self::leaf(PaneId::SLOT_2),
                    Self::leaf(PaneId::SLOT_3),
                ),
            ),
            LayoutPreset::Quad => Self::split(
                1,
                SplitDir::Column,
                0.5,
                Self::split(
                    2,
                    SplitDir::Row,
                    0.5,
                    Self::leaf(PaneId::SLOT_1),
                    Self::leaf(PaneId::SLOT_2),
                ),
                Self::split(
                    3,
                    SplitDir::Row,
                    0.5,
                    Self::leaf(PaneId::SLOT_3),
                    Self::leaf(PaneId::SLOT_4),
                ),
            ),
        }
    }

    /// Return leaf pane IDs in pre-order (natural visual reading order).
    pub fn visible_panes(&self) -> Vec<PaneId> {
        let mut out = Vec::new();
        self.collect_leaves(&mut out);
        out
    }

    fn collect_leaves(&self, out: &mut Vec<PaneId>) {
        match self {
            Self::Leaf { pane } => out.push(*pane),
            Self::Split { first, second, .. } => {
                first.collect_leaves(out);
                second.collect_leaves(out);
            }
        }
    }

    /// Return all split divider IDs present in this tree.
    pub fn split_ids(&self) -> Vec<u32> {
        let mut out = Vec::new();
        self.collect_split_ids(&mut out);
        out
    }

    fn collect_split_ids(&self, out: &mut Vec<u32>) {
        match self {
            Self::Leaf { .. } => {}
            Self::Split {
                id, first, second, ..
            } => {
                out.push(*id);
                first.collect_split_ids(out);
                second.collect_split_ids(out);
            }
        }
    }

    pub fn ratio_of(&self, split_id: u32) -> Option<f32> {
        match self {
            Self::Leaf { .. } => None,
            Self::Split {
                id,
                ratio,
                first,
                second,
                ..
            } => {
                if *id == split_id {
                    Some(*ratio)
                } else {
                    first
                        .ratio_of(split_id)
                        .or_else(|| second.ratio_of(split_id))
                }
            }
        }
    }

    pub fn set_ratio(&mut self, split_id: u32, new_ratio: f32) -> bool {
        match self {
            Self::Leaf { .. } => false,
            Self::Split {
                id,
                ratio,
                first,
                second,
                ..
            } => {
                if *id == split_id {
                    *ratio = clamp_split_ratio(new_ratio);
                    true
                } else {
                    first.set_ratio(split_id, new_ratio) || second.set_ratio(split_id, new_ratio)
                }
            }
        }
    }

    pub fn clamp_ratios(&mut self) {
        match self {
            Self::Leaf { .. } => {}
            Self::Split {
                ratio,
                first,
                second,
                ..
            } => {
                *ratio = clamp_split_ratio(*ratio);
                first.clamp_ratios();
                second.clamp_ratios();
            }
        }
    }

    /// Detect which preset matches the shape and leaf IDs of this tree, ignoring ratios.
    pub fn detect_preset(&self) -> Option<LayoutPreset> {
        LayoutPreset::ALL.into_iter().find(|&preset| {
            let template = Self::from_preset(preset);
            self.same_topology(&template)
        })
    }

    fn same_topology(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Leaf { pane: a }, Self::Leaf { pane: b }) => a == b,
            (
                Self::Split {
                    dir: da,
                    first: fa,
                    second: sa,
                    ..
                },
                Self::Split {
                    dir: db,
                    first: fb,
                    second: sb,
                    ..
                },
            ) => da == db && fa.same_topology(fb) && sa.same_topology(sb),
            _ => false,
        }
    }

    /// Validate structural invariants: unique leaves, unique split IDs, non-empty, bounded depth.
    pub fn validate(&self) -> bool {
        let mut seen_panes = HashSet::new();
        let mut seen_splits = HashSet::new();
        let ok = self.validate_inner(0, &mut seen_panes, &mut seen_splits);
        ok && !seen_panes.is_empty()
    }

    fn validate_inner(
        &self,
        depth: usize,
        seen_panes: &mut HashSet<PaneId>,
        seen_splits: &mut HashSet<u32>,
    ) -> bool {
        if depth > MAX_TREE_DEPTH {
            return false;
        }
        match self {
            Self::Leaf { pane } => seen_panes.insert(*pane),
            Self::Split {
                id, first, second, ..
            } => {
                if !seen_splits.insert(*id) {
                    return false;
                }
                first.validate_inner(depth + 1, seen_panes, seen_splits)
                    && second.validate_inner(depth + 1, seen_panes, seen_splits)
            }
        }
    }

    /// Ensure the tree is structurally valid and ratios are clamped; fall back to `DualColumns` if corrupt.
    pub fn sanitize(mut self) -> Self {
        if !self.validate() {
            tracing::warn!("invalid pane layout tree detected; falling back to DualColumns");
            return Self::from_preset(LayoutPreset::DualColumns);
        }
        self.clamp_ratios();
        self
    }
}

impl Default for PaneNode {
    fn default() -> Self {
        Self::from_preset(LayoutPreset::DualColumns)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DropTargetKind {
    EmptyArea,
    Subfolder(PathBuf),
    TabHeader(TabId),
    Breadcrumb(PathBuf),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DragModifiers {
    pub shift: bool,
    pub ctrl: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragButton {
    Left,
    Right,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DropIntent {
    Copy(PathBuf),
    Move(PathBuf),
    ContextMenu(PathBuf),
    Ignored,
}

/// Resolve the confirmed drag-and-drop semantics:
/// - Right-drag -> always ContextMenu
/// - Same-pane onto subfolder -> Move by default (`Ctrl` -> Copy)
/// - Same-pane onto empty area -> Ignored
/// - Cross-pane -> Copy by default (`Shift` -> Move)
pub fn resolve_drop_intent(
    source_pane: PaneId,
    target_pane: PaneId,
    target_dir: PathBuf,
    target_kind: &DropTargetKind,
    button: DragButton,
    mods: DragModifiers,
) -> DropIntent {
    if source_pane == target_pane && matches!(target_kind, DropTargetKind::EmptyArea) {
        return DropIntent::Ignored;
    }
    if button == DragButton::Right {
        return DropIntent::ContextMenu(target_dir);
    }
    if source_pane == target_pane {
        if mods.ctrl {
            DropIntent::Copy(target_dir)
        } else {
            DropIntent::Move(target_dir)
        }
    } else if mods.shift {
        DropIntent::Move(target_dir)
    } else {
        DropIntent::Copy(target_dir)
    }
}

/// Generate a collision-free same-directory copy name (`foo - 副本.txt` / `foo - Copy.txt`).
pub fn generate_copy_name(dir: &Path, original_name: &str, is_dir: bool, locale: Locale) -> String {
    let suffix = t(locale, TextKey::CopySuffix);
    let (stem, ext) = split_name_ext(original_name, is_dir);
    let fmt_candidate = |n: usize| -> String {
        let base = if n == 1 {
            format!("{stem} - {suffix}")
        } else {
            format!("{stem} - {suffix} ({n})")
        };
        if ext.is_empty() {
            base
        } else {
            format!("{base}.{ext}")
        }
    };

    for n in 1..=10_000 {
        let candidate = fmt_candidate(n);
        let full = dir.join(&candidate);
        if std::fs::symlink_metadata(rc_vfs::normalize_long_path(&full)).is_err() {
            return candidate;
        }
    }
    fmt_candidate(10_001)
}

#[derive(Debug, Clone)]
pub struct PaneState {
    pub tabs: PaneTabManager,
    pub entries: Vec<FileEntry>,
    pub visible_indices: Vec<usize>,
    /// Keyboard cursor row within `visible_indices` (separated from `selected_paths`).
    pub cursor_index: usize,
    pub selection_anchor: Option<usize>,
    pub selected_paths: HashSet<PathBuf>,
    pub sort_spec: SortSpec,
    pub show_hidden: bool,
    pub folder_sizes: HashMap<PathBuf, u64>,
    /// Remembers the last visited local directory per drive/filesystem root label.
    pub last_path_per_drive: HashMap<String, PathBuf>,
    pub pending_cursor_name: Option<String>,
    pub is_loading: bool,
    pub last_error: Option<String>,
}

impl PaneState {
    pub fn new(tabs: PaneTabManager, sort_spec: SortSpec, show_hidden: bool) -> Self {
        let mut last_path_per_drive = HashMap::new();
        if let Some(p) = tabs.active_tab().current_path.as_local() {
            let label = crate::tabs::drive_root_label(p);
            last_path_per_drive.insert(label, p.to_path_buf());
        }
        Self {
            tabs,
            entries: Vec::new(),
            visible_indices: Vec::new(),
            cursor_index: 0,
            selection_anchor: None,
            selected_paths: HashSet::new(),
            sort_spec,
            show_hidden,
            folder_sizes: HashMap::new(),
            last_path_per_drive,
            pending_cursor_name: None,
            is_loading: false,
            last_error: None,
        }
    }

    pub fn remember_drive_path(&mut self, path: &Path) {
        let label = crate::tabs::drive_root_label(path);
        if !label.is_empty() {
            self.last_path_per_drive.insert(label, path.to_path_buf());
        }
    }

    /// Resolve the destination directory when clicking a drive root:
    /// - Same drive as currently active -> jump straight to the drive root.
    /// - Different drive -> prefer opposite pane's path on that drive, else this pane's
    ///   last visited directory on that drive, else the drive root itself.
    pub fn resolve_drive_switch_target(
        &self,
        clicked_root: &Path,
        other_pane_path: Option<&Path>,
    ) -> PathBuf {
        let target_label = crate::tabs::drive_root_label(clicked_root);
        let cur_label = self
            .current_path()
            .as_local()
            .map(crate::tabs::drive_root_label);
        if cur_label.as_deref() == Some(target_label.as_str()) {
            return clicked_root.to_path_buf();
        }
        if let Some(other) = other_pane_path {
            if crate::tabs::drive_root_label(other) == target_label {
                return other.to_path_buf();
            }
        }
        if let Some(prev) = self.last_path_per_drive.get(&target_label) {
            return prev.clone();
        }
        clicked_root.to_path_buf()
    }

    pub fn current_path(&self) -> &VfsPath {
        &self.tabs.active_tab().current_path
    }

    pub fn set_entries(&mut self, entries: Vec<FileEntry>) {
        self.set_entries_with_locale(entries, Locale::ZhCn);
    }

    pub fn set_entries_with_locale(&mut self, mut entries: Vec<FileEntry>, locale: Locale) {
        let current_path = self.cursor_entry().map(|e| e.path.clone());
        let current_name = self.cursor_entry().map(|e| e.name.clone());
        sort_entries_with_sizes(&mut entries, &self.sort_spec, &self.folder_sizes, locale);
        self.entries = entries;
        if self.selected_paths.len() > 8 {
            let valid: HashSet<&Path> = self.entries.iter().map(|e| e.path.as_path()).collect();
            self.selected_paths.retain(|p| valid.contains(p.as_path()));
        } else {
            self.selected_paths
                .retain(|p| self.entries.iter().any(|e| &e.path == p));
        }
        self.selection_anchor = None;
        self.rebuild_visible_indices();

        if let Some(target_name) = self.pending_cursor_name.take() {
            if let Some(pos) = self
                .visible_indices
                .iter()
                .position(|&idx| self.entries[idx].name == target_name)
            {
                self.cursor_index = pos;
                return;
            }
        }
        if let Some(target_path) = current_path {
            if let Some(pos) = self
                .visible_indices
                .iter()
                .position(|&idx| self.entries[idx].path == target_path)
            {
                self.cursor_index = pos;
                return;
            }
        }
        if let Some(target_name) = current_name {
            if let Some(pos) = self
                .visible_indices
                .iter()
                .position(|&idx| self.entries[idx].name == target_name)
            {
                self.cursor_index = pos;
                return;
            }
        }
        if self.visible_indices.is_empty() {
            self.cursor_index = 0;
        } else {
            self.cursor_index = self.cursor_index.min(self.visible_indices.len() - 1);
        }
    }

    pub fn quick_filter(&self) -> &str {
        &self.tabs.active_tab().quick_filter
    }

    pub fn set_quick_filter(&mut self, query: String) {
        self.tabs.active_tab_mut().quick_filter = query;
        self.selection_anchor = None;
        self.rebuild_visible_indices();
        self.cursor_index = 0;
    }

    pub fn clear_quick_filter(&mut self) {
        self.tabs.active_tab_mut().quick_filter.clear();
        self.selection_anchor = None;
        self.rebuild_visible_indices();
    }

    pub fn resort(&mut self, sort_spec: SortSpec) {
        self.resort_with_locale(sort_spec, Locale::ZhCn);
    }

    pub fn resort_with_locale(&mut self, sort_spec: SortSpec, locale: Locale) {
        self.sort_spec = sort_spec;
        let current_path = self.cursor_entry().map(|e| e.path.clone());
        let current_name = self.cursor_entry().map(|e| e.name.clone());
        sort_entries_with_sizes(
            &mut self.entries,
            &self.sort_spec,
            &self.folder_sizes,
            locale,
        );
        self.selection_anchor = None;
        self.rebuild_visible_indices();
        if let Some(target_path) = current_path {
            if let Some(pos) = self
                .visible_indices
                .iter()
                .position(|&idx| self.entries[idx].path == target_path)
            {
                self.cursor_index = pos;
                return;
            }
        }
        if let Some(name) = current_name {
            if let Some(pos) = self
                .visible_indices
                .iter()
                .position(|&idx| self.entries[idx].name == name)
            {
                self.cursor_index = pos;
            }
        }
    }

    pub fn rebuild_visible_indices(&mut self) {
        let qf = self.tabs.active_tab().quick_filter.clone();
        self.visible_indices = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                (self.show_hidden || !e.is_hidden()) && QuickFilter::matches(&e.name, &qf)
            })
            .map(|(i, _)| i)
            .collect();
    }

    pub fn visible_entries(&self) -> impl Iterator<Item = &FileEntry> {
        self.visible_indices.iter().map(|&idx| &self.entries[idx])
    }

    pub fn visible_len(&self) -> usize {
        self.visible_indices.len()
    }

    pub fn cursor_entry(&self) -> Option<&FileEntry> {
        let &raw_idx = self.visible_indices.get(self.cursor_index)?;
        self.entries.get(raw_idx)
    }

    pub fn move_cursor(&mut self, delta: isize) {
        if self.visible_indices.is_empty() {
            self.cursor_index = 0;
            return;
        }
        let max = (self.visible_indices.len() - 1) as isize;
        self.cursor_index = (self.cursor_index as isize)
            .saturating_add(delta)
            .clamp(0, max) as usize;
    }

    /// Spacebar behavior: toggle selection on cursor item and advance cursor (returns toggled dir if size needed).
    pub fn toggle_select_and_advance(&mut self) -> Option<PathBuf> {
        let entry = self.cursor_entry()?.clone();
        let dir_to_measure = if self.selected_paths.contains(&entry.path) {
            self.selected_paths.remove(&entry.path);
            None
        } else {
            self.selected_paths.insert(entry.path.clone());
            if entry.is_dir() {
                Some(entry.path.clone())
            } else {
                None
            }
        };
        self.move_cursor(1);
        dir_to_measure
    }

    pub fn clear_selection(&mut self) {
        self.selection_anchor = None;
        self.selected_paths.clear();
    }

    pub fn select_range_to(&mut self, target_idx: usize, keep_existing: bool) {
        if self.visible_indices.is_empty() {
            return;
        }
        let max_idx = self.visible_indices.len() - 1;
        let target = target_idx.min(max_idx);
        let anchor = self
            .selection_anchor
            .unwrap_or(self.cursor_index)
            .min(max_idx);
        self.selection_anchor = Some(anchor);
        if !keep_existing {
            self.selected_paths.clear();
        }
        let (lo, hi) = (anchor.min(target), anchor.max(target));
        for i in lo..=hi {
            self.selected_paths
                .insert(self.entries[self.visible_indices[i]].path.clone());
        }
        self.cursor_index = target;
    }

    pub fn shift_move_cursor(&mut self, delta: isize) {
        if self.visible_indices.is_empty() {
            return;
        }
        if self.selection_anchor.is_none() {
            self.selection_anchor = Some(self.cursor_index);
        }
        let max = (self.visible_indices.len() - 1) as isize;
        let target = (self.cursor_index as isize)
            .saturating_add(delta)
            .clamp(0, max) as usize;
        self.select_range_to(target, false);
    }

    pub fn selected_stats(&self) -> (usize, u64) {
        let mut count = 0usize;
        let mut total_bytes = 0u64;
        for entry in self.visible_entries() {
            if self.selected_paths.contains(&entry.path) {
                count += 1;
                let item_bytes = if entry.is_dir() {
                    self.folder_sizes.get(&entry.path).copied().unwrap_or(0)
                } else {
                    entry.size
                };
                total_bytes = total_bytes.saturating_add(item_bytes);
            }
        }
        (count, total_bytes)
    }

    pub fn select_all(&mut self) {
        for &idx in &self.visible_indices {
            self.selected_paths.insert(self.entries[idx].path.clone());
        }
    }

    /// Return explicitly selected paths in visible order (empty when nothing is selected).
    pub fn explicit_selection_in_order(&self) -> Vec<PathBuf> {
        if self.selected_paths.is_empty() {
            return Vec::new();
        }
        self.visible_indices
            .iter()
            .filter_map(|&idx| {
                let p = &self.entries[idx].path;
                self.selected_paths.contains(p).then(|| p.clone())
            })
            .collect()
    }

    /// TC contract: operate on visible checked selection if non-empty, else fall back to cursor item.
    pub fn effective_selection(&self) -> Vec<PathBuf> {
        let visible = self.explicit_selection_in_order();
        if !visible.is_empty() {
            visible
        } else if let Some(entry) = self.cursor_entry() {
            vec![entry.path.clone()]
        } else {
            Vec::new()
        }
    }

    pub fn navigate_up_with_restore(&mut self) -> Option<VfsPath> {
        let (target, child_name) = self.tabs.navigate_up()?;
        self.pending_cursor_name = Some(child_name);
        self.clear_quick_filter();
        self.selection_anchor = None;
        self.selected_paths.clear();
        Some(target)
    }
}

#[derive(Debug, Clone)]
pub struct PaneTreeModel {
    /// All pane states, including dormant panes kept alive when switching to a smaller preset.
    pub panes: BTreeMap<PaneId, PaneState>,
    /// Binary split tree defining the active layout arrangement and per-divider ratios.
    pub root: PaneNode,
    /// Active layout preset corresponding to `root`.
    pub preset: LayoutPreset,
    /// Currently focused pane (guaranteed to exist in `panes` and `root.visible_panes()`).
    pub active: PaneId,
    /// Most recently focused other pane (target for F5/F6/Ctrl+=/Ctrl+U/open-in-other).
    pub last_active: Option<PaneId>,
    /// Temporary single-pane maximize state; preserves `root` untouched.
    pub maximized: Option<PaneId>,
}

impl PaneTreeModel {
    pub fn new_dual(slot1: PaneState, slot2: PaneState, split: SplitLayout) -> Self {
        let (preset, maximized) = LayoutPreset::from_legacy_split(split);
        let root = PaneNode::from_preset(preset);
        let mut panes = BTreeMap::new();
        panes.insert(PaneId::SLOT_1, slot1);
        panes.insert(PaneId::SLOT_2, slot2);
        Self {
            panes,
            root,
            preset,
            active: PaneId::SLOT_1,
            last_active: Some(PaneId::SLOT_2),
            maximized,
        }
    }

    pub fn new_from_layout(
        mut panes: BTreeMap<PaneId, PaneState>,
        root: PaneNode,
        preset: LayoutPreset,
        active: PaneId,
        last_active: Option<PaneId>,
        maximized: Option<PaneId>,
        mut make_pane: impl FnMut(PaneId) -> PaneState,
    ) -> Self {
        let (root, resolved_preset) = if root.validate() {
            let mut r = root;
            r.clamp_ratios();
            let p = r.detect_preset().unwrap_or(preset);
            (r, p)
        } else {
            tracing::warn!(
                ?preset,
                "invalid pane layout tree detected; falling back to configured preset"
            );
            (PaneNode::from_preset(preset), preset)
        };
        let tree_leaves = root.visible_panes();
        for id in &tree_leaves {
            panes.entry(*id).or_insert_with(|| make_pane(*id));
        }
        let active = if tree_leaves.contains(&active) {
            active
        } else {
            tree_leaves[0]
        };
        let maximized = maximized.filter(|p| tree_leaves.contains(p));
        let mut model = Self {
            panes,
            root,
            preset: resolved_preset,
            active,
            last_active,
            maximized,
        };
        model.reconcile_last_active();
        model
    }

    fn reconcile_last_active(&mut self) {
        let leaves = self.root.visible_panes();
        let valid = self.last_active.is_some_and(|p| {
            p != self.active && leaves.contains(&p) && self.panes.contains_key(&p)
        });
        if !valid {
            self.last_active = leaves.into_iter().find(|&p| p != self.active);
        }
    }

    /// Panes currently rendered on screen (single item when `maximized` is active).
    pub fn visible_panes(&self) -> Vec<PaneId> {
        if let Some(p) = self.maximized {
            if self.panes.contains_key(&p) {
                return vec![p];
            }
        }
        self.root.visible_panes()
    }

    /// All panes belonging to the underlying layout tree (even if temporarily hidden by `maximized`).
    pub fn tree_panes(&self) -> Vec<PaneId> {
        self.root.visible_panes()
    }

    /// All panes retained in memory (visible + dormant).
    pub fn all_pane_ids(&self) -> Vec<PaneId> {
        self.panes.keys().copied().collect()
    }

    pub fn pane(&self, id: PaneId) -> &PaneState {
        self.panes
            .get(&id)
            .expect("PaneId must exist in PaneTreeModel")
    }

    pub fn pane_mut(&mut self, id: PaneId) -> &mut PaneState {
        self.panes
            .get_mut(&id)
            .expect("PaneId must exist in PaneTreeModel")
    }

    pub fn try_pane(&self, id: PaneId) -> Option<&PaneState> {
        self.panes.get(&id)
    }

    pub fn try_pane_mut(&mut self, id: PaneId) -> Option<&mut PaneState> {
        self.panes.get_mut(&id)
    }

    pub fn active_pane(&self) -> &PaneState {
        self.pane(self.active)
    }

    pub fn active_pane_mut(&mut self) -> &mut PaneState {
        self.pane_mut(self.active)
    }

    /// Move focus to `pane`, updating `last_active` when focus genuinely changes.
    pub fn set_active(&mut self, pane: PaneId) -> bool {
        if pane == self.active || !self.panes.contains_key(&pane) {
            return false;
        }
        if !self.root.visible_panes().contains(&pane) {
            return false;
        }
        self.last_active = Some(self.active);
        self.active = pane;
        if self.maximized.is_some() {
            self.maximized = Some(pane);
        }
        true
    }

    /// Resolve the destination pane for `active` (F5/F6/Ctrl+=/Ctrl+U).
    /// Prefers `last_active` when it is still in the layout tree; otherwise falls back to
    /// the next pane in pre-order (wrapping around). Works even while maximized so single-pane
    /// F5/F6 continues to target the previous pane.
    pub fn target_pane(&self) -> Option<PaneId> {
        let leaves = self.root.visible_panes();
        if leaves.len() <= 1 {
            return None;
        }
        if let Some(prev) = self.last_active {
            if prev != self.active && leaves.contains(&prev) && self.panes.contains_key(&prev) {
                return Some(prev);
            }
        }
        let pos = leaves.iter().position(|&p| p == self.active).unwrap_or(0);
        let next = leaves[(pos + 1) % leaves.len()];
        (next != self.active).then_some(next)
    }

    /// Resolve the target pane relative to an explicit `source` pane (e.g., right-click menu).
    pub fn target_pane_for(&self, source: PaneId) -> Option<PaneId> {
        if source == self.active {
            return self.target_pane();
        }
        let leaves = self.root.visible_panes();
        if leaves.len() <= 1 {
            return None;
        }
        if leaves.contains(&self.active) && self.panes.contains_key(&self.active) {
            return Some(self.active);
        }
        let pos = leaves.iter().position(|&p| p == source).unwrap_or(0);
        let next = leaves[(pos + 1) % leaves.len()];
        (next != source).then_some(next)
    }

    pub fn opposite_pane(&self) -> Option<&PaneState> {
        self.target_pane().and_then(|id| self.panes.get(&id))
    }

    pub fn switch_active(&mut self) {
        self.cycle_active(1);
    }

    pub fn cycle_active(&mut self, delta: isize) {
        let leaves = self.root.visible_panes();
        if leaves.len() <= 1 {
            return;
        }
        let pos = leaves.iter().position(|&p| p == self.active).unwrap_or(0) as isize;
        let len = leaves.len() as isize;
        let next_idx = (pos + delta).rem_euclid(len) as usize;
        let next = leaves[next_idx];
        self.set_active(next);
    }

    /// Swap the `PaneState` of `active` and `target_pane()`, leaving the layout tree untouched.
    pub fn swap_active_with_target(&mut self) -> Option<(PaneId, PaneId)> {
        let a = self.active;
        let b = self.target_pane()?;
        let pa = self.panes.remove(&a)?;
        let pb = self.panes.remove(&b)?;
        self.panes.insert(a, pb);
        self.panes.insert(b, pa);
        Some((a, b))
    }

    /// Switch to a layout preset, lazily initializing newly exposed pane slots and keeping
    /// any hidden panes dormant in `self.panes` so their tabs and history are never lost.
    /// Returns the list of newly created `PaneId`s.
    pub fn apply_preset(
        &mut self,
        preset: LayoutPreset,
        tree_override: Option<PaneNode>,
        mut make_pane: impl FnMut(PaneId) -> PaneState,
    ) -> Vec<PaneId> {
        let tree = match tree_override {
            Some(t) => {
                let s = t.sanitize();
                if s.detect_preset() == Some(preset) {
                    s
                } else {
                    PaneNode::from_preset(preset)
                }
            }
            None => PaneNode::from_preset(preset),
        };
        let leaves = tree.visible_panes();
        let mut created = Vec::new();
        for &id in &leaves {
            if let std::collections::btree_map::Entry::Vacant(e) = self.panes.entry(id) {
                e.insert(make_pane(id));
                created.push(id);
            }
        }
        self.root = tree;
        self.preset = preset;
        self.maximized = None;
        if !leaves.contains(&self.active) {
            self.active = leaves[0];
        }
        self.reconcile_last_active();
        created
    }

    pub fn toggle_maximize(&mut self, pane: PaneId) -> bool {
        if self.maximized == Some(pane) {
            self.maximized = None;
            false
        } else if self.root.visible_panes().contains(&pane) && self.panes.contains_key(&pane) {
            if pane != self.active {
                self.set_active(pane);
            }
            self.maximized = Some(pane);
            true
        } else {
            false
        }
    }

    pub fn set_maximized(&mut self, pane: Option<PaneId>) {
        match pane {
            Some(p) if self.root.visible_panes().contains(&p) && self.panes.contains_key(&p) => {
                if p != self.active {
                    self.set_active(p);
                }
                self.maximized = Some(p);
            }
            _ => {
                self.maximized = None;
            }
        }
    }

    /// Cycle through the 5 v1 layout presets (leaving maximize when invoked).
    pub fn cycle_preset(&mut self, make_pane: impl FnMut(PaneId) -> PaneState) -> Vec<PaneId> {
        let idx = LayoutPreset::ALL
            .iter()
            .position(|&p| p == self.preset)
            .unwrap_or(0);
        let next = LayoutPreset::ALL[(idx + 1) % LayoutPreset::ALL.len()];
        self.apply_preset(next, None, make_pane)
    }
}

/// Build the clickable breadcrumb segments of a local path.
///
/// On Windows the `Prefix("C:")` + `RootDir("\\")` pair is merged into a single
/// `C:\` segment so clicking the drive root never navigates to the relative
/// path `C:`. Shared by the address bar view and by the drag-and-drop
/// hit-testing so both agree on the segment list.
pub fn breadcrumb_segments(path: &Path) -> Vec<(String, PathBuf)> {
    use std::path::Component;

    let mut segments: Vec<(String, PathBuf)> = Vec::new();
    let mut acc = PathBuf::new();
    let mut comps = path.components().peekable();
    while let Some(comp) = comps.next() {
        match comp {
            Component::Prefix(p) => {
                acc.push(p.as_os_str());
                let mut label = p.as_os_str().to_string_lossy().into_owned();
                if let Some(Component::RootDir) = comps.peek() {
                    if let Some(root) = comps.next() {
                        acc.push(root.as_os_str());
                        label.push_str(&root.as_os_str().to_string_lossy());
                    }
                }
                segments.push((label, acc.clone()));
            }
            other => {
                acc.push(other.as_os_str());
                let label = other.as_os_str().to_string_lossy().into_owned();
                let label = if label.is_empty() { "/".into() } else { label };
                segments.push((label, acc.clone()));
            }
        }
    }
    segments
}

/// Collapse deep breadcrumb segments so the drive/root and trailing current directories remain visible.
///
/// Returns `(ellipsis_jump_path, visible_segments)`: when collapsed, `visible_segments[0]` is the root
/// segment and `visible_segments[1..]` are the trailing segments; `ellipsis_jump_path` points to the
/// parent directory just before the kept tail so clicking `…` navigates up cleanly.
pub fn collapse_breadcrumb_segments(
    segs: &[(String, PathBuf)],
    max_visible: usize,
) -> (Option<PathBuf>, Vec<(String, PathBuf)>) {
    if max_visible == 0 || segs.len() <= max_visible {
        return (None, segs.to_vec());
    }
    if max_visible == 1 {
        let last = segs.last().unwrap().clone();
        let jump = segs.get(segs.len() - 2).map(|s| s.1.clone());
        return (jump, vec![last]);
    }
    let tail_count = max_visible.saturating_sub(1);
    let tail_start = segs.len().saturating_sub(tail_count);
    if tail_start <= 1 {
        return (None, segs.to_vec());
    }
    let jump_path = segs[tail_start - 1].1.clone();
    let mut visible = Vec::with_capacity(1 + tail_count);
    visible.push(segs[0].clone());
    visible.extend_from_slice(&segs[tail_start..]);
    (Some(jump_path), visible)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_vfs::{EntryKind, FileFlags};

    fn entry(name: &str, dir: bool) -> FileEntry {
        FileEntry {
            name: name.into(),
            stem: name.into(),
            extension: String::new(),
            path: PathBuf::from(format!("/root/{name}")),
            kind: if dir { EntryKind::Dir } else { EntryKind::File },
            size: 10,
            modified: None,
            created: None,
            accessed: None,
            unix_mode: None,
            flags: FileFlags::empty(),
        }
    }

    #[test]
    fn drag_intent_matrix_matches_spec() {
        let dst = PathBuf::from("/dst");
        // Cross-pane default Copy, Shift -> Move
        assert_eq!(
            resolve_drop_intent(
                PaneId::SLOT_1,
                PaneId::SLOT_2,
                dst.clone(),
                &DropTargetKind::EmptyArea,
                DragButton::Left,
                DragModifiers::default(),
            ),
            DropIntent::Copy(dst.clone())
        );
        assert_eq!(
            resolve_drop_intent(
                PaneId::SLOT_1,
                PaneId::SLOT_2,
                dst.clone(),
                &DropTargetKind::EmptyArea,
                DragButton::Left,
                DragModifiers {
                    shift: true,
                    ctrl: false,
                },
            ),
            DropIntent::Move(dst.clone())
        );
        // Same-pane onto subfolder default Move, Ctrl -> Copy
        let sub = DropTargetKind::Subfolder(dst.clone());
        assert_eq!(
            resolve_drop_intent(
                PaneId::SLOT_1,
                PaneId::SLOT_1,
                dst.clone(),
                &sub,
                DragButton::Left,
                DragModifiers::default(),
            ),
            DropIntent::Move(dst.clone())
        );
        assert_eq!(
            resolve_drop_intent(
                PaneId::SLOT_1,
                PaneId::SLOT_1,
                dst.clone(),
                &sub,
                DragButton::Left,
                DragModifiers {
                    shift: false,
                    ctrl: true,
                },
            ),
            DropIntent::Copy(dst.clone())
        );
        // Same-pane empty ignored, right-drag -> ContextMenu
        assert_eq!(
            resolve_drop_intent(
                PaneId::SLOT_1,
                PaneId::SLOT_1,
                dst.clone(),
                &DropTargetKind::EmptyArea,
                DragButton::Left,
                DragModifiers::default(),
            ),
            DropIntent::Ignored
        );
        assert_eq!(
            resolve_drop_intent(
                PaneId::SLOT_1,
                PaneId::SLOT_2,
                dst.clone(),
                &sub,
                DragButton::Right,
                DragModifiers::default(),
            ),
            DropIntent::ContextMenu(dst)
        );
    }

    #[test]
    fn smart_cursor_restore_and_selection_separation() {
        let mut pane = PaneState::new(
            PaneTabManager::new(VfsPath::Local("/a/b/c".into())),
            SortSpec::default(),
            false,
        );
        let parent = pane.navigate_up_with_restore();
        assert_eq!(parent, Some(VfsPath::Local("/a/b".into())));
        pane.set_entries(vec![entry("a", true), entry("c", true), entry("d", true)]);
        assert_eq!(pane.cursor_entry().unwrap().name, "c");

        // Moving cursor does not affect selected_paths; Space toggles & advances.
        let measured = pane.toggle_select_and_advance();
        assert_eq!(measured, Some(PathBuf::from("/root/c")));
        assert_eq!(pane.cursor_entry().unwrap().name, "d");
        assert_eq!(pane.effective_selection(), vec![PathBuf::from("/root/c")]);
    }

    #[test]
    fn copy_name_avoids_collisions() {
        let dir = tempfile::tempdir().unwrap();
        let first = generate_copy_name(dir.path(), "note.txt", false, Locale::ZhCn);
        assert_eq!(first, "note - 副本.txt");
        std::fs::write(dir.path().join(&first), b"x").unwrap();
        let second = generate_copy_name(dir.path(), "note.txt", false, Locale::ZhCn);
        assert_eq!(second, "note - 副本 (2).txt");
        assert_eq!(
            generate_copy_name(dir.path(), "note.txt", false, Locale::EnUs),
            "note - Copy.txt"
        );
    }

    #[test]
    fn range_selection_shift_move_and_stats() {
        let mut pane = PaneState::new(
            PaneTabManager::new(VfsPath::Local("/root".into())),
            SortSpec::default(),
            false,
        );
        pane.set_entries(vec![
            entry("a", false),
            entry("b", false),
            entry("c", true),
            entry("d", false),
        ]);
        pane.folder_sizes.insert(PathBuf::from("/root/c"), 100);
        // Order: dir "c" first, then files "a", "b", "d".
        pane.cursor_index = 1; // "a"
        pane.shift_move_cursor(2); // selects a, b, d
        assert_eq!(pane.cursor_index, 3);
        assert_eq!(pane.selected_paths.len(), 3);
        assert_eq!(pane.selected_stats(), (3, 30));

        // Extend with keep_existing starting from anchor (1) to index 0 ("c")
        pane.select_range_to(0, true);
        assert_eq!(pane.selected_stats(), (4, 130));
        assert_eq!(pane.cursor_index, 0);

        // Replace range without keep_existing (anchor 1 -> target 0: "c", "a")
        pane.select_range_to(0, false);
        assert_eq!(pane.selected_stats(), (2, 110));
    }

    #[test]
    fn swap_panes_exchanges_active_and_target() {
        let left = PaneState::new(
            PaneTabManager::new(VfsPath::Local("/left".into())),
            SortSpec::default(),
            false,
        );
        let right = PaneState::new(
            PaneTabManager::new(VfsPath::Local("/right".into())),
            SortSpec::default(),
            false,
        );
        let mut model = PaneTreeModel::new_dual(left, right, SplitLayout::Vertical);
        let swapped = model.swap_active_with_target();
        assert_eq!(swapped, Some((PaneId::SLOT_1, PaneId::SLOT_2)));
        assert_eq!(
            model.pane(PaneId::SLOT_1).current_path(),
            &VfsPath::Local("/right".into())
        );
        assert_eq!(
            model.pane(PaneId::SLOT_2).current_path(),
            &VfsPath::Local("/left".into())
        );
    }

    #[test]
    fn pane_node_presets_validate_and_sanitize() {
        for preset in LayoutPreset::ALL {
            let tree = PaneNode::from_preset(preset);
            assert!(tree.validate(), "preset {preset:?} should validate");
            assert_eq!(tree.visible_panes().len(), preset.pane_count());
            assert_eq!(tree.detect_preset(), Some(preset));
        }

        let mut quad = PaneNode::from_preset(LayoutPreset::Quad);
        assert!(quad.set_ratio(1, 0.99));
        assert_eq!(quad.ratio_of(1), Some(MAX_SPLIT_RATIO));
        assert!(quad.set_ratio(2, f32::NAN));
        assert_eq!(quad.ratio_of(2), Some(0.5));
        assert!(quad.set_ratio(3, 0.01));
        assert_eq!(quad.ratio_of(3), Some(MIN_SPLIT_RATIO));
        assert!(!quad.set_ratio(999, 0.5));

        // Duplicate leaf IDs fail validation and sanitize back to DualColumns.
        let dup_leaf = PaneNode::split(
            1,
            SplitDir::Row,
            0.5,
            PaneNode::leaf(PaneId::SLOT_1),
            PaneNode::leaf(PaneId::SLOT_1),
        );
        assert!(!dup_leaf.validate());
        assert_eq!(
            dup_leaf.sanitize().detect_preset(),
            Some(LayoutPreset::DualColumns)
        );

        // Duplicate split IDs fail validation and sanitize back to DualColumns.
        let dup_split = PaneNode::split(
            1,
            SplitDir::Column,
            0.5,
            PaneNode::split(
                1,
                SplitDir::Row,
                0.5,
                PaneNode::leaf(PaneId::SLOT_1),
                PaneNode::leaf(PaneId::SLOT_2),
            ),
            PaneNode::leaf(PaneId::SLOT_3),
        );
        assert!(!dup_split.validate());
        assert_eq!(
            dup_split.sanitize().detect_preset(),
            Some(LayoutPreset::DualColumns)
        );
    }

    #[test]
    fn pane_tree_model_target_maximize_and_dormant_preservation() {
        let mk = |path: &str| {
            PaneState::new(
                PaneTabManager::new(VfsPath::Local(path.into())),
                SortSpec::default(),
                false,
            )
        };
        let mut model = PaneTreeModel::new_dual(mk("/p1"), mk("/p2"), SplitLayout::Vertical);
        let created = model.apply_preset(LayoutPreset::Quad, None, |id| {
            mk(&format!("/p{}", id.display_number()))
        });
        assert_eq!(created, vec![PaneId::SLOT_3, PaneId::SLOT_4]);
        assert_eq!(model.visible_panes().len(), 4);

        // Focus #1 -> #3 -> #4: target_pane should be last_active (#3).
        model.set_active(PaneId::SLOT_3);
        model.set_active(PaneId::SLOT_4);
        assert_eq!(model.target_pane(), Some(PaneId::SLOT_3));
        assert_eq!(model.target_pane_for(PaneId::SLOT_2), Some(PaneId::SLOT_4));

        // Maximize #4: visible_panes is [#4], target_pane still points to #3.
        assert!(model.toggle_maximize(PaneId::SLOT_4));
        assert_eq!(model.visible_panes(), vec![PaneId::SLOT_4]);
        assert_eq!(model.target_pane(), Some(PaneId::SLOT_3));
        assert!(!model.toggle_maximize(PaneId::SLOT_4));
        assert_eq!(model.visible_panes().len(), 4);

        // Shrink Quad -> DualColumns: #3/#4 remain dormant and keep their paths.
        model.apply_preset(LayoutPreset::DualColumns, None, |_| mk("/unused"));
        assert_eq!(model.visible_panes(), vec![PaneId::SLOT_1, PaneId::SLOT_2]);
        assert_eq!(model.active, PaneId::SLOT_1);
        assert_eq!(model.target_pane(), Some(PaneId::SLOT_2));
        assert_eq!(
            model.pane(PaneId::SLOT_3).current_path(),
            &VfsPath::Local("/p3".into())
        );

        // Cycle active wraps cleanly across Top2Bottom1.
        model.apply_preset(LayoutPreset::Top2Bottom1, None, |_| mk("/unused"));
        model.set_active(PaneId::SLOT_3);
        model.cycle_active(1);
        assert_eq!(model.active, PaneId::SLOT_1);
        model.cycle_active(-1);
        assert_eq!(model.active, PaneId::SLOT_3);
        assert_eq!(model.target_pane(), Some(PaneId::SLOT_1));
    }

    #[test]
    fn collapse_breadcrumb_keeps_root_and_tail() {
        let mk = |parts: &[&str]| -> Vec<(String, PathBuf)> {
            parts
                .iter()
                .enumerate()
                .map(|(i, name)| {
                    let path = parts[..=i].iter().collect::<PathBuf>();
                    ((*name).to_string(), path)
                })
                .collect()
        };

        let short = mk(&["/", "a", "b"]);
        let (jump, vis) = collapse_breadcrumb_segments(&short, 4);
        assert!(jump.is_none());
        assert_eq!(vis.len(), 3);

        let deep = mk(&["/", "a", "b", "c", "d", "e"]);
        let (jump, vis) = collapse_breadcrumb_segments(&deep, 4);
        assert_eq!(jump, Some(PathBuf::from("/a/b")));
        assert_eq!(
            vis.iter().map(|(s, _)| s.as_str()).collect::<Vec<_>>(),
            vec!["/", "c", "d", "e"]
        );
    }

    #[test]
    fn quick_filter_is_scoped_per_tab() {
        let mut pane = PaneState::new(
            PaneTabManager::new(VfsPath::Local("/root".into())),
            SortSpec::default(),
            false,
        );
        pane.set_entries(vec![
            entry("中国体育排名.txt", false),
            entry("中国运动项目.txt", false),
        ]);
        pane.set_quick_filter("中国 排名".into());
        assert_eq!(pane.visible_len(), 1);

        // Switching to a second tab leaves that tab unfiltered.
        pane.tabs.open_tab(VfsPath::Local("/other".into()), true);
        assert_eq!(pane.quick_filter(), "");
        pane.rebuild_visible_indices();
        assert_eq!(pane.visible_len(), 2);

        // Switching back restores the first tab's filter intact.
        pane.tabs.click_tab_header(0);
        assert_eq!(pane.quick_filter(), "中国 排名");
        pane.rebuild_visible_indices();
        assert_eq!(pane.visible_len(), 1);
    }

    #[test]
    fn selected_stats_matches_quick_filter_and_clear_rebuilds() {
        let mut pane = PaneState::new(
            PaneTabManager::new(VfsPath::Local("/root".into())),
            SortSpec::default(),
            false,
        );
        pane.set_entries(vec![entry("alpha.txt", false), entry("beta.txt", false)]);
        pane.select_all();
        assert_eq!(pane.selected_stats(), (2, 20));

        pane.set_quick_filter("alpha".into());
        assert_eq!(pane.selected_stats(), (1, 10));

        pane.clear_quick_filter();
        assert_eq!(pane.visible_len(), 2);
        assert!(pane.selection_anchor.is_none());
        assert_eq!(pane.selected_stats(), (2, 20));
    }

    #[test]
    fn resort_restores_cursor_by_path_for_duplicate_names() {
        let mut e1 = entry("same.txt", false);
        e1.path = PathBuf::from("/dir_a/same.txt");
        e1.size = 10;
        let mut e2 = entry("same.txt", false);
        e2.path = PathBuf::from("/dir_b/same.txt");
        e2.size = 200;

        let mut pane = PaneState::new(
            PaneTabManager::new(VfsPath::VirtualList {
                id: "v".into(),
                title: "v".into(),
            }),
            SortSpec::default(),
            false,
        );
        pane.set_entries(vec![e1, e2.clone()]);
        pane.cursor_index = 1;
        assert_eq!(pane.cursor_entry().unwrap().path, e2.path);

        pane.resort(SortSpec {
            field: crate::sort_filter::SortField::Size,
            direction: crate::sort_filter::SortDirection::Desc,
            dirs_first: true,
        });
        assert_eq!(pane.cursor_entry().unwrap().path, e2.path);
    }

    #[test]
    fn new_from_layout_rebuilds_corrupt_tree_from_preset() {
        let corrupt = PaneNode::Split {
            id: 1,
            dir: SplitDir::Row,
            ratio: 0.5,
            first: Box::new(PaneNode::leaf(PaneId::SLOT_1)),
            second: Box::new(PaneNode::leaf(PaneId::SLOT_1)),
        };
        let model = PaneTreeModel::new_from_layout(
            BTreeMap::new(),
            corrupt,
            LayoutPreset::Quad,
            PaneId::SLOT_1,
            None,
            None,
            |_id| {
                PaneState::new(
                    PaneTabManager::new(VfsPath::Drives),
                    SortSpec::default(),
                    false,
                )
            },
        );
        assert_eq!(model.preset, LayoutPreset::Quad);
        assert_eq!(model.root.detect_preset(), Some(LayoutPreset::Quad));
    }

    #[test]
    fn resolve_drive_switch_target_remembers_per_drive_and_prefers_other_pane() {
        let mut pane = PaneState::new(
            PaneTabManager::new(VfsPath::Local(PathBuf::from(r"C:\work"))),
            SortSpec::default(),
            false,
        );
        pane.remember_drive_path(Path::new(r"D:\projects\rc"));
        // Same drive -> root
        assert_eq!(
            pane.resolve_drive_switch_target(Path::new(r"C:\"), None),
            PathBuf::from(r"C:\")
        );
        // Different drive, no other pane on D: -> remembered path
        assert_eq!(
            pane.resolve_drive_switch_target(Path::new(r"D:\"), Some(Path::new(r"E:\data"))),
            PathBuf::from(r"D:\projects\rc")
        );
        // Different drive, other pane is on D: -> prefer other pane
        assert_eq!(
            pane.resolve_drive_switch_target(Path::new(r"D:\"), Some(Path::new(r"D:\incoming"))),
            PathBuf::from(r"D:\incoming")
        );
    }
}
