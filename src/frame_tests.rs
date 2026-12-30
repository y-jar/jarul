//! Deterministic headless rendering of representative jarul frames.
//!
//! Each test builds a fixed `egui::Context` (fixed size, time, pixels-per-point
//! and fixture data), runs one warm-up frame plus the captured frame, applies
//! `TexturesDelta`, tessellates, rasterizes through [`crate::raster::paint`],
//! and compares the result with a committed PNG baseline.
//!
//! Regenerate baselines with:
//! `JARUL_UPDATE_BASELINES=1 cargo test frame_baselines`

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use egui::epaint::Primitive;
use egui::{
    pos2, vec2, Color32, ColorImage, Context, Event, FontDefinitions, RawInput, Rect, TextureId,
    ViewportId,
};
use image::RgbaImage;

use crate::app::App;
use crate::config::{Config, Layout};
use crate::dmenu::Dmenu;
use crate::entries::Entry;
use crate::icons::IconCache;
use crate::overlay::{Control, Ui};
use crate::palette;
use crate::raster::{self, Target};
use crate::state::State;
use crate::textures::TextureStore;
use crate::ui::theme::Theme;

const WIDTH: f32 = 720.0;
const HEIGHT: f32 = 520.0;
const WARMUP_TIME: f64 = 0.0;
const CAPTURE_TIME: f64 = 1.0;
const MAX_CHANNEL_DELTA: u8 = 2;
const MAX_DIFFERING_FRACTION: f64 = 0.001;

struct Harness {
    ctx: Context,
    textures: TextureStore,
    pixels_per_point: f32,
}

impl Harness {
    fn new(pixels_per_point: f32) -> Harness {
        let ctx = Context::default();
        ctx.set_fonts(FontDefinitions::default());
        Harness {
            ctx,
            textures: TextureStore::new(),
            pixels_per_point,
        }
    }

    /// Runs a warm-up frame and then the captured frame.
    fn settle(&mut self, ui: &mut dyn Ui, events: Vec<Event>) -> RgbaImage {
        let _ = self.render_frame(ui, events.clone(), WARMUP_TIME);
        self.render_frame(ui, events, CAPTURE_TIME)
    }

    fn render_frame(&mut self, ui: &mut dyn Ui, events: Vec<Event>, time: f64) -> RgbaImage {
        let mut input = RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(WIDTH, HEIGHT))),
            time: Some(time),
            events,
            ..RawInput::default()
        };
        info_set_native_pixels_per_point(&mut input, self.pixels_per_point);

        let mut ctl = Control::default();
        let output = self.ctx.run(input, |ctx| {
            ui.update(ctx, &mut ctl);
        });
        let egui::FullOutput {
            shapes,
            textures_delta,
            pixels_per_point,
            ..
        } = output;

        self.textures
            .apply_set(&textures_delta)
            .expect("apply texture delta");
        let atlas = self
            .textures
            .get(TextureId::Managed(0))
            .expect("font atlas must exist after applying the first delta");
        assert_eq!(
            atlas.pixels[0],
            Color32::WHITE,
            "font atlas white texel at (0, 0) is missing"
        );

        let primitives = self.ctx.tessellate(shapes, pixels_per_point);
        for primitive in &primitives {
            if let Primitive::Mesh(mesh) = &primitive.primitive {
                assert!(
                    self.textures.get(mesh.texture_id).is_some(),
                    "mesh references missing texture {:?}",
                    mesh.texture_id
                );
            }
        }

        let width = (WIDTH * pixels_per_point).round() as usize;
        let height = (HEIGHT * pixels_per_point).round() as usize;
        let mut pixels = vec![0u8; width * height * 4];
        let mut target = Target {
            pixels: &mut pixels,
            width,
            height,
            stride: width * 4,
        };
        raster::paint(
            &mut target,
            &primitives,
            self.textures.textures(),
            pixels_per_point,
        );
        self.textures.apply_free(&textures_delta);
        target_to_image(&pixels, width, height)
    }
}

