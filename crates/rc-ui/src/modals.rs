use gpui::{
    div, img, prelude::*, px, uniform_list, ClipboardItem, Context, MouseButton, ScrollStrategy,
    SharedString, Window,
};
use gpui_component::input::Input;
use gpui_component::scroll::{Scrollbar, ScrollbarMode};
use gpui_component::Icon;
use gpui_kit_assets::IconName;
use rc_core::{
    archive_stem, detect_archive_format, format_entry_attributes, format_entry_type, t, AppConfig,
    ColumnKind, ConflictChoice, ConflictDecision, HitTestMode, Locale, QuickJumpEngine,
    QuickJumpScope, SortDirection, SortField, TabCloseResult, TabColor, TabLockMode, TabState,
    TabWidthMode, TextKey, ThemeMode, TransferKind, WindowStartMode,
};
use rc_platform::{
    open_default, open_terminal_at, open_url, reveal_in_system_explorer, ClipboardOp,
};
use rc_vfs::VfsPath;

use crate::pane_view::{entry_icon_name, format_modified, format_size};
use crate::theme::{sync_component_theme, tab_color_hsla, Palette};
use crate::workspace_view::{
    column_title, ctx_divider, ctx_menu_item, delete_shortcut, menu_item, primary_shortcut,
    ActiveModal, ContextMenuKind, QuickJumpAction, RustCommanderWorkspace,
};

fn permanent_delete_shortcut() -> SharedString {
    #[cfg(target_os = "macos")]
    {
        SharedString::from("⇧⌘⌫")
    }
    #[cfg(not(target_os = "macos"))]
    {
        SharedString::from("Shift+Del")
    }
}

fn clamped_card_w(window: &Window, default_w: f32) -> f32 {
    let vp_w = f32::from(window.viewport_size().width);
    (vp_w - 24.0).max(320.0).min(default_w)
}

