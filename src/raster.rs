//! Software rasterizer for epaint's tessellated `ClippedPrimitive` stream.
//!
//! This module is deliberately independent of Wayland and the window loop:
//! [`paint`] consumes the same [`egui::ClippedPrimitive`] list that
//! `egui_glow` paints and writes into a caller-provided byte buffer.
//!
//! # Contract
//!
//! * Mesh vertex positions are logical points. They are scaled by
//!   `pixels_per_point` to physical pixels, with pixel centers at
//!   `(x + 0.5, y + 0.5)`.
//! * Vertex colors and texture samples are premultiplied sRGB. Colors are
//!   interpolated barycentrically in gamma space, multiplied by the texture
//!   sample (also in gamma space), and blended premultiplied-over:
//!   `rgb = src + dst * (1 - src.a)` and `a = src.a + dst.a * (1 - src.a)`.
//! * Triangles use a consistent top-left fill rule so shared feathering edges
//!   neither crack nor blend twice.
//! * Each primitive's clip rectangle is converted to a physical-pixel scissor
//!   with the same rounding and clamping as `egui_glow`.
//! * Texture options select nearest or bilinear filtering and ClampToEdge,
//!   Repeat, or MirroredRepeat wrapping. Mipmaps are not generated in v1;
//!   jarul's textures use `TextureOptions::LINEAR` with no mipmap mode.
//! * `Primitive::Callback` is ignored (jarul uses none), and meshes whose
//!   texture is missing are skipped, matching `egui_glow`.
//!
//! The target buffer is premultiplied sRGB in `wl_shm` ARGB8888 little-endian
//! byte order: `[B, G, R, A]` for each pixel.

use std::collections::HashMap;

use egui::epaint::{Primitive, Vertex};
use egui::{
    pos2, ClippedPrimitive, Color32, Pos2, Rect, TextureFilter, TextureId, TextureOptions,
    TextureWrapMode,
};

/// A CPU mirror of one egui texture.
#[derive(Clone, Debug)]
pub struct Texture {
    pub width: usize,
    pub height: usize,
    /// Premultiplied sRGB pixels, row-major from top to bottom.
    pub pixels: Vec<Color32>,
    pub options: TextureOptions,
}

impl Texture {
    /// Builds a texture from premultiplied pixels.
    pub fn new(
        width: usize,
        height: usize,
        pixels: Vec<Color32>,
        options: TextureOptions,
    ) -> Texture {
        assert_eq!(width * height, pixels.len(), "texture pixel count mismatch");
        Texture {
            width,
            height,
            pixels,
            options,
        }
    }
}

/// Every texture a frame refers to, keyed by egui's texture id.
pub type Textures = HashMap<TextureId, Texture>;

/// Destination surface for [`paint`].
pub struct Target<'a> {
    /// ARGB8888 little-endian bytes: `[B, G, R, A]`, premultiplied.
    pub pixels: &'a mut [u8],
    pub width: usize,
    pub height: usize,
    /// Row stride in bytes; must be at least `width * 4`.
    pub stride: usize,
}

#[derive(Clone, Copy)]
struct Scissor {
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
}

/// A triangle with all per-triangle setup already done, so parallel bands can
/// share it without recomputing transforms, bounds, or filter selection.
struct PreparedTriangle<'a> {
    pos: [Pos2; 3],
    uv: [[f32; 2]; 3],
    color: [[f32; 4]; 3],
    inv_area: f32,
    top_left: [bool; 3],
    step: [f32; 3],
    x_start: i32,
    x_end: i32,
    y_start: i32,
    y_end: i32,
    filter: TextureFilter,
    texture: &'a Texture,
    /// Precomputed premultiplied source and inverse alpha for constant-color,
    /// constant-UV triangles; skips per-pixel texture sampling and weights.
    solid: Option<SolidFill>,
}

struct SolidFill {
    src: [f32; 4],
    inverse_alpha: f32,
    /// Optional 4x256 channel LUTs (B, G, R, A) for large fills.
    lut: Option<Box<[u8; 1024]>>,
}

fn build_solid_lut(src: [f32; 4], inverse_alpha: f32) -> Box<[u8; 1024]> {
    let mut lut = Box::new([0u8; 1024]);
    for index in 0..=255u8 {
        let dst = byte_to_unit(index);
        let slot = index as usize;
        lut[slot] = unit_to_byte(src[2] + dst * inverse_alpha);
        lut[256 + slot] = unit_to_byte(src[1] + dst * inverse_alpha);
        lut[512 + slot] = unit_to_byte(src[0] + dst * inverse_alpha);
        lut[768 + slot] = unit_to_byte(src[3] + dst * inverse_alpha);
    }
    lut
}