fn info_set_native_pixels_per_point(input: &mut RawInput, pixels_per_point: f32) {
    if let Some(info) = input.viewports.get_mut(&ViewportId::ROOT) {
        info.native_pixels_per_point = Some(pixels_per_point);
    }
}

fn target_to_image(pixels: &[u8], width: usize, height: usize) -> RgbaImage {
    let mut image = RgbaImage::new(width as u32, height as u32);
    for y in 0..height {
        for x in 0..width {
            let offset = (y * width + x) * 4;
            let color = Color32::from_rgba_premultiplied(
                pixels[offset + 2],
                pixels[offset + 1],
                pixels[offset],
                pixels[offset + 3],
            );
            let [r, g, b, a] = color.to_srgba_unmultiplied();
            image.put_pixel(x as u32, y as u32, image::Rgba([r, g, b, a]));
        }
    }
    image
}

fn baseline_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("frames")
}

fn check_baseline(name: &str, actual: &RgbaImage) {
    let directory = baseline_dir();
    let path = directory.join(format!("{name}.png"));
    if std::env::var_os("JARUL_UPDATE_BASELINES").is_some() {
        fs::create_dir_all(&directory).expect("create baseline directory");
        actual.save(&path).expect("save baseline PNG");
        eprintln!("wrote {}", path.display());
        return;
    }

    let expected = image::open(&path)
        .unwrap_or_else(|err| panic!("missing baseline {}: {err}", path.display()))
        .to_rgba8();
    assert_eq!(
        expected.dimensions(),
        actual.dimensions(),
        "baseline size mismatch for {name}"
    );

    let total = (actual.width() as usize) * (actual.height() as usize);
    let mut max_delta = 0u8;
    let mut differing = 0usize;
    for (expected, actual) in expected.pixels().zip(actual.pixels()) {
        let delta = expected
            .0
            .iter()
            .zip(actual.0.iter())
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap_or(0);
        if delta > 0 {
            differing += 1;
        }
        max_delta = max_delta.max(delta);
    }
    let allowed = (total as f64 * MAX_DIFFERING_FRACTION).floor() as usize;
    assert!(
        max_delta <= MAX_CHANNEL_DELTA,
        "{name}: max channel delta {max_delta} exceeds {MAX_CHANNEL_DELTA} (differing {differing}/{total})"
    );
    assert!(
        differing <= allowed,
        "{name}: {differing} differing pixels exceeds {allowed} (max delta {max_delta})"
    );
}

fn fixture_theme() -> Theme {
    Theme::new(palette::fallback(), 0.82)
}

fn fixture_config(layout: Layout) -> Config {
    Config {
        layout,
        ..Config::default()
    }
}

fn fixture_entries() -> Vec<Entry> {
    [
        ("alpha", "Alpha", "Text Editor", "fixture-alpha"),
        ("bravo", "Bravo", "Web Browser", "fixture-bravo"),
        ("charlie", "Charlie", "File Manager", "fixture-charlie"),
        ("delta", "Delta", "Terminal", "fixture-delta"),
        ("echo", "Echo", "Music Player", "fixture-echo"),
        (
            "foxtrot",
            "Foxtrot Archive Manager",
            "Archive Tool",
            "fixture-foxtrot",
        ),
        ("golf", "Golf", "Image Viewer", "fixture-golf"),
        ("hotel", "Hotel", "Calculator", "fixture-hotel"),
        ("india", "India", "Notes", "fixture-india"),
        ("juliet", "Juliet", "Calendar", "fixture-juliet"),
        ("kilo", "Kilo", "Password Manager", "fixture-kilo"),
        ("lima", "Lima", "Settings", ""),
    ]
    .into_iter()
    .map(|(id, name, generic, icon)| Entry {
        id: format!("{id}.desktop"),
        name: name.to_owned(),
        generic: Some(generic.to_owned()),
        comment: Some(format!("{name} comment")),
        keywords: vec![id.to_owned(), name.to_lowercase()],
        categories: vec!["Utility".to_owned()],
        icon: (!icon.is_empty()).then(|| icon.to_owned()),
        exec: vec![id.to_owned()],
        terminal: false,
    })
    .collect()
}

