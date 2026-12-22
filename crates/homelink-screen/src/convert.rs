//! Colour conversion between screen pixels (BGRA / RGBA) and the NV12 format
//! that video encoders and decoders use. BT.709, limited range, on all cores.

use rayon::prelude::*;

/// Bytes needed for an NV12 image: a full-size Y plane and a half-height UV plane.
pub fn nv12_len(width: usize, height: usize) -> usize {
    width * height + width * (height / 2)
}

#[inline]
fn luma(r: i32, g: i32, b: i32) -> u8 {
    (((47 * r + 157 * g + 16 * b + 128) >> 8) + 16) as u8
}

/// `width` and `height` must be even. `bgra` has `stride` bytes per row.
pub fn bgra_to_nv12(bgra: &[u8], stride: usize, width: usize, height: usize, nv12: &mut [u8]) {
    assert!(width % 2 == 0 && height % 2 == 0);
    assert!(nv12.len() >= nv12_len(width, height));
    let (y_plane, uv_plane) = nv12.split_at_mut(width * height);

    // Each task handles two image rows and the one chroma row they share.
    y_plane
        .par_chunks_mut(width * 2)
        .zip(uv_plane.par_chunks_mut(width))
        .enumerate()
        .for_each(|(pair, (y_rows, uv_row))| {
            let top = &bgra[pair * 2 * stride..];
            let bottom = &bgra[(pair * 2 + 1) * stride..];
            let (y_top, y_bottom) = y_rows.split_at_mut(width);
            for x in (0..width).step_by(2) {
                let mut sum = (0i32, 0i32, 0i32);
                for (row, y_out) in [(top, &mut *y_top), (bottom, &mut *y_bottom)] {
                    for dx in 0..2 {
                        let p = &row[(x + dx) * 4..(x + dx) * 4 + 3];
                        let (b, g, r) = (p[0] as i32, p[1] as i32, p[2] as i32);
                        y_out[x + dx] = luma(r, g, b);
                        sum = (sum.0 + r, sum.1 + g, sum.2 + b);
                    }
                }
                // Chroma from the average of the 2x2 block.
                let (r, g, b) = ((sum.0 + 2) >> 2, (sum.1 + 2) >> 2, (sum.2 + 2) >> 2);
                uv_row[x] = (((-26 * r - 87 * g + 112 * b + 128) >> 8) + 128) as u8;
                uv_row[x + 1] = (((112 * r - 102 * g - 10 * b + 128) >> 8) + 128) as u8;
            }
        });
}

/// Converts NV12 to opaque RGBA. `y` and `uv` have `stride` bytes per row.
pub fn nv12_to_rgba(
    y: &[u8],
    uv: &[u8],
    stride: usize,
    width: usize,
    height: usize,
    rgba: &mut [u8],
) {
    assert!(rgba.len() >= width * height * 4);
    rgba[..width * height * 4]
        .par_chunks_mut(width * 4)
        .enumerate()
        .for_each(|(row, out)| {
            let y_row = &y[row * stride..row * stride + width];
            let uv_row = &uv[(row / 2) * stride..];
            for x in 0..width {
                let c = 298 * (y_row[x] as i32 - 16) + 128;
                let d = uv_row[x & !1] as i32 - 128;
                let e = uv_row[x | 1] as i32 - 128;
                let px = &mut out[x * 4..x * 4 + 4];
                px[0] = ((c + 459 * e) >> 8).clamp(0, 255) as u8;
                px[1] = ((c - 55 * d - 136 * e) >> 8).clamp(0, 255) as u8;
                px[2] = ((c + 541 * d) >> 8).clamp(0, 255) as u8;
                px[3] = 255;
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A flat colour must survive BGRA -> NV12 -> RGBA within rounding error.
    #[test]
    fn colours_survive_a_round_trip() {
        let (w, h) = (8, 4);
        for (r, g, b) in [(0u8, 0u8, 0u8), (255, 255, 255), (255, 0, 0), (0, 255, 0), (0, 0, 255), (120, 60, 200)] {
            let bgra: Vec<u8> = (0..w * h).flat_map(|_| [b, g, r, 255]).collect();
            let mut nv12 = vec![0u8; nv12_len(w, h)];
            bgra_to_nv12(&bgra, w * 4, w, h, &mut nv12);
            let mut rgba = vec![0u8; w * h * 4];
            nv12_to_rgba(&nv12[..w * h], &nv12[w * h..], w, w, h, &mut rgba);
            for px in rgba.chunks(4) {
                for (got, want) in px[..3].iter().zip([r, g, b]) {
                    assert!((*got as i32 - want as i32).abs() <= 3, "{:?} became {:?}", (r, g, b), px);
                }
                assert_eq!(px[3], 255);
            }
        }
    }

    /// The source stride may be wider than the image; the padding must be ignored.
    #[test]
    fn honours_the_source_stride() {
        let (w, h, stride) = (4, 2, 4 * 4 + 12);
        let mut bgra = vec![77u8; stride * h];
        for row in 0..h {
            for x in 0..w {
                bgra[row * stride + x * 4..row * stride + x * 4 + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
        let mut nv12 = vec![0u8; nv12_len(w, h)];
        bgra_to_nv12(&bgra, stride, w, h, &mut nv12);
        assert!(nv12[..w * h].iter().all(|y| *y == 235), "{:?}", &nv12[..w * h]);
    }
}
