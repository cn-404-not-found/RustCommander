//! Original UI implementations for Batch 1 Total Commander-inspired features:
//! - Multi-Rename Tool (`Ctrl+M`) with live preview, conflict detection, swap-safe execution & undo
//! - Mask Selection (`Num+` / `Num-` / Same Extension)
//! - F5 / F6 Transfer Confirm dialog with wildcard filter & Queue button
//! - Background Mini Floating Transfer Bar
//! - Directory Compare (`Shift+F2`) & Sync Checklist modal
//! - Visual Keymap Settings tab

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use gpui::{
    div, hsla, prelude::*, px, relative, AnyElement, Context, Entity, MouseButton, SharedString,
    Subscription, Window,
};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::Icon;
use gpui_kit_assets::IconName;
use rc_core::{
    atomic_write_toml, compare_directories, execute_multi_rename, t, undo_multi_rename, Action,
    CompareStatus, DirCompareResult, KeyStroke, Locale, MaskFilter, MultiRenameOptions, PaneId,
    RenameCaseMode, RenameInputItem, RenamePreviewPlan, RenameStatus, SyncDirection, TextKey,
    TransferKind, TransferStatus, DEFAULT_FAT_TIME_TOLERANCE,
};
use rc_vfs::VfsPath;

use crate::pane_view::format_size;
use crate::theme::Palette;
use crate::workspace_view::{ActiveModal, RustCommanderWorkspace};

pub(crate) struct MultiRenameState {
    pub pane: PaneId,
    pub items: Vec<RenameInputItem>,
    pub siblings: HashMap<PathBuf, HashSet<String>>,
    pub opts: MultiRenameOptions,
    pub plan: RenamePreviewPlan,
    pub name_input: Entity<InputState>,
    pub ext_input: Entity<InputState>,
    pub find_input: Entity<InputState>,
    pub replace_input: Entity<InputState>,
    pub start_input: Entity<InputState>,
    pub step_input: Entity<InputState>,
    pub digits_input: Entity<InputState>,
    pub _subs: Vec<Subscription>,
}

impl MultiRenameState {
    pub(crate) fn recompute(&mut self) {
        self.plan = rc_core::preview_multi_rename(&self.items, &self.opts, &self.siblings);
    }
}

pub(crate) struct DirCompareState {
    pub left_pane: PaneId,
    pub right_pane: PaneId,
    pub left_dir: PathBuf,
    pub right_dir: PathBuf,
    pub result: DirCompareResult,
}

fn tc_card_origin(window: &Window, card_w: f32, est_h: f32) -> (f32, f32) {
    let vp = window.viewport_size();
    let x = ((f32::from(vp.width) - card_w) * 0.5).max(12.0);
    let y = ((f32::from(vp.height) - est_h) * 0.42).max(16.0);
    (x, y)
}

fn tc_pill_btn(
    id: SharedString,
    label: SharedString,
    active: bool,
    disabled: bool,
    ui_fs: f32,
    pal: Palette,
    handler: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    let d = div()
        .id(id)
        .px(px(9.0))
        .py(px(4.0))
        .rounded(px(4.0))
        .border_1()
        .border_color(if active { pal.accent } else { pal.border })
        .bg(if active {
            pal.bg_button_active
        } else {
            pal.bg_button
        })
        .text_size(px((ui_fs - 0.5).max(10.0)))
        .text_color(if disabled {
            pal.text_muted
        } else if active {
            pal.accent
        } else {
            pal.text_primary
        })
        .whitespace_nowrap()
        .child(label);
    if disabled {
        d.opacity(0.55).into_any_element()
    } else {
        d.cursor_pointer()
            .hover(|s| s.bg(pal.bg_button_hover))
            .on_mouse_down(MouseButton::Left, handler)
            .into_any_element()
    }
}

pub(crate) fn keymap_action_label(locale: Locale, action: Action) -> &'static str {
    match (locale, action) {
        (Locale::ZhCn, Action::SwitchPane) => "切换面板",
        (Locale::ZhCn, Action::CopyToOpposite) => "复制到目标面板",
        (Locale::ZhCn, Action::MoveToOpposite) => "移动到目标面板",
        (Locale::ZhCn, Action::NewFolder) => "新建文件夹",
        (Locale::ZhCn, Action::NewFile) => "新建文件",
        (Locale::ZhCn, Action::Rename) => "重命名",
        (Locale::ZhCn, Action::MultiRename) => "批量重命名",
        (Locale::ZhCn, Action::DeleteTrash) => "移至回收站/废纸篓",
        (Locale::ZhCn, Action::DeletePermanent) => "永久删除",
        (Locale::ZhCn, Action::SelectToggle) => "勾选/取消并下移",
        (Locale::ZhCn, Action::SelectAll) => "全选",
        (Locale::ZhCn, Action::SelectMask) => "按掩码选择",
        (Locale::ZhCn, Action::DeselectMask) => "按掩码取消选择",
        (Locale::ZhCn, Action::SelectSameExt) => "选择同扩展名",
        (Locale::ZhCn, Action::NavigateUp) => "返回上级目录",
        (Locale::ZhCn, Action::NavigateBack) => "后退",
        (Locale::ZhCn, Action::NavigateForward) => "前进",
        (Locale::ZhCn, Action::NewTab) => "新建标签",
        (Locale::ZhCn, Action::CloseTab) => "关闭标签",
        (Locale::ZhCn, Action::ReopenClosedTab) => "恢复已关闭标签",
        (Locale::ZhCn, Action::ResetLockedTab) => "锁定标签回到根路径",
        (Locale::ZhCn, Action::ToggleHidden) => "显示/隐藏隐藏文件",
        (Locale::ZhCn, Action::FocusQuickFilter) => "聚焦快速筛选",
        (Locale::ZhCn, Action::ClearQuickFilter) => "清空筛选/关闭弹窗",
        (Locale::ZhCn, Action::OpenSearch) => "全局搜索",
        (Locale::ZhCn, Action::OpenHotlist) => "收藏夹",
        (Locale::ZhCn, Action::CompareDirs) => "目录比较着色",
        (Locale::ZhCn, Action::CopyClipboard) => "复制",
        (Locale::ZhCn, Action::CutClipboard) => "剪切",
        (Locale::ZhCn, Action::PasteClipboard) => "粘贴",
        (Locale::ZhCn, Action::Refresh) => "刷新",
        (Locale::ZhCn, Action::CycleSplitLayout) => "切换分屏布局",
        (Locale::EnUs, Action::SwitchPane) => "Switch Pane",
        (Locale::EnUs, Action::CopyToOpposite) => "Copy to Target Pane",
        (Locale::EnUs, Action::MoveToOpposite) => "Move to Target Pane",
        (Locale::EnUs, Action::NewFolder) => "New Folder",
        (Locale::EnUs, Action::NewFile) => "New File",
        (Locale::EnUs, Action::Rename) => "Rename",
        (Locale::EnUs, Action::MultiRename) => "Multi-Rename",
        (Locale::EnUs, Action::DeleteTrash) => "Move to Trash",
        (Locale::EnUs, Action::DeletePermanent) => "Delete Permanently",
        (Locale::EnUs, Action::SelectToggle) => "Toggle Select & Advance",
        (Locale::EnUs, Action::SelectAll) => "Select All",
        (Locale::EnUs, Action::SelectMask) => "Select by Mask",
        (Locale::EnUs, Action::DeselectMask) => "Deselect by Mask",
        (Locale::EnUs, Action::SelectSameExt) => "Select Same Extension",
        (Locale::EnUs, Action::NavigateUp) => "Navigate Up",
        (Locale::EnUs, Action::NavigateBack) => "Back",
        (Locale::EnUs, Action::NavigateForward) => "Forward",
        (Locale::EnUs, Action::NewTab) => "New Tab",
        (Locale::EnUs, Action::CloseTab) => "Close Tab",
        (Locale::EnUs, Action::ReopenClosedTab) => "Reopen Closed Tab",
        (Locale::EnUs, Action::ResetLockedTab) => "Reset Locked Tab",
        (Locale::EnUs, Action::ToggleHidden) => "Toggle Hidden Files",
        (Locale::EnUs, Action::FocusQuickFilter) => "Focus Quick Filter",
        (Locale::EnUs, Action::ClearQuickFilter) => "Clear Filter / Close Modal",
        (Locale::EnUs, Action::OpenSearch) => "Global Search",
        (Locale::EnUs, Action::OpenHotlist) => "Hotlist",
        (Locale::EnUs, Action::CompareDirs) => "Compare Directories",
        (Locale::EnUs, Action::CopyClipboard) => "Copy",
        (Locale::EnUs, Action::CutClipboard) => "Cut",
        (Locale::EnUs, Action::PasteClipboard) => "Paste",
        (Locale::EnUs, Action::Refresh) => "Refresh",
        (Locale::EnUs, Action::CycleSplitLayout) => "Cycle Split Layout",
    }
}

