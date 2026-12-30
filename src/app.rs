//! The application launcher: desktop entries, search, favorites, `:` commands.
//!
//! # Frame flow
//!
//! Each frame [`App::update`] does, in order:
//!
//! 1. read keys ([`App::handle_keys`]), which may change selection, mode or
//!    launch something;
//! 2. rebuild the visible list if the search text changed ([`App::refresh_if_query_changed`]);
//! 3. draw the panel: search box, then help screen, command hints or results.
//!
//! Mouse clicks are collected as a [`Click`] while drawing and applied after
//! the drawing closure returns, because drawing borrows the app's fields.
//!
//! # Visible list
//!
//! With an empty search the list is favorites (in the order they were added)
//! followed by every other app alphabetically. With a search it is the ranked
//! matches. Favorites are drawn with a star in both cases, and are part of the
//! same grid so they can be reached with the keyboard.

use egui::{Context, FontId, Id, RichText, Vec2};

use crate::commands::{self, Command};
use crate::config::{Config, Layout};
use crate::entries::Entry;
use crate::icons::IconCache;
use crate::matcher::{rank, Scorer};
use crate::nav::{self, Move};
use crate::overlay::{Control, Ui};
use crate::palette::{self, Palette};
use crate::state::State;
use crate::ui::help;
use crate::ui::panel::{search_box, Panel};
use crate::ui::theme::Theme;
use crate::ui::tile::{tile, Tile, TileKind, GRID_TILE_HEIGHT, ROW_HEIGHT};
use crate::vim::{Action, Mode, Vim};

/// Horizontal and vertical gap between tiles.
const TILE_GAP: f32 = 8.0;
/// Narrowest a grid tile may get before it stops shrinking.
const MIN_TILE_WIDTH: f32 = 48.0;
/// Id of the search text box (focus is managed by id).
const SEARCH_ID: &str = "query";

/// Width of one grid tile so that `columns` tiles plus gaps exactly fill `available`.
fn grid_tile_width(available: f32, columns: usize) -> f32 {
    let gaps = TILE_GAP * (columns as f32 - 1.0);
    ((available - gaps) / columns as f32)
        .floor()
        .max(MIN_TILE_WIDTH)
}

/// Puts the text cursor of the search box after the last character.
fn move_cursor_to_end(ctx: &Context, id: Id, text: &str) {
    let mut state = egui::TextEdit::load_state(ctx, id).unwrap_or_default();
    let end = egui::text::CCursor::new(text.chars().count());
    state
        .cursor
        .set_char_range(Some(egui::text::CCursorRange::one(end)));
    state.store(ctx, id);
}

/// A mouse interaction collected while drawing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Click {
    Launch(usize),
    ToggleFavorite(usize),
}

pub struct App {
    config: Config,
    state: State,
    entries: Vec<Entry>,
    scorer: Scorer,
    theme: Theme,
    icons: IconCache,
    vim: Vim,

    /// Search box contents (may start with `:` for a command).
    query: String,
    /// Query that `visible` was last built from.
    last_query: String,
    /// Indices into `entries`, in display order.
    visible: Vec<usize>,
    /// Position within `visible`.
    selected: usize,
    scroll_to_selection: bool,

    show_help: bool,
    /// Feedback for the last command (usually an error).
    message: Option<String>,
    themed: bool,
    focus_search: bool,
    /// The query was replaced by code (command completion): put the text
    /// cursor after the last character on the next frame.
    cursor_to_end: bool,
}

impl App {
    pub fn new() -> App {
        let config = Config::load();
        let state = State::load();
        let entries = crate::entries::discover();
        let palette: Palette =
            palette::resolve(config.palette_mode, config.wallpaper_path.as_deref());
        let theme = Theme::new(palette, config.opacity);
        let icons = IconCache::new(config.icon_theme.clone());

        let mut app = App {
            scorer: Scorer::new(config.weights.clone()),
            vim: Vim::new(config.vim_bindings),
            config,
            state,
            entries,
            theme,
            icons,
            query: String::new(),
            last_query: String::new(),
            visible: Vec::new(),
            selected: 0,
            scroll_to_selection: false,
            show_help: false,
            message: None,
            themed: false,
            focus_search: true,
            cursor_to_end: false,
        };
        app.refresh();
        app
    }

