//! JPEG observations for automatic region selection.
use std::f64::consts::TAU;
type Complex = [f64; 2];

pub(crate) enum PartitionProposal {
    Plateaus { pixels: Vec<u8>, block_span: usize },
    Shading(BlockNoise),
}

pub(crate) struct BlockNoise {
    /// Rounding variance of a block mean, the same for every block.
    pub(crate) mean_variance: f64,
    /// Pixel noise estimated after restoring the shading.
    pub(crate) variance: f64,
    columns: usize,
    blocks: Vec<Block>,
}

struct Block {
    variance: f64,
    precision: f64,
}

impl BlockNoise {
    /// Even a smooth slope can have a large rounding error with little
    /// visible correction. Use its predicted variance unless the correction
    /// shows more variation, as at sharp edges. Remove the mean first to
    /// count the DC term only once.
    pub(crate) fn measure(
        original: &crate::image_resize::OwnedImage, recovered: &[u8],
        mean_variance: f64, slope_variance: f64, alternating: impl Fn(usize, usize) -> bool,
    ) -> Self {
        let (width, height) = (original.width, original.height);
        let columns = width.div_ceil(8);
        let mut blocks = Vec::with_capacity(columns * height.div_ceil(8));
        let noise = |bgra| crate::region_tree::noise_variance(crate::region_data::Raster { width, height, bgra });
        let variance = noise(recovered);
        let mut decoded_variance = None;
        for top in (0..height).step_by(8) {
            for left in (0..width).step_by(8) {
                // In fine print both the Haar detail and corrections along
                // the edge of the patch include genuine alternating ink.
                if alternating(left, top) {
                    let local = crate::region_tree::BYTE_VARIANCE;
                    blocks.push(Block { variance: local, precision: variance / local });
                    continue;
                }
                let mut sum = [0.; 3];
                let mut squares = 0.;
                let mut count = 0.;
                for y in top..height.min(top + 8) {
                    for x in left..width.min(left + 8) {
                        let at = 4 * (y * width + x);
                        for c in 0..3 {
                            let d = f64::from(recovered[at + c]) - f64::from(original.bgra[at + c]);
                            sum[c] += d;
                            squares += d * d;
                        }
                        count += 1.;
                    }
                }
                let local = if squares > 0. {
                    let means = sum.iter().map(|v| v * v).sum::<f64>() / count;
                    let ac = (squares - means) / (3. * count);
                    variance + (mean_variance + ac.max(slope_variance))
                } else {
                    // Restoring the surrounding paper must not make untouched
                    // strokes look more precise than they were in the JPEG.
                    *decoded_variance.get_or_insert_with(|| noise(&original.bgra))
                };
                // At a sharp edge the correction measures much of the error
                // *removed* by recovery. Using all of it as residual noise
                // erases thin strokes. Interpolate on the variance scale
                // between a clean slope and the observed correction.
                let floor = variance + mean_variance;
                let residual = if local > floor + slope_variance {
                    floor + (slope_variance * (local - floor)).sqrt()
                } else {
                    local
                };
                blocks.push(Block { variance: local, precision: variance / residual });
            }
        }
        Self { mean_variance, columns, variance, blocks }
    }

    #[cfg(test)]
    pub(crate) fn uniform(width: usize, height: usize, mean_variance: f64, variance: f64, precision: f64) -> Self {
        let columns = width.div_ceil(8);
        let blocks = (0..columns * height.div_ceil(8)).map(|_| Block { variance, precision }).collect();
        Self { mean_variance, variance, columns, blocks }
    }

    pub(crate) fn relative_precision(&self, x: usize, y: usize) -> f64 {
        self.blocks[y / 8 * self.columns + x / 8].precision
    }

    pub(crate) fn local_variance(&self, x: usize, y: usize) -> f64 {
        self.blocks[y / 8 * self.columns + x / 8].variance
    }
}