/// Rasterizes `primitives` into `target`.
pub fn paint(
    target: &mut Target<'_>,
    primitives: &[ClippedPrimitive],
    textures: &Textures,
    pixels_per_point: f32,
) {
    if target.width == 0
        || target.height == 0
        || target.stride < target.width * 4
        || target.pixels.len() < target.stride * target.height
        || !(pixels_per_point.is_finite() && pixels_per_point > 0.0)
    {
        return;
    }

    let mut triangles = Vec::new();
    for clipped in primitives {
        let Some(scissor) = scissor(
            clipped.clip_rect,
            target.width,
            target.height,
            pixels_per_point,
        ) else {
            continue;
        };
        let Primitive::Mesh(mesh) = &clipped.primitive else {
            continue;
        };
        let Some(texture) = textures.get(&mesh.texture_id) else {
            continue;
        };
        for triangle in mesh.indices.as_chunks::<3>().0 {
            let (Some(&v0), Some(&v1), Some(&v2)) = (
                mesh.vertices.get(triangle[0] as usize),
                mesh.vertices.get(triangle[1] as usize),
                mesh.vertices.get(triangle[2] as usize),
            ) else {
                continue;
            };
            if let Some(prepared) =
                prepare_triangle(&scissor, [v0, v1, v2], texture, pixels_per_point)
            {
                triangles.push(prepared);
            }
        }
    }
    if triangles.is_empty() {
        return;
    }

    let height = target.height;
    let stride = target.stride;
    let bands = band_count(target.width, height, triangles.len());
    let pixel_len = stride * height;
    if bands <= 1 {
        paint_band(
            &mut target.pixels[..pixel_len],
            stride,
            0,
            height,
            &triangles,
        );
        return;
    }

    let band_height = height.div_ceil(bands);
    let mut rows = &mut target.pixels[..pixel_len];
    std::thread::scope(|scope| {
        let mut y0 = 0;
        while y0 < height {
            let y1 = (y0 + band_height).min(height);
            let (band_pixels, rest) = rows.split_at_mut((y1 - y0) * stride);
            rows = rest;
            let triangles = &triangles;
            scope.spawn(move || paint_band(band_pixels, stride, y0, y1, triangles));
            y0 = y1;
        }
    });
}

fn band_count(width: usize, height: usize, triangle_count: usize) -> usize {
    let workers = std::thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(1);
    let pixels = width.saturating_mul(height);
    if workers <= 1 || triangle_count < 8 || pixels <= 500_000 {
        return 1;
    }
    workers.min(4).min((height / 24).max(1))
}

