use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    SwitchPane,
    CopyToOpposite,
    MoveToOpposite,
    NewFolder,
    NewFile,
    Rename,
    DeleteTrash,
    DeletePermanent,
    SelectToggle,
    SelectAll,
    NavigateUp,
    NavigateBack,
    NavigateForward,
    NewTab,
    CloseTab,
    ReopenClosedTab,
    ResetLockedTab,
    ToggleHidden,
    FocusQuickFilter,
    ClearQuickFilter,
    OpenSearch,
    OpenHotlist,
    CopyClipboard,
    CutClipboard,
    PasteClipboard,
    Refresh,
    CycleSplitLayout,
    MultiRename,
    CompareDirs,
    SelectMask,
    DeselectMask,
    SelectSameExt,
}

impl Action {
    pub const ALL: [Self; 32] = [
        Self::SwitchPane,
        Self::CopyToOpposite,
        Self::MoveToOpposite,
        Self::NewFolder,
        Self::NewFile,
        Self::Rename,
        Self::MultiRename,
        Self::DeleteTrash,
        Self::DeletePermanent,
        Self::SelectToggle,
        Self::SelectAll,
        Self::SelectMask,
        Self::DeselectMask,
        Self::SelectSameExt,
        Self::NavigateUp,
        Self::NavigateBack,
        Self::NavigateForward,
        Self::NewTab,
        Self::CloseTab,
        Self::ReopenClosedTab,
        Self::ResetLockedTab,
        Self::ToggleHidden,
        Self::FocusQuickFilter,
        Self::ClearQuickFilter,
        Self::OpenSearch,
        Self::OpenHotlist,
        Self::CompareDirs,
        Self::CopyClipboard,
        Self::CutClipboard,
        Self::PasteClipboard,
        Self::Refresh,
        Self::CycleSplitLayout,
    ];
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyStroke {
    pub key: String,
    #[serde(default)]
    pub ctrl: bool,
    #[serde(default)]
    pub shift: bool,
    #[serde(default)]
    pub alt: bool,
}

impl KeyStroke {
    pub fn new(key: impl Into<String>, ctrl: bool, shift: bool, alt: bool) -> Self {
        Self {
            key: key.into(),
            ctrl,
            shift,
            alt,
        }
    }

