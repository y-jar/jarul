//! Icon lookup, rendering and the in-memory texture cache.
//!
//! # Lookup
//!
//! A desktop entry's `Icon=` is either an absolute path or a theme icon name.
//! For names, themes are searched in this order: the configured theme
//! (`icon-theme`, else the GTK settings), then `hicolor`, `Adwaita`, `breeze`
//! and `Papirus`. Inside a theme both common directory layouts are probed:
//!
//! * `<theme>/<size>x<size>/apps/<name>.png` (hicolor style)
//! * `<theme>/apps/<size>/<name>.svg` (Gruvbox-Plus, Papirus style)
//!
//! plus `scalable` variants of each, and icons placed directly in the icons
//! directory or in `pixmaps`. SVG icons are rendered with `resvg`.
//!
//! Nothing is cached on disk (like fuzzel): icons are found and decoded on each
//! run, and only the in-memory egui textures are kept while the launcher is
//! open.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

/// Edge length, in pixels, icons are rendered at (enough for 2x displays).
const ICON_PIXELS: u32 = 64;
/// Themes tried after the configured one, in order.
const FALLBACK_THEMES: &[&str] = &["hicolor", "Adwaita", "breeze", "Papirus"];
/// Sizes tried for raster/fixed-size icons, best first.
const SIZES: &[u32] = &[64, 48, 128, 96, 256, 32, 512, 24, 22, 16];
/// Directory names an icon may live in inside a theme.
const CONTEXTS: &[&str] = &["apps", "categories"];
/// Number of icon decodes between `malloc_trim` calls; trimming after every
/// icon is needlessly expensive on the first frame.
const TRIM_BATCH: usize = 16;
/// Downsample sizes for the pixelated drag indicator, fine to coarse. Each
/// icon gets one nearest-filtered texture per size; magnifying the coarse ones
/// gives the big-pixel "this tile is being moved" look.
///
/// `pub` so the reorder drag's ramp length (`crate::app`'s `LADDER_STEPS`) is
/// derived from this array rather than duplicating its length: the two can
/// then never drift out of sync.
pub const PIXEL_LADDER: [usize; 3] = [16, 8, 4];

/// Loads icons on first use and keeps their textures; failed lookups are
/// remembered so they are not retried every frame.
pub struct IconCache {
    theme: Option<String>,
    textures: HashMap<String, egui::TextureHandle>,
    /// Pixelated versions of each loaded icon, one per [`PIXEL_LADDER`] entry
    /// (fine to coarse), for the reorder drag indicator.
    pixelated: HashMap<String, Vec<egui::TextureHandle>>,
    /// The "vibe" color of each loaded icon; `None` for colorless icons.
    accents: HashMap<String, Option<egui::Color32>>,
    failed: HashSet<String>,
    /// Decodes since the last `trim_heap` call.
    loads_since_trim: usize,
}

impl IconCache {
    /// `theme` is the preferred icon theme name; `None` reads the GTK settings.
    pub fn new(theme: Option<String>) -> IconCache {
        IconCache {
            theme: theme.or_else(gtk_icon_theme),
            textures: HashMap::new(),
            pixelated: HashMap::new(),
            accents: HashMap::new(),
            failed: HashSet::new(),
            loads_since_trim: 0,
        }
    }

    /// Empty cache for deterministic render tests; never reads GTK settings.
    #[cfg(test)]
    pub(crate) fn fixture() -> IconCache {
        IconCache {
            theme: None,
            textures: HashMap::new(),
            pixelated: HashMap::new(),
            accents: HashMap::new(),
            failed: HashSet::new(),
            loads_since_trim: 0,
        }
    }

    /// Registers a synthetic icon texture without filesystem lookup.
    #[cfg(test)]
    pub(crate) fn insert_fixture(
        &mut self,
        ctx: &egui::Context,
        name: &str,
        image: egui::ColorImage,
        accent: Option<egui::Color32>,
    ) {
        let ladder = build_ladder(ctx, name, &image);
        let texture = ctx.load_texture(name.to_owned(), image, egui::TextureOptions::LINEAR);
        self.textures.insert(name.to_owned(), texture);
        self.pixelated.insert(name.to_owned(), ladder);
        self.accents.insert(name.to_owned(), accent);
    }

