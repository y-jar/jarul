//! The pixelate-out close animation.
//!
//! When the launcher closes, the last rendered frame is copied into a GL
//! texture and replayed as ever-larger pixel blocks (a mosaic), then the
//! window goes away. No shader is needed: the snapshot's mip chain already
//! holds averaged, power-of-two downscales, and blitting a small mip level back
//! onto the screen with `NEAREST` filtering produces exactly the blocky look.
//!
//! Lifecycle: [`Pixelate::capture`] right after the final frame is painted
//! (before the buffer swap), then [`Pixelate::draw_level`] once per animation
//! step.

use std::sync::Arc;
use std::time::Duration;

use egui_glow::glow::{self, HasContext};

/// Mip levels drawn in order: level `n` makes blocks of `2^n` pixels.
/// Small blocks first, then bigger ones take over.
pub const LEVELS: [i32; 5] = [1, 2, 3, 4, 5];
/// How long each level is shown. `LEVELS.len() * STEP` is the whole animation.
pub const STEP: Duration = Duration::from_millis(40);

/// Which animation level to show `elapsed` after the animation started.
/// `None` means the animation is over.
pub fn level_at(elapsed: Duration) -> Option<i32> {
    let step = (elapsed.as_millis() / STEP.as_millis()) as usize;
    LEVELS.get(step).copied()
}

/// GL objects holding the snapshot of the last frame.
pub struct Pixelate {
    gl: Arc<glow::Context>,
    texture: glow::Texture,
    width: i32,
    height: i32,
    /// One framebuffer per mip level, created on first use.
    level_framebuffers: Vec<Option<glow::Framebuffer>>,
}

impl Pixelate {
    /// Copies the current back buffer (`width` by `height` pixels) into a
    /// texture and builds its mip chain. Call before `swap_buffers`.
    pub fn capture(gl: Arc<glow::Context>, width: i32, height: i32) -> Option<Pixelate> {
        // SAFETY: plain GL calls on the context that is current on this thread.
        unsafe {
            let texture = gl.create_texture().ok()?;
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            gl.copy_tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA, 0, 0, width, height, 0);
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MIN_FILTER,
                glow::NEAREST_MIPMAP_NEAREST as i32,
            );
            gl.generate_mipmap(glow::TEXTURE_2D);
            gl.bind_texture(glow::TEXTURE_2D, None);
            Some(Pixelate {
                gl,
                texture,
                width,
                height,
                level_framebuffers: (0..=LEVELS.len() as i32 + 1).map(|_| None).collect(),
            })
        }
    }

    /// Paints the snapshot as blocks of `2^level` pixels over the whole surface.
    pub fn draw_level(&mut self, level: i32) {
        let index = level.max(0) as usize;
        let Some(slot) = self.level_framebuffers.get_mut(index) else {
            return;
        };
        let gl = &self.gl;
        // SAFETY: plain GL calls on the context that is current on this thread.
        unsafe {
            let framebuffer = match slot {
                Some(existing) => *existing,
                None => {
                    let Ok(created) = gl.create_framebuffer() else {
                        return;
                    };
                    gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(created));
                    gl.framebuffer_texture_2d(
                        glow::READ_FRAMEBUFFER,
                        glow::COLOR_ATTACHMENT0,
                        glow::TEXTURE_2D,
                        Some(self.texture),
                        level,
                    );
                    *slot = Some(created);
                    created
                }
            };
            let level_width = (self.width >> level).max(1);
            let level_height = (self.height >> level).max(1);

            gl.disable(glow::SCISSOR_TEST);
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(framebuffer));
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, None);
            gl.clear_color(0.0, 0.0, 0.0, 0.0);
            gl.clear(glow::COLOR_BUFFER_BIT);
            gl.blit_framebuffer(
                0,
                0,
                level_width,
                level_height,
                0,
                0,
                self.width,
                self.height,
                glow::COLOR_BUFFER_BIT,
                glow::NEAREST,
            );
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        }
    }
}

impl Drop for Pixelate {
    fn drop(&mut self) {
        // SAFETY: deleting objects this struct created.
        unsafe {
            for framebuffer in self.level_framebuffers.iter().flatten() {
                self.gl.delete_framebuffer(*framebuffer);
            }
            self.gl.delete_texture(self.texture);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
