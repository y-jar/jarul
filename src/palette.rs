use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

use crate::config::PaletteMode;
use crate::paths;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let key = format!("{}|{}|{}", path.display(), metadata.len(), mtime);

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

    if let Some(path) = swww_path() {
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

fn swww_path() -> Option<PathBuf> {
    let output = Command::new("swww").arg("query").output().ok()?;
    if !output.status.success() {
        return None;
    }
    let entries: Vec<serde_json::Value> = serde_json::from_slice(&output.stdout).ok()?;
    for entry in entries {
        if let Some(path) = entry.get("path").and_then(|p| p.as_str()) {
            let path = PathBuf::from(path);
            if path.is_file() {
                return Some(path);
            }
        }
    }
    None
}

fn hyprpaper_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    let text = fs::read_to_string(base.join("hypr/hyprpaper.conf")).ok()?;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(path) = trimmed.strip_prefix("preload = ") {
            let path = PathBuf::from(path.trim());
            if path.is_file() {
                return Some(path);
            }
        }
    }
    None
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

const THUMB: u32 = 48;

fn compute(path: &Path) -> Option<Palette> {
    let image = image::ImageReader::open(path).ok()?.decode().ok()?;
    let thumb = image.thumbnail(THUMB, THUMB);
    let pixels: Vec<[u8; 3]> = thumb
        .to_rgb8()
        .pixels()
        .map(|p| [p[0], p[1], p[2]])
        .collect();

    let buckets = quantize(&pixels, 6);
    if buckets.is_empty() {
        return None;
    }

    let mut sorted = buckets;
    sorted.sort_by_key(|c| luma(*c));

    let bg = blend(sorted[0], [0, 0, 0], 0.85);
    let surface = *sorted.get(1).unwrap_or(&sorted[0]);
    let surface_raised = *sorted.get(2).unwrap_or(&surface);
    let text = *sorted.last().unwrap_or(&[0xE6, 0xE0, 0xD8]);
    let accent = pick_accent(&sorted);

    Some(Palette {
        bg,
        surface,
        surface_raised,
        line: blend(bg, text, 0.22),
        text,
        text_muted: blend(bg, text, 0.45),
        accent,
    })
}

fn luma(c: [u8; 3]) -> u32 {
    c[0] as u32 * 299 + c[1] as u32 * 587 + c[2] as u32 * 114
}

fn pick_accent(sorted: &[[u8; 3]]) -> [u8; 3] {
    sorted
        .iter()
        .map(|c| (saturation(*c), *c))
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, c)| c)
        .filter(|c| saturation(*c) >= 0.16)
        .unwrap_or(ACCENT)
}

fn saturation(c: [u8; 3]) -> f32 {
    (c.iter().max().unwrap() - c.iter().min().unwrap()) as f32 / 255.0
}

fn blend(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    let mut out = [0u8; 3];
    for i in 0..3 {
        out[i] = (a[i] as f32 * t + b[i] as f32 * (1.0 - t)).round() as u8;
    }
    out
}

fn quantize(pixels: &[[u8; 3]], buckets: usize) -> Vec<[u8; 3]> {
    let mut boxes: Vec<Vec<[u8; 3]>> = vec![pixels.to_vec()];
    while boxes.len() < buckets {
        let Some((index, _)) = boxes
            .iter()
            .enumerate()
            .filter(|(_, b)| b.len() > 1)
            .map(|(i, b)| (i, box_range(b)))
            .max_by(|a, b| a.1.cmp(&b.1))
        else {
            break;
        };

        let mut target = boxes[index].clone();
        let channel = channel_with_max_range(&target);
        target.sort_by_key(|c| c[channel]);
        let mid = target.len() / 2;
        let upper = target.split_off(mid);
        boxes[index] = upper;
        boxes.push(target);
    }

    boxes
        .into_iter()
        .filter(|b| !b.is_empty())
        .map(|b| {
            let (r, g, bl, n) = b.iter().fold((0u64, 0u64, 0u64, 0u64), |acc, c| {
                (
                    acc.0 + c[0] as u64,
                    acc.1 + c[1] as u64,
                    acc.2 + c[2] as u64,
                    acc.3 + 1,
                )
            });
            [(r / n) as u8, (g / n) as u8, (bl / n) as u8]
        })
        .collect()
}

fn box_range(b: &[[u8; 3]]) -> u32 {
    channel_with_max_range(b) as u32
}

fn channel_with_max_range(b: &[[u8; 3]]) -> usize {
    let mut ranges = [0u32; 3];
    for channel in 0..3 {
        let min = b.iter().map(|c| c[channel]).min().unwrap_or(0) as u32;
        let max = b.iter().map(|c| c[channel]).max().unwrap_or(0) as u32;
        ranges[channel] = max - min;
    }
    let mut best = 0;
    for channel in 1..3 {
        if ranges[channel] > ranges[best] {
            best = channel;
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_is_static() {
        assert_eq!(fallback(), fallback());
        assert_eq!(fallback().accent, ACCENT);
    }

    #[test]
    fn quantize_reduces_to_bucket_count() {
        let mut pixels = Vec::new();
        for i in 0..100u8 {
            pixels.push([i, i, i]);
            pixels.push([i, 255 - i, i]);
            pixels.push([255 - i, i, i]);
        }
        let buckets = quantize(&pixels, 6);
        assert_eq!(buckets.len(), 6);
    }

    #[test]
    fn grayscale_keeps_fallback_accent() {
        let pixels = (0..50u8)
            .flat_map(|i| vec![[i, i, i], [255 - i, 255 - i, 255 - i]])
            .collect::<Vec<_>>();
        let buckets = quantize(&pixels, 6);
        let mut sorted = buckets;
        sorted.sort_by_key(|c| luma(*c));
        assert_eq!(pick_accent(&sorted), ACCENT);
    }

    #[test]
    fn saturated_image_gets_accent() {
        let buckets = vec![[0, 0, 0], [200, 30, 30], [60, 60, 60], [255, 255, 255]];
        assert_ne!(pick_accent(&buckets), ACCENT);
    }
}