    /// The highlight color for an already loaded icon (see [`crate::accent`]).
    pub fn accent(&self, icon: Option<&str>) -> Option<egui::Color32> {
        self.accents.get(icon?).copied().flatten()
    }

    /// The pixelated versions of an already loaded icon, fine to coarse (see
    /// [`PIXEL_LADDER`]). `None` for icons that failed to load or are not yet
    /// loaded. Used by the reorder drag indicator.
    pub fn pixelated_ladder(&self, icon: Option<&str>) -> Option<&[egui::TextureHandle]> {
        self.pixelated.get(icon?).map(Vec::as_slice)
    }

    /// Returns the texture for a desktop-entry icon name or absolute path.
    pub fn texture(
        &mut self,
        ctx: &egui::Context,
        icon: Option<&str>,
    ) -> Option<&egui::TextureHandle> {
        let name = icon?;
        if self.failed.contains(name) {
            return None;
        }
        if !self.textures.contains_key(name) {
            match load_icon(name, self.theme.as_deref()) {
                Some(image) => {
                    let accent = crate::accent::dominant_accent(&rgba_bytes(&image))
                        .map(|[r, g, b]| egui::Color32::from_rgb(r, g, b));
                    self.accents.insert(name.to_owned(), accent);
                    // Built before `image` is moved into the normal texture.
                    let ladder = build_ladder(ctx, name, &image);
                    let texture =
                        ctx.load_texture(name.to_owned(), image, egui::TextureOptions::LINEAR);
                    self.textures.insert(name.to_owned(), texture);
                    self.pixelated.insert(name.to_owned(), ladder);
                    // Decoding a large icon allocates its full size before
                    // thumbnailing; give those pages back in batches.
                    self.loads_since_trim += 1;
                    if self.loads_since_trim >= TRIM_BATCH {
                        self.loads_since_trim = 0;
                        crate::trim_heap();
                    }
                }
                None => {
                    self.failed.insert(name.to_owned());
                    return None;
                }
            }
        }
        self.textures.get(name)
    }
}

/// The image's pixels as plain RGBA8 bytes.
fn rgba_bytes(image: &egui::ColorImage) -> Vec<u8> {
    image.pixels.iter().flat_map(|p| p.to_array()).collect()
}

/// Loads one nearest-filtered texture per [`PIXEL_LADDER`] size. The names are
/// namespaced with `#pixel<size>` so they never collide with the source icon.
fn build_ladder(
    ctx: &egui::Context,
    name: &str,
    image: &egui::ColorImage,
) -> Vec<egui::TextureHandle> {
    PIXEL_LADDER
        .iter()
        .map(|&size| {
            let small = downsample(image, size);
            ctx.load_texture(
                format!("{name}#pixel{size}"),
                small,
                egui::TextureOptions::NEAREST,
            )
        })
        .collect()
}

/// Averages `image` down to a `size`x`size` grid of block averages.
///
/// Block averaging (rather than nearest sampling) keeps the colors clean while
/// still reading as big pixels once the tiny texture is magnified with the
/// nearest filter. Used only by the reorder drag indicator.
fn downsample(image: &egui::ColorImage, size: usize) -> egui::ColorImage {
    let src_w = image.size[0].max(1);
    let src_h = image.size[1].max(1);
    let mut pixels = vec![egui::Color32::TRANSPARENT; size * size];
    for oy in 0..size {
        for ox in 0..size {
            let x0 = ox * src_w / size;
            let x1 = (((ox + 1) * src_w) / size).max(x0 + 1).min(src_w);
            let y0 = oy * src_h / size;
            let y1 = (((oy + 1) * src_h) / size).max(y0 + 1).min(src_h);
            let (mut r, mut g, mut b, mut a, mut count) = (0u64, 0u64, 0u64, 0u64, 0u64);
            for sy in y0..y1 {
                for sx in x0..x1 {
                    let [pr, pg, pb, pa] = image.pixels[sy * src_w + sx].to_srgba_unmultiplied();
                    r += pr as u64;
                    g += pg as u64;
                    b += pb as u64;
                    a += pa as u64;
                    count += 1;
                }
            }
            // Every block covers at least one source pixel; `.max(1)` just
            // keeps the division total.
            let n = count.max(1);
            pixels[oy * size + ox] = egui::Color32::from_rgba_unmultiplied(
                (r / n) as u8,
                (g / n) as u8,
                (b / n) as u8,
                (a / n) as u8,
            );
        }
    }
    egui::ColorImage::new([size, size], pixels)
}

