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
    let quantization = planes.first().and_then(|y| JpegQuantization::from_frame(&f, y));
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

#[path = "jpeg-shading.rs"]
pub(crate) mod shading;

/// Compact block evidence retained after decoding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JpegQuantization {
    pub(crate) flat: Option<FlatEvidence>,
    pub(crate) shading: Option<shading::Evidence>,
}

impl JpegQuantization {
    fn from_frame(frame: &crate::jpeg_coefficients::JpegCoefficients, luma: &[u8]) -> Option<Self> {
        let shading = shading::Evidence::find(frame, luma);
        let flat = FlatEvidence::from_frame(frame, luma)
            .filter(|_| shading.is_none() || !shading::has_ramp(&frame.components[0]));
        (flat.is_some() || shading.is_some()).then_some(Self { flat, shading })
    }

    pub(crate) fn restore_shading(
        &self, image: &crate::image_resize::OwnedImage, cancel: &std::sync::atomic::AtomicBool,
    ) -> Option<(Vec<u8>, crate::jpeg_partition::BlockNoise)> {
        let evidence = self.shading.as_ref()?;
        let (pixels, mean_variance) = evidence.restore(image.width, image.height, &image.bgra, cancel)?;
        let noise = crate::jpeg_partition::BlockNoise::measure(
            image, &pixels, mean_variance, evidence.slope_variance(), |x, y| evidence.alternating_at(x, y),
        );
        Some((pixels, noise))
    }
}

/// Evidence that fixed paints can explain the drawing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FlatEvidence {
    planes: Vec<BlockMeans>,
    strokes: Vec<Stroke>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Stroke {
    block: usize,
    stride: usize,
    first_step: i32,
    // A nonzero entry stores the quantizer and sign of a higher
    // harmonic whose entire magnitude bin exceeds the first's.
    witnesses: [i32; 6],
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct BlockMeans {
    width: usize,
    height: usize,
    step: i32,
    dc: Vec<i32>,
    detail: Vec<bool>,
}

impl BlockMeans {
    // A unit change in the block mean changes the 8x8 DC coefficient by eight.
    fn level_step(&self) -> f64 { f64::from(self.step) / 8. }
}

/// In a purely horizontal or vertical profile, one monotone edge cannot
/// produce a higher AC magnitude than the first. Each of the seven possible
/// unit steps has this property, and their first harmonics have the same sign.
/// A monotone profile is a sum of such steps with nonnegative weights.
/// Test whether the half-bin bounds rule out every monotone profile.
fn witness(first: i32, first_step: i32, ac: i32, step: i32) -> i32 {
    let high = (2 * i64::from(first).abs() + 1) * i64::from(first_step);
    let low = (2 * i64::from(ac).abs() - 1) * i64::from(step);
    if low > high { ac.signum() * step } else { 0 }
}

fn stroke(block: &[i32; 64], table: &[i32; 64], index: usize) -> Option<Stroke> {
    // The bound applies only to a one-dimensional profile.
    let stride = [1, 8].into_iter().find(|&s| block.iter().enumerate()
        .all(|(i, &v)| v == 0 || (i % s == 0 && i / s < 8)))?;
    let first_step = table[stride];
    let witnesses = std::array::from_fn(|k| {
        let i = (k + 2) * stride;
        witness(block[stride], first_step, block[i], table[i])
    });
    (witnesses != [0; 6]).then_some(Stroke { block: index, stride, first_step, witnesses })
}

impl Stroke {
    fn survives(&self, width: usize, height: usize, paint: &impl Fn(usize) -> [u8; 4]) -> bool {
        if self.first_step == 0 { return false; }
        let columns = width.div_ceil(8);
        let left = self.block % columns * 8;
        let top = self.block / columns * 8;
        let mut profile = [0.; 8];
        for j in 0..8 {
            for i in 0..8 {
                let p = (top + j).min(height - 1) * width + (left + i).min(width - 1);
                profile[if self.stride == 1 { i } else { j }] += component_level(paint(p), 0) / 8.;
            }
        }
        // The orthonormal 8x8 DCT with one zero frequency is sqrt(2)
        // times the cosine sum of the eight row or column means.
        let encode = |k: usize, step: i32| {
            let angle = k as f64 * std::f64::consts::FRAC_PI_8;
            let ac: f64 = profile.iter().enumerate()
                .map(|(i, v)| v * libm::cos((i as f64 + 0.5) * angle)).sum();
            (ac * std::f64::consts::SQRT_2 / f64::from(step)).round() as i32
        };
        let first = encode(1, self.first_step);
        self.witnesses.iter().enumerate().all(|(i, &signed)| {
            let step = signed.abs();
            step == 0 || witness(first, self.first_step, encode(i + 2, step), step) == signed
        })
    }
}

fn extrema(values: impl Iterator<Item = f64>) -> (f64, f64) {
    values.fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| (lo.min(v), hi.max(v)))
}