    /// Constructs an app from fixed data for deterministic render tests.
    #[cfg(test)]
    pub(crate) fn fixture(
        config: Config,
        state: State,
        entries: Vec<Entry>,
        theme: Theme,
        icons: IconCache,
    ) -> App {
        let mut app = App {
            scorer: Scorer::new(config.weights.clone()),
            vim: Vim::new(config.vim_bindings),
            config,
            state,
            entries,
            theme,
            icons,
            query: String::new(),
            last_query: String::new(),
            visible: Vec::new(),
            selected: 0,
            scroll_to_selection: false,
            show_help: false,
            message: None,
            themed: false,
            focus_search: true,
            cursor_to_end: false,
        };
        app.refresh();
        app
    }

    #[cfg(test)]
    pub(crate) fn set_query_for_test(&mut self, query: &str) {
        self.query = query.to_owned();
        self.selected = 0;
        self.scroll_to_selection = true;
        self.message = None;
        self.refresh();
    }

    #[cfg(test)]
    pub(crate) fn set_selected_for_test(&mut self, selected: usize) {
        self.selected = selected.min(self.visible.len().saturating_sub(1));
        self.scroll_to_selection = true;
    }

    #[cfg(test)]
    pub(crate) fn set_help_for_test(&mut self, show_help: bool) {
        self.show_help = show_help;
    }

    // ---------------------------------------------------------------- list

    /// Tiles per row for the current layout.
    fn columns(&self) -> usize {
        match self.config.layout {
            Layout::Grid => self.config.grid_columns as usize,
            Layout::List => 1,
        }
    }

    /// Rebuilds `visible` from `query` without touching the selection.
    fn refresh(&mut self) {
        let query = self.query.trim();
        self.visible = if commands::is_command(query) {
            Vec::new()
        } else if query.is_empty() {
            self.default_order()
        } else {
            let state = &self.state;
            rank(
                &mut self.scorer,
                &self.entries,
                query,
                |id| state.usage(id),
                self.config.result_limit,
            )
        };
        self.last_query = self.query.clone();
        self.selected = self.selected.min(self.visible.len().saturating_sub(1));
    }

    /// Favorites first (in saved order), then everything else (already sorted by name).
    fn default_order(&self) -> Vec<usize> {
        let favorites = self
            .state
            .favorites()
            .iter()
            .filter_map(|id| self.entries.iter().position(|e| &e.id == id));
        let others =
            (0..self.entries.len()).filter(|&i| !self.state.is_favorite(&self.entries[i].id));
        favorites.chain(others).collect()
    }

    /// Rebuilds the list when the search text changed, resetting the selection.
    fn refresh_if_query_changed(&mut self) {
        if self.query != self.last_query {
            self.selected = 0;
            self.scroll_to_selection = true;
            self.message = None;
            self.refresh();
        }
    }

    fn selected_entry(&self) -> Option<usize> {
        self.visible.get(self.selected).copied()
    }

    fn move_selection(&mut self, movement: Move) {
        let new = nav::step(self.selected, self.visible.len(), self.columns(), movement);
        if new != self.selected {
            self.selected = new;
            self.scroll_to_selection = true;
        }
    }

    // ------------------------------------------------------------- actions

    /// Starts the entry's program and records the launch.
    ///
    /// Returns whether the launch succeeded; on failure the launcher stays
    /// open and shows the reason.
    fn launch(&mut self, entry_index: usize) -> bool {
        let entry = &self.entries[entry_index];
        match crate::launch::launch(entry) {
            Ok(()) => {
                self.state.bump(&entry.id);
                true
            }
            Err(reason) => {
                eprintln!("jarul: failed to launch {}: {reason}", entry.id);
                self.message = Some(format!("could not launch {}: {reason}", entry.name));
                false
            }
        }
    }

