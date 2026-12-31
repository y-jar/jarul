//! `jarul --dmenu`: filter lines from stdin, print the chosen line to stdout.
//!
//! Exit code 0 means a line was chosen; 1 means the user cancelled (Esc).
//! No state or cache files are written in this mode.

use std::io::Read;

use egui::{Context, FontId, Id, RichText, Vec2};

use crate::config::{Config, Weights};
use crate::matcher::Scorer;
use crate::nav::{self, Move};
use crate::overlay::{Control, Ui};
use crate::palette;
use crate::ui::panel::{search_box, Panel};
use crate::ui::theme::Theme;
use crate::ui::tile::{tile, Tile, TileKind, TEXT_ROW_HEIGHT};
use crate::vim::{Action, Mode, Vim};

const SEARCH_ID: &str = "dmenu-query";

pub struct Dmenu {
    options: Vec<String>,
    scorer: Scorer,
    theme: Theme,
    vim: Vim,
    blur: bool,
    close_animation: bool,
    scroll_speed: f32,

    query: String,
    last_query: String,
    /// Indices into `options`, best match first.
    filtered: Vec<usize>,
    selected: usize,
    scroll_to_selection: bool,
    themed: bool,
    focus_search: bool,
}

impl Dmenu {
    pub fn new(options: Vec<String>) -> Dmenu {
        // dmenu mode uses the static palette so it starts instantly and never
        // reads wallpapers; only the user's visual settings are honored.
        let config = Config::load();
        let theme = Theme::new(palette::fallback(), config.opacity);
        let mut dmenu = Dmenu {
            options,
            scorer: Scorer::new(Weights::default()),
            theme,
            vim: Vim::new(config.vim_bindings),
            blur: config.blur,
            close_animation: config.close_animation,
            scroll_speed: config.scroll_speed,
            query: String::new(),
            last_query: String::new(),
            filtered: Vec::new(),
            selected: 0,
            scroll_to_selection: false,
            themed: false,
            focus_search: true,
        };
        dmenu.refresh();
        dmenu
    }

    /// Constructs dmenu from fixed data for deterministic render tests.
    #[cfg(test)]
    pub(crate) fn fixture(options: Vec<String>, config: Config, theme: Theme) -> Dmenu {
        let mut dmenu = Dmenu {
            options,
            scorer: Scorer::new(Weights::default()),
            theme,
            vim: Vim::new(config.vim_bindings),
            blur: config.blur,
            close_animation: config.close_animation,
            scroll_speed: config.scroll_speed,
            query: String::new(),
            last_query: String::new(),
            filtered: Vec::new(),
            selected: 0,
            scroll_to_selection: false,
            themed: false,
            focus_search: true,
        };
        dmenu.refresh();
        dmenu
    }

    /// Rebuilds `filtered` from the query (all options when empty).
    fn refresh(&mut self) {
        let query = self.query.trim().to_owned();
        self.filtered = if query.is_empty() {
            (0..self.options.len()).collect()
        } else {
            let mut scored: Vec<(usize, f64)> = Vec::new();
            for (index, option) in self.options.iter().enumerate() {
                let score = self.scorer.score_text(option, &query);
                if score > 0.0 {
                    scored.push((index, score));
                }
            }
            scored.sort_by(|a, b| b.1.total_cmp(&a.1));
            scored.into_iter().map(|(index, _)| index).collect()
        };
        self.last_query = self.query.clone();
    }

    fn move_selection(&mut self, movement: Move) {
        let new = nav::step(self.selected, self.filtered.len(), 1, movement);
        if new != self.selected {
            self.selected = new;
            self.scroll_to_selection = true;
        }
    }

    /// Prints the option at `option_index` and closes with success.
    fn choose(&self, option_index: usize, ctl: &mut Control) {
        println!("{}", self.options[option_index]);
        ctl.close_with(0);
    }

