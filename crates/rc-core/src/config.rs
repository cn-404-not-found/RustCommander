use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::pane::{LayoutPreset, PaneId, PaneNode, SplitDir};
use crate::sort_filter::SortField;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("TOML serialize error: {0}")]
    Serialize(#[from] toml::ser::Error),
    #[error("TOML deserialize error at {path}: {source}")]
    Deserialize {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum HitTestMode {
    NameOnly,
    #[default]
    FullRow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SplitLayout {
    #[default]
    Vertical,
    Horizontal,
    Single,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Locale {
    #[default]
    ZhCn,
    EnUs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionColumnMode {
    #[default]
    Separate,
    Combined,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WindowStartMode {
    #[default]
    RememberLast,
    AlwaysMaximized,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TabWidthMode {
    #[default]
    AutoFill,
    Fixed,
    Compact,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColumnKind {
    Extension,
    Size,
    Modified,
    Created,
    Accessed,
    Type,
    Attributes,
    ParentPath,
}

impl ColumnKind {
    pub const ALL: [Self; 8] = [
        Self::Extension,
        Self::Size,
        Self::Modified,
        Self::Created,
        Self::Accessed,
        Self::Type,
        Self::Attributes,
        Self::ParentPath,
    ];

    pub const DEFAULT_VISIBLE: [Self; 3] = [Self::Extension, Self::Size, Self::Modified];

    pub fn default_width(self) -> f32 {
        match self {
            Self::Extension => 64.0,
            Self::Size => 88.0,
            Self::Modified => 128.0,
            Self::Created => 128.0,
            Self::Accessed => 128.0,
            Self::Type => 112.0,
            Self::Attributes => 84.0,
            Self::ParentPath => 180.0,
        }
    }

    pub fn sort_field(self) -> SortField {
        match self {
            Self::Extension => SortField::Extension,
            Self::Size => SortField::Size,
            Self::Modified => SortField::Modified,
            Self::Created => SortField::Created,
            Self::Accessed => SortField::Accessed,
            Self::Type => SortField::Type,
            Self::Attributes => SortField::Attributes,
            Self::ParentPath => SortField::ParentPath,
        }
    }
}

pub const DEFAULT_NAME_COLUMN_WIDTH: f32 = 260.0;

fn default_name_column_width() -> f32 {
    DEFAULT_NAME_COLUMN_WIDTH
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PaneColumnConfig {
    pub visible_columns: Vec<ColumnKind>,
    pub column_widths: HashMap<ColumnKind, f32>,
    #[serde(default = "default_name_column_width")]
    pub name_column_width: f32,
}

impl Default for PaneColumnConfig {
    fn default() -> Self {
        Self {
            visible_columns: ColumnKind::DEFAULT_VISIBLE.to_vec(),
            column_widths: HashMap::new(),
            name_column_width: DEFAULT_NAME_COLUMN_WIDTH,
        }
    }
}

fn safe_col_width(v: f32, fallback: f32) -> f32 {
    if v.is_finite() {
        v.clamp(44.0, 420.0)
    } else {
        fallback
    }
}

fn safe_name_col_width(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(80.0, 960.0)
    } else {
        DEFAULT_NAME_COLUMN_WIDTH
    }
}

impl PaneColumnConfig {
    pub fn clamp_widths(&mut self) {
        self.name_column_width = safe_name_col_width(self.name_column_width);
        for (&col, w) in self.column_widths.iter_mut() {
            *w = safe_col_width(*w, col.default_width());
        }
    }

    pub fn name_width(&self) -> f32 {
        safe_name_col_width(self.name_column_width)
    }

    pub fn set_name_width(&mut self, width: f32) {
        self.name_column_width = safe_name_col_width(width);
    }

    pub fn is_column_visible(&self, col: ColumnKind) -> bool {
        self.visible_columns.contains(&col)
    }

    /// Show or hide a column without disturbing custom column order.
    /// Re-enabling a hidden column appends it to the end of `visible_columns`.
    pub fn set_column_visible(&mut self, col: ColumnKind, visible: bool) {
        if visible {
            if !self.visible_columns.contains(&col) {
                self.visible_columns.push(col);
            }
        } else {
            self.visible_columns.retain(|c| *c != col);
        }
    }

    pub fn toggle_column(&mut self, col: ColumnKind) {
        let next = !self.is_column_visible(col);
        self.set_column_visible(col, next);
    }

    pub fn column_width(&self, col: ColumnKind) -> f32 {
        self.column_widths
            .get(&col)
            .copied()
            .map(|w| safe_col_width(w, col.default_width()))
            .unwrap_or_else(|| col.default_width())
    }

    pub fn set_column_width(&mut self, col: ColumnKind, width: f32) {
        self.column_widths
            .insert(col, safe_col_width(width, col.default_width()));
    }

    pub fn reset_column_widths(&mut self) {
        self.name_column_width = DEFAULT_NAME_COLUMN_WIDTH;
        self.column_widths.clear();
    }

    /// Move `col` to insertion slot `insert_idx` in `visible_columns` (0..=len).
    /// Returns `true` if the column order changed.
    pub fn move_column(&mut self, col: ColumnKind, insert_idx: usize) -> bool {
        let Some(from_idx) = self.visible_columns.iter().position(|c| *c == col) else {
            return false;
        };
        let target = insert_idx.min(self.visible_columns.len());
        let final_idx = if target > from_idx {
            target - 1
        } else {
            target
        };
        if final_idx == from_idx {
            return false;
        }
        let item = self.visible_columns.remove(from_idx);
        self.visible_columns.insert(final_idx, item);
        true
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowGeometry {
    pub x: Option<f32>,
    pub y: Option<f32>,
    pub width: f32,
    pub height: f32,
    pub maximized: bool,
}

impl Default for WindowGeometry {
    fn default() -> Self {
        Self {
            x: None,
            y: None,
            width: 1280.0,
            height: 800.0,
            maximized: true,
        }
    }
}

fn legacy_config_version() -> u32 {
    0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    #[serde(default = "legacy_config_version")]
    pub config_version: u32,
    pub theme: ThemeMode,
    pub locale: Locale,
    pub layout_preset: LayoutPreset,
    pub layout_tree: PaneNode,
    pub maximized_pane: Option<PaneId>,
    /// Per-preset layout tree snapshots so divider ratios survive preset switches.
    #[serde(default)]
    pub layout_preset_trees: BTreeMap<String, PaneNode>,
    /// Per-pane column configs keyed by `PaneId::as_key()` (`"0"`, `"1"`, `"2"`, `"3"`).
    #[serde(default)]
    pub pane_columns: BTreeMap<String, PaneColumnConfig>,
    pub window_start_mode: WindowStartMode,
    pub window_geometry: WindowGeometry,
    pub hit_test_mode: HitTestMode,
    pub ext_column_mode: ExtensionColumnMode,
    pub show_hidden: bool,
    pub show_sidebar: bool,
    pub dirs_first: bool,
    pub row_height: f32,
    pub tab_width_mode: TabWidthMode,
    pub tab_fixed_width: f32,
    pub tab_multi_row: bool,
    pub confirm_trash_delete: bool,
    pub use_native_icons: bool,
    // Legacy fields kept read-only for automatic v0..v3 -> v4 migration.
    // Struct-level `#[serde(default)]` populates defaults from `AppConfig::default()`.
    #[serde(skip_serializing)]
    pub split_layout: SplitLayout,
    #[serde(skip_serializing)]
    pub split_ratio: f32,
    #[serde(skip_serializing)]
    pub visible_columns: Vec<ColumnKind>,
    #[serde(skip_serializing)]
    pub column_widths: HashMap<ColumnKind, f32>,
    #[serde(skip_serializing)]
    pub left_columns: PaneColumnConfig,
    #[serde(skip_serializing)]
    pub right_columns: PaneColumnConfig,
    pub ui_font_family: String,
    pub ui_font_size: f32,
    pub list_font_family: String,
    pub list_font_size: f32,
    pub everything_instance: Option<String>,
    pub custom_terminal: Option<String>,
    #[serde(default)]
    pub recent_searches: Vec<String>,
}

fn default_font_family() -> String {
    #[cfg(target_os = "macos")]
    {
        "PingFang SC".to_string()
    }
    #[cfg(windows)]
    {
        "Microsoft YaHei UI".to_string()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        "Sans".to_string()
    }
}

impl Default for AppConfig {
    fn default() -> Self {
        let layout_preset = LayoutPreset::default();
        let layout_tree = PaneNode::from_preset(layout_preset);
        let mut layout_preset_trees = BTreeMap::new();
        layout_preset_trees.insert(layout_preset.as_key().to_string(), layout_tree.clone());
        let mut pane_columns = BTreeMap::new();
        for id in [
            PaneId::SLOT_1,
            PaneId::SLOT_2,
            PaneId::SLOT_3,
            PaneId::SLOT_4,
        ] {
            pane_columns.insert(id.as_key(), PaneColumnConfig::default());
        }
        Self {
            config_version: Self::CURRENT_VERSION,
            theme: ThemeMode::Dark,
            locale: Locale::ZhCn,
            layout_preset,
            layout_tree,
            maximized_pane: None,
            layout_preset_trees,
            pane_columns,
            split_layout: SplitLayout::Vertical,
            split_ratio: 0.5,
            window_start_mode: WindowStartMode::RememberLast,
            window_geometry: WindowGeometry::default(),
            hit_test_mode: HitTestMode::FullRow,
            ext_column_mode: ExtensionColumnMode::Separate,
            show_hidden: false,
            show_sidebar: false,
            dirs_first: true,
            row_height: 26.0,
            tab_width_mode: TabWidthMode::AutoFill,
            tab_fixed_width: 160.0,
            tab_multi_row: true,
            confirm_trash_delete: true,
            use_native_icons: true,
            visible_columns: ColumnKind::DEFAULT_VISIBLE.to_vec(),
            column_widths: HashMap::new(),
            left_columns: PaneColumnConfig::default(),
            right_columns: PaneColumnConfig::default(),
            ui_font_family: default_font_family(),
            ui_font_size: 12.0,
            list_font_family: default_font_family(),
            list_font_size: 13.0,
            everything_instance: None,
            custom_terminal: None,
            recent_searches: Vec::new(),
        }
    }
}

impl AppConfig {
    pub const CURRENT_VERSION: u32 = 4;

    /// One-time migration for older configs:
    /// - v2: default `hit_test_mode` to `FullRow`
    /// - v3: copy legacy global `visible_columns` / `column_widths` into both panes
    /// - v4: migrate `split_layout` / `split_ratio` / `left_columns` / `right_columns`
    ///   into `layout_preset` / `layout_tree` / `maximized_pane` / `pane_columns`
    ///
    /// Returns `true` if the config was updated and should be persisted.
    pub fn migrate_if_needed(&mut self) -> bool {
        if self.config_version < Self::CURRENT_VERSION {
            if self.config_version < 2 {
                self.hit_test_mode = HitTestMode::FullRow;
            }
            if self.config_version < 3 {
                let mut legacy = PaneColumnConfig {
                    visible_columns: self.visible_columns.clone(),
                    column_widths: self.column_widths.clone(),
                    name_column_width: DEFAULT_NAME_COLUMN_WIDTH,
                };
                legacy.clamp_widths();
                self.left_columns = legacy.clone();
                self.right_columns = legacy;
            }
            if self.config_version < 4 {
                let (preset, maximized) = LayoutPreset::from_legacy_split(self.split_layout);
                let dir = match preset {
                    LayoutPreset::DualRows => SplitDir::Column,
                    _ => SplitDir::Row,
                };
                let ratio = crate::pane::clamp_split_ratio(self.split_ratio);
                let tree = PaneNode::split(
                    1,
                    dir,
                    ratio,
                    PaneNode::leaf(PaneId::SLOT_1),
                    PaneNode::leaf(PaneId::SLOT_2),
                );
                self.layout_preset = preset;
                self.layout_tree = tree.clone();
                self.maximized_pane = maximized;
                self.layout_preset_trees
                    .insert(preset.as_key().to_string(), tree);
                self.left_columns.clamp_widths();
                self.right_columns.clamp_widths();
                self.pane_columns
                    .insert(PaneId::SLOT_1.as_key(), self.left_columns.clone());
                self.pane_columns
                    .insert(PaneId::SLOT_2.as_key(), self.right_columns.clone());
                let default_cols = self.default_column_config_for_ext_mode();
                for id in [PaneId::SLOT_3, PaneId::SLOT_4] {
                    self.pane_columns
                        .entry(id.as_key())
                        .or_insert_with(|| default_cols.clone());
                }
            }
            self.config_version = Self::CURRENT_VERSION;
            return true;
        }
        false
    }

    fn default_column_config_for_ext_mode(&self) -> PaneColumnConfig {
        let mut cfg = PaneColumnConfig::default();
        if self.ext_column_mode == ExtensionColumnMode::Combined {
            cfg.visible_columns.retain(|c| *c != ColumnKind::Extension);
        }
        cfg
    }

    pub fn preset_tree_snapshot(&self, preset: LayoutPreset) -> Option<PaneNode> {
        self.layout_preset_trees
            .get(preset.as_key())
            .cloned()
            .filter(|t| t.validate() && t.detect_preset() == Some(preset))
    }

    pub fn record_layout_state(
        &mut self,
        preset: LayoutPreset,
        tree: &PaneNode,
        maximized: Option<PaneId>,
    ) {
        let valid_tree = if tree.validate() {
            let mut t = tree.clone();
            t.clamp_ratios();
            t
        } else {
            PaneNode::from_preset(preset)
        };
        self.layout_preset = preset;
        self.layout_tree = valid_tree.clone();
        self.maximized_pane = maximized.filter(|p| valid_tree.visible_panes().contains(p));
        let snapshot = if valid_tree.detect_preset() == Some(preset) {
            valid_tree
        } else {
            PaneNode::from_preset(preset)
        };
        self.layout_preset_trees
            .insert(preset.as_key().to_string(), snapshot);
    }

    pub fn clamp_metrics(&mut self) {
        let safe_clamp = |v: f32, lo: f32, hi: f32, fallback: f32| {
            if v.is_finite() {
                v.clamp(lo, hi)
            } else {
                fallback
            }
        };
        let dedup_cols = |cols: &mut Vec<ColumnKind>| {
            let mut seen = std::collections::HashSet::with_capacity(cols.len());
            cols.retain(|c| seen.insert(*c));
        };
        self.ui_font_size = safe_clamp(self.ui_font_size, 10.0, 20.0, 12.0);
        self.list_font_size = safe_clamp(self.list_font_size, 10.0, 24.0, 13.0);
        self.row_height = safe_clamp(self.row_height, 18.0, 48.0, 26.0);
        self.tab_fixed_width = safe_clamp(self.tab_fixed_width, 90.0, 320.0, 160.0);
        self.split_ratio = safe_clamp(self.split_ratio, 0.2, 0.8, 0.5);
        for w in self.column_widths.values_mut() {
            *w = safe_clamp(*w, 44.0, 420.0, 100.0);
        }
        dedup_cols(&mut self.visible_columns);
        dedup_cols(&mut self.left_columns.visible_columns);
        dedup_cols(&mut self.right_columns.visible_columns);
        self.left_columns.clamp_widths();
        self.right_columns.clamp_widths();
        if !self.layout_tree.validate() {
            tracing::warn!(
                preset = ?self.layout_preset,
                "invalid pane layout tree detected; rebuilding from configured preset"
            );
            self.layout_tree = PaneNode::from_preset(self.layout_preset);
        } else {
            self.layout_tree.clamp_ratios();
            if let Some(detected) = self.layout_tree.detect_preset() {
                self.layout_preset = detected;
            }
        }
        self.layout_preset_trees.retain(|k, node| {
            let Some(preset) = LayoutPreset::from_key(k) else {
                return false;
            };
            if !node.validate() || node.detect_preset() != Some(preset) {
                return false;
            }
            node.clamp_ratios();
            true
        });
        if self.layout_tree.detect_preset() == Some(self.layout_preset) {
            self.layout_preset_trees.insert(
                self.layout_preset.as_key().to_string(),
                self.layout_tree.clone(),
            );
        }
        if let Some(max_p) = self.maximized_pane {
            if !self.layout_tree.visible_panes().contains(&max_p) {
                self.maximized_pane = None;
            }
        }
        for id in [
            PaneId::SLOT_1,
            PaneId::SLOT_2,
            PaneId::SLOT_3,
            PaneId::SLOT_4,
        ] {
            let key = id.as_key();
            if !self.pane_columns.contains_key(&key) {
                let fallback = self.default_column_config_for_ext_mode();
                self.pane_columns.insert(key, fallback);
            }
        }
        for cols in self.pane_columns.values_mut() {
            dedup_cols(&mut cols.visible_columns);
            cols.clamp_widths();
        }
        if self
            .window_geometry
            .x
            .is_some_and(|x| !x.is_finite() || x <= -30000.0 || x.abs() > 32768.0)
        {
            self.window_geometry.x = None;
        }
        if self
            .window_geometry
            .y
            .is_some_and(|y| !y.is_finite() || y <= -30000.0 || y.abs() > 32768.0)
        {
            self.window_geometry.y = None;
        }
        self.window_geometry.width = safe_clamp(self.window_geometry.width, 640.0, 7680.0, 1280.0);
        self.window_geometry.height = safe_clamp(self.window_geometry.height, 420.0, 4320.0, 800.0);
        let mut seen_searches = std::collections::HashSet::new();
        let mut normalized_searches = Vec::new();
        for s in self.recent_searches.drain(..) {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                continue;
            }
            if seen_searches.insert(trimmed.to_lowercase()) {
                normalized_searches.push(trimmed.to_string());
                if normalized_searches.len() >= 10 {
                    break;
                }
            }
        }
        self.recent_searches = normalized_searches;
    }

    pub fn columns(&self, pane: PaneId) -> &PaneColumnConfig {
        let key = pane.as_key();
        if let Some(cols) = self.pane_columns.get(&key) {
            return cols;
        }
        if pane == PaneId::SLOT_1 {
            &self.left_columns
        } else {
            &self.right_columns
        }
    }

    pub fn columns_mut(&mut self, pane: PaneId) -> &mut PaneColumnConfig {
        let key = pane.as_key();
        if !self.pane_columns.contains_key(&key) {
            let fallback = self.default_column_config_for_ext_mode();
            self.pane_columns.insert(key.clone(), fallback);
        }
        self.pane_columns
            .get_mut(&key)
            .expect("pane column entry inserted")
    }

    pub fn record_recent_search(&mut self, query: &str) {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return;
        }
        let lower = trimmed.to_lowercase();
        self.recent_searches
            .retain(|existing| existing.to_lowercase() != lower);
        self.recent_searches.insert(0, trimmed.to_string());
        self.recent_searches.truncate(10);
    }

    pub fn is_column_visible(&self, col: ColumnKind) -> bool {
        self.visible_columns.contains(&col)
    }

    pub fn set_column_visible(&mut self, col: ColumnKind, visible: bool) {
        if visible {
            if !self.visible_columns.contains(&col) {
                self.visible_columns.push(col);
                self.visible_columns.sort_by_key(|c| {
                    ColumnKind::ALL
                        .iter()
                        .position(|k| k == c)
                        .unwrap_or(usize::MAX)
                });
            }
        } else {
            self.visible_columns.retain(|c| *c != col);
        }
        self.left_columns.set_column_visible(col, visible);
        self.right_columns.set_column_visible(col, visible);
        for cols in self.pane_columns.values_mut() {
            cols.set_column_visible(col, visible);
        }
        if col == ColumnKind::Extension {
            self.ext_column_mode = if visible {
                ExtensionColumnMode::Separate
            } else {
                ExtensionColumnMode::Combined
            };
        }
    }

    pub fn toggle_column(&mut self, col: ColumnKind) {
        let next = !self.is_column_visible(col);
        self.set_column_visible(col, next);
    }

    /// Show or hide the extension column in **all** panes.
    ///
    /// The extension column is a global feature: either it is rendered as its
    /// own column in every pane (and the file name is shown without the
    /// extension) or it is folded into the file name column. Keeping all
    /// panes' column lists in sync with `ext_column_mode` avoids a state in
    /// which the mode and the visible column lists disagree.
    pub fn set_ext_column_visible(&mut self, visible: bool) {
        self.ext_column_mode = if visible {
            ExtensionColumnMode::Separate
        } else {
            ExtensionColumnMode::Combined
        };
        for id in [
            PaneId::SLOT_1,
            PaneId::SLOT_2,
            PaneId::SLOT_3,
            PaneId::SLOT_4,
        ] {
            self.pane_columns.entry(id.as_key()).or_default();
        }
        for cols in self
            .pane_columns
            .values_mut()
            .chain([&mut self.left_columns, &mut self.right_columns])
        {
            if visible {
                if !cols.visible_columns.contains(&ColumnKind::Extension) {
                    // `ColumnKind::ALL` lists the extension first, so this is
                    // the canonical position of the column.
                    cols.visible_columns.insert(0, ColumnKind::Extension);
                }
            } else {
                cols.visible_columns.retain(|c| *c != ColumnKind::Extension);
            }
        }
        if visible {
            if !self.visible_columns.contains(&ColumnKind::Extension) {
                self.visible_columns.insert(0, ColumnKind::Extension);
            }
        } else {
            self.visible_columns.retain(|c| *c != ColumnKind::Extension);
        }
    }

    /// Switch the extension column mode and keep both panes in sync.
    pub fn set_ext_column_mode(&mut self, mode: ExtensionColumnMode) {
        self.set_ext_column_visible(mode == ExtensionColumnMode::Separate);
    }

    pub fn column_width(&self, col: ColumnKind) -> f32 {
        self.column_widths
            .get(&col)
            .copied()
            .map(|w| safe_col_width(w, col.default_width()))
            .unwrap_or_else(|| col.default_width())
    }

    pub fn set_column_width(&mut self, col: ColumnKind, width: f32) {
        self.column_widths
            .insert(col, safe_col_width(width, col.default_width()));
    }

    pub fn reset_column_widths(&mut self) {
        self.column_widths.clear();
    }
}

/// Pure portable path layout resolved relative to the executable (or `--config-dir`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortablePaths {
    pub base_dir: PathBuf,
    pub config_dir: PathBuf,
    pub logs_dir: PathBuf,
}

impl PortablePaths {
    /// Resolve portable directories. On macOS `.app` bundles, resolve to the parent of `.app`.
    pub fn resolve(exe_path: &Path, cli_override: Option<PathBuf>) -> Self {
        let base_dir = if let Some(override_dir) = cli_override {
            override_dir
        } else {
            let exe_dir = exe_path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            // Detect macOS bundle layout: Foo.app/Contents/MacOS/exe
            let is_macos_bundle = exe_dir.file_name().is_some_and(|n| n == "MacOS")
                && exe_dir
                    .parent()
                    .and_then(Path::file_name)
                    .is_some_and(|n| n == "Contents")
                && exe_dir
                    .parent()
                    .and_then(Path::parent)
                    .and_then(Path::extension)
                    .is_some_and(|ext| ext == "app");
            if is_macos_bundle {
                exe_dir
                    .parent()
                    .and_then(Path::parent)
                    .and_then(Path::parent)
                    .unwrap_or(exe_dir)
                    .to_path_buf()
            } else {
                exe_dir.to_path_buf()
            }
        };
        let config_dir = base_dir.join("config");
        let logs_dir = base_dir.join("logs");
        Self {
            base_dir,
            config_dir,
            logs_dir,
        }
    }

    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }

    pub fn tabs_file(&self) -> PathBuf {
        self.config_dir.join("tabs.toml")
    }

    pub fn hotlist_file(&self) -> PathBuf {
        self.config_dir.join("hotlist.toml")
    }

    pub fn keymap_file(&self) -> PathBuf {
        self.config_dir.join("keymap.toml")
    }

    pub fn ensure_dirs(&self) -> Result<(), ConfigError> {
        fs::create_dir_all(&self.config_dir).map_err(|source| ConfigError::Io {
            path: self.config_dir.clone(),
            source,
        })?;
        fs::create_dir_all(&self.logs_dir).map_err(|source| ConfigError::Io {
            path: self.logs_dir.clone(),
            source,
        })?;
        Ok(())
    }

    /// Prefer portable sibling `config/` & `logs/`; if unwritable (e.g. read-only `.dmg` or
    /// `/Applications`), automatically fall back to the OS user data directory.
    pub fn ensure_writable(self) -> Self {
        self.ensure_writable_with_fallback(platform_user_data_dir())
    }

    pub fn ensure_writable_with_fallback(self, fallback_base: PathBuf) -> Self {
        if self.ensure_dirs().is_ok() {
            let probe = self.config_dir.join(format!(
                ".rc_write_probe_{}_{}",
                std::process::id(),
                uuid::Uuid::new_v4().simple()
            ));
            if fs::write(&probe, b"ok").is_ok() {
                let _ = fs::remove_file(&probe);
                return self;
            }
        }
        let fallback = Self {
            config_dir: fallback_base.join("config"),
            logs_dir: fallback_base.join("logs"),
            base_dir: fallback_base,
        };
        let _ = fallback.ensure_dirs();
        fallback
    }
}

fn platform_user_data_dir() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            return home
                .join("Library")
                .join("Application Support")
                .join("RustCommander");
        }
        std::env::temp_dir().join("RustCommander")
    }
    #[cfg(windows)]
    {
        if let Some(appdata) = std::env::var_os("APPDATA").map(PathBuf::from) {
            return appdata.join("RustCommander");
        }
        if let Some(home) = std::env::var_os("USERPROFILE").map(PathBuf::from) {
            return home.join(".rust-commander");
        }
        std::env::temp_dir().join("RustCommander")
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty() && p.is_absolute())
        {
            return xdg.join("rust-commander");
        }
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            return home.join(".config").join("rust-commander");
        }
        std::env::temp_dir().join("rust-commander")
    }
}

fn sidecar_path(path: &Path, ext: &str) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(ext);
    path.with_file_name(name)
}