fn transform(
    input: &[Complex],
    w: usize,
    h: usize,
    inverse: bool,
    planner: &mut rustfft::FftPlanner<f64>,
) -> Vec<Complex> {
    use rustfft::{num_complex::Complex as C, FftDirection};
    let direction = if inverse {
        FftDirection::Inverse
    } else {
        FftDirection::Forward
    };
    let horizontal = planner.plan_fft(w, direction);
    let vertical = planner.plan_fft(h, direction);
    let mut buffer: Vec<_> = input.iter().map(|z| C::new(z[0], z[1])).collect();
    let mut scratch = vec![C::new(0.0, 0.0); horizontal.get_inplace_scratch_len().max(vertical.get_inplace_scratch_len())];
    horizontal.process_with_scratch(&mut buffer, &mut scratch);
    let mut column = vec![C::new(0.0, 0.0); h];
    for x in 0..w {
        for y in 0..h {
            column[y] = buffer[y * w + x];
        }
        vertical.process_with_scratch(&mut column, &mut scratch);
        for y in 0..h {
            buffer[y * w + x] = column[y];
        }
    }
    let scale = if inverse { 1.0 / (w * h) as f64 } else { 1.0 };
    buffer
        .iter()
        .map(|z| [z.re * scale, z.im * scale])
        .collect()
}
/// L0 gradient smoothing (Xu et al. 2011) solved in the Fourier domain.
///
/// Each half-quadratic step solves a screened Poisson problem per channel whose
/// Fourier operator is a real, even scalar per frequency. Such an operator keeps
/// real signals real, so two channels share one complex transform: blue and green
/// ride as the real and imaginary parts, red rides alone. Two transforms per step
/// instead of three, and with two workers both run at once.
fn smooth(input: &[[u8; 3]], w: usize, h: usize) -> Vec<[u8; 3]> {
    const PAIRS: [(usize, Option<usize>); 2] = [(0, Some(1)), (2, None)];
    let mut planners: Vec<_> = PAIRS.iter().map(|_| rustfft::FftPlanner::new()).collect();
    let mut current: Vec<[f64; 3]> = input.iter().map(|p| p.map(|v| v as f64 / 255.0)).collect();
    let pack = |values: &[[f64; 3]], (re, im): (usize, Option<usize>)| -> Vec<Complex> {
        values.iter().map(|p| [p[re], im.map_or(0.0, |c| p[c])]).collect()
    };
    let original: Vec<_> = PAIRS
        .iter()
        .zip(&mut planners)
        .map(|(&pair, planner)| transform(&pack(&current, pair), w, h, false, planner))
        .collect();
    // The Fourier Laplacian depends only on image dimensions. Retain the
    // original operation order so caching cannot change partition rounding.
    let laplacian: Vec<f64> = (0..h).flat_map(|y| {
        (0..w).map(move |x| {
            4.0 - 2.0 * libm::cos(TAU * y as f64 / h as f64)
                - 2.0 * libm::cos(TAU * x as f64 / w as f64)
        })
    }).collect();
    let mut beta = 0.04;
    while beta < 100000.0 {
        let mut dx = vec![[0.0; 3]; w * h];
        let mut dy = dx.clone();
        for y in 0..h {
            for x in 0..w {
                let i = y * w + x;
                for c in 0..3 {
                    dx[i][c] = current[y * w + (x + 1) % w][c] - current[i][c];
                    dy[i][c] = current[((y + 1) % h) * w + x][c] - current[i][c];
                }
                if (0..3)
                    .map(|c| dx[i][c] * dx[i][c] + dy[i][c] * dy[i][c])
                    .sum::<f64>()
                    < 0.02 / beta
                {
                    dx[i] = [0.0; 3];
                    dy[i] = [0.0; 3];
                }
            }
        }
        // Each pair keeps its own planner and operation order. Only scheduling
        // differs across native threads; collection preserves the pair order.
        let adjoint_at = |c: usize, x: usize, y: usize| {
            let i = y * w + x;
            dx[y * w + (x + w - 1) % w][c] - dx[i][c] + dy[((y + h - 1) % h) * w + x][c] - dy[i][c]
        };
        let update = |(k, planner): (usize, &mut rustfft::FftPlanner<f64>)| {
            let (re, im) = PAIRS[k];
            let mut adjoint = vec![[0.0; 2]; w * h];
            for y in 0..h {
                for x in 0..w {
                    adjoint[y * w + x] = [adjoint_at(re, x, y), im.map_or(0.0, |c| adjoint_at(c, x, y))];
                }
            }
            let mut frequency = transform(&adjoint, w, h, false, planner);
            for (i, z) in frequency.iter_mut().enumerate() {
                let scale = 1.0 + beta * laplacian[i];
                for part in 0..2 {
                    z[part] = (original[k][i][part] + beta * z[part]) / scale;
                }
            }
            transform(&frequency, w, h, true, planner)
        };
        #[cfg(not(target_arch = "wasm32"))]
        let pairs: Vec<_> = {
            use rayon::prelude::*;
            planners.par_iter_mut().enumerate().map(update).collect()
        };
        #[cfg(target_arch = "wasm32")]
        let pairs: Vec<_> = planners.iter_mut().enumerate().map(update).collect();
        for ((re, im), spatial) in PAIRS.into_iter().zip(pairs) {
            for (pixel, z) in current.iter_mut().zip(spatial) {
                pixel[re] = z[0];
                if let Some(c) = im { pixel[c] = z[1]; }
            }
        }
        beta *= 2.0;
    }
    current
        .iter()
        .map(|p| p.map(|v| (v.clamp(0.0, 1.0) * 255.0).round_ties_even() as u8))
        .collect()
}