// ------------------------------------------------------------------ loading

/// Finds, decodes (or renders) and thumbnails the icon `name`.
///
/// Every candidate file is tried in priority order until one decodes, so a
/// broken or unsupported file (for example `.xpm`) does not hide a good one.
fn load_icon(name: &str, theme: Option<&str>) -> Option<egui::ColorImage> {
    candidates(name, theme)
        .into_iter()
        .find_map(|path| decode_thumbnail(&path).map(|thumb| to_color_image(&thumb)))
}

fn to_color_image(thumb: &image::RgbaImage) -> egui::ColorImage {
    egui::ColorImage::from_rgba_unmultiplied(
        [thumb.width() as usize, thumb.height() as usize],
        thumb.as_raw(),
    )
}

/// Decodes a raster or SVG file into an [`ICON_PIXELS`] thumbnail.
fn decode_thumbnail(path: &Path) -> Option<image::RgbaImage> {
    let is_svg = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("svg") || e.eq_ignore_ascii_case("svgz"));
    if is_svg {
        render_svg(&fs::read(path).ok()?)
    } else {
        let decoded = image::ImageReader::open(path).ok()?.decode().ok()?;
        Some(decoded.thumbnail(ICON_PIXELS, ICON_PIXELS).to_rgba8())
    }
}

/// Renders SVG data to a square-bounded thumbnail, keeping the aspect ratio.
fn render_svg(data: &[u8]) -> Option<image::RgbaImage> {
    use resvg::{tiny_skia, usvg};

    let tree =
        usvg::Tree::from_data(data, &usvg::Options::default(), &usvg::Resolvers::default()).ok()?;
    let size = tree.size();
    let longest = size.width().max(size.height());
    if !(longest.is_finite() && longest > 0.0) {
        return None;
    }
    let scale = ICON_PIXELS as f32 / longest;
    let width = ((size.width() * scale).round() as u32).clamp(1, ICON_PIXELS);
    let height = ((size.height() * scale).round() as u32).clamp(1, ICON_PIXELS);

    let mut pixmap = tiny_skia::Pixmap::new(width, height)?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    image::RgbaImage::from_raw(width, height, pixmap.take_demultiplied())
}

// ------------------------------------------------------------------- lookup

/// Reads `gtk-icon-theme-name` from the user's GTK settings.
fn gtk_icon_theme() -> Option<String> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    ["gtk-3.0", "gtk-4.0"].iter().find_map(|dir| {
        let text = fs::read_to_string(config.join(dir).join("settings.ini")).ok()?;
        parse_gtk_icon_theme(&text)
    })
}

/// Extracts `gtk-icon-theme-name` from GTK `settings.ini` text.
fn parse_gtk_icon_theme(text: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        (key.trim() == "gtk-icon-theme-name")
            .then(|| value.trim().to_owned())
            .filter(|v| !v.is_empty())
    })
}

/// Directories that contain icon themes, highest priority first.
fn icon_bases() -> Vec<PathBuf> {
    let mut bases = Vec::new();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        bases.push(home.join(".icons"));
    }
    if let Some(data_home) = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
    {
        bases.push(data_home.join("icons"));
    }
    if let Some(data_dirs) = std::env::var_os("XDG_DATA_DIRS") {
        bases.extend(
            std::env::split_paths(&data_dirs)
                .filter(|d| !d.as_os_str().is_empty())
                .map(|d| d.join("icons")),
        );
    }
    bases.push(PathBuf::from("/usr/share/icons"));
    bases.push(PathBuf::from("/usr/local/share/icons"));
    bases
}