pub(crate) fn compare_status_tint(status: CompareStatus, pal: Palette) -> (gpui::Hsla, gpui::Hsla) {
    match status {
        CompareStatus::OnlyHere => (hsla(0.58, 0.72, 0.56, 0.12), hsla(0.58, 0.75, 0.62, 1.0)),
        CompareStatus::Newer => (hsla(0.36, 0.65, 0.45, 0.12), hsla(0.36, 0.68, 0.50, 1.0)),
        CompareStatus::SameTimeDiffSize => {
            (hsla(0.09, 0.85, 0.52, 0.14), hsla(0.09, 0.88, 0.55, 1.0))
        }
        CompareStatus::Older => (hsla(0.0, 0.0, 0.5, 0.05), pal.text_muted),
        CompareStatus::Same => (hsla(0.0, 0.0, 0.0, 0.0), pal.text_primary),
    }
}

impl RustCommanderWorkspace {
    // ── Multi-Rename (`Ctrl+M`) ──────────────────────────────────────────────

    pub(crate) fn open_multi_rename(
        &mut self,
        pane: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(self.model.pane(pane).current_path(), VfsPath::Drives) {
            return;
        }
        let pstate = self.model.pane(pane);
        let target_paths = pstate.effective_selection();
        if target_paths.is_empty() {
            return;
        }
        let entry_map: HashMap<&Path, &rc_vfs::FileEntry> = pstate
            .entries
            .iter()
            .map(|e| (e.path.as_path(), e))
            .collect();
        let items: Vec<RenameInputItem> = target_paths
            .iter()
            .filter_map(|p| {
                let e = entry_map.get(p.as_path())?;
                Some(RenameInputItem {
                    path: e.path.clone(),
                    name: e.name.clone(),
                    is_dir: e.is_dir(),
                    modified: e.modified,
                })
            })
            .collect();
        if items.is_empty() {
            return;
        }
        let mut siblings: HashMap<PathBuf, HashSet<String>> = HashMap::new();
        for it in &items {
            if let Some(parent) = it.path.parent() {
                siblings.entry(parent.to_path_buf()).or_insert_with(|| {
                    std::fs::read_dir(parent)
                        .into_iter()
                        .flatten()
                        .flatten()
                        .map(|de| de.file_name().to_string_lossy().into_owned())
                        .collect()
                });
            }
        }
        let opts = MultiRenameOptions::default();
        let plan = rc_core::preview_multi_rename(&items, &opts, &siblings);

        let name_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx);
            s.set_value(opts.name_template.clone(), window, cx);
            s
        });
        let ext_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx);
            s.set_value(opts.ext_template.clone(), window, cx);
            s
        });
        let find_input = cx.new(|cx| InputState::new(window, cx));
        let replace_input = cx.new(|cx| InputState::new(window, cx));
        let start_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx);
            s.set_value(opts.counter_start.to_string(), window, cx);
            s
        });
        let step_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx);
            s.set_value(opts.counter_step.to_string(), window, cx);
            s
        });
        let digits_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx);
            s.set_value(opts.counter_digits.to_string(), window, cx);
            s
        });

        let mut subs = Vec::new();
        subs.push(
            cx.subscribe_in(&name_input, window, |this, st, ev: &InputEvent, _w, cx| {
                if matches!(ev, InputEvent::Change) {
                    if let Some(mr) = &mut this.multi_rename {
                        mr.opts.name_template = st.read(cx).value().to_string();
                        mr.recompute();
                    }
                    cx.notify();
                }
            }),
        );
        subs.push(
            cx.subscribe_in(&ext_input, window, |this, st, ev: &InputEvent, _w, cx| {
                if matches!(ev, InputEvent::Change) {
                    if let Some(mr) = &mut this.multi_rename {
                        mr.opts.ext_template = st.read(cx).value().to_string();
                        mr.recompute();
                    }
                    cx.notify();
                }
            }),
        );
        subs.push(
            cx.subscribe_in(&find_input, window, |this, st, ev: &InputEvent, _w, cx| {
                if matches!(ev, InputEvent::Change) {
                    if let Some(mr) = &mut this.multi_rename {
                        mr.opts.find = st.read(cx).value().to_string();
                        mr.recompute();
                    }
                    cx.notify();
                }
            }),
        );
        subs.push(cx.subscribe_in(
            &replace_input,
            window,
            |this, st, ev: &InputEvent, _w, cx| {
                if matches!(ev, InputEvent::Change) {
                    if let Some(mr) = &mut this.multi_rename {
                        mr.opts.replace = st.read(cx).value().to_string();
                        mr.recompute();
                    }
                    cx.notify();
                }
            },
        ));
        subs.push(
            cx.subscribe_in(&start_input, window, |this, st, ev: &InputEvent, _w, cx| {
                if matches!(ev, InputEvent::Change) {
                    if let Some(mr) = &mut this.multi_rename {
                        if let Ok(v) = st.read(cx).value().trim().parse::<i64>() {
                            mr.opts.counter_start = v;
                            mr.recompute();
                        }
                    }
                    cx.notify();
                }
            }),
        );
        subs.push(
            cx.subscribe_in(&step_input, window, |this, st, ev: &InputEvent, _w, cx| {
                if matches!(ev, InputEvent::Change) {
                    if let Some(mr) = &mut this.multi_rename {
                        if let Ok(v) = st.read(cx).value().trim().parse::<i64>() {
                            mr.opts.counter_step = v;
                            mr.recompute();
                        }
                    }
                    cx.notify();
                }
            }),
        );
        subs.push(cx.subscribe_in(
            &digits_input,
            window,
            |this, st, ev: &InputEvent, _w, cx| {
                if matches!(ev, InputEvent::Change) {
                    if let Some(mr) = &mut this.multi_rename {
                        if let Ok(v) = st.read(cx).value().trim().parse::<usize>() {
                            mr.opts.counter_digits = v.clamp(1, 12);
                            mr.recompute();
                        }
                    }
                    cx.notify();
                }
            },
        ));

        name_input.update(cx, |s, cx| s.focus(window, cx));
        self.cancel_modal_workers();
        self.modal_pos = None;
        self.multi_rename = Some(MultiRenameState {
            pane,
            items,
            siblings,
            opts,
            plan,
            name_input,
            ext_input,
            find_input,
            replace_input,
            start_input,
            step_input,
            digits_input,
            _subs: subs,
        });
        self.modal = ActiveModal::MultiRename;
    }

    pub(crate) fn execute_multi_rename_modal(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mr) = self.multi_rename.as_ref() else {
            return;
        };
        let pane = mr.pane;
        let report = execute_multi_rename(&mr.plan);
        if let Some(err) = report.error {
            self.show_toast(err, true);
            return;
        }
        if let Some(batch) = report.undo_batch {
            self.last_rename_undo = Some(batch);
        }
        let locale = self.config.locale;
        self.status_note = format!(
            "{} ({})",
            t(locale, TextKey::MultiRenameDone),
            report.renamed_count
        );
        self.show_toast(self.status_note.clone(), false);
        self.multi_rename = None;
        self.close_modal(window, cx);
        self.reload_pane(pane);
        self.reload_visible_panes();
    }

    pub(crate) fn undo_last_multi_rename(&mut self) {
        let Some(batch) = self.last_rename_undo.take() else {
            return;
        };
        let report = undo_multi_rename(&batch);
        if let Some(err) = report.error {
            self.last_rename_undo = Some(batch);
            self.show_toast(err, true);
            return;
        }
        let msg = if self.config.locale == Locale::ZhCn {
            format!("已撤销 {} 项重命名", report.renamed_count)
        } else {
            format!("Reverted {} renamed item(s)", report.renamed_count)
        };
        self.status_note = msg.clone();
        self.show_toast(msg, false);
        self.reload_visible_panes();
    }

    pub(crate) fn render_multi_rename_modal(
        &mut self,
        window: &Window,
        pal: Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let mr = self.multi_rename.as_ref()?;
        let locale = self.config.locale;
        let ui_fs = self.config.ui_font_size;
        let vp = window.viewport_size();
        let card_w = 780.0_f32.min((f32::from(vp.width) - 24.0).max(380.0));
        let card_h = 560.0_f32.min((f32::from(vp.height) - 36.0).max(320.0));
        let (card_x, card_y) = tc_card_origin(window, card_w, card_h);

        let name_in = mr.name_input.clone();
        let ext_in = mr.ext_input.clone();
        let find_in = mr.find_input.clone();
        let rep_in = mr.replace_input.clone();
        let start_in = mr.start_input.clone();
        let step_in = mr.step_input.clone();
        let digits_in = mr.digits_input.clone();
        let use_regex = mr.opts.use_regex;
        let case_sens = mr.opts.case_sensitive;
        let case_mode = mr.opts.case_mode;
        let has_conflicts = mr.plan.has_conflicts();
        let changed_count = mr.plan.changed_count();
        let conflict_count = mr.plan.conflict_count();
        let regex_err = mr.plan.regex_error.clone();
        let preview_items = mr.plan.items.clone();
        let has_undo = self.last_rename_undo.is_some();

        let insert_chip = |token: &'static str, cx: &mut Context<Self>| {
            let name_in_c = name_in.clone();
            tc_pill_btn(
                SharedString::from(format!("mr-tok-{token}")),
                SharedString::from(token),
                false,
                false,
                ui_fs - 1.0,
                pal,
                cx.listener(move |this, _ev, window, cx| {
                    let next = format!("{}{token}", name_in_c.read(cx).value());
                    name_in_c.update(cx, |s, cx| s.set_value(next.clone(), window, cx));
                    if let Some(mr) = &mut this.multi_rename {
                        mr.opts.name_template = next;
                        mr.recompute();
                    }
                    cx.notify();
                }),
            )
        };

        let case_label = |m: RenameCaseMode| match m {
            RenameCaseMode::Keep => t(locale, TextKey::MultiRenameCaseKeep),
            RenameCaseMode::Lower => t(locale, TextKey::MultiRenameCaseLower),
            RenameCaseMode::Upper => t(locale, TextKey::MultiRenameCaseUpper),
            RenameCaseMode::Title => t(locale, TextKey::MultiRenameCaseTitle),
            RenameCaseMode::Sentence => t(locale, TextKey::MultiRenameCaseSentence),
        };
        let status_label = |st: RenameStatus| match (locale, st) {
            (Locale::ZhCn, RenameStatus::Ok) => "可重命名",
            (Locale::ZhCn, RenameStatus::Unchanged) => "无变化",
            (Locale::ZhCn, RenameStatus::ConflictEmpty) => "名称为空",
            (Locale::ZhCn, RenameStatus::ConflictDotName) => "非法 . / ..",
            (Locale::ZhCn, RenameStatus::ConflictInvalidChars) => "含非法字符",
            (Locale::ZhCn, RenameStatus::ConflictReservedName) => "系统保留名",
            (Locale::ZhCn, RenameStatus::ConflictDuplicate) => "目标重名",
            (Locale::ZhCn, RenameStatus::ConflictExistsOnDisk) => "磁盘已存在",
            (Locale::EnUs, RenameStatus::Ok) => "Ready",
            (Locale::EnUs, RenameStatus::Unchanged) => "Unchanged",
            (Locale::EnUs, RenameStatus::ConflictEmpty) => "Empty",
            (Locale::EnUs, RenameStatus::ConflictDotName) => "Invalid . / ..",
            (Locale::EnUs, RenameStatus::ConflictInvalidChars) => "Invalid chars",
            (Locale::EnUs, RenameStatus::ConflictReservedName) => "Reserved",
            (Locale::EnUs, RenameStatus::ConflictDuplicate) => "Duplicate",
            (Locale::EnUs, RenameStatus::ConflictExistsOnDisk) => "Exists",
        };

        let mut rows_div = div().flex().flex_col().w_full();
        for (idx, it) in preview_items.iter().enumerate() {
            let is_bad = it.status.is_conflict();
            let row_col = if is_bad {
                pal.danger
            } else if it.status == RenameStatus::Ok {
                pal.success
            } else {
                pal.text_muted
            };
            let bg = if is_bad {
                hsla(0.0, 0.72, 0.52, 0.11)
            } else if idx % 2 == 1 {
                hsla(0.0, 0.0, 0.5, 0.04)
            } else {
                hsla(0.0, 0.0, 0.0, 0.0)
            };
            rows_div = rows_div.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .w_full()
                    .px(px(8.0))
                    .py(px(3.0))
                    .gap(px(8.0))
                    .bg(bg)
                    .text_size(px((ui_fs - 0.5).max(10.5)))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_color(pal.text_secondary)
                            .child(SharedString::from(it.old_name.clone())),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_color(if is_bad { pal.danger } else { pal.text_primary })
                            .child(SharedString::from(it.new_name.clone())),
                    )
                    .child(
                        div()
                            .w(px(86.0))
                            .flex_shrink_0()
                            .text_color(row_col)
                            .child(status_label(it.status)),
                    ),
            );
        }

        let card = div()
            .id("mr-card")
            .absolute()
            .left(px(card_x))
            .top(px(card_y))
            .w(px(card_w))
            .h(px(card_h))
            .rounded(px(8.0))
            .bg(pal.bg_panel)
            .border_1()
            .border_color(pal.border)
            .shadow_lg()
            .overflow_hidden()
            .flex()
            .flex_col()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            // Title bar
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .px(px(14.0))
                    .py(px(10.0))
                    .bg(pal.bg_header)
                    .border_b_1()
                    .border_color(pal.border)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                Icon::new(IconName::Settings)
                                    .size(px(14.0))
                                    .text_color(pal.accent),
                            )
                            .child(
                                div()
                                    .text_size(px(ui_fs + 1.5))
                                    .text_color(pal.text_primary)
                                    .child(t(locale, TextKey::MultiRenameTitle)),
                            ),
                    )
                    .child(tc_pill_btn(
                        "mr-close-x".into(),
                        "×".into(),
                        false,
                        false,
                        ui_fs,
                        pal,
                        cx.listener(|this, _ev, window, cx| {
                            this.multi_rename = None;
                            this.close_modal(window, cx);
                            cx.notify();
                        }),
                    )),
            )
            // Controls
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .p(px(12.0))
                    .border_b_1()
                    .border_color(pal.border)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .gap(px(3.0))
                                    .child(
                                        div()
                                            .text_size(px((ui_fs - 1.0).max(10.0)))
                                            .text_color(pal.text_secondary)
                                            .child(t(locale, TextKey::MultiRenameNameTpl)),
                                    )
                                    .child(Input::new(&name_in)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .w(px(140.0))
                                    .gap(px(3.0))
                                    .child(
                                        div()
                                            .text_size(px((ui_fs - 1.0).max(10.0)))
                                            .text_color(pal.text_secondary)
                                            .child(t(locale, TextKey::MultiRenameExtTpl)),
                                    )
                                    .child(Input::new(&ext_in)),
                            ),
                    )
                    // Template chips
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(4.0))
                            .child(insert_chip("[N]", cx))
                            .child(insert_chip("[N1-5]", cx))
                            .child(insert_chip("[E]", cx))
                            .child(insert_chip("[C]", cx))
                            .child(insert_chip("[YMD]", cx))
                            .child(insert_chip("[hms]", cx))
                            .child(insert_chip("[P]", cx)),
                    )
                    // Find & Replace
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_end()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .gap(px(3.0))
                                    .child(
                                        div()
                                            .text_size(px((ui_fs - 1.0).max(10.0)))
                                            .text_color(pal.text_secondary)
                                            .child(t(locale, TextKey::MultiRenameFind)),
                                    )
                                    .child(Input::new(&find_in)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .gap(px(3.0))
                                    .child(
                                        div()
                                            .text_size(px((ui_fs - 1.0).max(10.0)))
                                            .text_color(pal.text_secondary)
                                            .child(t(locale, TextKey::MultiRenameReplace)),
                                    )
                                    .child(Input::new(&rep_in)),
                            )
                            .child(tc_pill_btn(
                                "mr-regex".into(),
                                t(locale, TextKey::MultiRenameRegex).into(),
                                use_regex,
                                false,
                                ui_fs,
                                pal,
                                cx.listener(|this, _ev, _w, cx| {
                                    if let Some(mr) = &mut this.multi_rename {
                                        mr.opts.use_regex = !mr.opts.use_regex;
                                        mr.recompute();
                                    }
                                    cx.notify();
                                }),
                            ))
                            .child(tc_pill_btn(
                                "mr-casesens".into(),
                                t(locale, TextKey::MultiRenameCaseSensitive).into(),
                                case_sens,
                                false,
                                ui_fs,
                                pal,
                                cx.listener(|this, _ev, _w, cx| {
                                    if let Some(mr) = &mut this.multi_rename {
                                        mr.opts.case_sensitive = !mr.opts.case_sensitive;
                                        mr.recompute();
                                    }
                                    cx.notify();
                                }),
                            )),
                    )
                    // Case + Counter row
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .text_size(px((ui_fs - 1.0).max(10.0)))
                                            .text_color(pal.text_secondary)
                                            .child(t(locale, TextKey::MultiRenameCaseLabel)),
                                    )
                                    .children(RenameCaseMode::ALL.into_iter().map(|m| {
                                        tc_pill_btn(
                                            SharedString::from(format!("mr-case-{m:?}")),
                                            case_label(m).into(),
                                            case_mode == m,
                                            false,
                                            ui_fs - 1.0,
                                            pal,
                                            cx.listener(move |this, _ev, _w, cx| {
                                                if let Some(mr) = &mut this.multi_rename {
                                                    mr.opts.case_mode = m;
                                                    mr.recompute();
                                                }
                                                cx.notify();
                                            }),
                                        )
                                    })),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(5.0))
                                    .child(
                                        div()
                                            .text_size(px((ui_fs - 1.0).max(10.0)))
                                            .text_color(pal.text_secondary)
                                            .child(t(locale, TextKey::MultiRenameCounterStart)),
                                    )
                                    .child(div().w(px(52.0)).child(Input::new(&start_in)))
                                    .child(
                                        div()
                                            .text_size(px((ui_fs - 1.0).max(10.0)))
                                            .text_color(pal.text_secondary)
                                            .child(t(locale, TextKey::MultiRenameCounterStep)),
                                    )
                                    .child(div().w(px(44.0)).child(Input::new(&step_in)))
                                    .child(
                                        div()
                                            .text_size(px((ui_fs - 1.0).max(10.0)))
                                            .text_color(pal.text_secondary)
                                            .child(t(locale, TextKey::MultiRenameCounterDigits)),
                                    )
                                    .child(div().w(px(44.0)).child(Input::new(&digits_in))),
                            ),
                    )
                    .when_some(regex_err, |d, err| {
                        d.child(
                            div()
                                .text_size(px((ui_fs - 1.0).max(10.0)))
                                .text_color(pal.danger)
                                .child(SharedString::from(err)),
                        )
                    }),
            )
            // Preview header
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .px(px(8.0))
                    .py(px(4.0))
                    .gap(px(8.0))
                    .bg(pal.bg_header)
                    .border_b_1()
                    .border_color(pal.border)
                    .text_size(px((ui_fs - 1.0).max(10.0)))
                    .text_color(pal.text_secondary)
                    .child(div().flex_1().child(t(locale, TextKey::MultiRenameColOld)))
                    .child(div().flex_1().child(t(locale, TextKey::MultiRenameColNew)))
                    .child(
                        div()
                            .w(px(86.0))
                            .flex_shrink_0()
                            .child(t(locale, TextKey::MultiRenameColStatus)),
                    ),
            )
            // Preview body
            .child(
                div()
                    .id("mr-preview-scroll")
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .child(rows_div),
            )
            // Footer
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .px(px(12.0))
                    .py(px(8.0))
                    .bg(pal.bg_header)
                    .border_t_1()
                    .border_color(pal.border)
                    .child(
                        div()
                            .text_size(px((ui_fs - 0.5).max(10.0)))
                            .text_color(if has_conflicts {
                                pal.danger
                            } else {
                                pal.text_secondary
                            })
                            .child(SharedString::from(if has_conflicts {
                                format!(
                                    "{} ({conflict_count})",
                                    t(locale, TextKey::MultiRenameConflictHint)
                                )
                            } else {
                                format!("{changed_count} / {}", preview_items.len())
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(8.0))
                            .when(has_undo, |d| {
                                d.child(tc_pill_btn(
                                    "mr-undo".into(),
                                    t(locale, TextKey::MultiRenameUndo).into(),
                                    false,
                                    false,
                                    ui_fs,
                                    pal,
                                    cx.listener(|this, _ev, _w, cx| {
                                        this.undo_last_multi_rename();
                                        cx.notify();
                                    }),
                                ))
                            })
                            .child(tc_pill_btn(
                                "mr-cancel".into(),
                                t(locale, TextKey::Cancel).into(),
                                false,
                                false,
                                ui_fs,
                                pal,
                                cx.listener(|this, _ev, window, cx| {
                                    this.multi_rename = None;
                                    this.close_modal(window, cx);
                                    cx.notify();
                                }),
                            ))
                            .child(tc_pill_btn(
                                "mr-exec".into(),
                                t(locale, TextKey::MultiRenameExecute).into(),
                                !has_conflicts && changed_count > 0,
                                has_conflicts || changed_count == 0,
                                ui_fs,
                                pal,
                                cx.listener(|this, _ev, window, cx| {
                                    this.execute_multi_rename_modal(window, cx);
                                    cx.notify();
                                }),
                            )),
                    ),
            );

        Some(
            div()
                .absolute()
                .inset_0()
                .bg(hsla(0.0, 0.0, 0.0, 0.45))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _ev, window, cx| {
                        this.multi_rename = None;
                        this.close_modal(window, cx);
                        cx.notify();
                    }),
                )
                .child(card)
                .into_any_element(),
        )
    }

    // ── Mask Selection (`Num+` / `Num-` / Same Ext) ─────────────────────────

    pub(crate) fn open_mask_modal(
        &mut self,
        pane: PaneId,
        select: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(self.model.pane(pane).current_path(), VfsPath::Drives) {
            return;
        }
        let default_spec = self.last_mask_spec.clone();
        self.modal_text_input.update(cx, |s, cx| {
            s.set_placeholder(t(self.config.locale, TextKey::MaskPlaceholder), window, cx);
            s.set_value(default_spec.clone(), window, cx);
            s.set_selected_range(0..default_spec.len(), cx);
            s.focus(window, cx);
        });
        self.cancel_modal_workers();
        self.modal_pos = None;
        self.modal = ActiveModal::MaskSelect { pane, select };
    }

    pub(crate) fn apply_mask_selection(&mut self, pane: PaneId, spec: &str, select: bool) {
        let trimmed = spec.trim();
        if trimmed.is_empty() {
            return;
        }
        self.last_mask_spec = trimmed.to_string();
        let filter = MaskFilter::parse(trimmed);
        let pstate = self.model.pane_mut(pane);
        let mut count = 0usize;
        for &idx in &pstate.visible_indices {
            let entry = &pstate.entries[idx];
            if filter.matches(&entry.name, entry.is_dir()) {
                if select {
                    if pstate.selected_paths.insert(entry.path.clone()) {
                        count += 1;
                    }
                } else if pstate.selected_paths.remove(&entry.path) {
                    count += 1;
                }
            }
        }
        let key = if select {
            TextKey::StatusMaskSelected
        } else {
            TextKey::StatusMaskDeselected
        };
        self.status_note = format!("{} ({count})", t(self.config.locale, key));
    }

    pub(crate) fn select_same_extension(&mut self, pane: PaneId) {
        let pstate = self.model.pane_mut(pane);
        let Some(cur) = pstate.cursor_entry().cloned() else {
            return;
        };
        let target_is_dir = cur.is_dir();
        let target_ext = cur.extension.to_lowercase();
        let mut count = 0usize;
        for &idx in &pstate.visible_indices {
            let entry = &pstate.entries[idx];
            let matches = if target_is_dir {
                entry.is_dir()
            } else {
                !entry.is_dir() && entry.extension.to_lowercase() == target_ext
            };
            if matches && pstate.selected_paths.insert(entry.path.clone()) {
                count += 1;
            }
        }
        self.status_note = format!(
            "{} ({count})",
            t(self.config.locale, TextKey::StatusMaskSelected)
        );
    }

    pub(crate) fn render_mask_modal(
        &mut self,
        pane: PaneId,
        select: bool,
        window: &Window,
        pal: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let locale = self.config.locale;
        let ui_fs = self.config.ui_font_size;
        let card_w = 420.0;
        let (card_x, card_y) = tc_card_origin(window, card_w, 160.0);
        let input = self.modal_text_input.clone();
        let title = if select {
            t(locale, TextKey::MaskSelectTitle)
        } else {
            t(locale, TextKey::MaskDeselectTitle)
        };
        let card = div()
            .id("mask-card")
            .absolute()
            .left(px(card_x))
            .top(px(card_y))
            .w(px(card_w))
            .rounded(px(8.0))
            .bg(pal.bg_panel)
            .border_1()
            .border_color(pal.border)
            .shadow_lg()
            .p(px(14.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .text_size(px(ui_fs + 1.0))
                    .text_color(pal.text_primary)
                    .child(title),
            )
            .child(Input::new(&input))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap(px(8.0))
                    .child(tc_pill_btn(
                        "mask-cancel".into(),
                        t(locale, TextKey::Cancel).into(),
                        false,
                        false,
                        ui_fs,
                        pal,
                        cx.listener(|this, _ev, window, cx| {
                            this.close_modal(window, cx);
                            cx.notify();
                        }),
                    ))
                    .child(tc_pill_btn(
                        "mask-ok".into(),
                        t(locale, TextKey::Confirm).into(),
                        true,
                        false,
                        ui_fs,
                        pal,
                        cx.listener(move |this, _ev, window, cx| {
                            let spec = this.modal_text_input.read(cx).value().to_string();
                            this.apply_mask_selection(pane, &spec, select);
                            this.close_modal(window, cx);
                            cx.notify();
                        }),
                    )),
            );

        div()
            .absolute()
            .inset_0()
            .bg(hsla(0.0, 0.0, 0.0, 0.35))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _ev, window, cx| {
                    this.close_modal(window, cx);
                    cx.notify();
                }),
            )
            .child(card)
            .into_any_element()
    }

    // ── Transfer Confirm (with Wildcard Filter & Queue) ──────────────────────

    pub(crate) fn open_transfer_confirm_modal(
        &mut self,
        kind: TransferKind,
        sources: Vec<PathBuf>,
        dst_dir: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if sources.is_empty() {
            return;
        }
        self.modal_text_input.update(cx, |s, cx| {
            s.set_placeholder(t(self.config.locale, TextKey::MaskPlaceholder), window, cx);
            s.set_value("", window, cx);
            s.focus(window, cx);
        });
        self.cancel_modal_workers();
        self.modal_pos = None;
        self.modal = ActiveModal::TransferConfirm {
            kind,
            sources,
            dst_dir,
        };
    }

    pub(crate) fn render_transfer_confirm_modal(
        &mut self,
        kind: TransferKind,
        sources: Vec<PathBuf>,
        dst_dir: PathBuf,
        window: &Window,
        pal: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let locale = self.config.locale;
        let ui_fs = self.config.ui_font_size;
        let card_w = 480.0;
        let (card_x, card_y) = tc_card_origin(window, card_w, 210.0);
        let input = self.modal_text_input.clone();
        let title = match kind {
            TransferKind::Copy => t(locale, TextKey::TransferConfirmTitleCopy),
            TransferKind::Move => t(locale, TextKey::TransferConfirmTitleMove),
        };
        let src_summary = if sources.len() == 1 {
            sources[0]
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| sources[0].to_string_lossy().into_owned())
        } else {
            format!("{} items", sources.len())
        };
        let srcs_now = sources.clone();
        let dst_now = dst_dir.clone();
        let srcs_q = sources;
        let dst_q = dst_dir.clone();

        let card = div()
            .id("tx-confirm-card")
            .absolute()
            .left(px(card_x))
            .top(px(card_y))
            .w(px(card_w))
            .rounded(px(8.0))
            .bg(pal.bg_panel)
            .border_1()
            .border_color(pal.border)
            .shadow_lg()
            .p(px(14.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .text_size(px(ui_fs + 1.5))
                    .text_color(pal.text_primary)
                    .child(SharedString::from(format!("{title}: {src_summary}"))),
            )
            .child(
                div()
                    .text_size(px((ui_fs - 0.5).max(10.0)))
                    .text_color(pal.text_secondary)
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(SharedString::from(format!("→ {}", dst_dir.display()))),
            )
            .child(
                div()
                    .text_size(px((ui_fs - 1.0).max(10.0)))
                    .text_color(pal.text_secondary)
                    .child(t(locale, TextKey::TransferMaskLabel)),
            )
            .child(Input::new(&input))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap(px(8.0))
                    .pt(px(4.0))
                    .child(tc_pill_btn(
                        "txc-cancel".into(),
                        t(locale, TextKey::Cancel).into(),
                        false,
                        false,
                        ui_fs,
                        pal,
                        cx.listener(|this, _ev, window, cx| {
                            this.close_modal(window, cx);
                            cx.notify();
                        }),
                    ))
                    .child(tc_pill_btn(
                        "txc-queue".into(),
                        t(locale, TextKey::TransferAddQueue).into(),
                        false,
                        false,
                        ui_fs,
                        pal,
                        cx.listener(move |this, _ev, window, cx| {
                            let mask = this.modal_text_input.read(cx).value().trim().to_string();
                            let mask_opt = (!mask.is_empty()).then_some(mask);
                            this.enqueue_transfer(kind, srcs_q.clone(), dst_q.clone(), mask_opt);
                            this.close_modal(window, cx);
                            cx.notify();
                        }),
                    ))
                    .child(tc_pill_btn(
                        "txc-start".into(),
                        t(locale, TextKey::TransferStartNow).into(),
                        true,
                        false,
                        ui_fs,
                        pal,
                        cx.listener(move |this, _ev, window, cx| {
                            let mask = this.modal_text_input.read(cx).value().trim().to_string();
                            let mask_opt = (!mask.is_empty()).then_some(mask);
                            this.start_transfer_with_mask(
                                kind,
                                srcs_now.clone(),
                                dst_now.clone(),
                                mask_opt,
                            );
                            this.close_modal(window, cx);
                            cx.notify();
                        }),
                    )),
            );

        div()
            .absolute()
            .inset_0()
            .bg(hsla(0.0, 0.0, 0.0, 0.35))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _ev, window, cx| {
                    this.close_modal(window, cx);
                    cx.notify();
                }),
            )
            .child(card)
            .into_any_element()
    }

    // ── Background Mini Floating Transfer Bar ────────────────────────────────

    pub(crate) fn render_transfer_floating_bar(
        &self,
        pal: Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (prog, ctrl) = self.active_transfer.clone()?;
        if self.transfer_minimized {
            return None;
        }
        let locale = self.config.locale;
        let ui_fs = self.config.ui_font_size;
        let pct = if prog.bytes_total > 0 {
            ((prog.bytes_done as f64 / prog.bytes_total as f64) * 100.0).clamp(0.0, 100.0) as f32
        } else {
            0.0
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
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let is_paused = ctrl.is_paused() || prog.status == TransferStatus::Paused;
        let ctrl_toggle = ctrl.clone();
        let ctrl_cancel = ctrl;
        let q_len = self.transfer_queue.len();
        let bottom_offset = (ui_fs + 26.0).max(38.0);

        Some(
            div()
                .id("tx-float-bar")
                .absolute()
                .right(px(14.0))
                .bottom(px(bottom_offset))
                .w(px(340.0))
                .p(px(10.0))
                .rounded(px(8.0))
                .bg(pal.bg_panel)
                .border_1()
                .border_color(pal.border)
                .shadow_lg()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(px(ui_fs))
                                .text_color(pal.text_primary)
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .child(SharedString::from(if q_len > 0 {
                                    format!(
                                        "{op_label} ({}/{})  +{q_len}",
                                        prog.files_done, prog.files_total
                                    )
                                } else {
                                    format!("{op_label} ({}/{})", prog.files_done, prog.files_total)
                                })),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .text_size(px((ui_fs - 1.0).max(10.0)))
                                .child(
                                    div()
                                        .id("txf-min")
                                        .cursor_pointer()
                                        .text_color(pal.text_secondary)
                                        .child(t(locale, TextKey::TransferMinimize))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _ev, _w, cx| {
                                                this.transfer_minimized = true;
                                                cx.notify();
                                            }),
                                        ),
                                )
                                .child(
                                    div()
                                        .id("txf-pause")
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
                                        .id("txf-cancel")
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
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(6.0))
                        .rounded_full()
                        .bg(pal.border)
                        .overflow_hidden()
                        .child(
                            div()
                                .h_full()
                                .w(relative((pct / 100.0).clamp(0.0, 1.0)))
                                .rounded_full()
                                .bg(if is_paused {
                                    hsla(0.09, 0.85, 0.52, 1.0)
                                } else {
                                    pal.accent
                                }),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .text_size(px((ui_fs - 1.5).max(9.5)))
                        .text_color(pal.text_secondary)
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .child(SharedString::from(cur_name)),
                        )
                        .child(SharedString::from(format!(
                            "{:.0}%  {}/s",
                            pct,
                            format_size(prog.bytes_per_sec)
                        ))),
                )
                .into_any_element(),
        )
    }

    // ── Directory Compare (`Shift+F2`) & Sync Checklist ──────────────────────

    pub(crate) fn toggle_dir_compare(&mut self) {
        let locale = self.config.locale;
        if self.dir_compare.is_some() {
            self.dir_compare = None;
            self.status_note = t(locale, TextKey::StatusCompareCleared).into();
            return;
        }
        let left_pane = self.model.active;
        let Some(right_pane) = self.model.target_pane() else {
            return;
        };
        let Some(left_dir) = self
            .model
            .pane(left_pane)
            .current_path()
            .as_local()
            .map(PathBuf::from)
        else {
            return;
        };
        let Some(right_dir) = self
            .model
            .pane(right_pane)
            .current_path()
            .as_local()
            .map(PathBuf::from)
        else {
            return;
        };
        let case_insensitive = cfg!(any(windows, target_os = "macos"));
        let result = compare_directories(
            &left_dir,
            &self.model.pane(left_pane).entries,
            &right_dir,
            &self.model.pane(right_pane).entries,
            case_insensitive,
            DEFAULT_FAT_TIME_TOLERANCE,
        );
        self.status_note = format!(
            "{}: {}",
            t(locale, TextKey::StatusCompareDiff),
            result.diff_count
        );
        self.dir_compare = Some(DirCompareState {
            left_pane,
            right_pane,
            left_dir,
            right_dir,
            result,
        });
    }

    pub(crate) fn refresh_dir_compare_if_active(&mut self) {
        let Some(cmp) = self.dir_compare.as_ref() else {
            return;
        };
        let lp = cmp.left_pane;
        let rp = cmp.right_pane;
        let Some(left_dir) = self
            .model
            .try_pane(lp)
            .and_then(|p| p.current_path().as_local())
            .map(PathBuf::from)
        else {
            self.dir_compare = None;
            return;
        };
        let Some(right_dir) = self
            .model
            .try_pane(rp)
            .and_then(|p| p.current_path().as_local())
            .map(PathBuf::from)
        else {
            self.dir_compare = None;
            return;
        };
        let case_insensitive = cfg!(any(windows, target_os = "macos"));
        let result = compare_directories(
            &left_dir,
            &self.model.pane(lp).entries,
            &right_dir,
            &self.model.pane(rp).entries,
            case_insensitive,
            DEFAULT_FAT_TIME_TOLERANCE,
        );
        self.dir_compare = Some(DirCompareState {
            left_pane: lp,
            right_pane: rp,
            left_dir,
            right_dir,
            result,
        });
    }

    pub(crate) fn render_sync_checklist_modal(
        &mut self,
        window: &Window,
        pal: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let locale = self.config.locale;
        let ui_fs = self.config.ui_font_size;
        let vp = window.viewport_size();
        let card_w = 640.0_f32.min((f32::from(vp.width) - 24.0).max(360.0));
        let card_h = 460.0_f32.min((f32::from(vp.height) - 48.0).max(260.0));
        let (card_x, card_y) = tc_card_origin(window, card_w, card_h);
        let items = self
            .dir_compare
            .as_ref()
            .map(|c| c.result.sync_plan.clone())
            .unwrap_or_default();
        let checked_count = items.iter().filter(|i| i.checked).count();

        let mut list = div().flex().flex_col().w_full();
        if items.is_empty() {
            list = list.child(
                div()
                    .p(px(16.0))
                    .text_size(px(ui_fs))
                    .text_color(pal.text_muted)
                    .child(t(locale, TextKey::SyncEmpty)),
            );
        } else {
            for (idx, it) in items.iter().enumerate() {
                let reason_text = match it.reason {
                    CompareStatus::OnlyHere => t(locale, TextKey::SyncOnlyHere),
                    CompareStatus::Newer => t(locale, TextKey::SyncNewer),
                    CompareStatus::SameTimeDiffSize => t(locale, TextKey::SyncDiffSize),
                    _ => "",
                };
                let arrow = match it.direction {
                    SyncDirection::LeftToRight => "→",
                    SyncDirection::RightToLeft => "←",
                };
                let reason_col = match it.reason {
                    CompareStatus::OnlyHere => hsla(0.58, 0.75, 0.62, 1.0),
                    CompareStatus::Newer => hsla(0.36, 0.68, 0.50, 1.0),
                    CompareStatus::SameTimeDiffSize => hsla(0.09, 0.88, 0.55, 1.0),
                    _ => pal.text_muted,
                };
                list = list.child(
                    div()
                        .id(SharedString::from(format!("sync-row-{idx}")))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .px(px(10.0))
                        .py(px(5.0))
                        .cursor_pointer()
                        .hover(|s| s.bg(pal.bg_row_hover))
                        .text_size(px(ui_fs - 0.5))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _ev, _w, cx| {
                                if let Some(cmp) = &mut this.dir_compare {
                                    if let Some(item) = cmp.result.sync_plan.get_mut(idx) {
                                        item.checked = !item.checked;
                                    }
                                }
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .w(px(16.0))
                                .text_color(if it.checked {
                                    pal.accent
                                } else {
                                    pal.text_muted
                                })
                                .child(if it.checked { "☑" } else { "☐" }),
                        )
                        .child(div().text_color(pal.text_secondary).child(arrow))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_color(pal.text_primary)
                                .child(SharedString::from(it.name.clone())),
                        )
                        .child(div().w(px(90.0)).text_color(reason_col).child(reason_text))
                        .child(div().w(px(72.0)).text_color(pal.text_secondary).child(
                            SharedString::from(if it.is_dir {
                                "<DIR>".into()
                            } else {
                                format_size(it.size)
                            }),
                        )),
                );
            }
        }

        let card = div()
            .id("sync-card")
            .absolute()
            .left(px(card_x))
            .top(px(card_y))
            .w(px(card_w))
            .h(px(card_h))
            .rounded(px(8.0))
            .bg(pal.bg_panel)
            .border_1()
            .border_color(pal.border)
            .shadow_lg()
            .overflow_hidden()
            .flex()
            .flex_col()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .px(px(14.0))
                    .py(px(10.0))
                    .bg(pal.bg_header)
                    .border_b_1()
                    .border_color(pal.border)
                    .text_size(px(ui_fs + 1.5))
                    .text_color(pal.text_primary)
                    .child(t(locale, TextKey::SyncTitle)),
            )
            .child(
                div()
                    .id("sync-list-scroll")
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .child(list),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap(px(8.0))
                    .px(px(12.0))
                    .py(px(8.0))
                    .bg(pal.bg_header)
                    .border_t_1()
                    .border_color(pal.border)
                    .child(tc_pill_btn(
                        "sync-cancel".into(),
                        t(locale, TextKey::Cancel).into(),
                        false,
                        false,
                        ui_fs,
                        pal,
                        cx.listener(|this, _ev, window, cx| {
                            this.close_modal(window, cx);
                            cx.notify();
                        }),
                    ))
                    .child(tc_pill_btn(
                        "sync-exec".into(),
                        SharedString::from(format!(
                            "{} ({checked_count})",
                            t(locale, TextKey::SyncExecute)
                        )),
                        checked_count > 0,
                        checked_count == 0,
                        ui_fs,
                        pal,
                        cx.listener(|this, _ev, window, cx| {
                            this.execute_sync_checklist(window, cx);
                            cx.notify();
                        }),
                    )),
            );

        div()
            .absolute()
            .inset_0()
            .bg(hsla(0.0, 0.0, 0.0, 0.45))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _ev, window, cx| {
                    this.close_modal(window, cx);
                    cx.notify();
                }),
            )
            .child(card)
            .into_any_element()
    }

    pub(crate) fn execute_sync_checklist(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cmp) = self.dir_compare.as_ref() else {
            return;
        };
        let mut l2r = Vec::new();
        let mut r2l = Vec::new();
        let right_dir = cmp.right_dir.clone();
        let left_dir = cmp.left_dir.clone();
        for item in &cmp.result.sync_plan {
            if !item.checked {
                continue;
            }
            match item.direction {
                SyncDirection::LeftToRight => l2r.push(item.source_path.clone()),
                SyncDirection::RightToLeft => r2l.push(item.source_path.clone()),
            }
        }
        self.close_modal(window, cx);
        if !l2r.is_empty() {
            self.start_transfer_with_mask(TransferKind::Copy, l2r, right_dir, None);
        }
        if !r2l.is_empty() {
            self.start_transfer_with_mask(TransferKind::Copy, r2l, left_dir, None);
        }
    }

    // ── Visual Keymap Settings Tab ───────────────────────────────────────────

    pub(crate) fn persist_keymap(&self) {
        if !self.persist_enabled {
            return;
        }
        if let Err(err) = atomic_write_toml(&self.paths.keymap_file(), &self.keymap) {
            tracing::warn!(error = %err, "failed to persist keymap.toml");
        }
    }

    pub(crate) fn capture_keymap_event(&mut self, ev: &gpui::KeyDownEvent) -> bool {
        let Some(action) = self.recording_keymap_action else {
            return false;
        };
        let key = ev.keystroke.key.to_lowercase();
        if key == "escape" {
            self.recording_keymap_action = None;
            self.keymap_pending_conflict = None;
            return true;
        }
        // Ignore pure modifier presses.
        if matches!(
            key.as_str(),
            "shift" | "control" | "ctrl" | "alt" | "meta" | "platform" | "super"
        ) {
            return true;
        }
        let m = ev.keystroke.modifiers;
        let stroke = KeyStroke::new(key, m.control || m.platform, m.shift, m.alt);
        if let Some(conflict) = self.keymap.find_conflict(action, &stroke) {
            self.keymap_pending_conflict = Some((action, stroke, conflict));
            self.recording_keymap_action = None;
            return true;
        }
        self.keymap.set_binding(action, stroke, false);
        self.recording_keymap_action = None;
        self.keymap_pending_conflict = None;
        self.persist_keymap();
        true
    }

    pub(crate) fn render_keymap_settings_tab(
        &self,
        pal: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let locale = self.config.locale;
        let ui_fs = self.config.ui_font_size;
        let recording = self.recording_keymap_action;
        let conflict = self.keymap_pending_conflict.clone();

        let mut col = div().flex().flex_col().gap(px(6.0)).child(
            div()
                .text_size(px((ui_fs - 1.0).max(10.0)))
                .text_color(pal.text_secondary)
                .child(t(locale, TextKey::KeymapSavedHint)),
        );

        if let Some((action, stroke, other)) = conflict {
            col = col.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .p(px(8.0))
                    .rounded(px(6.0))
                    .bg(hsla(0.0, 0.72, 0.52, 0.14))
                    .border_1()
                    .border_color(pal.danger)
                    .child(
                        div()
                            .text_size(px((ui_fs - 0.5).max(10.0)))
                            .text_color(pal.danger)
                            .child(SharedString::from(format!(
                                "{} {} ({})",
                                t(locale, TextKey::KeymapConflictPrefix),
                                keymap_action_label(locale, other),
                                stroke.format_display()
                            ))),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(6.0))
                            .child(tc_pill_btn(
                                "km-conf-ok".into(),
                                t(locale, TextKey::Confirm).into(),
                                true,
                                false,
                                ui_fs - 1.0,
                                pal,
                                cx.listener(move |this, _ev, _w, cx| {
                                    this.keymap.set_binding(action, stroke.clone(), true);
                                    this.keymap_pending_conflict = None;
                                    this.persist_keymap();
                                    cx.notify();
                                }),
                            ))
                            .child(tc_pill_btn(
                                "km-conf-cancel".into(),
                                t(locale, TextKey::Cancel).into(),
                                false,
                                false,
                                ui_fs - 1.0,
                                pal,
                                cx.listener(|this, _ev, _w, cx| {
                                    this.keymap_pending_conflict = None;
                                    cx.notify();
                                }),
                            )),
                    ),
            );
        }

        for action in Action::ALL {
            let is_rec = recording == Some(action);
            let cur_str = self
                .keymap
                .binding(action)
                .map(|s| s.format_display())
                .unwrap_or_else(|| "-".into());
            col = col.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(4.0))
                    .bg(if is_rec {
                        pal.bg_button_active
                    } else {
                        hsla(0.0, 0.0, 0.0, 0.0)
                    })
                    .hover(|s| s.bg(pal.bg_row_hover))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(ui_fs - 0.5))
                            .text_color(pal.text_primary)
                            .child(keymap_action_label(locale, action)),
                    )
                    .child(
                        div()
                            .w(px(120.0))
                            .text_size(px((ui_fs - 1.0).max(10.0)))
                            .text_color(if is_rec {
                                pal.accent
                            } else {
                                pal.text_secondary
                            })
                            .child(if is_rec {
                                SharedString::from(t(locale, TextKey::KeymapRecording))
                            } else {
                                SharedString::from(cur_str)
                            }),
                    )
                    .child(tc_pill_btn(
                        SharedString::from(format!("km-rec-{action:?}")),
                        t(locale, TextKey::KeymapRecordBtn).into(),
                        is_rec,
                        false,
                        ui_fs - 1.0,
                        pal,
                        cx.listener(move |this, _ev, _w, cx| {
                            this.recording_keymap_action = Some(action);
                            this.keymap_pending_conflict = None;
                            cx.notify();
                        }),
                    ))
                    .child(tc_pill_btn(
                        SharedString::from(format!("km-clr-{action:?}")),
                        t(locale, TextKey::KeymapClearBtn).into(),
                        false,
                        false,
                        ui_fs - 1.0,
                        pal,
                        cx.listener(move |this, _ev, _w, cx| {
                            this.keymap.clear_binding(action);
                            this.persist_keymap();
                            cx.notify();
                        }),
                    ))
                    .child(tc_pill_btn(
                        SharedString::from(format!("km-rst-{action:?}")),
                        t(locale, TextKey::KeymapResetBtn).into(),
                        false,
                        false,
                        ui_fs - 1.0,
                        pal,
                        cx.listener(move |this, _ev, _w, cx| {
                            this.keymap.reset_action(action);
                            this.persist_keymap();
                            cx.notify();
                        }),
                    )),
            );
        }

        col.into_any_element()
    }
}
