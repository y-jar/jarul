//! The single painter for everything selectable in a results area.
//!
//! The launcher used to paint grid tiles, list rows and the pinned strip with
//! three near-identical blocks of code. They are now one function, [`tile`],
//! parameterised by [`TileKind`].

use egui::{Align2, Color32, FontId, Pos2, Rect, Response, Sense, TextureId, Ui, Vec2};

use super::theme::{Theme, TILE_RADIUS};

/// Height of one grid tile in logical pixels.
pub const GRID_TILE_HEIGHT: f32 = 92.0;
/// Height of one list row.
pub const ROW_HEIGHT: f32 = 44.0;
/// Height of one text-only row (dmenu).
pub const TEXT_ROW_HEIGHT: f32 = 32.0;

const GRID_ICON: f32 = 48.0;
const ROW_ICON: f32 = 32.0;
const BADGE_FONT: f32 = 12.0;

/// How much of the item's accent shows in a selected tile (0..=1).
const SELECTED_TINT: f32 = 0.38;
/// How much of the accent shows in a hovered tile.
const HOVER_TINT: f32 = 0.18;

/// Mixes `amount` (0..=1) of `accent` into `base`, keeping `base`'s alpha.
///
/// `Color32` stores premultiplied alpha, so both colors are converted to plain
/// RGBA before mixing and converted back after.
pub fn tint(base: Color32, accent: Color32, amount: f32) -> Color32 {
    let [base_r, base_g, base_b, alpha] = base.to_srgba_unmultiplied();
    let [accent_r, accent_g, accent_b, _] = accent.to_srgba_unmultiplied();
    let mix = |from: u8, to: u8| {
        (f32::from(from) * (1.0 - amount) + f32::from(to) * amount).round() as u8
    };
    Color32::from_rgba_unmultiplied(
        mix(base_r, accent_r),
        mix(base_g, accent_g),
        mix(base_b, accent_b),
        alpha,
    )
}

/// Which visual form a tile takes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TileKind {
    /// Square-ish tile: icon on top, centered name below.
    Grid,
    /// Full-width row: icon left, `name · detail` beside it.
    Row,
    /// Full-width row with text only (no icon column).
    Text,
}

/// What to show inside a tile.
pub struct Tile<'a> {
    pub name: &'a str,
    /// Secondary text (e.g. the generic name), shown in rows only.
    pub detail: Option<&'a str>,
    /// Live widget value, shown under grid labels and beside row labels.
    pub value: Option<&'a str>,
    pub icon: Option<TextureId>,
    pub selected: bool,
    pub favorite: bool,
    /// Highlight tint for this item (its icon's color, or the theme accent).
    pub accent: Color32,
}

/// Shortens `text` to at most `max` characters, ending with `…` when cut.
pub fn truncate(text: &str, max: usize) -> String {
    let mut out: String = text.chars().take(max).collect();
    if text.chars().count() > max {
        out.push('…');
    }
    out
}

/// Allocates `size`, paints the tile and returns its response.
///
/// `sense` decides what the tile reacts to: `click` for launch/favorite, or
/// `click_and_drag` for the continuous favorites group. The caller decides what clicks mean
/// and whether to scroll the response into view.
pub fn tile(
    ui: &mut Ui,
    kind: TileKind,
    size: Vec2,
    theme: &Theme,
    content: &Tile,
    sense: Sense,
) -> Response {
    let (rect, response) = ui.allocate_exact_size(size, sense);
    if !ui.is_rect_visible(rect) {
        return response;
    }

    let painter = ui.painter();
    let radius = f32::from(TILE_RADIUS);
    // The highlight is a tint of the item's own accent: no outline.
    let fill = if content.selected {
        tint(theme.tile_selected, content.accent, SELECTED_TINT)
    } else if response.hovered() {
        tint(theme.tile_selected, content.accent, HOVER_TINT)
    } else {
        theme.tile
    };
    painter.rect_filled(rect, radius, fill);

    match kind {
        TileKind::Grid => paint_grid_contents(ui, rect, theme, content),
        TileKind::Row => paint_row_contents(ui, rect, theme, content),
        TileKind::Text => {
            painter.text(
                Pos2::new(rect.left() + 10.0, rect.center().y),
                Align2::LEFT_CENTER,
                truncate(content.name, 80),
                FontId::proportional(13.0),
                theme.text,
            );
        }
    }

    if content.favorite {
        painter.text(
            Pos2::new(rect.right() - 6.0, rect.top() + 4.0),
            Align2::RIGHT_TOP,
            "★",
            FontId::proportional(BADGE_FONT),
            theme.accent,
        );
    }
    response
}