/// Rasterizes every triangle for one disjoint band of rows, preserving
/// primitive and triangle order within the band.
fn paint_band(
    pixels: &mut [u8],
    stride: usize,
    band_y0: usize,
    band_y1: usize,
    triangles: &[PreparedTriangle<'_>],
) {
    let band_start = band_y0 as i32;
    let band_end = band_y1 as i32;
    for triangle in triangles {
        let y_start = triangle.y_start.max(band_start);
        let y_end = triangle.y_end.min(band_end);
        if y_start >= y_end {
            continue;
        }
        if triangle.solid.is_some() {
            paint_solid_triangle(pixels, stride, band_y0, triangle, y_start, y_end);
        } else {
            paint_triangle_band(pixels, stride, band_y0, triangle, y_start, y_end);
        }
    }
}

/// Converts a logical clip rectangle to physical pixels exactly like
/// `egui_glow`: round corners, clamp to the target, and keep a half-open box.
fn scissor(clip: Rect, width: usize, height: usize, pixels_per_point: f32) -> Option<Scissor> {
    let clamp = |value: i32, max: usize, min: usize| value.clamp(min as i32, max as i32) as usize;
    let min_x = clamp((clip.min.x * pixels_per_point).round() as i32, width, 0);
    let min_y = clamp((clip.min.y * pixels_per_point).round() as i32, height, 0);
    let max_x = clamp((clip.max.x * pixels_per_point).round() as i32, width, min_x);
    let max_y = clamp(
        (clip.max.y * pixels_per_point).round() as i32,
        height,
        min_y,
    );
    (min_x < max_x && min_y < max_y).then_some(Scissor {
        x0: min_x,
        y0: min_y,
        x1: max_x,
        y1: max_y,
    })
}

fn physical(pos: Pos2, pixels_per_point: f32) -> Pos2 {
    pos2(pos.x * pixels_per_point, pos.y * pixels_per_point)
}

const fn build_byte_to_unit() -> [f32; 256] {
    let mut table = [0.0f32; 256];
    let mut index = 0;
    while index < 256 {
        table[index] = index as f32 / 255.0;
        index += 1;
    }
    table
}

/// Exact `u8 / 255.0` values, avoiding a division per channel per pixel.
static BYTE_TO_UNIT: [f32; 256] = build_byte_to_unit();

#[inline]
fn byte_to_unit(value: u8) -> f32 {
    BYTE_TO_UNIT[value as usize]
}

fn color_components(color: Color32) -> [f32; 4] {
    [
        byte_to_unit(color.r()),
        byte_to_unit(color.g()),
        byte_to_unit(color.b()),
        byte_to_unit(color.a()),
    ]
}

/// Twice the signed area of the triangle `a, b, c`.
fn edge(a: Pos2, b: Pos2, c: Pos2) -> f32 {
    (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)
}

/// Whether the directed edge `a -> b` is a top or left edge in screen
/// coordinates for a positive-area triangle, used for top-left tie-breaking.
fn is_top_left(a: Pos2, b: Pos2) -> bool {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    dy < 0.0 || (dy == 0.0 && dx > 0.0)
}

#[inline]
fn edge_accepts(weight: f32, top_left: bool) -> bool {
    weight > 0.0 || (weight == 0.0 && top_left)
}

#[inline]
fn inside_at(pos: &[Pos2; 3], inv_area: f32, top_left: &[bool; 3], x: i32, y: i32) -> bool {
    let p = pos2(x as f32 + 0.5, y as f32 + 0.5);
    edge_accepts(edge(pos[1], pos[2], p) * inv_area, top_left[0])
        && edge_accepts(edge(pos[2], pos[0], p) * inv_area, top_left[1])
        && edge_accepts(edge(pos[0], pos[1], p) * inv_area, top_left[2])
}

/// Exact binary-search span finder, used as a fallback when floating-point
/// edge rounding puts the analytic bounds outside the covered interval.
fn row_span_exact(
    pos: &[Pos2; 3],
    inv_area: f32,
    top_left: &[bool; 3],
    y: i32,
    x_start: i32,
    x_end: i32,
) -> Option<(i32, i32)> {
    let mut lo = x_start;
    let mut hi = x_end;
    for (edge_index, (a_index, b_index)) in [(1, 2), (2, 0), (0, 1)].into_iter().enumerate() {
        let a = pos[a_index];
        let b = pos[b_index];
        let top_left = top_left[edge_index];
        let accepts = |x: i32| {
            let p = pos2(x as f32 + 0.5, y as f32 + 0.5);
            edge_accepts(edge(a, b, p) * inv_area, top_left)
        };
        let left = accepts(lo);
        let right = accepts(hi - 1);
        if !left && !right {
            return None;
        }
        if left && right {
            continue;
        }
        if !left {
            let (mut low, mut high) = (lo, hi - 1);
            while low + 1 < high {
                let mid = low + (high - low) / 2;
                if accepts(mid) {
                    high = mid;
                } else {
                    low = mid;
                }
            }
            lo = high;
        } else {
            let (mut low, mut high) = (lo, hi - 1);
            while low + 1 < high {
                let mid = low + (high - low) / 2;
                if accepts(mid) {
                    low = mid;
                } else {
                    high = mid;
                }
            }
            hi = high;
        }
        if lo >= hi {
            return None;
        }
    }
    Some((lo, hi))
}

/// Finds the exact `[x_start, x_end)` span covered on row `y`.
///
/// Each edge is linear in x, so its zero crossing gives O(1) bounds; the
/// boundaries are then checked against the exact edge/top-left predicate and
/// adjusted, falling back to binary search if the bounds lost the interval.
fn row_span(
    pos: &[Pos2; 3],
    inv_area: f32,
    top_left: &[bool; 3],
    y: i32,
    x_start: i32,
    x_end: i32,
) -> Option<(i32, i32)> {
    let py = y as f64 + 0.5;
    let mut lo = x_start;
    let mut hi = x_end;
    for (edge_index, (a_index, b_index)) in [(1, 2), (2, 0), (0, 1)].into_iter().enumerate() {
        let a = pos[a_index];
        let b = pos[b_index];
        let dx = f64::from(b.x - a.x);
        let dy = f64::from(b.y - a.y);
        if dy == 0.0 {
            let p = pos2(lo as f32 + 0.5, y as f32 + 0.5);
            if !edge_accepts(edge(a, b, p) * inv_area, top_left[edge_index]) {
                return None;
            }
            continue;
        }
        let c = dx * (py - f64::from(a.y)) + dy * (f64::from(a.x) - 0.5);
        let root = c / dy;
        if dy > 0.0 {
            let bound = (root.floor() as i64 + 4).clamp(i64::from(x_start), i64::from(x_end));
            hi = hi.min(bound as i32);
        } else {
            let bound = (root.floor() as i64 - 3).clamp(i64::from(x_start), i64::from(x_end));
            lo = lo.max(bound as i32);
        }
        if lo >= hi {
            break;
        }
    }
    let inside = |x: i32| inside_at(pos, inv_area, top_left, x, y);
    while lo > x_start && inside(lo - 1) {
        lo -= 1;
    }
    while hi < x_end && inside(hi) {
        hi += 1;
    }
    while lo < hi && !inside(lo) {
        lo += 1;
    }
    while hi > lo && !inside(hi - 1) {
        hi -= 1;
    }
    if lo < hi {
        Some((lo, hi))
    } else {
        row_span_exact(pos, inv_area, top_left, y, x_start, x_end)
    }
}

fn prepare_triangle<'a>(
    scissor: &Scissor,
    vertices: [Vertex; 3],
    texture: &'a Texture,
    pixels_per_point: f32,
) -> Option<PreparedTriangle<'a>> {
    let mut pos = [
        physical(vertices[0].pos, pixels_per_point),
        physical(vertices[1].pos, pixels_per_point),
        physical(vertices[2].pos, pixels_per_point),
    ];
    let mut uv = [
        [vertices[0].uv.x, vertices[0].uv.y],
        [vertices[1].uv.x, vertices[1].uv.y],
        [vertices[2].uv.x, vertices[2].uv.y],
    ];
    let mut color = [
        color_components(vertices[0].color),
        color_components(vertices[1].color),
        color_components(vertices[2].color),
    ];

    let mut area = edge(pos[0], pos[1], pos[2]);
    if area < 0.0 {
        pos.swap(1, 2);
        uv.swap(1, 2);
        color.swap(1, 2);
        area = -area;
    }
    if !(area > 0.0 && area.is_finite()) {
        return None;
    }
    let inv_area = 1.0 / area;

    let min_x = pos[0].x.min(pos[1].x).min(pos[2].x).floor() as i32;
    let max_x = pos[0].x.max(pos[1].x).max(pos[2].x).ceil() as i32;
    let min_y = pos[0].y.min(pos[1].y).min(pos[2].y).floor() as i32;
    let max_y = pos[0].y.max(pos[1].y).max(pos[2].y).ceil() as i32;
    let x_start = min_x.max(scissor.x0 as i32);
    let x_end = max_x.min(scissor.x1 as i32);
    let y_start = min_y.max(scissor.y0 as i32);
    let y_end = max_y.min(scissor.y1 as i32);
    if x_start >= x_end || y_start >= y_end {
        return None;
    }

    let top_left = [
        is_top_left(pos[1], pos[2]),
        is_top_left(pos[2], pos[0]),
        is_top_left(pos[0], pos[1]),
    ];
    let filter = if triangle_minifies(&pos, &uv, texture.width, texture.height) {
        texture.options.minification
    } else {
        texture.options.magnification
    };
    let constant_color =
        vertices[0].color == vertices[1].color && vertices[1].color == vertices[2].color;
    let constant_uv = uv[0] == uv[1] && uv[1] == uv[2];
    let solid = if constant_color && constant_uv {
        let texel = sample_texture(texture, uv[0][0], uv[0][1], filter);
        let src = [
            color[0][0] * texel[0],
            color[0][1] * texel[1],
            color[0][2] * texel[2],
            color[0][3] * texel[3],
        ];
        let inverse_alpha = 1.0 - src[3];
        let full_area = ((x_end - x_start).max(0) as usize) * (y_end - y_start).max(0) as usize;
        let lut = (full_area >= 2048).then(|| build_solid_lut(src, inverse_alpha));
        Some(SolidFill {
            src,
            inverse_alpha,
            lut,
        })
    } else {
        None
    };
    Some(PreparedTriangle {
        pos,
        uv,
        color,
        inv_area,
        top_left,
        step: [
            pos[1].y - pos[2].y,
            pos[2].y - pos[0].y,
            pos[0].y - pos[1].y,
        ],
        x_start,
        x_end,
        y_start,
        y_end,
        filter,
        texture,
        solid,
    })
}

