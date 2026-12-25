use std::collections::HashMap;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

pub struct IconCache {
    textures: HashMap<String, egui::TextureHandle>,
    failed: std::collections::HashSet<String>,
}

impl IconCache {
    pub fn new() -> IconCache {
        IconCache {
            textures: HashMap::new(),
            failed: std::collections::HashSet::new(),
        }
    }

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
            match load_icon(name) {
                Some(image) => {
                    let texture =
                        ctx.load_texture(name.to_owned(), image, egui::TextureOptions::LINEAR);
                    self.textures.insert(name.to_owned(), texture);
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

fn load_icon(name: &str) -> Option<egui::ColorImage> {
    let path = resolve_icon(name)?;

    if let Some(image) = load_cached(&path, name) {
        return Some(image);
    }

    let decoded = image::ImageReader::open(&path).ok()?.decode().ok()?;
    let thumb = decoded.thumbnail(48, 48).to_rgba8();
    let (w, h) = (thumb.width() as usize, thumb.height() as usize);
    let image = egui::ColorImage::from_rgba_unmultiplied([w, h], thumb.as_raw());
    write_cached(&path, name, &thumb);
    Some(image)
}

fn load_cached(path: &Path, name: &str) -> Option<egui::ColorImage> {
    let cache_path = cache_path(path, name)?;
    let decoded = image::ImageReader::open(&cache_path).ok()?.decode().ok()?;
    let rgba = decoded.to_rgba8();
    let (w, h) = (rgba.width() as usize, rgba.height() as usize);
    Some(egui::ColorImage::from_rgba_unmultiplied(
        [w, h],
        rgba.as_raw(),
    ))
}

fn write_cached(path: &Path, name: &str, thumb: &image::RgbaImage) {
    let Some(cache_path) = cache_path(path, name) else {
        return;
    };
    if let Some(dir) = cache_path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let _ = thumb.save(&cache_path);
}

fn cache_path(path: &Path, name: &str) -> Option<PathBuf> {
    let cache_dir = crate::paths::cache_dir()?.join("icons");
    let metadata = fs::metadata(path).ok()?;
    let mtime = metadata
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();

    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    path.hash(&mut hasher);
    name.hash(&mut hasher);
    mtime.hash(&mut hasher);
    metadata.len().hash(&mut hasher);
    let slug = format!("{:016x}.png", hasher.finish());

    Some(cache_dir.join(slug))
}

fn icon_bases() -> Vec<PathBuf> {
    let mut bases = Vec::new();
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        bases.push(home.join(".icons"));
        bases.push(home.join(".local/share/icons"));
    }
    if let Some(data_dirs) = std::env::var_os("XDG_DATA_DIRS") {
        bases.extend(
            data_dirs
                .to_string_lossy()
                .split(':')
                .filter(|s| !s.is_empty())
                .map(|d| PathBuf::from(d).join("icons")),
        );
    }
    bases.push(PathBuf::from("/usr/share/icons"));
    bases.push(PathBuf::from("/usr/share/pixmaps"));
    bases
}

fn resolve_icon(name: &str) -> Option<PathBuf> {
    if name.contains('/') {
        let path = PathBuf::from(name);
        if path.is_file() {
            return Some(path);
        }
    }

    for base in icon_bases() {
        if base.ends_with("pixmaps") {
            for ext in ["png", "svg", "xpm"] {
                let candidate = base.join(format!("{name}.{ext}"));
                if candidate.is_file() && ext != "svg" {
                    return Some(candidate);
                }
            }
            continue;
        }

        for theme in ["hicolor", "Adwaita", "breeze", "Papirus"] {
            let theme_dir = base.join(theme);
            if !theme_dir.is_dir() {
                continue;
            }
            for size in [64, 48, 32, 128, 96, 24] {
                let candidate = theme_dir
                    .join(format!("{size}x{size}"))
                    .join("apps")
                    .join(format!("{name}.png"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }

    None
}