/// Input dimensions and BGRA storage are validated by the image boundary.
/// Alpha remains unchanged; only the partition proposal uses these colors.
pub(crate) fn partition_pixels(width: usize, height: usize, bgra: &[u8]) -> Vec<u8> {
    let colors: Vec<[u8; 3]> = bgra.chunks_exact(4).map(|p| [p[0], p[1], p[2]]).collect();
    let restored = smooth(&colors, width, height);
    let mut output = bgra.to_vec();
    for (pixel, color) in output.chunks_exact_mut(4).zip(restored) {
        pixel[..3].copy_from_slice(&color);
    }
    output
}

struct BlockComponent {
    blocks: Vec<(usize, usize)>,
    bounds: [usize; 4],
}

fn flat_block_components(width: usize, height: usize, bgra: &[u8], span: usize) -> Vec<BlockComponent> {
    if width < span || height < span { return Vec::new(); }
    let columns = width.div_ceil(span);
    let rows = height.div_ceil(span);
    let mut selected = vec![false; columns * rows];
    for by in 0..height / span {
        for bx in 0..width / span {
            let mut sums = [0u128; 3];
            let mut squares = [0u128; 3];
            for y in by * span..(by + 1) * span {
                for x in bx * span..(bx + 1) * span {
                    for c in 0..3 {
                        let v = u128::from(bgra[4 * (y * width + x) + c]);
                        sums[c] += v;
                        squares[c] += v * v;
                    }
                }
            }
            let count = (span * span) as u128;
            if (0..3).all(|c| 12 * (count * squares[c] - sums[c] * sums[c]) <= count * count) {
                // The codec-scale margin includes damaged edges around a flat
                // interior. It is fixed to the existing JPEG block span.
                for y in by.saturating_sub(1)..=(by + 1).min(rows - 1) {
                    for x in bx.saturating_sub(1)..=(bx + 1).min(columns - 1) {
                        selected[y * columns + x] = true;
                    }
                }
            }
        }
    }
    let mut components = Vec::new();
    for start in 0..selected.len() {
        if !selected[start] { continue; }
        selected[start] = false;
        let mut pending = vec![start];
        let mut component = BlockComponent { blocks: Vec::new(), bounds: [columns, rows, 0, 0] };
        while let Some(block) = pending.pop() {
            let (x, y) = (block % columns, block / columns);
            component.blocks.push((x, y));
            component.bounds[0] = component.bounds[0].min(x);
            component.bounds[1] = component.bounds[1].min(y);
            component.bounds[2] = component.bounds[2].max(x + 1);
            component.bounds[3] = component.bounds[3].max(y + 1);
            for ny in y.saturating_sub(1)..=(y + 1).min(rows - 1) {
                for nx in x.saturating_sub(1)..=(x + 1).min(columns - 1) {
                    let neighbor = ny * columns + nx;
                    if selected[neighbor] {
                        selected[neighbor] = false;
                        pending.push(neighbor);
                    }
                }
            }
        }
        components.push(component);
    }
    components
}

