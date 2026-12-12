//! IJG jpeg-6b integer inverse transform and original Q8 JPEG import.
//! Numerical code copyright 1991-1998 Thomas G. Lane; see src/jpeg-licenses.txt.
use crate::jpeg_coefficients::{read_jpeg_coefficients, Adobe, Jfif, JpegComponent};
use crate::pixel_input::{fail, normalize_cmyk_pixels, DecodedImage, InputError};

fn imul(a: i64, b: i64) -> i64 { (a as i32).wrapping_mul(b as i32) as i64 }
fn inverse_transform(v: &[i64; 8]) -> [i64; 8] {
    let (mut z2, mut z3) = (v[2], v[6]); let z1 = imul(z2 + z3, 4433);
    let (even2, even3) = (z1 - imul(z3, 15137), z1 + imul(z2, 6270));
    let even0 = ((v[0] + v[4]) as i32).wrapping_shl(13) as i64;
    let even1 = ((v[0] - v[4]) as i32).wrapping_shl(13) as i64;
    let (t10, t11, t12, t13) = (even0 + even3, even1 + even2, even1 - even2, even0 - even3);
    let (mut a, mut b, mut c, mut d) = (v[7], v[5], v[3], v[1]);
    let (p, q) = (a + d, b + c); z2 = a + c; z3 = b + d;
    let z5 = imul(z2 + z3, 9633); let (odd_p, odd_q) = (-imul(p, 7373), -imul(q, 20995));
    z2 = -imul(z2, 16069) + z5; z3 = -imul(z3, 3196) + z5;
    a = imul(a, 2446) + odd_p + z2; b = imul(b, 16819) + odd_q + z3;
    c = imul(c, 25172) + odd_q + z2; d = imul(d, 12299) + odd_p + z3;
    [t10+d,t11+c,t12+b,t13+a,t13-a,t12-b,t11-c,t10-d]
}
fn component_samples(c: &JpegComponent, width: usize, height: usize, max_h: usize, max_v: usize) -> Result<Vec<u8>, InputError> {
    let stride = c.blocks_per_line * 8;
    let mut pixels = vec![0u8; stride * c.blocks_per_column * 8]; let mut workspace = [0i64;64]; let mut values = [0i64;8];
    for y in 0..c.blocks_per_column { for x in 0..c.blocks_per_line {
        let coeff = &c.blocks[y * c.block_stride + x];
        for col in 0..8 {
            for row in 0..8 { values[row] = coeff[col + row * 8] as i64 * c.quantization_table[col + row * 8] as i64; }
            let transformed = inverse_transform(&values);
            for row in 0..8 { workspace[col + row * 8] = ((transformed[row] + 1024) as i32 >> 11) as i64; }
        }
        for row in 0..8 {
            values.copy_from_slice(&workspace[row * 8..row * 8 + 8]); let transformed = inverse_transform(&values);
            for col in 0..8 {
                let index = (((transformed[col] + 131072) as i32 >> 18) & 1023) as usize;
                pixels[(y * 8 + row) * stride + x * 8 + col] = if index < 128 { (index + 128) as u8 } else if index < 512 { 255 } else if index < 896 { 0 } else { (index - 896) as u8 };
            }
        }
    } }
    if max_h % c.h != 0 || max_v % c.v != 0 { return fail("Fractional JPEG sampling is unsupported."); }
    let (horizontal, vertical) = (max_h / c.h, max_v / c.v);
    let (actual_width, actual_height) = (width.div_ceil(horizontal), height.div_ceil(vertical));
    let sample = |x: isize, y: isize| -> i32 { pixels[y.clamp(0, actual_height as isize - 1) as usize * stride + x.clamp(0, actual_width as isize - 1) as usize] as i32 };
    let mut output = vec![0; width * height];
    for y in 0..height { for x in 0..width {
        let (col, row) = ((x / horizontal) as isize, (y / vertical) as isize); let mut value = sample(col, row);
        if horizontal == 2 && actual_width > 2 && vertical == 1 { value = (value * 3 + sample(col + if x % 2 != 0 { 1 } else { -1 }, row) + if x % 2 != 0 { 2 } else { 1 }) >> 2; }
        else if horizontal == 2 && actual_width > 2 && vertical == 2 {
            let near = row + if y % 2 != 0 { 1 } else { -1 }; let next = col + if x % 2 != 0 { 1 } else { -1 };
            let current = sample(col, row) * 3 + sample(col, near); let neighbor = sample(next, row) * 3 + sample(next, near);
            value = (current * 3 + neighbor + if x % 2 != 0 { 7 } else { 8 }) >> 4;
        }
        output[y * width + x] = value as u8;
    } }
    Ok(output)
}
#[derive(Debug, Clone)]
pub struct JpegSamples { pub block_span: usize, pub width: usize, pub height: usize, pub planes: Vec<Vec<u8>>, pub jfif: Option<Jfif>, pub adobe: Option<Adobe>, pub component_ids: Vec<u8>, quantization: Option<JpegQuantization> }
pub fn read_jpeg_samples(encoded: &[u8]) -> Result<JpegSamples, InputError> {
    let f = read_jpeg_coefficients(encoded)?;
    let planes = f.components.iter().map(|c| component_samples(c, f.width, f.height, f.max_h, f.max_v)).collect::<Result<Vec<_>, _>>()?;
    let quantization = JpegQuantization::from_frame(&f);
    Ok(JpegSamples { quantization, block_span: 8 * f.max_h.max(f.max_v), width: f.width, height: f.height, planes, jfif: f.jfif, adobe: f.adobe, component_ids: f.components.iter().map(|c| c.id).collect() })
}
pub fn convert_jpeg_ycbcr(planes: &mut [Vec<u8>]) {
    for pixel in 0..planes[0].len() {
        let (y, cb, cr) = (planes[0][pixel] as i32, planes[1][pixel] as i32 - 128, planes[2][pixel] as i32 - 128);
        planes[0][pixel] = (y + ((91881 * cr + 32768) >> 16)).clamp(0, 255) as u8;
        planes[1][pixel] = (y + ((-22554 * cb - 46802 * cr + 32768) >> 16)).clamp(0, 255) as u8;
        planes[2][pixel] = (y + ((116130 * cb + 32768) >> 16)).clamp(0, 255) as u8;
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JpegPixels { pub block_span: usize, pub width: usize, pub height: usize, pub bgra: Vec<u8>, pub color_space: u8, pub black: Option<Vec<u8>>, quantization: Option<JpegQuantization> }
pub fn decode_jpeg_pixels(encoded: &[u8]) -> Result<JpegPixels, InputError> {
    let mut frame = read_jpeg_samples(encoded)?;
    if ![1,3,4].contains(&frame.planes.len()) { return fail("Unsupported JPEG component count."); }
    let cmyk = frame.planes.len() == 4;
    let direct_rgb = frame.jfif.is_none() && frame.adobe.as_ref().map_or(frame.component_ids == [82,71,66], |a| a.transform_code == 0);
    let ycc = frame.planes.len() == 3 && !direct_rgb || cmyk && frame.adobe.as_ref().is_some_and(|a| a.transform_code == 2);
    if ycc { convert_jpeg_ycbcr(&mut frame.planes); }
    let mut bgra = vec![0; frame.width * frame.height * 4];
    for pixel in 0..frame.width * frame.height {
        let red = frame.planes[0][pixel]; let green = if frame.planes.len() == 1 { red } else { frame.planes[1][pixel] }; let blue = if frame.planes.len() == 1 { red } else { frame.planes[2][pixel] };
        let out = &mut bgra[pixel * 4..pixel * 4 + 4];
        out.copy_from_slice(&[blue,green,red,255]);
        if cmyk { if !ycc { for c in &mut out[..3] { *c = 255 - *c; } } frame.planes[3][pixel] = 255 - frame.planes[3][pixel]; }
    }
    let quantization = if !cmyk && (ycc || frame.planes.len() == 1) { frame.quantization } else { None };
    Ok(JpegPixels { quantization, block_span: frame.block_span, width: frame.width, height: frame.height, bgra, color_space: if cmyk { 12 } else { 1 }, black: if cmyk { frame.planes.pop() } else { None } })
}
pub fn decode_jpeg(encoded: &[u8]) -> Result<DecodedImage, InputError> {
    let mut p = decode_jpeg_pixels(encoded)?; if let Some(black) = &p.black { normalize_cmyk_pixels(&mut p.bgra, black); }
    Ok(DecodedImage { width: p.width, height: p.height, bgra: p.bgra, has_alpha: false, format: "jpeg", jpeg_block_span: Some(p.block_span), jpeg_quantization: p.quantization.map(std::sync::Arc::new) })
}

/// Evidence for trying flat paints. Keep block means and a bit for luma
/// detail, so retaining a document does not retain its full coefficient arrays.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JpegQuantization {
    planes: Vec<BlockMeans>,
    detail: Vec<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct BlockMeans {
    width: usize,
    height: usize,
    step: i32,
    dc: Vec<i32>,
}

/// In a purely horizontal or vertical profile, one monotone edge cannot
/// produce a higher AC magnitude than the first. Each of the seven possible
/// unit steps has this property, and their first harmonics have the same sign.
/// A monotone profile is a sum of such steps with nonnegative weights.
/// If even the rounding intervals rule that out, preserve the two edges of
/// a possible narrow stroke with local paints before starting a trial.
fn has_stroke(block: &[i32; 64], table: &[i32; 64]) -> bool {
    let magnitude = |i: usize| 2 * i64::from(block[i]).abs();
    for stride in [1, 8] {
        let upper = (magnitude(stride) + 1) * i64::from(table[stride]);
        let stronger = (2..8).map(|k| k * stride)
            .any(|i| (magnitude(i) - 1) * i64::from(table[i]) > upper);
        if stronger && block.iter().enumerate()
            .all(|(i, &v)| v == 0 || (i % stride == 0 && i / stride < 8)) {
            return true;
        }
    }
    false
}

/// How far the coverage fit can move a label edge, in whole pixels.
const REACH: usize = (crate::curve_coverage::MAX_COORDINATE_MOVE
    * crate::curve_coverage::FIT_PASSES as f64) as usize;

impl JpegQuantization {
    fn from_frame(frame: &crate::jpeg_coefficients::JpegCoefficients) -> Option<Self> {
        let y = frame.components.first()?;
        // An 8x8 constant block has DC = 8 * (level - 128). If a one-byte
        // change is resolvable, keep local paints without a speculative trace.
        if y.quantization_table[0] <= 8 || y.h != frame.max_h || y.v != frame.max_v {
            return None;
        }
        fn blocks(component: &JpegComponent) -> impl Iterator<Item = &[i32; 64]> {
            component.blocks.chunks(component.block_stride)
                .take(component.blocks_per_column)
                .flat_map(move |row| &row[..component.blocks_per_line])
        }
        let detail: Vec<_> = blocks(y).map(|b| b[1..].iter().any(|&ac| ac != 0)).collect();
        // Only assume that flat regions dominate when a strict majority of
        // the coded luma blocks have no AC signal. Ignore MCU padding.
        if detail.iter().filter(|&&b| b).count() * 2 >= detail.len() {
            return None;
        }
        if blocks(y).zip(&detail).any(|(b, &ac)| ac && has_stroke(b, &y.quantization_table)) {
            return None;
        }
        let planes = frame.components.iter().map(|c| BlockMeans {
            width: 8 * (frame.max_h / c.h),
            height: 8 * (frame.max_v / c.v),
            step: c.quantization_table[0],
            dc: blocks(c).map(|b| b[0]).collect(),
        }).collect();
        Some(Self { planes, detail })
    }

    // Project BGRA to the signed component values used by the forward DCT.
    fn level([b, g, r, _]: [u8; 4], channel: usize) -> f64 {
        let [b, g, r] = [b, g, r].map(f64::from);
        match channel {
            0 => 0.114 * b + 0.587 * g + 0.299 * r - 128.,
            1 => 0.5 * b - 0.331264 * g - 0.168736 * r,
            _ => -0.081312 * b - 0.418688 * g + 0.5 * r,
        }
    }

    /// Mixing fixed paints cannot extend their range in any component.
    /// Require a solid 2x2 patch so one ringing pixel cannot veto a trial.
    pub(crate) fn covers_levels(&self, width: usize, pixels: &[u8], palette: &[[u8; 4]]) -> bool {
        if palette.is_empty() { return true; }
        let pixels = pixels.as_chunks::<4>().0;
        for (channel, plane) in self.planes.iter().enumerate() {
            let levels = palette.iter().map(|&c| Self::level(c, channel));
            let (low, high) = levels.fold((f64::INFINITY, f64::NEG_INFINITY),
                |(lo, hi), v| (lo.min(v), hi.max(v)));
            // Two rounded levels can differ by one DC bin.
            let step = f64::from(plane.step) / 8.;
            // The patch spans two samples of this component on each axis,
            // so a single ringing sample of a subsampled plane cannot veto.
            let (patch_w, patch_h) = (plane.width / 4, plane.height / 4);
            let height = pixels.len() / width;
            for y in patch_h - 1..height {
                for x in patch_w - 1..width {
                    let color = pixels[y * width + x];
                    if (low - step..=high + step).contains(&Self::level(color, channel)) {
                        continue;
                    }
                    let solid = (y + 1 - patch_h..=y).all(|py| {
                        pixels[py * width + x + 1 - patch_w..=py * width + x].iter().all(|&p| p == color)
                    });
                    if solid {
                        return false;
                    }
                }
            }
        }
        true
    }

    /// Test the configured labels before smoothing. This is a feasibility
    /// check. Neighbouring pixels need not agree on the same edge movement,
    /// and a later gradient might recover detail we conservatively reject.
    pub(crate) fn explains(
        &self, width: usize, height: usize, decoded: &[u8], paint: impl Fn(usize) -> [u8; 4],
    ) -> bool {
        let pixels = decoded.as_chunks::<4>().0;
        for (channel, plane) in self.planes.iter().enumerate() {
            let columns = width.div_ceil(plane.width);
            let area = (plane.width * plane.height) as f64;
            let step = f64::from(plane.step) / 8.;
            let color = |i| Self::level(paint(i), channel);
            for (block, &dc) in plane.dc.iter().enumerate() {
                let left = block % columns * plane.width;
                let top = block / columns * plane.height;
                let first = top * width + left;
                let mut detail = false;
                let mut decoded_detail = false;
                let (mut low, mut high, mut raw) = (0., 0., 0.);
                // The mean commutes with box subsampling. Replicate edge
                // samples for a partial block without allocating a plane.
                for row in top..top + plane.height {
                    let y = row.min(height - 1);
                    for col in left..left + plane.width {
                        let x = col.min(width - 1);
                        let i = y * width + x;
                        raw += Self::level(pixels[i], channel);
                        decoded_detail |= pixels[i] != pixels[first];
                        // The coverage fit moves each coordinate at most
                        // MAX_COORDINATE_MOVE per pass for FIT_PASSES passes, so
                        // an edge can land up to REACH pixels from its label.
                        // A box sample mixes the cells the moved edges cross;
                        // its extrema lie in the window of that radius.
                        let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
                        for ny in y.saturating_sub(REACH)..=(y + REACH).min(height - 1) {
                            for nx in x.saturating_sub(REACH)..=(x + REACH).min(width - 1) {
                                let v = color(ny * width + nx);
                                lo = lo.min(v);
                                hi = hi.max(v);
                            }
                        }
                        detail |= lo != hi;
                        low += lo;
                        high += hi;
                    }
                }
                if channel == 0 && self.detail[block] && decoded_detail && !detail {
                    return false;
                }
                // Compare two half-bin rounding intervals. Clipping and chroma
                // interpolation can put the decoded mean outside its own bin.
                let target = f64::from(dc) * step;
                let margin = (raw / area - target).abs().max(step / 2.) + step / 2.;
                if low / area > target + margin || high / area < target - margin {
                    return false;
                }
            }
        }
        true
    }
}

#[cfg(test)]
mod jpeg_evidence_tests {
    use super::*;

    #[test]
    fn one_edge_is_monotone_but_a_thin_rule_needs_two_edges() {
        let q = [16; 64];
        for stride in [1, 8] {
            for cut in 1..8 {
                let mut step = [0; 64];
                for k in 1..8 {
                    let angle = std::f64::consts::PI * k as f64 / 8.;
                    let ac = (0..cut).map(|x| ((x as f64 + 0.5) * angle).cos()).sum::<f64>();
                    step[k * stride] = (ac * 200. * 2f64.sqrt() / 16.).round() as i32;
                }
                assert!(!has_stroke(&step, &q));
            }
            let mut pulse = [0; 64];
            pulse[stride * 2] = 1; // Rounding intervals still touch.
            assert!(!has_stroke(&pulse, &q));
            pulse[stride * 2] = 2;
            assert!(has_stroke(&pulse, &q));
        }
    }

    #[test]
    fn small_light_patch_cannot_be_painted_with_dark_and_beige_inks() {
        let evidence = JpegQuantization {
            planes: vec![BlockMeans { width: 8, height: 8, step: 40, dc: vec![0] }],
            detail: vec![true],
        };
        let mut pixels = [[30, 30, 30, 255]; 64];
        let palette = [[30, 30, 30, 255], [200, 226, 243, 255]];
        pixels[9] = [255; 4];
        assert!(evidence.covers_levels(8, pixels.as_flattened(), &palette));
        for i in [10, 17, 18] { pixels[i] = [255; 4]; }
        assert!(!evidence.covers_levels(8, pixels.as_flattened(), &palette));
        assert!(evidence.covers_levels(8, pixels.as_flattened(), &[palette[0], [255; 4]]));
    }

    #[test]
    fn solid_color_outside_the_chroma_range_vetoes_a_gray_palette() {
        let plane = BlockMeans { width: 8, height: 8, step: 40, dc: vec![0] };
        let evidence = JpegQuantization {
            planes: vec![plane.clone(), plane.clone(), plane],
            detail: vec![false],
        };
        let palette = [[0, 0, 0, 255], [255; 4]];
        let blue = [[255, 0, 0, 255]; 64];
        assert!(!evidence.covers_levels(8, blue.as_flattened(), &palette));
    }

    #[test]
    fn one_ringing_sample_of_subsampled_chroma_cannot_veto() {
        // 4:2:0: each chroma sample covers 2x2 pixels, so its patch is 4x4.
        let luma = BlockMeans { width: 8, height: 8, step: 40, dc: vec![0; 4] };
        let chroma = BlockMeans { width: 16, height: 16, step: 40, dc: vec![0] };
        let evidence = JpegQuantization {
            planes: vec![luma, chroma.clone(), chroma],
            detail: vec![false; 4],
        };
        // Grays whose luma range holds the blue below; only chroma is out.
        let gray = [128, 128, 128, 255];
        let palette = [[100, 100, 100, 255], [200, 200, 200, 255]];
        let mut pixels = [gray; 256];
        // One overshooting chroma sample: a solid 2x2 patch of blue.
        for i in [34, 35, 50, 51] { pixels[i] = [255, 96, 96, 255]; }
        assert!(evidence.covers_levels(16, pixels.as_flattened(), &palette));
        // Two samples on each axis are real color the palette cannot reach.
        for y in 2..6 { for x in 2..6 { pixels[y * 16 + x] = [255, 96, 96, 255]; } }
        assert!(!evidence.covers_levels(16, pixels.as_flattened(), &palette));
    }

    #[test]
    fn subpixel_motion_on_both_axes_reaches_a_diagonal_neighbor() {
        let evidence = JpegQuantization {
            planes: vec![BlockMeans { width: 8, height: 8, step: 16, dc: vec![0, 0, 0, -64] }],
            detail: vec![true, false, false, false],
        };
        let mut pixels = [[128; 4]; 16 * 16];
        for row in 8..16 { pixels[row * 16 + 8..row * 16 + 16].fill([0; 4]); }
        let mut decoded = pixels;
        decoded[7 * 16 + 7] = [96; 4]; // Quarter coverage from the opposite corner.
        assert!(evidence.explains(16, 16, decoded.as_flattened(), |i| pixels[i]));
    }

    #[test]
    fn only_a_nearby_edge_can_explain_detail_in_a_flat_block() {
        let mut evidence = JpegQuantization {
            planes: vec![BlockMeans { width: 8, height: 8, step: 16, dc: vec![4, -64] }],
            detail: vec![true, false],
        };
        // At x=8 the edge can shift partway into the first block,
        // lowering its mean by eight levels without adding any regions.
        let mut decoded = [[144; 4]; 16 * 8];
        let mut segmented = decoded;
        for row in 0..8 {
            decoded[row * 16 + 7] = [80; 4];
            decoded[row * 16 + 8..row * 16 + 16].fill([0; 4]);
            segmented[row * 16 + 8..row * 16 + 16].fill([0; 4]);
        }
        assert!(evidence.explains(16, 8, decoded.as_flattened(), |i| segmented[i]));
        segmented.fill([144; 4]);
        // Even a matching DC cannot hide missing detail.
        evidence.planes[0].dc = vec![8, 8];
        assert!(!evidence.explains(16, 8, decoded.as_flattened(), |i| segmented[i]));
        // A missing flat accent can fail on its mean alone.
        evidence.detail[0] = false;
        evidence.planes[0].dc[1] = -64;
        assert!(!evidence.explains(16, 8, decoded.as_flattened(), |i| segmented[i]));
    }
}
