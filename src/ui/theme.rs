//! Translucent colors derived from a [`Palette`], shared by launcher and dmenu.
//!
//! The palette stores opaque RGB. A `Theme` applies the user's `opacity` so the
//! panel is see-through (and so compositor blur shows through).
//! Tiles are a little more opaque than the panel so text stays readable.

use egui::{Color32, CornerRadius, Stroke, Visuals};

use crate::palette::Palette;

/// Corner radius, in logical pixels, of the main panel (almost square).
pub const PANEL_RADIUS: u8 = 3;
/// Corner radius of tiles, rows and buttons.
pub const TILE_RADIUS: u8 = 3;

#[derive(Clone, Copy, Debug)]
pub struct Theme {
    pub panel: Color32,
    pub tile: Color32,
    pub tile_selected: Color32,
    pub line: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub accent: Color32,
}

/// Converts opaque RGB plus an alpha in `0.0..=1.0` to a `Color32`.
fn with_alpha(rgb: [u8; 3], alpha: f32) -> Color32 {
    let a = (alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
    Color32::from_rgba_unmultiplied(rgb[0], rgb[1], rgb[2], a)
}

fn opaque(rgb: [u8; 3]) -> Color32 {
    Color32::from_rgb(rgb[0], rgb[1], rgb[2])
}

impl Theme {
    /// Builds a theme. `opacity` is the panel opacity (`0.0..=1.0`).
    pub fn new(palette: Palette, opacity: f32) -> Theme {
        Theme {
            panel: with_alpha(palette.bg, opacity),
            tile: with_alpha(palette.surface, opacity + 0.12),
            tile_selected: with_alpha(palette.surface_raised, opacity + 0.25),
            line: opaque(palette.line),
            text: opaque(palette.text),
            muted: opaque(palette.text_muted),
            accent: opaque(palette.accent),
        }
    }

    /// Installs matching egui visuals (text box, widgets) on `ctx`.
    ///
    /// Call once at startup: the theme never changes while the launcher runs.
    pub fn apply(&self, ctx: &egui::Context) {
        let radius = CornerRadius::same(TILE_RADIUS);
        let mut visuals = Visuals::dark();
        visuals.panel_fill = self.panel;
        visuals.window_fill = self.tile;
        visuals.extreme_bg_color = self.tile;
        visuals.faint_bg_color = self.panel;
        visuals.override_text_color = Some(self.text);
        visuals.selection.bg_fill = self.tile_selected;
        visuals.selection.stroke = Stroke::new(1.0_f32, self.accent);
        visuals.widgets.noninteractive.bg_fill = self.tile;
        for widget in [
            &mut visuals.widgets.inactive,
            &mut visuals.widgets.hovered,
            &mut visuals.widgets.active,
        ] {
            widget.bg_fill = self.tile_selected;
            widget.corner_radius = radius;
        }
        visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, self.muted);
        ctx.set_visuals(visuals);
        // Animations (notably the floating scrollbar hover fade) can keep
        // requesting repaints and burn CPU while idle; the launcher uses
        // immediate state changes instead.
        ctx.style_mut(|style| style.animation_time = 0.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::palette;

    #[test]
    fn panel_alpha_follows_opacity() {
        let theme = Theme::new(palette::fallback(), 0.5);
        assert_eq!(theme.panel.a(), 128);
    }

    #[test]
    fn tiles_are_more_opaque_than_panel_and_clamped() {
        let theme = Theme::new(palette::fallback(), 0.95);
        assert!(theme.tile.a() >= theme.panel.a());
        assert_eq!(theme.tile_selected.a(), 255);
    }

    #[test]
    fn zero_opacity_panel_is_fully_clear() {
        let theme = Theme::new(palette::fallback(), 0.0);
        assert_eq!(theme.panel.a(), 0);
    }
}