/// Restrict the proposal solve to source-supported flat components. This changes
/// the proposal at crop boundaries, so the existing region acceptance gate still
/// decides whether its labels can replace the original partition.
pub(crate) fn local_partition_pixels(width: usize, height: usize, bgra: &[u8], span: usize) -> Option<Vec<u8>> {
    let components = flat_block_components(width, height, bgra, span);
    if components.is_empty() { return None; }
    let mut output = bgra.to_vec();
    for component in components {
        let [left, top, right, bottom] = component.bounds;
        let x0 = (left * span).saturating_sub(span);
        let y0 = (top * span).saturating_sub(span);
        let x1 = ((right + 1) * span).min(width);
        let y1 = ((bottom + 1) * span).min(height);
        let crop_width = x1 - x0;
        let mut crop = Vec::with_capacity(crop_width * (y1 - y0) * 4);
        for y in y0..y1 {
            crop.extend_from_slice(&bgra[4 * (y * width + x0)..4 * (y * width + x1)]);
        }
        let restored = partition_pixels(crop_width, y1 - y0, &crop);
        // Components own disjoint selected blocks. Halo pixels supply context
        // only, so overlapping bounding boxes never overwrite another component.
        for (bx, by) in component.blocks {
            let left = bx * span;
            let right = ((bx + 1) * span).min(width);
            for y in by * span..((by + 1) * span).min(height) {
                let from = 4 * ((y - y0) * crop_width + left - x0);
                output[4 * (y * width + left)..4 * (y * width + right)]
                    .copy_from_slice(&restored[from..from + 4 * (right - left)]);
            }
        }
    }
    Some(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn source_blocks_control_component_support() {
        let span = 8;
        let (width, height) = (72, 24);
        let mut pixels: Vec<u8> = (0..width * height).flat_map(|i| [if i % width % 2 == 0 { 0 } else { 255 }, 80, 90, 255]).collect();
        assert!(flat_block_components(width, height, &pixels, span).is_empty());
        assert!(local_partition_pixels(width, height, &pixels, span).is_none());
        for bx in [1, 7] {
            for y in 8..16 { for x in bx * span..(bx + 1) * span { pixels[4 * (y * width + x)] = 127; } }
        }
        let components = flat_block_components(width, height, &pixels, span);
        assert_eq!(components.len(), 2);
        assert!(components.iter().all(|c| c.blocks.len() == 9));
        assert_eq!(components[0].bounds, [0, 0, 3, 3]);
        assert_eq!(components[1].bounds, [6, 0, 9, 3]);
        // One outlier is accepted only when the exact variance remains <=1/12.
        pixels[4 * (8 * width + 8)] = 128;
        assert_eq!(flat_block_components(width, height, &pixels, span).len(), 2);
        pixels[4 * (8 * width + 8)] = 255;
        assert_eq!(flat_block_components(width, height, &pixels, span).len(), 1);
    }

    #[test]
    fn whole_image_component_matches_accepted_proposal() {
        let (width, height) = (16, 16);
        let pixels: Vec<u8> = (0..width * height).flat_map(|i| {
            let color = if i % width < 8 && i / width < 8 { 127 } else { (i * 17 % 256) as u8 };
            [color, 93, 52, (i * 29 % 256) as u8]
        }).collect();
        assert_eq!(local_partition_pixels(width, height, &pixels, 8), Some(partition_pixels(width, height, &pixels)));
    }

    #[test]
    fn constant_color_and_alpha_are_preserved() {
        for (width, height) in [(7, 5), (8, 8), (13, 3)] {
            let pixels: Vec<u8> = (0..width * height)
                .flat_map(|i| [127, 93, 52, (i * 17 % 256) as u8])
                .collect();
            assert_eq!(partition_pixels(width, height, &pixels), pixels);
        }
    }

    #[test]
    fn matches_verified_scalar_reference() {
        {
            let (width, height) = (7usize, 5usize);
            let input: Vec<_> = (0..width * height)
                .map(|i| {
                    [
                        (i * 17 % 256) as u8,
                        (i * 31 % 256) as u8,
                        (i * 7 % 256) as u8,
                    ]
                })
                .collect();
            assert_eq!(
                smooth(&input, width, height),
                vec![
                    [0, 0, 0],
                    [17, 31, 7],
                    [34, 62, 14],
                    [52, 93, 21],
                    [69, 124, 28],
                    [86, 155, 35],
                    [102, 186, 42],
                    [120, 217, 50],
                    [136, 248, 56],
                    [153, 23, 63],
                    [169, 54, 70],
                    [186, 85, 77],
                    [203, 116, 84],
                    [221, 147, 91],
                    [236, 178, 97],
                    [255, 209, 105],
                    [16, 240, 112],
                    [33, 15, 119],
                    [51, 46, 127],
                    [68, 77, 133],
                    [84, 108, 140],
                    [103, 139, 148],
                    [118, 170, 154],
                    [135, 201, 161],
                    [152, 232, 168],
                    [168, 7, 175],
                    [185, 38, 182],
                    [203, 69, 189],
                    [219, 100, 196],
                    [237, 131, 203],
                    [254, 162, 210],
                    [15, 193, 217],
                    [32, 224, 224],
                    [49, 255, 231],
                    [66, 30, 238]
                ]
            );
        }
        {
            let (width, height) = (8usize, 8usize);
            let input: Vec<_> = (0..width * height)
                .map(|i| {
                    [
                        (i * 17 % 256) as u8,
                        (i * 31 % 256) as u8,
                        (i * 7 % 256) as u8,
                    ]
                })
                .collect();
            assert_eq!(
                smooth(&input, width, height),
                vec![
                    [0, 0, 0],
                    [17, 31, 7],
                    [34, 62, 14],
                    [51, 93, 21],
                    [68, 124, 28],
                    [85, 155, 35],
                    [102, 186, 42],
                    [119, 217, 49],
                    [136, 248, 56],
                    [152, 23, 63],
                    [169, 54, 70],
                    [186, 85, 77],
                    [203, 116, 84],
                    [220, 147, 91],
                    [237, 178, 98],
                    [255, 209, 105],
                    [16, 240, 112],
                    [34, 15, 119],
                    [51, 46, 126],
                    [68, 77, 133],
                    [85, 108, 140],
                    [102, 139, 147],
                    [119, 170, 154],
                    [135, 201, 161],
                    [152, 232, 168],
                    [169, 7, 175],
                    [185, 38, 183],
                    [202, 69, 189],
                    [219, 100, 197],
                    [237, 131, 203],
                    [254, 162, 210],
                    [15, 193, 217],
                    [32, 224, 224],
                    [49, 255, 231],
                    [67, 30, 237],
                    [84, 61, 245],
                    [101, 92, 251],
                    [117, 123, 3],
                    [133, 154, 11],
                    [151, 185, 17],
                    [167, 216, 25],
                    [185, 247, 31],
                    [201, 22, 39],
                    [218, 53, 45],
                    [235, 84, 53],
                    [253, 115, 59],
                    [16, 146, 65],
                    [31, 177, 73],
                    [49, 208, 80],
                    [64, 239, 87],
                    [83, 14, 94],
                    [100, 45, 101],
                    [117, 76, 107],
                    [132, 107, 116],
                    [149, 138, 123],
                    [167, 169, 129],
                    [184, 200, 136],
                    [201, 231, 143],
                    [218, 6, 150],
                    [235, 37, 157],
                    [251, 68, 164],
                    [14, 99, 171],
                    [31, 130, 177],
                    [47, 161, 185]
                ]
            );
        }
        {
            let (width, height) = (13usize, 3usize);
            let input: Vec<_> = (0..width * height)
                .map(|i| {
                    [
                        (i * 17 % 256) as u8,
                        (i * 31 % 256) as u8,
                        (i * 7 % 256) as u8,
                    ]
                })
                .collect();
            assert_eq!(
                smooth(&input, width, height),
                vec![
                    [0, 0, 0],
                    [17, 31, 7],
                    [34, 62, 14],
                    [51, 93, 21],
                    [68, 124, 28],
                    [85, 155, 35],
                    [102, 186, 42],
                    [119, 217, 49],
                    [136, 248, 56],
                    [153, 23, 63],
                    [170, 54, 70],
                    [186, 85, 76],
                    [204, 116, 84],
                    [221, 147, 91],
                    [238, 178, 98],
                    [255, 209, 105],
                    [16, 240, 112],
                    [33, 15, 119],
                    [50, 46, 126],
                    [67, 77, 133],
                    [84, 108, 140],
                    [101, 139, 147],
                    [118, 170, 154],
                    [135, 201, 161],
                    [152, 232, 168],
                    [169, 7, 175],
                    [186, 38, 182],
                    [203, 69, 189],
                    [220, 100, 196],
                    [237, 131, 203],
                    [254, 162, 210],
                    [15, 193, 217],
                    [32, 224, 224],
                    [49, 255, 231],
                    [66, 30, 238],
                    [83, 61, 245],
                    [100, 92, 252],
                    [118, 123, 4],
                    [134, 154, 10]
                ]
            );
        }
    }
}