fn paint_solid_triangle(
    pixels: &mut [u8],
    stride: usize,
    band_y0: usize,
    triangle: &PreparedTriangle<'_>,
    y_start: i32,
    y_end: i32,
) {
    let PreparedTriangle {
        pos,
        inv_area,
        top_left,
        x_start,
        x_end,
        solid,
        ..
    } = triangle;
    let solid = solid
        .as_ref()
        .expect("solid fast path requires a solid fill");
    for y in y_start..y_end {
        let Some((span_start, span_end)) = row_span(pos, *inv_area, top_left, y, *x_start, *x_end)
        else {
            continue;
        };
        let row_offset = (y as usize - band_y0) * stride;
        if let Some(lut) = solid.lut.as_deref() {
            for x in span_start..span_end {
                let offset = row_offset + x as usize * 4;
                pixels[offset] = lut[pixels[offset] as usize];
                pixels[offset + 1] = lut[256 + pixels[offset + 1] as usize];
                pixels[offset + 2] = lut[512 + pixels[offset + 2] as usize];
                pixels[offset + 3] = lut[768 + pixels[offset + 3] as usize];
            }
        } else {
            for x in span_start..span_end {
                blend_const_at(
                    pixels,
                    row_offset + x as usize * 4,
                    solid.src,
                    solid.inverse_alpha,
                );
            }
        }
    }
}

