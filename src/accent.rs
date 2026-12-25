//! A "vibe" color for an application icon, used to tint the selection highlight.
//!
//! The icon's pixels are grouped by hue; the group with the most colorful,
//! most visible pixels wins and its average becomes the accent. Grey, black,
//! white and see-through icons have no vibe: callers fall back to the
//! palette accent.

/// Number of hue groups (30 degrees each).
const HUE_BUCKETS: usize = 12;
/// Pixels more transparent than this are ignored (0..=255).
const MIN_ALPHA: u8 = 128;
/// Pixels less colorful than this (max channel minus min channel, 0..=255)
/// count as grey and are ignored.
const MIN_CHROMA: u8 = 36;
/// Fraction of counted pixels the winning hue must hold; below this the icon
/// is too multicolored to have one vibe... except it still picks the best.
const MIN_COLORFUL_SHARE: f32 = 0.04;

/// Hue of an RGB color in degrees `0.0..360.0`, plus its chroma (0..=255).
fn hue_and_chroma(r: u8, g: u8, b: u8) -> (f32, u8) {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let chroma = max - min;
    if chroma == 0 {
        return (0.0, 0);
    }
    let (r, g, b) = (f32::from(r), f32::from(g), f32::from(b));
    let delta = f32::from(chroma);
    let hue = if max as f32 == r {
        ((g - b) / delta).rem_euclid(6.0)
    } else if max as f32 == g {
        (b - r) / delta + 2.0
    } else {
        (r - g) / delta + 4.0
    };
    (hue * 60.0, chroma)
}

/// The dominant vibrant color of an RGBA8 image, or `None` for icons with no
/// meaningful color (greyscale, transparent).
pub fn dominant_accent(rgba: &[u8]) -> Option<[u8; 3]> {
    // Per bucket: summed weight and weighted channel sums.
    let mut weight = [0f64; HUE_BUCKETS];
    let mut sums = [[0f64; 3]; HUE_BUCKETS];
    let mut counted = 0usize;
    let mut total = 0usize;

    for pixel in rgba.as_chunks::<4>().0 {
        total += 1;
        let (r, g, b, a) = (pixel[0], pixel[1], pixel[2], pixel[3]);
        if a < MIN_ALPHA {
            continue;
        }
        let (hue, chroma) = hue_and_chroma(r, g, b);
        if chroma < MIN_CHROMA {
            continue;
        }
        counted += 1;
        let bucket = ((hue / 30.0) as usize).min(HUE_BUCKETS - 1);
        // More colorful pixels count for more.
        let w = f64::from(chroma);
        weight[bucket] += w;
        sums[bucket][0] += w * f64::from(r);
        sums[bucket][1] += w * f64::from(g);
        sums[bucket][2] += w * f64::from(b);
    }

    if total == 0 || (counted as f32) / (total as f32) < MIN_COLORFUL_SHARE {
        return None;
    }
    let best = (0..HUE_BUCKETS).max_by(|&a, &b| weight[a].total_cmp(&weight[b]))?;
    if weight[best] <= 0.0 {
        return None;
    }
    Some([
        (sums[best][0] / weight[best]).round() as u8,
        (sums[best][1] / weight[best]).round() as u8,
        (sums[best][2] / weight[best]).round() as u8,
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(r: u8, g: u8, b: u8, a: u8, pixels: usize) -> Vec<u8> {
        std::iter::repeat_n([r, g, b, a], pixels)
            .flatten()
            .collect()
    }

    #[test]
    fn solid_red_gives_red() {
        let accent = dominant_accent(&solid(200, 30, 30, 255, 64)).unwrap();
        assert_eq!(accent, [200, 30, 30]);
    }

    #[test]
    fn grey_icon_has_no_accent() {
        assert_eq!(dominant_accent(&solid(120, 120, 120, 255, 64)), None);
    }

    #[test]
    fn transparent_icon_has_no_accent() {
        assert_eq!(dominant_accent(&solid(200, 30, 30, 0, 64)), None);
    }

    #[test]
    fn larger_colorful_area_wins() {
        let mut pixels = solid(30, 60, 200, 255, 50);
        pixels.extend(solid(220, 40, 40, 255, 10));
        let accent = dominant_accent(&pixels).unwrap();
        assert!(
            accent[2] > accent[0],
            "expected blue to win, got {accent:?}"
        );
    }

    #[test]
    fn grey_background_does_not_hide_a_small_colorful_logo() {
        let mut pixels = solid(90, 90, 90, 255, 90);
        pixels.extend(solid(30, 160, 60, 255, 10));
        let accent = dominant_accent(&pixels).unwrap();
        assert!(accent[1] > accent[0] && accent[1] > accent[2]);
    }

    #[test]
    fn empty_image_has_no_accent() {
        assert_eq!(dominant_accent(&[]), None);
    }

    #[test]
    fn hue_of_primary_colors() {
        assert_eq!(hue_and_chroma(255, 0, 0).0, 0.0);
        assert_eq!(hue_and_chroma(0, 255, 0).0, 120.0);
        assert_eq!(hue_and_chroma(0, 0, 255).0, 240.0);
    }
}
