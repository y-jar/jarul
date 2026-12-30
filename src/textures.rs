//! CPU texture store fed by egui's [`TexturesDelta`].
//!
//! This mirrors egui_glow's `set_texture`/`free_texture`: apply `set` before
//! painting and `free` after painting. Full updates replace a texture; partial
//! updates patch a sub-rectangle into an existing texture and refresh its
//! filtering/wrap options.

use std::fmt;

use egui::{ImageData, TextureId, TexturesDelta};

use crate::raster::{Texture, Textures};

/// A `TexturesDelta` that cannot be applied to the store.
#[derive(Debug, PartialEq, Eq)]
pub enum TextureError {
    /// The `ColorImage` pixel count does not match its declared size.
    PixelCount {
        id: TextureId,
        size: [usize; 2],
        pixels: usize,
    },
    /// A partial update named a texture that has not been allocated.
    MissingForPatch(TextureId),
    /// A partial update extends beyond the existing texture.
    OutOfBounds {
        id: TextureId,
        pos: [usize; 2],
        size: [usize; 2],
        texture: [usize; 2],
    },
}

impl fmt::Display for TextureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PixelCount { id, size, pixels } => {
                write!(
                    f,
                    "texture {id:?} size {size:?} does not match {pixels} pixels"
                )
            }
            Self::MissingForPatch(id) => {
                write!(f, "partial update for missing texture {id:?}")
            }
            Self::OutOfBounds {
                id,
                pos,
                size,
                texture,
            } => write!(
                f,
                "texture {id:?} patch at {pos:?} size {size:?} exceeds {texture:?}"
            ),
        }
    }
}

impl std::error::Error for TextureError {}

/// Owns the CPU mirror of every egui texture.
#[derive(Default)]
pub struct TextureStore {
    textures: Textures,
}

impl TextureStore {
    pub fn new() -> TextureStore {
        TextureStore::default()
    }

    /// The texture map consumed by [`crate::raster::paint`].
    pub fn textures(&self) -> &Textures {
        &self.textures
    }

    #[cfg(test)]
    pub fn get(&self, id: TextureId) -> Option<&Texture> {
        self.textures.get(&id)
    }

    /// Applies `delta.set` before painting, stopping at the first invalid
    /// entry.
    pub fn apply_set(&mut self, delta: &TexturesDelta) -> Result<(), TextureError> {
        for (id, image_delta) in &delta.set {
            let ImageData::Color(image) = &image_delta.image;
            let [width, height] = image.size;
            if width.checked_mul(height) != Some(image.pixels.len()) {
                return Err(TextureError::PixelCount {
                    id: *id,
                    size: image.size,
                    pixels: image.pixels.len(),
                });
            }
            match image_delta.pos {
                None => {
                    self.textures.insert(
                        *id,
                        Texture::new(width, height, image.pixels.clone(), image_delta.options),
                    );
                }
                Some([x, y]) => {
                    let texture = self
                        .textures
                        .get_mut(id)
                        .ok_or(TextureError::MissingForPatch(*id))?;
                    let end_x = x.checked_add(width);
                    let end_y = y.checked_add(height);
                    let (Some(end_x), Some(end_y)) = (end_x, end_y) else {
                        return Err(out_of_bounds(*id, [x, y], image.size, texture));
                    };
                    if end_x > texture.width || end_y > texture.height {
                        return Err(out_of_bounds(*id, [x, y], image.size, texture));
                    }
                    for row in 0..height {
                        let source = row * width;
                        let destination = (y + row) * texture.width + x;
                        texture.pixels[destination..destination + width]
                            .copy_from_slice(&image.pixels[source..source + width]);
                    }
                    texture.options = image_delta.options;
                }
            }
        }
        Ok(())
    }

    /// Frees `delta.free` after painting; absent ids are ignored.
    pub fn apply_free(&mut self, delta: &TexturesDelta) {
        for id in &delta.free {
            self.textures.remove(id);
        }
    }
}

