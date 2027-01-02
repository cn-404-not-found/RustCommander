pub mod modals;
pub mod pane_view;
pub mod tc_features;
pub mod theme;
pub mod workspace_view;

pub use workspace_view::RustCommanderWorkspace;

pub fn init_ui(cx: &mut gpui::App) {
    gpui_component::init(cx);
    pane_view::init_pane_helpers(cx);
}