fn tab_display_title(tab: &TabState, locale: Locale) -> String {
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

fn modal_card_origin(
    window: &Window,
    card_w: f32,
    est_h: f32,
    saved_pos: Option<(f32, f32)>,
) -> (f32, f32) {
    let vp = window.viewport_size();
    let max_x = (f32::from(vp.width) - card_w - 8.0).max(8.0);
    let max_y = (f32::from(vp.height) - 100.0).max(8.0);
    match saved_pos {
        Some((x, y)) => (x.clamp(8.0, max_x), y.clamp(8.0, max_y)),
        None => (
            ((f32::from(vp.width) - card_w) * 0.5).clamp(8.0, max_x),
            ((f32::from(vp.height) - est_h) * 0.5).clamp(8.0, max_y),
        ),
    }
}

fn pill_btn(
    id: SharedString,
    label: impl Into<SharedString>,
    active: bool,
    ui_fs: f32,
    pal: Palette,
    handler: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .px(px(10.0))
        .py(px(4.0))
        .rounded(px(4.0))
        .bg(if active {
            pal.bg_button_active
        } else {
            pal.bg_button
        })
        .hover(|s| s.bg(pal.bg_button_hover))
        .cursor_pointer()
        .text_size(px(ui_fs))
        .text_color(pal.text_primary)
        .child(label.into())
        .on_mouse_down(MouseButton::Left, move |ev, window, cx| {
            cx.stop_propagation();
            handler(ev, window, cx);
        })
}

fn pill_btn_disabled(
    id: SharedString,
    label: impl Into<SharedString>,
    ui_fs: f32,
    pal: Palette,
) -> impl IntoElement {
    div()
        .id(id)
        .px(px(10.0))
        .py(px(4.0))
        .rounded(px(4.0))
        .bg(pal.bg_button)
        .opacity(0.5)
        .text_size(px(ui_fs))
        .text_color(pal.text_muted)
        .child(label.into())
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
}

fn ctx_menu_item_disabled(
    id: &'static str,
    icon: Option<IconName>,
    label: impl Into<SharedString>,
    shortcut: Option<SharedString>,
    ui_fs: f32,
    pal: Palette,
) -> impl IntoElement {
    div()
        .id(id)
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .px(px(8.0))
        .py(px(5.0))
        .rounded(px(4.0))
        .opacity(0.55)
        .text_size(px(ui_fs))
        .text_color(pal.text_muted)
        .child(
            div()
                .w(px(14.0))
                .flex()
                .items_center()
                .justify_center()
                .when_some(icon, |d, ic| {
                    d.child(
                        Icon::new(ic)
                            .size(px((ui_fs + 1.0).max(12.0)))
                            .text_color(pal.text_muted),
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
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
}

#[derive(Clone)]
enum QuickJumpEmptyRow {
    Header(&'static str),
    Hotlist {
        sel_idx: usize,
        title: String,
        path: std::path::PathBuf,
    },
    Recent {
        sel_idx: usize,
        query: String,
    },
}

impl RustCommanderWorkspace {
    #[allow(clippy::too_many_arguments)]
    fn modal_drag_bar(
        &self,
        id: &'static str,
        title: impl IntoElement,
        card_w: f32,
        card_x: f32,
        card_y: f32,
        is_qj: bool,
        closable: bool,
        pal: Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let is_dragging = self.dragging_modal.is_some();
        div()
            .id(id)
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .px(px(14.0))
            .py(px(8.0))
            .bg(pal.bg_header)
            .border_b_1()
            .border_color(pal.border)
            .when(is_dragging, |d| d.cursor_grabbing())
            .when(!is_dragging, |d| d.cursor_grab())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &gpui::MouseDownEvent, _w, cx| {
                    if ev.click_count >= 2 {
                        if is_qj {
                            this.quick_jump_pos = None;
                        } else {
                            this.modal_pos = None;
                        }
                        this.dragging_modal = None;
                    } else {
                        this.dragging_modal = Some((
                            f32::from(ev.position.x) - card_x,
                            f32::from(ev.position.y) - card_y,
                            card_w,
                            is_qj,
                        ));
                    }
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(title),
            )
            .when(closable, |d| {
                d.child(
                    div()
                        .id(SharedString::from(format!("{id}-x")))
                        .p(px(2.0))
                        .rounded(px(4.0))
                        .hover(|s| s.bg(pal.bg_button_hover))
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _ev, window, cx| {
                                cx.stop_propagation();
                                if matches!(this.modal, ActiveModal::Settings { .. }) {
                                    this.persist_state();
                                }
                                this.stop_search();
                                this.close_modal(window, cx);
                                cx.notify();
                            }),
                        )
                        .child(
                            Icon::new(IconName::X)
                                .size(px(14.0))
                                .text_color(pal.text_secondary),
                        ),
                )
            })
    }

    pub(crate) fn render_modal(
        &mut self,
        window: &Window,
        pal: Palette,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let locale = self.config.locale;
        let ui_fs = self.config.ui_font_size;
        let list_fs = self.config.list_font_size;
        match self.modal.clone() {
            ActiveModal::None
            | ActiveModal::MultiRename
            | ActiveModal::MaskSelect { .. }
            | ActiveModal::TransferConfirm { .. }
            | ActiveModal::SyncChecklist => None,
            ActiveModal::Conflict {
                info,
                respond,
                apply_to_all,
            } => {
                let make_btn =
                    |label: &'static str, choice: ConflictChoice, cx: &mut Context<Self>| {
                        let r = respond.clone();
                        div()
                            .id(SharedString::from(format!("cf-{choice:?}")))
                            .px(px(10.0))
                            .py(px(4.0))
                            .rounded(px(4.0))
                            .bg(pal.bg_button)
                            .hover(|s| s.bg(pal.bg_button_hover))
                            .cursor_pointer()
                            .text_size(px(ui_fs))
                            .text_color(pal.text_primary)
                            .child(label)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _ev, window, cx| {
                                    cx.stop_propagation();
                                    let _ = r.send(ConflictDecision {
                                        choice,
                                        apply_to_all,
                                    });
                                    this.close_modal(window, cx);
                                    cx.notify();
                                }),
                            )
                            .on_mouse_down(MouseButton::Right, |_, _, cx| {
                                cx.stop_propagation();
                            })
                    };
                let card_w = clamped_card_w(window, 560.0);
                let (card_x, card_y) = modal_card_origin(window, card_w, 240.0, self.modal_pos);
                let drag_bar = self.modal_drag_bar(
                    "cf-dragbar",
                    div()
                        .text_size(px(ui_fs + 2.0))
                        .text_color(pal.text_primary)
                        .child(t(locale, TextKey::ConflictTitle)),
                    card_w,
                    card_x,
                    card_y,
                    false,
                    false,
                    pal,
                    cx,
                );
                Some(
                    div()
                        .absolute()
                        .inset_0()
                        .bg(gpui::hsla(0.0, 0.0, 0.0, 0.5))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_mouse_down(MouseButton::Right, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .child(
                            div()
                                .absolute()
                                .left(px(card_x))
                                .top(px(card_y))
                                .w(px(card_w))
                                .rounded(px(8.0))
                                .bg(pal.bg_panel)
                                .border_1()
                                .border_color(pal.border)
                                .shadow_lg()
                                .overflow_hidden()
                                .flex()
                                .flex_col()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_mouse_down(MouseButton::Right, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .child(drag_bar)
                                .child(
                                    div()
                                        .p(px(14.0))
                                        .flex()
                                        .flex_col()
                                        .gap(px(10.0))
                                        .child(
                                            div()
                                                .id("cf-paths-scroll")
                                                .max_h(px(160.0))
                                                .overflow_y_scroll()
                                                .min_w(px(0.0))
                                                .text_size(px(ui_fs))
                                                .text_color(pal.text_secondary)
                                                .child(SharedString::from(format!(
                                                    "{} ({}, {})\n-> {} ({}, {})",
                                                    info.source.display(),
                                                    format_size(info.src_size),
                                                    format_modified(info.src_modified),
                                                    info.destination.display(),
                                                    format_size(info.dst_size),
                                                    format_modified(info.dst_modified),
                                                ))),
                                        )
                                        .child(
                                            div()
                                                .id("cf-all")
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .gap(px(6.0))
                                                .cursor_pointer()
                                                .text_size(px(ui_fs))
                                                .text_color(pal.text_primary)
                                                .child(if apply_to_all { "[x]" } else { "[ ]" })
                                                .child(t(locale, TextKey::ApplyToAll))
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|this, _ev, _w, cx| {
                                                        cx.stop_propagation();
                                                        if let ActiveModal::Conflict {
                                                            apply_to_all,
                                                            ..
                                                        } = &mut this.modal
                                                        {
                                                            *apply_to_all = !*apply_to_all;
                                                        }
                                                        cx.notify();
                                                    }),
                                                )
                                                .on_mouse_down(MouseButton::Right, |_, _, cx| {
                                                    cx.stop_propagation();
                                                }),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .flex_wrap()
                                                .gap(px(6.0))
                                                .child(make_btn(
                                                    t(locale, TextKey::Overwrite),
                                                    ConflictChoice::Overwrite,
                                                    cx,
                                                ))
                                                .child(make_btn(
                                                    t(locale, TextKey::Skip),
                                                    ConflictChoice::Skip,
                                                    cx,
                                                ))
                                                .child(make_btn(
                                                    t(locale, TextKey::AutoRename),
                                                    ConflictChoice::AutoRename,
                                                    cx,
                                                ))
                                                .child(make_btn(
                                                    t(locale, TextKey::OverwriteIfNewer),
                                                    ConflictChoice::OverwriteIfNewer,
                                                    cx,
                                                ))
                                                .child(make_btn(
                                                    t(locale, TextKey::Cancel),
                                                    ConflictChoice::Cancel,
                                                    cx,
                                                )),
                                        ),
                                ),
                        ),
                )
            }
            ActiveModal::Rename { .. }
            | ActiveModal::NewItem { .. }
            | ActiveModal::AddressBar { .. } => {
                let title_key = match &self.modal {
                    ActiveModal::Rename { .. } => TextKey::RenameTitle,
                    ActiveModal::NewItem { is_dir: true, .. } => TextKey::NewFolderTitle,
                    ActiveModal::NewItem { is_dir: false, .. } => TextKey::NewFileTitle,
                    _ => TextKey::AddressBarTitle,
                };
                let input = self.modal_text_input.clone();
                let card_w = clamped_card_w(window, 460.0);
                let (card_x, card_y) = modal_card_origin(window, card_w, 160.0, self.modal_pos);
                let drag_bar = self.modal_drag_bar(
                    "mdl-dragbar",
                    div()
                        .text_size(px(ui_fs + 1.0))
                        .text_color(pal.text_primary)
                        .child(t(locale, title_key)),
                    card_w,
                    card_x,
                    card_y,
                    false,
                    true,
                    pal,
                    cx,
                );
                Some(
                    div()
                        .absolute()
                        .inset_0()
                        .bg(gpui::hsla(0.0, 0.0, 0.0, 0.45))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _ev, window, cx| {
                                this.close_modal(window, cx);
                                cx.notify();
                            }),
                        )
                        .on_mouse_down(MouseButton::Right, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .child(
                            div()
                                .absolute()
                                .left(px(card_x))
                                .top(px(card_y))
                                .w(px(card_w))
                                .rounded(px(8.0))
                                .bg(pal.bg_panel)
                                .border_1()
                                .border_color(pal.border)
                                .shadow_lg()
                                .overflow_hidden()
                                .flex()
                                .flex_col()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_mouse_down(MouseButton::Right, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .child(drag_bar)
                                .child(
                                    div()
                                        .p(px(14.0))
                                        .flex()
                                        .flex_col()
                                        .gap(px(10.0))
                                        .child(Input::new(&input).cleanable(true))
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .gap(px(8.0))
                                                .child(pill_btn(
                                                    "mdl-ok".into(),
                                                    t(locale, TextKey::Confirm),
                                                    true,
                                                    ui_fs,
                                                    pal,
                                                    cx.listener(|this, _ev, window, cx| {
                                                        this.submit_modal(window, cx);
                                                        cx.notify();
                                                    }),
                                                ))
                                                .child(pill_btn(
                                                    "mdl-cancel".into(),
                                                    t(locale, TextKey::Cancel),
                                                    false,
                                                    ui_fs,
                                                    pal,
                                                    cx.listener(|this, _ev, window, cx| {
                                                        this.close_modal(window, cx);
                                                        cx.notify();
                                                    }),
                                                )),
                                        ),
                                ),
                        ),
                )
            }
            ActiveModal::TabAlias { color, .. } => {
                let colors = [
                    TabColor::Blue,
                    TabColor::Green,
                    TabColor::Amber,
                    TabColor::Red,
                    TabColor::Purple,
                    TabColor::Teal,
                ];
                let input = self.modal_text_input.clone();
                let card_w = clamped_card_w(window, 410.0);
                let (card_x, card_y) = modal_card_origin(window, card_w, 200.0, self.modal_pos);
                let drag_bar = self.modal_drag_bar(
                    "ta-dragbar",
                    div()
                        .text_size(px(ui_fs + 1.0))
                        .text_color(pal.text_primary)
                        .child(t(locale, TextKey::TabAliasTitle)),
                    card_w,
                    card_x,
                    card_y,
                    false,
                    true,
                    pal,
                    cx,
                );
                Some(
                    div()
                        .absolute()
                        .inset_0()
                        .bg(gpui::hsla(0.0, 0.0, 0.0, 0.45))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _ev, window, cx| {
                                this.close_modal(window, cx);
                                cx.notify();
                            }),
                        )
                        .on_mouse_down(MouseButton::Right, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .child(
                            div()
                                .absolute()
                                .left(px(card_x))
                                .top(px(card_y))
                                .w(px(card_w))
                                .rounded(px(8.0))
                                .bg(pal.bg_panel)
                                .border_1()
                                .border_color(pal.border)
                                .shadow_lg()
                                .overflow_hidden()
                                .flex()
                                .flex_col()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_mouse_down(MouseButton::Right, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .child(drag_bar)
                                .child(
                                    div()
                                        .p(px(14.0))
                                        .flex()
                                        .flex_col()
                                        .gap(px(10.0))
                                        .child(Input::new(&input).cleanable(true))
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .gap(px(8.0))
                                                .child(
                                                    div()
                                                        .id("tc-None")
                                                        .px(px(8.0))
                                                        .py(px(2.0))
                                                        .rounded(px(999.0))
                                                        .bg(pal.bg_button)
                                                        .border_2()
                                                        .border_color(if color == TabColor::None {
                                                            pal.accent
                                                        } else {
                                                            pal.border
                                                        })
                                                        .text_size(px((ui_fs - 1.0).max(10.0)))
                                                        .text_color(pal.text_primary)
                                                        .cursor_pointer()
                                                        .child(t(locale, TextKey::ColorNone))
                                                        .on_mouse_down(
                                                            MouseButton::Left,
                                                            cx.listener(|this, _ev, _w, cx| {
                                                                if let ActiveModal::TabAlias {
                                                                    color: cur,
                                                                    ..
                                                                } = &mut this.modal
                                                                {
                                                                    *cur = TabColor::None;
                                                                }
                                                                cx.notify();
                                                            }),
                                                        ),
                                                )
                                                .children(colors.into_iter().map(|c| {
                                                    let is_sel = c == color;
                                                    let sw =
                                                        tab_color_hsla(c).unwrap_or(pal.text_muted);
                                                    div()
                                                        .id(SharedString::from(format!("tc-{c:?}")))
                                                        .w(px(20.0))
                                                        .h(px(20.0))
                                                        .rounded_full()
                                                        .bg(sw)
                                                        .when(is_sel, |d| {
                                                            d.border_2()
                                                                .border_color(pal.text_primary)
                                                        })
                                                        .cursor_pointer()
                                                        .on_mouse_down(
                                                            MouseButton::Left,
                                                            cx.listener(
                                                                move |this, _ev, _w, cx| {
                                                                    if let ActiveModal::TabAlias {
                                                                        color: cur,
                                                                        ..
                                                                    } = &mut this.modal
                                                                    {
                                                                        *cur = c;
                                                                    }
                                                                    cx.notify();
                                                                },
                                                            ),
                                                        )
                                                })),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .gap(px(8.0))
                                                .child(pill_btn(
                                                    "ta-ok".into(),
                                                    t(locale, TextKey::Confirm),
                                                    true,
                                                    ui_fs,
                                                    pal,
                                                    cx.listener(|this, _ev, window, cx| {
                                                        this.submit_modal(window, cx);
                                                        cx.notify();
                                                    }),
                                                ))
                                                .child(pill_btn(
                                                    "ta-cancel".into(),
                                                    t(locale, TextKey::Cancel),
                                                    false,
                                                    ui_fs,
                                                    pal,
                                                    cx.listener(|this, _ev, window, cx| {
                                                        this.close_modal(window, cx);
                                                        cx.notify();
                                                    }),
                                                )),
                                        ),
                                ),
                        ),
                )
            }
            ActiveModal::Settings { active_tab } => {
                let ui_f_in = self.settings_ui_font_input.clone();
                let list_f_in = self.settings_list_font_input.clone();
                #[cfg(windows)]
                let ev_in = self.settings_everything_input.clone();
                let term_in = self.settings_terminal_input.clone();

                #[cfg(target_os = "macos")]
                let (ui_presets, list_presets) = (
                    [
                        "PingFang SC",
                        "Hiragino Sans GB",
                        "Helvetica Neue",
                        "SF Pro Text",
                    ],
                    ["PingFang SC", "Menlo", "JetBrains Mono", "Hiragino Sans GB"],
                );
                #[cfg(windows)]
                let (ui_presets, list_presets) = (
                    [
                        "Microsoft YaHei UI",
                        "Segoe UI",
                        "SimHei",
                        "Noto Sans CJK SC",
                    ],
                    [
                        "Microsoft YaHei UI",
                        "Consolas",
                        "JetBrains Mono",
                        "Segoe UI",
                    ],
                );
                #[cfg(not(any(windows, target_os = "macos")))]
                let (ui_presets, list_presets) = (
                    ["Noto Sans CJK SC", "Sans", "Ubuntu", "Cantarell"],
                    ["Noto Sans CJK SC", "JetBrains Mono", "Monospace", "Sans"],
                );

                let content = match active_tab {
                    0 => div()
                        .flex()
                        .flex_col()
                        .gap(px(10.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .w(px(120.0))
                                        .text_size(px(ui_fs))
                                        .text_color(pal.text_secondary)
                                        .child(t(locale, TextKey::SettingsTheme)),
                                )
                                .child(pill_btn(
                                    "st-dark".into(),
                                    t(locale, TextKey::SettingsThemeDark),
                                    self.config.theme == ThemeMode::Dark,
                                    ui_fs,
                                    pal,
                                    cx.listener(|this, _ev, window, cx| {
                                        this.config.theme = ThemeMode::Dark;
                                        sync_component_theme(ThemeMode::Dark, Some(window), cx);
                                        this.persist_state();
                                        cx.notify();
                                    }),
                                ))
                                .child(pill_btn(
                                    "st-light".into(),
                                    t(locale, TextKey::SettingsThemeLight),
                                    self.config.theme == ThemeMode::Light,
                                    ui_fs,
                                    pal,
                                    cx.listener(|this, _ev, window, cx| {
                                        this.config.theme = ThemeMode::Light;
                                        sync_component_theme(ThemeMode::Light, Some(window), cx);
                                        this.persist_state();
                                        cx.notify();
                                    }),
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .w(px(120.0))
                                        .text_size(px(ui_fs))
                                        .text_color(pal.text_secondary)
                                        .child(t(locale, TextKey::SettingsLanguage)),
                                )
                                .child(pill_btn(
                                    "st-zh".into(),
                                    "简体中文",
                                    self.config.locale == Locale::ZhCn,
                                    ui_fs,
                                    pal,
                                    cx.listener(|this, _ev, _w, cx| {
                                        this.config.locale = Locale::ZhCn;
                                        this.persist_state();
                                        cx.notify();
                                    }),
                                ))
                                .child(pill_btn(
                                    "st-en".into(),
                                    "English",
                                    self.config.locale == Locale::EnUs,
                                    ui_fs,
                                    pal,
                                    cx.listener(|this, _ev, _w, cx| {
                                        this.config.locale = Locale::EnUs;
                                        this.persist_state();
                                        cx.notify();
                                    }),
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .text_size(px(ui_fs))
                                        .text_color(pal.text_secondary)
                                        .child(t(locale, TextKey::SettingsUiFont)),
                                )
                                .child(div().flex().flex_row().flex_wrap().gap(px(4.0)).children(
                                    ui_presets.into_iter().enumerate().map(|(i, f)| {
                                        pill_btn(
                                            SharedString::from(format!("st-uif-{i}")),
                                            f,
                                            self.config.ui_font_family == f,
                                            ui_fs - 0.5,
                                            pal,
                                            cx.listener(move |this, _ev, window, cx| {
                                                this.config.ui_font_family = f.to_string();
                                                this.settings_ui_font_input
                                                    .update(cx, |s, cx| s.set_value(f, window, cx));
                                                this.persist_state();
                                                cx.notify();
                                            }),
                                        )
                                    }),
                                ))
                                .child(Input::new(&ui_f_in)),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .w(px(120.0))
                                        .text_size(px(ui_fs))
                                        .text_color(pal.text_secondary)
                                        .child(t(locale, TextKey::SettingsUiFontSize)),
                                )
                                .child(pill_btn(
                                    "st-uis-dec".into(),
                                    "-",
                                    false,
                                    ui_fs,
                                    pal,
                                    cx.listener(|this, _ev, _w, cx| {
                                        this.config.ui_font_size -= 1.0;
                                        this.config.clamp_metrics();
                                        this.persist_state();
                                        cx.notify();
                                    }),
                                ))
                                .child(
                                    div()
                                        .w(px(42.0))
                                        .text_size(px(ui_fs))
                                        .text_color(pal.text_primary)
                                        .child(format!("{:.0}px", self.config.ui_font_size)),
                                )
                                .child(pill_btn(
                                    "st-uis-inc".into(),
                                    "+",
                                    false,
                                    ui_fs,
                                    pal,
                                    cx.listener(|this, _ev, _w, cx| {
                                        this.config.ui_font_size += 1.0;
                                        this.config.clamp_metrics();
                                        this.persist_state();
                                        cx.notify();
                                    }),
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .text_size(px(ui_fs))
                                        .text_color(pal.text_secondary)
                                        .child(t(locale, TextKey::SettingsListFont)),
                                )
                                .child(div().flex().flex_row().flex_wrap().gap(px(4.0)).children(
                                    list_presets.into_iter().enumerate().map(|(i, f)| {
                                        pill_btn(
                                            SharedString::from(format!("st-lf-{i}")),
                                            f,
                                            self.config.list_font_family == f,
                                            ui_fs - 0.5,
                                            pal,
                                            cx.listener(move |this, _ev, window, cx| {
                                                this.config.list_font_family = f.to_string();
                                                this.settings_list_font_input
                                                    .update(cx, |s, cx| s.set_value(f, window, cx));
                                                this.persist_state();
                                                cx.notify();
                                            }),
                                        )
                                    }),
                                ))
                                .child(Input::new(&list_f_in)),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .w(px(120.0))
                                        .text_size(px(ui_fs))
                                        .text_color(pal.text_secondary)
                                        .child(t(locale, TextKey::SettingsListFontSize)),
                                )
                                .child(pill_btn(
                                    "st-ls-dec".into(),
                                    "-",
                                    false,
                                    ui_fs,
                                    pal,
                                    cx.listener(|this, _ev, _w, cx| {
                                        this.config.list_font_size -= 1.0;
                                        this.config.clamp_metrics();
                                        this.persist_state();
                                        cx.notify();
                                    }),
                                ))
                                .child(
                                    div()
                                        .w(px(42.0))
                                        .text_size(px(ui_fs))
                                        .text_color(pal.text_primary)
                                        .child(format!("{:.0}px", self.config.list_font_size)),
                                )
                                .child(pill_btn(
                                    "st-ls-inc".into(),
                                    "+",
                                    false,
                                    ui_fs,
                                    pal,
                                    cx.listener(|this, _ev, _w, cx| {
                                        this.config.list_font_size += 1.0;
                                        this.config.clamp_metrics();
                                        this.persist_state();
                                        cx.notify();
                                    }),
                                ))
                                .child(
                                    div()
                                        .ml(px(16.0))
                                        .text_size(px(ui_fs))
                                        .text_color(pal.text_secondary)
                                        .child(t(locale, TextKey::SettingsRowHeight)),
                                )
                                .child(pill_btn(
                                    "st-rh-dec".into(),
                                    "-",
                                    false,
                                    ui_fs,
                                    pal,
                                    cx.listener(|this, _ev, _w, cx| {
                                        this.config.row_height -= 2.0;
                                        this.config.clamp_metrics();
                                        this.persist_state();
                                        cx.notify();
                                    }),
                                ))
                                .child(
                                    div()
                                        .w(px(42.0))
                                        .text_size(px(ui_fs))
                                        .text_color(pal.text_primary)
                                        .child(format!("{:.0}px", self.config.row_height)),
                                )
                                .child(pill_btn(
                                    "st-rh-inc".into(),
                                    "+",
                                    false,
                                    ui_fs,
                                    pal,
                                    cx.listener(|this, _ev, _w, cx| {
                                        this.config.row_height += 2.0;
                                        this.config.clamp_metrics();
                                        this.persist_state();
                                        cx.notify();
                                    }),
                                )),
                        ),
                    1 => div()
                        .flex()
                        .flex_col()
                        .gap(px(10.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .w(px(130.0))
                                        .text_size(px(ui_fs))
                                        .text_color(pal.text_secondary)
                                        .child(t(locale, TextKey::SettingsSplitMode)),
                                )
                                .children(
                                    [
                                        (
                                            "st-sp-col2",
                                            rc_core::LayoutPreset::DualColumns,
                                            TextKey::LayoutDualColumns,
                                        ),
                                        (
                                            "st-sp-row2",
                                            rc_core::LayoutPreset::DualRows,
                                            TextKey::LayoutDualRows,
                                        ),
                                        (
                                            "st-sp-t2b1",
                                            rc_core::LayoutPreset::Top2Bottom1,
                                            TextKey::LayoutTop2Bottom1,
                                        ),
                                        (
                                            "st-sp-t1b2",
                                            rc_core::LayoutPreset::Top1Bottom2,
                                            TextKey::LayoutTop1Bottom2,
                                        ),
                                        (
                                            "st-sp-quad",
                                            rc_core::LayoutPreset::Quad,
                                            TextKey::LayoutQuad,
                                        ),
                                    ]
                                    .into_iter()
                                    .map(
                                        |(id, preset, label_key)| {
                                            let active = self.model.preset == preset
                                                && self.model.maximized.is_none();
                                            pill_btn(
                                                id.into(),
                                                t(locale, label_key),
                                                active,
                                                ui_fs,
                                                pal,
                                                cx.listener(move |this, _ev, _w, cx| {
                                                    this.apply_layout_preset(preset);
                                                    cx.notify();
                                                }),
                                            )
                                        },
                                    ),
                                )
                                .child(pill_btn(
                                    "st-sp-max".into(),
                                    t(locale, TextKey::LayoutMaximizePane),
                                    self.model.maximized.is_some(),
                                    ui_fs,
                                    pal,
                                    cx.listener(|this, _ev, _w, cx| {
                                        let active = this.model.active;
                                        this.model.toggle_maximize(active);
                                        this.persist_state();
                                        cx.notify();
                                    }),
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .w(px(130.0))
                                        .text_size(px(ui_fs))
                                        .text_color(pal.text_secondary)
                                        .child(t(locale, TextKey::SettingsWindowStart)),
                                )
                                .child(pill_btn(
                                    "st-ws-rem".into(),
                                    t(locale, TextKey::SettingsWindowRemember),
                                    self.config.window_start_mode == WindowStartMode::RememberLast,
                                    ui_fs,
                                    pal,
                                    cx.listener(|this, _ev, _w, cx| {
                                        this.config.window_start_mode =
                                            WindowStartMode::RememberLast;
                                        this.persist_state();
                                        cx.notify();
                                    }),
                                ))
                                .child(pill_btn(
                                    "st-ws-max".into(),
                                    t(locale, TextKey::SettingsWindowAlwaysMax),
                                    self.config.window_start_mode
                                        == WindowStartMode::AlwaysMaximized,
                                    ui_fs,
                                    pal,
                                    cx.listener(|this, _ev, _w, cx| {
                                        this.config.window_start_mode =
                                            WindowStartMode::AlwaysMaximized;
                                        this.persist_state();
                                        cx.notify();
                                    }),
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .text_size(px(ui_fs))
                                        .text_color(pal.text_secondary)
                                        .child(t(locale, TextKey::SettingsHitMode)),
                                )
                                .child(pill_btn(
                                    "st-hit-f".into(),
                                    t(locale, TextKey::SettingsHitFullRow),
                                    self.config.hit_test_mode == HitTestMode::FullRow,
                                    ui_fs,
                                    pal,
                                    cx.listener(|this, _ev, _w, cx| {
                                        this.config.hit_test_mode = HitTestMode::FullRow;
                                        this.persist_state();
                                        cx.notify();
                                    }),
                                ))
                                .child(pill_btn(
                                    "st-hit-n".into(),
                                    t(locale, TextKey::SettingsHitNameOnly),
                                    self.config.hit_test_mode == HitTestMode::NameOnly,
                                    ui_fs,
                                    pal,
                                    cx.listener(|this, _ev, _w, cx| {
                                        this.config.hit_test_mode = HitTestMode::NameOnly;
                                        this.persist_state();
                                        cx.notify();
                                    }),
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            div()
                                                .text_size(px(ui_fs))
                                                .text_color(pal.text_secondary)
                                                .child(SharedString::from(format!(
                                                    "{} · #{}",
                                                    t(locale, TextKey::SettingsVisibleColumns),
                                                    self.model.active.display_number()
                                                ))),
                                        )
                                        .child(pill_btn(
                                            "st-col-reset".into(),
                                            t(locale, TextKey::CtxResetColumnWidths),
                                            false,
                                            ui_fs - 1.0,
                                            pal,
                                            cx.listener(|this, _ev, _w, cx| {
                                                let pane = this.model.active;
                                                this.config.columns_mut(pane).reset_column_widths();
                                                this.persist_state();
                                                cx.notify();
                                            }),
                                        )),
                                )
                                .child(div().flex().flex_row().flex_wrap().gap(px(6.0)).children(
                                    ColumnKind::ALL.into_iter().map(|col| {
                                        let active_pane = self.model.active;
                                        let on =
                                            self.config.columns(active_pane).is_column_visible(col);
                                        pill_btn(
                                            SharedString::from(format!("st-col-{col:?}")),
                                            format!(
                                                "{} {}",
                                                if on { "[x]" } else { "[ ]" },
                                                column_title(locale, col)
                                            ),
                                            on,
                                            ui_fs - 0.5,
                                            pal,
                                            cx.listener(move |this, _ev, _w, cx| {
                                                let pane = this.model.active;
                                                this.config.columns_mut(pane).toggle_column(col);
                                                this.persist_state();
                                                cx.notify();
                                            }),
                                        )
                                    }),
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .gap(px(8.0))
                                .child(pill_btn(
                                    "st-hid".into(),
                                    format!(
                                        "{} {}",
                                        if self.config.show_hidden {
                                            "[x]"
                                        } else {
                                            "[ ]"
                                        },
                                        t(locale, TextKey::SettingsShowHidden)
                                    ),
                                    self.config.show_hidden,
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
                                .child(pill_btn(
                                    "st-df".into(),
                                    format!(
                                        "{} {}",
                                        if self.config.dirs_first { "[x]" } else { "[ ]" },
                                        t(locale, TextKey::SettingsDirsFirst)
                                    ),
                                    self.config.dirs_first,
                                    ui_fs,
                                    pal,
                                    cx.listener(|this, _ev, _w, cx| {
                                        let v = !this.config.dirs_first;
                                        this.config.dirs_first = v;
                                        let locale = this.config.locale;
                                        for ps in this.model.panes.values_mut() {
                                            let mut spec = ps.sort_spec;
                                            spec.dirs_first = v;
                                            ps.resort_with_locale(spec, locale);
                                        }
                                        this.persist_state();
                                        cx.notify();
                                    }),
                                ))
                                .child(pill_btn(
                                    "st-sb".into(),
                                    format!(
                                        "{} {}",
                                        if self.config.show_sidebar {
                                            "[x]"
                                        } else {
                                            "[ ]"
                                        },
                                        t(locale, TextKey::SettingsShowSidebar)
                                    ),
                                    self.config.show_sidebar,
                                    ui_fs,
                                    pal,
                                    cx.listener(|this, _ev, _w, cx| {
                                        this.config.show_sidebar = !this.config.show_sidebar;
                                        this.persist_state();
                                        cx.notify();
                                    }),
                                ))
                                .child(pill_btn(
                                    "st-native-icons".into(),
                                    format!(
                                        "{} {}",
                                        if self.config.use_native_icons {
                                            "[x]"
                                        } else {
                                            "[ ]"
                                        },
                                        t(locale, TextKey::SettingsUseNativeIcons)
                                    ),
                                    self.config.use_native_icons,
                                    ui_fs,
                                    pal,
                                    cx.listener(|this, _ev, _w, cx| {
                                        this.config.use_native_icons =
                                            !this.config.use_native_icons;
                                        this.persist_state();
                                        cx.notify();
                                    }),
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .w(px(130.0))
                                        .text_size(px(ui_fs))
                                        .text_color(pal.text_secondary)
                                        .child(t(locale, TextKey::SettingsTabWidthMode)),
                                )
                                .child(pill_btn(
                                    "st-tw-af".into(),
                                    t(locale, TextKey::SettingsTabWidthAutoFill),
                                    self.config.tab_width_mode == TabWidthMode::AutoFill,
                                    ui_fs - 0.5,
                                    pal,
                                    cx.listener(|this, _ev, _w, cx| {
                                        this.config.tab_width_mode = TabWidthMode::AutoFill;
                                        this.persist_state();
                                        cx.notify();
                                    }),
                                ))
                                .child(pill_btn(
                                    "st-tw-fx".into(),
                                    t(locale, TextKey::SettingsTabWidthFixed),
                                    self.config.tab_width_mode == TabWidthMode::Fixed,
                                    ui_fs - 0.5,
                                    pal,
                                    cx.listener(|this, _ev, _w, cx| {
                                        this.config.tab_width_mode = TabWidthMode::Fixed;
                                        this.persist_state();
                                        cx.notify();
                                    }),
                                ))
                                .child(pill_btn(
                                    "st-tw-cp".into(),
                                    t(locale, TextKey::SettingsTabWidthCompact),
                                    self.config.tab_width_mode == TabWidthMode::Compact,
                                    ui_fs - 0.5,
                                    pal,
                                    cx.listener(|this, _ev, _w, cx| {
                                        this.config.tab_width_mode = TabWidthMode::Compact;
                                        this.persist_state();
                                        cx.notify();
                                    }),
                                )),
                        )
                        .when(self.config.tab_width_mode == TabWidthMode::Fixed, |d| {
                            d.child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .w(px(130.0))
                                            .text_size(px(ui_fs))
                                            .text_color(pal.text_secondary)
                                            .child(t(locale, TextKey::SettingsTabFixedWidth)),
                                    )
                                    .child(pill_btn(
                                        "st-tfw-dec".into(),
                                        "-",
                                        false,
                                        ui_fs,
                                        pal,
                                        cx.listener(|this, _ev, _w, cx| {
                                            this.config.tab_fixed_width -= 20.0;
                                            this.config.clamp_metrics();
                                            this.persist_state();
                                            cx.notify();
                                        }),
                                    ))
                                    .child(
                                        div()
                                            .w(px(52.0))
                                            .text_size(px(ui_fs))
                                            .text_color(pal.text_primary)
                                            .child(format!("{:.0}px", self.config.tab_fixed_width)),
                                    )
                                    .child(pill_btn(
                                        "st-tfw-inc".into(),
                                        "+",
                                        false,
                                        ui_fs,
                                        pal,
                                        cx.listener(|this, _ev, _w, cx| {
                                            this.config.tab_fixed_width += 20.0;
                                            this.config.clamp_metrics();
                                            this.persist_state();
                                            cx.notify();
                                        }),
                                    )),
                            )
                        })
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .gap(px(8.0))
                                .child(pill_btn(
                                    "st-tmr".into(),
                                    format!(
                                        "{} {}",
                                        if self.config.tab_multi_row {
                                            "[x]"
                                        } else {
                                            "[ ]"
                                        },
                                        t(locale, TextKey::SettingsTabMultiRow)
                                    ),
                                    self.config.tab_multi_row,
                                    ui_fs,
                                    pal,
                                    cx.listener(|this, _ev, _w, cx| {
                                        this.config.tab_multi_row = !this.config.tab_multi_row;
                                        this.persist_state();
                                        cx.notify();
                                    }),
                                ))
                                .child(pill_btn(
                                    "st-ctd".into(),
                                    format!(
                                        "{} {}",
                                        if self.config.confirm_trash_delete {
                                            "[x]"
                                        } else {
                                            "[ ]"
                                        },
                                        t(locale, TextKey::SettingsConfirmTrashDelete)
                                    ),
                                    self.config.confirm_trash_delete,
                                    ui_fs,
                                    pal,
                                    cx.listener(|this, _ev, _w, cx| {
                                        this.config.confirm_trash_delete =
                                            !this.config.confirm_trash_delete;
                                        this.persist_state();
                                        cx.notify();
                                    }),
                                )),
                        ),
                    2 => {
                        let tools = div().flex().flex_col().gap(px(10.0));
                        #[cfg(windows)]
                        let tools = tools.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .text_size(px(ui_fs))
                                        .text_color(pal.text_secondary)
                                        .child(t(locale, TextKey::SettingsEverythingInstance)),
                                )
                                .child(Input::new(&ev_in).cleanable(true)),
                        );
                        let default_fm_active = self.default_fm_active;
                        tools
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .text_size(px(ui_fs))
                                            .text_color(pal.text_secondary)
                                            .child(t(locale, TextKey::SettingsCustomTerminal)),
                                    )
                                    .child(Input::new(&term_in).cleanable(true)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(6.0))
                                    .pt(px(8.0))
                                    .border_t_1()
                                    .border_color(pal.border)
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .justify_between()
                                            .child(
                                                div()
                                                    .text_size(px(ui_fs))
                                                    .text_color(pal.text_secondary)
                                                    .child(t(
                                                        locale,
                                                        TextKey::SettingsDefaultFmTitle,
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .px(px(6.0))
                                                    .py(px(1.0))
                                                    .rounded(px(999.0))
                                                    .bg(if default_fm_active {
                                                        pal.drop_copy_bg
                                                    } else {
                                                        pal.bg_button
                                                    })
                                                    .text_size(px((ui_fs - 1.5).max(10.0)))
                                                    .text_color(if default_fm_active {
                                                        pal.success
                                                    } else {
                                                        pal.text_muted
                                                    })
                                                    .child(t(
                                                        locale,
                                                        if default_fm_active {
                                                            TextKey::SettingsDefaultFmActive
                                                        } else {
                                                            TextKey::SettingsDefaultFmInactive
                                                        },
                                                    )),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(px((ui_fs - 1.0).max(10.5)))
                                            .text_color(pal.text_muted)
                                            .child(t(locale, TextKey::SettingsDefaultFmDesc)),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .gap(px(8.0))
                                            .child(pill_btn(
                                                "st-fm-enable".into(),
                                                t(locale, TextKey::SettingsDefaultFmEnable),
                                                default_fm_active,
                                                ui_fs - 0.5,
                                                pal,
                                                cx.listener(move |this, _ev, _w, cx| {
                                                    this.open_default_fm_enable();
                                                    let note = this.status_note.clone();
                                                    let is_err = note
                                                        != t(
                                                            locale,
                                                            TextKey::SettingsDefaultFmEnabledNote,
                                                        );
                                                    this.show_toast(note, is_err);
                                                    cx.notify();
                                                }),
                                            ))
                                            .child(pill_btn(
                                                "st-fm-restore".into(),
                                                t(locale, TextKey::SettingsDefaultFmRestore),
                                                false,
                                                ui_fs - 0.5,
                                                pal,
                                                cx.listener(move |this, _ev, _w, cx| {
                                                    this.open_default_fm_restore();
                                                    let note = this.status_note.clone();
                                                    let is_err = note
                                                        != t(
                                                            locale,
                                                            TextKey::SettingsDefaultFmRestoredNote,
                                                        );
                                                    this.show_toast(note, is_err);
                                                    cx.notify();
                                                }),
                                            )),
                                    ),
                            )
                    }
                    3 => div().child(self.render_keymap_settings_tab(pal, cx)),
                    _ => div(),
                };

                let vp_s = window.viewport_size();
                let card_w = 640.0_f32.min((f32::from(vp_s.width) - 24.0).max(320.0));
                let max_body_h = (f32::from(vp_s.height) - 130.0).max(200.0);
                let (card_x, card_y) = modal_card_origin(
                    window,
                    card_w,
                    520.0_f32.min(f32::from(vp_s.height) - 32.0),
                    self.modal_pos,
                );
                let drag_bar = self.modal_drag_bar(
                    "st-dragbar",
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            Icon::new(IconName::Settings)
                                .size(px(15.0))
                                .text_color(pal.accent),
                        )
                        .child(
                            div()
                                .text_size(px(ui_fs + 2.0))
                                .text_color(pal.text_primary)
                                .child(t(locale, TextKey::SettingsTitle)),
                        ),
                    card_w,
                    card_x,
                    card_y,
                    false,
                    true,
                    pal,
                    cx,
                );
                Some(
                    div()
                        .absolute()
                        .inset_0()
                        .bg(gpui::hsla(0.0, 0.0, 0.0, 0.45))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _ev, window, cx| {
                                this.persist_state();
                                this.close_modal(window, cx);
                                cx.notify();
                            }),
                        )
                        .on_mouse_down(MouseButton::Right, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .child(
                            div()
                                .absolute()
                                .left(px(card_x))
                                .top(px(card_y))
                                .w(px(card_w))
                                .rounded(px(8.0))
                                .bg(pal.bg_panel)
                                .border_1()
                                .border_color(pal.border)
                                .shadow_lg()
                                .overflow_hidden()
                                .flex()
                                .flex_col()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_mouse_down(MouseButton::Right, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .child(drag_bar)
                                .child(
                                    div()
                                        .id("st-body-scroll")
                                        .max_h(px(max_body_h))
                                        .overflow_y_scroll()
                                        .p(px(16.0))
                                        .flex()
                                        .flex_col()
                                        .gap(px(12.0))
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .gap(px(6.0))
                                                .border_b_1()
                                                .border_color(pal.border)
                                                .pb(px(8.0))
                                                .child(pill_btn(
                                                    "st-tab-0".into(),
                                                    t(locale, TextKey::SettingsTabFonts),
                                                    active_tab == 0,
                                                    ui_fs,
                                                    pal,
                                                    cx.listener(|this, _ev, _w, cx| {
                                                        if let ActiveModal::Settings {
                                                            active_tab,
                                                        } = &mut this.modal
                                                        {
                                                            *active_tab = 0;
                                                        }
                                                        cx.notify();
                                                    }),
                                                ))
                                                .child(pill_btn(
                                                    "st-tab-1".into(),
                                                    t(locale, TextKey::SettingsTabBehavior),
                                                    active_tab == 1,
                                                    ui_fs,
                                                    pal,
                                                    cx.listener(|this, _ev, _w, cx| {
                                                        if let ActiveModal::Settings {
                                                            active_tab,
                                                        } = &mut this.modal
                                                        {
                                                            *active_tab = 1;
                                                        }
                                                        cx.notify();
                                                    }),
                                                ))
                                                .child(pill_btn(
                                                    "st-tab-2".into(),
                                                    t(locale, TextKey::SettingsTabTools),
                                                    active_tab == 2,
                                                    ui_fs,
                                                    pal,
                                                    cx.listener(|this, _ev, _w, cx| {
                                                        if let ActiveModal::Settings {
                                                            active_tab,
                                                        } = &mut this.modal
                                                        {
                                                            *active_tab = 2;
                                                        }
                                                        cx.notify();
                                                    }),
                                                ))
                                                .child(pill_btn(
                                                    "st-tab-3".into(),
                                                    t(locale, TextKey::SettingsTabKeymap),
                                                    active_tab == 3,
                                                    ui_fs,
                                                    pal,
                                                    cx.listener(|this, _ev, _w, cx| {
                                                        if let ActiveModal::Settings {
                                                            active_tab,
                                                        } = &mut this.modal
                                                        {
                                                            *active_tab = 3;
                                                        }
                                                        cx.notify();
                                                    }),
                                                )),
                                        )
                                        .child(content)
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .justify_between()
                                                .pt(px(8.0))
                                                .border_t_1()
                                                .border_color(pal.border)
                                                .child(pill_btn(
                                                    "st-reset".into(),
                                                    t(locale, TextKey::SettingsResetDefaults),
                                                    false,
                                                    ui_fs,
                                                    pal,
                                                    cx.listener(|this, _ev, window, cx| {
                                                        let recent_searches =
                                                            this.config.recent_searches.clone();
                                                        let window_geometry =
                                                            this.config.window_geometry;
                                                        this.config = AppConfig::default();
                                                        this.config.recent_searches =
                                                            recent_searches;
                                                        this.config.window_geometry =
                                                            window_geometry;
                                                        this.apply_layout_preset(
                                                            rc_core::LayoutPreset::DualColumns,
                                                        );
                                                        let show_hidden = this.config.show_hidden;
                                                        let dirs_first = this.config.dirs_first;
                                                        let locale = this.config.locale;
                                                        for ps in this.model.panes.values_mut() {
                                                            ps.show_hidden = show_hidden;
                                                            let mut spec = ps.sort_spec;
                                                            spec.dirs_first = dirs_first;
                                                            ps.resort_with_locale(spec, locale);
                                                        }
                                                        this.reload_visible_panes();
                                                        sync_component_theme(
                                                            this.config.theme,
                                                            Some(window),
                                                            cx,
                                                        );
                                                        let uf = this.config.ui_font_family.clone();
                                                        let lf =
                                                            this.config.list_font_family.clone();
                                                        this.settings_ui_font_input
                                                            .update(cx, |s, cx| {
                                                                s.set_value(uf, window, cx)
                                                            });
                                                        this.settings_list_font_input
                                                            .update(cx, |s, cx| {
                                                                s.set_value(lf, window, cx)
                                                            });
                                                        this.settings_everything_input
                                                            .update(cx, |s, cx| {
                                                                s.set_value("", window, cx)
                                                            });
                                                        this.settings_terminal_input
                                                            .update(cx, |s, cx| {
                                                                s.set_value("", window, cx)
                                                            });
                                                        this.persist_state();
                                                        cx.notify();
                                                    }),
                                                ))
                                                .child(pill_btn(
                                                    "st-close".into(),
                                                    t(locale, TextKey::SettingsSaveClose),
                                                    true,
                                                    ui_fs,
                                                    pal,
                                                    cx.listener(|this, _ev, window, cx| {
                                                        this.persist_state();
                                                        this.close_modal(window, cx);
                                                        cx.notify();
                                                    }),
                                                )),
                                        ),
                                ),
                        ),
                )
            }
            ActiveModal::ContextMenu {
                pane,
                kind,
                position,
            } => {
                let vp = window.viewport_size();
                let vp_w = f32::from(vp.width);
                let vp_h = f32::from(vp.height);
                let menu_w = 276.0_f32;
                let item_h = (ui_fs * 1.55 + 12.0).max(28.0);
                let est_h = match &kind {
                    ContextMenuKind::Item { target, is_dir } => {
                        let base = if *is_dir { 17.0 } else { 14.0 };
                        let extra = if !*is_dir && detect_archive_format(target).is_some() {
                            2.0
                        } else {
                            0.0
                        };
                        let win_extra = if cfg!(windows) { 2.0 } else { 0.0 };
                        let dividers = if cfg!(windows) { 6.0 } else { 5.0 };
                        (base + extra + win_extra) * item_h + dividers * 7.0 + 18.0
                    }
                    ContextMenuKind::BlankArea => {
                        if self.model.pane(pane).current_path().as_local().is_some() {
                            let win_extra = if cfg!(windows) { 1.0 } else { 0.0 };
                            (10.0 + win_extra) * item_h + 2.0 * 7.0 + 24.0
                        } else {
                            3.0 * item_h + 24.0
                        }
                    }
                    ContextMenuKind::Tab { .. } => 9.0 * item_h + 2.0 * 7.0 + 18.0,
                    ContextMenuKind::ColumnHeader => 9.0 * item_h + 7.0 + 44.0,
                };
                let x = f32::from(position.x)
                    .min((vp_w - menu_w - 8.0).max(8.0))
                    .max(8.0);
                let click_y = f32::from(position.y);
                let flip_up = click_y + est_h > vp_h - 8.0;
                let bottom_px = if click_y >= est_h + 8.0 {
                    (vp_h - click_y).max(8.0)
                } else {
                    8.0
                };

                #[cfg(windows)]
                let reveal_key = TextKey::CtxRevealInExplorer;
                #[cfg(target_os = "macos")]
                let reveal_key = TextKey::CtxRevealInFinder;
                #[cfg(all(unix, not(target_os = "macos")))]
                let reveal_key = TextKey::CtxOpenInFileManager;

                let menu_card = div()
                    .absolute()
                    .left(px(x))
                    .when(!flip_up, |d| d.top(px(click_y.max(8.0))))
                    .when(flip_up, |d| d.bottom(px(bottom_px)))
                    .max_h(px((vp_h - 16.0).max(120.0)))
                    .overflow_hidden()
                    .w(px(menu_w))
                    .p(px(6.0))
                    .rounded(px(8.0))
                    .bg(pal.bg_panel)
                    .border_1()
                    .border_color(pal.border)
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation());
                let menu_body = div()
                    .id("rc-ctx-menu-scroll")
                    .max_h(px((vp_h - 28.0).max(108.0)))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(1.0));

                let menu_body = match kind {
                    ContextMenuKind::Tab { tab_index: t_idx } => {
                        let tabs = self.model.pane(pane).tabs.tabs();
                        let tab_opt = tabs.get(t_idx);
                        let cur_alias = tab_opt.and_then(|t| t.alias.clone()).unwrap_or_default();
                        let cur_color = tab_opt.map(|t| t.color).unwrap_or(TabColor::None);
                        let cur_lock = tab_opt
                            .map(|t| t.lock_mode)
                            .unwrap_or(TabLockMode::Unlocked);
                        let can_close_tab = tabs.len() > 1;
                        let can_close_others = tabs
                            .iter()
                            .enumerate()
                            .any(|(i, t)| i != t_idx && !t.lock_mode.is_locked());
                        let can_close_right = tabs
                            .iter()
                            .enumerate()
                            .any(|(i, t)| i > t_idx && !t.lock_mode.is_locked());
                        menu_body
                            .child(ctx_menu_item(
                                "ctx-lock",
                                Some(IconName::Lock),
                                t(locale, TextKey::BtnLockTab),
                                None,
                                cur_lock == TabLockMode::Locked,
                                ui_fs,
                                pal,
                                cx.listener(move |this, _ev, window, cx| {
                                    if let Some(id) =
                                        this.model.pane(pane).tabs.tabs().get(t_idx).map(|t| t.id)
                                    {
                                        if let Some(tm) =
                                            this.model.pane_mut(pane).tabs.tab_by_id_mut(id)
                                        {
                                            tm.set_lock_mode(TabLockMode::Locked);
                                        }
                                    }
                                    this.close_modal(window, cx);
                                    this.reload_pane(pane);
                                    this.sync_watched_dirs();
                                    this.persist_state();
                                    cx.notify();
                                }),
                            ))
                            .child(ctx_menu_item(
                                "ctx-lock-allow",
                                Some(IconName::LockOpen),
                                t(locale, TextKey::BtnLockAllowDir),
                                None,
                                cur_lock == TabLockMode::LockedAllowDirChange,
                                ui_fs,
                                pal,
                                cx.listener(move |this, _ev, window, cx| {
                                    if let Some(id) =
                                        this.model.pane(pane).tabs.tabs().get(t_idx).map(|t| t.id)
                                    {
                                        if let Some(tm) =
                                            this.model.pane_mut(pane).tabs.tab_by_id_mut(id)
                                        {
                                            tm.set_lock_mode(TabLockMode::LockedAllowDirChange);
                                        }
                                    }
                                    this.close_modal(window, cx);
                                    this.reload_pane(pane);
                                    this.sync_watched_dirs();
                                    this.persist_state();
                                    cx.notify();
                                }),
                            ))
                            .child(ctx_menu_item(
                                "ctx-unlock",
                                Some(IconName::LockOpen),
                                t(locale, TextKey::BtnUnlockTab),
                                None,
                                cur_lock == TabLockMode::Unlocked,
                                ui_fs,
                                pal,
                                cx.listener(move |this, _ev, window, cx| {
                                    if let Some(id) =
                                        this.model.pane(pane).tabs.tabs().get(t_idx).map(|t| t.id)
                                    {
                                        if let Some(tm) =
                                            this.model.pane_mut(pane).tabs.tab_by_id_mut(id)
                                        {
                                            tm.set_lock_mode(TabLockMode::Unlocked);
                                        }
                                    }
                                    this.close_modal(window, cx);
                                    this.persist_state();
                                    cx.notify();
                                }),
                            ))
                            .child(ctx_divider(pal))
                            .child(ctx_menu_item(
                                "ctx-alias",
                                Some(IconName::Palette),
                                t(locale, TextKey::BtnSetAlias),
                                None,
                                false,
                                ui_fs,
                                pal,
                                cx.listener(move |this, _ev, window, cx| {
                                    this.open_tab_alias_modal(
                                        pane,
                                        t_idx,
                                        cur_alias.clone(),
                                        cur_color,
                                        window,
                                        cx,
                                    );
                                    cx.notify();
                                }),
                            ))
                            .child(ctx_menu_item(
                                "ctx-new-tab",
                                Some(IconName::Plus),
                                t(locale, TextKey::CtxNewTab),
                                Some(primary_shortcut("T")),
                                false,
                                ui_fs,
                                pal,
                                cx.listener(move |this, _ev, window, cx| {
                                    let p = this
                                        .model
                                        .pane(pane)
                                        .tabs
                                        .tabs()
                                        .get(t_idx)
                                        .map(|t| t.current_path.clone())
                                        .unwrap_or_else(|| {
                                            this.model.pane(pane).current_path().clone()
                                        });
                                    this.model.pane_mut(pane).tabs.open_tab(p, true);
                                    this.model.pane_mut(pane).clear_selection();
                                    this.pending_sync_filter = true;
                                    this.reload_pane(pane);
                                    this.sync_watched_dirs();
                                    this.persist_state();
                                    this.close_modal(window, cx);
                                    cx.notify();
                                }),
                            ))
                            .child(ctx_menu_item(
                                "ctx-dup-tab",
                                Some(IconName::CopyPlus),
                                t(locale, TextKey::CtxDuplicateTab),
                                None,
                                false,
                                ui_fs,
                                pal,
                                cx.listener(move |this, _ev, window, cx| {
                                    if this
                                        .model
                                        .pane_mut(pane)
                                        .tabs
                                        .duplicate_tab(t_idx)
                                        .is_some()
                                    {
                                        this.model.pane_mut(pane).clear_selection();
                                        this.pending_sync_filter = true;
                                        this.reload_pane(pane);
                                        this.sync_watched_dirs();
                                        this.persist_state();
                                    }
                                    this.close_modal(window, cx);
                                    cx.notify();
                                }),
                            ))
                            .child(ctx_divider(pal))
                            .child(if can_close_tab {
                                ctx_menu_item(
                                    "ctx-close-tab",
                                    Some(IconName::X),
                                    t(locale, TextKey::BtnCloseTab),
                                    Some(primary_shortcut("W")),
                                    false,
                                    ui_fs,
                                    pal,
                                    cx.listener(move |this, _ev, window, cx| {
                                        this.close_modal(window, cx);
                                        this.request_close_tab(pane, t_idx);
                                        cx.notify();
                                    }),
                                )
                                .into_any_element()
                            } else {
                                ctx_menu_item_disabled(
                                    "ctx-close-tab",
                                    Some(IconName::X),
                                    t(locale, TextKey::BtnCloseTab),
                                    Some(primary_shortcut("W")),
                                    ui_fs,
                                    pal,
                                )
                                .into_any_element()
                            })
                            .child(if can_close_others {
                                ctx_menu_item(
                                    "ctx-close-other-tabs",
                                    None,
                                    t(locale, TextKey::CtxCloseOtherTabs),
                                    None,
                                    false,
                                    ui_fs,
                                    pal,
                                    cx.listener(move |this, _ev, window, cx| {
                                        if this.model.pane_mut(pane).tabs.close_other_tabs(t_idx)
                                            > 0
                                        {
                                            this.model.pane_mut(pane).clear_selection();
                                            this.pending_sync_filter = true;
                                            this.reload_pane(pane);
                                            this.sync_watched_dirs();
                                            this.persist_state();
                                        }
                                        this.close_modal(window, cx);
                                        cx.notify();
                                    }),
                                )
                                .into_any_element()
                            } else {
                                ctx_menu_item_disabled(
                                    "ctx-close-other-tabs",
                                    None,
                                    t(locale, TextKey::CtxCloseOtherTabs),
                                    None,
                                    ui_fs,
                                    pal,
                                )
                                .into_any_element()
                            })
                            .child(if can_close_right {
                                ctx_menu_item(
                                    "ctx-close-right-tabs",
                                    None,
                                    t(locale, TextKey::CtxCloseTabsRight),
                                    None,
                                    false,
                                    ui_fs,
                                    pal,
                                    cx.listener(move |this, _ev, window, cx| {
                                        if this.model.pane_mut(pane).tabs.close_tabs_to_right(t_idx)
                                            > 0
                                        {
                                            this.model.pane_mut(pane).clear_selection();
                                            this.pending_sync_filter = true;
                                            this.reload_pane(pane);
                                            this.sync_watched_dirs();
                                            this.persist_state();
                                        }
                                        this.close_modal(window, cx);
                                        cx.notify();
                                    }),
                                )
                                .into_any_element()
                            } else {
                                ctx_menu_item_disabled(
                                    "ctx-close-right-tabs",
                                    None,
                                    t(locale, TextKey::CtxCloseTabsRight),
                                    None,
                                    ui_fs,
                                    pal,
                                )
                                .into_any_element()
                            })
                    }
                    ContextMenuKind::Item {
                        target: path,
                        is_dir,
                    } => {
                        let p_open = path.clone();
                        let p_newtab = path.clone();
                        let p_opp = path.clone();
                        let p_ren = path.clone();
                        let p_copy = path.clone();
                        let p_term = path.clone();
                        let p_rev = path.clone();
                        let p_sz = path.clone();
                        let p_zip = path.clone();
                        let p_ext_here = path.clone();
                        let p_ext_dir = path.clone();
                        let is_archive = !is_dir && detect_archive_format(&path).is_some();
                        let archive_dir_label = if is_archive {
                            format!(
                                "{} ({}/)",
                                t(locale, TextKey::CtxExtractToFolder),
                                archive_stem(&path)
                            )
                        } else {
                            String::new()
                        };
                        let p_send = path.clone();
                        let p_more = path.clone();
                        let p_props = path;
                        let is_local_cur =
                            self.model.pane(pane).current_path().as_local().is_some();
                        let target_pane = self.model.target_pane_for(pane);
                        let is_local_opp = target_pane
                            .and_then(|tp| self.model.pane(tp).current_path().as_local())
                            .is_some();

                        menu_body
                            .child(ctx_menu_item(
                                "ctx-open",
                                Some(if is_dir {
                                    IconName::FolderOpen
                                } else {
                                    IconName::ExternalLink
                                }),
                                t(locale, TextKey::CtxOpen),
                                Some(SharedString::from("Enter")),
                                false,
                                ui_fs,
                                pal,
                                cx.listener(move |this, _ev, window, cx| {
                                    if is_dir {
                                        this.navigate_pane(pane, VfsPath::Local(p_open.clone()));
                                    } else if let Err(e) = open_default(&p_open) {
                                        let msg = e.to_string();
                                        this.status_note = msg.clone();
                                        this.show_toast(msg, true);
                                    }
                                    this.close_modal(window, cx);
                                    cx.notify();
                                }),
                            ))
                            .when(is_dir, |d| {
                                d.child(ctx_menu_item(
                                    "ctx-open-newtab",
                                    Some(IconName::Plus),
                                    t(locale, TextKey::CtxOpenInNewTab),
                                    None,
                                    false,
                                    ui_fs,
                                    pal,
                                    cx.listener(move |this, _ev, window, cx| {
                                        this.model
                                            .pane_mut(pane)
                                            .tabs
                                            .open_tab(VfsPath::Local(p_newtab.clone()), true);
                                        this.pending_sync_filter = true;
                                        this.reload_pane(pane);
                                        this.sync_watched_dirs();
                                        this.persist_state();
                                        this.close_modal(window, cx);
                                        cx.notify();
                                    }),
                                ))
                                .child(ctx_menu_item(
                                    "ctx-open-opp",
                                    Some(IconName::PanelRight),
                                    t(locale, TextKey::CtxOpenInOppositePane),
                                    None,
                                    false,
                                    ui_fs,
                                    pal,
                                    cx.listener(move |this, _ev, window, cx| {
                                        if let Some(tp) = this.model.target_pane_for(pane) {
                                            this.navigate_pane_background(
                                                tp,
                                                VfsPath::Local(p_opp.clone()),
                                            );
                                        }
                                        this.close_modal(window, cx);
                                        cx.notify();
                                    }),
                                ))
                            })
                            .child(ctx_divider(pal))
                            .child(if is_local_opp {
                                ctx_menu_item(
                                    "ctx-f5-copy",
                                    Some(IconName::Copy),
                                    t(locale, TextKey::CtxCopyToOpposite),
                                    Some(SharedString::from("F5")),
                                    false,
                                    ui_fs,
                                    pal,
                                    cx.listener(move |this, _ev, window, cx| {
                                        let srcs = this.model.pane(pane).effective_selection();
                                        if let Some(dst) = this
                                            .model
                                            .target_pane_for(pane)
                                            .and_then(|tp| {
                                                this.model.pane(tp).current_path().as_local()
                                            })
                                            .map(std::path::PathBuf::from)
                                        {
                                            this.start_transfer(TransferKind::Copy, srcs, dst);
                                        }
                                        this.close_modal(window, cx);
                                        cx.notify();
                                    }),
                                )
                                .into_any_element()
                            } else {
                                ctx_menu_item_disabled(
                                    "ctx-f5-copy",
                                    Some(IconName::Copy),
                                    t(locale, TextKey::CtxCopyToOpposite),
                                    Some(SharedString::from("F5")),
                                    ui_fs,
                                    pal,
                                )
                                .into_any_element()
                            })
                            .child(if is_local_opp {
                                ctx_menu_item(
                                    "ctx-f6-move",
                                    Some(IconName::ArrowRight),
                                    t(locale, TextKey::CtxMoveToOpposite),
                                    Some(SharedString::from("F6")),
                                    false,
                                    ui_fs,
                                    pal,
                                    cx.listener(move |this, _ev, window, cx| {
                                        let srcs = this.model.pane(pane).effective_selection();
                                        if let Some(dst) = this
                                            .model
                                            .target_pane_for(pane)
                                            .and_then(|tp| {
                                                this.model.pane(tp).current_path().as_local()
                                            })
                                            .map(std::path::PathBuf::from)
                                        {
                                            this.start_transfer(TransferKind::Move, srcs, dst);
                                        }
                                        this.close_modal(window, cx);
                                        cx.notify();
                                    }),
                                )
                                .into_any_element()
                            } else {
                                ctx_menu_item_disabled(
                                    "ctx-f6-move",
                                    Some(IconName::ArrowRight),
                                    t(locale, TextKey::CtxMoveToOpposite),
                                    Some(SharedString::from("F6")),
                                    ui_fs,
                                    pal,
                                )
                                .into_any_element()
                            })
                            .child(ctx_divider(pal))
                            .child(ctx_menu_item(
                                "ctx-clip-copy",
                                Some(IconName::Copy),
                                t(locale, TextKey::CtxClipCopy),
                                Some(primary_shortcut("C")),
                                false,
                                ui_fs,
                                pal,
                                cx.listener(|this, _ev, window, cx| {
                                    this.copy_or_cut_clipboard(ClipboardOp::Copy);
                                    this.close_modal(window, cx);
                                    cx.notify();
                                }),
                            ))
                            .child(ctx_menu_item(
                                "ctx-clip-cut",
                                Some(IconName::Scissors),
                                t(locale, TextKey::CtxClipCut),
                                Some(primary_shortcut("X")),
                                false,
                                ui_fs,
                                pal,
                                cx.listener(|this, _ev, window, cx| {
                                    this.copy_or_cut_clipboard(ClipboardOp::Cut);
                                    this.close_modal(window, cx);
                                    cx.notify();
                                }),
                            ))
                            .child(if is_local_cur {
                                ctx_menu_item(
                                    "ctx-clip-paste",
                                    Some(IconName::ClipboardPaste),
                                    t(locale, TextKey::CtxClipPaste),
                                    Some(primary_shortcut("V")),
                                    false,
                                    ui_fs,
                                    pal,
                                    cx.listener(|this, _ev, window, cx| {
                                        this.paste_clipboard();
                                        this.close_modal(window, cx);
                                        cx.notify();
                                    }),
                                )
                                .into_any_element()
                            } else {
                                ctx_menu_item_disabled(
                                    "ctx-clip-paste",
                                    Some(IconName::ClipboardPaste),
                                    t(locale, TextKey::CtxClipPaste),
                                    Some(primary_shortcut("V")),
                                    ui_fs,
                                    pal,
                                )
                                .into_any_element()
                            })
                            .child(ctx_divider(pal))
                            .child(ctx_menu_item(
                                "ctx-ren",
                                Some(IconName::Pencil),
                                t(locale, TextKey::CtxRename),
                                Some(SharedString::from("F2")),
                                false,
                                ui_fs,
                                pal,
                                cx.listener(move |this, _ev, window, cx| {
                                    if let Some(entry) = this
                                        .model
                                        .pane(pane)
                                        .entries
                                        .iter()
                                        .find(|e| e.path == p_ren)
                                        .cloned()
                                    {
                                        this.open_rename_modal(pane, &entry, window, cx);
                                    } else {
                                        this.close_modal(window, cx);
                                    }
                                    cx.notify();
                                }),
                            ))
                            .child(ctx_menu_item(
                                "ctx-del",
                                Some(IconName::Trash),
                                t(locale, TextKey::CtxDelete),
                                Some(delete_shortcut()),
                                false,
                                ui_fs,
                                pal,
                                cx.listener(|this, _ev, window, cx| {
                                    this.close_modal(window, cx);
                                    this.delete_selected(false);
                                    cx.notify();
                                }),
                            ))
                            .child(ctx_menu_item(
                                "ctx-pdel",
                                Some(IconName::TriangleAlert),
                                t(locale, TextKey::CtxPermanentDelete),
                                Some(permanent_delete_shortcut()),
                                false,
                                ui_fs,
                                pal,
                                cx.listener(|this, _ev, window, cx| {
                                    this.close_modal(window, cx);
                                    this.delete_selected(true);
                                    cx.notify();
                                }),
                            ))
                            .child(ctx_divider(pal))
                            .child(ctx_menu_item(
                                "ctx-copy-path",
                                Some(IconName::Clipboard),
                                t(locale, TextKey::BtnCopyPath),
                                None,
                                false,
                                ui_fs,
                                pal,
                                cx.listener(move |this, _ev, window, cx| {
                                    let selected = this.model.pane(pane).effective_selection();
                                    let text = if selected.len() > 1 && selected.contains(&p_copy) {
                                        selected
                                            .iter()
                                            .map(|p| p.to_string_lossy().into_owned())
                                            .collect::<Vec<_>>()
                                            .join("\n")
                                    } else {
                                        p_copy.to_string_lossy().into_owned()
                                    };
                                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                                    this.status_note = t(locale, TextKey::StatusPathCopied).into();
                                    this.close_modal(window, cx);
                                    cx.notify();
                                }),
                            ))
                            .child(ctx_menu_item(
                                "ctx-term",
                                Some(IconName::SquareTerminal),
                                t(locale, TextKey::BtnOpenTerminal),
                                None,
                                false,
                                ui_fs,
                                pal,
                                cx.listener(move |this, _ev, window, cx| {
                                    let dir = if p_term.is_dir() {
                                        p_term.as_path()
                                    } else {
                                        p_term.parent().unwrap_or(&p_term)
                                    };
                                    if let Err(e) = open_terminal_at(
                                        dir,
                                        this.config.custom_terminal.as_deref(),
                                    ) {
                                        let msg = e.to_string();
                                        this.status_note = msg.clone();
                                        this.show_toast(msg, true);
                                    }
                                    this.close_modal(window, cx);
                                    cx.notify();
                                }),
                            ))
                            .child(ctx_menu_item(
                                "ctx-reveal",
                                Some(IconName::ExternalLink),
                                t(locale, reveal_key),
                                None,
                                false,
                                ui_fs,
                                pal,
                                cx.listener(move |this, _ev, window, cx| {
                                    if let Err(e) = reveal_in_system_explorer(&p_rev) {
                                        let msg = e.to_string();
                                        this.status_note = msg.clone();
                                        this.show_toast(msg, true);
                                    }
                                    this.close_modal(window, cx);
                                    cx.notify();
                                }),
                            ))
                            .when(is_dir, |d| {
                                d.child(ctx_menu_item(
                                    "ctx-measure-dir",
                                    Some(IconName::ChartPie),
                                    t(locale, TextKey::CtxMeasureFolderSize),
                                    Some(SharedString::from("Alt+Shift+Enter")),
                                    false,
                                    ui_fs,
                                    pal,
                                    cx.listener(move |this, _ev, window, cx| {
                                        let selected = this.model.pane(pane).effective_selection();
                                        let targets =
                                            if selected.len() > 1 && selected.contains(&p_sz) {
                                                selected
                                            } else {
                                                vec![p_sz.clone()]
                                            };
                                        this.close_modal(window, cx);
                                        this.open_folder_size_modal(pane, Some(targets));
                                        cx.notify();
                                    }),
                                ))
                            })
                            .child(ctx_menu_item(
                                "ctx-props",
                                Some(IconName::Info),
                                t(locale, TextKey::CtxProperties),
                                Some(SharedString::from("Alt+Enter")),
                                false,
                                ui_fs,
                                pal,
                                cx.listener(move |this, _ev, window, cx| {
                                    this.close_modal(window, cx);
                                    this.open_properties(pane, p_props.clone(), cx);
                                    cx.notify();
                                }),
                            ))
                            .child(ctx_divider(pal))
                            .child(ctx_menu_item(
                                "ctx-multi-rename",
                                Some(IconName::SquarePen),
                                t(locale, TextKey::CtxMultiRename),
                                Some(primary_shortcut("M")),
                                false,
                                ui_fs,
                                pal,
                                cx.listener(move |this, _ev, window, cx| {
                                    this.close_modal(window, cx);
                                    this.open_multi_rename(pane, window, cx);
                                    cx.notify();
                                }),
                            ))
                            .child(ctx_menu_item(
                                "ctx-sel-same-ext",
                                Some(IconName::Check),
                                t(locale, TextKey::CtxSelectSameExt),
                                Some(SharedString::from("Alt++")),
                                false,
                                ui_fs,
                                pal,
                                cx.listener(move |this, _ev, window, cx| {
                                    this.select_same_extension(pane);
                                    this.close_modal(window, cx);
                                    cx.notify();
                                }),
                            ))
                            .child(ctx_divider(pal))
                            .child(if is_local_cur {
                                ctx_menu_item(
                                    "ctx-compress-zip",
                                    Some(IconName::FileArchive),
                                    t(locale, TextKey::CtxCompressZip),
                                    None,
                                    false,
                                    ui_fs,
                                    pal,
                                    cx.listener(move |this, _ev, window, cx| {
                                        let t = p_zip.clone();
                                        this.close_modal(window, cx);
                                        this.compress_selection_to_zip(pane, t);
                                        cx.notify();
                                    }),
                                )
                                .into_any_element()
                            } else {
                                ctx_menu_item_disabled(
                                    "ctx-compress-zip",
                                    Some(IconName::FileArchive),
                                    t(locale, TextKey::CtxCompressZip),
                                    None,
                                    ui_fs,
                                    pal,
                                )
                                .into_any_element()
                            })
                            .when(is_archive, |d| {
                                d.child(ctx_menu_item(
                                    "ctx-extract-here",
                                    Some(IconName::FolderOpen),
                                    t(locale, TextKey::CtxExtractHere),
                                    None,
                                    false,
                                    ui_fs,
                                    pal,
                                    cx.listener(move |this, _ev, window, cx| {
                                        let t = p_ext_here.clone();
                                        this.close_modal(window, cx);
                                        this.extract_archive_file(t, false);
                                        cx.notify();
                                    }),
                                ))
                                .child(ctx_menu_item(
                                    "ctx-extract-dir",
                                    Some(IconName::FolderOpen),
                                    SharedString::from(archive_dir_label),
                                    None,
                                    false,
                                    ui_fs,
                                    pal,
                                    cx.listener(move |this, _ev, window, cx| {
                                        let t = p_ext_dir.clone();
                                        this.close_modal(window, cx);
                                        this.extract_archive_file(t, true);
                                        cx.notify();
                                    }),
                                ))
                            })
                            .when(cfg!(windows), |d| {
                                d.child(ctx_divider(pal))
                                    .child(ctx_menu_item(
                                        "ctx-sendto-shell",
                                        Some(IconName::ArrowRight),
                                        t(locale, TextKey::CtxSendTo),
                                        Some(SharedString::from("▸")),
                                        false,
                                        ui_fs,
                                        pal,
                                        cx.listener(
                                            move |this, ev: &gpui::MouseDownEvent, _w, cx| {
                                                let t = p_send.clone();
                                                this.open_sendto_submenu(
                                                    pane,
                                                    Some(t),
                                                    ev.position,
                                                );
                                                cx.notify();
                                            },
                                        ),
                                    ))
                                    .child(ctx_menu_item(
                                        "ctx-more-shell",
                                        Some(IconName::Ellipsis),
                                        t(locale, TextKey::CtxMoreOptions),
                                        Some(SharedString::from("Shift+RClick")),
                                        false,
                                        ui_fs,
                                        pal,
                                        cx.listener(move |this, _ev, window, cx| {
                                            let t = p_more.clone();
                                            this.close_modal(window, cx);
                                            this.open_native_menu_for_selection(pane, Some(t));
                                            cx.notify();
                                        }),
                                    ))
                            })
                    }
                    ContextMenuKind::BlankArea => {
                        let is_local_dir =
                            self.model.pane(pane).current_path().as_local().is_some();
                        let cur_sort = self.model.pane(pane).sort_spec;
                        let sort_btn =
                            |id: &'static str,
                             label: &'static str,
                             field: SortField,
                             cx: &mut Context<Self>| {
                                let active = cur_sort.field == field;
                                let text = if active {
                                    let arrow = if cur_sort.direction == SortDirection::Asc {
                                        "↑"
                                    } else {
                                        "↓"
                                    };
                                    format!("{label}{arrow}")
                                } else {
                                    label.to_string()
                                };
                                div()
                                    .id(id)
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(4.0))
                                    .bg(if active {
                                        pal.bg_button_active
                                    } else {
                                        pal.bg_button
                                    })
                                    .hover(|s| s.bg(pal.bg_button_hover))
                                    .cursor_pointer()
                                    .text_size(px((ui_fs - 1.5).max(10.0)))
                                    .text_color(pal.text_primary)
                                    .child(SharedString::from(text))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _ev, _w, cx| {
                                            this.sort_by(pane, field);
                                            cx.stop_propagation();
                                            cx.notify();
                                        }),
                                    )
                            };
                        let sort_row = div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(4.0))
                            .px(px(8.0))
                            .py(px(4.0))
                            .child(
                                div()
                                    .text_size(px((ui_fs - 1.5).max(10.0)))
                                    .text_color(pal.text_muted)
                                    .child(t(locale, TextKey::CtxSortLabel)),
                            )
                            .child(sort_btn(
                                "ctx-s-name",
                                t(locale, TextKey::ColName),
                                SortField::Name,
                                cx,
                            ))
                            .child(sort_btn(
                                "ctx-s-ext",
                                t(locale, TextKey::ColExt),
                                SortField::Extension,
                                cx,
                            ))
                            .child(sort_btn(
                                "ctx-s-size",
                                t(locale, TextKey::ColSize),
                                SortField::Size,
                                cx,
                            ))
                            .child(sort_btn(
                                "ctx-s-mod",
                                t(locale, TextKey::ColModified),
                                SortField::Modified,
                                cx,
                            ));

                        menu_body
                            .when(is_local_dir, |d| {
                                d.child(ctx_menu_item(
                                    "ctx-sel-mask",
                                    Some(IconName::ListFilter),
                                    t(locale, TextKey::CtxSelectMask),
                                    Some(SharedString::from("Num+")),
                                    false,
                                    ui_fs,
                                    pal,
                                    cx.listener(move |this, _ev, window, cx| {
                                        this.open_mask_modal(pane, true, window, cx);
                                        cx.notify();
                                    }),
                                ))
                                .child(ctx_menu_item(
                                    "ctx-desel-mask",
                                    Some(IconName::ListFilter),
                                    t(locale, TextKey::CtxDeselectMask),
                                    Some(SharedString::from("Num-")),
                                    false,
                                    ui_fs,
                                    pal,
                                    cx.listener(move |this, _ev, window, cx| {
                                        this.open_mask_modal(pane, false, window, cx);
                                        cx.notify();
                                    }),
                                ))
                                .child(ctx_divider(pal))
                                .child(ctx_menu_item(
                                    "ctx-new-dir",
                                    Some(IconName::FolderPlus),
                                    t(locale, TextKey::CtxNewFolder),
                                    Some(SharedString::from("F7")),
                                    false,
                                    ui_fs,
                                    pal,
                                    cx.listener(move |this, _ev, window, cx| {
                                        this.open_new_item_modal(pane, true, window, cx);
                                        cx.notify();
                                    }),
                                ))
                                .child(ctx_menu_item(
                                    "ctx-new-file",
                                    Some(IconName::FilePlus),
                                    t(locale, TextKey::CtxNewFile),
                                    Some(SharedString::from("Shift+F4")),
                                    false,
                                    ui_fs,
                                    pal,
                                    cx.listener(move |this, _ev, window, cx| {
                                        this.open_new_item_modal(pane, false, window, cx);
                                        cx.notify();
                                    }),
                                ))
                                .child(ctx_menu_item(
                                    "ctx-blank-paste",
                                    Some(IconName::ClipboardPaste),
                                    t(locale, TextKey::CtxClipPaste),
                                    Some(primary_shortcut("V")),
                                    false,
                                    ui_fs,
                                    pal,
                                    cx.listener(move |this, _ev, window, cx| {
                                        this.model.set_active(pane);
                                        this.paste_clipboard();
                                        this.close_modal(window, cx);
                                        cx.notify();
                                    }),
                                ))
                                .child(ctx_divider(pal))
                            })
                            .child(ctx_menu_item(
                                "ctx-refresh",
                                Some(IconName::RefreshCw),
                                t(locale, TextKey::CtxRefresh),
                                Some(primary_shortcut("R")),
                                false,
                                ui_fs,
                                pal,
                                cx.listener(move |this, _ev, window, cx| {
                                    this.reload_pane(pane);
                                    this.close_modal(window, cx);
                                    cx.notify();
                                }),
                            ))
                            .child(sort_row)
                            .child(ctx_menu_item(
                                "ctx-hidden",
                                Some(IconName::Eye),
                                t(locale, TextKey::CtxShowHidden),
                                Some(primary_shortcut("H")),
                                self.config.show_hidden,
                                ui_fs,
                                pal,
                                cx.listener(|this, _ev, window, cx| {
                                    let v = !this.config.show_hidden;
                                    this.config.show_hidden = v;
                                    for ps in this.model.panes.values_mut() {
                                        ps.show_hidden = v;
                                    }
                                    this.reload_visible_panes();
                                    this.persist_state();
                                    this.close_modal(window, cx);
                                    cx.notify();
                                }),
                            ))
                            .when(is_local_dir, |d| {
                                d.child(ctx_divider(pal))
                                    .child(ctx_menu_item(
                                        "ctx-copy-dir",
                                        Some(IconName::Clipboard),
                                        t(locale, TextKey::CtxCopyCurrentPath),
                                        None,
                                        false,
                                        ui_fs,
                                        pal,
                                        cx.listener(move |this, _ev, window, cx| {
                                            if let Some(p) =
                                                this.model.pane(pane).current_path().as_local()
                                            {
                                                cx.write_to_clipboard(ClipboardItem::new_string(
                                                    p.to_string_lossy().into_owned(),
                                                ));
                                                this.status_note =
                                                    t(locale, TextKey::StatusPathCopied).into();
                                            }
                                            this.close_modal(window, cx);
                                            cx.notify();
                                        }),
                                    ))
                                    .child(ctx_menu_item(
                                        "ctx-blank-term",
                                        Some(IconName::SquareTerminal),
                                        t(locale, TextKey::BtnOpenTerminal),
                                        None,
                                        false,
                                        ui_fs,
                                        pal,
                                        cx.listener(move |this, _ev, window, cx| {
                                            if let Some(p) =
                                                this.model.pane(pane).current_path().as_local()
                                            {
                                                if let Err(e) = open_terminal_at(
                                                    p,
                                                    this.config.custom_terminal.as_deref(),
                                                ) {
                                                    let msg = e.to_string();
                                                    this.status_note = msg.clone();
                                                    this.show_toast(msg, true);
                                                }
                                            }
                                            this.close_modal(window, cx);
                                            cx.notify();
                                        }),
                                    ))
                                    .child(ctx_menu_item(
                                        "ctx-blank-reveal",
                                        Some(IconName::ExternalLink),
                                        t(locale, reveal_key),
                                        None,
                                        false,
                                        ui_fs,
                                        pal,
                                        cx.listener(move |this, _ev, window, cx| {
                                            if let Some(p) =
                                                this.model.pane(pane).current_path().as_local()
                                            {
                                                if let Err(e) = reveal_in_system_explorer(p) {
                                                    let msg = e.to_string();
                                                    this.status_note = msg.clone();
                                                    this.show_toast(msg, true);
                                                }
                                            }
                                            this.close_modal(window, cx);
                                            cx.notify();
                                        }),
                                    ))
                                    .when(cfg!(windows), |d2| {
                                        d2.child(ctx_menu_item(
                                            "ctx-blank-more-shell",
                                            Some(IconName::Ellipsis),
                                            t(locale, TextKey::CtxMoreOptions),
                                            Some(SharedString::from("Shift+RClick")),
                                            false,
                                            ui_fs,
                                            pal,
                                            cx.listener(move |this, _ev, window, cx| {
                                                this.close_modal(window, cx);
                                                this.open_native_menu_for_bg(pane, false);
                                                cx.notify();
                                            }),
                                        ))
                                    })
                                    .child(ctx_menu_item(
                                        "ctx-blank-hotlist",
                                        Some(IconName::Star),
                                        t(locale, TextKey::CtxAddToHotlist),
                                        None,
                                        false,
                                        ui_fs,
                                        pal,
                                        cx.listener(move |this, _ev, window, cx| {
                                            if let Some(p) =
                                                this.model.pane(pane).current_path().as_local()
                                            {
                                                let title = this
                                                    .model
                                                    .pane(pane)
                                                    .current_path()
                                                    .display_name();
                                                this.hotlist.add(title, p.to_path_buf());
                                                this.status_note =
                                                    t(locale, TextKey::StatusHotlistAdded).into();
                                                this.persist_state();
                                            }
                                            this.close_modal(window, cx);
                                            cx.notify();
                                        }),
                                    ))
                            })
                    }
                    ContextMenuKind::ColumnHeader => menu_body
                        .child(
                            div()
                                .px(px(8.0))
                                .py(px(4.0))
                                .text_size(px((ui_fs - 1.5).max(10.0)))
                                .text_color(pal.text_muted)
                                .child(SharedString::from(format!(
                                    "{} · #{}",
                                    t(locale, TextKey::CtxColumnsTitle),
                                    pane.display_number()
                                ))),
                        )
                        .children(ColumnKind::ALL.into_iter().map(|col| {
                            let checked = self.config.columns(pane).is_column_visible(col);
                            let id = match col {
                                ColumnKind::Extension => "ctx-col-ext",
                                ColumnKind::Size => "ctx-col-size",
                                ColumnKind::Modified => "ctx-col-mod",
                                ColumnKind::Created => "ctx-col-crt",
                                ColumnKind::Accessed => "ctx-col-acc",
                                ColumnKind::Type => "ctx-col-type",
                                ColumnKind::Attributes => "ctx-col-attr",
                                ColumnKind::ParentPath => "ctx-col-parent",
                            };
                            ctx_menu_item(
                                id,
                                None,
                                column_title(locale, col),
                                None,
                                checked,
                                ui_fs,
                                pal,
                                cx.listener(move |this, _ev, _w, cx| {
                                    this.config.columns_mut(pane).toggle_column(col);
                                    this.persist_state();
                                    cx.notify();
                                }),
                            )
                        }))
                        .child(ctx_divider(pal))
                        .child(ctx_menu_item(
                            "ctx-col-reset",
                            Some(IconName::RotateCcw),
                            t(locale, TextKey::CtxResetColumnWidths),
                            None,
                            false,
                            ui_fs,
                            pal,
                            cx.listener(move |this, _ev, window, cx| {
                                this.config.columns_mut(pane).reset_column_widths();
                                this.persist_state();
                                this.close_modal(window, cx);
                                cx.notify();
                            }),
                        )),
                };
                Some(
                    div()
                        .absolute()
                        .inset_0()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _ev, window, cx| {
                                cx.stop_propagation();
                                this.close_modal(window, cx);
                                cx.notify();
                            }),
                        )
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(|this, _ev, window, cx| {
                                cx.stop_propagation();
                                this.close_modal(window, cx);
                                cx.notify();
                            }),
                        )
                        .child(menu_card.child(menu_body)),
                )
            }
            ActiveModal::RightDragMenu {
                sources,
                target_dir,
            } => {
                let s1 = sources.clone();
                let d1 = target_dir.clone();
                let s2 = sources;
                let d2 = target_dir;
                Some(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(gpui::hsla(0.0, 0.0, 0.0, 0.35))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _ev, window, cx| {
                                this.close_modal(window, cx);
                                cx.notify();
                            }),
                        )
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(|this, _ev, window, cx| {
                                this.close_modal(window, cx);
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .w(px(220.0))
                                .p(px(8.0))
                                .rounded(px(6.0))
                                .bg(pal.bg_panel)
                                .border_1()
                                .border_color(pal.border)
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_mouse_down(MouseButton::Right, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .child(menu_item(
                                    "rd-copy",
                                    t(locale, TextKey::BtnCopy),
                                    ui_fs,
                                    pal,
                                    cx.listener(move |this, _ev, window, cx| {
                                        this.start_transfer(
                                            TransferKind::Copy,
                                            s1.clone(),
                                            d1.clone(),
                                        );
                                        this.close_modal(window, cx);
                                        cx.notify();
                                    }),
                                ))
                                .child(menu_item(
                                    "rd-move",
                                    t(locale, TextKey::BtnMove),
                                    ui_fs,
                                    pal,
                                    cx.listener(move |this, _ev, window, cx| {
                                        this.start_transfer(
                                            TransferKind::Move,
                                            s2.clone(),
                                            d2.clone(),
                                        );
                                        this.close_modal(window, cx);
                                        cx.notify();
                                    }),
                                ))
                                .child(menu_item(
                                    "rd-cancel",
                                    t(locale, TextKey::Cancel),
                                    ui_fs,
                                    pal,
                                    cx.listener(|this, _ev, window, cx| {
                                        this.close_modal(window, cx);
                                        cx.notify();
                                    }),
                                )),
                        ),
                )
            }
            ActiveModal::Hotlist => {
                let card_w = clamped_card_w(window, 460.0);
                let (card_x, card_y) = modal_card_origin(window, card_w, 340.0, self.modal_pos);
                let drag_bar = self.modal_drag_bar(
                    "hl-dragbar",
                    div()
                        .text_size(px(ui_fs + 2.0))
                        .text_color(pal.text_primary)
                        .child(t(locale, TextKey::BtnHotlist)),
                    card_w,
                    card_x,
                    card_y,
                    false,
                    true,
                    pal,
                    cx,
                );
                let hl_empty = self.hotlist.items.is_empty();
                Some(
                    div()
                        .absolute()
                        .inset_0()
                        .bg(gpui::hsla(0.0, 0.0, 0.0, 0.35))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _ev, window, cx| {
                                this.close_modal(window, cx);
                                cx.notify();
                            }),
                        )
                        .on_mouse_down(MouseButton::Right, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .child(
                            div()
                                .absolute()
                                .left(px(card_x))
                                .top(px(card_y))
                                .w(px(card_w))
                                .rounded(px(8.0))
                                .bg(pal.bg_panel)
                                .border_1()
                                .border_color(pal.border)
                                .shadow_lg()
                                .overflow_hidden()
                                .flex()
                                .flex_col()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_mouse_down(MouseButton::Right, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .child(drag_bar)
                                .child(
                                    div()
                                        .id("hl-list-scroll")
                                        .max_h(px((f32::from(window.viewport_size().height)
                                            - 220.0)
                                            .max(120.0)))
                                        .overflow_y_scroll()
                                        .p(px(14.0))
                                        .flex()
                                        .flex_col()
                                        .gap(px(6.0))
                                        .when(hl_empty, |d| {
                                            d.child(
                                                div()
                                                    .py(px(16.0))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .text_size(px(ui_fs))
                                                    .text_color(pal.text_muted)
                                                    .child(if locale == Locale::ZhCn {
                                                        "暂无收藏目录"
                                                    } else {
                                                        "No favorites yet"
                                                    }),
                                            )
                                        })
                                        .children(self.hotlist.items.iter().enumerate().map(
                                            |(i, item)| {
                                                let p = item.path.clone();
                                                div()
                                                    .flex()
                                                    .flex_row()
                                                    .items_center()
                                                    .gap(px(4.0))
                                                    .child(
                                                        div()
                                                            .id(SharedString::from(format!(
                                                                "hl-{i}"
                                                            )))
                                                            .flex_1()
                                                            .min_w(px(0.0))
                                                            .px(px(8.0))
                                                            .py(px(4.0))
                                                            .rounded(px(4.0))
                                                            .hover(|s| s.bg(pal.bg_row_hover))
                                                            .cursor_pointer()
                                                            .text_size(px(ui_fs))
                                                            .text_color(pal.text_primary)
                                                            .overflow_hidden()
                                                            .whitespace_nowrap()
                                                            .text_ellipsis()
                                                            .child(SharedString::from(format!(
                                                                "{}  —  {}",
                                                                item.title,
                                                                p.display()
                                                            )))
                                                            .on_mouse_down(
                                                                MouseButton::Left,
                                                                cx.listener(
                                                                    move |this, _ev, window, cx| {
                                                                        this.navigate_pane(
                                                                            this.model.active,
                                                                            VfsPath::Local(
                                                                                p.clone(),
                                                                            ),
                                                                        );
                                                                        this.close_modal(
                                                                            window, cx,
                                                                        );
                                                                        cx.notify();
                                                                    },
                                                                ),
                                                            ),
                                                    )
                                                    .child(
                                                        div()
                                                            .id(SharedString::from(format!(
                                                                "hl-del-{i}"
                                                            )))
                                                            .flex_shrink_0()
                                                            .p(px(4.0))
                                                            .rounded(px(4.0))
                                                            .hover(|s| s.bg(pal.bg_row_hover))
                                                            .cursor_pointer()
                                                            .child(
                                                                Icon::new(IconName::Trash)
                                                                    .size(px((ui_fs).max(12.0)))
                                                                    .text_color(pal.text_muted),
                                                            )
                                                            .on_mouse_down(
                                                                MouseButton::Left,
                                                                cx.listener(
                                                                    move |this, _ev, _w, cx| {
                                                                        this.hotlist.remove(i);
                                                                        this.persist_state();
                                                                        cx.notify();
                                                                    },
                                                                ),
                                                            ),
                                                    )
                                            },
                                        )),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap(px(4.0))
                                        .px(px(14.0))
                                        .py(px(10.0))
                                        .border_t_1()
                                        .border_color(pal.border)
                                        .bg(pal.bg_header)
                                        .child(menu_item(
                                            "hl-add",
                                            t(locale, TextKey::HotlistAddCurrent),
                                            ui_fs,
                                            pal,
                                            cx.listener(move |this, _ev, _w, cx| {
                                                if let Some(p) = this
                                                    .model
                                                    .active_pane()
                                                    .current_path()
                                                    .as_local()
                                                {
                                                    let title = this
                                                        .model
                                                        .active_pane()
                                                        .current_path()
                                                        .display_name();
                                                    this.hotlist.add(title, p.to_path_buf());
                                                    this.status_note =
                                                        t(locale, TextKey::StatusHotlistAdded)
                                                            .into();
                                                    this.persist_state();
                                                }
                                                cx.notify();
                                            }),
                                        ))
                                        .child(menu_item(
                                            "hl-close",
                                            t(locale, TextKey::Cancel),
                                            ui_fs,
                                            pal,
                                            cx.listener(|this, _ev, window, cx| {
                                                this.close_modal(window, cx);
                                                cx.notify();
                                            }),
                                        )),
                                ),
                        ),
                )
            }
            ActiveModal::Search {
                hits,
                searching,
                scanned,
                matched,
                case_sensitive,
                use_regex,
                include_subdirs,
                engine,
                error,
            } => {
                let root_in = self.search_root_input.clone();
                let name_in = self.search_name_input.clone();
                let content_in = self.search_content_input.clone();
                let cur_dir_str = self
                    .model
                    .active_pane()
                    .current_path()
                    .as_local()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                #[cfg(windows)]
                let (scope2_label, scope2_str) = (
                    t(locale, TextKey::SearchScopeDrive),
                    self.model
                        .active_pane()
                        .current_path()
                        .as_local()
                        .and_then(|p| p.ancestors().last())
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_else(|| cur_dir_str.clone()),
                );
                #[cfg(not(windows))]
                let (scope2_label, scope2_str) = (
                    t(locale, TextKey::SearchScopeHome),
                    std::env::var("HOME").unwrap_or_else(|_| cur_dir_str.clone()),
                );

                let engine_badge = match engine {
                    Some(QuickJumpEngine::Everything) => t(locale, TextKey::SearchUsingEverything),
                    Some(QuickJumpEngine::Spotlight) => t(locale, TextKey::SearchUsingSpotlight),
                    Some(QuickJumpEngine::Plocate) => t(locale, TextKey::SearchUsingPlocate),
                    Some(QuickJumpEngine::Builtin) => t(locale, TextKey::SearchUsingBuiltin),
                    None => "",
                };

                let hit_count = hits.len();
                let srch_scroll = self.search_scroll.clone();
                let entity = cx.entity().clone();
                let hit_list = uniform_list("srch-hits", hit_count, move |range, _window, _cx| {
                    range
                        .map(|i| {
                            let hit = &hits[i];
                            let p = hit.entry.path.clone();
                            let p_open = hit.entry.path.clone();
                            let name = hit.entry.name.clone();
                            let is_dir = hit.entry.is_dir();
                            let ic = entry_icon_name(&hit.entry);
                            let ic_color = if is_dir {
                                pal.folder_icon
                            } else {
                                pal.file_icon
                            };
                            let ent = entity.clone();
                            let subtitle = if let Some(ln) = hit.matched_line {
                                let prev = hit.matched_preview.as_deref().unwrap_or("");
                                format!("{}  |  L{ln}: {prev}", p.display())
                            } else {
                                p.display().to_string()
                            };
                            div()
                                .id(SharedString::from(format!("srch-h-{i}")))
                                .flex()
                                .flex_col()
                                .w_full()
                                .h(px(40.0))
                                .pl(px(8.0))
                                .pr(px(14.0))
                                .py(px(3.0))
                                .overflow_hidden()
                                .bg(if i % 2 == 1 {
                                    pal.bg_row_alt
                                } else {
                                    pal.bg_panel
                                })
                                .hover(|s| s.bg(pal.bg_row_hover))
                                .cursor_pointer()
                                .on_mouse_down(MouseButton::Left, move |ev, window, cx| {
                                    let p_c = p.clone();
                                    let po = p_open.clone();
                                    let nm = name.clone();
                                    ent.update(cx, |this, cx| {
                                        if ev.click_count >= 2 {
                                            if is_dir {
                                                this.navigate_pane(
                                                    this.model.active,
                                                    VfsPath::Local(po),
                                                );
                                            } else if let Err(e) = open_default(&po) {
                                                let msg = e.to_string();
                                                this.status_note = msg.clone();
                                                this.show_toast(msg, true);
                                            }
                                            this.close_modal(window, cx);
                                        } else if this
                                            .model
                                            .active_pane()
                                            .tabs
                                            .active_tab()
                                            .lock_mode
                                            != TabLockMode::Locked
                                        {
                                            if let Some(parent) = p_c.parent() {
                                                this.model.active_pane_mut().pending_cursor_name =
                                                    Some(nm);
                                                this.navigate_pane(
                                                    this.model.active,
                                                    VfsPath::Local(parent.to_path_buf()),
                                                );
                                            }
                                        }
                                        cx.notify();
                                    });
                                })
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .min_w(px(0.0))
                                        .gap(px(6.0))
                                        .text_size(px(list_fs - 0.5))
                                        .text_color(pal.text_primary)
                                        .child(
                                            Icon::new(ic)
                                                .flex_shrink_0()
                                                .size(px(14.0))
                                                .text_color(ic_color),
                                        )
                                        .child(
                                            div()
                                                .min_w(px(0.0))
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_ellipsis()
                                                .child(SharedString::from(hit.entry.name.clone())),
                                        ),
                                )
                                .child(
                                    div()
                                        .min_w(px(0.0))
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_size(px((ui_fs - 1.5).max(10.0)))
                                        .text_color(pal.text_muted)
                                        .child(SharedString::from(subtitle)),
                                )
                                .into_any_element()
                        })
                        .collect()
                })
                .track_scroll(&srch_scroll)
                .flex_1()
                .w_full()
                .h_full();

                let vp_srch = window.viewport_size();
                let card_w = clamped_card_w(window, 720.0);
                let card_h = (f32::from(vp_srch.height) - 32.0).max(320.0).min(580.0);
                let (card_x, card_y) = modal_card_origin(window, card_w, card_h, self.modal_pos);
                let drag_bar = self.modal_drag_bar(
                    "srch-dragbar",
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            div()
                                .text_size(px(ui_fs + 2.0))
                                .text_color(pal.text_primary)
                                .child(t(locale, TextKey::SearchTitle)),
                        )
                        .child(
                            div()
                                .text_size(px(ui_fs - 1.0))
                                .text_color(pal.text_muted)
                                .child(SharedString::from(format!(
                                    "{engine_badge}  |  {matched} / {scanned}{}",
                                    if searching { " ..." } else { "" }
                                ))),
                        ),
                    card_w,
                    card_x,
                    card_y,
                    false,
                    true,
                    pal,
                    cx,
                );

                Some(
                    div()
                        .absolute()
                        .inset_0()
                        .bg(gpui::hsla(0.0, 0.0, 0.0, 0.45))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _ev, window, cx| {
                                this.stop_search();
                                this.close_modal(window, cx);
                                cx.notify();
                            }),
                        )
                        .on_mouse_down(MouseButton::Right, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .child(
                            div()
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
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_mouse_down(MouseButton::Right, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .child(drag_bar)
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .flex_1()
                                        .min_h(px(0.0))
                                        .p(px(14.0))
                                        .gap(px(8.0))
                                        .child(
                                            div()
                                                .text_size(px(ui_fs - 1.0))
                                                .text_color(pal.text_secondary)
                                                .child(t(locale, TextKey::SearchHint)),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .gap(px(6.0))
                                                .child(
                                                    div()
                                                        .w(px(88.0))
                                                        .text_size(px(ui_fs))
                                                        .text_color(pal.text_secondary)
                                                        .child(t(
                                                            locale,
                                                            TextKey::SearchScopeLabel,
                                                        )),
                                                )
                                                .child(div().flex_1().child(Input::new(&root_in)))
                                                .child(if cur_dir_str.is_empty() {
                                                    pill_btn_disabled(
                                                        "srch-cur".into(),
                                                        t(locale, TextKey::SearchScopeCurrent),
                                                        ui_fs - 0.5,
                                                        pal,
                                                    )
                                                    .into_any_element()
                                                } else {
                                                    let cur_dir_c = cur_dir_str.clone();
                                                    pill_btn(
                                                        "srch-cur".into(),
                                                        t(locale, TextKey::SearchScopeCurrent),
                                                        false,
                                                        ui_fs - 0.5,
                                                        pal,
                                                        cx.listener(
                                                            move |this, _ev, window, cx| {
                                                                if !cur_dir_c.is_empty() {
                                                                    let s = cur_dir_c.clone();
                                                                    this.search_root_input.update(
                                                                        cx,
                                                                        |st, cx| {
                                                                            st.set_value(
                                                                                s, window, cx,
                                                                            )
                                                                        },
                                                                    );
                                                                }
                                                                cx.notify();
                                                            },
                                                        ),
                                                    )
                                                    .into_any_element()
                                                })
                                                .child(if scope2_str.is_empty() {
                                                    pill_btn_disabled(
                                                        "srch-drv".into(),
                                                        scope2_label,
                                                        ui_fs - 0.5,
                                                        pal,
                                                    )
                                                    .into_any_element()
                                                } else {
                                                    let scope2_c = scope2_str.clone();
                                                    pill_btn(
                                                        "srch-drv".into(),
                                                        scope2_label,
                                                        false,
                                                        ui_fs - 0.5,
                                                        pal,
                                                        cx.listener(
                                                            move |this, _ev, window, cx| {
                                                                if !scope2_c.is_empty() {
                                                                    let s = scope2_c.clone();
                                                                    this.search_root_input.update(
                                                                        cx,
                                                                        |st, cx| {
                                                                            st.set_value(
                                                                                s, window, cx,
                                                                            )
                                                                        },
                                                                    );
                                                                }
                                                                cx.notify();
                                                            },
                                                        ),
                                                    )
                                                    .into_any_element()
                                                }),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .gap(px(6.0))
                                                .child(
                                                    div()
                                                        .w(px(88.0))
                                                        .text_size(px(ui_fs))
                                                        .text_color(pal.text_secondary)
                                                        .child(t(locale, TextKey::NameLabel)),
                                                )
                                                .child(
                                                    div().flex_1().child(
                                                        Input::new(&name_in).cleanable(true),
                                                    ),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .gap(px(6.0))
                                                .child(
                                                    div()
                                                        .w(px(88.0))
                                                        .text_size(px(ui_fs))
                                                        .text_color(pal.text_secondary)
                                                        .child(t(locale, TextKey::ContentLabel)),
                                                )
                                                .child(div().flex_1().child(
                                                    Input::new(&content_in).cleanable(true),
                                                )),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .gap(px(8.0))
                                                .child(pill_btn(
                                                    "srch-opt-cs".into(),
                                                    format!(
                                                        "{} {}",
                                                        if case_sensitive { "[x]" } else { "[ ]" },
                                                        t(locale, TextKey::SearchCaseSensitive)
                                                    ),
                                                    case_sensitive,
                                                    ui_fs - 0.5,
                                                    pal,
                                                    cx.listener(|this, _ev, _w, cx| {
                                                        if let ActiveModal::Search {
                                                            case_sensitive,
                                                            ..
                                                        } = &mut this.modal
                                                        {
                                                            *case_sensitive = !*case_sensitive;
                                                        }
                                                        cx.notify();
                                                    }),
                                                ))
                                                .child(pill_btn(
                                                    "srch-opt-rx".into(),
                                                    format!(
                                                        "{} {}",
                                                        if use_regex { "[x]" } else { "[ ]" },
                                                        t(locale, TextKey::SearchRegex)
                                                    ),
                                                    use_regex,
                                                    ui_fs - 0.5,
                                                    pal,
                                                    cx.listener(|this, _ev, _w, cx| {
                                                        if let ActiveModal::Search {
                                                            use_regex,
                                                            ..
                                                        } = &mut this.modal
                                                        {
                                                            *use_regex = !*use_regex;
                                                        }
                                                        cx.notify();
                                                    }),
                                                ))
                                                .child(pill_btn(
                                                    "srch-opt-sub".into(),
                                                    format!(
                                                        "{} {}",
                                                        if include_subdirs { "[x]" } else { "[ ]" },
                                                        t(locale, TextKey::SearchIncludeSubdirs)
                                                    ),
                                                    include_subdirs,
                                                    ui_fs - 0.5,
                                                    pal,
                                                    cx.listener(|this, _ev, _w, cx| {
                                                        if let ActiveModal::Search {
                                                            include_subdirs,
                                                            ..
                                                        } = &mut this.modal
                                                        {
                                                            *include_subdirs = !*include_subdirs;
                                                        }
                                                        cx.notify();
                                                    }),
                                                )),
                                        )
                                        .when_some(error, |d, err| {
                                            d.child(
                                                div()
                                                    .px(px(8.0))
                                                    .py(px(3.0))
                                                    .rounded(px(4.0))
                                                    .bg(pal.danger_bg)
                                                    .text_size(px(ui_fs - 1.0))
                                                    .text_color(pal.badge_text)
                                                    .child(SharedString::from(err)),
                                            )
                                        })
                                        .child(
                                            div()
                                                .relative()
                                                .flex()
                                                .flex_col()
                                                .flex_1()
                                                .min_h(px(0.0))
                                                .w_full()
                                                .rounded(px(4.0))
                                                .border_1()
                                                .border_color(pal.border)
                                                .overflow_hidden()
                                                .when(hit_count == 0, |d| {
                                                    d.items_center().justify_center().child(
                                                        div()
                                                            .text_size(px(ui_fs))
                                                            .text_color(pal.text_muted)
                                                            .child(t(
                                                                locale,
                                                                TextKey::SearchEmptyHint,
                                                            )),
                                                    )
                                                })
                                                .when(hit_count > 0, |d| {
                                                    d.child(hit_list).child(
                                                        Scrollbar::vertical(&srch_scroll)
                                                            .id("srch-vscroll")
                                                            .mode(ScrollbarMode::Always),
                                                    )
                                                }),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .justify_between()
                                                .child(
                                                    div()
                                                        .flex()
                                                        .flex_row()
                                                        .gap(px(6.0))
                                                        .child(pill_btn(
                                                            "srch-run".into(),
                                                            t(locale, TextKey::SearchStart),
                                                            true,
                                                            ui_fs,
                                                            pal,
                                                            cx.listener(|this, _ev, _w, cx| {
                                                                this.start_search_from_inputs(cx);
                                                                cx.notify();
                                                            }),
                                                        ))
                                                        .when(searching, |d| {
                                                            d.child(pill_btn(
                                                                "srch-stop".into(),
                                                                t(locale, TextKey::SearchStop),
                                                                false,
                                                                ui_fs,
                                                                pal,
                                                                cx.listener(|this, _ev, _w, cx| {
                                                                    this.stop_search();
                                                                    cx.notify();
                                                                }),
                                                            ))
                                                        })
                                                        .child(if hit_count > 0 {
                                                            pill_btn(
                                                                "srch-feed".into(),
                                                                t(locale, TextKey::FeedToListbox),
                                                                false,
                                                                ui_fs,
                                                                pal,
                                                                cx.listener(
                                                                    |this, _ev, window, cx| {
                                                                        this.feed_search_to_panel(
                                                                            window, cx,
                                                                        );
                                                                        cx.notify();
                                                                    },
                                                                ),
                                                            )
                                                            .into_any_element()
                                                        } else {
                                                            pill_btn_disabled(
                                                                "srch-feed".into(),
                                                                t(locale, TextKey::FeedToListbox),
                                                                ui_fs,
                                                                pal,
                                                            )
                                                            .into_any_element()
                                                        }),
                                                )
                                                .child(pill_btn(
                                                    "srch-close".into(),
                                                    t(locale, TextKey::Cancel),
                                                    false,
                                                    ui_fs,
                                                    pal,
                                                    cx.listener(|this, _ev, window, cx| {
                                                        this.stop_search();
                                                        this.close_modal(window, cx);
                                                        cx.notify();
                                                    }),
                                                )),
                                        ),
                                ),
                        ),
                )
            }
            ActiveModal::QuickJump {
                scope,
                hits,
                selected_idx,
                searching,
                engine,
                action_menu_open,
                action_idx,
            } => {
                let qj_in = self.quick_jump_input.clone();
                let qj_scroll = self.quick_jump_scroll.clone();
                let query_text = self.quick_jump_input.read(cx).value().to_string();
                let query_empty = query_text.trim().is_empty();

                #[cfg(windows)]
                let scope_drive_label = t(locale, TextKey::QuickJumpScopeDrive);
                #[cfg(not(windows))]
                let scope_drive_label = t(locale, TextKey::QuickJumpScopeHome);

                let engine_badge = match engine {
                    Some(QuickJumpEngine::Everything) => {
                        t(locale, TextKey::QuickJumpEngineEverything)
                    }
                    Some(QuickJumpEngine::Spotlight) => {
                        t(locale, TextKey::QuickJumpEngineSpotlight)
                    }
                    Some(QuickJumpEngine::Plocate) => t(locale, TextKey::QuickJumpEnginePlocate),
                    Some(QuickJumpEngine::Builtin) | None => {
                        if cfg!(windows) {
                            t(locale, TextKey::QuickJumpEngineNoEverything)
                        } else {
                            t(locale, TextKey::QuickJumpEngineBuiltin)
                        }
                    }
                };
                let engine_is_indexed = matches!(
                    engine,
                    Some(
                        QuickJumpEngine::Everything
                            | QuickJumpEngine::Spotlight
                            | QuickJumpEngine::Plocate
                    )
                );

                // Build unified empty-state rows (hotlist favorites + recent searches)
                let hotlist_items: Vec<(String, std::path::PathBuf)> = self
                    .hotlist
                    .items
                    .iter()
                    .map(|it| (it.title.clone(), it.path.clone()))
                    .collect();
                let recent_items: Vec<String> = self.config.recent_searches.clone();
                let empty_total = hotlist_items.len() + recent_items.len();
                let hits_count_total = hits.len();
                let active_count = if query_empty {
                    empty_total
                } else {
                    hits_count_total
                };
                let safe_sel = if active_count == 0 {
                    0
                } else {
                    selected_idx.min(active_count - 1)
                };

                // Target path for the right-side action drawer (if applicable)
                let selected_target: Option<(String, std::path::PathBuf, bool)> = if query_empty {
                    hotlist_items
                        .get(safe_sel)
                        .map(|(title, path)| (title.clone(), path.clone(), true))
                } else {
                    hits.get(safe_sel)
                        .map(|h| (h.name.clone(), h.path.clone(), h.is_dir))
                };
                let show_drawer = action_menu_open && selected_target.is_some();

                let hits_for_key = hits.clone();
                let hotlist_for_key = hotlist_items.clone();
                let recent_for_key = recent_items.clone();
                let selected_target_for_key = selected_target.clone();

                let action_label = |act: QuickJumpAction| -> (&'static str, IconName) {
                    match act {
                        QuickJumpAction::Open => {
                            (t(locale, TextKey::QuickJumpActOpen), IconName::ExternalLink)
                        }
                        QuickJumpAction::Locate => (
                            t(locale, TextKey::QuickJumpActLocate),
                            IconName::LocateFixed,
                        ),
                        QuickJumpAction::NewTab => {
                            (t(locale, TextKey::QuickJumpActNewTab), IconName::Plus)
                        }
                        QuickJumpAction::OppositePane => (
                            t(locale, TextKey::QuickJumpActOpposite),
                            IconName::PanelRight,
                        ),
                        QuickJumpAction::CopyPath => (
                            t(locale, TextKey::QuickJumpActCopyPath),
                            IconName::Clipboard,
                        ),
                        QuickJumpAction::OpenTerminal => (
                            t(locale, TextKey::QuickJumpActTerminal),
                            IconName::SquareTerminal,
                        ),
                        QuickJumpAction::RevealInSystem => {
                            (t(locale, TextKey::QuickJumpActReveal), IconName::FolderOpen)
                        }
                    }
                };

                let mut empty_rows: Vec<QuickJumpEmptyRow> = Vec::new();
                let mut empty_sel_to_row: Vec<usize> = Vec::with_capacity(empty_total);
                if !hotlist_items.is_empty() {
                    empty_rows.push(QuickJumpEmptyRow::Header(t(
                        locale,
                        TextKey::QuickJumpSectionHotlist,
                    )));
                    for (i, (title, p)) in hotlist_items.iter().enumerate() {
                        empty_sel_to_row.push(empty_rows.len());
                        empty_rows.push(QuickJumpEmptyRow::Hotlist {
                            sel_idx: i,
                            title: title.clone(),
                            path: p.clone(),
                        });
                    }
                }
                if !recent_items.is_empty() {
                    empty_rows.push(QuickJumpEmptyRow::Header(t(
                        locale,
                        TextKey::QuickJumpSectionRecent,
                    )));
                    for (j, rq) in recent_items.iter().enumerate() {
                        empty_sel_to_row.push(empty_rows.len());
                        empty_rows.push(QuickJumpEmptyRow::Recent {
                            sel_idx: hotlist_items.len() + j,
                            query: rq.clone(),
                        });
                    }
                }
                let left_body = if query_empty {
                    if active_count == 0 {
                        div()
                            .id("qj-empty-scroll")
                            .flex()
                            .flex_col()
                            .flex_1()
                            .h_full()
                            .items_center()
                            .justify_center()
                            .text_size(px(ui_fs))
                            .text_color(pal.text_muted)
                            .child(t(locale, TextKey::QuickJumpPlaceholder))
                            .into_any_element()
                    } else {
                        let empty_row_count = empty_rows.len();
                        let ent_empty = cx.entity().clone();
                        let empty_list =
                            uniform_list("qj-empty", empty_row_count, move |range, _w, _cx| {
                                range
                                    .map(|row_i| match &empty_rows[row_i] {
                                        QuickJumpEmptyRow::Header(label) => div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .w_full()
                                            .h(px(32.0))
                                            .px(px(14.0))
                                            .text_size(px((ui_fs - 1.5).max(10.0)))
                                            .text_color(pal.text_muted)
                                            .child(*label)
                                            .into_any_element(),
                                        QuickJumpEmptyRow::Hotlist {
                                            sel_idx,
                                            title,
                                            path,
                                        } => {
                                            let i = *sel_idx;
                                            let is_sel = i == safe_sel && active_count > 0;
                                            let p_open = path.clone();
                                            let p_loc = path.clone();
                                            let p_sub = path.display().to_string();
                                            let ent_l = ent_empty.clone();
                                            let ent_r = ent_empty.clone();
                                            let ent_loc = ent_empty.clone();
                                            div()
                                                .id(SharedString::from(format!("qj-hl-{i}")))
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .w_full()
                                                .h(px(32.0))
                                                .gap(px(8.0))
                                                .pl(px(14.0))
                                                .pr(px(16.0))
                                                .rounded(px(5.0))
                                                .bg(if is_sel {
                                                    pal.bg_row_selected
                                                } else {
                                                    gpui::rgba(0x00000000).into()
                                                })
                                                .hover(move |s| {
                                                    s.bg(if is_sel {
                                                        pal.bg_row_selected_hover
                                                    } else {
                                                        pal.bg_row_hover
                                                    })
                                                })
                                                .cursor_pointer()
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    move |_ev, window, cx| {
                                                        let p = p_open.clone();
                                                        ent_l.update(cx, |this, cx| {
                                                            this.execute_quick_jump_action(
                                                                p,
                                                                true,
                                                                QuickJumpAction::Open,
                                                                window,
                                                                cx,
                                                            );
                                                            cx.notify();
                                                        });
                                                    },
                                                )
                                                .on_mouse_down(
                                                    MouseButton::Right,
                                                    move |_ev, _w, cx| {
                                                        ent_r.update(cx, |this, cx| {
                                                            if let ActiveModal::QuickJump {
                                                                selected_idx,
                                                                action_menu_open,
                                                                action_idx,
                                                                ..
                                                            } = &mut this.modal
                                                            {
                                                                *selected_idx = i;
                                                                *action_menu_open = true;
                                                                *action_idx = 0;
                                                            }
                                                            cx.notify();
                                                        });
                                                        cx.stop_propagation();
                                                    },
                                                )
                                                .child(
                                                    Icon::new(IconName::Star)
                                                        .flex_shrink_0()
                                                        .size(px(14.0))
                                                        .text_color(if is_sel {
                                                            pal.folder_icon_on_selected
                                                        } else {
                                                            pal.warning
                                                        }),
                                                )
                                                .child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .text_size(px(list_fs - 0.5))
                                                        .text_color(if is_sel {
                                                            pal.text_on_selected
                                                        } else {
                                                            pal.text_primary
                                                        })
                                                        .child(SharedString::from(title.clone())),
                                                )
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w(px(0.0))
                                                        .text_size(px((ui_fs - 1.5).max(10.0)))
                                                        .text_color(if is_sel {
                                                            pal.text_on_selected_muted
                                                        } else {
                                                            pal.text_muted
                                                        })
                                                        .overflow_hidden()
                                                        .whitespace_nowrap()
                                                        .text_ellipsis()
                                                        .child(SharedString::from(p_sub)),
                                                )
                                                .child(
                                                    div()
                                                        .id(SharedString::from(format!(
                                                            "qj-hl-loc-{i}"
                                                        )))
                                                        .flex_shrink_0()
                                                        .p(px(2.0))
                                                        .rounded(px(3.0))
                                                        .hover(|s| s.bg(pal.bg_button_hover))
                                                        .on_mouse_down(
                                                            MouseButton::Left,
                                                            move |_ev, window, cx| {
                                                                cx.stop_propagation();
                                                                let p = p_loc.clone();
                                                                ent_loc.update(cx, |this, cx| {
                                                                    this.execute_quick_jump_action(
                                                                        p,
                                                                        true,
                                                                        QuickJumpAction::Locate,
                                                                        window,
                                                                        cx,
                                                                    );
                                                                    cx.notify();
                                                                });
                                                            },
                                                        )
                                                        .child(
                                                            Icon::new(IconName::LocateFixed)
                                                                .size(px(13.0))
                                                                .text_color(if is_sel {
                                                                    pal.text_on_selected
                                                                } else {
                                                                    pal.text_muted
                                                                }),
                                                        ),
                                                )
                                                .into_any_element()
                                        }
                                        QuickJumpEmptyRow::Recent { sel_idx, query } => {
                                            let is_sel = *sel_idx == safe_sel && active_count > 0;
                                            let j = sel_idx.saturating_sub(hotlist_items.len());
                                            let rq_c = query.clone();
                                            let ent_l = ent_empty.clone();
                                            div()
                                                .id(SharedString::from(format!("qj-rec-{j}")))
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .w_full()
                                                .h(px(32.0))
                                                .gap(px(8.0))
                                                .pl(px(14.0))
                                                .pr(px(16.0))
                                                .rounded(px(5.0))
                                                .bg(if is_sel {
                                                    pal.bg_row_selected
                                                } else {
                                                    gpui::rgba(0x00000000).into()
                                                })
                                                .hover(move |s| {
                                                    s.bg(if is_sel {
                                                        pal.bg_row_selected_hover
                                                    } else {
                                                        pal.bg_row_hover
                                                    })
                                                })
                                                .cursor_pointer()
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    move |_ev, window, cx| {
                                                        let q = rq_c.clone();
                                                        ent_l.update(cx, |this, cx| {
                                                            this.quick_jump_input.update(
                                                                cx,
                                                                |s, cx| {
                                                                    s.set_value(q, window, cx);
                                                                    s.focus(window, cx);
                                                                },
                                                            );
                                                            cx.notify();
                                                        });
                                                    },
                                                )
                                                .child(
                                                    Icon::new(IconName::Clock)
                                                        .flex_shrink_0()
                                                        .size(px(13.0))
                                                        .text_color(if is_sel {
                                                            pal.text_on_selected_muted
                                                        } else {
                                                            pal.text_muted
                                                        }),
                                                )
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w(px(0.0))
                                                        .overflow_hidden()
                                                        .whitespace_nowrap()
                                                        .text_ellipsis()
                                                        .text_size(px(list_fs - 0.5))
                                                        .text_color(if is_sel {
                                                            pal.text_on_selected
                                                        } else {
                                                            pal.text_primary
                                                        })
                                                        .child(SharedString::from(query.clone())),
                                                )
                                                .into_any_element()
                                        }
                                    })
                                    .collect()
                            })
                            .track_scroll(&qj_scroll)
                            .flex_1()
                            .w_full()
                            .h_full();
                        div()
                            .id("qj-empty-scroll")
                            .relative()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .h_full()
                            .min_w(px(0.0))
                            .min_h(px(0.0))
                            .overflow_hidden()
                            .child(empty_list)
                            .child(
                                Scrollbar::vertical(&qj_scroll)
                                    .id("qj-empty-vscroll")
                                    .mode(ScrollbarMode::Always),
                            )
                            .into_any_element()
                    }
                } else if hits.is_empty() {
                    div()
                        .flex()
                        .flex_1()
                        .h_full()
                        .items_center()
                        .justify_center()
                        .text_size(px(ui_fs))
                        .text_color(pal.text_muted)
                        .child(if searching {
                            t(locale, TextKey::QuickJumpSearching)
                        } else {
                            t(locale, TextKey::QuickJumpNoHits)
                        })
                        .into_any_element()
                } else {
                    let hit_count = hits.len();
                    let entity = cx.entity().clone();
                    let list = uniform_list("qj-hits", hit_count, move |range, _w, _cx| {
                        range
                            .map(|i| {
                                let hit = &hits[i];
                                let is_sel = i == safe_sel;
                                let p_open = hit.path.clone();
                                let p_loc = hit.path.clone();
                                let is_dir = hit.is_dir;
                                let icon_name = if is_dir {
                                    IconName::Folder
                                } else {
                                    IconName::File
                                };
                                let icon_color = if is_dir {
                                    pal.folder_icon
                                } else {
                                    pal.file_icon
                                };
                                let ent_l = entity.clone();
                                let ent_r = entity.clone();
                                let ent_loc = entity.clone();
                                div()
                                    .id(SharedString::from(format!("qj-h-{i}")))
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .w_full()
                                    .h(px(44.0))
                                    .pl(px(10.0))
                                    .pr(px(16.0))
                                    .gap(px(8.0))
                                    .bg(if is_sel {
                                        pal.bg_row_selected
                                    } else if i % 2 == 1 {
                                        pal.bg_row_alt
                                    } else {
                                        pal.bg_panel
                                    })
                                    .hover(move |s| {
                                        s.bg(if is_sel {
                                            pal.bg_row_selected_hover
                                        } else {
                                            pal.bg_row_hover
                                        })
                                    })
                                    .cursor_pointer()
                                    .on_mouse_down(MouseButton::Left, move |ev, window, cx| {
                                        let p = p_open.clone();
                                        let dbl = ev.click_count >= 2;
                                        ent_l.update(cx, |this, cx| {
                                            if dbl {
                                                this.execute_quick_jump_action(
                                                    p,
                                                    is_dir,
                                                    QuickJumpAction::Open,
                                                    window,
                                                    cx,
                                                );
                                            } else if let ActiveModal::QuickJump {
                                                selected_idx,
                                                action_menu_open,
                                                ..
                                            } = &mut this.modal
                                            {
                                                *selected_idx = i;
                                                *action_menu_open = false;
                                            }
                                            cx.notify();
                                        });
                                    })
                                    .on_mouse_down(MouseButton::Right, move |_ev, _w, cx| {
                                        ent_r.update(cx, |this, cx| {
                                            if let ActiveModal::QuickJump {
                                                selected_idx,
                                                action_menu_open,
                                                action_idx,
                                                ..
                                            } = &mut this.modal
                                            {
                                                *selected_idx = i;
                                                *action_menu_open = true;
                                                *action_idx = 0;
                                            }
                                            cx.notify();
                                        });
                                        cx.stop_propagation();
                                    })
                                    .child(Icon::new(icon_name).size(px(16.0)).text_color(
                                        if is_sel {
                                            if is_dir {
                                                pal.folder_icon_on_selected
                                            } else {
                                                pal.text_on_selected
                                            }
                                        } else {
                                            icon_color
                                        },
                                    ))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .overflow_hidden()
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_row()
                                                    .items_center()
                                                    .min_w(px(0.0))
                                                    .gap(px(6.0))
                                                    .child(
                                                        div()
                                                            .min_w(px(0.0))
                                                            .overflow_hidden()
                                                            .whitespace_nowrap()
                                                            .text_ellipsis()
                                                            .text_size(px(list_fs - 0.5))
                                                            .text_color(if is_sel {
                                                                pal.text_on_selected
                                                            } else {
                                                                pal.text_primary
                                                            })
                                                            .child(SharedString::from(
                                                                hit.name.clone(),
                                                            )),
                                                    )
                                                    .when(hit.in_current_tree, |d| {
                                                        d.child(
                                                            div()
                                                                .flex_shrink_0()
                                                                .px(px(5.0))
                                                                .py(px(1.0))
                                                                .rounded(px(3.0))
                                                                .bg(if is_sel {
                                                                    pal.text_on_selected
                                                                } else {
                                                                    pal.bg_button_active
                                                                })
                                                                .text_size(px(
                                                                    (ui_fs - 2.0).max(9.5)
                                                                ))
                                                                .text_color(if is_sel {
                                                                    pal.bg_row_selected
                                                                } else {
                                                                    pal.accent
                                                                })
                                                                .child(t(
                                                                    locale,
                                                                    TextKey::QuickJumpInCurrentTag,
                                                                )),
                                                        )
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .min_w(px(0.0))
                                                    .text_size(px((ui_fs - 1.5).max(10.0)))
                                                    .text_color(if is_sel {
                                                        pal.text_on_selected_muted
                                                    } else {
                                                        pal.text_muted
                                                    })
                                                    .overflow_hidden()
                                                    .whitespace_nowrap()
                                                    .text_ellipsis()
                                                    .child(SharedString::from(
                                                        hit.parent_display.clone(),
                                                    )),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id(SharedString::from(format!("qj-loc-{i}")))
                                            .flex_shrink_0()
                                            .p(px(4.0))
                                            .rounded(px(4.0))
                                            .hover(|s| s.bg(pal.bg_button_hover))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                move |_ev, window, cx| {
                                                    cx.stop_propagation();
                                                    let p = p_loc.clone();
                                                    ent_loc.update(cx, |this, cx| {
                                                        this.execute_quick_jump_action(
                                                            p,
                                                            is_dir,
                                                            QuickJumpAction::Locate,
                                                            window,
                                                            cx,
                                                        );
                                                        cx.notify();
                                                    });
                                                },
                                            )
                                            .child(
                                                Icon::new(IconName::LocateFixed)
                                                    .size(px(14.0))
                                                    .text_color(if is_sel {
                                                        pal.text_on_selected
                                                    } else {
                                                        pal.text_muted
                                                    }),
                                            ),
                                    )
                                    .when(is_sel, |d| {
                                        d.child(
                                            Icon::new(IconName::ChevronRight)
                                                .flex_shrink_0()
                                                .size(px(14.0))
                                                .text_color(pal.text_on_selected),
                                        )
                                    })
                                    .into_any_element()
                            })
                            .collect()
                    })
                    .track_scroll(&qj_scroll)
                    .flex_1()
                    .w_full()
                    .h_full();
                    div()
                        .relative()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .h_full()
                        .min_w(px(0.0))
                        .min_h(px(0.0))
                        .child(list)
                        .child(
                            Scrollbar::vertical(&qj_scroll)
                                .id("qj-vscroll")
                                .mode(ScrollbarMode::Always),
                        )
                        .into_any_element()
                };

                let right_drawer = if show_drawer {
                    let (target_name, target_path, target_is_dir) =
                        selected_target.clone().unwrap();
                    Some(
                        div()
                            .w(px(244.0))
                            .h_full()
                            .p(px(8.0))
                            .bg(pal.bg_header)
                            .border_l_1()
                            .border_color(pal.border)
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .child(
                                div()
                                    .px(px(6.0))
                                    .text_size(px((ui_fs - 1.5).max(10.0)))
                                    .text_color(pal.text_muted)
                                    .child(t(locale, TextKey::QuickJumpActionTitle)),
                            )
                            .child(
                                div()
                                    .px(px(6.0))
                                    .pb(px(6.0))
                                    .mb(px(2.0))
                                    .border_b_1()
                                    .border_color(pal.border)
                                    .text_size(px(ui_fs))
                                    .text_color(pal.text_primary)
                                    .overflow_hidden()
                                    .child(SharedString::from(target_name)),
                            )
                            .children(QuickJumpAction::ALL.into_iter().enumerate().map(
                                |(idx, act)| {
                                    let (lbl, ic) = action_label(act);
                                    let is_act_sel = idx == action_idx;
                                    let p_act = target_path.clone();
                                    div()
                                        .id(SharedString::from(format!("qj-act-{idx}")))
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(8.0))
                                        .px(px(8.0))
                                        .py(px(6.0))
                                        .rounded(px(5.0))
                                        .bg(if is_act_sel {
                                            pal.bg_row_selected
                                        } else {
                                            gpui::rgba(0x00000000).into()
                                        })
                                        .hover(move |s| {
                                            s.bg(if is_act_sel {
                                                pal.bg_row_selected_hover
                                            } else {
                                                pal.bg_row_hover
                                            })
                                        })
                                        .cursor_pointer()
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _ev, window, cx| {
                                                this.execute_quick_jump_action(
                                                    p_act.clone(),
                                                    target_is_dir,
                                                    act,
                                                    window,
                                                    cx,
                                                );
                                                cx.notify();
                                            }),
                                        )
                                        .child(
                                            div()
                                                .w(px(16.0))
                                                .h(px(16.0))
                                                .rounded(px(3.0))
                                                .bg(pal.bg_panel)
                                                .border_1()
                                                .border_color(pal.border)
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .text_size(px(10.0))
                                                .text_color(pal.text_muted)
                                                .child(SharedString::from(format!("{}", idx + 1))),
                                        )
                                        .child(Icon::new(ic).size(px(13.0)).text_color(
                                            if is_act_sel {
                                                pal.text_on_selected
                                            } else {
                                                pal.text_secondary
                                            },
                                        ))
                                        .child(
                                            div()
                                                .text_size(px(ui_fs - 0.5))
                                                .text_color(if is_act_sel {
                                                    pal.text_on_selected
                                                } else {
                                                    pal.text_primary
                                                })
                                                .child(lbl),
                                        )
                                },
                            )),
                    )
                } else {
                    None
                };

                let footer_hint = if locale == Locale::ZhCn {
                    format!(
                        "Enter 打开 · {}+Enter 定位所在目录 · Shift+Enter 新标签 · Alt+Enter 另一面板 · → 操作菜单 · Tab 切范围 · Esc 关闭",
                        if cfg!(target_os = "macos") { "⌘" } else { "Ctrl" }
                    )
                } else {
                    format!(
                        "Enter Open · {}+Enter Locate · Shift+Enter New Tab · Alt+Enter Other Pane · → Actions · Tab Scope · Esc Close",
                        if cfg!(target_os = "macos") { "⌘" } else { "Ctrl" }
                    )
                };

                let vp = window.viewport_size();
                let card_w = clamped_card_w(window, 780.0);
                let qj_body_h = (f32::from(vp.height) - 160.0).max(160.0).min(390.0);
                let card_h_est = (qj_body_h + 150.0).min((f32::from(vp.height) - 16.0).max(240.0));
                let default_x = ((f32::from(vp.width) - card_w) * 0.5).max(8.0);
                let default_y = ((f32::from(vp.height) - card_h_est) * 0.5).max(8.0);
                let (card_x, card_y) = match self.quick_jump_pos {
                    Some((x, y)) => (
                        x.clamp(8.0, (f32::from(vp.width) - card_w - 8.0).max(8.0)),
                        y.clamp(8.0, (f32::from(vp.height) - 100.0).max(8.0)),
                    ),
                    None => (default_x, default_y),
                };
                let is_dragging = self.dragging_modal.is_some();

                Some(
                    div()
                        .absolute()
                        .inset_0()
                        .bg(gpui::hsla(0.0, 0.0, 0.0, 0.42))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _ev, window, cx| {
                                this.close_modal(window, cx);
                                cx.notify();
                            }),
                        )
                        .on_mouse_down(MouseButton::Right, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .child(
                            div()
                                .absolute()
                                .left(px(card_x))
                                .top(px(card_y))
                                .w(px(card_w))
                                .rounded(px(10.0))
                                .bg(pal.bg_panel)
                                .border_1()
                                .border_color(pal.border)
                                .shadow_lg()
                                .overflow_hidden()
                                .flex()
                                .flex_col()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_mouse_down(MouseButton::Right, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .capture_key_down(cx.listener(
                                    move |this, ev: &gpui::KeyDownEvent, window, cx| {
                                        if this.quick_jump_input.read(cx).is_composing() {
                                            return;
                                        }
                                        let key = ev.keystroke.key.as_str();
                                        let m = &ev.keystroke.modifiers;
                                        let primary = m.control || m.platform;

                                        if key == "escape" {
                                            if show_drawer {
                                                if let ActiveModal::QuickJump {
                                                    action_menu_open: open,
                                                    ..
                                                } = &mut this.modal
                                                {
                                                    *open = false;
                                                }
                                            } else {
                                                this.close_modal(window, cx);
                                            }
                                            cx.stop_propagation();
                                            cx.notify();
                                            return;
                                        }
                                        if key == "tab" {
                                            let next = scope.next();
                                            this.set_quick_jump_scope(next, window, cx);
                                            cx.stop_propagation();
                                            cx.notify();
                                            return;
                                        }
                                        if show_drawer {
                                            if key == "left" {
                                                if let ActiveModal::QuickJump {
                                                    action_menu_open: open,
                                                    ..
                                                } = &mut this.modal
                                                {
                                                    *open = false;
                                                }
                                                cx.stop_propagation();
                                                cx.notify();
                                                return;
                                            }
                                            if key == "up" {
                                                if let ActiveModal::QuickJump {
                                                    action_idx: ai,
                                                    ..
                                                } = &mut this.modal
                                                {
                                                    *ai = ai.saturating_sub(1);
                                                }
                                                cx.stop_propagation();
                                                cx.notify();
                                                return;
                                            }
                                            if key == "down" {
                                                if let ActiveModal::QuickJump {
                                                    action_idx: ai,
                                                    ..
                                                } = &mut this.modal
                                                {
                                                    *ai = (*ai + 1)
                                                        .min(QuickJumpAction::ALL.len() - 1);
                                                }
                                                cx.stop_propagation();
                                                cx.notify();
                                                return;
                                            }
                                            if let Some(digit) = key
                                                .bytes()
                                                .next()
                                                .filter(|_| key.len() == 1)
                                                .and_then(|b| {
                                                    (b'1'..=b'7')
                                                        .contains(&b)
                                                        .then_some((b - b'1') as usize)
                                                })
                                            {
                                                if let Some((_, p, is_d)) =
                                                    selected_target_for_key.clone()
                                                {
                                                    let act = QuickJumpAction::ALL[digit];
                                                    this.execute_quick_jump_action(
                                                        p, is_d, act, window, cx,
                                                    );
                                                    cx.stop_propagation();
                                                    cx.notify();
                                                    return;
                                                }
                                            }
                                            if key == "enter" {
                                                if let Some((_, p, is_d)) =
                                                    selected_target_for_key.clone()
                                                {
                                                    let act = QuickJumpAction::ALL[action_idx
                                                        .min(QuickJumpAction::ALL.len() - 1)];
                                                    this.execute_quick_jump_action(
                                                        p, is_d, act, window, cx,
                                                    );
                                                    cx.stop_propagation();
                                                    cx.notify();
                                                    return;
                                                }
                                            }
                                            cx.stop_propagation();
                                            return;
                                        }

                                        if key == "right" && selected_target_for_key.is_some() {
                                            let st = this.quick_jump_input.read(cx);
                                            let at_end = st.cursor() >= st.value().len()
                                                && st.selected_range().is_empty();
                                            if at_end {
                                                if let ActiveModal::QuickJump {
                                                    action_menu_open: open,
                                                    action_idx: ai,
                                                    ..
                                                } = &mut this.modal
                                                {
                                                    *open = true;
                                                    *ai = 0;
                                                }
                                                cx.stop_propagation();
                                                cx.notify();
                                                return;
                                            }
                                        }
                                        if key == "up" && active_count > 0 {
                                            let next = safe_sel.saturating_sub(1);
                                            if let ActiveModal::QuickJump {
                                                selected_idx: si, ..
                                            } = &mut this.modal
                                            {
                                                *si = next;
                                            }
                                            if query_empty {
                                                if let Some(&row_idx) = empty_sel_to_row.get(next) {
                                                    this.quick_jump_scroll.scroll_to_item(
                                                        row_idx,
                                                        ScrollStrategy::Nearest,
                                                    );
                                                }
                                            } else {
                                                this.quick_jump_scroll
                                                    .scroll_to_item(next, ScrollStrategy::Nearest);
                                            }
                                            cx.stop_propagation();
                                            cx.notify();
                                            return;
                                        }
                                        if key == "down" && active_count > 0 {
                                            let next = (safe_sel + 1).min(active_count - 1);
                                            if let ActiveModal::QuickJump {
                                                selected_idx: si, ..
                                            } = &mut this.modal
                                            {
                                                *si = next;
                                            }
                                            if query_empty {
                                                if let Some(&row_idx) = empty_sel_to_row.get(next) {
                                                    this.quick_jump_scroll.scroll_to_item(
                                                        row_idx,
                                                        ScrollStrategy::Nearest,
                                                    );
                                                }
                                            } else {
                                                this.quick_jump_scroll
                                                    .scroll_to_item(next, ScrollStrategy::Nearest);
                                            }
                                            cx.stop_propagation();
                                            cx.notify();
                                            return;
                                        }
                                        if key == "enter" {
                                            if query_empty {
                                                if let Some((_, p)) = hotlist_for_key.get(safe_sel)
                                                {
                                                    let act = if primary {
                                                        QuickJumpAction::Locate
                                                    } else if m.shift {
                                                        QuickJumpAction::NewTab
                                                    } else if m.alt {
                                                        QuickJumpAction::OppositePane
                                                    } else {
                                                        QuickJumpAction::Open
                                                    };
                                                    this.execute_quick_jump_action(
                                                        p.clone(),
                                                        true,
                                                        act,
                                                        window,
                                                        cx,
                                                    );
                                                } else if let Some(rq) = recent_for_key.get(
                                                    safe_sel.saturating_sub(hotlist_for_key.len()),
                                                ) {
                                                    let q = rq.clone();
                                                    this.quick_jump_input.update(cx, |s, cx| {
                                                        s.set_value(q, window, cx);
                                                        s.focus(window, cx);
                                                    });
                                                }
                                            } else if let Some(hit) = hits_for_key.get(safe_sel) {
                                                let act = if primary {
                                                    QuickJumpAction::Locate
                                                } else if m.shift {
                                                    QuickJumpAction::NewTab
                                                } else if m.alt {
                                                    QuickJumpAction::OppositePane
                                                } else {
                                                    QuickJumpAction::Open
                                                };
                                                this.execute_quick_jump_action(
                                                    hit.path.clone(),
                                                    hit.is_dir,
                                                    act,
                                                    window,
                                                    cx,
                                                );
                                            }
                                            cx.stop_propagation();
                                            cx.notify();
                                        }
                                    },
                                ))
                                .child(
                                    div()
                                        .id("qj-titlebar")
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .justify_between()
                                        .px(px(12.0))
                                        .py(px(6.0))
                                        .bg(pal.bg_header)
                                        .border_b_1()
                                        .border_color(pal.border)
                                        .when(is_dragging, |d| d.cursor_grabbing())
                                        .when(!is_dragging, |d| d.cursor_grab())
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(
                                                move |this, ev: &gpui::MouseDownEvent, _w, cx| {
                                                    if ev.click_count >= 2 {
                                                        this.quick_jump_pos = None;
                                                        this.dragging_modal = None;
                                                    } else {
                                                        this.dragging_modal = Some((
                                                            f32::from(ev.position.x) - card_x,
                                                            f32::from(ev.position.y) - card_y,
                                                            card_w,
                                                            true,
                                                        ));
                                                    }
                                                    cx.stop_propagation();
                                                    cx.notify();
                                                },
                                            ),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .gap(px(6.0))
                                                .child(
                                                    Icon::new(IconName::Zap)
                                                        .size(px(14.0))
                                                        .text_color(pal.accent),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(ui_fs))
                                                        .text_color(pal.text_primary)
                                                        .child(t(locale, TextKey::BtnQuickJump)),
                                                )
                                                .child(
                                                    div()
                                                        .ml(px(6.0))
                                                        .text_size(px((ui_fs - 2.0).max(9.5)))
                                                        .text_color(pal.text_muted)
                                                        .child(if locale == Locale::ZhCn {
                                                            "按住拖动 · 双击居中"
                                                        } else {
                                                            "Drag to move · Double-click to center"
                                                        }),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .gap(px(6.0))
                                                .child(
                                                    div()
                                                        .px(px(7.0))
                                                        .py(px(1.5))
                                                        .rounded(px(999.0))
                                                        .bg(pal.bg_panel)
                                                        .border_1()
                                                        .border_color(if engine_is_indexed {
                                                            pal.success
                                                        } else {
                                                            pal.border
                                                        })
                                                        .text_size(px((ui_fs - 2.0).max(9.5)))
                                                        .text_color(if engine_is_indexed {
                                                            pal.success
                                                        } else {
                                                            pal.text_muted
                                                        })
                                                        .whitespace_nowrap()
                                                        .child(engine_badge),
                                                )
                                                .child(
                                                    div()
                                                        .id("qj-close-btn")
                                                        .p(px(2.0))
                                                        .rounded(px(4.0))
                                                        .hover(|s| s.bg(pal.bg_button_hover))
                                                        .cursor_pointer()
                                                        .on_mouse_down(
                                                            MouseButton::Left,
                                                            cx.listener(|this, _ev, window, cx| {
                                                                cx.stop_propagation();
                                                                this.close_modal(window, cx);
                                                                cx.notify();
                                                            }),
                                                        )
                                                        .child(
                                                            Icon::new(IconName::X)
                                                                .size(px(14.0))
                                                                .text_color(pal.text_secondary),
                                                        ),
                                                ),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(8.0))
                                        .px(px(12.0))
                                        .py(px(9.0))
                                        .border_b_1()
                                        .border_color(pal.border)
                                        .child(
                                            Icon::new(IconName::Search)
                                                .size(px(15.0))
                                                .text_color(pal.text_muted),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .child(Input::new(&qj_in).cleanable(true)),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .justify_between()
                                        .px(px(12.0))
                                        .py(px(6.0))
                                        .bg(pal.bg_header)
                                        .border_b_1()
                                        .border_color(pal.border)
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .gap(px(6.0))
                                                .child(pill_btn(
                                                    "qj-sc-all".into(),
                                                    t(locale, TextKey::QuickJumpScopeAll),
                                                    scope == QuickJumpScope::AllDrives,
                                                    ui_fs - 1.0,
                                                    pal,
                                                    cx.listener(|this, _ev, window, cx| {
                                                        this.set_quick_jump_scope(
                                                            QuickJumpScope::AllDrives,
                                                            window,
                                                            cx,
                                                        );
                                                        cx.notify();
                                                    }),
                                                ))
                                                .child(pill_btn(
                                                    "qj-sc-cur".into(),
                                                    t(locale, TextKey::QuickJumpScopeCurrent),
                                                    scope == QuickJumpScope::CurrentDir,
                                                    ui_fs - 1.0,
                                                    pal,
                                                    cx.listener(|this, _ev, window, cx| {
                                                        this.set_quick_jump_scope(
                                                            QuickJumpScope::CurrentDir,
                                                            window,
                                                            cx,
                                                        );
                                                        cx.notify();
                                                    }),
                                                ))
                                                .child(pill_btn(
                                                    "qj-sc-drv".into(),
                                                    scope_drive_label,
                                                    scope == QuickJumpScope::CurrentDrive,
                                                    ui_fs - 1.0,
                                                    pal,
                                                    cx.listener(|this, _ev, window, cx| {
                                                        this.set_quick_jump_scope(
                                                            QuickJumpScope::CurrentDrive,
                                                            window,
                                                            cx,
                                                        );
                                                        cx.notify();
                                                    }),
                                                )),
                                        )
                                        .child(
                                            div()
                                                .text_size(px((ui_fs - 1.5).max(10.0)))
                                                .text_color(pal.text_muted)
                                                .child(SharedString::from(if searching {
                                                    t(locale, TextKey::QuickJumpSearching)
                                                        .to_string()
                                                } else if !query_empty {
                                                    format!(
                                                        "{hits_count_total} {}",
                                                        t(locale, TextKey::StatusItems)
                                                    )
                                                } else {
                                                    String::new()
                                                })),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .w_full()
                                        .h(px(qj_body_h))
                                        .overflow_hidden()
                                        .child(left_body)
                                        .when_some(right_drawer, |d, dr| d.child(dr)),
                                )
                                .child(
                                    div()
                                        .px(px(12.0))
                                        .py(px(6.0))
                                        .bg(pal.bg_header)
                                        .border_t_1()
                                        .border_color(pal.border)
                                        .text_size(px((ui_fs - 2.0).max(9.5)))
                                        .text_color(pal.text_muted)
                                        .child(SharedString::from(footer_hint)),
                                ),
                        ),
                )
            }
            ActiveModal::ConfirmDelete {
                pane,
                paths,
                permanent,
            } => {
                let preview_limit = 5usize;
                let count = paths.len();
                let preview_names: Vec<String> = paths
                    .iter()
                    .take(preview_limit)
                    .map(|p| {
                        p.file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| p.display().to_string())
                    })
                    .collect();
                let extra = count.saturating_sub(preview_limit);
                let paths_exec = paths;

                let (accent_color, icon_name, title_key, body_key, btn_key) = if permanent {
                    (
                        pal.danger,
                        IconName::TriangleAlert,
                        TextKey::ConfirmPermDeleteTitle,
                        TextKey::ConfirmPermDeleteBody,
                        TextKey::ConfirmPermDeleteBtn,
                    )
                } else {
                    (
                        pal.warning,
                        IconName::Trash,
                        TextKey::ConfirmTrashDeleteTitle,
                        TextKey::ConfirmTrashDeleteBody,
                        TextKey::ConfirmTrashDeleteBtn,
                    )
                };

                let card_w = clamped_card_w(window, 460.0);
                let (card_x, card_y) = modal_card_origin(window, card_w, 250.0, self.modal_pos);
                let drag_bar = self.modal_drag_bar(
                    "pdel-dragbar",
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(Icon::new(icon_name).size(px(16.0)).text_color(accent_color))
                        .child(
                            div()
                                .text_size(px(ui_fs + 1.5))
                                .text_color(pal.text_primary)
                                .child(t(locale, title_key)),
                        ),
                    card_w,
                    card_x,
                    card_y,
                    false,
                    true,
                    pal,
                    cx,
                );

                Some(
                    div()
                        .absolute()
                        .inset_0()
                        .bg(gpui::hsla(0.0, 0.0, 0.0, 0.5))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _ev, window, cx| {
                                this.close_modal(window, cx);
                                cx.notify();
                            }),
                        )
                        .on_mouse_down(MouseButton::Right, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .child(
                            div()
                                .absolute()
                                .left(px(card_x))
                                .top(px(card_y))
                                .w(px(card_w))
                                .rounded(px(8.0))
                                .bg(pal.bg_panel)
                                .border_1()
                                .border_color(accent_color)
                                .shadow_lg()
                                .overflow_hidden()
                                .flex()
                                .flex_col()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_mouse_down(MouseButton::Right, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .child(drag_bar)
                                .child(
                                    div()
                                        .p(px(14.0))
                                        .flex()
                                        .flex_col()
                                        .gap(px(10.0))
                                        .child(
                                            div()
                                                .text_size(px(ui_fs))
                                                .text_color(pal.text_secondary)
                                                .child(SharedString::from(format!(
                                                    "{} ({count})",
                                                    t(locale, body_key)
                                                ))),
                                        )
                                        .child(
                                            div()
                                                .p(px(8.0))
                                                .rounded(px(4.0))
                                                .bg(pal.bg_header)
                                                .border_1()
                                                .border_color(pal.border)
                                                .flex()
                                                .flex_col()
                                                .gap(px(2.0))
                                                .children(preview_names.into_iter().map(|nm| {
                                                    div()
                                                        .text_size(px(ui_fs - 0.5))
                                                        .text_color(pal.text_primary)
                                                        .overflow_hidden()
                                                        .whitespace_nowrap()
                                                        .text_ellipsis()
                                                        .child(SharedString::from(format!(
                                                            "• {nm}"
                                                        )))
                                                }))
                                                .when(extra > 0, |d| {
                                                    d.child(
                                                        div()
                                                            .text_size(px(ui_fs - 1.0))
                                                            .text_color(pal.text_muted)
                                                            .child(SharedString::from(
                                                                if locale == Locale::ZhCn {
                                                                    format!("… 以及另外 {extra} 项")
                                                                } else {
                                                                    format!("… and {extra} more")
                                                                },
                                                            )),
                                                    )
                                                }),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .justify_end()
                                                .gap(px(8.0))
                                                .child(pill_btn(
                                                    "pdel-cancel".into(),
                                                    t(locale, TextKey::Cancel),
                                                    false,
                                                    ui_fs,
                                                    pal,
                                                    cx.listener(|this, _ev, window, cx| {
                                                        this.close_modal(window, cx);
                                                        cx.notify();
                                                    }),
                                                ))
                                                .child(
                                                    div()
                                                        .id("pdel-ok")
                                                        .px(px(12.0))
                                                        .py(px(4.0))
                                                        .rounded(px(4.0))
                                                        .bg(if permanent {
                                                            pal.danger_bg
                                                        } else {
                                                            pal.warning
                                                        })
                                                        .cursor_pointer()
                                                        .text_size(px(ui_fs))
                                                        .text_color(if permanent {
                                                            pal.badge_text
                                                        } else {
                                                            gpui::rgb(0x1e2430).into()
                                                        })
                                                        .child(t(locale, btn_key))
                                                        .on_mouse_down(
                                                            MouseButton::Left,
                                                            cx.listener(
                                                                move |this, _ev, window, cx| {
                                                                    cx.stop_propagation();
                                                                    if !matches!(
                                                                        this.modal,
                                                                        ActiveModal::ConfirmDelete {
                                                                            ..
                                                                        }
                                                                    ) {
                                                                        return;
                                                                    }
                                                                    this.execute_delete(
                                                                        pane,
                                                                        paths_exec.clone(),
                                                                        permanent,
                                                                    );
                                                                    this.close_modal(window, cx);
                                                                    cx.notify();
                                                                },
                                                            ),
                                                        ),
                                                ),
                                        ),
                                ),
                        ),
                )
            }
            ActiveModal::About { active_tab } => {
                const REPO_URL: &str = "https://github.com/SureWing/RustCommander";
                const RELEASES_URL: &str =
                    "https://github.com/SureWing/RustCommander/releases/latest";

                let app_icon = self.app_icon.clone();
                let shortcut_group =
                    |title: &'static str, rows: Vec<(SharedString, &'static str)>| {
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .p(px(10.0))
                            .rounded(px(6.0))
                            .bg(pal.bg_header)
                            .border_1()
                            .border_color(pal.border)
                            .child(
                                div()
                                    .text_size(px(ui_fs))
                                    .text_color(pal.accent)
                                    .mb(px(2.0))
                                    .child(title),
                            )
                            .children(rows.into_iter().map(|(keys, desc)| {
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .px(px(5.0))
                                            .py(px(1.0))
                                            .rounded(px(3.0))
                                            .bg(pal.bg_panel)
                                            .border_1()
                                            .border_color(pal.border)
                                            .text_size(px((ui_fs - 1.5).max(10.0)))
                                            .text_color(pal.text_primary)
                                            .whitespace_nowrap()
                                            .child(keys),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .text_right()
                                            .text_size(px((ui_fs - 1.0).max(10.5)))
                                            .text_color(pal.text_secondary)
                                            .child(desc),
                                    )
                            }))
                    };

                let info_row = |label: &'static str, value: &'static str| {
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            div()
                                .w(px(90.0))
                                .text_size(px(ui_fs))
                                .text_color(pal.text_muted)
                                .child(label),
                        )
                        .child(
                            div()
                                .text_size(px(ui_fs))
                                .text_color(pal.text_primary)
                                .child(value),
                        )
                };

                let link_card = |id_prefix: &'static str,
                                 label: &'static str,
                                 url: &'static str,
                                 open_label: &'static str,
                                 cx: &mut Context<Self>| {
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .p(px(10.0))
                        .rounded(px(6.0))
                        .bg(pal.bg_header)
                        .border_1()
                        .border_color(pal.border)
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_size(px(ui_fs - 0.5))
                                        .text_color(pal.text_secondary)
                                        .child(label),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .gap(px(6.0))
                                        .child(pill_btn(
                                            SharedString::from(format!("{id_prefix}-open")),
                                            open_label,
                                            true,
                                            ui_fs - 0.5,
                                            pal,
                                            cx.listener(move |this, _ev, _w, cx| {
                                                if let Err(e) = open_url(url) {
                                                    this.status_note = e.to_string();
                                                }
                                                cx.notify();
                                            }),
                                        ))
                                        .child(pill_btn(
                                            SharedString::from(format!("{id_prefix}-copy")),
                                            t(locale, TextKey::AboutCopyLink),
                                            false,
                                            ui_fs - 0.5,
                                            pal,
                                            cx.listener(move |this, _ev, _w, cx| {
                                                cx.write_to_clipboard(ClipboardItem::new_string(
                                                    url.to_string(),
                                                ));
                                                this.status_note =
                                                    t(locale, TextKey::AboutLinkCopied).into();
                                                cx.notify();
                                            }),
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("{id_prefix}-url")))
                                .text_size(px((ui_fs - 1.0).max(10.5)))
                                .text_color(pal.accent)
                                .cursor_pointer()
                                .child(url)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _ev, _w, cx| {
                                        if let Err(e) = open_url(url) {
                                            this.status_note = e.to_string();
                                        }
                                        cx.notify();
                                    }),
                                ),
                        )
                };

                let about_body = if active_tab == 0 {
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(10.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(14.0))
                                .child(img(app_icon).w(px(64.0)).h(px(64.0)).rounded(px(14.0)))
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap(px(3.0))
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .gap(px(8.0))
                                                .child(
                                                    div()
                                                        .text_size(px(ui_fs + 6.0))
                                                        .text_color(pal.text_primary)
                                                        .child("RustCommander"),
                                                )
                                                .child(
                                                    div()
                                                        .px(px(6.0))
                                                        .py(px(1.0))
                                                        .rounded(px(4.0))
                                                        .bg(pal.bg_button_active)
                                                        .text_size(px((ui_fs - 1.5).max(10.0)))
                                                        .text_color(pal.text_primary)
                                                        .child(concat!(
                                                            "v",
                                                            env!("CARGO_PKG_VERSION")
                                                        )),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(ui_fs - 0.5))
                                                .text_color(pal.text_secondary)
                                                .child(t(locale, TextKey::AboutDesc)),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .px(px(4.0))
                                .child(info_row(t(locale, TextKey::AboutAuthorLabel), "SureWing"))
                                .child(info_row(
                                    t(locale, TextKey::AboutVersionLabel),
                                    concat!("v", env!("CARGO_PKG_VERSION")),
                                ))
                                .child(info_row(
                                    t(locale, TextKey::AboutLicenseLabel),
                                    "MIT / Apache-2.0  ·  Rust + GPUI",
                                )),
                        )
                        .child(link_card(
                            "ab-repo",
                            t(locale, TextKey::AboutRepoLabel),
                            REPO_URL,
                            t(locale, TextKey::AboutOpenGithub),
                            cx,
                        ))
                        .child(link_card(
                            "ab-rel",
                            t(locale, TextKey::AboutDownloadLabel),
                            RELEASES_URL,
                            t(locale, TextKey::AboutOpenReleases),
                            cx,
                        ))
                        .when(cfg!(windows), |col| {
                            col.child(
                                div()
                                    .p(px(8.0))
                                    .rounded(px(6.0))
                                    .bg(pal.bg_header)
                                    .border_1()
                                    .border_color(pal.border)
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .text_size(px(ui_fs - 0.5))
                                            .text_color(pal.text_primary)
                                            .child(t(locale, TextKey::AboutListaryTipTitle)),
                                    )
                                    .child(
                                        div()
                                            .text_size(px((ui_fs - 1.5).max(10.0)))
                                            .text_color(pal.text_secondary)
                                            .child(t(locale, TextKey::AboutListaryTipBody)),
                                    ),
                            )
                        })
                } else {
                    let g1 = shortcut_group(
                        t(locale, TextKey::ShortcutSecFile),
                        vec![
                            ("F2".into(), t(locale, TextKey::CtxRename)),
                            ("F5".into(), t(locale, TextKey::CtxCopyToOpposite)),
                            ("F6".into(), t(locale, TextKey::CtxMoveToOpposite)),
                            ("F7".into(), t(locale, TextKey::CtxNewFolder)),
                            ("Shift+F4".into(), t(locale, TextKey::CtxNewFile)),
                            (delete_shortcut(), t(locale, TextKey::CtxDelete)),
                            ("Alt+Enter".into(), t(locale, TextKey::CtxProperties)),
                        ],
                    );
                    let g2 = shortcut_group(
                        t(locale, TextKey::ShortcutSecNav),
                        vec![
                            (
                                "Tab".into(),
                                if locale == Locale::ZhCn {
                                    "切换左右面板"
                                } else {
                                    "Switch pane"
                                },
                            ),
                            (
                                "Backspace".into(),
                                if locale == Locale::ZhCn {
                                    "返回上级目录"
                                } else {
                                    "Parent folder"
                                },
                            ),
                            (
                                "Alt+← / →".into(),
                                if locale == Locale::ZhCn {
                                    "后退 / 前进"
                                } else {
                                    "Back / Forward"
                                },
                            ),
                            (
                                primary_shortcut("U"),
                                if locale == Locale::ZhCn {
                                    "交换当前与目标面板"
                                } else {
                                    "Swap active & target"
                                },
                            ),
                            (
                                primary_shortcut("Shift+M"),
                                if locale == Locale::ZhCn {
                                    "最大化 / 还原分屏"
                                } else {
                                    "Maximize / restore split"
                                },
                            ),
                            (
                                primary_shortcut("1–4"),
                                if locale == Locale::ZhCn {
                                    "切换面板 #1–#4"
                                } else {
                                    "Focus pane #1–#4"
                                },
                            ),
                            (
                                primary_shortcut("="),
                                if locale == Locale::ZhCn {
                                    "另一面板同步"
                                } else {
                                    "Sync other pane"
                                },
                            ),
                            (
                                primary_shortcut("L"),
                                if locale == Locale::ZhCn {
                                    "跳转路径"
                                } else {
                                    "Go to path"
                                },
                            ),
                        ],
                    );
                    let g3 = shortcut_group(
                        t(locale, TextKey::ShortcutSecTabSel),
                        vec![
                            (
                                "Space".into(),
                                if locale == Locale::ZhCn {
                                    "勾选并下移"
                                } else {
                                    "Select & advance"
                                },
                            ),
                            (
                                "Shift+↑/↓/Click".into(),
                                if locale == Locale::ZhCn {
                                    "范围连选"
                                } else {
                                    "Range select"
                                },
                            ),
                            (
                                primary_shortcut("A"),
                                if locale == Locale::ZhCn {
                                    "全选"
                                } else {
                                    "Select all"
                                },
                            ),
                            (primary_shortcut("T"), t(locale, TextKey::CtxNewTab)),
                            (primary_shortcut("W"), t(locale, TextKey::BtnCloseTab)),
                            (
                                if cfg!(target_os = "macos") {
                                    "Ctrl+Tab".into()
                                } else {
                                    primary_shortcut("Tab")
                                },
                                if locale == Locale::ZhCn {
                                    "切换标签"
                                } else {
                                    "Cycle tab"
                                },
                            ),
                        ],
                    );
                    let g4 = shortcut_group(
                        t(locale, TextKey::ShortcutSecTools),
                        vec![
                            (
                                primary_shortcut("F"),
                                if locale == Locale::ZhCn {
                                    "跨目录快速定位"
                                } else {
                                    "Quick Jump"
                                },
                            ),
                            (
                                primary_shortcut("Shift+F"),
                                if locale == Locale::ZhCn {
                                    "高级/内容搜索"
                                } else {
                                    "Advanced search"
                                },
                            ),
                            (primary_shortcut("D"), t(locale, TextKey::BtnHotlist)),
                            (primary_shortcut("H"), t(locale, TextKey::CtxShowHidden)),
                            (primary_shortcut("R"), t(locale, TextKey::CtxRefresh)),
                            (
                                "Alt+Shift+Enter".into(),
                                t(locale, TextKey::ShortcutMeasureAllFolders),
                            ),
                            ("F1".into(), t(locale, TextKey::AboutTabShortcuts)),
                        ],
                    );
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap(px(8.0))
                                .child(div().flex_1().child(g1))
                                .child(div().flex_1().child(g2)),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap(px(8.0))
                                .child(div().flex_1().child(g3))
                                .child(div().flex_1().child(g4)),
                        )
                };

                let vp_ab = window.viewport_size();
                let card_w = 590.0_f32.min((f32::from(vp_ab.width) - 24.0).max(320.0));
                let max_ab_h = (f32::from(vp_ab.height) - 120.0).max(200.0);
                let (card_x, card_y) = modal_card_origin(
                    window,
                    card_w,
                    480.0_f32.min(f32::from(vp_ab.height) - 32.0),
                    self.modal_pos,
                );
                let drag_bar = self.modal_drag_bar(
                    "ab-dragbar",
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .mr(px(8.0))
                                .text_size(px(ui_fs + 2.0))
                                .text_color(pal.text_primary)
                                .child(t(locale, TextKey::AboutTitle)),
                        )
                        .child(pill_btn(
                            "ab-tab-0".into(),
                            t(locale, TextKey::AboutTabInfo),
                            active_tab == 0,
                            ui_fs,
                            pal,
                            cx.listener(|this, _ev, _w, cx| {
                                this.modal = ActiveModal::About { active_tab: 0 };
                                cx.notify();
                            }),
                        ))
                        .child(pill_btn(
                            "ab-tab-1".into(),
                            t(locale, TextKey::AboutTabShortcuts),
                            active_tab == 1,
                            ui_fs,
                            pal,
                            cx.listener(|this, _ev, _w, cx| {
                                this.modal = ActiveModal::About { active_tab: 1 };
                                cx.notify();
                            }),
                        )),
                    card_w,
                    card_x,
                    card_y,
                    false,
                    true,
                    pal,
                    cx,
                );
                Some(
                    div()
                        .absolute()
                        .inset_0()
                        .bg(gpui::hsla(0.0, 0.0, 0.0, 0.45))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _ev, window, cx| {
                                this.close_modal(window, cx);
                                cx.notify();
                            }),
                        )
                        .on_mouse_down(MouseButton::Right, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .child(
                            div()
                                .absolute()
                                .left(px(card_x))
                                .top(px(card_y))
                                .w(px(card_w))
                                .rounded(px(8.0))
                                .bg(pal.bg_panel)
                                .border_1()
                                .border_color(pal.border)
                                .shadow_lg()
                                .overflow_hidden()
                                .flex()
                                .flex_col()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_mouse_down(MouseButton::Right, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .child(drag_bar)
                                .child(
                                    div()
                                        .id("ab-body-scroll")
                                        .max_h(px(max_ab_h))
                                        .overflow_y_scroll()
                                        .p(px(16.0))
                                        .child(about_body),
                                ),
                        ),
                )
            }
            ActiveModal::Properties {
                path,
                entry,
                folder_size,
                measuring,
            } => {
                let card_w = clamped_card_w(window, 480.0);
                let (card_x, card_y) = modal_card_origin(window, card_w, 380.0, self.modal_pos);
                let ic = entry_icon_name(&entry);
                let ic_color = if entry.is_dir() {
                    pal.folder_icon
                } else {
                    pal.file_icon
                };
                let drag_bar = self.modal_drag_bar(
                    "props-dragbar",
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            Icon::new(IconName::Info)
                                .size(px(15.0))
                                .text_color(pal.accent),
                        )
                        .child(
                            div()
                                .text_size(px(ui_fs + 1.5))
                                .text_color(pal.text_primary)
                                .child(t(locale, TextKey::PropsTitle)),
                        ),
                    card_w,
                    card_x,
                    card_y,
                    false,
                    true,
                    pal,
                    cx,
                );
                let location_str = path
                    .parent()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let full_path_copy = path.to_string_lossy().into_owned();
                let size_text = if entry.is_dir() {
                    if let Some(sz) = folder_size {
                        format!("{} ({} B)", format_size(sz), sz)
                    } else if measuring {
                        t(locale, TextKey::PropsCalculating).to_string()
                    } else {
                        "-".to_string()
                    }
                } else {
                    format!("{} ({} B)", format_size(entry.size), entry.size)
                };
                let prop_row = |label: &'static str, value: String| {
                    div()
                        .flex()
                        .flex_row()
                        .items_start()
                        .gap(px(10.0))
                        .child(
                            div()
                                .w(px(90.0))
                                .flex_shrink_0()
                                .text_size(px(ui_fs - 0.5))
                                .text_color(pal.text_muted)
                                .child(label),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .text_size(px(ui_fs - 0.5))
                                .text_color(pal.text_primary)
                                .overflow_hidden()
                                .child(SharedString::from(value)),
                        )
                };

                Some(
                    div()
                        .absolute()
                        .inset_0()
                        .bg(gpui::hsla(0.0, 0.0, 0.0, 0.45))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _ev, window, cx| {
                                this.close_modal(window, cx);
                                cx.notify();
                            }),
                        )
                        .on_mouse_down(MouseButton::Right, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .child(
                            div()
                                .absolute()
                                .left(px(card_x))
                                .top(px(card_y))
                                .w(px(card_w))
                                .rounded(px(8.0))
                                .bg(pal.bg_panel)
                                .border_1()
                                .border_color(pal.border)
                                .shadow_lg()
                                .overflow_hidden()
                                .flex()
                                .flex_col()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_mouse_down(MouseButton::Right, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .child(drag_bar)
                                .child(
                                    div()
                                        .p(px(16.0))
                                        .flex()
                                        .flex_col()
                                        .gap(px(10.0))
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .gap(px(10.0))
                                                .pb(px(8.0))
                                                .border_b_1()
                                                .border_color(pal.border)
                                                .child(
                                                    Icon::new(ic)
                                                        .flex_shrink_0()
                                                        .size(px(28.0))
                                                        .text_color(ic_color),
                                                )
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w(px(0.0))
                                                        .text_size(px(ui_fs + 2.0))
                                                        .text_color(pal.text_primary)
                                                        .overflow_hidden()
                                                        .whitespace_nowrap()
                                                        .text_ellipsis()
                                                        .child(SharedString::from(
                                                            entry.name.clone(),
                                                        )),
                                                ),
                                        )
                                        .child(prop_row(
                                            t(locale, TextKey::PropsType),
                                            format_entry_type(&entry, locale),
                                        ))
                                        .child(prop_row(
                                            t(locale, TextKey::PropsLocation),
                                            location_str,
                                        ))
                                        .child(prop_row(t(locale, TextKey::PropsSize), size_text))
                                        .child(prop_row(
                                            t(locale, TextKey::PropsCreated),
                                            format_modified(entry.created),
                                        ))
                                        .child(prop_row(
                                            t(locale, TextKey::PropsModified),
                                            format_modified(entry.modified),
                                        ))
                                        .child(prop_row(
                                            t(locale, TextKey::PropsAccessed),
                                            format_modified(entry.accessed),
                                        ))
                                        .child(prop_row(
                                            t(locale, TextKey::PropsAttributes),
                                            format_entry_attributes(&entry),
                                        ))
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .justify_end()
                                                .gap(px(8.0))
                                                .pt(px(8.0))
                                                .border_t_1()
                                                .border_color(pal.border)
                                                .child(pill_btn(
                                                    "props-copy".into(),
                                                    t(locale, TextKey::BtnCopyPath),
                                                    false,
                                                    ui_fs,
                                                    pal,
                                                    cx.listener(move |this, _ev, _w, cx| {
                                                        cx.write_to_clipboard(
                                                            ClipboardItem::new_string(
                                                                full_path_copy.clone(),
                                                            ),
                                                        );
                                                        this.status_note =
                                                            t(locale, TextKey::StatusPathCopied)
                                                                .into();
                                                        cx.notify();
                                                    }),
                                                ))
                                                .child(pill_btn(
                                                    "props-close".into(),
                                                    t(locale, TextKey::AboutClose),
                                                    true,
                                                    ui_fs,
                                                    pal,
                                                    cx.listener(|this, _ev, window, cx| {
                                                        this.close_modal(window, cx);
                                                        cx.notify();
                                                    }),
                                                )),
                                        ),
                                ),
                        ),
                )
            }
            ActiveModal::FolderSize {
                targets,
                display_label,
                stats,
                calculating,
                cancelled,
            } => {
                let card_w = clamped_card_w(window, 460.0);
                let (card_x, card_y) = modal_card_origin(window, card_w, 290.0, self.modal_pos);
                let drag_bar = self.modal_drag_bar(
                    "dirsize-dragbar",
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            Icon::new(IconName::ChartPie)
                                .size(px(15.0))
                                .text_color(pal.accent),
                        )
                        .child(
                            div()
                                .text_size(px(ui_fs + 1.5))
                                .text_color(pal.text_primary)
                                .child(t(locale, TextKey::FolderSizeTitle)),
                        ),
                    card_w,
                    card_x,
                    card_y,
                    false,
                    true,
                    pal,
                    cx,
                );
                let stat_row = |label: &'static str, value: String| {
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .text_size(px(ui_fs - 0.5))
                        .child(div().text_color(pal.text_muted).child(label))
                        .child(
                            div()
                                .text_color(pal.text_primary)
                                .child(SharedString::from(value)),
                        )
                };
                let status_label = if calculating {
                    Some((t(locale, TextKey::FolderSizeCalculating), pal.accent))
                } else if cancelled {
                    Some((t(locale, TextKey::FolderSizeCancelled), pal.text_muted))
                } else {
                    None
                };
                let targets_recalc = targets.clone();

                Some(
                    div()
                        .absolute()
                        .inset_0()
                        .bg(gpui::hsla(0.0, 0.0, 0.0, 0.45))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _ev, window, cx| {
                                this.close_modal(window, cx);
                                cx.notify();
                            }),
                        )
                        .on_mouse_down(MouseButton::Right, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .child(
                            div()
                                .id("dirsize-modal-card")
                                .absolute()
                                .left(px(card_x))
                                .top(px(card_y))
                                .w(px(card_w))
                                .rounded(px(8.0))
                                .bg(pal.bg_panel)
                                .border_1()
                                .border_color(pal.border)
                                .overflow_hidden()
                                .on_mouse_down(MouseButton::Left, |_ev, _w, cx| {
                                    cx.stop_propagation();
                                })
                                .on_mouse_down(MouseButton::Right, |_ev, _w, cx| {
                                    cx.stop_propagation();
                                })
                                .child(drag_bar)
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap(px(10.0))
                                        .p(px(16.0))
                                        .child(
                                            div()
                                                .text_size(px(ui_fs - 0.5))
                                                .text_color(pal.text_secondary)
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_ellipsis()
                                                .child(SharedString::from(display_label)),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .flex_col()
                                                .gap(px(2.0))
                                                .p(px(12.0))
                                                .rounded(px(6.0))
                                                .bg(pal.bg_header)
                                                .border_1()
                                                .border_color(pal.border)
                                                .child(
                                                    div()
                                                        .text_size(px((ui_fs + 10.0).max(20.0)))
                                                        .text_color(pal.text_primary)
                                                        .child(SharedString::from(format_size(
                                                            stats.bytes,
                                                        ))),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px((ui_fs - 1.5).max(10.0)))
                                                        .text_color(pal.text_muted)
                                                        .child(SharedString::from(format!(
                                                            "{} B",
                                                            stats.bytes
                                                        ))),
                                                ),
                                        )
                                        .child(stat_row(
                                            t(locale, TextKey::FolderSizeFilesCount),
                                            stats.files.to_string(),
                                        ))
                                        .child(stat_row(
                                            t(locale, TextKey::FolderSizeDirsCount),
                                            stats.dirs.to_string(),
                                        ))
                                        .when_some(status_label, |d, (txt, col)| {
                                            d.child(
                                                div()
                                                    .text_size(px((ui_fs - 1.0).max(10.5)))
                                                    .text_color(col)
                                                    .child(txt),
                                            )
                                        })
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .justify_end()
                                                .gap(px(8.0))
                                                .pt(px(8.0))
                                                .border_t_1()
                                                .border_color(pal.border)
                                                .when(calculating, |d| {
                                                    d.child(pill_btn(
                                                        "dirsize-cancel".into(),
                                                        t(locale, TextKey::Cancel),
                                                        false,
                                                        ui_fs,
                                                        pal,
                                                        cx.listener(|this, _ev, _w, cx| {
                                                            this.cancel_folder_size_modal();
                                                            cx.notify();
                                                        }),
                                                    ))
                                                })
                                                .when(!calculating, |d| {
                                                    d.child(pill_btn(
                                                        "dirsize-recalc".into(),
                                                        t(locale, TextKey::FolderSizeRecalculate),
                                                        false,
                                                        ui_fs,
                                                        pal,
                                                        cx.listener(move |this, _ev, _w, cx| {
                                                            this.start_folder_size_calculation(
                                                                targets_recalc.clone(),
                                                            );
                                                            cx.notify();
                                                        }),
                                                    ))
                                                })
                                                .child(pill_btn(
                                                    "dirsize-close".into(),
                                                    t(locale, TextKey::AboutClose),
                                                    true,
                                                    ui_fs,
                                                    pal,
                                                    cx.listener(|this, _ev, window, cx| {
                                                        this.close_modal(window, cx);
                                                        cx.notify();
                                                    }),
                                                )),
                                        ),
                                ),
                        ),
                )
            }
            ActiveModal::TabDropMenu {
                source_pane,
                source_index,
                target_pane,
                target_index,
                position,
            } => {
                let vp = window.viewport_size();
                let menu_h = 116.0_f32;
                let y = f32::from(position.y)
                    .min((f32::from(vp.height) - menu_h - 8.0).max(8.0))
                    .max(8.0);
                let src_tabs = self.model.pane(source_pane).tabs.tabs();
                let src_locked = src_tabs
                    .get(source_index)
                    .is_some_and(|t| t.lock_mode.is_locked());
                let can_move = src_tabs.len() > 1;
                let move_label = if can_move {
                    if src_locked {
                        format!(
                            "{}{}",
                            t(locale, TextKey::TabDropMove),
                            t(locale, TextKey::TabDropMoveLockedSuffix)
                        )
                    } else {
                        t(locale, TextKey::TabDropMove).to_string()
                    }
                } else {
                    t(locale, TextKey::TabDropMoveLastDisabled).to_string()
                };
                let menu_w = if can_move { 248.0_f32 } else { 290.0_f32 };
                let x = f32::from(position.x)
                    .min((f32::from(vp.width) - menu_w - 8.0).max(8.0))
                    .max(8.0);

                let card = div()
                    .id("tab-drop-menu")
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .w(px(menu_w))
                    .p(px(5.0))
                    .rounded(px(8.0))
                    .bg(pal.bg_panel)
                    .border_1()
                    .border_color(pal.border)
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .on_mouse_down(MouseButton::Left, |_ev, _w, cx| {
                        cx.stop_propagation();
                    })
                    .on_mouse_down(MouseButton::Right, |_ev, _w, cx| {
                        cx.stop_propagation();
                    })
                    .child(if can_move {
                        ctx_menu_item(
                            "tab-drop-move",
                            Some(IconName::ArrowRight),
                            SharedString::from(move_label),
                            Some(SharedString::from("Shift")),
                            false,
                            ui_fs,
                            pal,
                            cx.listener(move |this, _ev, window, cx| {
                                this.close_modal(window, cx);
                                this.transfer_tab_between_panes(
                                    source_pane,
                                    source_index,
                                    target_pane,
                                    target_index,
                                    true,
                                );
                                cx.notify();
                            }),
                        )
                        .into_any_element()
                    } else {
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(4.0))
                            .text_size(px(ui_fs))
                            .text_color(pal.text_muted)
                            .child(
                                Icon::new(IconName::ArrowRight)
                                    .size(px(13.0))
                                    .text_color(pal.text_muted),
                            )
                            .child(SharedString::from(move_label))
                            .into_any_element()
                    })
                    .child(ctx_menu_item(
                        "tab-drop-copy",
                        Some(IconName::Copy),
                        t(locale, TextKey::TabDropCopy),
                        Some(primary_shortcut("Drag")),
                        false,
                        ui_fs,
                        pal,
                        cx.listener(move |this, _ev, window, cx| {
                            this.close_modal(window, cx);
                            this.transfer_tab_between_panes(
                                source_pane,
                                source_index,
                                target_pane,
                                target_index,
                                false,
                            );
                            cx.notify();
                        }),
                    ))
                    .child(ctx_divider(pal))
                    .child(ctx_menu_item(
                        "tab-drop-cancel",
                        None,
                        t(locale, TextKey::Cancel),
                        Some(SharedString::from("Esc")),
                        false,
                        ui_fs,
                        pal,
                        cx.listener(|this, _ev, window, cx| {
                            this.close_modal(window, cx);
                            cx.notify();
                        }),
                    ));

                Some(
                    div()
                        .absolute()
                        .inset_0()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _ev, window, cx| {
                                this.close_modal(window, cx);
                                cx.notify();
                            }),
                        )
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(|this, _ev, window, cx| {
                                this.close_modal(window, cx);
                                cx.notify();
                            }),
                        )
                        .child(card),
                )
            }
            ActiveModal::ConfirmCloseLockedTab {
                pane,
                tab_index,
                title,
            } => {
                let display_title = self
                    .model
                    .pane(pane)
                    .tabs
                    .tabs()
                    .get(tab_index)
                    .map(|t| tab_display_title(t, locale))
                    .unwrap_or(title);
                let card_w = clamped_card_w(window, 400.0);
                let (card_x, card_y) = modal_card_origin(window, card_w, 180.0, self.modal_pos);
                let drag_bar = self.modal_drag_bar(
                    "close-locked-dragbar",
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            Icon::new(IconName::Lock)
                                .size(px(15.0))
                                .text_color(pal.warning),
                        )
                        .child(
                            div()
                                .text_size(px(ui_fs + 1.5))
                                .text_color(pal.text_primary)
                                .child(t(locale, TextKey::ConfirmCloseLockedTabTitle)),
                        ),
                    card_w,
                    card_x,
                    card_y,
                    false,
                    true,
                    pal,
                    cx,
                );
                Some(
                    div()
                        .absolute()
                        .inset_0()
                        .bg(gpui::hsla(0.0, 0.0, 0.0, 0.45))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _ev, window, cx| {
                                this.close_modal(window, cx);
                                cx.notify();
                            }),
                        )
                        .on_mouse_down(MouseButton::Right, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .child(
                            div()
                                .absolute()
                                .left(px(card_x))
                                .top(px(card_y))
                                .w(px(card_w))
                                .rounded(px(8.0))
                                .bg(pal.bg_panel)
                                .border_1()
                                .border_color(pal.border)
                                .shadow_lg()
                                .overflow_hidden()
                                .on_mouse_down(MouseButton::Left, |_ev, _w, cx| {
                                    cx.stop_propagation();
                                })
                                .on_mouse_down(MouseButton::Right, |_ev, _w, cx| {
                                    cx.stop_propagation();
                                })
                                .child(drag_bar)
                                .child(
                                    div()
                                        .p(px(16.0))
                                        .flex()
                                        .flex_col()
                                        .gap(px(12.0))
                                        .child(
                                            div()
                                                .text_size(px(ui_fs))
                                                .text_color(pal.text_primary)
                                                .child(t(
                                                    locale,
                                                    TextKey::ConfirmCloseLockedTabBody,
                                                )),
                                        )
                                        .child(
                                            div()
                                                .px(px(10.0))
                                                .py(px(6.0))
                                                .rounded(px(5.0))
                                                .bg(pal.bg_header)
                                                .text_size(px(ui_fs - 0.5))
                                                .text_color(pal.text_secondary)
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_ellipsis()
                                                .child(SharedString::from(display_title)),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .justify_end()
                                                .gap(px(8.0))
                                                .pt(px(6.0))
                                                .border_t_1()
                                                .border_color(pal.border)
                                                .child(pill_btn(
                                                    "close-locked-cancel".into(),
                                                    t(locale, TextKey::Cancel),
                                                    false,
                                                    ui_fs,
                                                    pal,
                                                    cx.listener(|this, _ev, window, cx| {
                                                        this.close_modal(window, cx);
                                                        cx.notify();
                                                    }),
                                                ))
                                                .child(pill_btn(
                                                    "close-locked-confirm".into(),
                                                    t(locale, TextKey::ConfirmCloseLockedTabBtn),
                                                    true,
                                                    ui_fs,
                                                    pal,
                                                    cx.listener(move |this, _ev, window, cx| {
                                                        if matches!(
                                                            this.model
                                                                .pane_mut(pane)
                                                                .tabs
                                                                .force_close_tab(tab_index),
                                                            TabCloseResult::Closed(_)
                                                        ) {
                                                            this.model
                                                                .pane_mut(pane)
                                                                .clear_selection();
                                                            this.pending_sync_filter = true;
                                                            this.reload_pane(pane);
                                                            this.sync_watched_dirs();
                                                            this.persist_state();
                                                        }
                                                        this.close_modal(window, cx);
                                                        cx.notify();
                                                    }),
                                                )),
                                        ),
                                ),
                        ),
                )
            }
            ActiveModal::SendToMenu {
                pane,
                paths,
                targets,
                position,
            } => {
                let vp = window.viewport_size();
                let menu_w = 260.0_f32;
                let item_h = (ui_fs * 1.55 + 10.0).max(26.0);
                let row_count = targets.len().max(1) + 2;
                let est_h = (row_count as f32) * item_h + 24.0;
                let x = f32::from(position.x)
                    .min((f32::from(vp.width) - menu_w - 8.0).max(8.0))
                    .max(8.0);
                let y = f32::from(position.y)
                    .min((f32::from(vp.height) - est_h - 8.0).max(8.0))
                    .max(8.0);

                let mut card = div()
                    .id("sendto-submenu")
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .w(px(menu_w))
                    .max_h(px((f32::from(vp.height) - 16.0).max(160.0)))
                    .overflow_y_scroll()
                    .p(px(5.0))
                    .rounded(px(8.0))
                    .bg(pal.bg_panel)
                    .border_1()
                    .border_color(pal.border)
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .on_mouse_down(MouseButton::Left, |_ev, _w, cx| {
                        cx.stop_propagation();
                    })
                    .on_mouse_down(MouseButton::Right, |_ev, _w, cx| {
                        cx.stop_propagation();
                    })
                    .child(
                        div()
                            .px(px(8.0))
                            .py(px(3.0))
                            .text_size(px((ui_fs - 1.5).max(10.0)))
                            .text_color(pal.text_muted)
                            .child(t(locale, TextKey::CtxSendTo)),
                    );

                if targets.is_empty() {
                    card = card.child(
                        div()
                            .px(px(8.0))
                            .py(px(6.0))
                            .text_size(px(ui_fs - 0.5))
                            .text_color(pal.text_muted)
                            .child(t(locale, TextKey::SendToEmpty)),
                    );
                } else {
                    for (idx, tgt) in targets.into_iter().enumerate() {
                        let paths_c = paths.clone();
                        let label = tgt.display_name.clone();
                        let icon = match tgt.kind {
                            rc_platform::SendToKind::CompressedFolder => IconName::FileArchive,
                            rc_platform::SendToKind::DesktopShortcut => IconName::ExternalLink,
                            rc_platform::SendToKind::DocumentsFolder => IconName::Folder,
                            _ => IconName::ArrowRight,
                        };
                        card = card.child(
                            div()
                                .id(SharedString::from(format!("sendto-item-{idx}")))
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
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _ev, window, cx| {
                                        let p = paths_c.clone();
                                        let t_item = tgt.clone();
                                        this.close_modal(window, cx);
                                        this.invoke_sendto_item(pane, p, t_item);
                                        cx.notify();
                                    }),
                                )
                                .child(
                                    Icon::new(icon)
                                        .flex_shrink_0()
                                        .size(px((ui_fs + 1.0).max(12.0)))
                                        .text_color(pal.text_secondary),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .child(SharedString::from(label)),
                                ),
                        );
                    }
                }

                card = card.child(ctx_divider(pal)).child(ctx_menu_item(
                    "sendto-open-folder",
                    Some(IconName::FolderOpen),
                    t(locale, TextKey::SendToOpenFolder),
                    None,
                    false,
                    ui_fs,
                    pal,
                    cx.listener(|this, _ev, window, cx| {
                        this.close_modal(window, cx);
                        this.open_sendto_folder();
                        cx.notify();
                    }),
                ));

                Some(
                    div()
                        .absolute()
                        .inset_0()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _ev, window, cx| {
                                this.close_modal(window, cx);
                                cx.notify();
                            }),
                        )
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(|this, _ev, window, cx| {
                                this.close_modal(window, cx);
                                cx.notify();
                            }),
                        )
                        .child(card),
                )
            }
            ActiveModal::LayoutPicker { position } => {
                let locale = self.config.locale;
                let ui_fs = self.config.ui_font_size;
                let vp = window.viewport_size();
                let menu_w = 228.0_f32;
                let menu_h = 248.0_f32;
                let x = f32::from(position.x)
                    .min(f32::from(vp.width) - menu_w - 8.0)
                    .max(8.0);
                let y = (f32::from(position.y) + 12.0)
                    .min(f32::from(vp.height) - menu_h - 8.0)
                    .max(8.0);
                let is_max = self.model.maximized.is_some();
                let cur_preset = self.model.preset;
                let presets = [
                    (
                        "lp-col2",
                        rc_core::LayoutPreset::DualColumns,
                        TextKey::LayoutDualColumns,
                    ),
                    (
                        "lp-row2",
                        rc_core::LayoutPreset::DualRows,
                        TextKey::LayoutDualRows,
                    ),
                    (
                        "lp-t2b1",
                        rc_core::LayoutPreset::Top2Bottom1,
                        TextKey::LayoutTop2Bottom1,
                    ),
                    (
                        "lp-t1b2",
                        rc_core::LayoutPreset::Top1Bottom2,
                        TextKey::LayoutTop1Bottom2,
                    ),
                    ("lp-quad", rc_core::LayoutPreset::Quad, TextKey::LayoutQuad),
                ];

                let mini_cell = |border: gpui::Hsla, fill: gpui::Hsla| {
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .min_h(px(0.0))
                        .rounded(px(1.5))
                        .border_1()
                        .border_color(border)
                        .bg(fill)
                };
                let render_mini_layout = |preset: rc_core::LayoutPreset, selected: bool| {
                    let border = if selected { pal.accent } else { pal.text_muted };
                    let fill = if selected {
                        pal.bg_button_active
                    } else {
                        pal.bg_window
                    };
                    let outer = div()
                        .w(px(22.0))
                        .h(px(14.0))
                        .flex_shrink_0()
                        .flex()
                        .gap(px(1.5));
                    match preset {
                        rc_core::LayoutPreset::DualColumns => outer
                            .flex_row()
                            .child(mini_cell(border, fill))
                            .child(mini_cell(border, fill)),
                        rc_core::LayoutPreset::DualRows => outer
                            .flex_col()
                            .child(mini_cell(border, fill))
                            .child(mini_cell(border, fill)),
                        rc_core::LayoutPreset::Top2Bottom1 => outer
                            .flex_col()
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .flex_1()
                                    .gap(px(1.5))
                                    .child(mini_cell(border, fill))
                                    .child(mini_cell(border, fill)),
                            )
                            .child(mini_cell(border, fill)),
                        rc_core::LayoutPreset::Top1Bottom2 => {
                            outer.flex_col().child(mini_cell(border, fill)).child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .flex_1()
                                    .gap(px(1.5))
                                    .child(mini_cell(border, fill))
                                    .child(mini_cell(border, fill)),
                            )
                        }
                        rc_core::LayoutPreset::Quad => outer
                            .flex_col()
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .flex_1()
                                    .gap(px(1.5))
                                    .child(mini_cell(border, fill))
                                    .child(mini_cell(border, fill)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .flex_1()
                                    .gap(px(1.5))
                                    .child(mini_cell(border, fill))
                                    .child(mini_cell(border, fill)),
                            ),
                    }
                };

                let mut card = div()
                    .id("layout-picker-card")
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .w(px(menu_w))
                    .p(px(4.0))
                    .rounded(px(6.0))
                    .bg(pal.bg_header)
                    .border_1()
                    .border_color(pal.border)
                    .flex()
                    .flex_col()
                    .gap(px(1.0))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation());

                for (id, preset, label_key) in presets {
                    let selected = !is_max && cur_preset == preset;
                    card = card.child(
                        div()
                            .id(SharedString::from(id))
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .px(px(8.0))
                            .py(px(5.0))
                            .rounded(px(4.0))
                            .bg(if selected {
                                pal.bg_button_active
                            } else {
                                gpui::transparent_black()
                            })
                            .hover(|s| s.bg(pal.bg_row_hover))
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _ev, window, cx| {
                                    this.apply_layout_preset(preset);
                                    this.close_modal(window, cx);
                                    cx.notify();
                                }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(render_mini_layout(preset, selected))
                                    .child(
                                        div()
                                            .text_size(px(ui_fs))
                                            .text_color(if selected {
                                                pal.accent
                                            } else {
                                                pal.text_primary
                                            })
                                            .child(t(locale, label_key)),
                                    ),
                            )
                            .when(selected, |d| {
                                d.child(
                                    Icon::new(IconName::Check)
                                        .size(px(13.0))
                                        .text_color(pal.accent),
                                )
                            }),
                    );
                }

                let max_label = if is_max {
                    t(locale, TextKey::LayoutRestoreSplit)
                } else {
                    t(locale, TextKey::LayoutMaximizePane)
                };
                let max_shortcut = if cfg!(target_os = "macos") {
                    "⌘⇧M"
                } else {
                    "Ctrl+Shift+M"
                };
                card = card.child(ctx_divider(pal)).child(ctx_menu_item(
                    "lp-toggle-max",
                    Some(if is_max {
                        IconName::Minimize
                    } else {
                        IconName::Maximize
                    }),
                    max_label,
                    Some(SharedString::from(max_shortcut)),
                    is_max,
                    ui_fs,
                    pal,
                    cx.listener(|this, _ev, window, cx| {
                        let active = this.model.active;
                        this.model.toggle_maximize(active);
                        this.persist_state();
                        this.close_modal(window, cx);
                        cx.notify();
                    }),
                ));

                Some(
                    div()
                        .absolute()
                        .inset_0()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _ev, window, cx| {
                                this.close_modal(window, cx);
                                cx.notify();
                            }),
                        )
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(|this, _ev, window, cx| {
                                this.close_modal(window, cx);
                                cx.notify();
                            }),
                        )
                        .child(card),
                )
            }
        }
    }
}
