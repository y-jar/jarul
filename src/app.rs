use std::process::Command;

use egui::{Align2, Color32, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2};

use crate::config::Config;
use crate::entries::Entry;
use crate::icons::IconCache;
use crate::matcher::{rank, Scorer};
use crate::overlay::{Control, Ui};
use crate::palette::{self, Palette};
use crate::state::State;

const CELL_W: f32 = 112.0;
const CELL_H: f32 = 92.0;
const CELL_ICON: f32 = 48.0;

pub struct App {
    config: Config,
    state: State,
    entries: Vec<Entry>,
    scorer: Scorer,
    palette: Palette,
    icons: IconCache,
    query: String,
    last_query: Option<String>,
    filtered: Vec<usize>,
    selected: usize,
    first_frame: bool,
    scroll_to_selection: bool,
    pinned_entries: Vec<usize>,
}

impl App {
    pub fn new() -> App {
        let config = Config::load();
        let state = State::load();
        let entries = crate::entries::discover();
        let palette = palette::resolve(config.palette_mode, config.wallpaper_path.as_deref());
        let scorer = Scorer::new(config.weights.clone());
        let pinned_entries = state
            .pins()
            .iter()
            .filter_map(|id| entries.iter().position(|e| &e.id == id))
            .collect();

        App {
            config,
            state,
            entries,
            scorer,
            palette,
            icons: IconCache::new(),
            query: String::new(),
            last_query: None,
            filtered: Vec::new(),
            selected: 0,
            first_frame: true,
            scroll_to_selection: false,
            pinned_entries,
        }
    }

    fn apply_visuals(&self, ctx: &egui::Context) {
        let p = self.palette;
        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = color(p.bg);
        visuals.window_fill = color(p.surface);
        visuals.extreme_bg_color = color(p.surface_raised);
        visuals.faint_bg_color = color(p.bg);
        visuals.override_text_color = Some(color(p.text));
        visuals.selection.bg_fill = color(p.surface_raised);
        visuals.selection.stroke = Stroke::new(1.0_f32, color(p.accent));
        visuals.widgets.noninteractive.bg_fill = color(p.surface);
        visuals.widgets.inactive.bg_fill = color(p.surface_raised);
        visuals.widgets.hovered.bg_fill = color(p.surface_raised);
        visuals.widgets.active.bg_fill = color(p.surface_raised);
        visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, color(p.text_muted));
        visuals.widgets.inactive.corner_radius = egui::CornerRadius::same(8);
        visuals.widgets.hovered.corner_radius = egui::CornerRadius::same(8);
        visuals.widgets.active.corner_radius = egui::CornerRadius::same(8);
        ctx.set_visuals(visuals);
    }

    fn recompute(&mut self) {
        let query = self.query.clone();
        if self.last_query.as_deref() == Some(query.as_str()) {
            return;
        }
        self.last_query = Some(query.clone());

        let query = query.trim();
        self.filtered = if query.is_empty() {
            (0..self.entries.len())
                .filter(|&i| !self.state.is_pinned(&self.entries[i].id))
                .collect()
        } else {
            let usage = |id: &str| self.state.usage(id);
            rank(
                &mut self.scorer,
                &self.entries,
                query,
                usage,
                self.config.result_limit,
            )
            .into_iter()
            .filter(|&i| !self.state.is_pinned(&self.entries[i].id))
            .collect()
        };
        self.selected = 0;
        self.scroll_to_selection = true;
    }

    fn move_selection(&mut self, dir: MoveDir) {
        if self.filtered.is_empty() {
            return;
        }
        let len = self.filtered.len();
        let cols = match self.config.layout {
            crate::config::Layout::Grid => self.config.grid_columns as usize,
            crate::config::Layout::List => 1,
        };
        let new = match dir {
            MoveDir::Down => {
                if cols > 1 {
                    (self.selected + cols).min(len - 1)
                } else {
                    (self.selected + 1).min(len - 1)
                }
            }
            MoveDir::Up => {
                if cols > 1 {
                    self.selected.saturating_sub(cols)
                } else {
                    self.selected.saturating_sub(1)
                }
            }
            MoveDir::Left => {
                if !self.selected.is_multiple_of(cols) {
                    self.selected - 1
                } else {
                    self.selected
                }
            }
            MoveDir::Right => {
                if self.selected % cols < cols - 1 && self.selected + 1 < len {
                    self.selected + 1
                } else {
                    self.selected
                }
            }
            MoveDir::First => 0,
            MoveDir::Last => len - 1,
        };
        if new != self.selected {
            self.selected = new;
            self.scroll_to_selection = true;
        }
    }

    fn launch(&mut self, entry_index: usize) {
        let entry = &self.entries[entry_index];
        let mut cmd = Command::new(&entry.exec[0]);
        cmd.args(&entry.exec[1..]);
        match cmd.spawn() {
            Ok(_) => {
                self.state.bump(&entry.id);
            }
            Err(err) => {
                eprintln!("jarul: failed to launch {}: {err}", entry.id);
            }
        }
    }

    fn toggle_pin(&mut self, entry_index: usize) {
        let id = self.entries[entry_index].id.clone();
        if self.state.is_pinned(&id) {
            self.state.unpin(&id);
            self.pinned_entries.retain(|&i| i != entry_index);
        } else {
            self.state.pin(&id);
            self.pinned_entries.push(entry_index);
        }
        self.last_query = None;
    }
}