/// Project BGRA to the signed component values used by the forward DCT.
fn component_level([b, g, r, _]: [u8; 4], channel: usize) -> f64 {
    let [b, g, r] = [b, g, r].map(f64::from);
    match channel {
        0 => 0.114 * b + 0.587 * g + 0.299 * r - 128.,
        1 => 0.5 * b - 0.331264 * g - 0.168736 * r,
        _ => -0.081312 * b - 0.418688 * g + 0.5 * r,
    }
}

/// How far the coverage fit can move a label edge, in whole pixels.
const REACH: usize = (crate::curve_coverage::MAX_COORDINATE_MOVE
    * crate::curve_coverage::FIT_PASSES as f64) as usize;

/// Visible blocks in scan order, excluding MCU padding.
fn blocks(component: &JpegComponent) -> impl Iterator<Item = &[i32; 64]> {
    component.blocks.chunks(component.block_stride)
        .take(component.blocks_per_column)
        .flat_map(move |row| &row[..component.blocks_per_line])
}

impl FlatEvidence {
    fn from_frame(frame: &crate::jpeg_coefficients::JpegCoefficients, luma: &[u8]) -> Option<Self> {
        let y = frame.components.first()?;
        // An 8x8 constant block has DC = 8 * (level - 128). If a one-byte
        // change is resolvable, keep local paints without a speculative trace.
        if y.quantization_table[0] <= 8 || y.h != frame.max_h || y.v != frame.max_v {
            return None;
        }
        let detail = |c: &JpegComponent| blocks(c)
            .map(|b| b[1..].iter().any(|&ac| ac != 0)).collect::<Vec<_>>();
        let luma_detail = detail(y);
        // Only assume that flat regions dominate when a strict majority of
        // the coded luma blocks have no AC signal. Ignore MCU padding.
        if luma_detail.iter().filter(|&&b| b).count() * 2 >= luma_detail.len() {
            return None;
        }
        let strokes = blocks(y).enumerate().filter(|&(i, _)| luma_detail[i])
            .filter_map(|(i, b)| stroke(b, &y.quantization_table, i)).collect();
        let plane = |c: &JpegComponent, detail| BlockMeans {
            width: 8 * (frame.max_h / c.h),
            height: 8 * (frame.max_v / c.v),
            step: c.quantization_table[0],
            dc: blocks(c).map(|b| b[0]).collect(),
            detail,
        };
        let mut planes = vec![plane(y, luma_detail)];
        planes.extend(frame.components[1..].iter().map(|c| plane(c, detail(c))));
        let evidence = Self { planes, strokes };
        // Luma alone cannot protect a colored rule if the document has
        // independent chroma structure. Keep local paints in that case.
        (evidence.strokes.is_empty() || evidence.chroma_follows_luma(frame.width, luma))
            .then_some(evidence)
    }