fn paint_triangle_band(
    pixels: &mut [u8],
    stride: usize,
    band_y0: usize,
    triangle: &PreparedTriangle<'_>,
    y_start: i32,
    y_end: i32,
) {
    let PreparedTriangle {
        pos,
        uv,
        color,
        inv_area,
        top_left,
        step,
        x_start,
        x_end,
        filter,
        texture,
        ..
    } = triangle;
    let w_step = [step[0] * inv_area, step[1] * inv_area, step[2] * inv_area];
    let uv_step = [
        uv[0][0] * w_step[0] + uv[1][0] * w_step[1] + uv[2][0] * w_step[2],
        uv[0][1] * w_step[0] + uv[1][1] * w_step[1] + uv[2][1] * w_step[2],
    ];
    let color_step = [
        color[0][0] * w_step[0] + color[1][0] * w_step[1] + color[2][0] * w_step[2],
        color[0][1] * w_step[0] + color[1][1] * w_step[1] + color[2][1] * w_step[2],
        color[0][2] * w_step[0] + color[1][2] * w_step[1] + color[2][2] * w_step[2],
        color[0][3] * w_step[0] + color[1][3] * w_step[1] + color[2][3] * w_step[2],
    ];
    for y in y_start..y_end {
        let Some((span_start, span_end)) = row_span(pos, *inv_area, top_left, y, *x_start, *x_end)
        else {
            continue;
        };
        let start = pos2(span_start as f32 + 0.5, y as f32 + 0.5);
        let w0 = edge(pos[1], pos[2], start) * inv_area;
        let w1 = edge(pos[2], pos[0], start) * inv_area;
        let w2 = edge(pos[0], pos[1], start) * inv_area;
        let mut u = uv[0][0] * w0 + uv[1][0] * w1 + uv[2][0] * w2;
        let mut v = uv[0][1] * w0 + uv[1][1] * w1 + uv[2][1] * w2;
        let mut c0 = color[0][0] * w0 + color[1][0] * w1 + color[2][0] * w2;
        let mut c1 = color[0][1] * w0 + color[1][1] * w1 + color[2][1] * w2;
        let mut c2 = color[0][2] * w0 + color[1][2] * w1 + color[2][2] * w2;
        let mut c3 = color[0][3] * w0 + color[1][3] * w1 + color[2][3] * w2;
        let row_offset = (y as usize - band_y0) * stride;
        for x in span_start..span_end {
            let texel = sample_texture(texture, u, v, *filter);
            let src = [c0 * texel[0], c1 * texel[1], c2 * texel[2], c3 * texel[3]];
            blend_pixel_at(pixels, row_offset + x as usize * 4, src);
            u += uv_step[0];
            v += uv_step[1];
            c0 += color_step[0];
            c1 += color_step[1];
            c2 += color_step[2];
            c3 += color_step[3];
        }
    }
}

#[inline]
fn unit_to_byte(value: f32) -> u8 {
    (value * 255.0 + 0.5) as u8
}

#[inline]
fn blend_const_at(pixels: &mut [u8], offset: usize, src: [f32; 4], inverse_alpha: f32) {
    let dst_b = byte_to_unit(pixels[offset]);
    let dst_g = byte_to_unit(pixels[offset + 1]);
    let dst_r = byte_to_unit(pixels[offset + 2]);
    let dst_a = byte_to_unit(pixels[offset + 3]);
    pixels[offset] = unit_to_byte(src[2] + dst_b * inverse_alpha);
    pixels[offset + 1] = unit_to_byte(src[1] + dst_g * inverse_alpha);
    pixels[offset + 2] = unit_to_byte(src[0] + dst_r * inverse_alpha);
    pixels[offset + 3] = unit_to_byte(src[3] + dst_a * inverse_alpha);
}

#[inline]
fn blend_pixel_at(pixels: &mut [u8], offset: usize, src: [f32; 4]) {
    blend_const_at(pixels, offset, src, 1.0 - src[3]);
}

/// True when the triangle's texture footprint is denser than the physical
/// pixel footprint, so texture minification (rather than magnification)
/// applies.
fn triangle_minifies(pos: &[Pos2; 3], uv: &[[f32; 2]; 3], width: usize, height: usize) -> bool {
    let pixel_distance = |a: Pos2, b: Pos2| ((b.x - a.x).powi(2) + (b.y - a.y).powi(2)).sqrt();
    let texel_distance = |a: [f32; 2], b: [f32; 2]| {
        (((b[0] - a[0]) * width as f32).powi(2) + ((b[1] - a[1]) * height as f32).powi(2)).sqrt()
    };
    let mut density = 0.0f32;
    for (i, j) in [(0, 1), (1, 2), (2, 0)] {
        let pixels = pixel_distance(pos[i], pos[j]);
        if pixels > 0.0 {
            density = density.max(texel_distance(uv[i], uv[j]) / pixels);
        }
    }
    density > 1.0
}