    fn handle_keys(&mut self, ctx: &Context, ctl: &mut Control) {
        let (escape, enter, up, down, home, end) = ctx.input(|i| {
            use egui::Key::*;
            (
                i.key_pressed(Escape),
                i.key_pressed(Enter),
                i.key_pressed(ArrowUp),
                i.key_pressed(ArrowDown),
                i.key_pressed(Home),
                i.key_pressed(End),
            )
        });

        // In normal mode typed characters are commands, not search text.
        let typed: Vec<char> = if self.vim.mode() == Mode::Normal {
            ctx.input_mut(|i| {
                let chars = i
                    .events
                    .iter()
                    .filter_map(|event| match event {
                        egui::Event::Text(text) => Some(text.chars().collect::<Vec<_>>()),
                        _ => None,
                    })
                    .flatten()
                    .collect();
                i.events
                    .retain(|event| !matches!(event, egui::Event::Text(_)));
                chars
            })
        } else {
            Vec::new()
        };

        if escape {
            let action = self.vim.on_escape();
            self.apply_action(action, ctl);
            if self.vim.mode() == Mode::Normal {
                ctx.memory_mut(|m| m.surrender_focus(Id::new(SEARCH_ID)));
            }
        }
        for ch in typed {
            let action = self.vim.on_char(ch);
            self.apply_action(action, ctl);
        }

        if enter {
            if let Some(&index) = self.filtered.get(self.selected) {
                self.choose(index, ctl);
            }
        }
        if up {
            self.move_selection(Move::Up);
        }
        if down {
            self.move_selection(Move::Down);
        }
        if home && self.query.is_empty() {
            self.move_selection(Move::First);
        }
        if end && self.query.is_empty() {
            self.move_selection(Move::Last);
        }
    }

    /// Applies a vim action. Favorites, commands and help do not exist in dmenu mode.
    fn apply_action(&mut self, action: Action, ctl: &mut Control) {
        match action {
            Action::Move(movement) => self.move_selection(movement),
            Action::EnterInsert { clear } => {
                if clear {
                    self.query.clear();
                }
                self.focus_search = true;
            }
            Action::Close => ctl.close(),
            Action::None
            | Action::ToggleFavorite
            | Action::EnterCommand
            | Action::ShowHelp
            | Action::EnterReorderMode => {}
        }
    }
}

impl Ui for Dmenu {
    fn exit_code_on_close(&self) -> i32 {
        1
    }

    fn wants_compositor_blur(&self) -> bool {
        self.blur
    }

    fn scroll_speed(&self) -> f32 {
        self.scroll_speed
    }

    fn wants_close_animation(&self) -> bool {
        self.close_animation
    }

    fn update(&mut self, ctx: &Context, ctl: &mut Control) {
        if !self.themed {
            self.theme.apply(ctx);
            self.themed = true;
        }

        self.handle_keys(ctx, ctl);
        if self.query != self.last_query {
            self.selected = 0;
            self.scroll_to_selection = true;
            self.refresh();
        }

        let theme = self.theme;
        let search_id = Id::new(SEARCH_ID);
        let typing = self.vim.mode() == Mode::Insert;
        let mut chosen = None;

        Panel.show(ctx, &theme, |ui| {
            let search = search_box(ui, search_id, &mut self.query, "Filter");
            if search.clicked() {
                self.vim.enter_insert();
            }
            if typing && self.focus_search {
                search.request_focus();
            }
            self.focus_search = false;
            ctl.cursor_rect = Some(search.rect);
            ui.add_space(10.0);

            egui::ScrollArea::vertical()
                .id_salt("dmenu-scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if self.filtered.is_empty() {
                        ui.vertical_centered(|ui| {
                            ui.label(
                                RichText::new("No matches")
                                    .font(FontId::proportional(14.0))
                                    .color(theme.muted),
                            );
                        });
                        return;
                    }
                    for (position, &option_index) in self.filtered.iter().enumerate() {
                        let content = Tile {
                            name: &self.options[option_index],
                            detail: None,
                            value: None,
                            icon: None,
                            selected: position == self.selected,
                            favorite: false,
                            accent: theme.accent,
                        };
                        let size = Vec2::new(ui.available_width(), TEXT_ROW_HEIGHT);
                        let response = tile(
                            ui,
                            TileKind::Text,
                            size,
                            &theme,
                            &content,
                            egui::Sense::click(),
                        );
                        if response.clicked() {
                            chosen = Some(option_index);
                        }
                        if content.selected && self.scroll_to_selection {
                            self.scroll_to_selection = false;
                            response.scroll_to_me(None);
                        }
                    }
                });
        });

        if typing {
            ctx.memory_mut(|m| m.request_focus(search_id));
        }
        if let Some(index) = chosen {
            self.choose(index, ctl);
        }
    }
}

/// Reads newline-separated options from stdin, skipping empty lines.
pub fn read_stdin() -> Vec<String> {
    let mut input = String::new();
    if std::io::stdin().read_to_string(&mut input).is_err() {
        return Vec::new();
    }
    parse_options(&input)
}

/// Splits raw input into options, dropping empty lines.
fn parse_options(input: &str) -> Vec<String> {
    input
        .lines()
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_options_skips_empty_lines() {
        assert_eq!(parse_options("a\n\nb\n"), vec!["a", "b"]);
    }

    #[test]
    fn parse_options_of_nothing_is_empty() {
        assert!(parse_options("").is_empty());
    }
}