    fn chroma_follows_luma(&self, width: usize, luma: &[u8]) -> bool {
        let height = luma.len() / width;
        let y_step = f64::from(self.planes[0].step);
        self.planes[1..].iter().all(|c| {
            let columns = width.div_ceil(c.width);
            // Chroma and luma need the same footprint, including edge
            // replication for partial blocks. DC is eight times the mean.
            let points: Vec<_> = c.dc.iter().enumerate().map(|(i, &dc)| {
                let left = i % columns * c.width;
                let top = i / columns * c.height;
                let mut sum = 0u32;
                for row in top..top + c.height {
                    let start = row.min(height - 1) * width;
                    for col in left..left + c.width {
                        sum += u32::from(luma[start + col.min(width - 1)]);
                    }
                }
                (8. * f64::from(sum) / (c.width * c.height) as f64, f64::from(dc) * f64::from(c.step))
            }).collect();
            let (low, high) = extrema(points.iter().map(|p| p.0));
            if high - low <= y_step { return false; }
            let midpoint_at_luma = |y| {
                let (lo, hi) = extrema(points.iter().filter(|p| p.0 == y).map(|p| p.1));
                (lo + hi) / 2.
            };
            let slope = (midpoint_at_luma(high) - midpoint_at_luma(low)) / (high - low);
            // A common intercept must fit every chroma and luma DC
            // interval. Each component contributes half a bin on each side.
            let (lo, hi) = extrema(points.iter().map(|&(y, value)| value - y * slope));
            hi - lo <= f64::from(c.step) + slope.abs() * y_step
        })
    }

    fn palette_range(&self, channel: usize, palette: &[[u8; 4]]) -> std::ops::RangeInclusive<f64> {
        let (low, high) = extrema(palette.iter().map(|&ink| component_level(ink, channel)));
        // Two rounded levels can differ by one DC bin.
        let step = self.planes[channel].level_step();
        low - step..=high + step
    }

    /// Group AC-free blocks by luma DC. A shared luma can hide different
    /// colors, so require a joint majority in all encoded components.
    pub(crate) fn plateau_palette(&self, width: usize, pixels: &[u8]) -> Option<Vec<[u8; 4]>> {
        let y = &self.planes[0];
        let columns = width.div_ceil(8);
        let pixels = pixels.as_chunks::<4>().0;
        let height = pixels.len() / width;
        let mut groups = std::collections::BTreeMap::<i32, Vec<usize>>::new();
        for (i, &detail) in y.detail.iter().enumerate() {
            if detail { continue; }
            groups.entry(y.dc[i]).or_default().push(i);
            // Same capacity as automatic palette analysis in ImageDocument.
            if groups.len() > 12 { return None; }
        }
        if groups.len() < 2 { return None; }

        let mut colors = Vec::with_capacity(groups.len());
        for blocks in groups.values() {
            // A chroma block that sees only this plateau must measure the
            // same ink. Its DC interval extends half a bin on either side.
            for plane in &self.planes[1..] {
                let (w, h) = (plane.width / 8, plane.height / 8);
                let (low, high) = extrema(blocks.iter().filter_map(|&i| {
                    let (x, row) = (i % columns, i / columns);
                    if !x.is_multiple_of(w) || !row.is_multiple_of(h) { return None; }
                    let flat = (row..(row + h).min(height.div_ceil(8))).all(|r| {
                        (x..(x + w).min(columns)).all(|col| {
                            let j = r * columns + col;
                            !y.detail[j] && y.dc[j] == y.dc[i]
                        })
                    });
                    flat.then(|| f64::from(plane.dc[row / h * columns.div_ceil(w) + x / w]))
                }));
                if high - low > 1. { return None; }
            }
            let samples = blocks.iter().flat_map(|&i| {
                let x = i % columns * 8;
                let top = i / columns * 8;
                (top..(top + 8).min(height)).flat_map(move |row| {
                    &pixels[row * width + x..row * width + (x + 8).min(width)]
                })
            });
            let mut histogram = [[0usize; 256]; 3];
            let mut n = 0;
            for p in samples.clone() {
                n += 1;
                for k in 0..3 {
                    histogram[k][p[k] as usize] += 1;
                }
            }
            let mut ink = [255; 4];
            for (channel, bins) in ink.iter_mut().zip(&histogram) {
                let mut count = 0;
                *channel = bins.iter().position(|&frequency| {
                    count += frequency;
                    count > n / 2
                })? as u8;
            }
            // Two rounded levels are uncertain by one DC bin in total.
            let levels = [0, 1, 2].map(|c| component_level(ink, c));
            samples.filter(|&&p| self.planes.iter().enumerate().all(|(c, plane)| {
                (component_level(p, c) - levels[c]).abs() <= plane.level_step()
            })).nth(n / 2)?;
            colors.push(ink);
        }
        // Even a mixed block must lie in the range of its endpoints.
        for (k, plane) in self.planes.iter().enumerate() {
            let range = self.palette_range(k, &colors);
            if plane.dc.iter().any(|&v| !range.contains(&(f64::from(v) * plane.level_step()))) {
                return None;
            }
        }
        Some(colors)
    }

