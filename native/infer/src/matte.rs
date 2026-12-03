//! Pre- and post-processing for matting models (BEN3).
//!
//! These mirror the reference Python pipeline exactly: input is stretched (no aspect
//! preservation) with OpenCV's u8 `INTER_LANCZOS4`, and the mask comes back with
//! `F.interpolate(mode="bilinear", align_corners=False)`. Swapping either for a "nicer" resize
//! (antialiased Lanczos, area averaging…) visibly changes the masks.

use image::{DynamicImage, RgbImage, RgbaImage};
use rayon::prelude::*;

/// Per-axis taps for OpenCV's `INTER_LANCZOS4`: 8 source indices (clamped at the borders) and
/// fixed-point weights scaled by 2048, for each destination index. The kernel is not widened
/// when downscaling (no antialiasing), like OpenCV.
fn lanczos4_taps(src: usize, dst: usize) -> Vec<([usize; 8], [i32; 8])> {
    use std::f64::consts::PI;
    let scale = src as f64 / dst as f64;
    (0..dst)
        .map(|d| {
            let fx = ((d as f64 + 0.5) * scale - 0.5) as f32;
            let sx = fx.floor() as isize;
            let fx = (fx - sx as f32) as f64;
            let mut w = [0f64; 8];
            for (i, wi) in w.iter_mut().enumerate() {
                let t = fx + 3.0 - i as f64; // distance from tap i
                *wi = if t.abs() < 1e-6 {
                    1.0
                } else {
                    let y = t * PI / 4.0;
                    4.0 * (4.0 * y).sin() * y.sin() / (4.0 * y * y)
                };
            }
            let sum: f64 = w.iter().sum();
            let idx =
                std::array::from_fn(|i| (sx - 3 + i as isize).clamp(0, src as isize - 1) as usize);
            let coef = std::array::from_fn(|i| (w[i] / sum * 2048.0).round() as i32);
            (idx, coef)
        })
        .collect()
}

/// Stretch to `n`×`n` with a port of `cv2.resize(..., INTER_LANCZOS4)` for u8, and pack as CHW
/// f32 in [0,1].
pub fn preprocess(rgb: &RgbImage, n: usize) -> Vec<f32> {
    let (sw, sh) = (rgb.width() as usize, rgb.height() as usize);
    let src = rgb.as_raw();
    let (xt, yt) = (lanczos4_taps(sw, n), lanczos4_taps(sh, n));

    // Horizontal pass on every source row, kept in fixed point (scale 2048) like OpenCV.
    let mut tmp = vec![0i32; sh * n * 3];
    tmp.par_chunks_mut(n * 3).enumerate().for_each(|(y, out)| {
        let row = &src[y * sw * 3..][..sw * 3];
        for (x, (idx, coef)) in xt.iter().enumerate() {
            for c in 0..3 {
                out[x * 3 + c] = (0..8).map(|k| row[idx[k] * 3 + c] as i32 * coef[k]).sum();
            }
        }
    });
    // Vertical pass, then round/saturate from scale 2048*2048.
    let mut hwc = vec![0u8; n * n * 3];
    hwc.par_chunks_mut(n * 3).enumerate().for_each(|(y, out)| {
        let (idx, coef) = &yt[y];
        for x in 0..n {
            for c in 0..3 {
                let acc: i64 = (0..8)
                    .map(|k| tmp[(idx[k] * n + x) * 3 + c] as i64 * coef[k] as i64)
                    .sum();
                out[x * 3 + c] = ((acc + (1 << 21)) >> 22).clamp(0, 255) as u8;
            }
        }
    });
    let mut chw = vec![0f32; 3 * n * n];
    for (c, plane) in chw.chunks_mut(n * n).enumerate() {
        for (dst, src) in plane.iter_mut().zip(hwc.as_chunks::<3>().0) {
            *dst = src[c] as f32 / 255.0;
        }
    }
    chw
}