enum MoveDir {
    Down,
    Up,
    Left,
    Right,
    First,
    Last,
}

fn color(c: [u8; 3]) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
}

fn truncate(text: &str, max: usize) -> String {
    let mut out: String = text.chars().take(max).collect();
    if text.chars().count() > max {
        out.push('…');
    }
    out
}

impl Ui for App {
    fn exit_code_on_close(&self) -> i32 {
        0
    }

    fn update(&mut self, ctx: &egui::Context, ctl: &mut Control) {
        self.apply_visuals(ctx);

        if self.first_frame {
            self.first_frame = false;
            ctx.memory_mut(|m| m.request_focus(egui::Id::new("query")));
        }

        let (esc, enter, down, up, left, right, home, end, shift_enter) = ctx.input(|i| {
            (
                i.key_pressed(egui::Key::Escape),
                i.key_pressed(egui::Key::Enter),
                i.key_pressed(egui::Key::ArrowDown),
                i.key_pressed(egui::Key::ArrowUp),
                i.key_pressed(egui::Key::ArrowLeft),
                i.key_pressed(egui::Key::ArrowRight),
                i.key_pressed(egui::Key::Home),
                i.key_pressed(egui::Key::End),
                i.modifiers.shift && i.key_pressed(egui::Key::Enter),
            )
        });

        if esc {
            ctl.close = true;
            return;
        }

        self.recompute();

        if enter && !self.filtered.is_empty() && !shift_enter {
            let entry_index = self.filtered[self.selected.min(self.filtered.len() - 1)];
            self.launch(entry_index);
            ctl.close = true;
            ctl.exit_code = Some(0);
            return;
        }
        if shift_enter && !self.filtered.is_empty() {
            let entry_index = self.filtered[self.selected.min(self.filtered.len() - 1)];
            self.toggle_pin(entry_index);
            self.recompute();
        }
        if down {
            self.move_selection(MoveDir::Down);
        }
        if up {
            self.move_selection(MoveDir::Up);
        }
        if left {
            self.move_selection(MoveDir::Left);
        }
        if right {
            self.move_selection(MoveDir::Right);
        }
        if home {
            self.move_selection(MoveDir::First);
        }
        if end {
            self.move_selection(MoveDir::Last);
        }

        if self.config.vim_bindings {
            let (j, k, h, l, g, shift_g) = ctx.input(|i| {
                (
                    i.key_pressed(egui::Key::J),
                    i.key_pressed(egui::Key::K),
                    i.key_pressed(egui::Key::H),
                    i.key_pressed(egui::Key::L),
                    i.key_pressed(egui::Key::G),
                    i.modifiers.shift && i.key_pressed(egui::Key::G),
                )
            });
            if j {
                self.move_selection(MoveDir::Down);
            }
            if k {
                self.move_selection(MoveDir::Up);
            }
            if h {
                self.move_selection(MoveDir::Left);
            }
            if l {
                self.move_selection(MoveDir::Right);
            }
            if g {
                self.move_selection(MoveDir::First);
            }
            if shift_g {
                self.move_selection(MoveDir::Last);
            }
        }

        let p = self.palette;
        let accent = color(p.accent);
        let text = color(p.text);
        let muted = color(p.text_muted);

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(color(p.bg))
                    .stroke(Stroke::new(1.0_f32, color(p.line)))
                    .corner_radius(egui::CornerRadius::same(12))
                    .inner_margin(egui::Margin::same(14)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let search = ui.add_sized(
                        [ui.available_width(), 34.0],
                        egui::TextEdit::singleline(&mut self.query)
                            .id(egui::Id::new("query"))
                            .hint_text("Search applications"),
                    );
                    if search.changed() {
                        self.selected = 0;
                        self.scroll_to_selection = true;
                    }
                    ctl.cursor_rect = Some(search.rect);
                });
                ui.add_space(10.0);