/// `pixmaps` directories, searched last.
fn pixmap_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("XDG_DATA_DIRS")
        .map(|v| {
            std::env::split_paths(&v)
                .filter(|d| !d.as_os_str().is_empty())
                .map(|d| d.join("pixmaps"))
                .collect()
        })
        .unwrap_or_default();
    dirs.push(PathBuf::from("/usr/share/pixmaps"));
    dirs
}

/// Every plausible file for `name`, best first.
fn candidates(name: &str, theme: Option<&str>) -> Vec<PathBuf> {
    if name.contains('/') {
        let path = PathBuf::from(name);
        return if path.is_file() {
            vec![path]
        } else {
            Vec::new()
        };
    }
    let bases = icon_bases();
    let mut themes: Vec<&str> = theme.into_iter().collect();
    themes.extend(
        FALLBACK_THEMES
            .iter()
            .copied()
            .filter(|t| Some(*t) != theme),
    );

    let mut found = Vec::new();
    for theme_name in themes {
        for base in &bases {
            found.extend(find_in_theme(&base.join(theme_name), name));
        }
    }
    // Icons dropped straight into an icons directory (e.g. `icons/otd.png`).
    for base in &bases {
        found.extend(first_existing(base, name));
    }
    for dir in pixmap_dirs() {
        found.extend(first_existing(&dir, name));
    }
    found.dedup();
    found
}

/// `dir/name.{svg,png}`, preferring SVG (it scales cleanly).
fn first_existing(dir: &Path, name: &str) -> Option<PathBuf> {
    ["svg", "png"]
        .iter()
        .map(|ext| dir.join(format!("{name}.{ext}")))
        .find(|path| path.is_file())
}

