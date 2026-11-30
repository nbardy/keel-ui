//! `Draw::BackdropBlur` on the CPU. The backdrop is the target as it was before `render`. It is blurred in linear
//! light by three box passes per axis (their sum is close to a Gaussian, with variance `3 * r(r+1)/3 = r(r+1)`) and
//! drawn opaque inside the anti-aliased rounded rect. The GPU uses a Dual-Kawase pyramid instead: both approximate
//! the same Gaussian, so the two backends agree on the look but not to the pixel.
use crate::convert;
use crate::layers::blank_mask;
use kit_core::Shape;
use kit_core::kurbo::{Rect, RoundedRect, RoundedRectRadii};
use kit_paint::RenderError;
use tiny_skia::{Pixmap, PixmapPaint, Transform};

/// `rect` and `radius` are logical px; `scale` is device px per logical px.
pub fn draw(
    top: &mut Pixmap,
    backdrop: &Pixmap,
    shape: (Rect, RoundedRectRadii),
    radius: f64,
    scale: f32,
) -> Result<(), RenderError> {
    let (rect, radii) = shape;
    let s = f64::from(scale);
    let (w, h) = (i64::from(backdrop.width()), i64::from(backdrop.height()));
    // Device pixels the shape touches, inside the target.
    let x0 = ((rect.x0 * s).floor() as i64).clamp(0, w);
    let y0 = ((rect.y0 * s).floor() as i64).clamp(0, h);
    let x1 = ((rect.x1 * s).ceil() as i64).clamp(0, w);
    let y1 = ((rect.y1 * s).ceil() as i64).clamp(0, h);
    if x1 <= x0 || y1 <= y0 {
        return Ok(());
    }
    let sigma = (radius * s).max(0.0);
    let r = box_radius(sigma);
    // Three passes reach 3r; the region past the target edge is clamped, like the GPU's ClampToEdge sampler.
    let reach = 3 * r as i64 + 1;
    let (sx0, sy0) = ((x0 - reach).max(0), (y0 - reach).max(0));
    let (sx1, sy1) = ((x1 + reach).min(w), (y1 + reach).min(h));
    let (rw, rh) = ((sx1 - sx0) as usize, (sy1 - sy0) as usize);
    let lut = decode_lut();
    let data = backdrop.data();
    let mut px: Vec<[f32; 3]> = Vec::with_capacity(rw * rh);
    for y in sy0..sy1 {
        for x in sx0..sx1 {
            let i = ((y * w + x) * 4) as usize;
            // Premultiplied bytes: a translucent backdrop pixel counts as composited over black.
            px.push([
                lut[data[i] as usize],
                lut[data[i + 1] as usize],
                lut[data[i + 2] as usize],
            ]);
        }
    }
    if r > 0 {
        let mut line = Vec::new();
        for _ in 0..3 {
            for row in 0..rh {
                box_line(&mut px, row * rw, 1, rw, r, &mut line);
            }
            for col in 0..rw {
                box_line(&mut px, col, rw, rh, r, &mut line);
            }
        }
    }
    let (tw, th) = ((x1 - x0) as u32, (y1 - y0) as u32);
    let mut tile = crate::layers::blank(tw, th)?;
    for (ty, row) in tile
        .data_mut()
        .chunks_exact_mut(tw as usize * 4)
        .enumerate()
    {
        let src_row = (y0 - sy0) as usize + ty;
        for (tx, out) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let c = px[src_row * rw + (x0 - sx0) as usize + tx];
            out.copy_from_slice(&[encode(c[0]), encode(c[1]), encode(c[2]), 255]);
        }
    }
    let mut mask = blank_mask(top.width(), top.height())?;
    let outline = Shape::RoundRect(RoundedRect::from_rect(rect, radii));
    if let Some(path) = convert::path(&convert::bez(&outline)) {
        mask.fill_path(
            &path,
            convert::fill_rule(),
            true,
            Transform::from_scale(scale, scale),
        );
    }
    top.draw_pixmap(
        x0 as i32,
        y0 as i32,
        tile.as_ref(),
        &PixmapPaint::default(),
        Transform::identity(),
        Some(&mask),
    );
    Ok(())
}

/// Box radius whose three passes have the Gaussian's variance: `r(r+1) = sigma^2`.
fn box_radius(sigma: f64) -> usize {
    (((1.0 + 4.0 * sigma * sigma).sqrt() - 1.0) / 2.0).round() as usize
}

/// One box pass of radius `r` over `n` values starting at `start`, `stride` apart, clamped at both ends.
fn box_line(
    px: &mut [[f32; 3]],
    start: usize,
    stride: usize,
    n: usize,
    r: usize,
    line: &mut Vec<[f32; 3]>,
) {
    line.clear();
    line.extend((0..n).map(|i| px[start + i * stride]));
    let at = |i: isize| line[i.clamp(0, n as isize - 1) as usize];
    let (r, norm) = (r as isize, 1.0 / (2 * r + 1) as f32);
    let mut sum = [0.0f32; 3];
    for i in -r..=r {
        let v = at(i);
        (0..3).for_each(|k| sum[k] += v[k]);
    }
    for i in 0..n as isize {
        px[start + i as usize * stride] = sum.map(|v| v * norm);
        let (add, sub) = (at(i + r + 1), at(i - r));
        (0..3).for_each(|k| sum[k] += add[k] - sub[k]);
    }
}

fn decode_lut() -> [f32; 256] {
    std::array::from_fn(|i| {
        let c = i as f32 / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    })
}

fn encode(c: f32) -> u8 {
    let c = c.clamp(0.0, 1.0);
    let e = if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };
    (e * 255.0 + 0.5) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Three passes of radius r have variance r(r+1): sigma 12 -> r 11.5 rounds to 12 (var 156 vs 144, sigma 12.5).
    #[test]
    fn box_radius_matches_variance() {
        assert_eq!(box_radius(0.0), 0);
        assert_eq!(box_radius(12.0), 12);
        let r = box_radius(30.0) as f64;
        assert!(((r * (r + 1.0)).sqrt() - 30.0).abs() < 0.6);
    }
}