fn paint_icon(ui: &Ui, icon: Option<TextureId>, icon_rect: Rect) {
    if let Some(texture) = icon {
        ui.painter().image(
            texture,
            icon_rect,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            egui::Color32::WHITE,
        );
    }
}

fn paint_grid_contents(ui: &Ui, rect: Rect, theme: &Theme, content: &Tile) {
    let icon_rect = Rect::from_center_size(
        Pos2::new(rect.center().x, rect.top() + GRID_ICON / 2.0 + 6.0),
        Vec2::splat(GRID_ICON),
    );
    paint_icon(ui, content.icon, icon_rect);

    // Roughly 7 logical pixels per character at the 11pt label size.
    let max_chars = ((rect.width() - 8.0) / 7.0).max(4.0) as usize;
    ui.painter().text(
        Pos2::new(rect.center().x, icon_rect.bottom() + 12.0),
        Align2::CENTER_CENTER,
        truncate(content.name, max_chars),
        FontId::proportional(11.0),
        theme.text,
    );
    if let Some(value) = content.value {
        ui.painter().text(
            Pos2::new(rect.center().x, icon_rect.bottom() + 27.0),
            Align2::CENTER_CENTER,
            truncate(value, max_chars),
            FontId::proportional(10.0),
            theme.muted,
        );
    }
}

fn paint_row_contents(ui: &Ui, rect: Rect, theme: &Theme, content: &Tile) {
    let icon_rect = Rect::from_center_size(
        Pos2::new(rect.left() + 26.0, rect.center().y),
        Vec2::splat(ROW_ICON),
    );
    paint_icon(ui, content.icon, icon_rect);

    let mut label = content.name.to_owned();
    if let Some(detail) = content.detail {
        label.push_str(" · ");
        label.push_str(detail);
    }
    if let Some(value) = content.value {
        label.push_str(" · ");
        label.push_str(value);
    }
    ui.painter().text(
        Pos2::new(rect.left() + 56.0, rect.center().y),
        Align2::LEFT_CENTER,
        truncate(&label, 60),
        FontId::proportional(13.0),
        theme.text,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tint_blends_toward_accent_and_keeps_alpha() {
        let base = Color32::from_rgba_unmultiplied(0, 0, 0, 200);
        let accent = Color32::from_rgb(200, 100, 0);
        let mixed = tint(base, accent, 0.5).to_srgba_unmultiplied();
        // Premultiplied storage may shift a channel by one unit.
        for (got, want) in mixed.iter().zip([100u8, 50, 0, 200]) {
            assert!(got.abs_diff(want) <= 1, "{mixed:?}");
        }
        assert_eq!(tint(base, accent, 0.0), base);
    }

    #[test]
    fn truncate_keeps_short_text() {
        assert_eq!(truncate("Anki", 14), "Anki");
    }

    #[test]
    fn truncate_cuts_and_marks_long_text() {
        assert_eq!(truncate("(the) Gnorp Apelogizer", 8), "(the) Gn…");
    }

    #[test]
    fn truncate_counts_chars_not_bytes() {
        assert_eq!(truncate("ééééé", 3), "ééé…");
    }
}