/// The best file for `name` inside one theme directory, probing both layouts.
fn find_in_theme(theme_dir: &Path, name: &str) -> Option<PathBuf> {
    if !theme_dir.is_dir() {
        return None;
    }
    // Scalable first: crisp at any size.
    for context in CONTEXTS {
        for dir in [
            theme_dir.join("scalable").join(context),
            theme_dir.join(context).join("scalable"),
        ] {
            if let Some(path) = first_existing(&dir, name) {
                return Some(path);
            }
        }
    }
    for size in SIZES {
        for context in CONTEXTS {
            for dir in [
                theme_dir.join(format!("{size}x{size}")).join(context),
                theme_dir.join(context).join(size.to_string()),
            ] {
                if let Some(path) = first_existing(&dir, name) {
                    return Some(path);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A unique, empty directory under the system temp dir.
    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jarul-icons-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn touch(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"x").unwrap();
    }

    const RED_SQUARE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="16"><rect width="32" height="16" fill="#c81e1e"/></svg>"##;

    #[test]
    fn gtk_settings_icon_theme_is_parsed() {
        let text = "[Settings]\ngtk-theme-name=Foo\ngtk-icon-theme-name=Gruvbox-Plus-Dark\n";
        assert_eq!(
            parse_gtk_icon_theme(text).as_deref(),
            Some("Gruvbox-Plus-Dark")
        );
        assert_eq!(parse_gtk_icon_theme("[Settings]\n"), None);
        assert_eq!(parse_gtk_icon_theme("gtk-icon-theme-name=\n"), None);
    }

    #[test]
    fn hicolor_style_layout_is_found() {
        let theme = temp_dir("hicolor");
        touch(&theme.join("48x48/apps/foo.png"));
        assert_eq!(
            find_in_theme(&theme, "foo"),
            Some(theme.join("48x48/apps/foo.png"))
        );
    }

    #[test]
    fn context_first_layout_is_found() {
        let theme = temp_dir("ctxfirst");
        touch(&theme.join("apps/48/foo.svg"));
        assert_eq!(
            find_in_theme(&theme, "foo"),
            Some(theme.join("apps/48/foo.svg"))
        );
    }

    #[test]
    fn scalable_wins_over_fixed_sizes() {
        let theme = temp_dir("scalable");
        touch(&theme.join("48x48/apps/foo.png"));
        touch(&theme.join("scalable/apps/foo.svg"));
        assert_eq!(
            find_in_theme(&theme, "foo"),
            Some(theme.join("scalable/apps/foo.svg"))
        );
    }

    #[test]
    fn nearer_size_is_preferred() {
        let theme = temp_dir("sizes");
        touch(&theme.join("16x16/apps/foo.png"));
        touch(&theme.join("64x64/apps/foo.png"));
        assert_eq!(
            find_in_theme(&theme, "foo"),
            Some(theme.join("64x64/apps/foo.png"))
        );
    }

    #[test]
    fn missing_icon_is_none() {
        let theme = temp_dir("missing");
        touch(&theme.join("48x48/apps/other.png"));
        assert_eq!(find_in_theme(&theme, "foo"), None);
        assert_eq!(find_in_theme(&theme.join("nope"), "foo"), None);
    }

    #[test]
    fn icon_directly_in_a_directory_is_found() {
        let dir = temp_dir("direct");
        touch(&dir.join("otd.png"));
        assert_eq!(first_existing(&dir, "otd"), Some(dir.join("otd.png")));
    }

    #[test]
    fn absolute_path_is_used_as_is() {
        let dir = temp_dir("abs");
        let file = dir.join("thing.png");
        touch(&file);
        assert_eq!(candidates(file.to_str().unwrap(), None), vec![file]);
        assert!(candidates("/no/such/icon.png", None).is_empty());
    }

    #[test]
    fn svg_renders_keeping_aspect_ratio_and_color() {
        let image = render_svg(RED_SQUARE.as_bytes()).expect("svg renders");
        assert_eq!((image.width(), image.height()), (64, 32));
        let pixel = image.get_pixel(32, 16);
        assert!(
            pixel[0] > 180 && pixel[1] < 60 && pixel[3] == 255,
            "{pixel:?}"
        );
    }

    #[test]
    fn broken_svg_is_rejected() {
        assert!(render_svg(b"not an svg").is_none());
    }

    #[test]
    fn downsample_averages_quadrants() {
        let mut pixels = vec![egui::Color32::from_rgb(0, 0, 255); 16];
        for (i, pixel) in pixels.iter_mut().enumerate() {
            let (x, y) = ((i % 4) as isize, (i / 4) as isize);
            if x < 2 && y < 2 {
                *pixel = egui::Color32::from_rgb(255, 0, 0);
            }
        }
        let image = egui::ColorImage::new([4, 4], pixels);
        let small = downsample(&image, 2);
        assert_eq!(small.size, [2, 2]);
        // Top-left quadrant averages to red, the rest stay blue.
        assert_eq!(small.pixels[0], egui::Color32::from_rgb(255, 0, 0));
        assert_eq!(small.pixels[1], egui::Color32::from_rgb(0, 0, 255));
        assert_eq!(small.pixels[3], egui::Color32::from_rgb(0, 0, 255));
    }

    #[test]
    fn pixelated_ladder_is_built_alongside_the_texture() {
        let ctx = egui::Context::default();
        let mut cache = IconCache::fixture();
        let image = egui::ColorImage::new([8, 8], vec![egui::Color32::from_rgb(10, 20, 30); 64]);
        cache.insert_fixture(&ctx, "widget", image, None);
        let ladder = cache
            .pixelated_ladder(Some("widget"))
            .expect("ladder exists");
        assert_eq!(ladder.len(), PIXEL_LADDER.len());
        assert_eq!(ladder[0].size(), [PIXEL_LADDER[0], PIXEL_LADDER[0]]);
        assert_eq!(ladder[2].size(), [PIXEL_LADDER[2], PIXEL_LADDER[2]]);
        assert!(cache.pixelated_ladder(Some("missing")).is_none());
        assert!(cache.pixelated_ladder(None).is_none());
    }
}
