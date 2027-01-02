use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use rc_vfs::VfsPath;
use serde::{Deserialize, Serialize};

use crate::pane::PaneId;

/// Normalize a drive/filesystem root path to match `DriveInfo::label` (e.g. `D:\` -> `D:`, `/` -> `/`).
pub fn drive_root_label(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let stripped = rc_vfs::strip_extended_path_prefix(&raw);
    let bytes = stripped.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        format!("{}:", (bytes[0] as char).to_ascii_uppercase())
    } else {
        stripped
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TabId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TabLockMode {
    #[default]
    Unlocked,
    /// Pure TC lock: clicking a subfolder spawns a new unlocked tab.
    Locked,
    /// TC "Locked, but directory changes allowed": clicking tab header snaps back to `locked_root`.
    LockedAllowDirChange,
}

impl TabLockMode {
    pub fn is_locked(self) -> bool {
        !matches!(self, Self::Unlocked)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TabColor {
    None,
    Blue,
    Green,
    Amber,
    Red,
    Purple,
    Teal,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TabState {
    pub id: TabId,
    pub current_path: VfsPath,
    pub locked_root: Option<VfsPath>,
    pub lock_mode: TabLockMode,
    pub alias: Option<String>,
    pub color: TabColor,
    #[serde(skip)]
    pub back_stack: Vec<VfsPath>,
    #[serde(skip)]
    pub forward_stack: Vec<VfsPath>,
    #[serde(skip)]
    pub quick_filter: String,
}

impl TabState {
    pub fn new(id: TabId, path: VfsPath) -> Self {
        Self {
            id,
            current_path: path,
            locked_root: None,
            lock_mode: TabLockMode::Unlocked,
            alias: None,
            color: TabColor::None,
            back_stack: Vec::new(),
            forward_stack: Vec::new(),
            quick_filter: String::new(),
        }
    }

    pub fn display_title(&self) -> String {
        if let Some(alias) = self.alias.as_deref().filter(|s| !s.is_empty()) {
            return alias.to_string();
        }
        if self.lock_mode.is_locked() {
            if let Some(root) = &self.locked_root {
                let root_name = root.display_name();
                if self.lock_mode == TabLockMode::LockedAllowDirChange && self.current_path != *root
                {
                    return format!("{} ({})", root_name, self.current_path.display_name());
                }
                return root_name;
            }
        }
        self.current_path.display_name()
    }

    pub fn effective_target_root(&self) -> &VfsPath {
        self.locked_root.as_ref().unwrap_or(&self.current_path)
    }

    pub fn set_lock_mode(&mut self, mode: TabLockMode) {
        self.lock_mode = mode;
        if mode.is_locked() {
            if self.locked_root.is_none() {
                self.locked_root = Some(self.current_path.clone());
            }
            if mode == TabLockMode::Locked {
                if let Some(root) = self.locked_root.clone() {
                    if self.current_path != root {
                        self.current_path = root;
                        self.back_stack.clear();
                        self.forward_stack.clear();
                    }
                }
            }
        } else {
            self.locked_root = None;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TabCloseResult {
    Closed(TabId),
    BlockedLocked,
    BlockedLastTab,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PersistedPaneTabs {
    pub active: usize,
    pub tabs: Vec<TabState>,
}

fn default_v2_version() -> u32 {
    PersistedTabs::CURRENT_VERSION
}

/// V2 multi-pane persisted tab state (`tabs.toml`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedTabs {
    #[serde(default = "default_v2_version")]
    pub version: u32,
    pub active_pane: PaneId,
    #[serde(default)]
    pub last_active_pane: Option<PaneId>,
    /// Keyed by `PaneId::as_key()` (`"0"`, `"1"`, `"2"`, `"3"`), including dormant panes.
    #[serde(default)]
    pub panes: BTreeMap<String, PersistedPaneTabs>,
}

impl Default for PersistedTabs {
    fn default() -> Self {
        Self {
            version: Self::CURRENT_VERSION,
            active_pane: PaneId::SLOT_1,
            last_active_pane: Some(PaneId::SLOT_2),
            panes: BTreeMap::new(),
        }
    }
}

impl PersistedTabs {
    pub const CURRENT_VERSION: u32 = 2;

    pub fn pane_tabs(&self, pane: PaneId) -> Option<&PersistedPaneTabs> {
        self.panes.get(&pane.as_key())
    }

    pub fn from_legacy(legacy: PersistedTabsLegacy) -> Self {
        let mut panes = BTreeMap::new();
        panes.insert(
            PaneId::SLOT_1.as_key(),
            PersistedPaneTabs {
                active: legacy.left_active,
                tabs: legacy.left,
            },
        );
        panes.insert(
            PaneId::SLOT_2.as_key(),
            PersistedPaneTabs {
                active: legacy.right_active,
                tabs: legacy.right,
            },
        );
        Self {
            version: Self::CURRENT_VERSION,
            active_pane: PaneId::SLOT_1,
            last_active_pane: Some(PaneId::SLOT_2),
            panes,
        }
    }
}

/// Legacy v1 dual-pane `tabs.toml` format kept for automatic migration.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PersistedTabsLegacy {
    pub left_active: usize,
    pub right_active: usize,
    pub left: Vec<TabState>,
    pub right: Vec<TabState>,
}

/// Untagged wire wrapper so `load_toml_or_default` accepts both v2 and legacy `tabs.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PersistedTabsFile {
    V2(PersistedTabs),
    Legacy(PersistedTabsLegacy),
}

impl Default for PersistedTabsFile {
    fn default() -> Self {
        Self::V2(PersistedTabs::default())
    }
}

impl PersistedTabsFile {
    pub fn into_persisted(self) -> PersistedTabs {
        match self {
            Self::V2(v2) => v2,
            Self::Legacy(leg) => PersistedTabs::from_legacy(leg),
        }
    }
}

const MAX_CLOSED_HISTORY: usize = 50;

#[derive(Debug, Clone)]
pub struct PaneTabManager {
    tabs: Vec<TabState>,
    active_index: usize,
    next_id: u64,
    closed_history: Vec<TabState>,
}

impl PaneTabManager {
    pub fn new(initial_path: VfsPath) -> Self {
        Self {
            tabs: vec![TabState::new(TabId(1), initial_path)],
            active_index: 0,
            next_id: 2,
            closed_history: Vec::new(),
        }
    }

    pub fn from_persisted(mut tabs: Vec<TabState>, active_index: usize, fallback: VfsPath) -> Self {
        if tabs.is_empty() {
            return Self::new(fallback);
        }
        let max_id = tabs.iter().map(|t| t.id.0).fold(0u64, u64::max);
        let mut next_id = max_id.saturating_add(1);
        let mut seen_ids = std::collections::HashSet::with_capacity(tabs.len());
        for t in &mut tabs {
            if !seen_ids.insert(t.id) {
                t.id = TabId(next_id);
                next_id = next_id.saturating_add(1);
                seen_ids.insert(t.id);
            }
            // Reset LockedAllowDirChange tabs back to their locked root on startup,
            // unlock tabs whose locked_root was an ephemeral VirtualList,
            // and clear any stale locked_root on Unlocked tabs.
            if t.lock_mode.is_locked() {
                if let Some(root) = t.locked_root.clone() {
                    if matches!(root, VfsPath::VirtualList { .. }) {
                        t.lock_mode = TabLockMode::Unlocked;
                        t.locked_root = None;
                    } else {
                        t.current_path = root;
                    }
                } else if matches!(t.current_path, VfsPath::VirtualList { .. }) {
                    t.lock_mode = TabLockMode::Unlocked;
                    t.locked_root = None;
                } else {
                    t.locked_root = Some(t.current_path.clone());
                }
            } else {
                t.locked_root = None;
            }
            t.back_stack.clear();
            t.forward_stack.clear();
        }
        let active = active_index.min(tabs.len() - 1);
        Self {
            tabs,
            active_index: active,
            next_id,
            closed_history: Vec::new(),
        }
    }

    fn push_closed_history(&mut self, tab: TabState) {
        if self.closed_history.len() >= MAX_CLOSED_HISTORY {
            let overflow = self.closed_history.len() + 1 - MAX_CLOSED_HISTORY;
            self.closed_history.drain(..overflow);
        }
        self.closed_history.push(tab);
    }

    pub fn tabs(&self) -> &[TabState] {
        &self.tabs
    }

    pub fn active_index(&self) -> usize {
        self.active_index
    }

    pub fn active_tab(&self) -> &TabState {
        &self.tabs[self.active_index]
    }

    pub fn active_tab_mut(&mut self) -> &mut TabState {
        &mut self.tabs[self.active_index]
    }

    pub fn tab_by_id(&self, id: TabId) -> Option<&TabState> {
        self.tabs.iter().find(|t| t.id == id)
    }

    pub fn tab_by_id_mut(&mut self, id: TabId) -> Option<&mut TabState> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    pub fn open_tab(&mut self, path: VfsPath, activate: bool) -> TabId {
        let id = TabId(self.next_id);
        self.next_id += 1;
        self.tabs.push(TabState::new(id, path));
        if activate {
            self.active_index = self.tabs.len() - 1;
        }
        id
    }

    pub fn select_tab(&mut self, index: usize) -> bool {
        if index < self.tabs.len() {
            self.active_index = index;
            true
        } else {
            false
        }
    }

    /// Navigate respecting TC lock semantics. Returns the active TabId after navigation.
    pub fn navigate(&mut self, target: VfsPath) -> TabId {
        let current = &self.tabs[self.active_index];
        if current.lock_mode == TabLockMode::Locked && current.current_path != target {
            return self.open_tab(target, true);
        }
        let tab = &mut self.tabs[self.active_index];
        if tab.current_path != target {
            let prev = std::mem::replace(&mut tab.current_path, target);
            tab.back_stack.push(prev);
            tab.forward_stack.clear();
        }
        tab.id
    }

    /// Navigate directly to parent directory, or up to `VfsPath::Drives` from a drive/filesystem root.
    /// Returns the target path and child/drive label for cursor restore.
    pub fn navigate_up(&mut self) -> Option<(VfsPath, String)> {
        match self.active_tab().current_path.clone() {
            VfsPath::Local(cur) => {
                if let Some(parent) = cur.parent() {
                    if !parent.as_os_str().is_empty() && parent != cur.as_path() {
                        let child_name = cur
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        let target = VfsPath::Local(parent.to_path_buf());
                        self.navigate(target.clone());
                        return Some((target, child_name));
                    }
                }
                let label = drive_root_label(&cur);
                self.navigate(VfsPath::Drives);
                Some((VfsPath::Drives, label))
            }
            VfsPath::Drives => None,
            VfsPath::VirtualList { .. } => {
                self.navigate(VfsPath::Drives);
                Some((VfsPath::Drives, String::new()))
            }
        }
    }

    /// Clicking a `LockedAllowDirChange` (or `Locked`) tab header snaps back to `locked_root`
    /// whether the tab was already active or we are switching back to it from another tab.
    pub fn click_tab_header(&mut self, index: usize) -> bool {
        if index >= self.tabs.len() {
            return false;
        }
        let switched = index != self.active_index;
        self.active_index = index;
        let tab = &mut self.tabs[index];
        if tab.lock_mode.is_locked() {
            if let Some(root) = tab.locked_root.clone() {
                if tab.current_path != root {
                    let prev = std::mem::replace(&mut tab.current_path, root);
                    tab.back_stack.push(prev);
                    tab.forward_stack.clear();
                    return true;
                }
            }
        }
        switched
    }

    pub fn close_tab(&mut self, index: usize) -> TabCloseResult {
        if index >= self.tabs.len() {
            return TabCloseResult::BlockedLastTab;
        }
        if self.tabs[index].lock_mode.is_locked() {
            return TabCloseResult::BlockedLocked;
        }
        self.force_close_tab(index)
    }

    /// Close the tab at `index` even if locked (still blocks closing the last remaining tab).
    pub fn force_close_tab(&mut self, index: usize) -> TabCloseResult {
        if index >= self.tabs.len() || self.tabs.len() <= 1 {
            return TabCloseResult::BlockedLastTab;
        }
        let removed = self.tabs.remove(index);
        let id = removed.id;
        self.push_closed_history(removed);
        if self.active_index >= self.tabs.len() {
            self.active_index = self.tabs.len() - 1;
        } else if index < self.active_index {
            self.active_index -= 1;
        }
        TabCloseResult::Closed(id)
    }

    pub fn duplicate_tab(&mut self, index: usize) -> Option<TabId> {
        let path = self.tabs.get(index)?.current_path.clone();
        let id = TabId(self.next_id);
        self.next_id += 1;
        let insert_at = (index + 1).min(self.tabs.len());
        self.tabs.insert(insert_at, TabState::new(id, path));
        self.active_index = insert_at;
        Some(id)
    }

    /// Close all unlocked tabs except `keep_index`. Locked tabs are preserved.
    pub fn close_other_tabs(&mut self, keep_index: usize) -> usize {
        if keep_index >= self.tabs.len() {
            return 0;
        }
        let keep_id = self.tabs[keep_index].id;
        let mut kept = Vec::with_capacity(self.tabs.len());
        let mut closing = Vec::new();
        for (i, tab) in self.tabs.drain(..).enumerate() {
            if i == keep_index || tab.lock_mode.is_locked() {
                kept.push(tab);
            } else {
                closing.push(tab);
            }
        }
        self.tabs = kept;
        let closed = closing.len();
        for tab in closing {
            self.push_closed_history(tab);
        }
        self.active_index = self.tabs.iter().position(|t| t.id == keep_id).unwrap_or(0);
        closed
    }

    /// Close all unlocked tabs to the right of `from_index`. Locked tabs are preserved.
    pub fn close_tabs_to_right(&mut self, from_index: usize) -> usize {
        if from_index >= self.tabs.len() {
            return 0;
        }
        let active_id = self.tabs[self.active_index].id;
        let mut kept = Vec::with_capacity(self.tabs.len());
        let mut closing = Vec::new();
        for (i, tab) in self.tabs.drain(..).enumerate() {
            if i <= from_index || tab.lock_mode.is_locked() {
                kept.push(tab);
            } else {
                closing.push(tab);
            }
        }
        self.tabs = kept;
        let closed = closing.len();
        for tab in closing {
            self.push_closed_history(tab);
        }
        self.active_index = self
            .tabs
            .iter()
            .position(|t| t.id == active_id)
            .unwrap_or_else(|| from_index.min(self.tabs.len() - 1));
        closed
    }

    /// Recently closed tabs, newest last. They can still be reopened, so their
    /// resources must be kept alive.
    pub fn closed_history(&self) -> &[TabState] {
        &self.closed_history
    }

    pub fn reopen_closed_tab(&mut self) -> Option<TabId> {
        let mut tab = self.closed_history.pop()?;
        let id = TabId(self.next_id);
        self.next_id += 1;
        tab.id = id;
        tab.lock_mode = TabLockMode::Unlocked;
        tab.locked_root = None;
        self.tabs.push(tab);
        self.active_index = self.tabs.len() - 1;
        Some(id)
    }

    pub fn go_back(&mut self) -> Option<VfsPath> {
        if self.active_tab().lock_mode == TabLockMode::Locked {
            return None;
        }
        let tab = self.active_tab_mut();
        let prev = tab.back_stack.pop()?;
        let cur = std::mem::replace(&mut tab.current_path, prev.clone());
        tab.forward_stack.push(cur);
        Some(prev)
    }

    pub fn go_forward(&mut self) -> Option<VfsPath> {
        if self.active_tab().lock_mode == TabLockMode::Locked {
            return None;
        }
        let tab = self.active_tab_mut();
        let next = tab.forward_stack.pop()?;
        let cur = std::mem::replace(&mut tab.current_path, next.clone());
        tab.back_stack.push(cur);
        Some(next)
    }

    pub fn cycle_tab(&mut self, delta: isize) -> bool {
        if self.tabs.len() <= 1 {
            return false;
        }
        let next =
            (self.active_index as isize + delta).rem_euclid(self.tabs.len() as isize) as usize;
        self.select_tab(next)
    }

    /// Move the tab at `from` to index `to`, keeping the currently active tab selected.
    pub fn move_tab(&mut self, from: usize, to: usize) -> bool {
        if from >= self.tabs.len() || to >= self.tabs.len() || from == to {
            return false;
        }
        let active_id = self.tabs[self.active_index].id;
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        if let Some(pos) = self.tabs.iter().position(|t| t.id == active_id) {
            self.active_index = pos;
        }
        true
    }

    /// Insert a clone of `source` (with a fresh `TabId`) at `index` (clamped to `0..=len`).
    /// Preserves path, alias, color, lock mode, locked root, and current quick filter.
    pub fn insert_cloned_tab(&mut self, source: &TabState, index: usize, activate: bool) -> TabId {
        self.insert_cloned_tab_with_history(source, index, activate, false)
    }

    /// Insert a clone of `source` (with a fresh `TabId`) at `index`, optionally preserving
    /// navigation `back_stack` and `forward_stack` (used when moving a tab across panes).
    pub fn insert_cloned_tab_with_history(
        &mut self,
        source: &TabState,
        index: usize,
        activate: bool,
        preserve_history: bool,
    ) -> TabId {
        let id = TabId(self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        let mut cloned = source.clone();
        cloned.id = id;
        if !preserve_history {
            cloned.back_stack.clear();
            cloned.forward_stack.clear();
        }
        let insert_at = index.min(self.tabs.len());
        self.tabs.insert(insert_at, cloned);
        if activate {
            self.active_index = insert_at;
        } else if insert_at <= self.active_index {
            self.active_index = (self.active_index + 1).min(self.tabs.len() - 1);
        }
        id
    }

    /// Remove the tab at `index` for transferring to another pane.
    /// Returns `None` if it is the last remaining tab or (when `!allow_locked`) is locked.
    pub fn remove_tab_for_transfer(
        &mut self,
        index: usize,
        allow_locked: bool,
    ) -> Option<TabState> {
        if self.tabs.len() <= 1 || index >= self.tabs.len() {
            return None;
        }
        if !allow_locked && self.tabs[index].lock_mode.is_locked() {
            return None;
        }
        let removed = self.tabs.remove(index);
        if self.active_index >= self.tabs.len() {
            self.active_index = self.tabs.len() - 1;
        } else if index < self.active_index {
            self.active_index -= 1;
        }
        Some(removed)
    }

    pub fn can_go_back(&self) -> bool {
        self.active_tab().lock_mode != TabLockMode::Locked
            && !self.active_tab().back_stack.is_empty()
    }

    pub fn can_go_forward(&self) -> bool {
        self.active_tab().lock_mode != TabLockMode::Locked
            && !self.active_tab().forward_stack.is_empty()
    }

    pub fn target_path_for_tab(&self, id: TabId) -> Option<PathBuf> {
        let tab = self.tab_by_id(id)?;
        tab.current_path.as_local().map(PathBuf::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tc_locked_tab_spawns_new_tab_and_protects_close() {
        let root = VfsPath::Local(PathBuf::from("/work"));
        let sub = VfsPath::Local(PathBuf::from("/work/sub"));
        let mut mgr = PaneTabManager::new(root.clone());
        mgr.active_tab_mut().set_lock_mode(TabLockMode::Locked);

        mgr.navigate(sub.clone());
        assert_eq!(mgr.tabs().len(), 2);
        assert_eq!(mgr.tabs()[0].current_path, root);
        assert_eq!(mgr.active_tab().current_path, sub);
        assert_eq!(mgr.close_tab(0), TabCloseResult::BlockedLocked);
    }

    #[test]
    fn locked_allow_dir_change_snaps_back_and_resets_on_startup() {
        let root = VfsPath::Local(PathBuf::from("/projects"));
        let sub = VfsPath::Local(PathBuf::from("/projects/app"));
        let mut mgr = PaneTabManager::new(root.clone());
        mgr.active_tab_mut()
            .set_lock_mode(TabLockMode::LockedAllowDirChange);

        mgr.navigate(sub.clone());
        assert_eq!(mgr.tabs().len(), 1);
        assert_eq!(mgr.active_tab().current_path, sub);
        assert!(mgr.click_tab_header(0));
        assert_eq!(mgr.active_tab().current_path, root);

        mgr.navigate(sub);
        let persisted = mgr.tabs().to_vec();
        let restored = PaneTabManager::from_persisted(persisted, 0, VfsPath::Local("/".into()));
        assert_eq!(restored.active_tab().current_path, root);
    }

    #[test]
    fn close_and_reopen_unlocked_tab() {
        let mut mgr = PaneTabManager::new(VfsPath::Local("/a".into()));
        mgr.open_tab(VfsPath::Local("/b".into()), true);
        let TabCloseResult::Closed(closed_id) = mgr.close_tab(1) else {
            panic!("expected closed");
        };
        assert_eq!(closed_id, TabId(2));
        assert!(mgr.reopen_closed_tab().is_some());
        assert_eq!(mgr.active_tab().current_path, VfsPath::Local("/b".into()));
    }

    #[test]
    fn locked_allow_dir_change_resets_when_switching_back_from_another_tab() {
        let root = VfsPath::Local(PathBuf::from("/projects"));
        let sub = VfsPath::Local(PathBuf::from("/projects/app"));
        let other = VfsPath::Local(PathBuf::from("/downloads"));
        let mut mgr = PaneTabManager::new(root.clone());
        mgr.active_tab_mut()
            .set_lock_mode(TabLockMode::LockedAllowDirChange);

        mgr.navigate(sub);
        assert_eq!(mgr.active_tab().display_title(), "projects (app)");

        mgr.open_tab(other, true);
        assert_eq!(mgr.active_index(), 1);

        // Switching back to locked-allow tab must snap back to its locked_root.
        assert!(mgr.click_tab_header(0));
        assert_eq!(mgr.active_index(), 0);
        assert_eq!(mgr.active_tab().current_path, root);
        assert_eq!(mgr.active_tab().display_title(), "projects");
    }

    #[test]
    fn locked_tab_blocks_back_forward_and_navigate_up_spawns_new_tab() {
        let root = VfsPath::Local(PathBuf::from("/work/team"));
        let mut mgr = PaneTabManager::new(root.clone());
        mgr.active_tab_mut()
            .back_stack
            .push(VfsPath::Local(PathBuf::from("/elsewhere")));
        mgr.active_tab_mut().set_lock_mode(TabLockMode::Locked);

        assert!(mgr.go_back().is_none());
        assert!(mgr.go_forward().is_none());
        assert_eq!(mgr.active_tab().current_path, root);

        assert!(mgr.navigate_up().is_some());
        assert_eq!(mgr.tabs().len(), 2);
        assert_eq!(mgr.tabs()[0].current_path, root);
        assert_eq!(
            mgr.active_tab().current_path,
            VfsPath::Local(PathBuf::from("/work"))
        );
    }

    #[test]
    fn switching_locked_allow_to_pure_locked_snaps_to_root() {
        let root = VfsPath::Local(PathBuf::from("/repo"));
        let sub = VfsPath::Local(PathBuf::from("/repo/src"));
        let mut mgr = PaneTabManager::new(root.clone());
        mgr.active_tab_mut()
            .set_lock_mode(TabLockMode::LockedAllowDirChange);
        mgr.navigate(sub);
        assert_ne!(mgr.active_tab().current_path, root);

        mgr.active_tab_mut().set_lock_mode(TabLockMode::Locked);
        assert_eq!(mgr.active_tab().current_path, root);
        assert_eq!(mgr.active_tab().display_title(), "repo");
    }

    #[test]
    fn navigate_up_from_filesystem_root_enters_drives_view() {
        let mut mgr = PaneTabManager::new(VfsPath::Local(PathBuf::from("/")));
        assert_eq!(mgr.navigate_up(), Some((VfsPath::Drives, "/".to_string())));
        assert_eq!(mgr.active_tab().current_path, VfsPath::Drives);
        assert_eq!(mgr.navigate_up(), None);
    }

    #[test]
    fn drive_root_label_normalizes_windows_and_unix_roots() {
        assert_eq!(drive_root_label(Path::new(r"D:\")), "D:");
        assert_eq!(drive_root_label(Path::new("d:/")), "D:");
        assert_eq!(drive_root_label(Path::new(r"\\?\C:\")), "C:");
        assert_eq!(drive_root_label(Path::new("/")), "/");
    }

    #[test]
    fn locked_tab_navigate_up_from_root_spawns_drives_tab() {
        let root = VfsPath::Local(PathBuf::from("/"));
        let mut mgr = PaneTabManager::new(root.clone());
        mgr.active_tab_mut().set_lock_mode(TabLockMode::Locked);

        assert_eq!(mgr.navigate_up(), Some((VfsPath::Drives, "/".to_string())));
        assert_eq!(mgr.tabs().len(), 2);
        assert_eq!(mgr.tabs()[0].current_path, root);
        assert_eq!(mgr.active_tab().current_path, VfsPath::Drives);
    }

    #[test]
    fn duplicate_and_bulk_close_preserve_locked_tabs() {
        let mut mgr = PaneTabManager::new(VfsPath::Local("/a".into()));
        mgr.active_tab_mut().set_lock_mode(TabLockMode::Locked);
        mgr.open_tab(VfsPath::Local("/b".into()), true);
        mgr.open_tab(VfsPath::Local("/c".into()), true);
        mgr.active_tab_mut()
            .set_lock_mode(TabLockMode::LockedAllowDirChange);
        mgr.open_tab(VfsPath::Local("/d".into()), true);

        // Duplicate /b at index 1 -> inserted at index 2.
        let dup_id = mgr.duplicate_tab(1).unwrap();
        assert_eq!(mgr.tabs().len(), 5);
        assert_eq!(mgr.tabs()[2].id, dup_id);
        assert_eq!(mgr.tabs()[2].current_path, VfsPath::Local("/b".into()));
        assert_eq!(mgr.active_index(), 2);

        // Close tabs to right of index 1 -> closes dup (/b) and /d, keeps locked /c.
        assert_eq!(mgr.close_tabs_to_right(1), 2);
        assert_eq!(mgr.tabs().len(), 3);
        assert_eq!(mgr.tabs()[0].current_path, VfsPath::Local("/a".into()));
        assert_eq!(mgr.tabs()[1].current_path, VfsPath::Local("/b".into()));
        assert_eq!(mgr.tabs()[2].current_path, VfsPath::Local("/c".into()));

        // Close other tabs keeping index 0 (/a) -> closes /b, preserves locked /c.
        assert_eq!(mgr.close_other_tabs(0), 1);
        assert_eq!(mgr.tabs().len(), 2);
        assert_eq!(mgr.tabs()[0].current_path, VfsPath::Local("/a".into()));
        assert_eq!(mgr.tabs()[1].current_path, VfsPath::Local("/c".into()));
        assert_eq!(mgr.active_index(), 0);
    }

    #[test]
    fn cycle_tab_and_history_availability() {
        let mut mgr = PaneTabManager::new(VfsPath::Local("/a".into()));
        assert!(!mgr.can_go_back());
        assert!(!mgr.can_go_forward());
        assert!(!mgr.cycle_tab(1));

        mgr.navigate(VfsPath::Local("/b".into()));
        assert!(mgr.can_go_back());
        assert!(!mgr.can_go_forward());
        mgr.go_back();
        assert!(!mgr.can_go_back());
        assert!(mgr.can_go_forward());

        mgr.open_tab(VfsPath::Local("/c".into()), true);
        assert_eq!(mgr.active_index(), 1);
        assert!(mgr.cycle_tab(1));
        assert_eq!(mgr.active_index(), 0);
        assert!(mgr.cycle_tab(-1));
        assert_eq!(mgr.active_index(), 1);

        mgr.active_tab_mut().set_lock_mode(TabLockMode::Locked);
        mgr.active_tab_mut()
            .back_stack
            .push(VfsPath::Local("/x".into()));
        assert!(!mgr.can_go_back());
    }

    #[test]
    fn move_tab_reorders_and_preserves_active_tab() {
        let mut mgr = PaneTabManager::new(VfsPath::Local("/a".into()));
        let id_a = mgr.tabs()[0].id;
        let id_b = mgr.open_tab(VfsPath::Local("/b".into()), false);
        let id_c = mgr.open_tab(VfsPath::Local("/c".into()), true);
        assert_eq!(mgr.active_index(), 2);

        // No-op & out-of-bounds
        assert!(!mgr.move_tab(1, 1));
        assert!(!mgr.move_tab(0, 5));
        assert!(!mgr.move_tab(5, 0));

        // Move active tab /c from 2 -> 0
        assert!(mgr.move_tab(2, 0));
        assert_eq!(
            mgr.tabs().iter().map(|t| t.id).collect::<Vec<_>>(),
            vec![id_c, id_a, id_b]
        );
        assert_eq!(mgr.active_index(), 0);
        assert_eq!(mgr.active_tab().id, id_c);

        // Move inactive tab /b from 2 -> 0 (shifts active /c from 0 -> 1)
        assert!(mgr.move_tab(2, 0));
        assert_eq!(
            mgr.tabs().iter().map(|t| t.id).collect::<Vec<_>>(),
            vec![id_b, id_c, id_a]
        );
        assert_eq!(mgr.active_index(), 1);
        assert_eq!(mgr.active_tab().id, id_c);
    }

    #[test]
    fn cross_pane_tab_transfer_clone_and_remove_rules() {
        let mut src = PaneTabManager::new(VfsPath::Local("/a".into()));
        src.open_tab(VfsPath::Local("/b".into()), true);
        src.active_tab_mut().alias = Some("Work".into());
        src.active_tab_mut().color = TabColor::Blue;
        src.active_tab_mut().quick_filter = "report 2026".into();

        let mut dst = PaneTabManager::new(VfsPath::Local("/x".into()));
        let cloned_id = dst.insert_cloned_tab(src.active_tab(), 0, true);
        assert_eq!(dst.tabs().len(), 2);
        assert_eq!(dst.active_index(), 0);
        assert_eq!(dst.active_tab().id, cloned_id);
        assert_eq!(dst.active_tab().alias.as_deref(), Some("Work"));
        assert_eq!(dst.active_tab().color, TabColor::Blue);
        assert_eq!(dst.active_tab().quick_filter, "report 2026");

        // Moving locked tab is blocked when !allow_locked, allowed when allow_locked.
        src.tabs[0].set_lock_mode(TabLockMode::Locked);
        assert!(src.remove_tab_for_transfer(0, false).is_none());

        // Moving unlocked tab when len > 1 succeeds.
        let removed = src
            .remove_tab_for_transfer(1, false)
            .expect("should remove");
        assert_eq!(removed.alias.as_deref(), Some("Work"));
        assert_eq!(src.tabs().len(), 1);

        // Moving the last remaining tab is blocked even when allow_locked = true.
        src.tabs[0].set_lock_mode(TabLockMode::Unlocked);
        assert!(src.remove_tab_for_transfer(0, true).is_none());

        // Moving locked tab when len > 1 and allow_locked = true succeeds.
        src.open_tab(VfsPath::Local("/c".into()), false);
        src.tabs[0].set_lock_mode(TabLockMode::Locked);
        let moved_locked = src.remove_tab_for_transfer(0, true).expect("move locked");
        assert!(moved_locked.lock_mode.is_locked());
        assert_eq!(src.tabs().len(), 1);

        // Force-close locked tab works when len > 1, blocks last tab.
        src.open_tab(VfsPath::Local("/d".into()), false);
        src.tabs[0].set_lock_mode(TabLockMode::Locked);
        assert_eq!(src.close_tab(0), TabCloseResult::BlockedLocked);
        assert!(matches!(src.force_close_tab(0), TabCloseResult::Closed(_)));
        assert_eq!(src.force_close_tab(0), TabCloseResult::BlockedLastTab);
    }

    #[test]
    fn cycle_tab_preserves_locked_allow_dir_change_subpath() {
        let root = VfsPath::Local(PathBuf::from("/proj"));
        let sub = VfsPath::Local(PathBuf::from("/proj/sub"));
        let mut mgr = PaneTabManager::new(root.clone());
        mgr.active_tab_mut()
            .set_lock_mode(TabLockMode::LockedAllowDirChange);
        mgr.navigate(sub.clone());
        mgr.open_tab(VfsPath::Local(PathBuf::from("/other")), true);

        assert!(mgr.cycle_tab(1));
        assert_eq!(mgr.active_index(), 0);
        assert_eq!(mgr.active_tab().current_path, sub);
        assert_eq!(mgr.active_tab().locked_root, Some(root));
    }

    #[test]
    fn from_persisted_dedups_tab_ids_and_caps_closed_history() {
        let mut a = TabState::new(TabId(5), VfsPath::Local("/a".into()));
        a.alias = Some("A".into());
        let mut b = TabState::new(TabId(5), VfsPath::Local("/b".into()));
        b.alias = Some("B".into());
        let mut mgr = PaneTabManager::from_persisted(vec![a, b], 0, VfsPath::Local("/".into()));
        assert_ne!(mgr.tabs()[0].id, mgr.tabs()[1].id);

        for i in 0..60 {
            mgr.open_tab(VfsPath::Local(format!("/d{i}").into()), true);
            let idx = mgr.active_index();
            mgr.close_tab(idx);
        }
        assert!(mgr.closed_history.len() <= MAX_CLOSED_HISTORY);
    }

    #[test]
    fn persisted_tabs_migrates_legacy_and_roundtrips_v2() {
        let mut left_tab = TabState::new(TabId(1), VfsPath::Local("/left".into()));
        left_tab.set_lock_mode(TabLockMode::Locked);
        let right_tab = TabState::new(TabId(2), VfsPath::Local("/right".into()));
        let legacy = PersistedTabsLegacy {
            left_active: 0,
            right_active: 0,
            left: vec![left_tab.clone()],
            right: vec![right_tab.clone()],
        };
        let legacy_toml = toml::to_string_pretty(&legacy).unwrap();
        let parsed: PersistedTabsFile = toml::from_str(&legacy_toml).unwrap();
        let migrated = parsed.into_persisted();
        assert_eq!(migrated.version, PersistedTabs::CURRENT_VERSION);
        assert_eq!(migrated.active_pane, PaneId::SLOT_1);
        assert_eq!(migrated.last_active_pane, Some(PaneId::SLOT_2));
        assert_eq!(
            migrated.pane_tabs(PaneId::SLOT_1).unwrap().tabs[0].lock_mode,
            TabLockMode::Locked
        );
        assert_eq!(
            migrated.pane_tabs(PaneId::SLOT_2).unwrap().tabs[0].current_path,
            VfsPath::Local("/right".into())
        );

        // V2 roundtrip preserves dormant pane slots (#3 / #4).
        let mut v2 = migrated;
        v2.active_pane = PaneId::SLOT_3;
        v2.last_active_pane = Some(PaneId::SLOT_1);
        v2.panes.insert(
            PaneId::SLOT_3.as_key(),
            PersistedPaneTabs {
                active: 0,
                tabs: vec![TabState::new(TabId(3), VfsPath::Local("/p3".into()))],
            },
        );
        v2.panes.insert(
            PaneId::SLOT_4.as_key(),
            PersistedPaneTabs {
                active: 0,
                tabs: vec![TabState::new(TabId(4), VfsPath::Local("/p4".into()))],
            },
        );
        let v2_toml = toml::to_string_pretty(&v2).unwrap();
        let loaded: PersistedTabsFile = toml::from_str(&v2_toml).unwrap();
        let roundtrip = loaded.into_persisted();
        assert_eq!(roundtrip.active_pane, PaneId::SLOT_3);
        assert_eq!(roundtrip.last_active_pane, Some(PaneId::SLOT_1));
        assert_eq!(
            roundtrip.pane_tabs(PaneId::SLOT_4).unwrap().tabs[0].current_path,
            VfsPath::Local("/p4".into())
        );
    }

    #[test]
    fn from_persisted_unlocks_virtual_list_locked_root() {
        let mut tab = TabState::new(TabId(1), VfsPath::Local("/real".into()));
        tab.lock_mode = TabLockMode::LockedAllowDirChange;
        tab.locked_root = Some(VfsPath::VirtualList {
            id: "dead-search".into(),
            title: "Search".into(),
        });
        let restored = PaneTabManager::from_persisted(vec![tab], 0, VfsPath::Local("/".into()));
        let t = restored.active_tab();
        assert_eq!(t.lock_mode, TabLockMode::Unlocked);
        assert_eq!(t.locked_root, None);
        assert_eq!(t.current_path, VfsPath::Local("/real".into()));
    }

    #[test]
    fn persisted_tabs_v2_missing_version_defaults_to_current() {
        let raw = r#"
active_pane = 0
last_active_pane = 1

[panes.0]
active = 0

[[panes.0.tabs]]
id = 1
lock_mode = "unlocked"
color = "none"

[panes.0.tabs.current_path]
Local = "/tmp"
"#;
        let parsed: PersistedTabsFile = toml::from_str(raw).unwrap();
        let v2 = parsed.into_persisted();
        assert_eq!(v2.version, PersistedTabs::CURRENT_VERSION);
        assert_eq!(v2.active_pane, PaneId::SLOT_1);
        assert_eq!(
            v2.pane_tabs(PaneId::SLOT_1).unwrap().tabs[0].current_path,
            VfsPath::Local("/tmp".into())
        );
    }
}