fn fixture_icon(index: usize) -> ColorImage {
    let size = 64usize;
    let colors = [
        Color32::from_rgb(220, 80, 70),
        Color32::from_rgb(70, 160, 220),
        Color32::from_rgb(90, 190, 90),
        Color32::from_rgb(230, 180, 60),
        Color32::from_rgb(160, 100, 220),
        Color32::from_rgb(70, 200, 190),
    ];
    let background = Color32::from_rgb(240, 240, 240);
    let foreground = colors[index % colors.len()];
    let pixels = (0..size * size)
        .map(|pixel| {
            let x = pixel % size;
            let y = pixel / size;
            if (8..56).contains(&x) && (8..56).contains(&y) && (x / 8 + y / 8).is_multiple_of(2) {
                foreground
            } else if (8..56).contains(&x) && (8..56).contains(&y) {
                Color32::from_rgb(60, 60, 60)
            } else {
                background
            }
        })
        .collect();
    ColorImage::new([size, size], pixels)
}

fn fixture_app(
    ctx: &Context,
    layout: Layout,
    query: &str,
    selected: usize,
    show_help: bool,
) -> App {
    let entries = fixture_entries();
    let mut icons = IconCache::fixture();
    let mut inserted = HashSet::new();
    for (index, entry) in entries.iter().enumerate() {
        if let Some(name) = &entry.icon {
            if inserted.insert(name.clone()) {
                let image = fixture_icon(index);
                let accent = image.pixels[8 * 64 + 8];
                icons.insert_fixture(ctx, name, image, Some(accent));
            }
        }
    }
    let state = State::fixture(
        &["echo.desktop", "alpha.desktop"],
        &[("bravo.desktop", 3), ("delta.desktop", 1)],
    );
    let mut app = App::fixture(
        fixture_config(layout),
        state,
        entries,
        fixture_theme(),
        icons,
    );
    app.set_query_for_test(query);
    app.set_selected_for_test(selected);
    app.set_help_for_test(show_help);
    app
}

fn fixture_dmenu() -> Dmenu {
    let options = [
        "alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel", "india", "juliet",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    Dmenu::fixture(options, Config::default(), fixture_theme())
}

#[test]
fn frame_baselines_help() {
    let mut harness = Harness::new(1.0);
    let mut app = fixture_app(&harness.ctx, Layout::Grid, "", 0, true);
    let image = harness.settle(&mut app, Vec::new());
    check_baseline("help", &image);
}

#[test]
fn frame_baselines_grid() {
    let mut harness = Harness::new(1.0);
    let mut app = fixture_app(&harness.ctx, Layout::Grid, "", 0, false);
    let image = harness.settle(&mut app, Vec::new());
    check_baseline("grid", &image);
}

#[test]
fn frame_baselines_list() {
    let mut harness = Harness::new(1.0);
    let mut app = fixture_app(&harness.ctx, Layout::List, "", 0, false);
    let image = harness.settle(&mut app, Vec::new());
    check_baseline("list", &image);
}

#[test]
fn frame_baselines_dmenu() {
    let mut harness = Harness::new(1.0);
    let mut dmenu = fixture_dmenu();
    let image = harness.settle(&mut dmenu, Vec::new());
    check_baseline("dmenu", &image);
}

#[test]
fn frame_baselines_selected() {
    let mut harness = Harness::new(1.0);
    let mut app = fixture_app(&harness.ctx, Layout::Grid, "", 2, false);
    let image = harness.settle(&mut app, Vec::new());
    check_baseline("selected", &image);
}

#[test]
fn frame_baselines_hover() {
    let mut harness = Harness::new(1.0);
    let mut app = fixture_app(&harness.ctx, Layout::Grid, "", 0, false);
    let image = harness.settle(&mut app, vec![Event::PointerMoved(pos2(220.0, 104.0))]);
    check_baseline("hover", &image);
}

#[test]
fn frame_baselines_grid_2x() {
    let mut harness = Harness::new(2.0);
    let mut app = fixture_app(&harness.ctx, Layout::Grid, "", 1, false);
    let image = harness.settle(&mut app, Vec::new());
    check_baseline("grid_2x", &image);
}