/// Bilinear resize with `align_corners=False` and no antialiasing, i.e. exactly what
/// `F.interpolate(mode="bilinear", align_corners=False)` does. Output is quantized to u8.
pub fn resize_mask(src: &[f32], sw: usize, sh: usize, dw: usize, dh: usize) -> Vec<u8> {
    let axis = |d: usize, s: usize| -> Vec<(usize, usize, f32)> {
        let scale = s as f32 / d as f32;
        (0..d)
            .map(|o| {
                let x = ((o as f32 + 0.5) * scale - 0.5).max(0.0);
                let x0 = (x as usize).min(s - 1);
                let x1 = (x0 + 1).min(s - 1);
                (x0, x1, x - x0 as f32)
            })
            .collect()
    };
    let (xs, ys) = (axis(dw, sw), axis(dh, sh));
    let mut out = vec![0u8; dw * dh];
    out.par_chunks_mut(dw).enumerate().for_each(|(oy, row)| {
        let (y0, y1, fy) = ys[oy];
        let (r0, r1) = (&src[y0 * sw..][..sw], &src[y1 * sw..][..sw]);
        for (o, &(x0, x1, fx)) in row.iter_mut().zip(&xs) {
            let top = r0[x0] + (r0[x1] - r0[x0]) * fx;
            let bot = r1[x0] + (r1[x1] - r1[x0]) * fx;
            let v = top + (bot - top) * fy;
            *o = (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    });
    out
}

/// What to put behind the cut-out subject.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fill {
    Transparent,
    Color([u8; 3]),
}

impl std::str::FromStr for Fill {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> anyhow::Result<Self> {
        if s == "transparent" {
            return Ok(Self::Transparent);
        }
        let hex = s.strip_prefix('#').unwrap_or(s);
        if hex.len() != 6 || !hex.is_ascii() {
            anyhow::bail!("fill must be `transparent` or #rrggbb, got {s:?}");
        }
        let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16);
        Ok(Self::Color([byte(0)?, byte(2)?, byte(4)?]))
    }
}

/// Apply `mask` (one byte per pixel) to `img`.
pub fn composite(img: &DynamicImage, mask: &[u8], fill: Fill) -> DynamicImage {
    match fill {
        Fill::Transparent => {
            let mut rgba: RgbaImage = img.to_rgba8();
            rgba.par_chunks_mut(4).zip(mask).for_each(|(px, &a)| {
                // Keep any transparency the source already had.
                px[3] = ((px[3] as u16 * a as u16 + 127) / 255) as u8;
                // Clear the colour under (nearly) transparent pixels. VP9 keeps alpha as a side
                // stream in WebM, and players that ignore it (Safari, QuickTime...) would show
                // the original background otherwise. Models leave faint noise in the background,
                // hence the threshold: under 8/255 the change is invisible where alpha works.
                if px[3] < 8 {
                    px[..3].fill(0);
                }
            });
            DynamicImage::ImageRgba8(rgba)
        }
        Fill::Color(bg) => {
            let mut rgb = img.to_rgb8();
            rgb.par_chunks_mut(3).zip(mask).for_each(|(px, &a)| {
                for c in 0..3 {
                    let v = px[c] as u32 * a as u32 + bg[c] as u32 * (255 - a as u32);
                    px[c] = ((v + 127) / 255) as u8;
                }
            });
            DynamicImage::ImageRgb8(rgb)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_sizes_round_trip() {
        // Same-size Lanczos4 is the identity (the centre tap carries all the weight).
        let img = RgbImage::from_fn(16, 16, |x, y| image::Rgb([x as u8 * 9, y as u8 * 7, 128]));
        let chw = preprocess(&img, 16);
        for (i, px) in img.pixels().enumerate() {
            for c in 0..3 {
                assert_eq!((chw[c * 256 + i] * 255.0).round() as u8, px[c]);
            }
        }
        let mask: Vec<f32> = (0..64).map(|i| i as f32 / 63.0).collect();
        let out = resize_mask(&mask, 8, 8, 8, 8);
        for (a, b) in mask.iter().zip(&out) {
            assert_eq!((a * 255.0).round() as u8, *b);
        }
    }

    #[test]
    fn fill_parsing_and_composite() {
        assert_eq!("transparent".parse::<Fill>().unwrap(), Fill::Transparent);
        assert_eq!(
            "#00ff7f".parse::<Fill>().unwrap(),
            Fill::Color([0, 255, 127])
        );
        assert!("#0f0".parse::<Fill>().is_err());
        let img = DynamicImage::ImageRgb8(RgbImage::from_pixel(2, 1, image::Rgb([200, 100, 0])));
        let mask = [255, 0];
        let out = composite(&img, &mask, Fill::Transparent).to_rgba8();
        assert_eq!(out.as_raw(), &[200, 100, 0, 255, 0, 0, 0, 0]);
        let out = composite(&img, &[128, 3], Fill::Transparent).to_rgba8();
        assert_eq!(out.as_raw(), &[200, 100, 0, 128, 0, 0, 0, 3]);
        let out = composite(&img, &mask, Fill::Color([0, 255, 0])).to_rgb8();
        assert_eq!(out.as_raw(), &[200, 100, 0, 0, 255, 0]);
    }
}