/// Atomically persist TOML via write `.tmp` -> `sync_all` -> backup existing to `.bak` -> rename.
pub fn atomic_write_toml<T: Serialize>(path: &Path, value: &T) -> Result<(), ConfigError> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|source| ConfigError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_dir() && !meta.file_type().is_symlink() {
            return Err(ConfigError::Io {
                path: path.to_path_buf(),
                source: std::io::Error::new(
                    std::io::ErrorKind::IsADirectory,
                    "cannot write TOML over an existing directory",
                ),
            });
        }
    }
    let serialized = toml::to_string_pretty(value)?;
    let tmp = sidecar_path(path, &format!(".tmp.{}", uuid::Uuid::new_v4().simple()));
    let bak = sidecar_path(path, ".bak");

    let write_res = (|| -> Result<(), ConfigError> {
        let mut f = File::create(&tmp).map_err(|source| ConfigError::Io {
            path: tmp.clone(),
            source,
        })?;
        f.write_all(serialized.as_bytes())
            .map_err(|source| ConfigError::Io {
                path: tmp.clone(),
                source,
            })?;
        f.sync_all().map_err(|source| ConfigError::Io {
            path: tmp.clone(),
            source,
        })?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }

    // Only back up existing file when it is non-empty and valid TOML (never overwrite `.bak` with corrupt data).
    if let Ok(existing) = fs::read_to_string(path) {
        if !existing.trim().is_empty() && toml::from_str::<toml::Value>(&existing).is_ok() {
            let bak_tmp =
                sidecar_path(path, &format!(".bak.tmp.{}", uuid::Uuid::new_v4().simple()));
            let bak_ok = (|| -> std::io::Result<()> {
                let mut bf = File::create(&bak_tmp)?;
                bf.write_all(existing.as_bytes())?;
                bf.sync_all()?;
                Ok(())
            })()
            .is_ok();
            if bak_ok {
                if fs::rename(&bak_tmp, &bak).is_err() {
                    let _ = fs::remove_file(&bak_tmp);
                    let _ = fs::copy(path, &bak);
                }
            } else {
                let _ = fs::remove_file(&bak_tmp);
            }
        }
    }

    if let Err(first_err) = fs::rename(&tmp, path) {
        if let Ok(meta) = fs::symlink_metadata(path) {
            if meta.file_type().is_dir() && !meta.file_type().is_symlink() {
                let _ = fs::remove_file(&tmp);
                return Err(ConfigError::Io {
                    path: path.to_path_buf(),
                    source: first_err,
                });
            }
            let swap_bak = sidecar_path(path, &format!(".swap.{}", uuid::Uuid::new_v4().simple()));
            if fs::rename(path, &swap_bak).is_err() {
                let _ = fs::remove_file(&tmp);
                return Err(ConfigError::Io {
                    path: path.to_path_buf(),
                    source: first_err,
                });
            }
            if let Err(source) = fs::rename(&tmp, path) {
                let _ = fs::rename(&swap_bak, path);
                let _ = fs::remove_file(&tmp);
                return Err(ConfigError::Io {
                    path: path.to_path_buf(),
                    source,
                });
            }
            let _ = fs::remove_file(&swap_bak);
        } else {
            let _ = fs::remove_file(&tmp);
            return Err(ConfigError::Io {
                path: path.to_path_buf(),
                source: first_err,
            });
        }
    }
    Ok(())
}