    pub fn format_display(&self) -> String {
        let mut parts = Vec::new();
        if self.ctrl {
            parts.push("Ctrl");
        }
        if self.alt {
            parts.push("Alt");
        }
        if self.shift {
            parts.push("Shift");
        }
        parts.push(&self.key);
        parts.join("+")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeymapConfig {
    pub bindings: BTreeMap<Action, KeyStroke>,
}

impl Default for KeymapConfig {
    fn default() -> Self {
        let mut b = BTreeMap::new();
        b.insert(
            Action::SwitchPane,
            KeyStroke::new("tab", false, false, false),
        );
        b.insert(
            Action::CopyToOpposite,
            KeyStroke::new("f5", false, false, false),
        );
        b.insert(
            Action::MoveToOpposite,
            KeyStroke::new("f6", false, false, false),
        );
        b.insert(Action::NewFolder, KeyStroke::new("f7", false, false, false));
        b.insert(Action::NewFile, KeyStroke::new("f4", false, true, false));
        b.insert(Action::Rename, KeyStroke::new("f2", false, false, false));
        b.insert(
            Action::DeleteTrash,
            KeyStroke::new("delete", false, false, false),
        );
        b.insert(
            Action::DeletePermanent,
            KeyStroke::new("delete", false, true, false),
        );
        b.insert(
            Action::SelectToggle,
            KeyStroke::new("space", false, false, false),
        );
        b.insert(Action::SelectAll, KeyStroke::new("a", true, false, false));
        b.insert(
            Action::NavigateUp,
            KeyStroke::new("backspace", false, false, false),
        );
        b.insert(
            Action::NavigateBack,
            KeyStroke::new("left", false, false, true),
        );
        b.insert(
            Action::NavigateForward,
            KeyStroke::new("right", false, false, true),
        );
        b.insert(Action::NewTab, KeyStroke::new("t", true, false, false));
        b.insert(Action::CloseTab, KeyStroke::new("w", true, false, false));
        b.insert(
            Action::ReopenClosedTab,
            KeyStroke::new("t", true, true, false),
        );
        b.insert(
            Action::ResetLockedTab,
            KeyStroke::new("r", true, true, false),
        );
        b.insert(
            Action::ToggleHidden,
            KeyStroke::new("h", true, false, false),
        );
        b.insert(
            Action::FocusQuickFilter,
            KeyStroke::new("/", false, false, false),
        );
        b.insert(
            Action::ClearQuickFilter,
            KeyStroke::new("escape", false, false, false),
        );
        b.insert(Action::OpenSearch, KeyStroke::new("f", true, true, false));
        b.insert(Action::OpenHotlist, KeyStroke::new("d", true, false, false));
        b.insert(
            Action::CopyClipboard,
            KeyStroke::new("c", true, false, false),
        );
        b.insert(
            Action::CutClipboard,
            KeyStroke::new("x", true, false, false),
        );
        b.insert(
            Action::PasteClipboard,
            KeyStroke::new("v", true, false, false),
        );
        b.insert(Action::Refresh, KeyStroke::new("r", true, false, false));
        b.insert(
            Action::CycleSplitLayout,
            KeyStroke::new("s", true, true, false),
        );
        b.insert(Action::MultiRename, KeyStroke::new("m", true, false, false));
        b.insert(
            Action::CompareDirs,
            KeyStroke::new("f2", false, true, false),
        );
        b.insert(
            Action::SelectMask,
            KeyStroke::new("numpad+", false, false, false),
        );
        b.insert(
            Action::DeselectMask,
            KeyStroke::new("numpad-", false, false, false),
        );
        b.insert(
            Action::SelectSameExt,
            KeyStroke::new("+", false, false, true),
        );
        Self { bindings: b }
    }
}

impl KeymapConfig {
    /// Ensure any newly introduced actions get their default bindings when loading an older TOML.
    pub fn fill_missing_defaults(&mut self) {
        let defaults = Self::default();
        for (action, stroke) in defaults.bindings {
            self.bindings.entry(action).or_insert(stroke);
        }
    }

    pub fn binding(&self, action: Action) -> Option<&KeyStroke> {
        self.bindings.get(&action)
    }

    pub fn find_conflict(&self, target: Action, stroke: &KeyStroke) -> Option<Action> {
        self.bindings
            .iter()
            .find(|(&a, s)| a != target && *s == stroke)
            .map(|(&a, _)| a)
    }

    pub fn set_binding(&mut self, action: Action, stroke: KeyStroke, clear_conflict: bool) {
        if clear_conflict {
            if let Some(other) = self.find_conflict(action, &stroke) {
                self.bindings.remove(&other);
            }
        }
        self.bindings.insert(action, stroke);
    }

    pub fn clear_binding(&mut self, action: Action) {
        self.bindings.remove(&action);
    }

    pub fn reset_action(&mut self, action: Action) {
        if let Some(stroke) = Self::default().bindings.get(&action).cloned() {
            self.bindings.insert(action, stroke);
        }
    }

    pub fn reset_all(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keymap_conflict_detection_and_overwrite() {
        let mut km = KeymapConfig::default();
        let f5 = KeyStroke::new("f5", false, false, false);
        assert_eq!(
            km.find_conflict(Action::MultiRename, &f5),
            Some(Action::CopyToOpposite)
        );
        km.set_binding(Action::MultiRename, f5.clone(), true);
        assert_eq!(km.binding(Action::MultiRename), Some(&f5));
        assert_eq!(km.binding(Action::CopyToOpposite), None);
        km.reset_action(Action::CopyToOpposite);
        assert_eq!(km.binding(Action::CopyToOpposite), Some(&f5));
    }

    #[test]
    fn fill_missing_defaults_adds_new_actions_without_clobbering_custom() {
        let mut km = KeymapConfig {
            bindings: BTreeMap::new(),
        };
        let custom = KeyStroke::new("f9", false, false, false);
        km.bindings.insert(Action::Refresh, custom.clone());
        km.fill_missing_defaults();
        assert_eq!(km.binding(Action::Refresh), Some(&custom));
        assert!(km.binding(Action::MultiRename).is_some());
        assert!(km.binding(Action::CompareDirs).is_some());
    }
}
