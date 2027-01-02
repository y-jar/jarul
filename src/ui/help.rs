//! The reference screen shown by `:help`, `:?` and `?` in normal mode.

use egui::{FontId, RichText, Ui};

use super::theme::Theme;
use crate::commands::{COMMANDS, PREFIX};

/// One row of the key-binding table: keys on the left, effect on the right.
struct Binding {
    keys: &'static str,
    effect: &'static str,
}

const BINDINGS: &[Binding] = &[
    Binding {
        keys: "type",
        effect: "filter applications",
    },
    Binding {
        keys: "Arrows, Home, End",
        effect: "move the selection",
    },
    Binding {
        keys: "Enter",
        effect: "launch the selected application",
    },
    Binding {
        keys: "Shift+Enter, right-click",
        effect: "favorite or unfavorite (star)",
    },
    Binding {
        keys: "Drag a favorite",
        effect: "reorder favorites in the grid",
    },
    Binding {
        keys: "Esc",
        effect: "close (vim: leave typing mode first)",
    },
    Binding {
        keys: ":",
        effect: "start a command (see below)",
    },
];

/// Extra bindings that only exist with `vim-bindings = true`.
const VIM_BINDINGS: &[Binding] = &[
    Binding {
        keys: "Esc",
        effect: "typing mode to normal mode; Esc again closes",
    },
    Binding {
        keys: "h j k l",
        effect: "move left, down, up, right",
    },
    Binding {
        keys: "gg, G",
        effect: "first, last",
    },
    Binding {
        keys: "f",
        effect: "favorite or unfavorite",
    },
    Binding {
        keys: "i, /",
        effect: "back to typing (/ clears the search)",
    },
    Binding {
        keys: ":",
        effect: "start a command",
    },
    Binding {
        keys: "?",
        effect: "this help",
    },
    Binding {
        keys: "q",
        effect: "close",
    },
];

fn heading(ui: &mut Ui, theme: &Theme, text: &str) {
    ui.add_space(6.0);
    ui.label(
        RichText::new(text)
            .font(FontId::proportional(12.0))
            .color(theme.accent),
    );
}

fn row(ui: &mut Ui, theme: &Theme, keys: &str, effect: &str) {
    ui.horizontal(|ui| {
        ui.add_sized(
            [190.0, 16.0],
            egui::Label::new(
                RichText::new(keys)
                    .font(FontId::monospace(12.0))
                    .color(theme.text),
            ),
        );
        ui.label(
            RichText::new(effect)
                .font(FontId::proportional(12.0))
                .color(theme.muted),
        );
    });
}

/// Draws the help screen. `vim` adds the modal bindings section.
pub fn show(ui: &mut Ui, theme: &Theme, vim: bool) {
    heading(ui, theme, "Keys");
    for binding in BINDINGS {
        row(ui, theme, binding.keys, binding.effect);
    }

    if vim {
        heading(ui, theme, "Vim normal mode");
        for binding in VIM_BINDINGS {
            row(ui, theme, binding.keys, binding.effect);
        }
    }

    heading(ui, theme, "Commands");
    for spec in COMMANDS {
        row(ui, theme, &format!("{PREFIX}{}", spec.usage), spec.summary);
    }

    ui.add_space(10.0);
    ui.label(
        RichText::new("Esc or Enter to go back")
            .font(FontId::proportional(11.0))
            .color(theme.muted),
    );
}
