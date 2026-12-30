//! Color palette derived from the wallpaper, with a static fallback.
//!
//! The wallpaper's dominant hue (found in OKLab, so "colorful" matches what the
//! eye sees) gives a vivid accent and tints the dark surfaces. Surfaces stay
//! dark and low in chroma so the launcher never turns bright. Wallpapers
//! without real color (greyscale, nearly black or white) and missing
//! wallpapers use [`fallback`].

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

use crate::config::PaletteMode;
use crate::paths;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
/// Opaque RGB colors for the launcher; opacity is applied later by `ui::theme`.
pub struct Palette {
    pub bg: [u8; 3],
    pub surface: [u8; 3],
    pub surface_raised: [u8; 3],
    pub line: [u8; 3],
    pub text: [u8; 3],
    pub text_muted: [u8; 3],
    pub accent: [u8; 3],
}

const BG: [u8; 3] = [0x1A, 0x18, 0x17];
const SURFACE: [u8; 3] = [0x24, 0x21, 0x1F];
const SURFACE_RAISED: [u8; 3] = [0x2B, 0x27, 0x24];
const LINE: [u8; 3] = [0x36, 0x30, 0x2B];
const TEXT: [u8; 3] = [0xE6, 0xE0, 0xD8];
const TEXT_MUTED: [u8; 3] = [0x9D, 0x95, 0x8B];
const ACCENT: [u8; 3] = [0xD7, 0x99, 0x21];

/// The built-in dark palette.
pub fn fallback() -> Palette {
    Palette {
        bg: BG,
        surface: SURFACE,
        surface_raised: SURFACE_RAISED,
        line: LINE,
        text: TEXT,
        text_muted: TEXT_MUTED,
        accent: ACCENT,
    }
}

#[derive(Serialize, Deserialize)]
struct CacheFile {
    key: String,
    palette: Palette,
}

/// Palette for the current wallpaper (cached by path, size and mtime), or the
/// fallback when palettes are off or anything goes wrong.
pub fn resolve(mode: PaletteMode, wallpaper_path: Option<&str>) -> Palette {
    if mode == PaletteMode::Off {
        return fallback();
    }

    let Some(path) = find_wallpaper(wallpaper_path) else {
        return fallback();
    };

    let Ok(metadata) = fs::metadata(&path) else {
        return fallback();
    };
    let mtime = metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| (d.as_secs(), d.subsec_nanos()))
        .unwrap_or((0, 0));
    // "v4": the cache key gained subsecond mtime; older entries are ignored.
    let key = format!(
        "v4|{}|{}|{}:{}",
        path.display(),
        metadata.len(),
        mtime.0,
        mtime.1
    );

    if let Some(cached) = load_cache(&key) {
        return cached;
    }

    let palette = match compute(&path) {
        Some(palette) => palette,
        None => return fallback(),
    };

    save_cache(&key, palette);
    palette
}

fn find_wallpaper(config_path: Option<&str>) -> Option<PathBuf> {
    if let Some(path) = config_path {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }

    if let Some(path) = daemon_wallpaper_path() {
        return Some(path);
    }

    if let Some(path) = hyprpaper_path() {
        return Some(path);
    }

    let shelljar =
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache/shelljar/current-wall"))?;
    let text = fs::read_to_string(shelljar).ok()?;
    let path = PathBuf::from(text.trim());
    path.is_file().then_some(path)
}

/// Asks a wallpaper daemon (`awww`, or its older name `swww`) what it shows.
fn daemon_wallpaper_path() -> Option<PathBuf> {
    ["awww", "swww"].iter().find_map(|daemon| {
        let output = Command::new(daemon).arg("query").output().ok()?;
        if !output.status.success() {
            return None;
        }
        first_image_path(&String::from_utf8_lossy(&output.stdout))
    })
}

/// Extracts the first existing file from `query` output lines such as
/// `: DP-3: 2560x1440, scale: 1, currently displaying: image: /path/wall.jpg`.
fn first_image_path(query_output: &str) -> Option<PathBuf> {
    query_output.lines().find_map(|line| {
        let (_, path) = line.split_once("image: ")?;
        let path = PathBuf::from(path.trim());
        path.is_file().then_some(path)
    })
}