    /// Adds or removes a favorite, keeping the cursor on the same app.
    fn toggle_favorite(&mut self, entry_index: usize) {
        let id = self.entries[entry_index].id.clone();
        if self.state.is_favorite(&id) {
            self.state.unfavorite(&id);
        } else {
            self.state.favorite(&id);
        }
        self.refresh();
        if let Some(position) = self.visible.iter().position(|&i| i == entry_index) {
            self.selected = position;
        }
    }

    fn run_command(&mut self, command: Command, ctl: &mut Control) {
        match command {
            Command::Help => {
                self.show_help = true;
                self.query.clear();
            }
            Command::SetLayout(layout) => {
                self.config.layout = layout;
                self.finish_command();
            }
            Command::SetColumns(columns) => {
                self.config.grid_columns = columns;
                self.finish_command();
            }
            Command::ClearFavorites => {
                self.state.clear_favorites();
                self.finish_command();
            }
            Command::Quit => ctl.close(),
        }
    }

    /// Leaves command mode after a command succeeded.
    fn finish_command(&mut self) {
        self.query.clear();
        self.selected = 0;
        self.scroll_to_selection = true;
        self.refresh();
    }

    /// Runs the command line currently in the search box.
    fn submit_command(&mut self, ctl: &mut Control) {
        match commands::parse(self.query.trim()) {
            Some(Ok(command)) => self.run_command(command, ctl),
            Some(Err(error)) => self.message = Some(error.0),
            None => {}
        }
    }

    /// Launches the selected entry and closes the launcher on success.
    fn launch_selected(&mut self, ctl: &mut Control) {
        if let Some(entry_index) = self.selected_entry() {
            if self.launch(entry_index) {
                ctl.close_with(0);
            }
        }
    }

    // --------------------------------------------------------------- input

    /// Reads this frame's key presses and applies them.
    fn handle_keys(&mut self, ctx: &Context, ctl: &mut Control) {
        let (escape, enter, shift, up, down, left, right, home, end) = ctx.input(|i| {
            use egui::Key::*;
            (
                i.key_pressed(Escape),
                i.key_pressed(Enter),
                i.modifiers.shift,
                i.key_pressed(ArrowUp),
                i.key_pressed(ArrowDown),
                i.key_pressed(ArrowLeft),
                i.key_pressed(ArrowRight),
                i.key_pressed(Home),
                i.key_pressed(End),
            )
        });

        // Normal mode owns the typed characters; take them before the search
        // box can see them, so `j` is a move and not a letter in the query.
        // While help is open, swallow text too so the hidden query cannot
        // change behind it.
        let consume_text = self.show_help || self.vim.mode() == Mode::Normal;
        let typed: Vec<char> = if consume_text {
            let collect = !self.show_help;
            ctx.input_mut(|i| {
                let chars = if collect {
                    i.events
                        .iter()
                        .filter_map(|event| match event {
                            egui::Event::Text(text) => Some(text.chars().collect::<Vec<_>>()),
                            _ => None,
                        })
                        .flatten()
                        .collect()
                } else {
                    Vec::new()
                };
                i.events
                    .retain(|event| !matches!(event, egui::Event::Text(_)));
                chars
            })
        } else {
            Vec::new()
        };

        if self.show_help {
            if escape || enter {
                self.show_help = false;
                self.focus_search = true;
            }
            ctx.memory_mut(|m| m.surrender_focus(Id::new(SEARCH_ID)));
            return;
        }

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
            if commands::is_command(self.query.trim()) {
                self.enter_in_command_mode(ctl);
            } else if shift {
                if let Some(entry_index) = self.selected_entry() {
                    self.toggle_favorite(entry_index);
                }
            } else {
                self.launch_selected(ctl);
            }
        }

        if commands::is_command(self.query.trim()) {
            self.navigate_command_menu(ctx, up, down);
            return;
        }