                egui::ScrollArea::vertical()
                    .id_salt("results-scroll")
                    .show(ui, |ui| {
                        if self.query.trim().is_empty() && !self.pinned_entries.is_empty() {
                            ui.label(
                                egui::RichText::new("Pinned")
                                    .font(FontId::proportional(11.0))
                                    .color(muted),
                            );
                            ui.horizontal_wrapped(|ui| {
                                let pinned: Vec<usize> = self.pinned_entries.clone();
                                for entry_index in pinned {
                                    let (name, icon) = {
                                        let entry = &self.entries[entry_index];
                                        (entry.name.clone(), entry.icon.clone())
                                    };
                                    let size = Vec2::new(CELL_ICON + 16.0, CELL_ICON + 22.0);
                                    let (rect, response) =
                                        ui.allocate_exact_size(size, Sense::click());
                                    if ui.is_rect_visible(rect) {
                                        let painter = ui.painter();
                                        painter.rect_filled(rect, 8.0, color(p.surface));
                                        let icon_rect = Rect::from_center_size(
                                            Pos2::new(
                                                rect.center().x,
                                                rect.top() + CELL_ICON / 2.0 + 4.0,
                                            ),
                                            Vec2::splat(CELL_ICON),
                                        );
                                        if let Some(tex) = self.icons.texture(ctx, icon.as_deref())
                                        {
                                            painter.image(
                                                tex.id(),
                                                icon_rect,
                                                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                                                Color32::WHITE,
                                            );
                                        }
                                        painter.text(
                                            Pos2::new(rect.center().x, icon_rect.bottom() + 8.0),
                                            Align2::CENTER_CENTER,
                                            truncate(&name, 12),
                                            FontId::proportional(10.0),
                                            text,
                                        );
                                    }
                                    if response.clicked() {
                                        self.launch(entry_index);
                                        ctl.close = true;
                                        ctl.exit_code = Some(0);
                                    }
                                    if response.secondary_clicked() {
                                        self.toggle_pin(entry_index);
                                        self.recompute();
                                    }
                                }
                            });
                            ui.add_space(8.0);
                            ui.separator();
                            ui.add_space(6.0);
                        }

                        if self.entries.is_empty() {
                            ui.vertical_centered(|ui| {
                                ui.label(
                                    egui::RichText::new("No applications found")
                                        .font(FontId::proportional(14.0))
                                        .color(muted),
                                );
                            });
                        } else if self.filtered.is_empty() {
                            ui.vertical_centered(|ui| {
                                ui.label(
                                    egui::RichText::new("No matches")
                                        .font(FontId::proportional(14.0))
                                        .color(muted),
                                );
                            });
                        } else {
                            match self.config.layout {
                                crate::config::Layout::Grid => {
                                    let cols = self.config.grid_columns as usize;
                                    let filtered: Vec<usize> = self.filtered.clone();
                                    egui::Grid::new("results-grid")
                                        .num_columns(cols)
                                        .spacing([10.0, 8.0])
                                        .show(ui, |ui| {
                                            for (i, entry_index) in filtered.into_iter().enumerate()
                                            {
                                                let (name, icon) = {
                                                    let entry = &self.entries[entry_index];
                                                    (entry.name.clone(), entry.icon.clone())
                                                };
                                                let (rect, response) = ui.allocate_exact_size(
                                                    Vec2::new(CELL_W, CELL_H),
                                                    Sense::click(),
                                                );
                                                let is_selected = i == self.selected;
                                                if ui.is_rect_visible(rect) {
                                                    let painter = ui.painter();
                                                    painter.rect_filled(
                                                        rect,
                                                        8.0,
                                                        if is_selected {
                                                            color(p.surface_raised)
                                                        } else {
                                                            color(p.surface)
                                                        },
                                                    );
                                                    if is_selected {
                                                        painter.rect_stroke(
                                                            rect,
                                                            8.0,
                                                            Stroke::new(2.0_f32, accent),
                                                            StrokeKind::Inside,
                                                        );
                                                    }
                                                    let icon_rect = Rect::from_center_size(
                                                        Pos2::new(
                                                            rect.center().x,
                                                            rect.top() + CELL_ICON / 2.0 + 6.0,
                                                        ),
                                                        Vec2::splat(CELL_ICON),
                                                    );
                                                    if let Some(tex) =
                                                        self.icons.texture(ctx, icon.as_deref())
                                                    {
                                                        painter.image(
                                                            tex.id(),
                                                            icon_rect,
                                                            Rect::from_min_max(
                                                                Pos2::ZERO,
                                                                Pos2::new(1.0, 1.0),
                                                            ),
                                                            Color32::WHITE,
                                                        );
                                                    }
                                                    painter.text(
                                                        Pos2::new(
                                                            rect.center().x,
                                                            icon_rect.bottom() + 6.0,
                                                        ),
                                                        Align2::CENTER_CENTER,
                                                        truncate(&name, 14),
                                                        FontId::proportional(11.0),
                                                        text,
                                                    );
                                                }
                                                if response.clicked() {
                                                    self.launch(entry_index);
                                                    ctl.close = true;
                                                    ctl.exit_code = Some(0);
                                                }
                                                if response.secondary_clicked() {
                                                    self.toggle_pin(entry_index);
                                                    self.recompute();
                                                }
                                                if is_selected && self.scroll_to_selection {
                                                    self.scroll_to_selection = false;
                                                    response.scroll_to_me(None);
                                                }
                                            }
                                        });
                                }
                                crate::config::Layout::List => {
                                    let filtered: Vec<usize> = self.filtered.clone();
                                    for (i, entry_index) in filtered.into_iter().enumerate() {
                                        let (name, icon) = {
                                            let entry = &self.entries[entry_index];
                                            (entry.name.clone(), entry.icon.clone())
                                        };
                                        let generic = self.entries[entry_index].generic.clone();
                                        let is_selected = i == self.selected;
                                        let (rect, response) = ui.allocate_exact_size(
                                            Vec2::new(ui.available_width(), 44.0),
                                            Sense::click(),
                                        );
                                        if ui.is_rect_visible(rect) {
                                            let painter = ui.painter();
                                            painter.rect_filled(
                                                rect,
                                                8.0,
                                                if is_selected {
                                                    color(p.surface_raised)
                                                } else {
                                                    color(p.surface)
                                                },
                                            );
                                            if is_selected {
                                                painter.rect_stroke(
                                                    rect,
                                                    8.0,
                                                    Stroke::new(2.0_f32, accent),
                                                    StrokeKind::Inside,
                                                );
                                            }
                                            let icon_rect = Rect::from_center_size(
                                                Pos2::new(rect.left() + 26.0, rect.center().y),
                                                Vec2::splat(32.0),
                                            );
                                            if let Some(tex) =
                                                self.icons.texture(ctx, icon.as_deref())
                                            {
                                                painter.image(
                                                    tex.id(),
                                                    icon_rect,
                                                    Rect::from_min_max(
                                                        Pos2::ZERO,
                                                        Pos2::new(1.0, 1.0),
                                                    ),
                                                    Color32::WHITE,
                                                );
                                            }
                                            let label = match &generic {
                                                Some(generic) => format!("{name} · {generic}"),
                                                None => name.clone(),
                                            };
                                            painter.text(
                                                Pos2::new(rect.left() + 56.0, rect.center().y),
                                                Align2::LEFT_CENTER,
                                                truncate(&label, 60),
                                                FontId::proportional(13.0),
                                                text,
                                            );
                                        }
                                        if response.clicked() {
                                            self.launch(entry_index);
                                            ctl.close = true;
                                            ctl.exit_code = Some(0);
                                        }
                                        if response.secondary_clicked() {
                                            self.toggle_pin(entry_index);
                                            self.recompute();
                                        }
                                        if is_selected && self.scroll_to_selection {
                                            self.scroll_to_selection = false;
                                            response.scroll_to_me(None);
                                        }
                                    }
                                }
                            }
                        }
                    });
            });
    }
}
