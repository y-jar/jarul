//! The CPU pixelate-out close animation.
//!
//! When the launcher closes, the final rendered frame is copied into an owned
//! ARGB8888 buffer and replayed as ever-larger pixel blocks (a mosaic), then
//! the window goes away. The animation runs entirely on the CPU: each level
//! fills `2^level` blocks by nearest-neighbor sampling the block center.
//!
//! Lifecycle: [`Pixelate::capture`] right after the final frame is
//! rasterized, then [`Pixelate::draw_level`] once per animation step.

use std::time::Duration;

use crate::raster::Target;

/// Mip levels drawn in order: level `n` makes blocks of `2^n` pixels.
/// Small blocks first, then bigger ones take over.
pub const LEVELS: [i32; 5] = [1, 2, 3, 4, 5];
/// How long each level is shown. `LEVELS.len() * STEP` is the whole animation.
pub const STEP: Duration = Duration::from_millis(40);

/// Which animation level to show `elapsed` after the animation started.
/// `None` means the animation is over. Kept for the timing tests; the overlay
/// drives levels by step index in the event loop.
#[cfg(test)]
pub fn level_at(elapsed: Duration) -> Option<i32> {
    let step = (elapsed.as_millis() / STEP.as_millis()) as usize;
    LEVELS.get(step).copied()
}

/// CPU snapshot of the last rendered frame.
pub struct Pixelate {
    width: usize,
    height: usize,
    stride: usize,
    /// ARGB8888 little-endian bytes: `[B, G, R, A]`, premultiplied.
    pixels: Vec<u8>,
}

impl Pixelate {
    /// Copies the current target (`width` by `height` pixels) into a snapshot.
    pub fn capture(target: &Target<'_>) -> Pixelate {
        let len = target.stride * target.height;
        Pixelate {
            width: target.width,
            height: target.height,
            stride: target.stride,
            pixels: target.pixels[..len].to_vec(),
        }
    }

    /// Paints the snapshot as blocks of `2^level` pixels over the target.
    pub fn draw_level(&self, level: i32, target: &mut Target<'_>) {
        if target.width != self.width
            || target.height != self.height
            || target.pixels.len() < target.stride * target.height
        {
            return;
        }
        let block = 1usize << level.clamp(0, 16);
        let mut y = 0;
        while y < target.height {
            let sample_y = (y + block / 2).min(self.height - 1);
            let mut x = 0;
            while x < target.width {
                let sample_x = (x + block / 2).min(self.width - 1);
                let source = sample_y * self.stride + sample_x * 4;
                let pixel = [
                    self.pixels[source],
                    self.pixels[source + 1],
                    self.pixels[source + 2],
                    self.pixels[source + 3],
                ];
                let end_y = (y + block).min(target.height);
                let end_x = (x + block).min(target.width);
                for row in y..end_y {
                    let row_offset = row * target.stride;
                    for column in x..end_x {
                        let offset = row_offset + column * 4;
                        target.pixels[offset..offset + 4].copy_from_slice(&pixel);
                    }
                }
                x += block;
            }
            y += block;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_target(pixels: &mut [u8]) -> Target<'_> {
        Target {
            pixels,
            width: 4,
            height: 4,
            stride: 16,
        }
    }

    #[test]
    fn levels_advance_with_time_and_then_end() {
        assert_eq!(level_at(Duration::ZERO), Some(1));
        assert_eq!(level_at(STEP), Some(2));
        assert_eq!(level_at(STEP * 4 + Duration::from_millis(1)), Some(5));
        assert_eq!(level_at(STEP * LEVELS.len() as u32), None);
    }

    #[test]
    fn whole_animation_is_quick() {
        assert!(STEP * LEVELS.len() as u32 <= Duration::from_millis(250));
    }

    #[test]
    fn draw_level_fills_blocks_from_block_centers() {
        let mut source_pixels = vec![0u8; 16 * 4];
        for pixel in 0..16 {
            let offset = pixel * 4;
            source_pixels[offset] = (pixel * 4) as u8;
            source_pixels[offset + 1] = (pixel * 4 + 1) as u8;
            source_pixels[offset + 2] = (pixel * 4 + 2) as u8;
            source_pixels[offset + 3] = 0xFF;
        }
        let snapshot = {
            let source = sample_target(&mut source_pixels);
            Pixelate::capture(&source)
        };

        let mut level_one = vec![0u8; 16 * 4];
        {
            let mut target = sample_target(&mut level_one);
            snapshot.draw_level(1, &mut target);
        }
        for row in 0..4 {
            for column in 0..4 {
                let sample = (row / 2 * 2 + 1) * 4 + (column / 2 * 2 + 1);
                let expected = [
                    (sample * 4) as u8,
                    (sample * 4 + 1) as u8,
                    (sample * 4 + 2) as u8,
                    0xFF,
                ];
                let offset = (row * 4 + column) * 4;
                assert_eq!(
                    &level_one[offset..offset + 4],
                    &expected,
                    "pixel ({column}, {row})"
                );
            }
        }

        let mut level_two = vec![0u8; 16 * 4];
        {
            let mut target = sample_target(&mut level_two);
            snapshot.draw_level(2, &mut target);
        }
        // One 4x4 block samples the center pixel (2, 2), index 10.
        let expected = [40, 41, 42, 0xFF];
        assert!(level_two
            .as_chunks::<4>()
            .0
            .iter()
            .all(|pixel| *pixel == expected));
    }

    #[test]
    fn draw_level_ignores_a_mismatched_target_size() {
        let mut source_pixels = vec![7u8; 16 * 4];
        let snapshot = {
            let source = sample_target(&mut source_pixels);
            Pixelate::capture(&source)
        };
        let mut small = vec![0u8; 2 * 2 * 4];
        let mut target = Target {
            pixels: &mut small,
            width: 2,
            height: 2,
            stride: 8,
        };
        snapshot.draw_level(1, &mut target);
        assert_eq!(small, vec![0u8; 2 * 2 * 4]);
    }
}