        for (pressed, movement) in [
            (up, Move::Up),
            (down, Move::Down),
            (left, Move::Left),
            (right, Move::Right),
            (home, Move::First),
            (end, Move::Last),
        ] {
            // Left/Right/Home/End belong to the search box while typing.
            let owned_by_text = matches!(
                movement,
                Move::Left | Move::Right | Move::First | Move::Last
            ) && self.vim.mode() == Mode::Insert
                && !self.query.is_empty();
            if pressed && !owned_by_text {
                self.move_selection(movement);
            }
        }
    }

    /// The command menu entry currently highlighted, if any.
    fn highlighted_command(&self) -> Option<&'static commands::CommandSpec> {
        let suggestions = commands::suggestions(&self.query);
        suggestions
            .get(self.selected.min(suggestions.len().saturating_sub(1)))
            .copied()
    }

    /// Up/Down move through the command menu; Tab completes the highlighted one.
    fn navigate_command_menu(&mut self, ctx: &Context, up: bool, down: bool) {
        let count = commands::suggestions(&self.query).len();
        if count == 0 {
            return;
        }
        if down {
            self.selected = (self.selected + 1) % count;
        }
        if up {
            self.selected = (self.selected + count - 1) % count;
        }
        // Consume Tab so egui does not also move widget focus away from the box.
        let tab = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Tab));
        if tab {
            self.complete_highlighted_command();
        }
    }

    /// Replaces the typed command word with the highlighted menu entry.
    fn complete_highlighted_command(&mut self) {
        if let Some(spec) = self.highlighted_command() {
            self.query = commands::completion(spec);
            self.focus_search = true;
            self.cursor_to_end = true;
        }
    }

    /// Enter inside the command bar: finish a half-typed name from the menu,
    /// otherwise run the command.
    fn enter_in_command_mode(&mut self, ctl: &mut Control) {
        if commands::names_a_command(&self.query) {
            self.submit_command(ctl);
        } else if commands::suggestions(&self.query).is_empty() {
            self.submit_command(ctl); // shows the "unknown command" message
        } else {
            self.complete_highlighted_command();
            // Commands without arguments run straight away.
            if !self.query.ends_with(' ') {
                self.submit_command(ctl);
            }
        }
    }

    fn apply_action(&mut self, action: Action, ctl: &mut Control) {
        match action {
            Action::None => {}
            Action::Move(movement) => self.move_selection(movement),
            Action::ToggleFavorite => {
                if let Some(entry_index) = self.selected_entry() {
                    self.toggle_favorite(entry_index);
                }
            }
            Action::EnterInsert { clear } => {
                if clear {
                    self.query.clear();
                }
                self.focus_search = true;
            }
            Action::EnterCommand => {
                self.query = commands::PREFIX.to_string();
                self.focus_search = true;
            }
            Action::ShowHelp => self.show_help = true,
            Action::Close => ctl.close(),
        }
    }

    // ------------------------------------------------------------- drawing

    /// Draws the results (grid or list) and returns any mouse click.
    fn show_results(&mut self, ui: &mut egui::Ui, ctx: &Context) -> Option<Click> {
        let columns = self.columns();
        let layout = self.config.layout;
        let App {
            entries,
            visible,
            icons,
            theme,
            state,
            selected,
            scroll_to_selection,
            ..
        } = self;

        let mut click = None;
        ui.spacing_mut().item_spacing = Vec2::splat(TILE_GAP);

        let (kind, tile_width, tile_height) = match layout {
            Layout::Grid => {
                let width = grid_tile_width(ui.available_width(), columns);
                (TileKind::Grid, width, GRID_TILE_HEIGHT)
            }
            Layout::List => (TileKind::Row, ui.available_width(), ROW_HEIGHT),
        };

        let tile_size = Vec2::new(tile_width, tile_height);
        for (row_number, row) in visible.chunks(columns).enumerate() {
            ui.horizontal(|ui| {
                for (column, &entry_index) in row.iter().enumerate() {
                    let position = row_number * columns + column;
                    let entry = &entries[entry_index];
                    // Do not decode icons for tiles outside the scroll
                    // viewport; they would all be loaded on the first frame
                    // of an empty query and inflate memory.
                    let visible_tile =
                        ui.is_rect_visible(egui::Rect::from_min_size(ui.cursor().min, tile_size));
                    let icon_name = entry.icon.as_deref();
                    let (icon, accent) = if visible_tile {
                        let icon = icons.texture(ctx, icon_name).map(|texture| texture.id());
                        // Highlight with the icon's own vibe; colorless icons
                        // use the wallpaper/theme accent.
                        let accent = icons.accent(icon_name).unwrap_or(theme.accent);
                        (icon, accent)
                    } else {
                        (None, theme.accent)
                    };
                    let content = Tile {
                        name: &entry.name,
                        detail: entry.generic.as_deref(),
                        icon,
                        selected: position == *selected,
                        favorite: state.is_favorite(&entry.id),
                        accent,
                    };
                    let response = tile(ui, kind, tile_size, theme, &content);

                    if response.clicked() {
                        click = Some(Click::Launch(entry_index));
                    }
                    if response.secondary_clicked() {
                        click = Some(Click::ToggleFavorite(entry_index));
                    }
                    if content.selected && *scroll_to_selection {
                        *scroll_to_selection = false;
                        response.scroll_to_me(None);
                    }
                }
            });
        }
        click
    }

    /// Lists matching commands while the user types `:...`. The highlighted
    /// row is the one Tab or Enter would pick; rows can also be clicked.
    /// Returns the command clicked, if any.
    fn show_command_hints(&self, ui: &mut egui::Ui) -> Option<&'static commands::CommandSpec> {
        if let Some(message) = &self.message {
            ui.label(RichText::new(message).color(self.theme.accent));
            ui.add_space(6.0);
        }
        let suggestions = commands::suggestions(&self.query);
        let highlighted = self.selected.min(suggestions.len().saturating_sub(1));
        let mut clicked = None;
        for (position, spec) in suggestions.iter().enumerate() {
            let label = format!("{}{}", commands::PREFIX, spec.usage);
            let content = Tile {
                name: &label,
                detail: Some(spec.summary),
                icon: None,
                selected: position == highlighted,
                favorite: false,
                accent: self.theme.accent,
            };
            let size = Vec2::new(ui.available_width(), ROW_HEIGHT * 0.75);
            if tile(ui, TileKind::Row, size, &self.theme, &content).clicked() {
                clicked = Some(*spec);
            }
        }
        if suggestions.is_empty() && self.message.is_none() {
            ui.label(RichText::new("no such command (try :help)").color(self.theme.muted));
        }
        clicked
    }

    /// One-line status next to the search box: vim mode when enabled.
    fn show_mode_badge(&self, ui: &mut egui::Ui) {
        if !self.vim.enabled() {
            return;
        }
        let text = match self.vim.mode() {
            Mode::Insert => "INSERT",
            Mode::Normal => "NORMAL",
        };
        ui.label(
            RichText::new(text)
                .font(FontId::monospace(11.0))
                .color(self.theme.accent),
        );
    }

    fn show_empty_message(&self, ui: &mut egui::Ui) {
        let text = if self.entries.is_empty() {
            "No applications found"
        } else {
            "No matches"
        };
        ui.vertical_centered(|ui| {
            ui.label(
                RichText::new(text)
                    .font(FontId::proportional(14.0))
                    .color(self.theme.muted),
            );
        });
    }
}