    /// Mixing fixed paints cannot extend their range in any component.
    /// Even a solid patch can be ringing repeated along a straight edge.
    /// Test whether the stored blocks allow all samples to stay in range.
    pub(crate) fn covers_levels(
        &self, width: usize, pixels: &[u8], palette: &[[u8; 4]], shading: Option<&shading::Evidence>,
    ) -> bool {
        if palette.is_empty() { return true; }
        let pixels = pixels.as_chunks::<4>().0;
        for (channel, plane) in self.planes.iter().enumerate() {
            let range = self.palette_range(channel, palette);
            // The pixel check compares two rounded levels. The block check
            // already allows the observed coefficient its own half step.
            let half = plane.level_step() / 2.;
            let inks = range.start() + half..=range.end() - half;
            // The patch spans two samples of this component on each axis,
            // so a single ringing sample of a subsampled plane cannot veto.
            let (patch_w, patch_h) = (plane.width / 4, plane.height / 4);
            let height = pixels.len() / width;
            let columns = width.div_ceil(plane.width);
            let mut checked = None;
            for y in patch_h - 1..height {
                for x in patch_w - 1..width {
                    let color = pixels[y * width + x];
                    if range.contains(&component_level(color, channel)) {
                        continue;
                    }
                    let solid = (y + 1 - patch_h..=y).all(|py| {
                        pixels[py * width + x + 1 - patch_w..=py * width + x].iter().all(|&p| p == color)
                    });
                    if !solid { continue; }
                    let Some(shading) = shading else { return false };
                    let checked = checked.get_or_insert_with(|| vec![false; plane.dc.len()]);
                    // The patch can straddle blocks. Each successful test
                    // covers every other patch in the same block.
                    for row in (y + 1 - patch_h) / plane.height..=y / plane.height {
                        for col in (x + 1 - patch_w) / plane.width..=x / plane.width {
                            let block = row * columns + col;
                            if !checked[block] {
                                if !shading.allows_range(channel, block, &inks) { return false; }
                                checked[block] = true;
                            }
                        }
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
        cancel: &std::sync::atomic::AtomicBool,
    ) -> bool {
        let cancelled = || cancel.load(std::sync::atomic::Ordering::Relaxed);
        if !self.strokes.iter().all(|rule| !cancelled() && rule.survives(width, height, &paint)) {
            return false;
        }
        let pixels = decoded.as_chunks::<4>().0;
        for (channel, plane) in self.planes.iter().enumerate() {
            let columns = width.div_ceil(plane.width);
            let area = (plane.width * plane.height) as f64;
            let step = plane.level_step();
            // Horizontal extrema depend only on the source row. Keep one block
            // row plus its two halos so adjacent blocks share every projection.
            let rows = plane.height + 2 * REACH;
            let mut horizontal = vec![vec![(0., 0.); width]; rows];
            let mut levels = vec![0.; width];
            let mut next = 0;
            for (block, &dc) in plane.dc.iter().enumerate() {
                if cancelled() { return false; }
                let left = block % columns * plane.width;
                let top = block / columns * plane.height;
                while next < (top + plane.height + REACH).min(height) {
                    if cancelled() { return false; }
                    for (x, level) in levels.iter_mut().enumerate() {
                        *level = component_level(paint(next * width + x), channel);
                    }
                    for (x, range) in horizontal[next % rows].iter_mut().enumerate() {
                        *range = extrema(levels[x.saturating_sub(REACH)..(x + REACH + 1).min(width)]
                            .iter().copied());
                    }
                    next += 1;
                }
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
                        raw += component_level(pixels[i], channel);
                        decoded_detail |= pixels[i] != pixels[first];
                        let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
                        for ny in y.saturating_sub(REACH)..=(y + REACH).min(height - 1) {
                            let (min, max) = horizontal[ny % rows][x];
                            lo = lo.min(min);
                            hi = hi.max(max);
                        }
                        detail |= lo != hi;
                        low += lo;
                        high += hi;
                    }
                }
                // Chroma can vary at constant luma and neutral DC. A coded AC
                // signal needs an edge in that component's own footprint.
                if plane.detail[block] && decoded_detail && !detail {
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
    use std::sync::atomic::AtomicBool;

    #[test]
    fn component_windows_share_projections_across_partial_blocks_and_stop_on_cancel() {
        let (width, height) = (19, 27);
        let evidence = FlatEvidence {
            planes: vec![BlockMeans {
                width: 8, height: 8, step: 16, dc: vec![0; 12], detail: vec![false; 12],
            }],
            strokes: vec![],
        };
        let decoded = vec![128; width * height * 4];
        let calls = std::cell::Cell::new(0);
        let cancel = AtomicBool::new(false);
        let paint = |_| { calls.set(calls.get() + 1); [128; 4] };
        assert!(evidence.explains(width, height, &decoded, paint, &cancel));
        assert_eq!(calls.get(), width * height);
        calls.set(0);
        assert!(!evidence.explains(width, height, &decoded, |i| {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            paint(i)
        }, &cancel));
        assert_eq!(calls.get(), width);
    }

    #[test]
    fn minority_chroma_can_disprove_a_luma_plateau() {
        let y = BlockMeans { detail: vec![false; 7], width: 8, height: 8, step: 16, dc: vec![-32,-32,-32,-32,-32,32,32] };
        let cb = BlockMeans { detail: vec![false; 4], width: 16, height: 8, step: 16, dc: vec![0,1,5,9] };
        let cr = BlockMeans { dc: vec![0;4], ..cb.clone() };
        let mut jpeg = FlatEvidence {
            planes: vec![y, cb, cr], strokes: vec![],
        };
        let dark = [64,64,64,255];
        let light = [224,186,192,255];
        let mut raw = vec![light;56*8];
        for row in raw.chunks_mut(56) { row[..40].fill(dark); }
        // The first two chroma bins touch. The third block straddles the two inks.
        assert_eq!(jpeg.plateau_palette(56, raw.as_flattened()), Some(vec![dark,light]));
        jpeg.planes[1].dc[1] = 2;
        for row in raw.chunks_mut(56) { row[16..32].fill([72,62,64,255]); }
        assert!(jpeg.plateau_palette(56, raw.as_flattened()).is_none());
    }

    #[test]
    fn plateau_inks_must_cover_mixed_blocks_and_resolve_chroma() {
        let y = BlockMeans { detail: vec![false, true, false], width: 8, height: 8, step: 16, dc: vec![-32, 0, 32] };
        let uv = BlockMeans { dc: vec![0;3], detail: vec![false; 3], ..y.clone() };
        let mut jpeg = FlatEvidence {
            planes: vec![y, uv.clone(), uv], strokes: vec![],
        };
        let dark = [64,64,64,255];
        let light = [192,192,192,255];
        let mut raw = vec![light;24*8];
        for row in raw.chunks_mut(24) {
            row[..8].fill(dark);
        }
        assert_eq!(jpeg.plateau_palette(24, raw.as_flattened()), Some(vec![dark,light]));
        jpeg.planes[0].dc[1] = -64;
        assert!(jpeg.plateau_palette(24, raw.as_flattened()).is_none());
        jpeg.planes[0].dc[1] = 0;
        // An equally frequent color of the same luma contradicts the mode.
        for row in raw.chunks_mut(24) {
            row[..4].fill([120,53,64,255]);
        }
        assert!(jpeg.plateau_palette(24, raw.as_flattened()).is_none());
    }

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
                assert!(stroke(&step, &q, 0).is_none());
            }
            let mut pulse = [0; 64];
            pulse[stride * 2] = 1; // Rounding intervals still touch.
            assert!(stroke(&pulse, &q, 0).is_none());
            pulse[stride * 2] = 2;
            let rule = stroke(&pulse, &q, 0).unwrap();
            assert!(!rule.survives(8, 8, &|i| if i / stride % 8 < 4 { [0; 4] } else { [255; 4] }));
            assert!(rule.survives(8, 8, &|i| if i / stride % 8 == 3 { [0; 4] } else { [255; 4] }));
            // Equal total variation in the opposite polarity is a different stroke.
            assert!(!rule.survives(8, 8, &|i| if i / stride % 8 == 3 { [255; 4] } else { [0; 4] }));
        }
    }

    #[test]
    fn subsampled_chroma_needs_one_luma_relation_across_all_blocks() {
        let y = BlockMeans {
            detail: vec![false; 12], width: 8, height: 8, step: 16,
            dc: vec![-30, -10, -20, 20, 10, 30, -30, -10, -20, 20, 10, 30],
        };
        let c = BlockMeans { detail: vec![false; 3], width: 16, height: 16, step: 16, dc: vec![10, 0, -10] };
        let mut evidence = FlatEvidence {
            planes: vec![y, c.clone(), c], strokes: vec![],
        };
        let luma: Vec<_> = (0..48 * 16).map(|p| {
            let block = p / 48 / 8 * 6 + p % 48 / 8;
            (128 + 2 * evidence.planes[0].dc[block]) as u8
        }).collect();
        assert!(evidence.chroma_follows_luma(48, &luma));
        evidence.planes[1].dc[1] = 4;
        assert!(!evidence.chroma_follows_luma(48, &luma));
    }

    #[test]
    fn chroma_checks_use_the_final_sample_in_a_partial_block() {
        let y = BlockMeans { detail: vec![false; 5], width: 8, height: 8, step: 16, dc: vec![-32, -32, 0, 0, 8] };
        let c = BlockMeans { detail: vec![false; 3], width: 16, height: 8, step: 16, dc: vec![-16, 0, 12] };
        let evidence = FlatEvidence {
            planes: vec![y, c.clone(), c], strokes: vec![],
        };
        let mut row = vec![64; 16];
        row.extend([128; 16]);
        // The last real block has mean 144. Its last sample is 208,
        // so the last replicated chroma footprint has mean 176.
        row.extend([134, 135, 135, 135, 135, 135, 135, 208]);
        assert!(evidence.chroma_follows_luma(40, &row.repeat(8)));
        row[32..].fill(144);
        assert!(!evidence.chroma_follows_luma(40, &row.repeat(8)));
    }

    #[test]
    fn small_light_patch_cannot_be_painted_with_dark_and_beige_inks() {
        let evidence = FlatEvidence {
            planes: vec![BlockMeans { detail: vec![true], width: 8, height: 8, step: 40, dc: vec![0] }],
            strokes: vec![],
        };
        let mut pixels = [[30, 30, 30, 255]; 64];
        let palette = [[30, 30, 30, 255], [200, 226, 243, 255]];
        pixels[9] = [255; 4];
        assert!(evidence.covers_levels(8, pixels.as_flattened(), &palette, None));
        for i in [10, 17, 18] { pixels[i] = [255; 4]; }
        assert!(!evidence.covers_levels(8, pixels.as_flattened(), &palette, None));
        assert!(evidence.covers_levels(8, pixels.as_flattened(), &[palette[0], [255; 4]], None));
    }

    #[test]
    fn solid_color_outside_the_chroma_range_vetoes_a_gray_palette() {
        let plane = BlockMeans { detail: vec![false], width: 8, height: 8, step: 40, dc: vec![0] };
        let evidence = FlatEvidence {
            planes: vec![plane.clone(), plane.clone(), plane],
            strokes: vec![],
        };
        let palette = [[0, 0, 0, 255], [255; 4]];
        let blue = [[255, 0, 0, 255]; 64];
        assert!(!evidence.covers_levels(8, blue.as_flattened(), &palette, None));
    }

    #[test]
    fn one_ringing_sample_of_subsampled_chroma_cannot_veto() {
        // 4:2:0: each chroma sample covers 2x2 pixels, so its patch is 4x4.
        let luma = BlockMeans { detail: vec![false; 4], width: 8, height: 8, step: 40, dc: vec![0; 4] };
        let chroma = BlockMeans { detail: vec![false], width: 16, height: 16, step: 40, dc: vec![0] };
        let evidence = FlatEvidence {
            planes: vec![luma, chroma.clone(), chroma],
            strokes: vec![],
        };
        // Grays whose luma range holds the blue below; only chroma is out.
        let gray = [128, 128, 128, 255];
        let palette = [[100, 100, 100, 255], [200, 200, 200, 255]];
        let mut pixels = [gray; 256];
        // One overshooting chroma sample: a solid 2x2 patch of blue.
        for i in [34, 35, 50, 51] { pixels[i] = [255, 96, 96, 255]; }
        assert!(evidence.covers_levels(16, pixels.as_flattened(), &palette, None));
        // Two samples on each axis are real color the palette cannot reach.
        for y in 2..6 { for x in 2..6 { pixels[y * 16 + x] = [255, 96, 96, 255]; } }
        assert!(!evidence.covers_levels(16, pixels.as_flattened(), &palette, None));
    }

    #[test]
    fn subpixel_motion_on_both_axes_reaches_a_diagonal_neighbor() {
        let evidence = FlatEvidence {
            planes: vec![BlockMeans { detail: vec![true, false, false, false], width: 8, height: 8, step: 16, dc: vec![0, 0, 0, -64] }],
            strokes: vec![],
        };
        let mut pixels = [[128; 4]; 16 * 16];
        for row in 8..16 { pixels[row * 16 + 8..row * 16 + 16].fill([0; 4]); }
        let mut decoded = pixels;
        decoded[7 * 16 + 7] = [96; 4]; // Quarter coverage from the opposite corner.
        assert!(evidence.explains(16, 16, decoded.as_flattened(), |i| pixels[i], &AtomicBool::new(false)));
    }

    #[test]
    fn only_a_nearby_edge_can_explain_detail_in_a_flat_block() {
        let mut evidence = FlatEvidence {
            planes: vec![BlockMeans { detail: vec![true, false], width: 8, height: 8, step: 16, dc: vec![4, -64] }],
            strokes: vec![],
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
        assert!(evidence.explains(16, 8, decoded.as_flattened(), |i| segmented[i], &AtomicBool::new(false)));
        segmented.fill([144; 4]);
        // Even a matching DC cannot hide missing detail.
        evidence.planes[0].dc = vec![8, 8];
        assert!(!evidence.explains(16, 8, decoded.as_flattened(), |i| segmented[i], &AtomicBool::new(false)));
        // A missing flat accent can fail on its mean alone.
        evidence.planes[0].detail[0] = false;
        evidence.planes[0].dc[1] = -64;
        assert!(!evidence.explains(16, 8, decoded.as_flattened(), |i| segmented[i], &AtomicBool::new(false)));
    }
}