fn wrap_index(index: i32, len: usize, mode: TextureWrapMode) -> usize {
    if len == 0 {
        return 0;
    }
    let len_i = len as i32;
    match mode {
        TextureWrapMode::ClampToEdge => index.clamp(0, len_i - 1) as usize,
        TextureWrapMode::Repeat => index.rem_euclid(len_i) as usize,
        TextureWrapMode::MirroredRepeat => {
            let period = 2 * len_i;
            let wrapped = index.rem_euclid(period);
            if wrapped >= len_i {
                (period - 1 - wrapped) as usize
            } else {
                wrapped as usize
            }
        }
    }
}

#[inline]
fn texel(texture: &Texture, x: i32, y: i32) -> [f32; 4] {
    let x = wrap_index(x, texture.width, texture.options.wrap_mode);
    let y = wrap_index(y, texture.height, texture.options.wrap_mode);
    color_components(texture.pixels[y * texture.width + x])
}

#[inline]
fn lerp(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
        a[3] + (b[3] - a[3]) * t,
    ]
}

#[inline]
fn sample_texture(texture: &Texture, u: f32, v: f32, filter: TextureFilter) -> [f32; 4] {
    if texture.width == 0 || texture.height == 0 {
        return [0.0; 4];
    }
    let width = texture.width as f32;
    let height = texture.height as f32;
    match filter {
        TextureFilter::Nearest => {
            let x = (u * width).floor() as i32;
            let y = (v * height).floor() as i32;
            texel(texture, x, y)
        }
        TextureFilter::Linear => {
            let fx = u * width - 0.5;
            let fy = v * height - 0.5;
            let x0 = fx.floor();
            let y0 = fy.floor();
            let tx = fx - x0;
            let ty = fy - y0;
            let ix = x0 as i32;
            let iy = y0 as i32;
            let (ix0, ix1, iy0, iy1) = match texture.options.wrap_mode {
                TextureWrapMode::ClampToEdge => {
                    let max_x = texture.width as i32 - 1;
                    let max_y = texture.height as i32 - 1;
                    (
                        ix.clamp(0, max_x) as usize,
                        (ix + 1).clamp(0, max_x) as usize,
                        iy.clamp(0, max_y) as usize,
                        (iy + 1).clamp(0, max_y) as usize,
                    )
                }
                mode => (
                    wrap_index(ix, texture.width, mode),
                    wrap_index(ix + 1, texture.width, mode),
                    wrap_index(iy, texture.height, mode),
                    wrap_index(iy + 1, texture.height, mode),
                ),
            };
            let stride = texture.width;
            let c00 = color_components(texture.pixels[iy0 * stride + ix0]);
            let c10 = color_components(texture.pixels[iy0 * stride + ix1]);
            let c01 = color_components(texture.pixels[iy1 * stride + ix0]);
            let c11 = color_components(texture.pixels[iy1 * stride + ix1]);
            let top = lerp(c00, c10, tx);
            let bottom = lerp(c01, c11, tx);
            lerp(top, bottom, ty)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::epaint::{Mesh, PaintCallback};
    use std::sync::Arc;

    fn white_texture() -> Textures {
        let mut textures = Textures::new();
        textures.insert(
            TextureId::default(),
            Texture::new(1, 1, vec![Color32::WHITE], TextureOptions::NEAREST),
        );
        textures
    }

    fn quad_mesh(rect: Rect, color: Color32, texture_id: TextureId) -> Mesh {
        let vertices = vec![
            Vertex {
                pos: rect.min,
                uv: pos2(0.0, 0.0),
                color,
            },
            Vertex {
                pos: pos2(rect.max.x, rect.min.y),
                uv: pos2(1.0, 0.0),
                color,
            },
            Vertex {
                pos: rect.max,
                uv: pos2(1.0, 1.0),
                color,
            },
            Vertex {
                pos: pos2(rect.min.x, rect.max.y),
                uv: pos2(0.0, 1.0),
                color,
            },
        ];
        Mesh {
            indices: vec![0, 1, 2, 0, 2, 3],
            vertices,
            texture_id,
        }
    }

    fn mesh_primitive(mesh: Mesh, clip: Rect) -> ClippedPrimitive {
        ClippedPrimitive {
            clip_rect: clip,
            primitive: Primitive::Mesh(mesh),
        }
    }

    fn render(
        width: usize,
        height: usize,
        primitives: &[ClippedPrimitive],
        textures: &Textures,
        pixels_per_point: f32,
    ) -> Vec<u8> {
        let mut pixels = vec![0; width * height * 4];
        let mut target = Target {
            pixels: &mut pixels,
            width,
            height,
            stride: width * 4,
        };
        paint(&mut target, primitives, textures, pixels_per_point);
        pixels
    }

    fn pixel_rgba(pixels: &[u8], width: usize, x: usize, y: usize) -> [u8; 4] {
        let offset = (y * width + x) * 4;
        [
            pixels[offset + 2],
            pixels[offset + 1],
            pixels[offset],
            pixels[offset + 3],
        ]
    }

    fn sample_u8(sample: [f32; 4]) -> [u8; 4] {
        sample.map(|channel| (channel * 255.0).round() as u8)
    }

    #[test]
    fn solid_quad_uses_vertex_color() {
        let textures = white_texture();
        let color = Color32::from_rgba_premultiplied(10, 20, 30, 40);
        let mesh = quad_mesh(
            Rect::from_min_max(pos2(0.0, 0.0), pos2(2.0, 2.0)),
            color,
            TextureId::default(),
        );
        let primitive = mesh_primitive(mesh, Rect::from_min_max(pos2(0.0, 0.0), pos2(2.0, 2.0)));
        let pixels = render(2, 2, &[primitive], &textures, 1.0);
        for y in 0..2 {
            for x in 0..2 {
                assert_eq!(
                    pixel_rgba(&pixels, 2, x, y),
                    [10, 20, 30, 40],
                    "pixel ({x}, {y})"
                );
            }
        }
    }

    #[test]
    fn alpha_blend_is_premultiplied_over() {
        let textures = white_texture();
        let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        let opaque = mesh_primitive(quad_mesh(clip, Color32::WHITE, TextureId::default()), clip);
        let transparent_black = mesh_primitive(
            quad_mesh(
                clip,
                Color32::from_rgba_premultiplied(0, 0, 0, 128),
                TextureId::default(),
            ),
            clip,
        );
        let pixels = render(1, 1, &[opaque, transparent_black], &textures, 1.0);
        assert_eq!(pixel_rgba(&pixels, 1, 0, 0), [127, 127, 127, 255]);
    }

    #[test]
    fn texture_sampling_honors_nearest_and_linear_filters() {
        let pixels = vec![Color32::RED, Color32::GREEN];
        let nearest = Texture::new(2, 1, pixels.clone(), TextureOptions::NEAREST);
        assert_eq!(
            sample_u8(sample_texture(&nearest, 0.25, 0.5, TextureFilter::Nearest)),
            [255, 0, 0, 255]
        );
        assert_eq!(
            sample_u8(sample_texture(&nearest, 0.75, 0.5, TextureFilter::Nearest)),
            [0, 255, 0, 255]
        );

        let linear = Texture::new(2, 1, pixels, TextureOptions::LINEAR);
        assert_eq!(
            sample_u8(sample_texture(&linear, 0.5, 0.5, TextureFilter::Linear)),
            [128, 128, 0, 255]
        );
    }

    #[test]
    fn textured_quad_samples_across_its_uvs() {
        let mut textures = Textures::new();
        textures.insert(
            TextureId::default(),
            Texture::new(
                2,
                1,
                vec![Color32::RED, Color32::GREEN],
                TextureOptions::LINEAR,
            ),
        );
        let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(2.0, 1.0));
        let primitive = mesh_primitive(quad_mesh(clip, Color32::WHITE, TextureId::default()), clip);
        let pixels = render(2, 1, &[primitive], &textures, 1.0);
        assert_eq!(pixel_rgba(&pixels, 2, 0, 0), [255, 0, 0, 255]);
        assert_eq!(pixel_rgba(&pixels, 2, 1, 0), [0, 255, 0, 255]);
    }

    #[test]
    fn linear_sampling_clamps_to_edge() {
        let texture = Texture::new(1, 1, vec![Color32::RED], TextureOptions::LINEAR);
        assert_eq!(
            sample_u8(sample_texture(&texture, -5.0, 7.0, TextureFilter::Linear)),
            [255, 0, 0, 255]
        );
    }

    #[test]
    fn clip_rect_scissors_in_physical_pixels() {
        let textures = white_texture();
        let full = Rect::from_min_max(pos2(0.0, 0.0), pos2(4.0, 4.0));
        let clip = Rect::from_min_max(pos2(1.0, 1.0), pos2(3.0, 3.0));
        let primitive = mesh_primitive(quad_mesh(full, Color32::WHITE, TextureId::default()), clip);
        let pixels = render(4, 4, &[primitive], &textures, 1.0);
        for y in 0..4 {
            for x in 0..4 {
                let expected = if (1..3).contains(&x) && (1..3).contains(&y) {
                    [255, 255, 255, 255]
                } else {
                    [0, 0, 0, 0]
                };
                assert_eq!(pixel_rgba(&pixels, 4, x, y), expected, "pixel ({x}, {y})");
            }
        }
    }

    #[test]
    fn clip_rect_rounds_at_fractional_scale() {
        let textures = white_texture();
        let full = Rect::from_min_max(pos2(0.0, 0.0), pos2(4.0, 4.0));
        let clip = Rect::from_min_max(pos2(0.5, 0.5), pos2(2.5, 2.5));
        let primitive = mesh_primitive(quad_mesh(full, Color32::WHITE, TextureId::default()), clip);
        let pixels = render(8, 8, &[primitive], &textures, 2.0);
        for y in 0..8 {
            for x in 0..8 {
                let expected = if (1..5).contains(&x) && (1..5).contains(&y) {
                    [255, 255, 255, 255]
                } else {
                    [0, 0, 0, 0]
                };
                assert_eq!(pixel_rgba(&pixels, 8, x, y), expected, "pixel ({x}, {y})");
            }
        }
    }

    #[test]
    fn shared_edge_is_drawn_once() {
        let textures = white_texture();
        let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(2.0, 2.0));
        let primitive = mesh_primitive(
            quad_mesh(
                clip,
                Color32::from_rgba_premultiplied(0, 0, 0, 128),
                TextureId::default(),
            ),
            clip,
        );
        let pixels = render(2, 2, &[primitive], &textures, 1.0);
        for y in 0..2 {
            for x in 0..2 {
                assert_eq!(
                    pixel_rgba(&pixels, 2, x, y),
                    [0, 0, 0, 128],
                    "pixel ({x}, {y}) on or beside the shared diagonal"
                );
            }
        }
    }

    #[test]
    fn reversed_winding_renders_identically() {
        // epaint emits meshes with inconsistent winding and `egui_glow`
        // disables backface culling, so the rasterizer normalizes every
        // triangle to positive area. Both windings of the same quad must
        // produce identical pixels.
        let textures = white_texture();
        let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(2.0, 2.0));
        let color = Color32::from_rgba_premultiplied(20, 100, 200, 180);
        let vertices = vec![
            Vertex {
                pos: clip.min,
                uv: pos2(0.0, 0.0),
                color,
            },
            Vertex {
                pos: pos2(clip.max.x, clip.min.y),
                uv: pos2(1.0, 0.0),
                color,
            },
            Vertex {
                pos: clip.max,
                uv: pos2(1.0, 1.0),
                color,
            },
            Vertex {
                pos: pos2(clip.min.x, clip.max.y),
                uv: pos2(0.0, 1.0),
                color,
            },
        ];
        let forward = Mesh {
            indices: vec![0, 1, 2, 0, 2, 3],
            vertices: vertices.clone(),
            texture_id: TextureId::default(),
        };
        // Reverse each triangle's vertex order: [0,1,2] -> [2,1,0] and
        // [0,2,3] -> [3,2,0]. Both are odd permutations, flipping the sign
        // of the signed area and exercising the normalization swap.
        let reversed = Mesh {
            indices: vec![2, 1, 0, 3, 2, 0],
            vertices,
            texture_id: TextureId::default(),
        };

        let pixels_forward = render(2, 2, &[mesh_primitive(forward, clip)], &textures, 1.0);
        let pixels_reversed = render(2, 2, &[mesh_primitive(reversed, clip)], &textures, 1.0);
        assert_eq!(
            pixels_forward, pixels_reversed,
            "winding must not change the rendered pixels"
        );
        assert_ne!(
            pixels_forward,
            vec![0; 2 * 2 * 4],
            "the quad should actually be painted"
        );
    }

    #[test]
    fn missing_texture_and_callbacks_are_skipped() {
        let textures = white_texture();
        let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(2.0, 2.0));
        let missing = TextureId::Managed(99);
        let mesh = quad_mesh(clip, Color32::WHITE, missing);
        let callback = ClippedPrimitive {
            clip_rect: clip,
            primitive: Primitive::Callback(PaintCallback {
                rect: clip,
                callback: Arc::new(()),
            }),
        };
        let pixels = render(
            2,
            2,
            &[mesh_primitive(mesh, clip), callback],
            &textures,
            1.0,
        );
        assert_eq!(pixels, vec![0; 2 * 2 * 4]);
    }

    #[test]
    fn parallel_rendering_is_deterministic() {
        let textures = white_texture();
        let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(200.0, 200.0));
        let mut primitives = Vec::new();
        for index in 1..=6u8 {
            let inset = f32::from(index) * 10.0;
            let rect = Rect::from_min_max(pos2(inset, inset), pos2(200.0 - inset, 200.0 - inset));
            let color = Color32::from_rgba_unmultiplied(index * 20, index * 12, index * 8, 120);
            primitives.push(mesh_primitive(
                quad_mesh(rect, color, TextureId::default()),
                clip,
            ));
        }
        let first = render(200, 200, &primitives, &textures, 1.0);
        let second = render(200, 200, &primitives, &textures, 1.0);
        assert_eq!(first, second);
        assert_ne!(first, vec![0; 200 * 200 * 4]);
    }
}