impl Ui for App {
    fn exit_code_on_close(&self) -> i32 {
        0
    }

    fn wants_compositor_blur(&self) -> bool {
        self.config.blur
    }

    fn scroll_speed(&self) -> f32 {
        self.config.scroll_speed
    }

    fn wants_close_animation(&self) -> bool {
        self.config.close_animation
    }

    fn update(&mut self, ctx: &Context, ctl: &mut Control) {
        if !self.themed {
            self.theme.apply(ctx);
            self.themed = true;
        }

        self.handle_keys(ctx, ctl);
        self.refresh_if_query_changed();

        let theme = self.theme;
        let search_id = Id::new(SEARCH_ID);
        let typing = self.vim.mode() == Mode::Insert && !self.show_help;
        let mut click = None;
        let mut picked_command = None;

        Panel.show(ctx, &theme, |ui| {
            ui.horizontal(|ui| {
                let width = ui.available_width() - if self.vim.enabled() { 64.0 } else { 0.0 };
                let search = ui
                    .scope(|ui| {
                        ui.set_max_width(width);
                        search_box(
                            ui,
                            search_id,
                            &mut self.query,
                            "Search applications  (: for commands, ? for help)",
                        )
                    })
                    .inner;
                if search.clicked() {
                    self.vim.enter_insert();
                }
                // The box was just edited: rebuild the list now so the results
                // drawn below match what is typed (not the previous keystroke).
                self.refresh_if_query_changed();
                if typing && self.focus_search {
                    search.request_focus();
                }
                if self.cursor_to_end {
                    self.cursor_to_end = false;
                    move_cursor_to_end(ctx, search_id, &self.query);
                }
                self.focus_search = false;
                ctl.cursor_rect = Some(search.rect);
                self.show_mode_badge(ui);
            });
            ui.add_space(10.0);

            egui::ScrollArea::vertical()
                .id_salt("results-scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if self.show_help {
                        help::show(ui, &theme, self.vim.enabled());
                    } else if commands::is_command(self.query.trim()) {
                        picked_command = self.show_command_hints(ui);
                    } else if self.visible.is_empty() {
                        self.show_empty_message(ui);
                    } else {
                        click = self.show_results(ui, ctx);
                    }
                });
        });

        // Keep typing focus: egui drops it on Esc/Enter, and the search box
        // should stay live while in insert mode.
        if typing && !ctx.memory(|m| m.has_focus(search_id)) {
            ctx.memory_mut(|m| m.request_focus(search_id));
        }

        if let Some(spec) = picked_command {
            self.query = commands::completion(spec);
            self.focus_search = true;
            self.cursor_to_end = true;
            if !self.query.ends_with(' ') {
                self.submit_command(ctl);
            }
        }

        match click {
            Some(Click::Launch(entry_index)) => {
                if self.launch(entry_index) {
                    ctl.close_with(0);
                }
            }
            Some(Click::ToggleFavorite(entry_index)) => self.toggle_favorite(entry_index),
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_tiles_fill_width_without_overflow() {
        for columns in 1..=16 {
            let width = grid_tile_width(692.0, columns);
            let used = width * columns as f32 + TILE_GAP * (columns as f32 - 1.0);
            assert!(
                used <= 692.0 || width == MIN_TILE_WIDTH,
                "{columns} columns overflow: {used}"
            );
        }
    }

    /// Regression test for the "grid runs off the side" bug: laying tiles out
    /// the way `show_results` does must produce several rows, each inside the
    /// panel width.
    #[test]
    fn grid_wraps_onto_new_rows_inside_the_panel() {
        let ctx = Context::default();
        let panel_width = 692.0;
        let columns = 5;
        let mut rects = Vec::new();

        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                Vec2::new(panel_width, 400.0),
            )),
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.spacing_mut().item_spacing = Vec2::splat(TILE_GAP);
                let tile_width = grid_tile_width(ui.available_width(), columns);
                let items: Vec<usize> = (0..12).collect();
                for row in items.chunks(columns) {
                    ui.horizontal(|ui| {
                        for _ in row {
                            let (rect, _) = ui.allocate_exact_size(
                                Vec2::new(tile_width, GRID_TILE_HEIGHT),
                                egui::Sense::click(),
                            );
                            rects.push(rect);
                        }
                    });
                }
            });
        });

        assert_eq!(rects.len(), 12);
        let max_right = rects.iter().map(|r| r.right()).fold(0.0, f32::max);
        assert!(max_right <= panel_width, "tiles overflow: {max_right}");
        let rows: std::collections::BTreeSet<i32> = rects.iter().map(|r| r.top() as i32).collect();
        assert_eq!(rows.len(), 3, "12 tiles in 5 columns should make 3 rows");
    }
}