fn hyprpaper_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    let text = fs::read_to_string(base.join("hypr/hyprpaper.conf")).ok()?;
    hyprpaper_candidates(&text)
        .into_iter()
        .find(|path| path.is_file())
}

/// Image paths named by `preload = path` and `wallpaper = monitor,path`
/// lines in a hyprpaper config, in file order.
fn hyprpaper_candidates(text: &str) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        let path = match key.trim() {
            "preload" => value,
            "wallpaper" => value.split_once(',').map_or(value, |(_, path)| path.trim()),
            _ => continue,
        };
        let path = path.trim();
        if !path.is_empty() {
            paths.push(PathBuf::from(path));
        }
    }
    paths
}

fn load_cache(key: &str) -> Option<Palette> {
    let dir = paths::cache_dir()?;
    let text = fs::read_to_string(dir.join("palette-cache.json")).ok()?;
    let cache: CacheFile = serde_json::from_str(&text).ok()?;
    (cache.key == key).then_some(cache.palette)
}

fn save_cache(key: &str, palette: Palette) {
    let Some(dir) = paths::cache_dir() else {
        return;
    };
    let _ = fs::create_dir_all(&dir);
    let Ok(text) = serde_json::to_string(&CacheFile {
        key: key.to_owned(),
        palette,
    }) else {
        return;
    };
    let _ = fs::write(dir.join("palette-cache.json"), text);
}

/// Longest side, in pixels, of the downscaled wallpaper that is analysed.
const THUMB: u32 = 64;
/// Hue buckets (30 degrees each) used to find the dominant hue.
const HUE_BUCKETS: usize = 12;
/// Pixels darker, lighter or greyer than this are ignored when finding hues.
const MIN_LIGHTNESS: f32 = 0.18;
const MAX_LIGHTNESS: f32 = 0.95;
const MIN_CHROMA: f32 = 0.03;
/// A wallpaper needs at least this share of colorful pixels to be tinted.
const MIN_COLORFUL_SHARE: f32 = 0.03;

/// Lightness (OKLab L) of the surface steps, darkest first.
const BG_LIGHTNESS: f32 = 0.20;
const SURFACE_LIGHTNESS: f32 = 0.245;
const RAISED_LIGHTNESS: f32 = 0.29;
const LINE_LIGHTNESS: f32 = 0.35;
/// How much of the wallpaper's chroma reaches the surfaces, and its ceiling.
const SURFACE_CHROMA_SHARE: f32 = 0.30;
const SURFACE_CHROMA_MAX: f32 = 0.035;
/// Accent lightness range: bright enough to read on the dark surfaces.
const ACCENT_MIN_LIGHTNESS: f32 = 0.66;
const ACCENT_MAX_LIGHTNESS: f32 = 0.82;
const ACCENT_MIN_CHROMA: f32 = 0.10;

/// A color in OKLab: lightness `l`, green-red `a`, blue-yellow `b`.
#[derive(Clone, Copy, Debug)]
struct Lab {
    l: f32,
    a: f32,
    b: f32,
}

impl Lab {
    fn chroma(self) -> f32 {
        self.a.hypot(self.b)
    }

    fn hue(self) -> f32 {
        self.b.atan2(self.a)
    }

    /// Same hue as `self` with the given lightness and chroma.
    fn with(self, l: f32, chroma: f32) -> Lab {
        let hue = self.hue();
        Lab {
            l,
            a: chroma * hue.cos(),
            b: chroma * hue.sin(),
        }
    }
}

fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb(c: f32) -> f32 {
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

fn rgb_to_lab(rgb: [u8; 3]) -> Lab {
    let r = srgb_to_linear(f32::from(rgb[0]) / 255.0);
    let g = srgb_to_linear(f32::from(rgb[1]) / 255.0);
    let b = srgb_to_linear(f32::from(rgb[2]) / 255.0);
    let l = (0.412_221_47 * r + 0.536_332_55 * g + 0.051_445_995 * b).cbrt();
    let m = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
    let s = (0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b).cbrt();
    Lab {
        l: 0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s,
        a: 1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s,
        b: 0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s,
    }
}

/// Converts back to sRGB, clamping out-of-gamut channels.
fn lab_to_rgb(lab: Lab) -> [u8; 3] {
    let l = (lab.l + 0.396_337_78 * lab.a + 0.215_803_76 * lab.b).powi(3);
    let m = (lab.l - 0.105_561_346 * lab.a - 0.063_854_17 * lab.b).powi(3);
    let s = (lab.l - 0.089_484_18 * lab.a - 1.291_485_5 * lab.b).powi(3);
    let channel = |linear: f32| (linear_to_srgb(linear.clamp(0.0, 1.0)) * 255.0).round() as u8;
    [
        channel(4.076_741_7 * l - 3.307_711_6 * m + 0.230_969_94 * s),
        channel(-1.268_438 * l + 2.609_757_4 * m - 0.341_319_4 * s),
        channel(-0.004_196_086 * l - 0.703_418_6 * m + 1.707_614_7 * s),
    ]
}

/// The dominant colorful hue of `pixels`, as an OKLab color whose lightness and
/// chroma are the weighted averages of that hue's pixels. `None` when the
/// image has no meaningful color.
fn dominant_color(pixels: &[[u8; 3]]) -> Option<Lab> {
    let mut weight = [0f32; HUE_BUCKETS];
    let mut sums = [[0f32; 3]; HUE_BUCKETS];
    let mut colorful = 0usize;

    for &pixel in pixels {
        let lab = rgb_to_lab(pixel);
        if !(MIN_LIGHTNESS..=MAX_LIGHTNESS).contains(&lab.l) || lab.chroma() < MIN_CHROMA {
            continue;
        }
        colorful += 1;
        let turn = (lab.hue() / std::f32::consts::TAU).rem_euclid(1.0);
        let bucket = ((turn * HUE_BUCKETS as f32) as usize).min(HUE_BUCKETS - 1);
        // More colorful pixels count for more.
        let w = lab.chroma();
        weight[bucket] += w;
        sums[bucket][0] += w * lab.l;
        sums[bucket][1] += w * lab.a;
        sums[bucket][2] += w * lab.b;
    }

    if pixels.is_empty() || (colorful as f32) / (pixels.len() as f32) < MIN_COLORFUL_SHARE {
        return None;
    }
    let best = (0..HUE_BUCKETS).max_by(|&a, &b| weight[a].total_cmp(&weight[b]))?;
    if weight[best] <= 0.0 {
        return None;
    }
    Some(Lab {
        l: sums[best][0] / weight[best],
        a: sums[best][1] / weight[best],
        b: sums[best][2] / weight[best],
    })
}

/// Builds the palette for a dominant color: hue-tinted dark surfaces and a
/// vivid accent of the same hue.
fn palette_from_dominant(dominant: Lab) -> Palette {
    let surface_chroma = (dominant.chroma() * SURFACE_CHROMA_SHARE).min(SURFACE_CHROMA_MAX);
    let surface = |lightness: f32| lab_to_rgb(dominant.with(lightness, surface_chroma));
    let accent_chroma = dominant.chroma().max(ACCENT_MIN_CHROMA);
    let accent_lightness = dominant.l.clamp(ACCENT_MIN_LIGHTNESS, ACCENT_MAX_LIGHTNESS);
    Palette {
        bg: surface(BG_LIGHTNESS),
        surface: surface(SURFACE_LIGHTNESS),
        surface_raised: surface(RAISED_LIGHTNESS),
        line: surface(LINE_LIGHTNESS),
        text: lab_to_rgb(dominant.with(0.92, 0.012)),
        text_muted: lab_to_rgb(dominant.with(0.68, 0.016)),
        accent: lab_to_rgb(dominant.with(accent_lightness, accent_chroma)),
    }
}

/// Builds the palette for a wallpaper file, or `None` if it cannot be read or
/// has no meaningful color.
fn compute(path: &Path) -> Option<Palette> {
    let palette = (|| -> Option<Palette> {
        let image = image::ImageReader::open(path).ok()?.decode().ok()?;
        let pixels: Vec<[u8; 3]> = image
            .thumbnail(THUMB, THUMB)
            .to_rgb8()
            .pixels()
            .map(|p| [p[0], p[1], p[2]])
            .collect();
        dominant_color(&pixels).map(palette_from_dominant)
    })();
    // The decoded wallpaper (tens of MB for a 4K image) is gone by now, even
    // when decoding failed; hand the pages back instead of letting the
    // allocator arena keep them as RSS.
    crate::trim_heap();
    palette
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(rgb: [u8; 3], count: usize) -> Vec<[u8; 3]> {
        vec![rgb; count]
    }

    fn lightness(rgb: [u8; 3]) -> f32 {
        rgb_to_lab(rgb).l
    }

    #[test]
    fn fallback_is_static() {
        assert_eq!(fallback(), fallback());
        assert_eq!(fallback().accent, ACCENT);
    }

    #[test]
    fn lab_round_trips() {
        for rgb in [[200, 30, 30], [30, 160, 60], [20, 20, 200], [128, 128, 128]] {
            let back = lab_to_rgb(rgb_to_lab(rgb));
            for (a, b) in rgb.iter().zip(back) {
                assert!(a.abs_diff(b) <= 1, "{rgb:?} -> {back:?}");
            }
        }
    }

    #[test]
    fn greyscale_wallpaper_has_no_dominant_color() {
        let mut pixels = solid([40, 40, 40], 50);
        pixels.extend(solid([200, 200, 200], 50));
        assert!(dominant_color(&pixels).is_none());
    }

    #[test]
    fn purple_wallpaper_gives_purple_palette() {
        let palette = palette_from_dominant(dominant_color(&solid([120, 70, 170], 100)).unwrap());
        // Accent leans blue/red (purple), not green.
        let [r, g, b] = palette.accent;
        assert!(g < r && g < b, "accent {:?} is not purple", palette.accent);
        // Surfaces are tinted: blue channel above green on every step.
        assert!(palette.bg[2] > palette.bg[1], "bg {:?}", palette.bg);
    }

    #[test]
    fn surfaces_stay_dark_and_ordered() {
        let palette = palette_from_dominant(dominant_color(&solid([250, 200, 30], 100)).unwrap());
        assert!(lightness(palette.bg) < lightness(palette.surface));
        assert!(lightness(palette.surface) < lightness(palette.surface_raised));
        assert!(lightness(palette.surface_raised) < 0.4, "too bright");
        assert!(lightness(palette.text) > 0.85, "text must stay light");
    }

    #[test]
    fn accent_is_bright_enough_to_read() {
        let palette = palette_from_dominant(dominant_color(&solid([60, 20, 90], 100)).unwrap());
        assert!(lightness(palette.accent) >= ACCENT_MIN_LIGHTNESS - 0.02);
    }

    #[test]
    fn larger_colorful_region_wins_the_hue() {
        let mut pixels = solid([40, 90, 200], 70);
        pixels.extend(solid([200, 40, 40], 20));
        let dominant = dominant_color(&pixels).unwrap();
        let [r, _, b] = lab_to_rgb(dominant);
        assert!(b > r, "expected blue to win");
    }

    #[test]
    fn grey_background_does_not_hide_a_colorful_subject() {
        let mut pixels = solid([90, 90, 90], 90);
        pixels.extend(solid([30, 160, 60], 10));
        let [r, g, b] = lab_to_rgb(dominant_color(&pixels).unwrap());
        assert!(g > r && g > b);
    }

    #[test]
    fn query_output_is_parsed_for_an_existing_file() {
        let path = std::env::temp_dir().join("jarul-test-wall.png");
        fs::write(&path, b"x").unwrap();
        let output = format!(
            ": DP-3: 2560x1440, scale: 1, currently displaying: image: {}\n",
            path.display()
        );
        assert_eq!(first_image_path(&output), Some(path.clone()));
        assert_eq!(
            first_image_path(": DP-3: displaying: image: /no/such/file"),
            None
        );
        assert_eq!(first_image_path("color: 112233"), None);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn hyprpaper_reads_preload_and_wallpaper_lines() {
        let candidates = hyprpaper_candidates(
            "preload = /walls/a.png\n\
             wallpaper = DP-1,/walls/b.jpg\n\
             wallpaper=, /walls/c.png\n\
             splash = false\n",
        );
        assert_eq!(
            candidates,
            vec![
                PathBuf::from("/walls/a.png"),
                PathBuf::from("/walls/b.jpg"),
                PathBuf::from("/walls/c.png"),
            ]
        );
    }
}