/// Load TOML from `path`, falling back to `path.bak` on parse failure/empty file, else `T::default()`.
pub fn load_toml_or_default<T: DeserializeOwned + Default>(path: &Path) -> T {
    if let Some(val) = try_load_toml(path) {
        return val;
    }
    let bak = sidecar_path(path, ".bak");
    if let Some(val) = try_load_toml(&bak) {
        tracing::warn!(?path, ?bak, "recovered configuration from backup");
        return val;
    }
    T::default()
}

fn try_load_toml<T: DeserializeOwned>(path: &Path) -> Option<T> {
    let text = fs::read_to_string(path).ok()?;
    if text.trim().is_empty() {
        return None;
    }
    match toml::from_str::<T>(&text) {
        Ok(v) => Some(v),
        Err(e) => {
            tracing::warn!(?path, error = %e, "failed to parse TOML file");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portable_paths_resolves_standard_and_macos_bundle() {
        let win = Path::new("/opt/RustCommander/rust-commander.exe");
        let p = PortablePaths::resolve(win, None);
        assert_eq!(p.config_dir, PathBuf::from("/opt/RustCommander/config"));
        assert_eq!(p.logs_dir, PathBuf::from("/opt/RustCommander/logs"));

        let mac = Path::new("/Apps/RustCommander.app/Contents/MacOS/rust-commander");
        let pm = PortablePaths::resolve(mac, None);
        assert_eq!(pm.base_dir, PathBuf::from("/Apps"));
        assert_eq!(pm.config_dir, PathBuf::from("/Apps/config"));

        let ov = PortablePaths::resolve(win, Some(PathBuf::from("/custom")));
        assert_eq!(ov.base_dir, PathBuf::from("/custom"));
    }

    #[test]
    fn atomic_write_and_backup_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");
        let mut cfg = AppConfig {
            row_height: 28.0,
            ..Default::default()
        };
        atomic_write_toml(&file, &cfg).unwrap();

        cfg.row_height = 30.0;
        atomic_write_toml(&file, &cfg).unwrap();

        // Corrupt main file; should recover previous valid value (28.0) from .bak.
        fs::write(&file, "not valid = [toml").unwrap();
        let recovered: AppConfig = load_toml_or_default(&file);
        assert_eq!(recovered.row_height, 28.0);
    }

    #[test]
    fn legacy_config_migrates_hit_test_mode_to_full_row() {
        let legacy_toml = r#"hit_test_mode = "name_only""#;
        let mut cfg: AppConfig = toml::from_str(legacy_toml).unwrap();
        assert_eq!(cfg.config_version, 0);
        assert!(cfg.migrate_if_needed());
        assert_eq!(cfg.hit_test_mode, HitTestMode::FullRow);
        assert_eq!(cfg.config_version, AppConfig::CURRENT_VERSION);
    }

    #[test]
    fn v2_config_preserves_explicit_name_only_choice() {
        let v2_toml = r#"
config_version = 2
hit_test_mode = "name_only"
visible_columns = ["size", "created"]
[column_widths]
size = 150.0
"#;
        let mut cfg: AppConfig = toml::from_str(v2_toml).unwrap();
        assert!(cfg.migrate_if_needed());
        assert_eq!(cfg.config_version, AppConfig::CURRENT_VERSION);
        assert_eq!(cfg.hit_test_mode, HitTestMode::NameOnly);
        assert_eq!(
            cfg.left_columns.visible_columns,
            vec![ColumnKind::Size, ColumnKind::Created]
        );
        assert_eq!(
            cfg.right_columns.visible_columns,
            vec![ColumnKind::Size, ColumnKind::Created]
        );
        assert_eq!(
            cfg.columns(PaneId::SLOT_1).column_width(ColumnKind::Size),
            150.0
        );
        assert_eq!(
            cfg.columns(PaneId::SLOT_2).column_width(ColumnKind::Size),
            150.0
        );

        // Already at current version: no migration triggered.
        let v4_toml = format!(
            "config_version = {}\nhit_test_mode = \"name_only\"\n",
            AppConfig::CURRENT_VERSION
        );
        let mut cfg4: AppConfig = toml::from_str(&v4_toml).unwrap();
        assert!(!cfg4.migrate_if_needed());
        assert_eq!(cfg4.hit_test_mode, HitTestMode::NameOnly);
    }

    #[test]
    fn v3_config_migrates_split_and_columns_to_v4() {
        let v3_single = r#"
config_version = 3
split_layout = "single"
split_ratio = 0.65
[left_columns]
visible_columns = ["size", "modified"]
[left_columns.column_widths]
size = 140.0
[right_columns]
visible_columns = ["extension", "created"]
"#;
        let mut cfg: AppConfig = toml::from_str(v3_single).unwrap();
        assert!(cfg.migrate_if_needed());
        assert_eq!(cfg.config_version, AppConfig::CURRENT_VERSION);
        assert_eq!(cfg.layout_preset, LayoutPreset::DualColumns);
        assert_eq!(cfg.maximized_pane, Some(PaneId::SLOT_1));
        assert_eq!(cfg.layout_tree.ratio_of(1), Some(0.65));
        assert_eq!(
            cfg.columns(PaneId::SLOT_1).visible_columns,
            vec![ColumnKind::Size, ColumnKind::Modified]
        );
        assert_eq!(
            cfg.columns(PaneId::SLOT_1).column_width(ColumnKind::Size),
            140.0
        );
        assert_eq!(
            cfg.columns(PaneId::SLOT_2).visible_columns,
            vec![ColumnKind::Extension, ColumnKind::Created]
        );

        let v3_horiz = r#"
config_version = 3
split_layout = "horizontal"
split_ratio = 0.35
"#;
        let mut cfg_h: AppConfig = toml::from_str(v3_horiz).unwrap();
        assert!(cfg_h.migrate_if_needed());
        assert_eq!(cfg_h.layout_preset, LayoutPreset::DualRows);
        assert_eq!(cfg_h.maximized_pane, None);
        assert_eq!(cfg_h.layout_tree.ratio_of(1), Some(0.35));
    }

    #[test]
    fn v4_layout_tree_and_pane_columns_toml_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");
        let mut cfg = AppConfig::default();
        let mut quad = PaneNode::from_preset(LayoutPreset::Quad);
        quad.set_ratio(1, 0.42);
        quad.set_ratio(2, 0.61);
        quad.set_ratio(3, 0.28);
        cfg.record_layout_state(LayoutPreset::Quad, &quad, Some(PaneId::SLOT_3));
        cfg.columns_mut(PaneId::SLOT_3)
            .set_column_width(ColumnKind::Size, 210.0);
        cfg.set_ext_column_visible(false);
        assert!(!cfg
            .columns(PaneId::SLOT_4)
            .is_column_visible(ColumnKind::Extension));

        atomic_write_toml(&file, &cfg).unwrap();
        let mut loaded: AppConfig = load_toml_or_default(&file);
        loaded.clamp_metrics();
        assert_eq!(loaded.layout_preset, LayoutPreset::Quad);
        assert_eq!(loaded.maximized_pane, Some(PaneId::SLOT_3));
        assert_eq!(loaded.layout_tree.ratio_of(1), Some(0.42));
        assert_eq!(loaded.layout_tree.ratio_of(2), Some(0.61));
        assert_eq!(loaded.layout_tree.ratio_of(3), Some(0.28));
        assert_eq!(
            loaded
                .columns(PaneId::SLOT_3)
                .column_width(ColumnKind::Size),
            210.0
        );
        assert!(!loaded
            .columns(PaneId::SLOT_4)
            .is_column_visible(ColumnKind::Extension));
        assert!(loaded.preset_tree_snapshot(LayoutPreset::Quad).is_some());
    }

    #[test]
    fn ensure_writable_falls_back_when_base_is_unwritable() {
        let dir = tempfile::tempdir().unwrap();
        // Use a regular file as base_dir so creating `config/` fails on all OSes (even as root).
        let file_as_base = dir.path().join("readonly_blocker");
        fs::write(&file_as_base, b"x").unwrap();
        let fallback_base = dir.path().join("fallback");

        let blocked = PortablePaths {
            config_dir: file_as_base.join("config"),
            logs_dir: file_as_base.join("logs"),
            base_dir: file_as_base,
        };
        let resolved = blocked.ensure_writable_with_fallback(fallback_base.clone());
        assert_eq!(resolved.base_dir, fallback_base);
        assert!(resolved.config_dir.is_dir());
        assert!(resolved.logs_dir.is_dir());
    }

    #[test]
    fn legacy_config_defaults_to_maximized_and_remember_last() {
        let legacy_toml = r#"row_height = 24.0"#;
        let cfg: AppConfig = toml::from_str(legacy_toml).unwrap();
        assert_eq!(cfg.window_start_mode, WindowStartMode::RememberLast);
        assert!(cfg.window_geometry.maximized);
        assert_eq!(cfg.window_geometry.width, 1280.0);
        assert_eq!(cfg.window_geometry.height, 800.0);
        assert_eq!(cfg.split_ratio, 0.5);
        assert_eq!(cfg.tab_width_mode, TabWidthMode::AutoFill);
        assert_eq!(cfg.tab_fixed_width, 160.0);
        assert!(cfg.tab_multi_row);
        assert!(cfg.confirm_trash_delete);
    }

    #[test]
    fn tab_width_and_delete_confirm_roundtrip_and_clamp() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");
        let mut cfg = AppConfig {
            tab_width_mode: TabWidthMode::Fixed,
            tab_fixed_width: 480.0,
            tab_multi_row: false,
            confirm_trash_delete: false,
            ..Default::default()
        };
        cfg.clamp_metrics();
        assert_eq!(cfg.tab_fixed_width, 320.0);
        cfg.tab_fixed_width = 40.0;
        cfg.clamp_metrics();
        assert_eq!(cfg.tab_fixed_width, 90.0);

        atomic_write_toml(&file, &cfg).unwrap();
        let loaded: AppConfig = load_toml_or_default(&file);
        assert_eq!(loaded.tab_width_mode, TabWidthMode::Fixed);
        assert_eq!(loaded.tab_fixed_width, 90.0);
        assert!(!loaded.tab_multi_row);
        assert!(!loaded.confirm_trash_delete);
    }

    #[test]
    fn window_geometry_and_split_ratio_roundtrip_and_clamp() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");
        let mut cfg = AppConfig {
            window_start_mode: WindowStartMode::AlwaysMaximized,
            window_geometry: WindowGeometry {
                x: Some(120.0),
                y: Some(80.0),
                width: 200.0,
                height: 9999.0,
                maximized: false,
            },
            split_ratio: 0.95,
            ..Default::default()
        };
        cfg.layout_tree.set_ratio(1, 0.95);
        cfg.clamp_metrics();
        assert_eq!(cfg.split_ratio, 0.8);
        assert_eq!(cfg.layout_tree.ratio_of(1), Some(0.85));
        assert_eq!(cfg.window_geometry.width, 640.0);
        assert_eq!(cfg.window_geometry.height, 4320.0);

        atomic_write_toml(&file, &cfg).unwrap();
        let loaded: AppConfig = load_toml_or_default(&file);
        assert_eq!(loaded.window_start_mode, WindowStartMode::AlwaysMaximized);
        assert_eq!(loaded.window_geometry, cfg.window_geometry);
        assert_eq!(loaded.layout_tree.ratio_of(1), Some(0.85));
    }

    #[test]
    fn record_recent_search_dedups_and_caps_at_ten() {
        let mut cfg = AppConfig::default();
        cfg.record_recent_search("   ");
        assert!(cfg.recent_searches.is_empty());
        for i in 0..12 {
            cfg.record_recent_search(&format!("query-{i}"));
        }
        assert_eq!(cfg.recent_searches.len(), 10);
        assert_eq!(cfg.recent_searches[0], "query-11");
        cfg.record_recent_search("QUERY-5");
        assert_eq!(cfg.recent_searches.len(), 10);
        assert_eq!(cfg.recent_searches[0], "QUERY-5");
        assert_eq!(
            cfg.recent_searches
                .iter()
                .filter(|s| s.eq_ignore_ascii_case("query-5"))
                .count(),
            1
        );
    }

    #[test]
    fn columns_visibility_per_pane_reorder_and_width_clamp() {
        let mut cfg = AppConfig::default();
        assert_eq!(
            cfg.columns(PaneId::SLOT_1).visible_columns,
            vec![
                ColumnKind::Extension,
                ColumnKind::Size,
                ColumnKind::Modified
            ]
        );

        // Left pane changes must not affect right pane.
        cfg.columns_mut(PaneId::SLOT_1)
            .toggle_column(ColumnKind::Created);
        cfg.columns_mut(PaneId::SLOT_1)
            .toggle_column(ColumnKind::Attributes);
        assert!(cfg
            .columns(PaneId::SLOT_1)
            .is_column_visible(ColumnKind::Created));
        assert!(!cfg
            .columns(PaneId::SLOT_2)
            .is_column_visible(ColumnKind::Created));

        // Re-enabling appends to the end, preserving custom order.
        assert!(cfg
            .columns_mut(PaneId::SLOT_1)
            .move_column(ColumnKind::Created, 0));
        assert_eq!(
            cfg.columns(PaneId::SLOT_1).visible_columns[0],
            ColumnKind::Created
        );
        cfg.columns_mut(PaneId::SLOT_1)
            .toggle_column(ColumnKind::Extension);
        assert!(!cfg
            .columns(PaneId::SLOT_1)
            .is_column_visible(ColumnKind::Extension));
        assert!(cfg
            .columns(PaneId::SLOT_2)
            .is_column_visible(ColumnKind::Extension));
        cfg.columns_mut(PaneId::SLOT_1)
            .set_column_visible(ColumnKind::Extension, true);
        assert_eq!(
            cfg.columns(PaneId::SLOT_1).visible_columns.last().copied(),
            Some(ColumnKind::Extension)
        );
        // Custom order of Created at index 0 stays intact.
        assert_eq!(
            cfg.columns(PaneId::SLOT_1).visible_columns[0],
            ColumnKind::Created
        );

        // Per-pane widths clamp independently.
        cfg.columns_mut(PaneId::SLOT_1)
            .set_column_width(ColumnKind::Modified, 12.0);
        cfg.columns_mut(PaneId::SLOT_2)
            .set_column_width(ColumnKind::Modified, 250.0);
        assert_eq!(
            cfg.columns(PaneId::SLOT_1)
                .column_width(ColumnKind::Modified),
            44.0
        );
        assert_eq!(
            cfg.columns(PaneId::SLOT_2)
                .column_width(ColumnKind::Modified),
            250.0
        );
        cfg.columns_mut(PaneId::SLOT_1)
            .set_column_width(ColumnKind::Modified, 999.0);
        assert_eq!(
            cfg.columns(PaneId::SLOT_1)
                .column_width(ColumnKind::Modified),
            420.0
        );
        cfg.columns_mut(PaneId::SLOT_1).set_name_width(420.0);
        assert_eq!(cfg.columns(PaneId::SLOT_1).name_width(), 420.0);
        cfg.columns_mut(PaneId::SLOT_1).set_name_width(20.0);
        assert_eq!(cfg.columns(PaneId::SLOT_1).name_width(), 80.0);
        cfg.columns_mut(PaneId::SLOT_1).set_name_width(2000.0);
        assert_eq!(cfg.columns(PaneId::SLOT_1).name_width(), 960.0);
        assert_eq!(
            cfg.columns(PaneId::SLOT_2).name_width(),
            DEFAULT_NAME_COLUMN_WIDTH
        );
        cfg.columns_mut(PaneId::SLOT_1).reset_column_widths();
        assert_eq!(
            cfg.columns(PaneId::SLOT_1).name_width(),
            DEFAULT_NAME_COLUMN_WIDTH
        );
        assert_eq!(
            cfg.columns(PaneId::SLOT_1)
                .column_width(ColumnKind::Modified),
            ColumnKind::Modified.default_width()
        );
        // Order preserved after resetting widths.
        assert_eq!(
            cfg.columns(PaneId::SLOT_1).visible_columns[0],
            ColumnKind::Created
        );
        // Right pane width unchanged.
        assert_eq!(
            cfg.columns(PaneId::SLOT_2)
                .column_width(ColumnKind::Modified),
            250.0
        );
    }

    #[test]
    fn clamp_metrics_rejects_minimized_coords_and_dedups_columns_and_searches() {
        let mut cfg = AppConfig::default();
        cfg.window_geometry.x = Some(-32000.0);
        cfg.window_geometry.y = Some(40000.0);
        cfg.left_columns.visible_columns = vec![
            ColumnKind::Size,
            ColumnKind::Modified,
            ColumnKind::Size,
            ColumnKind::Created,
        ];
        cfg.right_columns.visible_columns = vec![ColumnKind::Extension, ColumnKind::Extension];
        cfg.recent_searches = (0..15).map(|i| format!(" q{i} ")).collect();
        cfg.recent_searches.insert(2, "Q0".into());

        cfg.clamp_metrics();
        assert_eq!(cfg.window_geometry.x, None);
        assert_eq!(cfg.window_geometry.y, None);
        assert_eq!(
            cfg.left_columns.visible_columns,
            vec![ColumnKind::Size, ColumnKind::Modified, ColumnKind::Created]
        );
        assert_eq!(
            cfg.right_columns.visible_columns,
            vec![ColumnKind::Extension]
        );
        assert_eq!(cfg.recent_searches.len(), 10);
        assert_eq!(cfg.recent_searches[0], "q0");
    }

    #[test]
    fn atomic_write_toml_handles_bare_filename_and_refuses_directory() {
        struct CwdGuard(PathBuf);
        impl Drop for CwdGuard {
            fn drop(&mut self) {
                let _ = std::env::set_current_dir(&self.0);
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let cfg = AppConfig::default();
        {
            let _guard = CwdGuard(std::env::current_dir().unwrap());
            std::env::set_current_dir(dir.path()).unwrap();
            let bare_res = atomic_write_toml(Path::new("bare.toml"), &cfg);
            assert!(bare_res.is_ok());
            assert!(dir.path().join("bare.toml").is_file());
        }

        let sub = dir.path().join("a_dir");
        fs::create_dir(&sub).unwrap();
        assert!(atomic_write_toml(&sub, &cfg).is_err());
    }

    #[test]
    fn clamp_metrics_preserves_preset_on_corrupt_tree_and_keeps_valid_custom_tree() {
        let mut cfg = AppConfig {
            layout_preset: LayoutPreset::Quad,
            layout_tree: PaneNode::Split {
                id: 1,
                dir: SplitDir::Row,
                ratio: 0.5,
                first: Box::new(PaneNode::leaf(PaneId::SLOT_1)),
                second: Box::new(PaneNode::leaf(PaneId::SLOT_1)),
            },
            ..AppConfig::default()
        };
        cfg.clamp_metrics();
        assert_eq!(cfg.layout_preset, LayoutPreset::Quad);
        assert_eq!(cfg.layout_tree.detect_preset(), Some(LayoutPreset::Quad));

        // Valid custom tree (Left1Right2) must not be discarded or poison layout_preset_trees.
        let custom = PaneNode::split(
            1,
            SplitDir::Row,
            0.4,
            PaneNode::leaf(PaneId::SLOT_1),
            PaneNode::split(
                2,
                SplitDir::Column,
                0.5,
                PaneNode::leaf(PaneId::SLOT_2),
                PaneNode::leaf(PaneId::SLOT_3),
            ),
        );
        cfg.record_layout_state(LayoutPreset::Quad, &custom, None);
        cfg.clamp_metrics();
        assert_eq!(cfg.layout_tree.visible_panes().len(), 3);
        assert_eq!(
            cfg.preset_tree_snapshot(LayoutPreset::Quad)
                .and_then(|t| t.detect_preset()),
            Some(LayoutPreset::Quad)
        );
    }
}
