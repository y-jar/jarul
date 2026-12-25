use std::io::Read;

use egui::{Align2, Color32, FontId, Pos2, Sense, Stroke, StrokeKind, Vec2};

use crate::matcher::Scorer;
use crate::overlay::{Control, Ui};
use crate::palette;

pub struct Dmenu {
    options: Vec<String>,
    query: String,
    last_query: Option<String>,
    filtered: Vec<usize>,
    selected: usize,
    first_frame: bool,
    scroll_to_selection: bool,
    vim_bindings: bool,
}

impl Dmenu {
    pub fn new(options: Vec<String>) -> Dmenu {
        let vim_bindings = crate::config::Config::load().vim_bindings;
        Dmenu {
            options,
            query: String::new(),
            last_query: None,
            filtered: Vec::new(),
            selected: 0,
            first_frame: true,
            scroll_to_selection: false,
            vim_bindings,
        }
    }

    fn recompute(&mut self) {
        let query = self.query.trim().to_owned();
        if self.last_query.as_deref() == Some(query.as_str()) {
            return;
        }
        self.last_query = Some(query.clone());

        self.filtered = if query.is_empty() {
            (0..self.options.len()).collect()
        } else {
            let mut scorer = Scorer::new(crate::config::Weights::default());
            let mut scored: Vec<(usize, f64)> = self
                .options
                .iter()
                .enumerate()
                .filter_map(|(index, option)| {
                    let score = scorer.score_text(option, &query);
                    (score > 0.0).then_some((index, score))
                })
                .collect();
            scored.sort_by(|a, b| b.1.total_cmp(&a.1));
            scored.into_iter().map(|(index, _)| index).collect()
        };
        self.selected = 0;
        self.scroll_to_selection = true;
    }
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

impl Ui for Dmenu {
    fn exit_code_on_close(&self) -> i32 {
        1
    }

    fn update(&mut self, ctx: &egui::Context, ctl: &mut Control) {
        let p = palette::fallback();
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

        if self.first_frame {
            self.first_frame = false;
            ctx.memory_mut(|m| m.request_focus(egui::Id::new("dmenu-query")));
        }

        let (esc, enter, down, up, home, end) = ctx.input(|i| {
            (
                i.key_pressed(egui::Key::Escape),
                i.key_pressed(egui::Key::Enter),
                i.key_pressed(egui::Key::ArrowDown),
                i.key_pressed(egui::Key::ArrowUp),
                i.key_pressed(egui::Key::Home),
                i.key_pressed(egui::Key::End),
            )
        });

        if esc {
            ctl.close = true;
            return;
        }

        self.recompute();

        if enter && !self.filtered.is_empty() {
            let index = self.filtered[self.selected.min(self.filtered.len() - 1)];
            println!("{}", self.options[index]);
            ctl.close = true;
            ctl.exit_code = Some(0);
            return;
        }
        if down && !self.filtered.is_empty() {
            self.selected = (self.selected + 1).min(self.filtered.len() - 1);
            self.scroll_to_selection = true;
        }
        if up && self.selected > 0 {
            self.selected -= 1;
            self.scroll_to_selection = true;
        }
        if home {
            self.selected = 0;
            self.scroll_to_selection = true;
        }
        if end && !self.filtered.is_empty() {
            self.selected = self.filtered.len() - 1;
            self.scroll_to_selection = true;
        }

        if self.vim_bindings {
            let (j, k, g, shift_g) = ctx.input(|i| {
                (
                    i.key_pressed(egui::Key::J),
                    i.key_pressed(egui::Key::K),
                    i.key_pressed(egui::Key::G),
                    i.modifiers.shift && i.key_pressed(egui::Key::G),
                )
            });
            if j && !self.filtered.is_empty() {
                self.selected = (self.selected + 1).min(self.filtered.len() - 1);
                self.scroll_to_selection = true;
            }
            if k && self.selected > 0 {
                self.selected -= 1;
                self.scroll_to_selection = true;
            }
            if g {
                self.selected = 0;
                self.scroll_to_selection = true;
            }
            if shift_g && !self.filtered.is_empty() {
                self.selected = self.filtered.len() - 1;
                self.scroll_to_selection = true;
            }
        }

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
                            .id(egui::Id::new("dmenu-query"))
                            .hint_text("Filter"),
                    );
                    if search.changed() {
                        self.selected = 0;
                        self.scroll_to_selection = true;
                    }
                    ctl.cursor_rect = Some(search.rect);
                });
                ui.add_space(10.0);

                egui::ScrollArea::vertical()
                    .id_salt("dmenu-scroll")
                    .show(ui, |ui| {
                        if self.filtered.is_empty() {
                            ui.vertical_centered(|ui| {
                                ui.label(
                                    egui::RichText::new("No matches")
                                        .font(FontId::proportional(14.0))
                                        .color(muted),
                                );
                            });
                        } else {
                            for (i, &option_index) in self.filtered.iter().enumerate() {
                                let is_selected = i == self.selected;
                                let (rect, response) = ui.allocate_exact_size(
                                    Vec2::new(ui.available_width(), 32.0),
                                    Sense::click(),
                                );
                                if ui.is_rect_visible(rect) {
                                    let painter = ui.painter();
                                    painter.rect_filled(
                                        rect,
                                        6.0,
                                        if is_selected {
                                            color(p.surface_raised)
                                        } else {
                                            color(p.surface)
                                        },
                                    );
                                    if is_selected {
                                        painter.rect_stroke(
                                            rect,
                                            6.0,
                                            Stroke::new(2.0_f32, accent),
                                            StrokeKind::Inside,
                                        );
                                    }
                                    painter.text(
                                        Pos2::new(rect.left() + 10.0, rect.center().y),
                                        Align2::LEFT_CENTER,
                                        truncate(&self.options[option_index], 80),
                                        FontId::proportional(13.0),
                                        text,
                                    );
                                }
                                if response.clicked() {
                                    println!("{}", self.options[option_index]);
                                    ctl.close = true;
                                    ctl.exit_code = Some(0);
                                }
                                if is_selected && self.scroll_to_selection {
                                    self.scroll_to_selection = false;
                                    response.scroll_to_me(None);
                                }
                            }
                        }
                    });
            });
    }
}

pub fn read_stdin() -> Vec<String> {
    let mut input = String::new();
    if std::io::stdin().read_to_string(&mut input).is_err() {
        return Vec::new();
    }
    input
        .lines()
        .map(str::to_owned)
        .filter(|line| !line.is_empty())
        .collect()
}
