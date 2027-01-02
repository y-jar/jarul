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
//! With an empty search the list is favorites (in the saved order) followed by
//! every other app alphabetically. With a search it is the ranked matches.
//! A continuous results grid keeps favorites in their saved group and provides
//! direct drag reordering without changing either result order.

use std::time::{Duration, Instant};

use egui::{Color32, Context, FontId, Id, Pos2, Rect, RichText, Vec2};

use crate::commands::{self, Command};
use crate::config::{Config, Layout};
use crate::entries::Entry;
use crate::icons::IconCache;
use crate::matcher::{rank, rank_texts, Scorer};
use crate::nav::{self, Move};
use crate::overlay::{Control, Ui};
use crate::palette::{self, Palette};
use crate::shell::{self, ShellRequest};
use crate::state::State;
use crate::subs::{self, OutputMode, Sub, SubAction, SubItem};
use crate::ui::help;
use crate::ui::panel::{search_box, Panel};
use crate::ui::theme::Theme;
use crate::ui::tile::{tile, Tile, TileKind, GRID_TILE_HEIGHT, ROW_HEIGHT};
use crate::vim::{Action, Mode, Vim};
use crate::widgets::{WidgetKey, WidgetRuntime, WidgetSpec};

/// Horizontal and vertical gap between tiles.
const TILE_GAP: f32 = 8.0;
/// Narrowest a grid tile may get before it stops shrinking.
const MIN_TILE_WIDTH: f32 = 48.0;
/// Id of the search text box (focus is managed by id).
const SEARCH_ID: &str = "query";
/// How long each pixelate ladder step is shown while dragging: the grabbed
/// icon ramps from fine to coarse over [`LADDER_STEPS`] steps, then freezes.
const LADDER_STEP_MS: u64 = 40;
/// Number of ladder steps, derived from `icons::PIXEL_LADDER` so the ramp and
/// the texture ladder can never drift out of sync.
const LADDER_STEPS: usize = crate::icons::PIXEL_LADDER.len();
/// Total ramp time; after this the pixelation holds at its coarsest level.
const LADDER_RAMP: Duration = Duration::from_millis(LADDER_STEP_MS * LADDER_STEPS as u64);
/// How long the drop pixel-splash plays before it is cleaned up.
const SPLASH_DURATION: Duration = Duration::from_millis(220);

/// Width of one grid tile so that `columns` tiles plus gaps exactly fill `available`.
fn grid_tile_width(available: f32, columns: usize) -> f32 {
    let gaps = TILE_GAP * (columns as f32 - 1.0);
    ((available - gaps) / columns as f32)
        .floor()
        .max(MIN_TILE_WIDTH)
}

/// The favorites index a drag should land on, given the pointer position and
/// the on-screen rect of each cell in layout order (`None` for a favorite
/// whose entry is missing).
///
/// Returns the cell under the pointer, or the nearest cell when the pointer is
/// in a gap between cells. `None` when dropped back on the dragged item's own
/// cell (a no-op) or when there is no other cell to drop on.
fn grid_drop_target(pointer: Pos2, cells: &[Option<Rect>], from: usize) -> Option<usize> {
    // Dropped back on its own cell: nothing moves.
    if cells
        .get(from)
        .and_then(|cell| cell.as_ref())
        .is_some_and(|rect| rect.contains(pointer))
    {
        return None;
    }
    let mut target = None;
    let mut best = f32::INFINITY;
    for (index, cell) in cells.iter().enumerate() {
        let Some(rect) = cell.as_ref() else { continue };
        if index == from {
            continue;
        }
        if rect.contains(pointer) {
            return Some(index);
        }
        let dist = rect.center().distance_sq(pointer);
        if dist < best {
            best = dist;
            target = Some(index);
        }
    }
    target
}

/// Which sides of a favorite cell are shared with another favorite cell:
/// above, below, left, and right. This lets the outline follow a partial row
/// instead of stopping at an arbitrary straight separator.
fn favorite_neighbors(position: usize, favorite_count: usize, columns: usize) -> [bool; 4] {
    if columns == 0 {
        return [false; 4];
    }
    let above = position >= columns && position - columns < favorite_count;
    let below = position + columns < favorite_count;
    let column = position % columns;
    let left = column > 0 && position > 0 && position - 1 < favorite_count;
    let right = column + 1 < columns && position + 1 < favorite_count;
    [above, below, left, right]
}

/// Paints an accent outline around the favorite cells. The outline is purely
/// painter-side, so it never consumes a grid slot or forces another row break.
/// The small label covers a little of the bottom edge of the last favorite.
fn paint_favorites_outline(
    ui: &egui::Ui,
    theme: &Theme,
    cells: &[Rect],
    favorite_count: usize,
    columns: usize,
) {
    const LABEL: &str = "Favorites <3";
    const LABEL_WIDTH: f32 = 72.0;

    let favorite_count = favorite_count.min(cells.len());
    if favorite_count == 0 || columns == 0 {
        return;
    }
    let painter = ui.painter();
    let stroke = egui::Stroke::new(1.0_f32, theme.accent);
    let expansion = TILE_GAP * 0.5;
    for (position, &rect) in cells.iter().enumerate().take(favorite_count) {
        let expanded = Rect::from_min_max(
            egui::pos2(rect.left() - expansion, rect.top() - expansion),
            egui::pos2(rect.right() + expansion, rect.bottom() + expansion),
        );
        let [above, below, left, right] = favorite_neighbors(position, favorite_count, columns);
        if !above {
            painter.line_segment(
                [
                    egui::pos2(expanded.left(), expanded.top()),
                    egui::pos2(expanded.right(), expanded.top()),
                ],
                stroke,
            );
        }
        if !below {
            painter.line_segment(
                [
                    egui::pos2(expanded.left(), expanded.bottom()),
                    egui::pos2(expanded.right(), expanded.bottom()),
                ],
                stroke,
            );
        }
        if !left {
            painter.line_segment(
                [
                    egui::pos2(expanded.left(), expanded.top()),
                    egui::pos2(expanded.left(), expanded.bottom()),
                ],
                stroke,
            );
        }
        if !right {
            painter.line_segment(
                [
                    egui::pos2(expanded.right(), expanded.top()),
                    egui::pos2(expanded.right(), expanded.bottom()),
                ],
                stroke,
            );
        }
    }

    let last = cells[favorite_count - 1];
    let label_y = last.bottom() + expansion;
    let label_rect = Rect::from_min_size(
        egui::pos2(last.left(), label_y - 5.0),
        Vec2::new(LABEL_WIDTH, 10.0),
    );
    painter.rect_filled(label_rect, 2.0, theme.panel);
    painter.text(
        egui::pos2(last.left() + 2.0, label_y),
        egui::Align2::LEFT_CENTER,
        LABEL,
        FontId::proportional(9.0),
        theme.accent,
    );
}

/// The foreground paint layer the drag ghost and splash are drawn on, so they
/// appear on top of the panel. A stable id keeps it a single layer per frame.
fn drag_layer() -> egui::LayerId {
    egui::LayerId::new(egui::Order::Foreground, Id::new("jarul-drag"))
}

/// Which pixelate ladder level (0 = finest) a drag started at `started_at` is
/// showing. Ramps up to the coarsest level over [`LADDER_RAMP`], then freezes.
/// `None` (not dragging) reports level 0; the level is only drawn mid-drag.
fn pixel_level(started_at: Option<Instant>) -> usize {
    let Some(start) = started_at else {
        return 0;
    };
    let elapsed_steps = start.elapsed().as_millis() as u64 / LADDER_STEP_MS;
    elapsed_steps.min(LADDER_STEPS as u64 - 1) as usize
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

/// A one-shot burst of pixels at the spot where a dragged favorite was
/// dropped. Purely decorative: the particles fly outward and fade over
/// [`SPLASH_DURATION`], marking the spot the icon just materialized in.
struct DragSplash {
    /// Center of the burst, in screen coordinates (the drop cell's center).
    origin: Pos2,
    /// When the burst started; drives [`DragSplash::progress`] and cleanup.
    start: Instant,
    /// The burst's pixels, all animated outward from [`origin`](Self::origin).
    particles: Vec<SplashParticle>,
}

/// One pixel of a [`DragSplash`].
struct SplashParticle {
    /// Pixels per unit of animation progress (0 → 1): the particle ends up
    /// this far from the splash origin when the burst completes.
    velocity: Vec2,
    /// The pixel's color: the dragged icon's accent, or white for sparkle.
    color: Color32,
    /// Edge length of the square pixel, in logical points.
    size: f32,
}

impl DragSplash {
    /// Builds a burst of pixels around `origin`, tinted with the dragged
    /// icon's accent.
    fn new(origin: Pos2, accent: Color32) -> DragSplash {
        /// How many pixels make up the burst.
        const COUNT: usize = 24;
        // The golden angle (~137.5°): successive particles land at evenly
        // spread, non-repeating angles, so the burst looks organic without
        // pulling in an RNG dependency.
        let golden_angle = std::f32::consts::PI * (3.0 - 5.0_f32.sqrt());
        let particles = (0..COUNT)
            .map(|i| {
                let angle = i as f32 * golden_angle;
                // Speeds spread over 50-120px so the burst isn't a uniform
                // ring; `(i * 53.0) % 70.0` is a cheap deterministic scramble.
                let speed = 50.0 + (i as f32 * 53.0) % 70.0;
                // Every fourth pixel is white for sparkle; the rest carry the
                // icon's accent so the burst reads as "this icon landed here".
                let color = if i % 4 == 0 { Color32::WHITE } else { accent };
                SplashParticle {
                    velocity: Vec2::new(angle.cos(), angle.sin()) * speed,
                    color,
                    // Sizes vary over 3-5px for a little texture.
                    size: 3.0 + (i % 3) as f32,
                }
            })
            .collect();
        DragSplash {
            origin,
            start: Instant::now(),
            particles,
        }
    }

    /// Whether the splash is still playing.
    fn alive(&self) -> bool {
        self.start.elapsed() < SPLASH_DURATION
    }

    /// Progress through the splash, clamped to 0 → 1.
    fn progress(&self) -> f32 {
        (self.start.elapsed().as_secs_f32() / SPLASH_DURATION.as_secs_f32()).min(1.0)
    }
}

/// One level of the subs menu drill-in: either the root list of every menu,
/// or one specific menu. [`App::menu_stack`] always bottoms out at
/// [`MenuView::Menus`], so Esc at the root exits menu mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MenuView {
    /// The root view: lists every loaded sub, by title.
    Menus,
    /// A specific menu, an index into [`App::subs`].
    Sub(usize),
}

/// One row entry in the menu tile flow.
enum MenuPanelItem {
    Tile {
        name: String,
        icon: Option<String>,
        value: Option<String>,
    },
    Separator,
}

/// Candidate limit for search actions: 256 KiB of stdout, at most 200 results.
const SEARCH_CANDIDATE_CAP: usize = 256 * 1024;
const SEARCH_RESULT_LIMIT: usize = 200;

struct SearchSession {
    prompt: String,
    select: String,
    candidates: Vec<String>,
    filtered: Vec<usize>,
    selected: usize,
    loading: bool,
    active: Option<shell::Active>,
    last_query: String,
    saved_query: String,
}

