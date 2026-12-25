//! The window panel (translucent, slightly rounded) and the search box.

use egui::{Context, CornerRadius, Frame, Id, Margin, Response, Stroke, TextEdit, Ui};

use super::theme::{Theme, PANEL_RADIUS};

/// Inner padding of the panel in logical pixels.
const PANEL_MARGIN: i8 = 14;
/// Height of the search box.
const SEARCH_HEIGHT: f32 = 34.0;

/// Namespace for drawing the window panel.
pub struct Panel;

impl Panel {
    /// Draws the panel filling the whole surface and runs `contents` inside it.
    pub fn show(self, ctx: &Context, theme: &Theme, contents: impl FnOnce(&mut Ui)) {
        let frame = Frame::new()
            .fill(theme.panel)
            .stroke(Stroke::new(1.0_f32, theme.line))
            .corner_radius(CornerRadius::same(PANEL_RADIUS))
            .inner_margin(Margin::same(PANEL_MARGIN));
        egui::CentralPanel::default()
            .frame(frame)
            .show(ctx, |ui| contents(ui));
    }
}

/// Draws the full-width search box. `id` must stay stable between frames.
pub fn search_box(ui: &mut Ui, id: Id, text: &mut String, hint: &str) -> Response {
    ui.add_sized(
        [ui.available_width(), SEARCH_HEIGHT],
        TextEdit::singleline(text).id(id).hint_text(hint),
    )
}