fn out_of_bounds(
    id: TextureId,
    pos: [usize; 2],
    size: [usize; 2],
    texture: &Texture,
) -> TextureError {
    TextureError::OutOfBounds {
        id,
        pos,
        size,
        texture: [texture.width, texture.height],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::epaint::ImageDelta;
    use egui::{Color32, ColorImage, TextureOptions};

    fn full_delta(
        id: TextureId,
        size: [usize; 2],
        color: Color32,
        options: TextureOptions,
    ) -> TexturesDelta {
        TexturesDelta {
            set: vec![(
                id,
                ImageDelta::full(ColorImage::filled(size, color), options),
            )],
            free: Vec::new(),
        }
    }

    #[test]
    fn full_update_replaces_the_texture() {
        let id = TextureId::Managed(1);
        let mut store = TextureStore::new();
        store
            .apply_set(&full_delta(
                id,
                [2, 3],
                Color32::RED,
                TextureOptions::LINEAR,
            ))
            .unwrap();
        let texture = store.get(id).expect("full update inserts texture");
        assert_eq!((texture.width, texture.height), (2, 3));
        assert!(texture.pixels.iter().all(|pixel| *pixel == Color32::RED));
        assert_eq!(texture.options, TextureOptions::LINEAR);

        store
            .apply_set(&full_delta(
                id,
                [1, 1],
                Color32::GREEN,
                TextureOptions::NEAREST,
            ))
            .unwrap();
        let texture = store.get(id).unwrap();
        assert_eq!((texture.width, texture.height), (1, 1));
        assert_eq!(texture.pixels, vec![Color32::GREEN]);
        assert_eq!(texture.options, TextureOptions::NEAREST);
    }

    #[test]
    fn partial_update_patches_a_subrectangle_and_options() {
        let id = TextureId::Managed(1);
        let mut store = TextureStore::new();
        store
            .apply_set(&full_delta(
                id,
                [2, 2],
                Color32::RED,
                TextureOptions::LINEAR,
            ))
            .unwrap();
        let patch = TexturesDelta {
            set: vec![(
                id,
                ImageDelta::partial(
                    [1, 0],
                    ColorImage::filled([1, 1], Color32::GREEN),
                    TextureOptions::NEAREST,
                ),
            )],
            free: Vec::new(),
        };
        store.apply_set(&patch).unwrap();
        let texture = store.get(id).unwrap();
        assert_eq!(
            texture.pixels,
            vec![Color32::RED, Color32::GREEN, Color32::RED, Color32::RED]
        );
        assert_eq!(texture.options, TextureOptions::NEAREST);
    }

    #[test]
    fn free_removes_and_absent_free_is_a_noop() {
        let id = TextureId::Managed(1);
        let mut store = TextureStore::new();
        store
            .apply_set(&full_delta(
                id,
                [1, 1],
                Color32::WHITE,
                TextureOptions::NEAREST,
            ))
            .unwrap();
        let free = TexturesDelta {
            set: Vec::new(),
            free: vec![id],
        };
        store.apply_free(&free);
        assert!(store.get(id).is_none());
        store.apply_free(&free);
        assert!(store.get(id).is_none());
    }

    #[test]
    fn rejects_partial_update_for_missing_texture() {
        let id = TextureId::Managed(7);
        let mut store = TextureStore::new();
        let patch = TexturesDelta {
            set: vec![(
                id,
                ImageDelta::partial(
                    [0, 0],
                    ColorImage::filled([1, 1], Color32::GREEN),
                    TextureOptions::NEAREST,
                ),
            )],
            free: Vec::new(),
        };
        assert_eq!(
            store.apply_set(&patch),
            Err(TextureError::MissingForPatch(id))
        );
        assert!(store.get(id).is_none());
    }

    #[test]
    fn rejects_out_of_bounds_patch_without_modifying_texture() {
        let id = TextureId::Managed(1);
        let mut store = TextureStore::new();
        store
            .apply_set(&full_delta(
                id,
                [2, 2],
                Color32::RED,
                TextureOptions::LINEAR,
            ))
            .unwrap();
        let patch = TexturesDelta {
            set: vec![(
                id,
                ImageDelta::partial(
                    [1, 0],
                    ColorImage::filled([2, 1], Color32::GREEN),
                    TextureOptions::NEAREST,
                ),
            )],
            free: Vec::new(),
        };
        assert_eq!(
            store.apply_set(&patch),
            Err(TextureError::OutOfBounds {
                id,
                pos: [1, 0],
                size: [2, 1],
                texture: [2, 2],
            })
        );
        let texture = store.get(id).unwrap();
        assert_eq!(texture.pixels, vec![Color32::RED; 4]);
        assert_eq!(texture.options, TextureOptions::LINEAR);
    }

    #[test]
    fn rejects_image_with_mismatched_pixel_count() {
        let id = TextureId::Managed(1);
        let mut store = TextureStore::new();
        let invalid = ColorImage {
            size: [2, 2],
            source_size: egui::vec2(2.0, 2.0),
            pixels: vec![Color32::RED],
        };
        let delta = TexturesDelta {
            set: vec![(id, ImageDelta::full(invalid, TextureOptions::LINEAR))],
            free: Vec::new(),
        };
        assert_eq!(
            store.apply_set(&delta),
            Err(TextureError::PixelCount {
                id,
                size: [2, 2],
                pixels: 1,
            })
        );
        assert!(store.get(id).is_none());
    }

    #[test]
    fn font_atlas_white_texel_is_preserved() {
        let id = TextureId::Managed(0);
        let mut store = TextureStore::new();
        store
            .apply_set(&full_delta(
                id,
                [1, 1],
                Color32::WHITE,
                TextureOptions::NEAREST,
            ))
            .unwrap();
        assert_eq!(store.get(id).unwrap().pixels[0], Color32::WHITE);
    }
}