impl SearchSession {
    fn refilter(&mut self, query: &str) {
        self.last_query = query.to_owned();
        self.filtered = rank_texts(&self.candidates, query, SEARCH_RESULT_LIMIT);
        self.selected = 0;
    }
}

struct PromptSession {
    prompt: String,
    command: String,
    saved_query: String,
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
    /// Whether to paint the selected tint. Starts hidden until the user
    /// navigates, types, Tabs, or clicks; Enter still launches `selected`.
    selection_visible: bool,
    scroll_to_selection: bool,

    show_help: bool,
    /// Feedback for the last command (usually an error).
    message: Option<String>,
    themed: bool,
    focus_search: bool,
    /// The query was replaced by code (command completion): put the text
    /// cursor after the last character on the next frame.
    cursor_to_end: bool,
    /// Index of the favorite being dragged in the continuous favorites group
    /// (`None` when not dragging). When `Some`, the tile at this index shows its pixelated
    /// "stamp" and [`Self::draw_drag_ghost`] follows the pointer.
    drag_from: Option<usize>,
    /// When the current drag started, or `None` when not dragging. Drives the
    /// pixelate ladder ramp via [`pixel_level`]: the stamp and ghost coarsen
    /// over [`LADDER_RAMP`], then freeze at big pixels.
    drag_started_at: Option<Instant>,
    /// Pixel-splash from the last drag drop, or `None`. Purely decorative;
    /// [`Self::draw_drag_overlay`] draws it and clears it once it expires.
    splash: Option<DragSplash>,
    /// Loaded subs menus (empty when `~/.config/jarul/subs` is missing).
    subs: Vec<Sub>,
    /// True while the subs menu overlay is showing.
    menu_mode: bool,
    /// Drill-in stack for menu mode. The last entry is the current view; the
    /// stack always bottoms out at [`MenuView::Menus`] (the root list).
    menu_stack: Vec<MenuView>,
    /// Index selected within the current menu view.
    menu_selected: usize,
    /// A shell action requested by this frame's key or click activation,
    /// spawned at the end of `update`, which has the `egui::Context` needed to
    /// wake the loop on completion. `None` when no shell is pending.
    pending_shell: Option<ShellRequest>,
    /// The currently running observed shell (`message`/`view`), or `None`.
    /// Dropping it cancels the command (see [`shell::Active`]).
    shell: Option<shell::Active>,
    /// Output of a `view` run (or a live `stream`), shown in place of the menu
    /// tiles until dismissed with Esc/Enter.
    shell_view: Option<String>,
    /// A streaming shell requested this frame, spawned at the end of update.
    pending_stream: Option<ShellRequest>,
    /// The active (or just-finished) live `stream` shell, if any.
    stream: Option<shell::Stream>,
    /// Last stream snapshot version copied into `shell_view`.
    stream_version: u64,
    /// Visible-only widget runs and cached values.
    widgets: WidgetRuntime,
    /// Widget keys whose tiles were visible in this frame's menu view.
    visible_widgets: Vec<WidgetKey>,
    /// Active search action session (fuzzy finder view), if any.
    search: Option<SearchSession>,
    /// Search candidate command requested this frame, spawned at update end.
    pending_search: Option<ShellRequest>,
    /// Active prompt action session, if any.
    prompt: Option<PromptSession>,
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
            drag_from: None,
            drag_started_at: None,
            splash: None,
            subs: subs::load(),
            menu_mode: false,
            menu_stack: Vec::new(),
            menu_selected: 0,
            pending_shell: None,
            shell: None,
            shell_view: None,
            pending_stream: None,
            stream: None,
            stream_version: 0,
            widgets: WidgetRuntime::new(),
            visible_widgets: Vec::new(),
            search: None,
            pending_search: None,
            prompt: None,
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
            selection_visible: false,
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
            drag_from: None,
            drag_started_at: None,
            splash: None,
            subs: Vec::new(),
            menu_mode: false,
            menu_stack: Vec::new(),
            menu_selected: 0,
            pending_shell: None,
            shell: None,
            shell_view: None,
            pending_stream: None,
            stream: None,
            stream_version: 0,
            widgets: WidgetRuntime::new(),
            visible_widgets: Vec::new(),
            search: None,
            pending_search: None,
            prompt: None,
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
            selection_visible: false,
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
        self.selection_visible = true;
        self.scroll_to_selection = true;
        self.message = None;
        self.refresh();
    }

    #[cfg(test)]
    pub(crate) fn set_selected_for_test(&mut self, selected: usize) {
        self.selected = selected.min(self.visible.len().saturating_sub(1));
        self.selection_visible = true;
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
            let query = self.query.clone();
            self.last_query = query.clone();
            if let Some(session) = self.search.as_mut() {
                session.refilter(&query);
            } else {
                self.selected = 0;
                self.selection_visible = true;
                self.scroll_to_selection = true;
                self.message = None;
                self.refresh();
            }
        }
    }

    fn selected_entry(&self) -> Option<usize> {
        self.visible.get(self.selected).copied()
    }

    fn move_selection(&mut self, movement: Move) {
        self.selection_visible = true;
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
            Command::Menu => {
                if self.subs.is_empty() {
                    // Keep the query so the hint renders like a command error.
                    self.message =
                        Some("no subs configured (add *.toml to ~/.config/jarul/subs)".to_owned());
                } else {
                    // Drop any stale shell state from a previous session.
                    self.reset_shell_state();
                    self.menu_mode = true;
                    self.menu_stack = vec![MenuView::Menus];
                    self.menu_selected = 0;
                    self.finish_command();
                }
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
        // Consume Tab up front so egui never uses it for widget focus
        // traversal; each mode below decides what Tab means.
        let tab = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Tab));

        // Normal mode owns the typed characters; take them before the search
        // box can see them, so `j` is a move and not a letter in the query.
        // While help is open, swallow text too so the hidden query cannot
        // change behind it. Menu mode does the same: `hjkl` move the selection
        // and the (inert) search box must never see the letters.
        let consume_text = self.search.is_none()
            && self.prompt.is_none()
            && (self.show_help || self.menu_mode || self.vim.mode() == Mode::Normal);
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

        if self.search.is_some() {
            self.handle_search_keys(ctx, escape, enter, up, down, ctl);
            return;
        }
        if self.prompt.is_some() {
            self.handle_prompt_keys(ctx, escape, enter, ctl);
            return;
        }

        if self.show_help {
            if escape || enter {
                self.show_help = false;
                self.focus_search = true;
            }
            ctx.memory_mut(|m| m.surrender_focus(Id::new(SEARCH_ID)));
            return;
        }

        // Menu mode: the search box is inert. Arrows or hjkl move the
        // selection, Enter opens a menu (root) or activates an item, Esc pops
        // the stack (or exits at the root).
        if self.menu_mode {
            // A finished `view` run's output is showing: only Esc/Enter
            // dismisses it (back to the same menu view); menu keys stay inert.
            if self.shell_view.is_some() {
                if escape || enter {
                    self.shell_view = None;
                    if self.stream.is_some() {
                        self.message = None;
                    }
                    self.stream = None;
                }
                return;
            }
            if escape {
                if self.menu_stack.len() > 1 {
                    self.menu_stack.pop();
                    self.menu_selected = 0;
                    self.message = None;
                } else {
                    self.menu_mode = false;
                    // Leaving menu mode must not leave a shell running (its
                    // result would be invisible here) or a stale view behind.
                    self.reset_shell_state();
                }
                return;
            }
            if tab {
                self.selection_visible = true;
                self.cycle_top_menu();
            }
            let columns = self.menu_layout_columns().1;
            let rows = self.menu_row_lengths(columns);
            let mut movement = None;
            if up {
                movement = Some(Move::Up);
            }
            if down {
                movement = Some(Move::Down);
            }
            if left {
                movement = Some(Move::Left);
            }
            if right {
                movement = Some(Move::Right);
            }
            for &ch in &typed {
                match ch {
                    'k' => movement = Some(Move::Up),
                    'j' => movement = Some(Move::Down),
                    'h' => movement = Some(Move::Left),
                    'l' => movement = Some(Move::Right),
                    _ => {}
                }
            }
            if let Some(movement) = movement {
                let count = self.menu_item_count();
                self.menu_selected = if count == 0 {
                    0
                } else {
                    nav::step_rows(&rows, self.menu_selected.min(count - 1), movement)
                };
            }
            if enter {
                let index = self.menu_selected;
                self.menu_open_or_activate(index, ctl);
            }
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
            self.navigate_command_menu(up, down, tab);
            return;
        }

        if tab {
            self.selection_visible = true;
            if !self.subs.is_empty() {
                self.enter_menu_root();
                return;
            }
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
    fn navigate_command_menu(&mut self, up: bool, down: bool, tab: bool) {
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

    /// Draws the continuous results grid or list. In the empty-query order,
    /// favorites occupy the leading group and only those tiles can be dragged;
    /// an adaptive outline marks the boundary. Search results stay ranked and
    /// click-only. Returns any mouse click and whether a drop changed the
    /// saved favorite order.
    fn show_results(&mut self, ui: &mut egui::Ui, ctx: &Context) -> (Option<Click>, bool) {
        let columns = self.columns();
        let layout = self.config.layout;
        let empty_query = self.query.trim().is_empty();
        let App {
            entries,
            visible,
            icons,
            theme,
            state,
            selected,
            selection_visible,
            scroll_to_selection,
            drag_from,
            drag_started_at,
            splash,
            ..
        } = self;

        // `default_order` puts valid favorites first. Keep the mapping back to
        // pins.toml indices so missing desktop entries cannot shift a drop.
        let favorite_state_indices: Vec<usize> = if empty_query {
            state
                .favorites()
                .iter()
                .enumerate()
                .filter_map(|(state_index, id)| {
                    entries
                        .iter()
                        .position(|entry| &entry.id == id)
                        .map(|_| state_index)
                })
                .collect()
        } else {
            Vec::new()
        };
        let favorite_count = if empty_query {
            visible
                .iter()
                .take_while(|&&entry_index| state.is_favorite(&entries[entry_index].id))
                .count()
        } else {
            0
        };
        let favorite_state_indices = favorite_state_indices
            .into_iter()
            .take(favorite_count)
            .collect::<Vec<_>>();
        let favorite_entry_indices = visible[..favorite_count].to_vec();
        if favorite_count == 0 {
            *drag_from = None;
            *drag_started_at = None;
        }

        let mut click = None;
        let mut reordered = false;
        let mut cell_rects: Vec<Option<Rect>> = Vec::with_capacity(favorite_count);
        let mut drag_started: Option<usize> = None;
        ui.spacing_mut().item_spacing = Vec2::splat(TILE_GAP);

        let (kind, tile_width, tile_height) = match layout {
            Layout::Grid => {
                let width = grid_tile_width(ui.available_width(), columns);
                (TileKind::Grid, width, GRID_TILE_HEIGHT)
            }
            Layout::List => (TileKind::Row, ui.available_width(), ROW_HEIGHT),
        };
        let tile_size = Vec2::new(tile_width, tile_height);

        // Keep the normal continuous wrapping. The favorites outline is
        // painted from the resulting cell rectangles after all tiles draw.
        let rows: Vec<&[usize]> = visible.chunks(columns).collect();
        let mut grid_rects: Vec<Rect> = Vec::with_capacity(visible.len());
        let level = pixel_level(*drag_started_at);
        let mut position = 0;

        for row in rows.iter() {
            ui.horizontal(|ui| {
                for &entry_index in row.iter() {
                    let current_position = position;
                    position += 1;
                    let entry = &entries[entry_index];
                    let draggable = current_position < favorite_count;
                    let dragged = draggable && *drag_from == Some(current_position);
                    // Do not decode icons for tiles outside the scroll
                    // viewport; they would all be loaded on the first frame
                    // of an empty query and inflate memory.
                    let visible_tile =
                        ui.is_rect_visible(egui::Rect::from_min_size(ui.cursor().min, tile_size));
                    let icon_name = entry.icon.as_deref();
                    let (icon, accent) = if visible_tile {
                        let icon = if dragged {
                            icons
                                .pixelated_ladder(icon_name)
                                .and_then(|ladder| ladder.get(level))
                                .map(|texture| texture.id())
                        } else {
                            icons.texture(ctx, icon_name).map(|texture| texture.id())
                        };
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
                        value: None,
                        icon,
                        selected: (current_position == *selected && *selection_visible) || dragged,
                        favorite: state.is_favorite(&entry.id),
                        accent,
                    };
                    let sense = if draggable {
                        egui::Sense::click_and_drag()
                    } else {
                        egui::Sense::click()
                    };
                    let response = tile(ui, kind, tile_size, theme, &content, sense);
                    grid_rects.push(response.rect);
                    if draggable {
                        cell_rects.push(Some(response.rect));
                    }
                    if draggable && response.drag_started() {
                        drag_started = Some(current_position);
                    }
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

        if let Some(index) = drag_started {
            *drag_from = Some(index);
            *drag_started_at = Some(Instant::now());
        }
        // Releasing the pointer commits the drag: the tile lands in the cell
        // under the pointer (or the nearest one), with a pixel-splash marking
        // the spot it materializes in.
        if let Some(from) = *drag_from {
            if ctx.input(|i| i.pointer.button_released(egui::PointerButton::Primary)) {
                let pointer = ctx
                    .input(|i| i.pointer.interact_pos())
                    .unwrap_or(Pos2::new(f32::INFINITY, f32::INFINITY));
                if let Some(to) = grid_drop_target(pointer, &cell_rects, from) {
                    if from < favorite_entry_indices.len()
                        && to < favorite_entry_indices.len()
                        && from < favorite_state_indices.len()
                        && to < favorite_state_indices.len()
                    {
                        let from_state = favorite_state_indices[from];
                        let to_state = favorite_state_indices[to];
                        if from_state != to_state {
                            let origin = cell_rects
                                .get(to)
                                .and_then(|cell| cell.as_ref())
                                .map_or(pointer, |rect| rect.center());
                            let accent = entries[favorite_entry_indices[from]]
                                .icon
                                .as_deref()
                                .and_then(|icon| icons.accent(Some(icon)))
                                .unwrap_or(theme.accent);
                            state.move_favorite(from_state, to_state);
                            reordered = true;
                            *splash = Some(DragSplash::new(origin, accent));
                        }
                    }
                }
                *drag_from = None;
                *drag_started_at = None;
                // Releasing a drag is not a click: do not launch or toggle the
                // favorite under the pointer.
                click = None;
            }
        }

        if favorite_count > 0 && favorite_count < visible.len() {
            paint_favorites_outline(ui, theme, &grid_rects, favorite_count, columns);
        }

        (click, reordered)
    }

    // ----------------------------------------------------------------- menus

    /// Enters menu mode on the root list, keeping the current query. Used by
    /// Tab outside menu mode; `:menu` also resets the query via
    /// `finish_command`.
    fn enter_menu_root(&mut self) {
        self.reset_shell_state();
        self.menu_mode = true;
        self.menu_stack = vec![MenuView::Menus];
        self.menu_selected = 0;
    }

    /// Tab's menu-mode action: cycle top-level menus, wrapping. On the root
    /// this moves the highlight; inside a submenu it jumps to the next
    /// top-level menu and resets to that menu's first item.
    fn cycle_top_menu(&mut self) {
        if self.subs.is_empty() {
            return;
        }
        self.reset_shell_state();
        match self.menu_stack.last().copied() {
            Some(MenuView::Sub(current)) => {
                let next = (current + 1) % self.subs.len();
                self.menu_stack = vec![MenuView::Menus, MenuView::Sub(next)];
                self.menu_selected = 0;
            }
            _ => {
                self.menu_selected = (self.menu_selected + 1) % self.subs.len();
            }
        }
    }

    /// The effective `(layout, columns)` for the current menu view. A sub may
    /// override the global layout and column count; the root view always uses
    /// the global settings.
    fn menu_layout_columns(&self) -> (Layout, usize) {
        let sub = match self.menu_stack.last().copied() {
            Some(MenuView::Sub(index)) => self.subs.get(index),
            _ => None,
        };
        match sub {
            Some(sub) => {
                let layout = sub.layout.unwrap_or(self.config.layout);
                let columns = match layout {
                    Layout::Grid => sub.columns.unwrap_or(self.config.grid_columns) as usize,
                    Layout::List => 1,
                };
                (layout, columns.max(1))
            }
            None => (self.config.layout, self.columns()),
        }
    }

    /// Number of selectable tiles in the current menu view (separators are
    /// cosmetic and excluded).
    fn menu_item_count(&self) -> usize {
        match self.menu_stack.last().copied() {
            Some(MenuView::Menus) => self.subs.len(),
            Some(MenuView::Sub(index)) => self.subs.get(index).map_or(0, |sub| {
                sub.items
                    .iter()
                    .filter(|item| !matches!(item.action, SubAction::Separator))
                    .count()
            }),
            None => 0,
        }
    }

    /// Visual row lengths of selectable slots for the current menu view.
    /// Separators flush the current row and do not add selectable slots.
    fn menu_row_lengths(&self, columns: usize) -> Vec<usize> {
        let columns = columns.max(1);
        match self.menu_stack.last().copied() {
            Some(MenuView::Menus) => {
                let mut rows = Vec::new();
                let mut remaining = self.subs.len();
                while remaining > 0 {
                    let take = remaining.min(columns);
                    rows.push(take);
                    remaining -= take;
                }
                rows
            }
            Some(MenuView::Sub(index)) => {
                let Some(sub) = self.subs.get(index) else {
                    return Vec::new();
                };
                let mut rows = Vec::new();
                let mut current = 0usize;
                for item in &sub.items {
                    if matches!(item.action, SubAction::Separator) {
                        if current > 0 {
                            rows.push(current);
                            current = 0;
                        }
                    } else {
                        current += 1;
                        if current == columns {
                            rows.push(current);
                            current = 0;
                        }
                    }
                }
                if current > 0 {
                    rows.push(current);
                }
                rows
            }
            None => Vec::new(),
        }
    }

    /// Maps a selectable slot in `MenuView::Sub(sub_index)` to the raw item
    /// index (separators have no slot).
    fn menu_slot_to_raw(&self, sub_index: usize, slot: usize) -> Option<usize> {
        self.subs
            .get(sub_index)?
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| !matches!(item.action, SubAction::Separator))
            .nth(slot)
            .map(|(index, _)| index)
    }

    /// Push a menu onto the drill-in stack, reset the selection, and drop any
    /// feedback from the previous view so it doesn't linger on the new one.
    fn push_menu(&mut self, sub_index: usize) {
        self.menu_stack.push(MenuView::Sub(sub_index));
        self.menu_selected = 0;
        self.message = None;
    }

    /// Activates the tile at `index` in the current menu view: on the root it
    /// opens that menu, inside a menu it runs the item's action.
    fn menu_open_or_activate(&mut self, index: usize, ctl: &mut Control) {
        match self.menu_stack.last().copied() {
            Some(MenuView::Menus) => {
                if index < self.subs.len() {
                    self.push_menu(index);
                }
            }
            Some(MenuView::Sub(sub_index)) => {
                let Some(raw_index) = self.menu_slot_to_raw(sub_index, index) else {
                    return;
                };
                // Clone the item so the borrow of `subs` ends before the
                // action runs (actions take `&mut self`).
                let item = self
                    .subs
                    .get(sub_index)
                    .and_then(|sub| sub.items.get(raw_index))
                    .cloned();
                let menu_id = self.subs.get(sub_index).map(|sub| sub.id.clone());
                if let Some(item) = item {
                    if item.widget.as_deref() == Some("text") {
                        if let (
                            Some(menu_id),
                            SubAction::Shell {
                                on_output: OutputMode::Widget,
                                ..
                            },
                        ) = (menu_id, &item.action)
                        {
                            self.widgets.refresh_now(&(menu_id, raw_index));
                        }
                    }
                    self.activate_item(&item, ctl);
                }
            }
            None => {}
        }
    }

    /// Runs the action attached to a menu item.
    fn activate_item(&mut self, item: &SubItem, ctl: &mut Control) {
        match &item.action {
            SubAction::Launch { id } => match self.entries.iter().position(|e| &e.id == id) {
                Some(entry_index) => {
                    if self.launch(entry_index) {
                        ctl.close_with(0);
                    }
                }
                None => self.message = Some(format!("no app with id \"{id}\"")),
            },
            SubAction::Command { line } => {
                // The stored line may or may not carry the `:` prefix; accept
                // both by prepending it when missing.
                let line = if line.starts_with(commands::PREFIX) {
                    line.clone()
                } else {
                    format!("{}{line}", commands::PREFIX)
                };
                match commands::parse(&line) {
                    Some(Ok(command)) => self.run_command(command, ctl),
                    Some(Err(error)) => self.message = Some(error.0),
                    None => {}
                }
                // A command that opens another mode (help) must not leave the
                // menu stacked underneath it.
                if self.show_help {
                    self.menu_mode = false;
                    self.reset_shell_state();
                }
            }
            SubAction::Submenu { menu } => match self.subs.iter().position(|sub| sub.id == *menu) {
                Some(sub_index) => self.push_menu(sub_index),
                None => self.message = Some(format!("no submenu named \"{menu}\"")),
            },
            SubAction::Separator => {}
            SubAction::Search {
                command,
                prompt,
                select,
                timeout_ms,
            } => {
                let saved_query = std::mem::take(&mut self.query);
                self.last_query.clear();
                self.message = None;
                self.focus_search = true;
                self.search = Some(SearchSession {
                    prompt: prompt.clone(),
                    select: select.clone(),
                    candidates: Vec::new(),
                    filtered: Vec::new(),
                    selected: 0,
                    loading: true,
                    active: None,
                    last_query: String::new(),
                    saved_query,
                });
                self.pending_search = Some(ShellRequest {
                    command: command.clone(),
                    selection: item.label.clone(),
                    query: String::new(),
                    timeout_ms: *timeout_ms,
                    view: false,
                });
            }
            SubAction::Prompt { command, prompt } => {
                let saved_query = std::mem::take(&mut self.query);
                self.last_query.clear();
                self.message = None;
                self.focus_search = true;
                self.prompt = Some(PromptSession {
                    prompt: prompt.clone(),
                    command: command.clone(),
                    saved_query,
                });
            }
            SubAction::Shell {
                command,
                on_output,
                timeout_ms,
                refresh_ms: _,
            } => match on_output {
                OutputMode::None => {
                    // Fire-and-forget: the command owns its own output, side
                    // effects and failures. Detach it so it survives jarul
                    // exiting, then close.
                    match crate::launch::spawn_shell(command, &item.label, &self.query) {
                        Ok(()) => ctl.close_with(0),
                        Err(reason) => {
                            self.message = Some(format!("could not run the command: {reason}"))
                        }
                    }
                }
                OutputMode::Message | OutputMode::View => {
                    // Defer the spawn to the end of `update`, which has the
                    // `egui::Context` needed to wake the loop on completion.
                    self.pending_shell = Some(ShellRequest {
                        command: command.clone(),
                        selection: item.label.clone(),
                        query: self.query.clone(),
                        timeout_ms: *timeout_ms,
                        view: matches!(on_output, OutputMode::View),
                    });
                }
                OutputMode::Widget => {
                    // Refresh was triggered by menu_open_or_activate, which
                    // has the widget key; activation never closes the menu.
                }
                OutputMode::Stream => {
                    self.pending_stream = Some(ShellRequest {
                        command: command.clone(),
                        selection: item.label.clone(),
                        query: self.query.clone(),
                        timeout_ms: *timeout_ms,
                        view: false,
                    });
                }
            },
        }
    }

    /// Cancels any running shell and clears its transient state, so leaving
    /// (or re-entering) menu mode never shows a stale or orphaned result.
    /// Dropping the `Active` handle kills a live process group. The message
    /// row goes too: a "running: …" hint or result headline belongs to the
    /// menu session being left, and would otherwise reappear stale the next
    /// time menu mode is entered or a command hint is shown. (The "no subs
    /// configured" error is set on a path that does not call this, so it is
    /// left untouched.)
    fn reset_shell_state(&mut self) {
        self.shell = None;
        self.stream = None;
        self.stream_version = 0;
        self.pending_stream = None;
        self.shell_view = None;
        self.pending_shell = None;
        self.pending_search = None;
        if let Some(session) = self.search.take() {
            self.query = session.saved_query;
            self.last_query = self.query.clone();
        }
        if let Some(session) = self.prompt.take() {
            self.query = session.saved_query;
            self.last_query = self.query.clone();
        }
        self.visible_widgets.clear();
        self.widgets.clear();
        self.message = None;
    }

    /// Starts the observed shell requested by `request`, replacing (and so
    /// cancelling) any shell still running. The "running: …" hint shows until
    /// the outcome is drained.
    fn start_shell(&mut self, request: ShellRequest, ctx: &Context) {
        // Replacing `self.shell` drops the previous `Active`, whose `Drop`
        // kills its process group: that is the one-shell-at-a-time cancel.
        self.shell = None;
        match shell::spawn_active(&request, ctx) {
            Ok(active) => {
                self.shell = Some(active);
                self.message = Some(format!("running: {}", request.selection));
                // `start_shell` runs after this frame's `Panel.show`, so ask
                // for another frame to draw the hint now instead of waiting
                // for the command to finish (the enforcer repaints then).
                ctx.request_repaint();
            }
            Err(reason) => {
                self.message = Some(format!("could not run the command: {reason}"));
            }
        }
    }

    /// Starts a live `stream` shell, replacing any one-shot shell. Opens the
    /// view panel immediately so output appears as it arrives; Esc/Enter drops
    /// `self.stream` and kills the group.
    fn start_stream(&mut self, request: ShellRequest, ctx: &Context) {
        self.shell = None;
        self.pending_shell = None;
        self.stream = None;
        self.stream_version = 0;
        self.visible_widgets.clear();
        self.widgets.clear();
        self.message = None;
        match shell::spawn_stream(&request, ctx) {
            Ok(stream) => {
                self.stream = Some(stream);
                self.shell_view = Some(String::new());
                ctx.request_repaint();
            }
            Err(reason) => {
                self.shell_view = None;
                self.message = Some(format!("could not run the command: {reason}"));
            }
        }
    }

    /// Copies the latest stream snapshot into the view, or records the final
    /// failure headline and releases the finished handle.
    fn drain_stream(&mut self) {
        let snapshot = {
            let Some(stream) = self.stream.as_ref() else {
                return;
            };
            stream.snapshot()
        };
        if snapshot.version != self.stream_version || self.shell_view.is_none() {
            self.stream_version = snapshot.version;
            self.shell_view = Some(snapshot.view_text());
        }
        if snapshot.finished {
            if snapshot.success() {
                self.message = None;
            } else {
                self.message = Some(snapshot.headline());
            }
            self.stream = None;
        }
    }

    /// Drains a finished search candidate command and refreshes the filter.
    fn drain_search(&mut self) {
        let query = self.query.clone();
        let mut failure = None;
        if let Some(session) = self.search.as_mut() {
            if let Some(active) = session.active.as_ref() {
                let outcome = {
                    let mut guard = active.outcome.lock().unwrap_or_else(|e| e.into_inner());
                    guard.take()
                };
                if let Some(outcome) = outcome {
                    session.active = None;
                    session.loading = false;
                    session.candidates = outcome
                        .stdout
                        .lines()
                        .map(str::trim)
                        .filter(|line| !line.is_empty())
                        .map(str::to_owned)
                        .collect();
                    if !outcome.success() {
                        failure = Some(shell::headline(&outcome));
                    }
                    session.last_query.clear();
                }
            }
            if !session.loading && session.last_query != query {
                session.refilter(&query);
            }
        }
        if let Some(message) = failure {
            if self.search.is_some() {
                self.message = Some(message);
            }
        }
    }

    /// Draws the fuzzy-finder results panel and returns a clicked candidate
    /// index.
    fn show_search_panel(&self, ui: &mut egui::Ui) -> Option<usize> {
        let session = self.search.as_ref()?;
        if let Some(message) = &self.message {
            ui.label(RichText::new(message).color(self.theme.accent));
            ui.add_space(6.0);
        }
        if session.loading {
            ui.label(RichText::new("Searching…").color(self.theme.muted));
            ui.add_space(6.0);
        }
        let selected = session
            .selected
            .min(session.filtered.len().saturating_sub(1));
        let mut clicked = None;
        for (position, &candidate_index) in session.filtered.iter().enumerate() {
            let line = &session.candidates[candidate_index];
            let content = Tile {
                name: line,
                detail: None,
                value: None,
                icon: None,
                selected: position == selected,
                favorite: false,
                accent: self.theme.accent,
            };
            let size = Vec2::new(ui.available_width(), ROW_HEIGHT * 0.75);
            let response = tile(
                ui,
                TileKind::Text,
                size,
                &self.theme,
                &content,
                egui::Sense::click(),
            );
            if response.clicked() {
                clicked = Some(candidate_index);
            }
            if position == selected {
                response.scroll_to_me(None);
            }
        }
        if !session.loading && session.filtered.is_empty() && self.message.is_none() {
            ui.label(RichText::new("No matches").color(self.theme.muted));
        }
        ui.add_space(10.0);
        let footer = if session.loading {
            "Search:  loading candidates  ·  Esc to go back"
        } else {
            "Search:  type to filter  ·  Enter to run  ·  Esc to go back"
        };
        ui.label(RichText::new(footer).color(self.theme.muted));
        clicked
    }

    /// Key handling while the fuzzy-finder view is open. Text events stay with
    /// the search box; Esc and Up/Down/Enter are handled here.
    fn handle_search_keys(
        &mut self,
        ctx: &Context,
        escape: bool,
        enter: bool,
        up: bool,
        down: bool,
        ctl: &mut Control,
    ) {
        if self.search.is_none() {
            return;
        }
        if escape {
            if let Some(session) = self.search.take() {
                self.query = session.saved_query;
                self.last_query = self.query.clone();
            }
            self.message = None;
            ctx.memory_mut(|m| m.surrender_focus(Id::new(SEARCH_ID)));
            return;
        }
        let mut chosen = None;
        if let Some(session) = self.search.as_mut() {
            let count = session.filtered.len();
            let clamped = session.selected.min(count.saturating_sub(1));
            let next = if up {
                nav::step(clamped, count, 1, Move::Up)
            } else if down {
                nav::step(clamped, count, 1, Move::Down)
            } else {
                clamped
            };
            session.selected = next;
            if enter && !session.loading {
                if let Some(&candidate_index) = session.filtered.get(next) {
                    chosen = Some((
                        session.select.clone(),
                        session.candidates[candidate_index].clone(),
                    ));
                }
            }
        }
        if let Some((select, line)) = chosen {
            self.run_search_selection(&select, &line, ctl);
        }
    }

    fn run_search_selection(&mut self, select: &str, line: &str, ctl: &mut Control) {
        match crate::launch::spawn_shell(select, line, &self.query) {
            Ok(()) => ctl.close_with(0),
            Err(reason) => {
                self.message = Some(format!("could not run the selection command: {reason}"));
            }
        }
    }

    fn choose_search_candidate(&mut self, candidate_index: usize, ctl: &mut Control) {
        let chosen = self.search.as_ref().and_then(|session| {
            session
                .candidates
                .get(candidate_index)
                .map(|line| (session.select.clone(), line.clone()))
        });
        if let Some((select, line)) = chosen {
            self.run_search_selection(&select, &line, ctl);
        }
    }

    /// Draws the prompt-mode panel (the input itself is the top search box).
    fn show_prompt_panel(&self, ui: &mut egui::Ui) {
        if let Some(message) = &self.message {
            ui.label(RichText::new(message).color(self.theme.accent));
            ui.add_space(6.0);
        }
        ui.add_space(6.0);
        ui.label(RichText::new("Enter to run  ·  Esc to go back").color(self.theme.muted));
    }

    /// Key handling while a prompt action is asking for one line of text.
    fn handle_prompt_keys(&mut self, ctx: &Context, escape: bool, enter: bool, ctl: &mut Control) {
        if self.prompt.is_none() {
            return;
        }
        if escape {
            if let Some(session) = self.prompt.take() {
                self.query = session.saved_query;
                self.last_query = self.query.clone();
            }
            self.message = None;
            ctx.memory_mut(|m| m.surrender_focus(Id::new(SEARCH_ID)));
            return;
        }
        if enter {
            let input = self.query.clone();
            if input.trim().is_empty() {
                return;
            }
            let Some(session) = self.prompt.as_ref() else {
                return;
            };
            let command = session.command.clone();
            let saved_query = session.saved_query.clone();
            match crate::launch::spawn_shell(&command, &input, &saved_query) {
                Ok(()) => ctl.close_with(0),
                Err(reason) => {
                    self.message = Some(format!("could not run the prompt command: {reason}"));
                }
            }
        }
    }

    fn start_pending_search(&mut self, ctx: &Context) {
        let Some(request) = self.pending_search.take() else {
            return;
        };
        match shell::spawn_capped(&request, ctx, SEARCH_CANDIDATE_CAP) {
            Ok(active) => {
                if let Some(session) = self.search.as_mut() {
                    session.active = Some(active);
                }
            }
            Err(reason) => {
                if let Some(session) = self.search.as_mut() {
                    session.loading = false;
                }
                self.message = Some(format!("could not run the search command: {reason}"));
            }
        }
        ctx.request_repaint();
    }

    /// Builds this frame's visible widget specs and syncs the runtime.
    fn sync_widgets(&mut self, ctx: &Context) {
        let keys = self.visible_widgets.clone();
        let mut specs = Vec::with_capacity(keys.len());
        for key in keys {
            let Some(sub) = self.subs.iter().find(|sub| sub.id == key.0) else {
                continue;
            };
            let Some(item) = sub.items.get(key.1) else {
                continue;
            };
            if item.widget.as_deref() != Some("text") {
                continue;
            }
            if let SubAction::Shell {
                command,
                on_output: OutputMode::Widget,
                timeout_ms,
                refresh_ms,
            } = &item.action
            {
                specs.push(WidgetSpec {
                    key,
                    request: ShellRequest {
                        command: command.clone(),
                        selection: item.label.clone(),
                        query: self.query.clone(),
                        timeout_ms: *timeout_ms,
                        view: false,
                    },
                    refresh_ms: *refresh_ms,
                });
            }
        }
        self.widgets.sync_visible(ctx, &specs);
    }

    /// Shows the result of a finished shell run: the message row for
    /// `on_output = "message"`, the scrollable panel for `"view"`. Called at
    /// the top of each frame so a completion appears in the frame it lands.
    fn drain_shell_outcome(&mut self) {
        let (view, outcome) = {
            let active = match self.shell.as_ref() {
                Some(active) => active,
                None => return,
            };
            let view = active.view;
            let outcome = {
                // Recover from a poisoned mutex instead of bailing out: the
                // guarded `Option<Outcome>` carries no invariant a panic could
                // have broken, and returning every frame would strand the run.
                let mut guard = active.outcome.lock().unwrap_or_else(|e| e.into_inner());
                match guard.take() {
                    Some(outcome) => outcome,
                    None => return,
                }
            };
            (view, outcome)
        };
        // The run is finished, so dropping the handle is now a no-op kill.
        self.shell = None;
        if view {
            self.shell_view = Some(shell::view_text(&outcome));
            self.message = if outcome.success() {
                None
            } else {
                Some(shell::headline(&outcome))
            };
        } else {
            self.message = Some(shell::headline(&outcome));
        }
    }

    /// Draws a finished `view` run's output in place of the menu tiles:
    /// wrapped monospace text with a "go back" footer.
    fn show_shell_output(&self, ui: &mut egui::Ui, output: &str) {
        ui.add_space(6.0);
        ui.add(
            egui::Label::new(
                RichText::new(output)
                    .font(FontId::monospace(12.0))
                    .color(self.theme.text),
            )
            .wrap(),
        );
        ui.add_space(10.0);
        let footer = if self.stream.is_some() {
            "Esc or Enter to stop"
        } else {
            "Esc or Enter to go back"
        };
        ui.label(
            RichText::new(footer)
                .font(FontId::proportional(11.0))
                .color(self.theme.muted),
        );
    }

    /// Draws the current menu view (the root list of menus, or one menu's
    /// items) and returns the index of the tile that was clicked, if any.
    fn show_menu_panel(&mut self, ui: &mut egui::Ui, ctx: &Context) -> Option<usize> {
        // Feedback for the last activation, or the running shell's hint.
        if let Some(message) = &self.message {
            ui.label(RichText::new(message).color(self.theme.accent));
            ui.add_space(6.0);
        }
        // `on_output = "view"` / `"stream"`: the command's output replaces the
        // menu tiles until it is dismissed with Esc/Enter.
        if let Some(output) = &self.shell_view {
            self.visible_widgets.clear();
            self.show_shell_output(ui, output);
            return None;
        }
        let (layout, columns) = self.menu_layout_columns();
        let current_menu_id = match self.menu_stack.last().copied() {
            Some(MenuView::Sub(index)) => self.subs.get(index).map(|sub| sub.id.clone()),
            _ => None,
        };
        let items: Vec<MenuPanelItem> = match self.menu_stack.last().copied() {
            Some(MenuView::Menus) => self
                .subs
                .iter()
                .map(|sub| MenuPanelItem::Tile {
                    name: sub.title.clone(),
                    icon: Some("folder".to_owned()),
                    value: None,
                })
                .collect(),
            Some(MenuView::Sub(index)) => self
                .subs
                .get(index)
                .map(|sub| {
                    let menu_id = sub.id.clone();
                    sub.items
                        .iter()
                        .enumerate()
                        .map(|(item_index, item)| {
                            if matches!(item.action, SubAction::Separator) {
                                return MenuPanelItem::Separator;
                            }
                            let widget_value = if item.widget.as_deref() == Some("text")
                                && matches!(
                                    item.action,
                                    SubAction::Shell {
                                        on_output: OutputMode::Widget,
                                        ..
                                    }
                                ) {
                                Some(
                                    self.widgets
                                        .display(&(menu_id.clone(), item_index))
                                        .to_owned(),
                                )
                            } else {
                                None
                            };
                            MenuPanelItem::Tile {
                                name: item.label.clone(),
                                icon: item.icon.clone(),
                                value: widget_value,
                            }
                        })
                        .collect()
                })
                .unwrap_or_default(),
            None => Vec::new(),
        };
        let mut slots: Vec<Option<usize>> = Vec::with_capacity(items.len());
        let mut next_slot = 0usize;
        for item in &items {
            match item {
                MenuPanelItem::Tile { .. } => {
                    slots.push(Some(next_slot));
                    next_slot += 1;
                }
                MenuPanelItem::Separator => slots.push(None),
            }
        }
        let selected = self.menu_selected.min(next_slot.saturating_sub(1));

        let mut visible_widgets = Vec::new();
        let mut clicked = None;
        {
            let App { icons, theme, .. } = self;
            let kind = match layout {
                Layout::Grid => TileKind::Grid,
                Layout::List => TileKind::Row,
            };
            let tile_height = match layout {
                Layout::Grid => GRID_TILE_HEIGHT,
                Layout::List => ROW_HEIGHT,
            };
            let tile_width = grid_tile_width(ui.available_width(), columns);
            let tile_size = Vec2::new(tile_width, tile_height);
            ui.spacing_mut().item_spacing = Vec2::splat(TILE_GAP);

            let mut draw_row = |ui: &mut egui::Ui, row: &[usize]| {
                ui.horizontal(|ui| {
                    for &raw_index in row {
                        let Some(slot) = slots[raw_index] else {
                            continue;
                        };
                        let MenuPanelItem::Tile {
                            name,
                            icon: icon_name,
                            value: widget_value,
                        } = &items[raw_index]
                        else {
                            continue;
                        };
                        let visible = ui
                            .is_rect_visible(egui::Rect::from_min_size(ui.cursor().min, tile_size));
                        if visible {
                            if let (Some(menu_id), Some(_)) = (&current_menu_id, widget_value) {
                                visible_widgets.push((menu_id.clone(), raw_index));
                            }
                        }
                        let (icon, accent) = if visible {
                            let icon = icons
                                .texture(ctx, icon_name.as_deref())
                                .map(|texture| texture.id());
                            let accent = icons.accent(icon_name.as_deref()).unwrap_or(theme.accent);
                            (icon, accent)
                        } else {
                            (None, theme.accent)
                        };
                        let content = Tile {
                            name,
                            detail: None,
                            value: widget_value.as_deref(),
                            icon,
                            selected: slot == selected,
                            favorite: false,
                            accent,
                        };
                        let response =
                            tile(ui, kind, tile_size, theme, &content, egui::Sense::click());
                        if response.clicked() {
                            clicked = Some(slot);
                        }
                        if slot == selected {
                            response.scroll_to_me(None);
                        }
                    }
                });
            };

            let mut row_indices: Vec<usize> = Vec::new();
            for (raw_index, item) in items.iter().enumerate() {
                match item {
                    MenuPanelItem::Separator => {
                        if !row_indices.is_empty() {
                            draw_row(ui, &row_indices);
                            row_indices.clear();
                        }
                        let (rect, _) = ui.allocate_exact_size(
                            Vec2::new(ui.available_width().max(0.0), 9.0),
                            egui::Sense::hover(),
                        );
                        let y = rect.center().y;
                        ui.painter().line_segment(
                            [
                                Pos2::new(rect.left() + 4.0, y),
                                Pos2::new(rect.right() - 4.0, y),
                            ],
                            egui::Stroke::new(1.0_f32, theme.muted),
                        );
                    }
                    MenuPanelItem::Tile { .. } => {
                        row_indices.push(raw_index);
                        if row_indices.len() >= columns {
                            draw_row(ui, &row_indices);
                            row_indices.clear();
                        }
                    }
                }
            }
            if !row_indices.is_empty() {
                draw_row(ui, &row_indices);
            }
        }
        self.visible_widgets = visible_widgets;

        ui.add_space(10.0);
        ui.label(
            RichText::new(
                "Subs:  arrows or h/j/k/l to move  ·  Tab next menu  ·  Enter to open  ·  Esc to go back",
            )
            .color(self.theme.muted),
        );
        clicked
    }
    /// Draws the drag ghost (the pixelated tile following the pointer) and the
    /// drop pixel-splash on top of everything, drives repaints while either is
    /// animating, and clears a finished splash. Called once per frame after the
    /// panel is drawn.
    fn draw_drag_overlay(&mut self, ctx: &Context) {
        if self.splash.as_ref().is_some_and(|splash| !splash.alive()) {
            self.splash = None;
        }

        // The draggable favorite group only exists in the empty-query normal
        // panel. Cancel a drag if another panel or a search took over while
        // the pointer was down, so no ghost follows it into another view.
        let app_panel = !self.show_help
            && self.search.is_none()
            && self.prompt.is_none()
            && !self.menu_mode
            && self.query.trim().is_empty()
            && !self.visible.is_empty();
        if !app_panel {
            self.drag_from = None;
            self.drag_started_at = None;
        }

        if self.drag_from.is_some() {
            if let Some(pointer) = ctx.input(|i| i.pointer.interact_pos()) {
                self.draw_drag_ghost(ctx, pointer);
            }
            // The ladder ramp is time-based; once it freezes, mouse motion
            // drives repaints, so only keep requesting frames while ramping.
            if self
                .drag_started_at
                .is_some_and(|start| start.elapsed() < LADDER_RAMP)
            {
                ctx.request_repaint_after(Duration::from_millis(16));
            }
        }

        if let Some(splash) = &self.splash {
            let progress = splash.progress();
            let painter = ctx.layer_painter(drag_layer());
            for particle in &splash.particles {
                let pos = splash.origin + particle.velocity * progress;
                let [r, g, b, _] = particle.color.to_srgba_unmultiplied();
                let alpha = ((1.0 - progress) * 255.0) as u8;
                painter.rect_filled(
                    Rect::from_center_size(pos, Vec2::splat(particle.size)),
                    0.0,
                    Color32::from_rgba_unmultiplied(r, g, b, alpha),
                );
            }
            ctx.request_repaint_after(Duration::from_millis(16));
        }
    }

    /// Draws the pixelated "ghost" tile that follows the pointer while a
    /// favorite is being dragged, so the user sees what they are moving.
    fn draw_drag_ghost(&self, ctx: &Context, pointer: Pos2) {
        let Some(from) = self.drag_from else { return };
        // Drag indices are positions in the visible favorite group, not raw
        // pins.toml indices (which can include missing desktop entries).
        let Some(&entry_index) = self.visible.get(from) else {
            return;
        };
        let entry = &self.entries[entry_index];
        let level = pixel_level(self.drag_started_at);
        let icon = self
            .icons
            .pixelated_ladder(entry.icon.as_deref())
            .and_then(|ladder| ladder.get(level))
            .map(|texture| texture.id());

        const GHOST_SIZE: f32 = 72.0;
        // Margin between the ghost's edge and its icon, per side.
        const GHOST_ICON_INSET: f32 = 10.0;
        let painter = ctx.layer_painter(drag_layer());
        let rect = Rect::from_center_size(pointer, Vec2::splat(GHOST_SIZE));
        painter.rect_filled(rect, 8.0, self.theme.tile);
        if let Some(icon) = icon {
            let icon_size = GHOST_SIZE - 2.0 * GHOST_ICON_INSET;
            let icon_rect = Rect::from_center_size(pointer, Vec2::splat(icon_size));
            painter.image(
                icon,
                icon_rect,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
        }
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
                value: None,
                icon: None,
                selected: position == highlighted,
                favorite: false,
                accent: self.theme.accent,
            };
            let size = Vec2::new(ui.available_width(), ROW_HEIGHT * 0.75);
            if tile(
                ui,
                TileKind::Row,
                size,
                &self.theme,
                &content,
                egui::Sense::click(),
            )
            .clicked()
            {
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
        // Show a shell result that landed since the last frame, before drawing.
        self.drain_shell_outcome();
        self.drain_stream();
        self.drain_search();
        self.widgets.drain();
        self.visible_widgets.clear();

        let theme = self.theme;
        let search_id = Id::new(SEARCH_ID);
        let input_active = self.search.is_some() || self.prompt.is_some();
        let placeholder = self
            .prompt
            .as_ref()
            .map(|session| session.prompt.clone())
            .or_else(|| self.search.as_ref().map(|session| session.prompt.clone()))
            .unwrap_or_else(|| "Search applications  (: for commands, ? for help)".to_owned());
        // The search box is inert in menu mode except in search/prompt views.
        let typing =
            input_active || (self.vim.mode() == Mode::Insert && !self.show_help && !self.menu_mode);
        if ctx.input(|i| i.pointer.any_click()) {
            self.selection_visible = true;
        }
        let mut click = None;
        let mut picked_command = None;
        let mut menu_clicked = None;
        let mut search_clicked = None;
        let mut favorites_reordered = false;
        let selected_entry_id = self
            .selected_entry()
            .map(|index| self.entries[index].id.clone());

        Panel.show(ctx, &theme, |ui| {
            ui.horizontal(|ui| {
                let width = ui.available_width() - if self.vim.enabled() { 64.0 } else { 0.0 };
                let search = ui
                    .scope(|ui| {
                        ui.set_max_width(width);
                        search_box(ui, search_id, &mut self.query, &placeholder)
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
                    } else if self.prompt.is_some() {
                        self.show_prompt_panel(ui);
                    } else if self.search.is_some() {
                        search_clicked = self.show_search_panel(ui);
                    } else if self.menu_mode {
                        menu_clicked = self.show_menu_panel(ui, ctx);
                    } else if commands::is_command(self.query.trim()) {
                        picked_command = self.show_command_hints(ui);
                    } else if self.visible.is_empty() {
                        self.show_empty_message(ui);
                    } else {
                        let (results_click, reordered) = self.show_results(ui, ctx);
                        favorites_reordered = reordered;
                        click = results_click;
                    }
                });
        });

        // Keep typing focus: egui drops it on Esc/Enter, and the search box
        // should stay live while in insert mode.
        if typing && !ctx.memory(|m| m.has_focus(search_id)) {
            ctx.memory_mut(|m| m.request_focus(search_id));
        }

        if favorites_reordered {
            // The strip reads `state.favorites()` directly, but the normal
            // empty-query list also needs to pick up the new order. Search
            // queries still go through the unchanged ranked `refresh` path.
            self.refresh();
            if let Some(id) = selected_entry_id {
                if let Some(position) = self
                    .visible
                    .iter()
                    .position(|&index| self.entries[index].id.as_str() == id.as_str())
                {
                    self.selected = position;
                    self.scroll_to_selection = true;
                }
            }
        }

        if let Some(index) = menu_clicked {
            self.menu_open_or_activate(index, ctl);
        }

        if let Some(index) = search_clicked {
            self.choose_search_candidate(index, ctl);
        }

        if let Some(spec) = picked_command {
            self.query = commands::completion(spec);
            self.focus_search = true;
            self.cursor_to_end = true;
            if !self.query.ends_with(' ') {
                self.submit_command(ctl);
            }
        }

        self.draw_drag_overlay(ctx);

        match click {
            Some(Click::Launch(entry_index)) => {
                if self.launch(entry_index) {
                    ctl.close_with(0);
                }
            }
            Some(Click::ToggleFavorite(entry_index)) => self.toggle_favorite(entry_index),
            None => {}
        }

        // Widget visibility comes from this frame's menu draw; sync after the
        // click/activation handling so widget activation refresh is included.
        self.sync_widgets(ctx);

        // Spawn the shell this frame's key or click activation asked for. At
        // the end so both activation paths are covered and `ctx` (needed to
        // wake the loop on completion) is in scope.
        if let Some(request) = self.pending_shell.take() {
            self.start_shell(request, ctx);
        }
        if let Some(request) = self.pending_stream.take() {
            self.start_stream(request, ctx);
        }
        if self.pending_search.is_some() {
            self.start_pending_search(ctx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Four 10x10 cells side by side at x = 0, 10, 20 (indices 0, 1, 2).
    fn three_cells() -> Vec<Option<Rect>> {
        (0..3)
            .map(|i| {
                Some(Rect::from_min_size(
                    Pos2::new(i as f32 * 10.0, 0.0),
                    Vec2::splat(10.0),
                ))
            })
            .collect()
    }

    #[test]
    fn grid_drop_target_picks_the_cell_under_the_pointer() {
        let cells = three_cells();
        // Pointer over cell 1.
        assert_eq!(grid_drop_target(Pos2::new(15.0, 5.0), &cells, 0), Some(1));
        // Pointer over cell 2 while dragging cell 0.
        assert_eq!(grid_drop_target(Pos2::new(25.0, 5.0), &cells, 0), Some(2));
    }

    #[test]
    fn grid_drop_target_on_its_own_cell_is_a_no_op() {
        let cells = three_cells();
        // Dropping cell 1 back on cell 1 moves nothing.
        assert_eq!(grid_drop_target(Pos2::new(15.0, 5.0), &cells, 1), None);
    }

    #[test]
    fn grid_drop_target_in_a_gap_falls_back_to_the_nearest_cell() {
        let cells = three_cells();
        // Far right of every cell: nearest is cell 2 (center x = 25).
        assert_eq!(grid_drop_target(Pos2::new(100.0, 5.0), &cells, 0), Some(2));
        // Far left: nearest is cell 0 (center x = 5).
        assert_eq!(grid_drop_target(Pos2::new(-50.0, 5.0), &cells, 2), Some(0));
    }

    #[test]
    fn favorite_outline_neighbors_follow_partial_rows() {
        assert_eq!(favorite_neighbors(0, 3, 2), [false, true, false, true]);
        assert_eq!(favorite_neighbors(1, 3, 2), [false, false, true, false]);
        assert_eq!(favorite_neighbors(2, 3, 2), [true, false, false, false]);
        assert_eq!(favorite_neighbors(0, 3, 0), [false; 4]);
    }

    #[test]
    fn pixel_level_ramps_then_freezes() {
        // Not dragging: level 0 (the level is only drawn mid-drag anyway).
        assert_eq!(pixel_level(None), 0);
        // Just grabbed: still at the finest level.
        assert_eq!(pixel_level(Some(Instant::now())), 0);
    }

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

    #[test]
    fn selection_tint_starts_hidden_and_reveals_on_interaction() {
        let entry = |id: &str, name: &str| Entry {
            id: id.to_owned(),
            name: name.to_owned(),
            generic: None,
            comment: None,
            keywords: Vec::new(),
            categories: Vec::new(),
            icon: None,
            exec: vec![id.to_owned()],
            terminal: false,
        };
        let mut app = App::fixture(
            Config::default(),
            State::fixture(&["firefox"], &[]),
            vec![entry("firefox", "Firefox"), entry("notes", "Notes")],
            Theme::new(palette::fallback(), 0.82),
            IconCache::fixture(),
        );
        assert_eq!(app.selected, 0);
        assert_eq!(app.visible.len(), 2);
        assert!(!app.selection_visible);
        app.move_selection(Move::Right);
        assert!(app.selection_visible);
        assert_eq!(app.selected, 1);
    }

    #[test]
    fn search_order_is_independent_of_favorite_order() {
        let entry = |id: &str, name: &str, keywords: &[&str]| Entry {
            id: id.to_owned(),
            name: name.to_owned(),
            generic: None,
            comment: None,
            keywords: keywords
                .iter()
                .map(|keyword| (*keyword).to_owned())
                .collect(),
            categories: Vec::new(),
            icon: None,
            exec: vec![id.to_owned()],
            terminal: false,
        };
        let entries = vec![
            entry("zulu", "Zulu", &["alpha"]),
            entry("alpha", "Alpha", &[]),
        ];
        let expected = {
            let mut scorer = Scorer::new(Config::default().weights.clone());
            rank(&mut scorer, &entries, "alpha", |_| 0, 50)
        };
        let mut app = App::fixture(
            Config::default(),
            State::fixture(&["zulu"], &[]),
            entries,
            Theme::new(palette::fallback(), 0.82),
            IconCache::fixture(),
        );

        app.set_query_for_test("alpha");

        assert_eq!(app.default_order(), vec![0, 1]);
        assert_ne!(app.visible, app.default_order());
        assert_eq!(app.visible, expected);
    }

    /// A minimal app for menu-logic tests: no entries, empty state, and the
    /// given subs already loaded.
    fn menu_test_app(subs: Vec<Sub>) -> App {
        let mut app = App::fixture(
            Config::default(),
            State::fixture(&[], &[]),
            Vec::new(),
            Theme::new(palette::fallback(), 0.82),
            IconCache::fixture(),
        );
        app.subs = subs;
        app
    }

    /// One menu with the given items and no layout overrides.
    fn test_sub(id: &str, title: &str, items: Vec<(&str, SubAction)>) -> Sub {
        Sub {
            id: id.to_owned(),
            title: title.to_owned(),
            layout: None,
            columns: None,
            items: items
                .into_iter()
                .map(|(label, action)| SubItem {
                    label: label.to_owned(),
                    icon: None,
                    widget: None,
                    action,
                })
                .collect(),
        }
    }

    #[test]
    fn menu_item_count_reflects_the_current_view() {
        let mut app = menu_test_app(vec![
            test_sub(
                "net",
                "Network",
                vec![(
                    "restart",
                    SubAction::Command {
                        line: "columns 4".into(),
                    },
                )],
            ),
            test_sub("sys", "System", vec![]),
        ]);
        app.menu_mode = true;
        app.menu_stack = vec![MenuView::Menus];
        // The root view lists every menu.
        assert_eq!(app.menu_item_count(), 2);
        // Drilling into the first menu shows just its items.
        app.menu_stack.push(MenuView::Sub(0));
        assert_eq!(app.menu_item_count(), 1);
    }

    #[test]
    fn menu_layout_columns_root_is_global_and_sub_can_override() {
        let mut sub = test_sub("net", "Network", vec![]);
        sub.layout = Some(Layout::Grid);
        sub.columns = Some(3);
        let mut app = menu_test_app(vec![sub]);
        app.menu_mode = true;
        app.menu_stack = vec![MenuView::Menus];

        // The root view falls back to the global settings.
        let (root_layout, root_columns) = app.menu_layout_columns();
        assert_eq!(root_layout, app.config.layout);
        assert_eq!(root_columns, app.columns());

        // Inside the menu, its own overrides win.
        app.menu_stack.push(MenuView::Sub(0));
        let (layout, columns) = app.menu_layout_columns();
        assert_eq!(layout, Layout::Grid);
        assert_eq!(columns, 3);
    }

    #[test]
    fn menu_command_with_subs_enters_menu_mode() {
        let mut app = menu_test_app(vec![test_sub("net", "Network", vec![])]);
        let mut ctl = Control::default();

        app.run_command(Command::Menu, &mut ctl);

        assert!(app.menu_mode);
        assert_eq!(app.menu_stack, vec![MenuView::Menus]);
        assert_eq!(app.menu_selected, 0);
    }

    #[test]
    fn menu_command_with_no_subs_reports_instead_of_opening() {
        let mut app = menu_test_app(vec![]);
        let mut ctl = Control::default();

        app.run_command(Command::Menu, &mut ctl);

        assert!(app.message.is_some());
        assert!(!app.menu_mode);
        assert!(!ctl.should_close);
    }

    #[test]
    fn root_view_opens_the_selected_menu() {
        let mut app = menu_test_app(vec![
            test_sub("net", "Network", vec![]),
            test_sub("sys", "System", vec![]),
        ]);
        app.menu_mode = true;
        app.menu_stack = vec![MenuView::Menus];
        let mut ctl = Control::default();

        app.menu_open_or_activate(1, &mut ctl);

        assert_eq!(app.menu_stack, vec![MenuView::Menus, MenuView::Sub(1)]);
        assert_eq!(app.menu_selected, 0);
        assert!(!ctl.should_close);
    }

    #[test]
    fn submenu_action_drills_into_the_target_menu() {
        let mut app = menu_test_app(vec![
            test_sub(
                "main",
                "Main",
                vec![(
                    "more",
                    SubAction::Submenu {
                        menu: "advanced".into(),
                    },
                )],
            ),
            test_sub("advanced", "Advanced", vec![]),
        ]);
        app.menu_mode = true;
        app.menu_stack = vec![MenuView::Menus, MenuView::Sub(0)];
        let mut ctl = Control::default();

        app.menu_open_or_activate(0, &mut ctl);

        assert_eq!(app.menu_stack.last(), Some(&MenuView::Sub(1)));
        assert!(!ctl.should_close);
    }

    #[test]
    fn launch_with_a_missing_id_reports_instead_of_closing() {
        let mut app = menu_test_app(vec![test_sub(
            "main",
            "Main",
            vec![(
                "ghost",
                SubAction::Launch {
                    id: "no-such-app".into(),
                },
            )],
        )]);
        app.menu_mode = true;
        app.menu_stack = vec![MenuView::Menus, MenuView::Sub(0)];
        let mut ctl = Control::default();

        app.menu_open_or_activate(0, &mut ctl);

        assert!(app.message.is_some(), "a missing app should show a message");
        assert!(!ctl.should_close, "a failed launch must not close");
    }

    #[test]
    fn command_action_runs_the_line_with_or_without_the_colon() {
        // Without the prefix (the schema's form).
        let mut app = menu_test_app(vec![test_sub(
            "main",
            "Main",
            vec![(
                "cols",
                SubAction::Command {
                    line: "columns 7".into(),
                },
            )],
        )]);
        app.menu_mode = true;
        app.menu_stack = vec![MenuView::Menus, MenuView::Sub(0)];
        let mut ctl = Control::default();
        app.menu_open_or_activate(0, &mut ctl);
        assert_eq!(app.config.grid_columns, 7);
        assert!(!ctl.should_close);

        // With the prefix already present.
        let mut app = menu_test_app(vec![test_sub(
            "main",
            "Main",
            vec![(
                "cols",
                SubAction::Command {
                    line: ":columns 9".into(),
                },
            )],
        )]);
        app.menu_mode = true;
        app.menu_stack = vec![MenuView::Menus, MenuView::Sub(0)];
        let mut ctl = Control::default();
        app.menu_open_or_activate(0, &mut ctl);
        assert_eq!(app.config.grid_columns, 9);
    }

    #[test]
    fn command_action_tolerates_surrounding_whitespace() {
        // A stray leading space must not produce ": columns 4" with an empty
        // command name: `commands::parse` splits on whitespace, so prepending
        // the prefix stays correct however the line is padded.
        let mut app = menu_test_app(vec![test_sub(
            "main",
            "Main",
            vec![(
                "cols",
                SubAction::Command {
                    line: "  columns 4  ".into(),
                },
            )],
        )]);
        app.menu_mode = true;
        app.menu_stack = vec![MenuView::Menus, MenuView::Sub(0)];
        let mut ctl = Control::default();
        app.menu_open_or_activate(0, &mut ctl);
        assert_eq!(app.config.grid_columns, 4);
    }

    /// Injects a key press into `ctx` so `handle_keys` sees it.
    fn press_key(ctx: &egui::Context, key: egui::Key) {
        ctx.input_mut(|i| {
            i.events.push(egui::Event::Key {
                key,
                physical_key: Some(key),
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::default(),
            });
        });
    }

    fn shell_request(command: &str, view: bool) -> ShellRequest {
        ShellRequest {
            command: command.to_owned(),
            selection: "Go".to_owned(),
            query: String::new(),
            timeout_ms: Some(5000),
            view,
        }
    }

    /// Calls `drain_shell_outcome` until the shell has finished (its handle is
    /// cleared), then returns. Panics if it does not finish in time.
    fn drain_until_done(app: &mut App) {
        for _ in 0..500 {
            app.drain_shell_outcome();
            if app.shell.is_none() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the shell did not finish in time");
    }

    #[test]
    fn menu_shell_message_action_defers_the_spawn() {
        let mut app = menu_test_app(vec![test_sub(
            "main",
            "Main",
            vec![(
                "go",
                SubAction::Shell {
                    command: "echo hello".into(),
                    on_output: OutputMode::Message,
                    timeout_ms: Some(5000),
                    refresh_ms: None,
                },
            )],
        )]);
        app.menu_mode = true;
        app.menu_stack = vec![MenuView::Menus, MenuView::Sub(0)];
        let mut ctl = Control::default();

        app.menu_open_or_activate(0, &mut ctl);

        // The spawn is deferred, not run here: only a request is stashed.
        let request = app.pending_shell.take().expect("a pending shell request");
        assert_eq!(request.command, "echo hello");
        assert!(!request.view);
        assert_eq!(request.timeout_ms, Some(5000));
        assert!(app.shell.is_none(), "nothing spawns until update()");
    }

    #[test]
    fn menu_shell_view_action_sets_the_view_flag() {
        let mut app = menu_test_app(vec![test_sub(
            "main",
            "Main",
            vec![(
                "go",
                SubAction::Shell {
                    command: "date".into(),
                    on_output: OutputMode::View,
                    timeout_ms: None,
                    refresh_ms: None,
                },
            )],
        )]);
        app.menu_mode = true;
        app.menu_stack = vec![MenuView::Menus, MenuView::Sub(0)];
        let mut ctl = Control::default();

        app.menu_open_or_activate(0, &mut ctl);

        let request = app.pending_shell.take().expect("a pending shell request");
        assert!(request.view);
        assert_eq!(request.timeout_ms, None);
    }

    #[test]
    fn start_shell_shows_the_running_hint() {
        let mut app = menu_test_app(vec![]);
        let ctx = egui::Context::default();

        app.start_shell(shell_request("true", false), &ctx);

        assert_eq!(app.message.as_deref(), Some("running: Go"));
        assert!(app.shell.is_some());
        // Let the (instant) command finish and be reaped before the test ends.
        drain_until_done(&mut app);
    }

    #[test]
    fn drain_message_mode_sets_the_message_row() {
        let mut app = menu_test_app(vec![]);
        let ctx = egui::Context::default();

        app.start_shell(shell_request("echo hello", false), &ctx);
        drain_until_done(&mut app);

        assert_eq!(app.message.as_deref(), Some("hello"));
        assert!(app.shell_view.is_none());
        assert!(app.shell.is_none());
    }

    #[test]
    fn drain_view_mode_fills_the_panel() {
        let mut app = menu_test_app(vec![]);
        let ctx = egui::Context::default();

        app.start_shell(shell_request("echo hello", true), &ctx);
        drain_until_done(&mut app);

        assert_eq!(app.shell_view.as_deref(), Some("hello\n"));
        assert!(
            app.message.is_none(),
            "a successful view run clears the message"
        );
        assert!(app.shell.is_none());
    }

    #[test]
    fn menu_view_is_dismissed_by_enter_and_escape() {
        let mut app = menu_test_app(vec![test_sub("main", "Main", vec![])]);
        app.menu_mode = true;
        app.menu_stack = vec![MenuView::Menus, MenuView::Sub(0)];
        let mut ctl = Control::default();

        // Enter dismisses the view, back to the same menu.
        app.shell_view = Some("hello\n".to_owned());
        let ctx = egui::Context::default();
        press_key(&ctx, egui::Key::Enter);
        app.handle_keys(&ctx, &mut ctl);
        assert!(app.shell_view.is_none());
        assert_eq!(app.menu_stack, vec![MenuView::Menus, MenuView::Sub(0)]);

        // Escape dismisses it too.
        app.shell_view = Some("hello\n".to_owned());
        let ctx = egui::Context::default();
        press_key(&ctx, egui::Key::Escape);
        app.handle_keys(&ctx, &mut ctl);
        assert!(app.shell_view.is_none());
    }

    #[test]
    fn menu_keys_are_inert_while_the_view_is_open() {
        let mut app = menu_test_app(vec![test_sub(
            "main",
            "Main",
            vec![
                ("a", SubAction::Launch { id: "x".into() }),
                ("b", SubAction::Launch { id: "y".into() }),
            ],
        )]);
        app.menu_mode = true;
        app.menu_stack = vec![MenuView::Menus, MenuView::Sub(0)];
        app.menu_selected = 0;
        app.shell_view = Some("hello\n".to_owned());
        let mut ctl = Control::default();

        // An arrow key must not move the selection while the view is open.
        let ctx = egui::Context::default();
        press_key(&ctx, egui::Key::ArrowDown);
        app.handle_keys(&ctx, &mut ctl);

        assert_eq!(app.menu_selected, 0);
        assert!(app.shell_view.is_some(), "the view stays until Esc/Enter");
    }

    fn test_tab_subs() -> Vec<Sub> {
        vec![
            test_sub("net", "Network", vec![]),
            test_sub("sys", "System", vec![]),
            test_sub("tools", "Tools", vec![]),
        ]
    }

    #[test]
    fn tab_outside_menu_opens_root_and_preserves_query() {
        let mut app = menu_test_app(test_tab_subs());
        app.query = "fi".to_owned();
        app.message = Some("stale".to_owned());
        let mut ctl = Control::default();
        let ctx = egui::Context::default();
        press_key(&ctx, egui::Key::Tab);
        app.handle_keys(&ctx, &mut ctl);

        assert!(app.menu_mode);
        assert_eq!(app.menu_stack, vec![MenuView::Menus]);
        assert_eq!(app.menu_selected, 0);
        assert_eq!(app.query, "fi");
        assert!(app.message.is_none());
    }

    #[test]
    fn tab_in_root_cycles_menus_with_wrap() {
        let mut app = menu_test_app(test_tab_subs());
        app.menu_mode = true;
        app.menu_stack = vec![MenuView::Menus];
        app.menu_selected = 0;
        let mut ctl = Control::default();

        for expected in [1, 2, 0] {
            let ctx = egui::Context::default();
            press_key(&ctx, egui::Key::Tab);
            app.handle_keys(&ctx, &mut ctl);
            assert_eq!(app.menu_selected, expected);
            assert_eq!(app.menu_stack, vec![MenuView::Menus]);
        }
    }

    #[test]
    fn tab_in_submenu_jumps_to_next_top_level_menu() {
        let mut app = menu_test_app(test_tab_subs());
        app.menu_mode = true;
        app.menu_stack = vec![MenuView::Menus, MenuView::Sub(0)];
        app.menu_selected = 2;
        let mut ctl = Control::default();

        for expected in [1, 2, 0] {
            let ctx = egui::Context::default();
            press_key(&ctx, egui::Key::Tab);
            app.handle_keys(&ctx, &mut ctl);
            assert_eq!(
                app.menu_stack,
                vec![MenuView::Menus, MenuView::Sub(expected)]
            );
            assert_eq!(app.menu_selected, 0);
        }
    }

    #[test]
    fn tab_keeps_command_completion_priority() {
        let mut app = menu_test_app(test_tab_subs());
        app.query = ":lay".to_owned();
        app.selected = 0;
        let mut ctl = Control::default();
        let ctx = egui::Context::default();
        press_key(&ctx, egui::Key::Tab);
        app.handle_keys(&ctx, &mut ctl);

        assert!(!app.menu_mode, "command Tab must complete, not open menus");
        assert!(app.query.starts_with(":layout"), "query: {:?}", app.query);
    }

    #[test]
    fn tab_is_inert_in_help_and_shell_view() {
        let mut ctl = Control::default();

        let mut helping = menu_test_app(test_tab_subs());
        helping.show_help = true;
        let ctx = egui::Context::default();
        press_key(&ctx, egui::Key::Tab);
        helping.handle_keys(&ctx, &mut ctl);
        assert!(helping.show_help);
        assert!(!helping.menu_mode);

        let mut viewing = menu_test_app(test_tab_subs());
        viewing.menu_mode = true;
        viewing.menu_stack = vec![MenuView::Menus, MenuView::Sub(0)];
        viewing.shell_view = Some("out\n".to_owned());
        let ctx = egui::Context::default();
        press_key(&ctx, egui::Key::Tab);
        viewing.handle_keys(&ctx, &mut ctl);
        assert_eq!(viewing.menu_stack, vec![MenuView::Menus, MenuView::Sub(0)]);
        assert!(viewing.shell_view.is_some());
    }

    #[test]
    fn tab_with_no_subs_does_nothing() {
        let mut app = menu_test_app(Vec::new());
        let mut ctl = Control::default();
        let ctx = egui::Context::default();
        press_key(&ctx, egui::Key::Tab);
        app.handle_keys(&ctx, &mut ctl);

        assert!(!app.menu_mode);
        assert!(app.menu_stack.is_empty());
    }

    fn widget_item() -> SubItem {
        SubItem {
            label: "Disk".to_owned(),
            icon: None,
            widget: Some("text".to_owned()),
            action: SubAction::Shell {
                command: "echo 42".to_owned(),
                on_output: OutputMode::Widget,
                timeout_ms: None,
                refresh_ms: Some(2000),
            },
        }
    }

    #[test]
    fn menu_widget_activation_stays_in_menu_and_defers_to_runtime() {
        let mut app = menu_test_app(vec![test_sub("main", "Main", vec![])]);
        app.subs[0].items.push(widget_item());
        app.menu_mode = true;
        app.menu_stack = vec![MenuView::Menus, MenuView::Sub(0)];
        let mut ctl = Control::default();

        app.menu_open_or_activate(0, &mut ctl);

        assert!(app.menu_mode);
        assert!(app.pending_shell.is_none());
        assert!(app.pending_stream.is_none());
        assert!(app.shell.is_none());
    }

    #[test]
    fn menu_stream_action_defers_spawn() {
        let mut app = menu_test_app(vec![test_sub(
            "main",
            "Main",
            vec![(
                "live",
                SubAction::Shell {
                    command: "while true; do date; sleep 1; done".to_owned(),
                    on_output: OutputMode::Stream,
                    timeout_ms: None,
                    refresh_ms: None,
                },
            )],
        )]);
        app.menu_mode = true;
        app.menu_stack = vec![MenuView::Menus, MenuView::Sub(0)];
        let mut ctl = Control::default();

        app.menu_open_or_activate(0, &mut ctl);

        let request = app.pending_stream.take().expect("a pending stream request");
        assert_eq!(request.command, "while true; do date; sleep 1; done");
        assert!(app.shell_view.is_none());
    }

    #[test]
    fn separator_items_are_not_selectable_and_split_rows() {
        let mut app = menu_test_app(vec![test_sub(
            "main",
            "Main",
            vec![
                ("one", SubAction::Launch { id: "one".into() }),
                ("", SubAction::Separator),
                ("two", SubAction::Launch { id: "two".into() }),
                ("three", SubAction::Launch { id: "three".into() }),
            ],
        )]);
        app.config.grid_columns = 2;
        app.menu_mode = true;
        app.menu_stack = vec![MenuView::Menus, MenuView::Sub(0)];
        assert_eq!(app.menu_item_count(), 3);
        let rows = app.menu_row_lengths(2);
        assert_eq!(rows, vec![1, 2]);
        assert_eq!(app.menu_slot_to_raw(0, 0), Some(0));
        assert_eq!(app.menu_slot_to_raw(0, 1), Some(2));
        assert_eq!(app.menu_slot_to_raw(0, 2), Some(3));
        assert_eq!(nav::step_rows(&rows, 0, Move::Down), 1);
        assert_eq!(nav::step_rows(&rows, 1, Move::Right), 2);
    }

    #[test]
    fn search_action_opens_session_and_escape_restores_query() {
        let mut app = menu_test_app(vec![test_sub(
            "main",
            "Main",
            vec![(
                "find",
                SubAction::Search {
                    command: "printf 'a\\nb\\n'".to_owned(),
                    prompt: "Find files".to_owned(),
                    select: "true".to_owned(),
                    timeout_ms: Some(5000),
                },
            )],
        )]);
        app.query = "old".to_owned();
        app.last_query = "old".to_owned();
        app.menu_mode = true;
        app.menu_stack = vec![MenuView::Menus, MenuView::Sub(0)];
        let mut ctl = Control::default();
        app.menu_open_or_activate(0, &mut ctl);

        let session = app.search.as_ref().expect("search session");
        assert_eq!(session.prompt, "Find files");
        assert!(session.loading);
        assert_eq!(session.saved_query, "old");
        assert_eq!(app.query, "");
        assert!(app.pending_search.is_some());

        let ctx = egui::Context::default();
        press_key(&ctx, egui::Key::Escape);
        app.handle_keys(&ctx, &mut ctl);
        assert!(app.search.is_none());
        assert_eq!(app.query, "old");
        assert!(app.menu_mode);
    }

    #[test]
    fn prompt_action_opens_prompt_and_escape_restores_query() {
        let mut app = menu_test_app(vec![test_sub(
            "main",
            "Main",
            vec![(
                "notify",
                SubAction::Prompt {
                    command: "true".to_owned(),
                    prompt: "Notification text".to_owned(),
                },
            )],
        )]);
        app.query = "old".to_owned();
        app.last_query = "old".to_owned();
        app.menu_mode = true;
        app.menu_stack = vec![MenuView::Menus, MenuView::Sub(0)];
        let mut ctl = Control::default();
        app.menu_open_or_activate(0, &mut ctl);

        let session = app.prompt.as_ref().expect("prompt session");
        assert_eq!(session.prompt, "Notification text");
        assert_eq!(session.saved_query, "old");
        assert_eq!(app.query, "");

        let ctx = egui::Context::default();
        press_key(&ctx, egui::Key::Escape);
        app.handle_keys(&ctx, &mut ctl);
        assert!(app.prompt.is_none());
        assert_eq!(app.query, "old");
        assert!(app.menu_mode);
    }

    #[test]
    fn prompt_enter_ignores_empty_and_runs_nonempty() {
        let mut app = menu_test_app(vec![test_sub(
            "main",
            "Main",
            vec![(
                "notify",
                SubAction::Prompt {
                    command: "true".to_owned(),
                    prompt: "Message".to_owned(),
                },
            )],
        )]);
        app.menu_mode = true;
        app.menu_stack = vec![MenuView::Menus, MenuView::Sub(0)];
        let mut ctl = Control::default();
        app.menu_open_or_activate(0, &mut ctl);

        let ctx = egui::Context::default();
        press_key(&ctx, egui::Key::Enter);
        app.handle_keys(&ctx, &mut ctl);
        assert!(!ctl.should_close, "empty prompt input is ignored");
        assert!(app.prompt.is_some());

        app.query = "hello".to_owned();
        let ctx = egui::Context::default();
        press_key(&ctx, egui::Key::Enter);
        app.handle_keys(&ctx, &mut ctl);
        assert!(ctl.should_close, "non-empty prompt runs the command");
    }

    #[test]
    fn search_mode_filters_and_enter_runs_selection() {
        let mut app = menu_test_app(Vec::new());
        app.menu_mode = true;
        app.menu_stack = vec![MenuView::Menus, MenuView::Sub(0)];
        app.search = Some(SearchSession {
            prompt: "Find".to_owned(),
            select: "true".to_owned(),
            candidates: vec!["notes/firefox-notes.txt".to_owned(), "other.txt".to_owned()],
            filtered: Vec::new(),
            selected: 0,
            loading: false,
            active: None,
            last_query: String::new(),
            saved_query: String::new(),
        });
        app.query = "firefox".to_owned();
        app.last_query = "old".to_owned();
        app.refresh_if_query_changed();
        assert_eq!(app.search.as_ref().unwrap().filtered, vec![0]);

        let mut ctl = Control::default();
        let ctx = egui::Context::default();
        press_key(&ctx, egui::Key::Enter);
        app.handle_keys(&ctx, &mut ctl);
        assert!(ctl.should_close, "Enter runs action.select and closes");
    }

    #[test]
    fn dismissing_a_live_stream_view_kills_the_stream() {
        let mut app = menu_test_app(vec![test_sub("main", "Main", vec![])]);
        app.menu_mode = true;
        app.menu_stack = vec![MenuView::Menus, MenuView::Sub(0)];
        let ctx = egui::Context::default();
        app.start_stream(shell_request("sleep 30", false), &ctx);
        assert!(app.stream.is_some());
        assert!(app.shell_view.is_some());
        let mut ctl = Control::default();
        press_key(&ctx, egui::Key::Escape);
        app.handle_keys(&ctx, &mut ctl);
        assert!(app.stream.is_none());
        assert!(app.shell_view.is_none());
    }
}
