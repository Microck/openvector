//! Recover the smooth shading and clean edges that JPEG rounding hid.
//!
//! A JPEG stores each 8x8 DCT coefficient as an integer multiple of its
//! quantizer, so the file fixes an interval for the coefficient, not a value.
//! The decoder shows the middle of every interval. That turns a soft shadow
//! into square tiles and leaves ripples beside an edge. Here every pixel may
//! move, but only as far as the intervals allow, toward the picture with the
//! least second-order total generalized variation (Bredies, Kunisch and Pock
//! 2010; Bredies and Holler 2012 for JPEG). A linear incline costs nothing in
//! that measure and a sharp edge costs its height once, so inclines join
//! across blocks and edges stay sharp. Color has coarser steps and often fewer
//! samples, so it also takes its shape from the luma beside it.
use crate::jpeg_coefficients::{JpegCoefficients, JpegComponent};
use std::sync::atomic::{AtomicBool, Ordering};

/// Unit blocks whose colors may move, with their stored coefficients.
/// A unit is one MCU: the smallest area with whole blocks in every plane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Evidence {
    unit: [usize; 2],
    columns: usize,
    rows: usize,
    planes: Vec<Plane>,
    alternating: Vec<bool>,
    /// Sorted by position.
    active: Vec<Unit>,
    /// Nonzero coefficients per block, in the order `Evidence::blocks` lists them.
    lengths: Vec<u8>,
    terms: Vec<(u8, i16)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Plane {
    blocks_per_unit: [usize; 2],
    pixels_per_sample: [usize; 2],
    columns: usize,
    rows: usize,
    table: [i32; 64],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Unit {
    position: u32,
    first_block: u32,
    first_term: u32,
    busy: bool,
    /// Broad changes dominate and their rounding error can be visible.
    broad: bool,
    /// The unit or one beside it is busy, so an edge may have smeared its color.
    near_busy: bool,
}

// Project both the restored colors and their uncertainty through the same transform.
const BLUE_CB: f64 = 1.772;
const GREEN_CB: f64 = 0.344_136;
const GREEN_CR: f64 = 0.714_136;
const RED_CR: f64 = 1.402;

/// Color differences in a JPEG. Brightness has full resolution and a
/// color sample can cover a 2 by 2 square. Give the two color components
/// half the weight in distance, a quarter in squared error.
pub(crate) fn channels([r, g, b]: [f64; 3]) -> [f64; 3] {
    let y = 0.299 * r + 0.587 * g + 0.114 * b;
    [y, (b - y) / (2. * BLUE_CB), (r - y) / (2. * RED_CR)]
}

/// Population variance of the colors inside an outline, excluding mixed pixels.
#[derive(Default)]
pub(crate) struct Spread {
    sum: [f64; 3],
    power: f64,
    pub(crate) count: usize,
}

impl Spread {
    pub(crate) fn add(&mut self, rgb: [f64; 3]) {
        self.count += 1;
        for (sum, v) in self.sum.iter_mut().zip(channels(rgb)) {
            *sum += v;
            self.power += v * v;
        }
    }

    pub(crate) fn variance(&self) -> f64 {
        let n = self.count.max(1) as f64;
        self.power / n - self.sum.iter().map(|v| (v / n).powi(2)).sum::<f64>()
    }
}

fn bgr(y: f32, cb: f32, cr: f32) -> [f32; 3] {
    [
        y + BLUE_CB as f32 * cb,
        y - GREEN_CB as f32 * cb - GREEN_CR as f32 * cr,
        y + RED_CR as f32 * cr,
    ]
}

/// Clipping just one channel would move a brightness edge. Put the
/// missing luma in the remaining channels with the least squared change.
/// Each pass either reaches the target or saturates another channel.
fn limit_chroma(y: f32, cb: f32, cr: f32) -> [f32; 2] {
    const LUMA: [f32; 3] = [0.114, 0.587, 0.299];
    let color = bgr(y, cb, cr);
    if color.iter().all(|v| (0. ..=255.).contains(v)) { return [cb, cr]; }
    let y = y.clamp(0., 255.);
    let mut pixel = color.map(|v| v.clamp(0., 255.));
    for _ in 0..3 {
        let error = y - (0..3).map(|i| LUMA[i] * pixel[i]).sum::<f32>();
        if error.abs() < 1e-4 { break; }
        let free = [0, 1, 2].map(|i| if error > 0. { pixel[i] < 255. } else { pixel[i] > 0. });
        let weight = (0..3).filter(|&i| free[i]).map(|i| LUMA[i].powi(2)).sum::<f32>();
        if weight == 0. { break; }
        for i in 0..3 {
            if free[i] { pixel[i] = (pixel[i] + LUMA[i] * error / weight).clamp(0., 255.); }
        }
    }
    [(pixel[0] - y) / BLUE_CB as f32, (pixel[2] - y) / RED_CR as f32]
}

/// How far a unit can be from a visible step and still belong to its slope.
const SLOPE_REACH: u8 = 4;

/// Blocks in the smallest smooth region that counts as a surface, the area of
/// one block with a full ring of neighbours. Photos and block art have quiet
/// blocks too, but these seldom join into an area of this size.
const SURFACE: usize = 9;

/// Magnitude of the first DCT coefficient for a rise of one level per block.
const RAMP: f64 = 2.277_705_147_974_51;

/// The mean, two slopes and three bends occupy the first three DCT diagonals.
const SURFACE_TERMS: [usize; 6] = [0, 1, 8, 2, 9, 16];

fn is_smooth(block: &[i32; 64]) -> bool {
    block.iter().enumerate().all(|(i, &v)| v == 0 || SURFACE_TERMS.contains(&i))
}

/// Compare slopes and bends with finer detail, allowing half a quantization
/// step in each recorded term. Also identify a strong pattern on flat ink.
fn detail_energy(block: &[i32; 64], table: &[i32; 64], broad_uncertainty: f64) -> (f64, bool) {
    let (mut broad, mut fine, mut peak) = (0., 0., 0f64);
    for k in 1..64 {
        if block[k] == 0 { continue; }
        let magnitude = f64::from(block[k]).abs();
        let step = f64::from(table[k]);
        let low = ((magnitude - 0.5) * step).powi(2);
        if SURFACE_TERMS.contains(&k) {
            broad += low;
        } else {
            let high = ((magnitude + 0.5) * step).powi(2);
            fine += high;
            // Compare each lower bound with all the other upper bounds.
            // Adding its own upper bound here cancels it out of the total.
            peak = peak.max(low + high);
        }
    }
    (broad - fine, broad == 0. && peak > fine + broad_uncertainty)
}

/// A step puts most of its power in slopes and bends, but also has fine
/// detail stronger than grain at the rounding limit. Compare the minimum
/// power the stored interval guarantees in each group.
fn clear_step(block: &[i32; 64], table: &[i32; 64]) -> bool {
    let (mut broad, mut weak, mut strong) = (0., 0., 0.);
    for k in 1..64 {
        let magnitude = block[k].unsigned_abs();
        if magnitude == 0 { continue; }
        let low = ((f64::from(magnitude) - 0.5) * f64::from(table[k])).powi(2);
        if SURFACE_TERMS.contains(&k) { broad += low; }
        else if magnitude == 1 { weak += low; }
        else { strong += low; }
    }
    broad > weak + strong && strong > weak
}

/// Net share of local contrast along one direction. Double the angle of
/// each brightness gradient so the two sides of a stroke add and crossing
/// lines cancel. Weight by contrast once, so a dark border cannot drown out
/// a faint grid as easily as it can with squared contrast.
fn edge_coherence(frame: &JpegCoefficients, brightness: &[u8], col: usize, row: usize) -> f64 {
    let y = &frame.components[0];
    // The gradients lie between pixels. Taper their weights to zero one
    // block from the center. Only interior blocks reach this function.
    let window = |block: usize, span: usize, extent: usize| {
        let center = block * span + span / 2 - 1;
        (center + 1 - span..(center + span).min(extent - 1))
            .map(move |i| (i, (span - center.abs_diff(i)) as f64))
    };
    let (mut cosine, mut sine, mut contrast) = (0., 0., 0.);
    for (v, wy) in window(row, 8 * frame.max_v / y.v, frame.height) {
        let top = &brightness[v * frame.width..];
        let bottom = &top[frame.width..];
        for (u, wx) in window(col, 8 * frame.max_h / y.h, frame.width) {
            let a = f64::from(bottom[u + 1]) - f64::from(top[u]);
            let b = f64::from(top[u + 1]) - f64::from(bottom[u]);
            let length = (a * a + b * b).sqrt();
            if length == 0. { continue; }
            let weight = wx * wy / length;
            cosine += weight * (a * a - b * b);
            sine += weight * 2. * a * b;
            contrast += wx * wy * length;
        }
    }
    if contrast == 0. { 0. } else { (cosine * cosine + sine * sine).sqrt() / contrast }
}

/// A blank margin can support the entire perimeter of a photograph.
/// Look one block inside the bounds of the detail.
fn interior_edges(
    frame: &JpegCoefficients, brightness: &[u8], surface: &[bool], alternating: &[bool],
    [left, top, right, bottom]: [usize; 4],
) -> bool {
    let y = &frame.components[0];
    let w = y.blocks_per_line;
    let (mut detail, mut steps) = (0, 0);
    let (mut beside, mut apart) = (Vec::new(), Vec::new());
    for row in top + 1..bottom {
        for col in left + 1..right {
            let i = row * w + col;
            if surface[i] { continue; }
            let block = &y.blocks[row * y.block_stride + col];
            if is_smooth(block) { continue; }
            detail += 1;
            // Alternating marks count against recovery in all three tests.
            if alternating[i] { continue; }
            if surface[i - 1] || surface[i + 1] || surface[i - w] || surface[i + w] {
                beside.push(i);
            } else {
                apart.push(i);
            }
            steps += usize::from(clear_step(block, &y.quantization_table));
        }
    }
    if 2 * beside.len() <= detail || 2 * steps <= detail { return false; }

    // A border can hide a grid, but on a frame the only detail away
    // from a fill may be the corners. Give both views equal weight.
    let alignment = |blocks: &[usize]| blocks.iter()
        .map(|&i| edge_coherence(frame, brightness, i % w, i / w)).sum::<f64>();
    let away = alignment(&apart);
    let overall = (away + alignment(&beside)) / detail as f64;
    let away_count = detail - beside.len();
    let away_mean = if away_count == 0 { overall } else { away / away_count as f64 };
    overall + away_mean > 1.
}

/// Alternating ink loses more contrast under a 3x3 average than independent
/// noise does. With the DCT's mirrored ends, summing three adjacent samples
/// multiplies frequency k by 1 + 2 cos(kπ/8). Compare its squared gain with
/// the mean gain for white noise (equal energy in every nonconstant term).
fn alternating_ink(table: &[i32; 64]) -> impl Fn(&[i32; 64]) -> bool {
    let gain: [f64; 8] = std::array::from_fn(|k| (1. + 2. * libm::cos(k as f64 * std::f64::consts::FRAC_PI_8)).powi(2));
    let white = (gain.iter().sum::<f64>().powi(2) - gain[0].powi(2)) / 63.;
    let weights: [f64; 64] = std::array::from_fn(|k| {
        (gain[k / 8] * gain[k % 8] - white) * f64::from(table[k]).powi(2)
    });
    move |block| block[1..].iter().zip(&weights[1..]).map(|(&v, &w)| w * f64::from(v).powi(2)).sum::<f64>() < 0.
}

/// Print concentrates power at a few frequencies or repeats across blocks.
/// Measure concentration as the squared distance from a flat power spectrum,
/// scaled by the 63 nonconstant terms. For independent white noise these
/// distances add on average. Repeated patterns reinforce each other.
fn printed_detail(y: &JpegComponent, candidates: &[bool]) -> Vec<bool> {
    let width = y.blocks_per_line;
    (0..candidates.len()).map(|i| {
        if !candidates[i] { return false; }
        let (u, v) = (i % width, i / width);
        let mut energy = [0.; 64];
        let mut separate = 0.;
        for row in v.saturating_sub(1)..(v + 2).min(y.blocks_per_column) {
            for column in u.saturating_sub(1)..(u + 2).min(width) {
                if !candidates[row * width + column] { continue; }
                let block = &y.blocks[row * y.block_stride + column];
                let (mut sum, mut squares) = (0., 0.);
                for k in 1..64 {
                    let power = (f64::from(block[k]) * f64::from(y.quantization_table[k])).powi(2);
                    energy[k] += power;
                    sum += power;
                    squares += power * power;
                }
                separate += 63. * squares - sum * sum;
            }
        }
        let total_squared = energy.iter().sum::<f64>().powi(2);
        let concentration = 63. * energy.iter().map(|e| e * e).sum::<f64>() - total_squared;
        // In one block of Gaussian noise, power has variance twice its squared mean.
        if concentration > 2. * total_squared { return true; }

        // Sharpening can boost high frequencies in every block. Remove the
        // linear trend before asking if agreement outweighs separate variation.
        // Nine times the sum of the two frequency indices has mean 64
        // and variance 800 over the 63 nonconstant terms.
        let tilt: f64 = energy.iter().enumerate().map(|(k, power)| {
            let frequency = k / 8 + k % 8;
            power * (9. * frequency as f64 - 64.)
        }).sum();
        concentration - tilt * tilt / 800. > 2. * separate
    }).collect()
}

/// A faint weave can leave only low frequencies in each block. Across
/// blocks a slope usually looks most like its neighbour, whereas a pattern
/// looks more like itself a period away. Count which is closer at both ends
/// of each span, so one sharp edge cannot outweigh a page of faint detail.
fn repeating_texture(planes: &[JpegComponent]) -> bool {
    // Motifs up to one block wide cycle through at most eight alignments.
    // Only try periods that fit at least twice in the measured direction.
    let mut votes = [0i64; 7];
    for plane in planes {
        let (w, h) = (plane.blocks_per_line, plane.blocks_per_column);
        let distance = |i: usize, j: usize| {
            let (a, b) = (&plane.blocks[i], &plane.blocks[j]);
            SURFACE_TERMS.iter().map(|&k| u64::from(a[k].abs_diff(b[k]))).sum::<u64>()
        };
        for y in 0..h {
            for x in 0..w {
                let i = y * plane.block_stride + x;
                for (stride, position, length) in [(1, x, w), (plane.block_stride, y, h)] {
                    let reach = position.min(length / 2);
                    if reach < 2 { continue; }
                    let near = distance(i, i - stride);
                    for (period, vote) in (2..=reach).zip(&mut votes) {
                        let j = i - period * stride;
                        let far = distance(i, j);
                        *vote += near.cmp(&far) as i64 + distance(j, j + stride).cmp(&far) as i64;
                    }
                }
            }
        }
    }
    votes.into_iter().any(|v| v > 0)
}

/// Compare the means of two neighbouring blocks with their stored slopes.
/// Returns the unexplained step in levels when quantization can account for
/// all of it, and None for a step that must be a real edge on the grid.
fn hidden_step(a: &[i32; 64], b: &[i32; 64], table: &[i32; 64], slope: usize) -> Option<f64> {
    let level = f64::from(table[0]) / 8.;
    let rise = f64::from(table[slope]) / RAMP;
    // A positive first coefficient falls along the axis.
    let step = (f64::from(b[0]) - f64::from(a[0])) * level
        + (f64::from(a[slope]) + f64::from(b[slope])) / 2. * rise;
    // Half a bin in both means, and half a bin in both slopes.
    (step.abs() <= level + rise / 2.).then_some(step.abs())
}

/// A smooth ramp can lose all the detail within a block and still change
/// between blocks. Three successive means in the same direction across
/// a 3 by 3 patch are evidence against a flat palette, provided the stored
/// slopes also allow those changes. A single edge cannot give both steps.
pub(super) fn has_ramp(y: &JpegComponent) -> bool {
    let stride = y.block_stride;
    for row in 0..y.blocks_per_column.saturating_sub(2) {
        for col in 0..y.blocks_per_line.saturating_sub(2) {
            let at = row * stride + col;
            for (slope, along, across) in [(1, 1, stride), (8, stride, 1)] {
                let direction = y.blocks[at + along][0].cmp(&y.blocks[at][0]);
                if direction.is_eq() { continue; }
                let rises = |k| {
                    let first: usize = at + k * across;
                    let blocks = [0, 1, 2].map(|n| &y.blocks[first + along * n]);
                    blocks.into_iter().all(is_smooth) && blocks.windows(2).all(|pair| {
                        pair[1][0].cmp(&pair[0][0]) == direction
                            && hidden_step(pair[0], pair[1], &y.quantization_table, slope).is_some()
                    })
                };
                if (0..3).all(rises) { return true; }
            }
        }
    }
    false
}

/// Mark the luma blocks that lie on a surface: smooth blocks whose means and
/// slopes agree with their neighbours' up to rounding.
fn surfaces(y: &JpegComponent) -> Vec<bool> {
    let (width, height) = (y.blocks_per_line, y.blocks_per_column);
    let block = |i: usize| &y.blocks[i / width * y.block_stride + i % width];
    let mut open: Vec<bool> = super::blocks(y).map(is_smooth).collect();
    let mut surface = vec![false; open.len()];
    let mut region = vec![];
    for start in 0..open.len() {
        if !open[start] { continue; }
        open[start] = false;
        region.clear();
        region.push(start);
        let mut next = 0;
        while let Some(&i) = region.get(next) {
            next += 1;
            let mut visit = |inside: bool, j: usize, slope: usize| {
                if inside && open[j] && hidden_step(block(i.min(j)), block(i.max(j)), &y.quantization_table, slope).is_some() {
                    open[j] = false;
                    region.push(j);
                }
            };
            visit(i % width + 1 < width, i + 1, 1);
            visit(!i.is_multiple_of(width), i.wrapping_sub(1), 1);
            visit(i + width < width * height, i + width, 8);
            visit(i >= width, i.wrapping_sub(width), 8);
        }
        if region.len() >= SURFACE { for &i in &region { surface[i] = true; } }
    }
    surface
}

impl Evidence {
    pub(super) fn find(frame: &JpegCoefficients, brightness: &[u8]) -> Option<Self> {
        if !matches!(frame.components.len(), 1 | 3) { return None; }
        let luma = &frame.components[0];
        // By orthonormality the mean squared rounding error of these terms
        // is sum(q²) / (12 * 64). If it is below ordinary byte rounding
        // and no color samples are missing, keep the full-resolution edges.
        let steps: f64 = SURFACE_TERMS.iter()
            .map(|&i| f64::from(luma.quantization_table[i]).powi(2)).sum();
        if steps <= 64. && frame.components.iter().all(|c| c.h == frame.max_h && c.v == frame.max_v) {
            return None;
        }
        // A strong border alone can pull precise print into the edge fit.
        // Extend across detail only when broad luma rounding exceeds one level RMS.
        let coarse_luma = steps > 12. * 64.;
        // Even zero slopes and bends can hide half a step in each direction.
        let broad_uncertainty = (steps - f64::from(luma.quantization_table[0]).powi(2)) / 4.;
        let surface = surfaces(luma);
        // Whether a surface enters a rectangle of luma blocks, or a ring of
        // blocks around it.
        let touches = |x: usize, y: usize, [w, h]: [usize; 2], ring: usize| {
            let row = x.saturating_sub(ring).min(luma.blocks_per_line)..(x + w + ring).min(luma.blocks_per_line);
            (y.saturating_sub(ring)..(y + h + ring).min(luma.blocks_per_column))
                .any(|v| surface[v * luma.blocks_per_line..][row.clone()].contains(&true))
        };
        // Edges can occupy most of a small drawing. Require evidence for
        // the outlines themselves when the fills alone are too small.
        let covered = surface.iter().filter(|s| **s).count();
        let check_edges = 2 * covered <= surface.len();
        if covered == 0 || check_edges && !coarse_luma { return None; }
        let mut bounds = [luma.blocks_per_line, luma.blocks_per_column, 0, 0];
        let ink = alternating_ink(&luma.quantization_table);
        let mut alternating = vec![false; surface.len()];
        let (mut detailed, mut beside) = (0, 0);
        for (i, block) in super::blocks(luma).enumerate() {
            if surface[i] || is_smooth(block) { continue; }
            let (x, y) = (i % luma.blocks_per_line, i / luma.blocks_per_line);
            if check_edges {
                bounds[0] = bounds[0].min(x);
                bounds[1] = bounds[1].min(y);
                bounds[2] = bounds[2].max(x);
                bounds[3] = bounds[3].max(y);
            }
            alternating[i] = ink(block);
            if alternating[i] { continue; }
            detailed += 1;
            beside += usize::from(touches(x, y, [1, 1], 1));
        }
        // Fine print can have interior detail even on mostly blank paper.
        if detailed > 0 && 2 * beside <= detailed { return None; }
        if check_edges && !interior_edges(frame, brightness, &surface, &alternating, bounds) { return None; }
        if repeating_texture(&frame.components) { return None; }
        let mut alternating = printed_detail(luma, &alternating);
        let unit = [8 * frame.max_h, 8 * frame.max_v];
        let (columns, rows) = (frame.width.div_ceil(unit[0]), frame.height.div_ceil(unit[1]));
        let count = columns * rows;
        let near_surface = |i: usize, ring| touches(i % columns * luma.h, i / columns * luma.v, [luma.h, luma.v], ring);
        let on_surface = |i| near_surface(i, 0);
        let block = |c: &'_ JpegComponent, x: usize, y: usize| -> Option<usize> {
            (x < c.blocks_per_line && y < c.blocks_per_column).then_some(y * c.block_stride + x)
        };
        let mut busy = vec![false; count];
        let mut printed = vec![false; count];
        let mut balance = vec![0.; count];
        // Distance to the nearest visible step along explained neighbours.
        let mut reach = vec![u8::MAX; count];
        // Whether the unit continues smoothly to the right and below in every
        // plane, and whether any plane shows a step there.
        let mut joined = vec![[true; 2]; count];
        let mut stepped = vec![[false; 2]; count];
        for c in &frame.components {
            let table = &c.quantization_table;
            for y in 0..c.blocks_per_column {
                for x in 0..c.blocks_per_line {
                    let here = y / c.v * columns + x / c.h;
                    let a = &c.blocks[y * c.block_stride + x];
                    let smooth = is_smooth(a);
                    if !smooth {
                        busy[here] = true;
                        if c.id == luma.id {
                            let (excess, pattern) = detail_energy(a, table, broad_uncertainty);
                            if coarse_luma { balance[here] += excess; }
                            if pattern {
                                alternating[y * luma.blocks_per_line + x] = true;
                                printed[here] = true;
                            }
                        }
                    }
                    let right = (0, 1, block(c, x + 1, y), y / c.v * columns + (x + 1) / c.h);
                    let below = (1, 8, block(c, x, y + 1), (y + 1) / c.v * columns + x / c.h);
                    for (axis, slope, next, there) in [right, below] {
                        let Some(next) = next else { continue };
                        let b = &c.blocks[next];
                        let step = (smooth && is_smooth(b)).then(|| hidden_step(a, b, table, slope)).flatten();
                        // An eight bit slope also has steps of one level.
                        let visible = step.is_some_and(|s| s > 1.) && on_surface(here) && on_surface(there);
                        if there == here {
                            if visible { reach[here] = 0; }
                        } else {
                            joined[here][axis] &= step.is_some();
                            stepped[here][axis] |= visible;
                        }
                    }
                }
            }
        }
        for i in 0..count {
            for (axis, there) in [(0, i + 1), (1, i + columns)] {
                // A plane that cannot explain its step proves an edge in all.
                if stepped[i][axis] && joined[i][axis] {
                    reach[i] = 0;
                    reach[there] = 0;
                }
            }
        }
        // The middle of a wide tile is part of the slope around it.
        for distance in 1..=SLOPE_REACH {
            for i in 0..count {
                if reach[i] != distance - 1 { continue; }
                let (x, y) = (i % columns, i / columns);
                let mut visit = |open: bool, j: usize| if open && reach[j] > distance { reach[j] = distance; };
                if x + 1 < columns { visit(joined[i][0], i + 1); }
                if y + 1 < rows { visit(joined[i][1], i + columns); }
                if x > 0 { visit(joined[i - 1][0], i - 1); }
                if y > 0 { visit(joined[i - columns][1], i - columns); }
            }
        }
        // Rounding noise spreads evenly over a block: its mean square is the
        // sum of q^2 / 12 over 64 samples. Below one level it cannot show.
        let ripples = frame.components.iter().any(|c| {
            c.quantization_table[1..].iter().map(|&q| f64::from(q) * f64::from(q)).sum::<f64>() > 12. * 64.
        });
        let neighbours = |i: usize| {
            let (x, y) = (i % columns, i / columns);
            (y.saturating_sub(1)..(y + 2).min(rows))
                .flat_map(move |v| (x.saturating_sub(1)..(x + 2).min(columns)).map(move |u| v * columns + u))
        };
        // One neighbouring color unit normally reaches two luma blocks.
        // At full resolution a second stripe can hide the surface. Keep
        // that reach where a broad change in brightness supports an edge.
        let edge: Vec<bool> = (0..count).map(|i| {
            ripples && busy[i] && (neighbours(i).any(on_surface)
                || near_surface(i, 2) && neighbours(i).any(|j| balance[j] > 0.))
        }).collect();
        // Include quiet neighbours so the cleaned edges can meet them without a seam.
        let selected = |i: usize| edge[i] || reach[i] != u8::MAX || !busy[i] && on_surface(i) && neighbours(i).any(|j| edge[j]);

        let planes: Vec<_> = frame.components.iter().map(|c| Plane {
            blocks_per_unit: [c.h, c.v],
            pixels_per_sample: [frame.max_h / c.h, frame.max_v / c.v],
            columns: c.blocks_per_line,
            rows: c.blocks_per_column,
            table: c.quantization_table,
        }).collect();
        let mut evidence = Self { unit, columns, rows, planes, alternating, active: vec![], lengths: vec![], terms: vec![] };
        // The entire unit shares color samples. Moving only the other
        // blocks can still tint the pattern or smear its edge.
        for i in (0..count).filter(|&i| !printed[i] && selected(i)) {
            evidence.active.push(Unit {
                position: i as u32,
                first_block: evidence.lengths.len() as u32,
                first_term: evidence.terms.len() as u32,
                busy: busy[i],
                broad: balance[i] > 0.,
                near_busy: neighbours(i).any(|j| busy[j]),
            });
            for c in &frame.components {
                for y in 0..c.v {
                    for x in 0..c.h {
                        let first = evidence.terms.len();
                        if let Some(b) = block(c, i % columns * c.h + x, i / columns * c.v + y) {
                            for (k, &v) in c.blocks[b].iter().enumerate().filter(|(_, v)| **v != 0) {
                                // A valid file needs twelve bits. Do not guess at a damaged one.
                                evidence.terms.push((k as u8, i16::try_from(v).ok()?));
                            }
                        }
                        evidence.lengths.push((evidence.terms.len() - first) as u8);
                    }
                }
            }
        }
        (!evidence.active.is_empty()).then_some(evidence)
    }
}

type Block = [[f32; 8]; 8];

/// Rows are frequencies. Only the first four samples are kept, since the
/// other half of each cosine mirrors it, with the sign of the odd rows changed.
type Cosines = [[f32; 4]; 8];
static COS: std::sync::LazyLock<Cosines> = std::sync::LazyLock::new(cosines);

fn cosines() -> Cosines {
    std::array::from_fn(|k| std::array::from_fn(|n| {
        let scale = if k == 0 { std::f64::consts::FRAC_1_SQRT_2 / 2. } else { 0.5 };
        (scale * libm::cos((2 * n + 1) as f64 * k as f64 * std::f64::consts::PI / 16.)) as f32
    }))
}

/// Transform the columns, then swap rows and columns. Applying it twice gives
/// the whole two-dimensional transform in the usual order. The sums are
/// written out because the compiler leaves the equivalent inner loop scalar,
/// and this is the hottest arithmetic here.
fn forward(cos: &Cosines, input: &Block) -> Block {
    let mut half = [[[0f32; 8]; 4]; 2];
    for n in 0..4 {
        for x in 0..8 {
            half[0][n][x] = input[n][x] + input[7 - n][x];
            half[1][n][x] = input[n][x] - input[7 - n][x];
        }
    }
    let mut out = [[0f32; 8]; 8];
    for (k, row) in out.iter_mut().enumerate() {
        let (c, h) = (&cos[k], &half[k % 2]);
        for x in 0..8 { row[x] = c[0] * h[0][x] + c[1] * h[1][x] + c[2] * h[2][x] + c[3] * h[3][x]; }
    }
    transpose(&out)
}

fn inverse(cos: &Cosines, input: &Block) -> Block {
    let mut out = [[0f32; 8]; 8];
    for n in 0..4 {
        for x in 0..8 {
            let even = cos[0][n] * input[0][x] + cos[2][n] * input[2][x] + cos[4][n] * input[4][x] + cos[6][n] * input[6][x];
            let odd = cos[1][n] * input[1][x] + cos[3][n] * input[3][x] + cos[5][n] * input[5][x] + cos[7][n] * input[7][x];
            out[n][x] = even + odd;
            out[7 - n][x] = even - odd;
        }
    }
    transpose(&out)
}

fn transpose(m: &Block) -> Block { std::array::from_fn(|i| std::array::from_fn(|j| m[j][i])) }

/// Average the pixels behind each of the 8x8 samples at `first`.
fn read_block(level: &[f32], first: usize, stride: usize, [sw, sh]: [usize; 2]) -> Block {
    let share = 1. / (sw * sh) as f32;
    let mut out = [[0f32; 8]; 8];
    for (y, out) in out.iter_mut().enumerate() {
        for v in 0..sh {
            let row = &level[first + (y * sh + v) * stride..][..8 * sw];
            // The two common layouts have a fixed step, which vectorizes.
            match sw {
                1 => for x in 0..8 { out[x] += share * row[x]; },
                2 => for x in 0..8 { out[x] += share * (row[2 * x] + row[2 * x + 1]); },
                _ => for x in 0..8 { out[x] += share * row[x * sw..(x + 1) * sw].iter().sum::<f32>(); },
            }
        }
    }
    out
}

/// Interval of each coefficient of one block, in DCT units.
struct Bins { low: Block, high: Block }

impl Bins {
    fn new(table: &[i32; 64], terms: &[(u8, i16)]) -> Self {
        let mut low: Block = std::array::from_fn(|y| std::array::from_fn(|x| -0.5 * table[y * 8 + x] as f32));
        let mut high = low.map(|row| row.map(|v| -v));
        for &(i, value) in terms {
            let (y, x) = (i as usize / 8, i as usize % 8);
            let center = f32::from(value) * table[i as usize] as f32;
            low[y][x] += center;
            high[y][x] += center;
        }
        Self { low, high }
    }

    /// The least variation always shrinks a measured detail, and would halve
    /// one that fills a single bin. Keep at least three quarters of a step.
    fn keep_details(&mut self, table: &[i32; 64], terms: &[(u8, i16)]) {
        for &(i, value) in terms.iter().filter(|(i, _)| *i > 0) {
            let quarter = 0.25 * table[i as usize] as f32;
            let (y, x) = (i as usize / 8, i as usize % 8);
            if value > 0 { self.low[y][x] += quarter; } else { self.high[y][x] -= quarter; }
        }
    }

    /// Count the measured details held at their smallest allowed size.
    fn shrunk(&self, table: &[i32; 64], terms: &[(u8, i16)], coefficients: &Block) -> usize {
        terms.iter().filter(|&&(i, value)| {
            let (y, x) = (i as usize / 8, i as usize % 8);
            let slack = 0.02 * table[i as usize] as f32;
            i > 0 && if value > 0 { coefficients[y][x] <= self.low[y][x] + slack } else { coefficients[y][x] >= self.high[y][x] - slack }
        }).count()
    }
}

/// Weight of a change in slope against a change in level, in pixels. Two is
/// the usual choice for this measure and is not tuned here.
const BEND: f32 = 2.;
/// Levels a pixel typically moves. It balances the two alternating updates and
/// changes only how fast they converge, as does `RELAX`: going past each
/// update by a factor below two saves almost half of the passes.
const TRAVEL: f32 = 2.;
const RELAX: f32 = 1.8;
/// The squared norm of the combined difference operator is at most twelve.
const STEP: f32 = 0.288_675_13;

/// Mean of the five by five samples around each one. The border repeats.
fn local_mean(field: &[f32], width: usize) -> Vec<f32> {
    let last = field.len() / width - 1;
    let mut out = vec![0f32; field.len()];
    let mut line = vec![0f32; width + 4];
    for (y, out) in out.chunks_exact_mut(width).enumerate() {
        let row = |v: usize| &field[(y + v).saturating_sub(2).min(last) * width..][..width];
        let (a, b, c, d, e) = (row(0), row(1), row(2), row(3), row(4));
        for (x, sum) in line[2..width + 2].iter_mut().enumerate() { *sum = 0.04 * (a[x] + b[x] + c[x] + d[x] + e[x]); }
        let (first, end) = (line[2], line[width + 1]);
        line[..2].fill(first);
        line[width + 2..].fill(end);
        for (mean, l) in out.iter_mut().zip(line.windows(5)) { *mean = l[0] + l[1] + l[2] + l[3] + l[4]; }
    }
    out
}

/// A zero guard on each side lets tilt and shift read across the border.
struct Window<const C: usize> {
    width: usize,
    height: usize,
    stride: usize,
    /// Levels, slopes, and the multipliers of both differences.
    level: [Vec<f32>; C],
    slope: [[Vec<f32>; 2]; C],
    edge: [[Vec<f32>; 2]; C],
    bend: [[Vec<f32>; 3]; C],
    /// Levels and slopes twice as far along their last step. Only the rows of
    /// one unit and the two rows above it are needed at a time, and keeping
    /// no more than that leaves the solver's memory in cache.
    level_ahead: [Vec<f32>; C],
    slope_ahead: [[Vec<f32>; 2]; C],
    /// One row of proposed multipliers, and their squared lengths.
    trial: [[Vec<f32>; 3]; C],
    squares: Vec<f32>,
}

/// Rows above the current unit in the `ahead` fields.
const ABOVE: usize = 2;

/// Move a row of multipliers past its proposal, after shortening those
/// proposals whose joint length exceeds `longest`.
fn relax<const N: usize, const C: usize>(
    squares: &mut [f32], longest: f32, trial: &[[Vec<f32>; 3]; C], fields: &mut [[Vec<f32>; N]; C], start: usize,
) {
    let square = longest * longest;
    for s in squares.iter_mut() {
        let long = if *s > square { *s } else { square };
        *s = longest / long.sqrt();
    }
    for (trial, fields) in trial.iter().zip(fields) {
        for (trial, field) in trial.iter().zip(fields) {
            for ((v, &t), &s) in field[start..].iter_mut().zip(trial).zip(squares.iter()) { *v += RELAX * (t * s - *v); }
        }
    }
}

impl<const C: usize> Window<C> {
    fn new(width: usize, height: usize, unit_height: usize, level: impl Fn(usize, usize) -> [f32; C]) -> Self {
        let stride = width + 2;
        let zero = |rows: usize| vec![0f32; stride * rows];
        let (all, band) = (height + 2, unit_height + ABOVE + 1);
        let mut planes: [Vec<f32>; C] = std::array::from_fn(|_| zero(all));
        for y in 0..height {
            for x in 0..width {
                let value = level(x, y);
                for c in 0..C { planes[c][(y + 1) * stride + x + 1] = value[c]; }
            }
        }
        Self {
            width, height, stride,
            level: planes,
            slope: std::array::from_fn(|_| std::array::from_fn(|_| zero(all))),
            edge: std::array::from_fn(|_| std::array::from_fn(|_| zero(all))),
            bend: std::array::from_fn(|_| std::array::from_fn(|_| zero(all))),
            level_ahead: std::array::from_fn(|_| zero(band)),
            slope_ahead: std::array::from_fn(|_| std::array::from_fn(|_| zero(band))),
            trial: std::array::from_fn(|_| std::array::from_fn(|_| vec![0f32; width])),
            squares: vec![0f32; width],
        }
    }

    /// Color changes little along a thin stroke. Where a horizontal stroke
    /// crosses a vertical one, the two changes still add up to the diagonal
    /// change except at the intersection. Protect texture if neither a
    /// neighbour nor the sum of those changes predicts as well as the mean.
    /// Give both sides of each 2x2 square equal weight.
    fn fine_texture(&self, x: usize, y: usize, [w, h]: [usize; 2]) -> bool {
        if w < 2 || h < 2 { return false; }
        let n = ((w - 1) * (h - 1)) as f64;
        let mut steps = [0.; 5];
        let mut spread = 0.;
        let first = (y + 1) * self.stride + x + 1;
        for plane in &self.level {
            let (mut sum, mut squares) = (0., 0.);
            for row in 0..h - 1 {
                let top = &plane[first + row * self.stride..];
                let bottom = &top[self.stride..];
                for i in 0..w - 1 {
                    let [a, b, c, d] = [top[i], top[i + 1], bottom[i], bottom[i + 1]].map(f64::from);
                    sum += a + b + c + d;
                    squares += a * a + b * b + c * c + d * d;
                    steps[0] += ((a - b).powi(2) + (c - d).powi(2)) / 2.;
                    steps[1] += ((a - c).powi(2) + (b - d).powi(2)) / 2.;
                    steps[2] += (a - d).powi(2);
                    steps[3] += (b - c).powi(2);
                    steps[4] += (a + d - b - c).powi(2);
                }
            }
            spread += (squares - sum * sum / (4. * n)) / 4.;
        }
        steps.into_iter().all(|v| v > spread)
    }

    /// Start the next row of units. Fixed pixels are already where they will be.
    fn advance(&mut self, top: usize, unit_height: usize) {
        let stride = self.stride;
        let above = unit_height * stride..(unit_height + ABOVE) * stride;
        for field in self.level_ahead.iter_mut().chain(self.slope_ahead.iter_mut().flatten()) { field.copy_within(above.clone(), 0); }
        for (ahead, level) in self.level_ahead.iter_mut().zip(&self.level) {
            ahead[ABOVE * stride..(ABOVE + unit_height) * stride].copy_from_slice(&level[(top + 1) * stride..(top + 1 + unit_height) * stride]);
        }
    }

    /// Raise the multipliers of row `y` where the picture varies. `top` is the
    /// first row of the current unit.
    fn raise(&mut self, y: usize, top: usize) {
        let (w, stride) = (self.width, self.stride);
        let sigma = STEP / TRAVEL;
        let start = (y + 1) * stride + 1;
        let ahead = (y + ABOVE - top) * stride + 1;
        self.squares.fill(0.);
        for c in 0..C {
            let level = &self.level_ahead[c];
            let here = &level[ahead..ahead + w];
            let next = [&level[ahead + 1..ahead + 1 + w], &level[ahead + stride..ahead + stride + w]];
            for (axis, neighbor) in next.into_iter().enumerate() {
                let slope = &self.slope_ahead[c][axis][ahead..ahead + w];
                let edge = &self.edge[c][axis][start..start + w];
                let trial = &mut self.trial[c][axis][..w];
                for x in 0..w { trial[x] = edge[x] + sigma * (neighbor[x] - here[x] - slope[x]); }
                if axis == 0 { trial[w - 1] = 0.; } else if y + 1 == self.height { trial.fill(0.); }
                for (s, t) in self.squares.iter_mut().zip(&*trial) { *s += t * t; }
            }
        }
        relax(&mut self.squares, 1., &self.trial, &mut self.edge, start);
        self.squares.fill(0.);
        for c in 0..C {
            let [sx, sy] = &self.slope_ahead[c];
            let [xx, yy, xy] = &self.bend[c];
            let (xx, yy, xy) = (&xx[start..start + w], &yy[start..start + w], &xy[start..start + w]);
            let (ax, ay) = (&sx[ahead..ahead + w], &sy[ahead..ahead + w]);
            let (left_x, left_y) = (&sx[ahead - 1..ahead - 1 + w], &sy[ahead - 1..ahead - 1 + w]);
            let (up_x, up_y) = (&sx[ahead - stride..ahead - stride + w], &sy[ahead - stride..ahead - stride + w]);
            let [tx, ty, txy] = &mut self.trial[c];
            let (tx, ty, txy) = (&mut tx[..w], &mut ty[..w], &mut txy[..w]);
            for x in 0..w {
                tx[x] = xx[x] + sigma * (ax[x] - left_x[x]);
                ty[x] = yy[x] + sigma * (ay[x] - up_y[x]);
                txy[x] = xy[x] + sigma * 0.5 * (ax[x] - up_x[x] + ay[x] - left_y[x]);
            }
            (tx[0], txy[0]) = (0., 0.);
            if y == 0 { ty.fill(0.); txy.fill(0.); }
            let squares = &mut self.squares[..w];
            for x in 0..w { squares[x] += tx[x] * tx[x] + ty[x] * ty[x] + 2. * txy[x] * txy[x]; }
        }
        relax(&mut self.squares, BEND, &self.trial, &mut self.bend, start);
    }

    /// Follow the multipliers with the slopes of row `y`.
    fn tilt(&mut self, y: usize, top: usize) {
        let (w, stride) = (self.width, self.stride);
        let tau = STEP * TRAVEL;
        let start = (y + 1) * stride + 1;
        let ahead = (y + ABOVE - top) * stride + 1;
        for c in 0..C {
            let [xx, yy, xy] = &self.bend[c];
            for axis in 0..2 {
                let (along, across) = if axis == 0 { (xx, xy) } else { (xy, yy) };
                let edge = &self.edge[c][axis][start..start + w];
                let (a, right) = (&along[start..start + w], &along[start + 1..start + 1 + w]);
                let (b, below) = (&across[start..start + w], &across[start + stride..start + stride + w]);
                let slope = &mut self.slope[c][axis][start..start + w];
                let ahead = &mut self.slope_ahead[c][axis][ahead..ahead + w];
                for x in 0..w {
                    let step = tau * (edge[x] + right[x] - a[x] + below[x] - b[x]);
                    ahead[x] = slope[x] + 2. * step;
                    slope[x] += RELAX * step;
                }
            }
        }
    }

    /// Follow the multipliers with the levels of one unit, then return to the
    /// nearest picture whose coefficients lie in their bins. Averaging a
    /// block of pixels per sample has a multiple of the identity as its
    /// squared norm, so spreading each correction evenly is that projection.
    /// The last pass does not go past that picture, so its result obeys the bins.
    fn shift(&mut self, evidence: &Evidence, cos: &Cosines, unit: &ActiveUnit, last: bool) {
        let [uw, uh] = evidence.unit;
        let tau = STEP * TRAVEL;
        let past = if last { 1. } else { RELAX };
        let stride = self.stride;
        let corner = (unit.at[1] * uh + 1) * stride + unit.at[0] * uw + 1;
        let near = ABOVE * stride + unit.at[0] * uw + 1;
        let mut bins = unit.bins.iter();
        for (c, plane) in evidence.planes.iter().enumerate() {
            let level = &mut self.level[c];
            let ahead = &mut self.level_ahead[c];
            let [along, down] = &self.edge[c];
            // Build the new levels in the band, beside the old ones.
            for y in 0..uh {
                let i = corner + y * stride;
                let row = &mut ahead[near + y * stride..][..uw];
                let (a, left) = (&along[i..i + uw], &along[i - 1..i - 1 + uw]);
                let (b, above) = (&down[i..i + uw], &down[i - stride..i - stride + uw]);
                for x in 0..uw { row[x] += tau * (a[x] - left[x] + b[x] - above[x]); }
            }
            let [sw, sh] = plane.pixels_per_sample;
            for by in 0..plane.blocks_per_unit[1] {
                for bx in 0..plane.blocks_per_unit[0] {
                    let Some(bins) = bins.next().unwrap() else { continue };
                    let first = near + by * 8 * sh * stride + bx * 8 * sw;
                    let mut change = forward(cos, &forward(cos, &read_block(ahead, first, stride, [sw, sh])));
                    for ((row, low), high) in change.iter_mut().zip(&bins.low).zip(&bins.high) {
                        for x in 0..8 {
                            // Plain comparisons, since f32::clamp stays scalar.
                            let v = row[x];
                            let v = if v < low[x] { low[x] } else { v };
                            row[x] = (if v > high[x] { high[x] } else { v }) - row[x];
                        }
                    }
                    if change.iter().flatten().all(|&v| v == 0.) { continue; }
                    let change = inverse(cos, &inverse(cos, &change));
                    for (y, add) in change.iter().enumerate() {
                        let mut wide = [0f32; 32];
                        for (wide, &v) in wide.chunks_exact_mut(sw).zip(add) { wide.fill(v); }
                        for v in 0..sh {
                            let row = &mut ahead[first + (y * sh + v) * stride..][..8 * sw];
                            for (s, a) in row.iter_mut().zip(&wide) { *s += a; }
                        }
                    }
                }
            }
            for y in 0..uh {
                let old = &mut level[corner + y * stride..][..uw];
                let new = &mut ahead[near + y * stride..][..uw];
                for x in 0..uw {
                    let step = new[x] - old[x];
                    new[x] = old[x] + 2. * step;
                    old[x] += past * step;
                }
            }
        }
    }
}

struct ActiveUnit {
    /// Unit coordinates relative to the window.
    at: [usize; 2],
    index: usize,
    bins: Vec<Option<Bins>>,
}

#[derive(Clone, Copy, PartialEq)]
enum Detail { Quiet, Edge, PossibleEdge, Texture }

/// Only allow a straight crossing through texture. Where broad changes
/// dominate, allow one or two uncertain units along a bend. Every step
/// must lie between the same two neighbouring compass directions.
/// The map has a quiet border. Only step again from a known interior unit.
fn keep_active(detail: &[Detail], stride: usize, at: usize) -> bool {
    use Detail::*;
    match detail[at] {
        Quiet | Edge => true,
        Texture => [1, stride, stride - 1, stride + 1].into_iter()
            .any(|step| detail[at - step] == Edge && detail[at + step] == Edge),
        PossibleEdge => {
            let row = stride as isize;
            [1, row + 1, row, row - 1, -1].windows(2).any(|pair| {
                let neighbours = |i: usize, sign: isize| {
                    pair.iter().map(move |d| i.wrapping_add_signed(d * sign))
                };
                let edge = |i, sign| neighbours(i, sign).any(|j| detail[j] == Edge);
                [-1, 1].into_iter().any(|side| {
                    edge(at, -side) && neighbours(at, side).any(|j| {
                        detail[j] == Edge || detail[j] == PossibleEdge && edge(j, side)
                    })
                })
            })
        }
    }
}

/// Alternating updates before telling texture from edges, and in all. Fewer
/// leave faint specks where blocks meet, and more change little.
const FIRST_PASSES: usize = 24;
const PASSES: usize = 100;
/// Passes between two calls of `follow_luma`, which let the bins and the
/// variation correct each of its guesses. The last passes only settle.
const FOLLOW: usize = 4;
/// Typical window size in pixels. The solver's memory for this area fits a
/// common cache, which halves the time of a window twice as wide.
const WINDOW: usize = 160;
/// Surrounding pixels that neighbouring windows solve again. With half of
/// this their shared border shows a step of a level or more.
const MARGIN: usize = 32;

impl Evidence {
    /// Plane, place in that plane's part of the unit, and stored terms of each
    /// block of an active unit. None marks a block outside the picture, whose
    /// content the encoder made up.
    fn blocks(&self, unit: Unit) -> impl Iterator<Item = (usize, usize, Option<&[(u8, i16)]>)> {
        let mut term = unit.first_term as usize;
        let mut lengths = self.lengths[unit.first_block as usize..].iter();
        let (column, row) = (unit.position as usize % self.columns, unit.position as usize / self.columns);
        self.planes.iter().enumerate().flat_map(|(c, p)| {
            (0..p.blocks_per_unit[0] * p.blocks_per_unit[1]).map(move |i| (c, p, i))
        }).map(move |(c, p, i)| {
            let length = *lengths.next().unwrap() as usize;
            let terms = &self.terms[term..term + length];
            term += length;
            let [w, h] = p.blocks_per_unit;
            let inside = column * w + i % w < p.columns && row * h + i / w < p.rows;
            (c, i, inside.then_some(terms))
        })
    }

    /// Clip the decoded block to the proposed ink range. The clipped block
    /// fits the same JPEG if every coefficient moves at most half a step.
    pub(super) fn allows_range(&self, plane: usize, block: usize, range: &std::ops::RangeInclusive<f64>) -> bool {
        let p = &self.planes[plane];
        let [w, h] = p.blocks_per_unit;
        let (x, y) = (block % p.columns, block / p.columns);
        let position = (y / h * self.columns + x / w) as u32;
        let Ok(unit) = self.active.binary_search_by_key(&position, |u| u.position) else { return false };
        let within = y % h * w + x % w;
        let Some((_, _, Some(terms))) = self.blocks(self.active[unit])
            .find(|&(c, i, _)| c == plane && i == within) else { return false };
        let mut stored: Block = [[0.; 8]; 8];
        for &(i, value) in terms {
            stored.as_flattened_mut()[i as usize] = f32::from(value) * p.table[i as usize] as f32;
        }
        let (low, high) = (*range.start() as f32, *range.end() as f32);
        let excess = inverse(&COS, &inverse(&COS, &stored)).map(|row| row.map(|v| v - v.clamp(low, high)));
        let change = forward(&COS, &forward(&COS, &excess));
        change.as_flattened().iter().zip(&p.table).all(|(v, &q)| v.abs() <= 0.5 * q as f32)
    }

    /// Active units inside a rectangle of units, in order, with their indices.
    fn active_in(&self, [x0, y0, x1, y1]: [usize; 4]) -> impl Iterator<Item = (usize, Unit)> {
        (y0..y1).flat_map(move |y| {
            let first = |x: usize| self.active.partition_point(|u| (u.position as usize) < y * self.columns + x);
            (first(x0)..first(x1)).map(|i| (i, self.active[i]))
        })
    }

    /// Restore the units of one window. Returns the BGR colors of each.
    fn restore_window<const C: usize>(
        &self, cos: &Cosines, core: [usize; 4], image: [usize; 2],
        level: &(impl Fn(usize, usize) -> [f32; C] + Sync), cancel: &AtomicBool,
    ) -> Vec<(usize, Vec<[u8; 3]>)> {
        let [uw, uh] = self.unit;
        let place = |unit: Unit| [unit.position as usize % self.columns, unit.position as usize / self.columns];
        // Crop to the units that change here, plus the margin.
        let mut bounds = [usize::MAX, usize::MAX, 0, 0];
        for [x, y] in self.active_in(core).map(|(_, u)| place(u)) {
            bounds = [bounds[0].min(x), bounds[1].min(y), bounds[2].max(x + 1), bounds[3].max(y + 1)];
        }
        if bounds[2] == 0 { return vec![]; }
        // Include the neighbours on both sides of an edge, even when
        // one chroma block spans 24 or 32 pixels.
        let margin = |size| MARGIN.div_ceil(size).max(2);
        let (mx, my) = (margin(uw), margin(uh));
        let bounds = [bounds[0].saturating_sub(mx), bounds[1].saturating_sub(my), (bounds[2] + mx).min(self.columns), (bounds[3] + my).min(self.rows)];
        let origin = [bounds[0], bounds[1]];
        let (width, height) = ((bounds[2] - bounds[0]) * uw, (bounds[3] - bounds[1]) * uh);
        let start = |x: usize, y: usize| level(origin[0] * uw + x, origin[1] * uh + y);
        let mut window = Window::<C>::new(width, height, uh, start);
        let mut units: Vec<_> = self.active_in(bounds).filter_map(|(index, u)| {
            let [x, y] = place(u);
            let at = [x - origin[0], y - origin[1]];
            // The encoder's repeated border pixels are not texture evidence.
            let visible = [uw.min(image[0] - x * uw), uh.min(image[1] - y * uh)];
            if u.busy && window.fine_texture(at[0] * uw, at[1] * uh, visible) { return None; }
            let bins = self.blocks(u).map(|(c, _, terms)| terms.map(|t| Bins::new(&self.planes[c].table, t))).collect();
            Some(ActiveUnit { at, index, bins })
        }).collect();
        for pass in 0..PASSES {
            if cancel.load(Ordering::Relaxed) { return vec![]; }
            if pass == FIRST_PASSES { self.keep_texture(cos, &mut window, &mut units, start); }
            if C == 3 && (FIRST_PASSES..PASSES - FOLLOW).contains(&pass) && pass.is_multiple_of(FOLLOW) {
                self.follow_luma(&mut window, &units);
                for u in &units {
                    for y in u.at[1] * uh..(u.at[1] + 1) * uh {
                        let first = (y + 1) * window.stride + u.at[0] * uw + 1;
                        for at in first..first + uw {
                            let [cb, cr] = limit_chroma(window.level[0][at] + 128., window.level[1][at], window.level[2][at]);
                            window.level[1][at] = cb;
                            window.level[2][at] = cr;
                        }
                    }
                }
            }
            // One sweep keeps a row's fields in cache. A row's multipliers
            // wait for the levels and slopes of the row below.
            let mut next = 0;
            for top in (0..height).step_by(uh) {
                window.advance(top, uh);
                while let Some(unit) = units.get(next).filter(|u| u.at[1] * uh == top) {
                    window.shift(self, cos, unit, pass + 1 == PASSES);
                    next += 1;
                }
                for y in top..top + uh { window.tilt(y, top); }
                for y in top.saturating_sub(1)..top + uh - 1 { window.raise(y, top); }
            }
            window.raise(height - 1, height - uh);
        }
        let own = |u: &&ActiveUnit| (core[0]..core[2]).contains(&(u.at[0] + origin[0])) && (core[1]..core[3]).contains(&(u.at[1] + origin[1]));
        units.iter().filter(own).map(|u| {
            let colors = (0..uw * uh).map(|i| {
                let at = ((u.at[1] * uh + i / uw) + 1) * window.stride + u.at[0] * uw + i % uw + 1;
                let luma = window.level[0][at] + 128.;
                let (cb, cr) = if C == 3 { (window.level[1][at], window.level[2][at]) } else { (0., 0.) };
                // A cast to a byte clips values outside its range.
                bgr(luma, cb, cr).map(|v| (v + 0.5) as u8)
            }).collect();
            (self.active[u.index].position as usize, colors)
        }).collect()
    }

    /// Two paints with different brightness mix linearly in luma and chroma.
    /// Use a weighted guided filter (He, Sun and Tang 2013) to pull smeared
    /// color back to a nearby edge. The next solver step enforces the stored
    /// bins again, including color detail with no corresponding luma step.
    /// Away from edges, hue and brightness can slope in different directions.
    fn follow_luma<const C: usize>(&self, window: &mut Window<C>, units: &[ActiveUnit]) {
        let edges = units.iter().filter(|unit| self.active[unit.index].near_busy);
        if edges.clone().next().is_none() { return; }
        let [uw, uh] = self.unit;
        // Fit on an 8x8 grid in each unit. Averaging keeps a mix linear.
        let (sw, sh) = (uw / 8, uh / 8);
        let (width, stride) = (window.width / sw, window.stride);
        let read = |level: &[f32]| -> Vec<f32> {
            let mut out = vec![0f32; width * (window.height / sh)];
            for (y, row) in level[stride..].chunks_exact(stride).take(window.height).enumerate() {
                let out = &mut out[y / sh * width..][..width];
                for (mean, pixels) in out.iter_mut().zip(row[1..].chunks_exact(sw)) { *mean += pixels.iter().sum::<f32>() / (sw * sh) as f32; }
            }
            out
        };
        let mean = |field: &[f32]| local_mean(field, width);
        let product = |a: &[f32], b: &[f32]| -> Vec<f32> { a.iter().zip(b).map(|(a, b)| a * b).collect() };
        // Rounding of the block means and of the drawing's own bytes. Luma
        // that varies less than this says nothing about color.
        let step = self.planes[0].table[0] as f32 / 8.;
        let noise = (step * step + 1.) / 12.;
        let luma = read(&window.level[0]);
        let luma_mean = mean(&luma);
        let mut variance = mean(&product(&luma, &luma));
        let samples = sw * sh;
        // A stripe can disappear in the average used for a color sample.
        // If that hides more variation than averaging independent pixels
        // would explain, fit against the full variance. Otherwise a small
        // difference between averages can predict vivid colors on the stripe.
        let full = (samples > 1).then(|| mean(&read(&product(&window.level[0], &window.level[0]))));
        for (i, power) in variance.iter_mut().enumerate() {
            let between = (*power - luma_mean[i] * luma_mean[i]).max(0.) + noise;
            let within = full.as_ref().map_or(0., |squares| squares[i] - *power);
            *power = if within > samples as f32 * between { between + within } else { between };
        }
        // Trust each fit by how little it leaves over. A window across a thin
        // outline holds three paints and fits badly, while one shifted to
        // either side holds two and fits well.
        let mut trust = vec![noise; luma.len()];
        let mut fits: Vec<_> = window.level[1..].iter().map(|level| {
            let chroma = read(level);
            let (mut offset, mut gain) = (mean(&chroma), mean(&product(&luma, &chroma)));
            let square = mean(&product(&chroma, &chroma));
            for i in 0..luma.len() {
                let shared = gain[i] - luma_mean[i] * offset[i];
                gain[i] = shared / variance[i];
                trust[i] += (square[i] - offset[i] * offset[i] - gain[i] * shared).max(0.);
                offset[i] -= gain[i] * luma_mean[i];
            }
            [gain, offset]
        }).collect();
        for t in &mut trust { *t = 1. / *t; }
        let total = mean(&trust);
        for field in fits.iter_mut().flatten() {
            *field = mean(&product(field, &trust));
            for (v, total) in field.iter_mut().zip(&total) { *v /= total; }
        }
        let (luma, chroma) = window.level.split_at_mut(1);
        for ([gain, offset], level) in fits.iter().zip(chroma) {
            for unit in edges.clone() {
                for y in unit.at[1] * uh..(unit.at[1] + 1) * uh {
                    let first = (y + 1) * stride + unit.at[0] * uw + 1;
                    let sample = y / sh * width + unit.at[0] * 8;
                    let pixels = level[first..first + uw].chunks_exact_mut(sw).zip(luma[0][first..].chunks_exact(sw));
                    for ((level, luma), (gain, offset)) in pixels.zip(gain[sample..].iter().zip(&offset[sample..])) {
                        for (v, luma) in level.iter_mut().zip(luma) { *v = gain * luma + offset; }
                    }
                }
            }
        }
    }

    /// An edge explains the sizes of its coefficients. In texture the least
    /// variation instead holds nearly every one at its smallest allowed size.
    /// Give texture its decoded pixels back and treat it as fixed from here on.
    fn keep_texture<const C: usize>(
        &self, cos: &Cosines, window: &mut Window<C>, units: &mut Vec<ActiveUnit>, start: impl Fn(usize, usize) -> [f32; C],
    ) {
        let [uw, uh] = self.unit;
        let stride = window.width / uw + 2;
        let mut detail = vec![Detail::Quiet; (window.height / uh + 2) * stride];
        let index = |unit: &ActiveUnit| (unit.at[1] + 1) * stride + unit.at[0] + 1;
        let corner = |unit: &ActiveUnit| (unit.at[1] * uh + 1) * window.stride + unit.at[0] * uw + 1;
        for unit in units.iter_mut() {
            let source = self.active[unit.index];
            let corner = corner(unit);
            let (mut stored, mut shrunk) = (0, 0);
            for ((c, i, terms), bins) in self.blocks(source).zip(&mut unit.bins) {
                let (Some(terms), Some(bins)) = (terms, bins) else { continue };
                let plane = &self.planes[c];
                let [sw, sh] = plane.pixels_per_sample;
                let across = plane.blocks_per_unit[0];
                let first = corner + i / across * 8 * sh * window.stride + i % across * 8 * sw;
                let samples = read_block(&window.level[c], first, window.stride, [sw, sh]);
                shrunk += bins.shrunk(&plane.table, terms, &forward(cos, &forward(cos, &samples)));
                stored += terms.iter().filter(|(i, _)| *i > 0).count();
                bins.keep_details(&plane.table, terms);
            }
            if source.busy {
                detail[index(unit)] = if 10 * shrunk <= 7 * stored {
                    Detail::Edge
                } else if source.broad {
                    Detail::PossibleEdge
                } else {
                    Detail::Texture
                };
            }
        }
        units.retain(|unit| {
            if keep_active(&detail, stride, index(unit)) { return true; }
            let corner = corner(unit);
            for y in 0..uh {
                for x in 0..uw {
                    let value = start(unit.at[0] * uw + x, unit.at[1] * uh + y);
                    let i = corner + y * window.stride + x;
                    for (level, v) in window.level.iter_mut().zip(value) { level[i] = v; }
                }
            }
            false
        });
    }

    pub(super) fn alternating_at(&self, x: usize, y: usize) -> bool {
        let luma = &self.planes[0];
        let [sw, sh] = luma.pixels_per_sample;
        self.alternating[y / (8 * sh) * luma.columns + x / (8 * sw)]
    }

    /// Does the neighborhood used for a tangent touch a block of fine print?
    pub(crate) fn alternating_near(&self, x: usize, y: usize, reach: usize) -> bool {
        let luma = &self.planes[0];
        let [w, h] = luma.pixels_per_sample.map(|n| 8 * n);
        let left = x.saturating_sub(reach) / w;
        let right = ((x + reach) / w + 1).min(luma.columns);
        let top = y.saturating_sub(reach) / h;
        let bottom = ((y + reach) / h + 1).min(luma.rows);
        (top..bottom).any(|row| (left..right).any(|col| self.alternating[row * luma.columns + col]))
    }

    pub(super) fn restore(&self, width: usize, height: usize, bgra: &[u8], cancel: &AtomicBool) -> Option<(Vec<u8>, f64)> {
        let pixels = match self.planes.len() {
            1 => self.restore_planes::<1>(width, height, bgra, cancel),
            _ => self.restore_planes::<3>(width, height, bgra, cancel),
        }?;
        Some((pixels, self.mean_variance()))
    }

    /// Each coefficient has rounding variance q²/12, spread over 64 pixels.
    /// Project the independent plane errors into RGB and average over colors.
    fn coefficient_variance(&self, index: usize) -> f64 {
        let variance = |p: &Plane| {
            let step = f64::from(p.table[index]) / 8.;
            step * step / 12.
        };
        // Squared conversion weights. Luma enters every color with weight one.
        const CB: f64 = BLUE_CB * BLUE_CB + GREEN_CB * GREEN_CB;
        const CR: f64 = RED_CR * RED_CR + GREEN_CR * GREEN_CR;
        let chroma = if let [_, cb, cr] = &self.planes[..] { CB * variance(cb) + CR * variance(cr) } else { 0. };
        variance(&self.planes[0]) + chroma / 3.
    }

    pub(crate) fn mean_variance(&self) -> f64 { self.coefficient_variance(0) }

    /// Squared contrast in units of JPEG error, projected onto the color step.
    /// Most high frequencies of a faint step round to zero. Their error is at
    /// most the step's own energy, which falls as 1/f² spread over O(f) directions.
    pub(crate) fn edge_contrast(&self, [r, g, b]: [f64; 3]) -> f64 {
        let square = b * b + g * g + r * r;
        if square == 0. { return 0.; }
        // Undo the half weight of chroma in the distance metric. Here the
        // JPEG sampling factors set the precision of each plane directly.
        let [y, cb, cr] = channels([r, g, b]);
        let changes = [
            (y, b + g + r),
            (2. * cb, BLUE_CB * b - GREEN_CB * g),
            (2. * cr, RED_CR * r - GREEN_CR * g),
        ];
        let variance = self.planes.iter().zip(changes).map(|(plane, (change, projection))| {
            let power = plane.table.iter().enumerate().map(|(k, &q)| {
                let rounding = f64::from(q).powi(2) / 12.;
                let f2 = ((k / 8).pow(2) + (k % 8).pow(2)) as f64;
                if k == 0 { rounding } else { rounding.min(4. * change * change / (f2 * f2.sqrt())) }
            }).sum::<f64>() / 64.;
            // A chroma sample can span several pixels along the outline.
            let [w, h] = plane.pixels_per_sample;
            power * projection.powi(2) / square * ((w * h) as f64).sqrt()
        }).sum::<f64>();
        // The contour can be located to full pixel precision only by
        // brightness. For a hue-only edge the coarsest color plane sets
        // the number of independent observations per pixel.
        let area = self.planes.iter().map(|p| p.pixels_per_sample.iter().product::<usize>()).max().unwrap_or(1);
        let precision = (3. * y * y / square).clamp(1. / area as f64, 1.);
        precision * square / variance
    }

    // The region tree fits a linear ramp. Higher frequencies can be narrow
    // marks, so only the two first harmonics contribute to its noise floor.
    pub(super) fn slope_variance(&self) -> f64 {
        self.coefficient_variance(1) + self.coefficient_variance(8)
    }

    fn restore_planes<const C: usize>(&self, width: usize, height: usize, bgra: &[u8], cancel: &AtomicBool) -> Option<Vec<u8>> {
        let pixels = bgra.as_chunks::<4>().0;
        // Partial blocks repeat the last row and column, as encoders do.
        let level = |x: usize, y: usize| {
            let pixel = pixels[y.min(height - 1) * width + x.min(width - 1)];
            std::array::from_fn(|c| super::component_level(pixel, c) as f32)
        };
        let [uw, uh] = self.unit;
        // Equal parts, so that no thin strip repeats a whole margin.
        let split = |units: usize, size: usize| {
            let parts = ((units * size + WINDOW / 2) / WINDOW).max(1);
            (0..parts).map(move |i| [i * units / parts, (i + 1) * units / parts])
        };
        let cores: Vec<_> = split(self.rows, uh).flat_map(|[y0, y1]| split(self.columns, uw).map(move |[x0, x1]| [x0, y0, x1, y1])).collect();
        let restored = crate::curve_coverage::in_order(cores.len(), |i| {
            self.restore_window::<C>(&COS, cores[i], [width, height], &level, cancel)
        });
        if cancel.load(Ordering::Relaxed) { return None; }
        let mut output = bgra.to_vec();
        for (position, colors) in restored.into_iter().flatten() {
            let (left, top) = (position % self.columns * uw, position / self.columns * uh);
            for (y, row) in (top..height).zip(colors.chunks_exact(uw)) {
                for (x, color) in (left..width).zip(row) { output[4 * (y * width + x)..][..3].copy_from_slice(color); }
            }
        }
        (output != bgra).then_some(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jpeg_coefficients::read_jpeg_coefficients;

    /// A drawing, its JPEG with every quantizer multiplied, and the decoded
    /// pixels. The encoder has one quality, so it gets the drawing with less
    /// contrast and the quantizers then restore it. Dividing the stored
    /// coefficients instead would round them twice: half of a step of two
    /// puts every odd one exactly on the edge of its new bin.
    struct Sample { width: usize, height: usize, original: Vec<u8>, frame: JpegCoefficients, decoded: Vec<u8> }

    fn sample(width: usize, height: usize, coarser: i32, paint: impl Fn(f64, f64) -> [f64; 3]) -> Sample {
        let pixels = |contrast: f64| -> Vec<u8> {
            (0..width * height).flat_map(|i| {
                let [b, g, r] = paint((i % width) as f64, (i / width) as f64).map(|v| (128. + (v - 128.) * contrast).round() as u8);
                [b, g, r, 255]
            }).collect()
        };
        let original = pixels(1.);
        let bytes = crate::bitmap_codecs::encode_jpeg(width as i64, height as i64, &pixels(1. / f64::from(coarser))).unwrap();
        let mut frame = read_jpeg_coefficients(&bytes).unwrap();
        for q in frame.components.iter_mut().flat_map(|c| &mut c.quantization_table) { *q *= coarser; }
        let decoded = decode(&frame);
        Sample { width, height, original, frame, decoded }
    }

    fn find_evidence(frame: &JpegCoefficients) -> Option<Evidence> {
        let luma = super::super::component_samples(&frame.components[0], frame.width, frame.height, frame.max_h, frame.max_v).unwrap();
        Evidence::find(frame, &luma)
    }

    fn decode(frame: &JpegCoefficients) -> Vec<u8> {
        let mut planes: Vec<_> = frame.components.iter()
            .map(|c| super::super::component_samples(c, frame.width, frame.height, frame.max_h, frame.max_v).unwrap()).collect();
        super::super::convert_jpeg_ycbcr(&mut planes);
        (0..frame.width * frame.height).flat_map(|i| [planes[2][i], planes[1][i], planes[0][i], 255]).collect()
    }

    #[test]
    fn a_ramp_needs_agreement_between_block_means_and_slopes() {
        let ramp = |paint: fn(f64, f64) -> f64| {
            let art = sample(48, 48, 4, |x, y| [paint(x, y); 3]);
            has_ramp(&art.frame.components[0])
        };
        assert!(ramp(|x, _| 40. + 2. * x));
        assert!(ramp(|_, y| 220. - 2. * y));
        assert!(!ramp(|_, _| 120.));
        assert!(!ramp(|x, _| if x < 24. { 96. } else { 124. }));
        assert!(!ramp(|_, y| 40. + 20. * (y / 8.).floor()));
    }

    impl Sample {
        fn discard_neutral_chroma(&mut self) {
            self.frame.components.truncate(1);
            self.frame.components[0].h = 1;
            self.frame.components[0].v = 1;
            self.frame.max_h = 1;
            self.frame.max_v = 1;
        }

        fn restore(&self) -> Option<Vec<u8>> {
            Some(find_evidence(&self.frame)?.restore(self.width, self.height, &self.decoded, &AtomicBool::new(false))?.0)
        }
        fn error(&self, pixels: &[u8]) -> f64 {
            let sum: f64 = pixels.iter().zip(&self.original).map(|(&a, &b)| (f64::from(a) - f64::from(b)).powi(2)).sum();
            (sum / (self.width * self.height * 3) as f64).sqrt()
        }
    }

    /// A disc on paper over its own soft shadow, both off the block grid.
    fn shadow(x: f64, y: f64) -> [f64; 3] {
        let dark = 0.7 * (-((x - 70.) / 30.).powi(2) - ((y - 78.) / 16.).powi(2)).exp();
        if (x - 61.).hypot(y - 47.) < 26. { [70. + x / 2., 120. + y / 3., 214.] } else { [224., 232., 236.].map(|v| v * (1. - dark) + 110. * dark) }
    }

    #[test]
    fn shading_moves_toward_the_drawing_and_stays_in_its_bins() {
        let first = sample(133, 117, 1, shadow);
        // The same drawing after a second, coarser save.
        let mut twice = sample(133, 117, 2, |x, y| [0, 1, 2].map(|c| f64::from(first.decoded[4 * (y as usize * 133 + x as usize) + c])));
        twice.original.clone_from(&first.original);
        let [half, third, fifth] = [2, 3, 5].map(|coarser| sample(133, 117, coarser, shadow));
        for (name, art, most) in [("2", half, 0.7), ("3", third, 0.75), ("5", fifth, 0.8), ("twice", twice, 0.8)] {
            let restored = art.restore().expect("a shaded drawing has evidence");
            let (before, after) = (art.error(&art.decoded), art.error(&restored));
            assert!(after < most * before, "{name}: error {before} became {after}");

            // Encode the result again. Each coefficient must be in its stored
            // interval, except that byte rounding moves it by up to two
            // levels and clipping a color past 0 or 255 by a little more.
            let evidence = find_evidence(&art.frame).unwrap();
            let luma = &art.frame.components[0];
            let cos = cosines();
            for by in 0..art.height / 8 {
                for bx in 0..art.width / 8 {
                    let samples: Block = std::array::from_fn(|y| std::array::from_fn(|x| {
                        let i = 4 * ((by * 8 + y) * art.width + bx * 8 + x);
                        super::super::component_level(restored[i..i + 4].try_into().unwrap(), 0) as f32
                    }));
                    let unit = by / luma.v * evidence.columns + bx / luma.h;
                    if evidence.active.binary_search_by_key(&(unit as u32), |u| u.position).is_err() { continue; }
                    let found = forward(&cos, &forward(&cos, &samples));
                    for i in 0..64 {
                        let q = luma.quantization_table[i] as f32;
                        let stored = luma.blocks[by * luma.block_stride + bx][i] as f32 * q;
                        assert!((found[i / 8][i % 8] - stored).abs() <= q / 2. + 4., "coefficient {i} of block {bx},{by} left its bin");
                    }
                }
            }
        }
    }

    #[test]
    fn real_steps_on_the_grid_and_texture_are_not_shading() {
        // Cells of one block with steps far above the rounding of a mean.
        let cells = sample(128, 96, 3, |x, y| {
            let v = [60., 105., 150., 195.][((x / 16.) as usize * 5 + (y / 16.) as usize * 3) % 4];
            [v; 3]
        });
        assert!(cells.restore().is_none());
        let grain = sample(128, 96, 1, |x, y| [130. + 40. * ((x * 12.9898 + y * 78.233).sin() * 43758.5453).fract(); 3]);
        assert!(grain.restore().is_none());
    }

    #[test]
    fn shading_must_fill_the_picture_and_touch_its_detail() {
        let slope = |x: f64, y: f64| 90. + x / 3. + y / 2.;
        assert!(sample(128, 96, 5, |x, y| [slope(x, y); 3]).restore().is_some(), "a slope needs no edge");
        // The slope covers most of the picture, but the grain is not its edge.
        let grain = |x: f64, y: f64| 130. + 90. * ((x * 12.9898 + y * 78.233).sin() * 43758.5453).fract();
        let photo = sample(128, 96, 5, |x, y| [if y < 40. { grain(x, y) } else { slope(x, y) }; 3]);
        assert!(2 * surfaces(&photo.frame.components[0]).iter().filter(|s| **s).count() > 12 * 16);
        assert!(photo.restore().is_none());
    }

    #[test]
    fn only_the_printed_strip_keeps_its_fine_contrast() {
        // Two strips of similar contrast on shaded paper. Only one repeats.
        let rng = crate::palette::CoreSession::default();
        let grain: Vec<_> = (0..32 * 96).map(|_| 68. + 120. * rng.next_random()).collect();
        let art = sample(192, 160, 1, |x, y| {
            let paper = 90. + x / 3. + y / 2.;
            let level = if !(32. ..128.).contains(&y) {
                paper
            } else if (32. ..64.).contains(&x) {
                grain[(y as usize - 32) * 32 + x as usize - 32]
            } else if (128. ..160.).contains(&x) {
                if (x as usize / 2 + y as usize / 2).is_multiple_of(2) { 93. } else { 163. }
            } else {
                paper
            };
            [level; 3]
        });
        let evidence = find_evidence(&art.frame).expect("shaded paper with two strips");
        let marked = |left: usize| (0..48usize).filter(|&i| evidence.alternating_at(left + i % 4 * 8, 32 + i / 4 * 8)).count();
        let (grain, print) = (marked(32), marked(128));
        assert!(grain < 12 && print > 36, "of 48 blocks, {grain} grain and {print} print marked as ink");
    }

    #[test]
    fn hard_angled_print_is_distinct_from_sharpened_grain() {
        let paper = |x: f64, y: f64| 230. - x / 4. - y / 6.;
        let marked = |patch: &dyn Fn(f64, f64) -> f64| {
            let art = sample(160, 144, 1, |x, y| {
                let inside = (48. ..112.).contains(&x) && (40. ..104.).contains(&y);
                [if inside { patch(x, y) } else { paper(x, y) }; 3]
            });
            let evidence = find_evidence(&art.frame).expect("patch on shaded paper");
            (0..64).filter(|&i| evidence.alternating_at(48 + i % 8 * 8, 40 + i / 8 * 8)).count()
        };
        // At an angle, sampling one ink per pixel spreads the pattern over
        // many frequencies. A 3-4-5 rotation gives two-pixel checks.
        let print = marked(&|x, y| {
            let u = (4. * x + 3. * y) / 10.;
            let v = (4. * y - 3. * x) / 10.;
            if (u.floor() as i32 + v.floor() as i32) & 1 == 1 { 40. } else { paper(x, y) }
        });
        // A Laplacian emphasizes high frequencies in every block without
        // introducing a repeating pattern.
        let rng = crate::palette::CoreSession::default();
        let noise: Vec<_> = (0..160 * 144).map(|_| 24. * rng.next_random()).collect();
        let grain = marked(&|x, y| {
            let i = y as usize * 160 + x as usize;
            128. + 4. * noise[i] - noise[i - 1] - noise[i + 1] - noise[i - 160] - noise[i + 160]
        });
        assert!(print > 48 && grain < 16, "of 64 blocks, {print} print and {grain} grain marked as ink");
    }

    #[test]
    fn a_faint_line_on_a_slope_keeps_its_contrast() {
        let line = |x: f64, y: f64| (1.4 - (y - 40. - x * 0.3).abs()).clamp(0., 1.);
        let art = sample(160, 128, 2, |x, y| [200. - y / 3. - 22. * line(x, y); 3]);
        let restored = art.restore().expect("the slope has hidden steps");
        // Mean darkness on the line against the same columns eight rows away.
        let contrast = |pixels: &[u8]| {
            let at = |x: usize, y: usize| f64::from(pixels[4 * (y * art.width + x) + 1]);
            (8..152).map(|x| { let y = (40. + x as f64 * 0.3).round() as usize; (at(x, y - 8) + at(x, y + 8)) / 2. - at(x, y) }).sum::<f64>() / 144.
        };
        let (before, after) = (contrast(&art.decoded), contrast(&restored));
        assert!(before > 5. && after > 0.85 * before, "contrast {before} became {after}");
    }

    #[test]
    fn a_thin_diagonal_stroke_stays_whole_and_its_paper_gets_clean() {
        let paper = |x: f64, y: f64| [206. - y / 4., 218. - x / 6., 236. - (x + y) / 9.];
        let ink = [96., 40., 120.];
        let mut missed = vec![];
        for (slope, coarser) in [(1., 1), (-1., 1), (1., 2), (-1., 2)] {
            // Distance from the middle of the stroke, and position along it.
            let place = |x: f64, y: f64| {
                let (x, y) = (x - 79.6, y - 71.3);
                ((y - slope * x).abs() / 2f64.sqrt(), (x + slope * y) / 2f64.sqrt())
            };
            let art = sample(160, 144, coarser, |x, y| {
                let cover = (1. - place(x, y).0).max(0.);
                let p = paper(x, y);
                [0, 1, 2].map(|c| p[c] + (ink[c] - p[c]) * cover)
            });
            // Ink in each 8 pixel stretch, and the error of the paper beside
            // the stroke. Restoring may move the middle of a thin stroke by a
            // fraction of a pixel, so add up the ink over the whole width and
            // compare it with the paper on both sides.
            let measure = |pixels: &[u8]| {
                let mut stretches = [[(0., 0.); 2]; 16];
                let (mut squares, mut count) = (0., 0.);
                for (i, pixel) in pixels.as_chunks::<4>().0.iter().enumerate() {
                    let (x, y) = ((i % art.width) as f64, (i / art.width) as f64);
                    let (away, along) = place(x, y);
                    if along.abs() >= 64. { continue; }
                    let p = paper(x, y);
                    let toward = |v: [f64; 3]| (0..3).map(|c| (v[c] - p[c]) * (ink[c] - p[c])).sum::<f64>();
                    let part = &mut stretches[((along + 64.) / 8.) as usize];
                    if away <= 3. || (4. ..=7.).contains(&away) {
                        let (sum, n) = &mut part[usize::from(away > 3.)];
                        *sum += toward([0, 1, 2].map(|c| f64::from(pixel[c]))) / toward(ink);
                        *n += 1.;
                    }
                    if (3. ..=10.).contains(&away) {
                        squares += (0..3).map(|c| (f64::from(pixel[c]) - p[c]).powi(2)).sum::<f64>();
                        count += 3.;
                    }
                }
                (stretches.map(|[on, beside]| on.0 / on.1 - beside.0 / beside.1), f64::sqrt(squares / count))
            };
            let restored = art.restore().expect("the paper has hidden steps");
            let ((shown, before), (kept, after)) = (measure(&art.decoded), measure(&restored));
            let weakest = kept.iter().zip(shown).map(|(kept, shown)| kept / shown).fold(f64::MAX, f64::min);
            if after >= 0.8 * before || weakest <= 0.85 {
                missed.push(format!("slope {slope} at {coarser}: paper error {before:.2} became {after:.2}, weakest stretch kept {weakest:.2} of its ink"));
            }
        }
        assert!(missed.is_empty(), "stroke broken or paper still noisy:\n{}", missed.join("\n"));
    }

    #[test]
    fn intersecting_hairlines_are_clean_at_the_crossing() {
        let art = sample(161, 133, 1, |x, y| {
            if x == 71. || y == 56. { [93., 48., 120.] }
            else { [193. + x / 4., 214. - y / 6., 235. - x / 5.] }
        });
        let restored = art.restore().expect("a shaded sheet has visible JPEG steps");
        let error = |pixels: &[u8]| {
            let mut squares = 0.;
            for y in 48..64 {
                for x in 64..80 {
                    let i = 4 * (y * art.width + x);
                    for c in 0..3 {
                        squares += (f64::from(pixels[i + c]) - f64::from(art.original[i + c])).powi(2);
                    }
                }
            }
            f64::sqrt(squares / (16. * 16. * 3.))
        };
        let (before, after) = (error(&art.decoded), error(&restored));
        assert!(after < 0.8 * before, "intersection error {before} became {after}");
    }

    #[test]
    fn color_stays_on_its_side_of_an_outline() {
        // A saturated disc with a thin dark outline over a neutral shadow.
        let away = |x: f64, y: f64| (x - 66.).hypot(y - 52.);
        let art = sample(133, 117, 3, |x, y| {
            let dark = 0.6 * (-((x - 70.) / 34.).powi(2) - ((y - 90.) / 14.).powi(2)).exp();
            if away(x, y) < 31. { [70., 120. + y / 3., 224.] } else if away(x, y) < 35. { [44., 26., 92.] } else { [232. * (1. - dark) + 40. * dark; 3] }
        });
        let restored = art.restore().expect("a shaded drawing has evidence");
        // The paper and its shadow are gray, so any chroma there has leaked.
        let leak = |pixels: &[u8]| {
            let paper: Vec<_> = pixels.as_chunks::<4>().0.iter().enumerate().filter(|(i, _)| (37. ..60.).contains(&away((i % 133) as f64, (i / 133) as f64))).collect();
            (paper.iter().map(|(_, p)| super::super::component_level(**p, 1).powi(2) + super::super::component_level(**p, 2).powi(2)).sum::<f64>() / paper.len() as f64).sqrt()
        };
        let (before, after) = (leak(&art.decoded), leak(&restored));
        assert!(after < 0.55 * before, "leaked chroma {before} became {after}");
    }

    #[test]
    fn alternating_brightness_does_not_invent_saturated_colors() {
        // The stripes differ only in brightness. Their light and dark
        // pixels average to the same value at the JPEG's color resolution.
        for width in [1, 2] {
            let art = sample(152, 112, 1, |x, y| {
                let d = (x - 67.).abs().max((y - 56.).abs());
                if d <= 12. {
                    let light = ((x as usize + width / 2) / width).is_multiple_of(2);
                    [134., 128., 139.].map(|v| if light { v + 80. } else { v - 80. })
                } else if d <= 16. {
                    [44., 49., 31.]
                } else {
                    [245. - y * 0.19, 236. - x * 0.07 - y * 0.14, 237. - x * 0.18]
                }
            });
            let peak = |pixels: &[u8]| {
                let mut largest = 0;
                for y in 46..67 {
                    for x in 57..78 {
                        let at = 4 * (y * art.width + x);
                        let bgr = &pixels[at..at + 3];
                        largest = largest.max(bgr.iter().max().unwrap() - bgr.iter().min().unwrap());
                    }
                }
                largest
            };
            let before = peak(&art.decoded);
            let after = peak(&art.restore().expect("restore the frame on shaded paper"));
            assert!(after <= 2 * before, "{width}px stripes, channel spread {before} became {after}");
        }
    }

    #[test]
    fn a_line_that_differs_only_in_hue_keeps_its_color() {
        // The luma of both paints is equal, so luma cannot show where it is.
        let line = |x: f64, y: f64| (2.4 - (y - 40. - x * 0.3).abs()).clamp(0., 1.);
        let art = sample(160, 128, 2, |x, y| { let l = line(x, y); let v = 200. - y / 3.; [v, v - 20.4 * l, v + 40. * l] });
        let restored = art.restore().expect("the slope has hidden steps");
        let red = |pixels: &[u8]| (8..152).map(|x| {
            let i = 4 * ((40. + x as f64 * 0.3).round() as usize * art.width + x);
            super::super::component_level(pixels[i..i + 4].try_into().unwrap(), 2)
        }).sum::<f64>() / 144.;
        let (before, after) = (red(&art.decoded), red(&restored));
        assert!(before > 5. && after > 0.9 * before, "color {before} became {after}");
    }

    #[test]
    fn ringing_beside_an_edge_is_not_a_third_ink() {
        // The two gray inks keep chroma interpolation out of the test. The
        // luma decoder repeats an undershoot in adjacent columns of a block.
        let palette = [[60, 60, 60, 255], [195, 195, 195, 255]];
        let covers = |[left, top, size]: [f64; 3]| {
            let art = sample(96, 96, 3, |x, y| {
                let marked = (left..left + size).contains(&x) && (top..top + size).contains(&y);
                if marked { [255.; 3] } else if x < 35. + (y / 25.).floor() { [60.; 3] } else { [195.; 3] }
            });
            let luma = super::super::component_samples(&art.frame.components[0], 96, 96, art.frame.max_h, art.frame.max_v).unwrap();
            let flat = super::super::FlatEvidence::from_frame(&art.frame, &luma).expect("most blocks are flat");
            let shading = Evidence::find(&art.frame, &luma).expect("two wide surfaces");
            [None, Some(&shading)].map(|s| flat.covers_levels(96, &art.decoded, &palette, s))
        };
        assert_eq!(covers([0.; 3]), [false, true], "a nearly upright edge between two inks");
        assert_eq!(covers([12., 40., 4.]), [false, false], "a small highlight on the dark ink");
        assert_eq!(covers([65., 41., 6.]), [false, false], "a small highlight on the paper");
    }

    #[test]
    fn a_faint_highlight_beside_an_edge_exceeds_the_ink_range() {
        // The highlight is two DC steps brighter than the paper. Rounding
        // the paper and the observed block together allows only one step.
        let art = sample(96, 96, 3, |x, y| {
            if x < 32. { [60.; 3] }
            else if (34. ..38.).contains(&x) && (33. ..37.).contains(&y) { [201.; 3] }
            else { [195.; 3] }
        });
        let luma = super::super::component_samples(&art.frame.components[0], 96, 96, art.frame.max_h, art.frame.max_v).unwrap();
        let flat = super::super::FlatEvidence::from_frame(&art.frame, &luma).unwrap();
        let shading = Evidence::find(&art.frame, &luma).unwrap();
        let inks = [[60, 60, 60, 255], [195, 195, 195, 255]];
        assert!(!flat.covers_levels(96, &art.decoded, &inks, Some(&shading)));
    }

    #[test]
    fn small_and_damaged_files_and_cancellation_are_safe() {
        for (width, height) in [(1, 1), (7, 40), (17, 9), (41, 35)] {
            let art = sample(width, height, 4, |x, y| [90. + x, 100. + y, 180.]);
            if let Some(restored) = art.restore() { assert_eq!(restored.len(), art.decoded.len()); }
        }
        let mut art = sample(133, 117, 4, shadow);
        let evidence = find_evidence(&art.frame).unwrap();
        assert!(evidence.restore(art.width, art.height, &art.decoded, &AtomicBool::new(true)).is_none());
        // Entropy data can hold any sum of differences. It must not overflow.
        for (i, block) in art.frame.components[0].blocks.iter_mut().enumerate() { block[0] = if i % 2 == 0 { i32::MAX } else { i32::MIN }; }
        assert!(find_evidence(&art.frame).is_none());
    }

    #[test]
    fn mean_variance_adds_luma_and_projected_chroma_steps() {
        let mut art = sample(133, 117, 4, shadow);
        for (c, q) in art.frame.components.iter_mut().zip([24, 16, 8]) { c.quantization_table[0] = q; }
        // Steps of 3, 2 and 1 levels: 9/12 + (3.258414 * 4/12 + 2.475594 * 1/12) / 3.
        let variance = find_evidence(&art.frame).unwrap().mean_variance();
        assert!((variance - 1.180_812).abs() < 1e-5, "{variance}");
    }

    #[test]
    fn narrow_slopes_ignore_padding_outside_the_image() {
        for (w, h) in [(7, 160), (160, 7), (17, 90)] {
            let art = sample(w, h, 4, |x, y| [90. + x, 100. + y, 180.]);
            let restored = art.restore().expect("a slope can fit in a partial block");
            let relative = art.error(&restored) / art.error(&art.decoded);
            assert!(relative < 0.8, "{w}x{h} retained {relative} of the original error");
        }
    }

    #[test]
    fn a_few_quiet_bands_in_a_texture_do_not_make_it_an_illustration() {
        let art = sample(160, 96, 5, |x, y| {
            let noise = ((x * 12.9898 + y * 78.233).sin() * 43758.5453).fract();
            [if x % 40. < 16. { 90. + x / 3. + y / 2. } else { 130. + 90. * noise }; 3]
        });
        assert!(art.restore().is_none());
    }

    #[test]
    fn a_small_shaded_loop_can_have_more_outline_than_surface() {
        let art = sample(128, 128, 4, |x, y| {
            let (u, v) = ((x + 0.5) / 128. - 0.5, (y + 0.5) / 128. - 0.5);
            let radius = 0.29 + 0.07 * (4. * u.atan2(v)).sin();
            let distance = (u.hypot(v) - radius).abs();
            [if distance > 0.1 { 232. + 24. * u } else if distance > 0.075 { 12. } else { 160. + 112. * v }; 3]
        });
        let mask = surfaces(&art.frame.components[0]);
        assert!(2 * mask.iter().filter(|s| **s).count() <= mask.len());
        let recovered = art.restore().expect("edges and fills support the same drawing");
        assert!(art.error(&recovered) < art.error(&art.decoded));
    }

    #[test]
    fn a_solid_frame_does_not_turn_hatching_into_a_shaded_drawing() {
        let print = sample(112, 112, 4, |x, y| {
            let on_paper = (x - 55.5).abs().max((y - 55.5).abs()) < 42.;
            let ink = x + y > 111. && (x + y - 111.) % 4. >= 2.;
            [if !on_paper { 245. } else if ink { 50. } else { 192. }; 3]
        });
        assert!(print.restore().is_none());
    }

    #[test]
    fn a_tilted_grid_between_smooth_strips_keeps_its_cells() {
        let print = sample(192, 144, 4, |x, y| {
            let (u, v) = (x + y / 4., y - x / 4.);
            let grid = u % 8. < 1.5 || v.rem_euclid(8.) < 1.5;
            [if u % 48. >= 24. { 48. + x / 4. } else if grid { 240. } else { 160. }; 3]
        });
        assert!(print.restore().is_none());
    }

    #[test]
    fn parallel_borders_can_cross_most_of_the_blocks() {
        let art = sample(128, 128, 4, |x, y| {
            let across = (x + y / 4.) % 40.;
            [if across < 8. { 25. } else if across < 20. { 125. + y / 2. } else { 238. - x / 4. }; 3]
        });
        let y = &art.frame.components[0];
        let detailed = super::super::blocks(y).filter(|b| !is_smooth(b)).count();
        assert!(2 * detailed > y.blocks_per_line * y.blocks_per_column);
        let restored = art.restore().expect("parallel borders around shaded strips");
        assert!(art.error(&restored) < art.error(&art.decoded));
    }

    #[test]
    fn a_few_junctions_do_not_hide_the_sides_of_a_frame() {
        let art = sample(80, 80, 4, |x, y| {
            let margin = x.min(79. - x).min(79. - y);
            [if margin < 4. || y < 4. { 236. }
             else if y < 20. { 124. }
             else if margin < 8. || (x - 39.5).abs() < 2. { 33. }
             else { 190. + y / 4. }; 3]
        });
        let restored = art.restore().expect("two shaded panes in a frame");
        assert!(art.error(&restored) < art.error(&art.decoded));
    }

    #[test]
    fn strong_borders_do_not_hide_a_faint_grid_between_them() {
        let print = sample(192, 144, 4, |x, y| {
            let (u, v) = (x + y / 4., y - x / 4.);
            let grid = u % 16. < 2. || v.rem_euclid(16.) < 2.;
            [if u % 40. >= 20. { 25. + y / 4. } else if grid { 190. } else { 225. }; 3]
        });
        assert!(print.restore().is_none());
    }

    #[test]
    fn parallel_hatching_needs_both_clear_steps_and_contact_with_a_fill() {
        // The narrow bands lack clear steps. In the wider bands most
        // detail blocks have no side in common with a fill.
        for (band, pitch) in [(20., 6.), (28., 8.)] {
            let print = sample(160, 128, 4, |x, y| {
                let u = x + y / 4.;
                [if u % (2. * band) >= band { 230. - y / 4. }
                 else if u % pitch < pitch / 2. { 96. } else { 186. }; 3]
            });
            assert!(print.restore().is_none(), "band width {band}");
        }
    }

    #[test]
    fn matching_but_out_of_range_means_do_not_wrap() {
        let mut art = sample(133, 117, 4, shadow);
        for block in &mut art.frame.components[0].blocks { block[0] = i32::MAX; }
        assert!(find_evidence(&art.frame).is_none());
    }

    #[test]
    fn rising_ramp_has_a_negative_first_coefficient() {
        let cos = cosines();
        let ramp = [std::array::from_fn(|x| (x as f32 - 3.5) / 8.); 8];
        let first = forward(&cos, &forward(&cos, &ramp))[0][1];
        assert!((f64::from(first) + RAMP).abs() < 1e-4);
    }

    #[test]
    fn precise_full_resolution_shading_needs_no_recovery() {
        let mut frame = sample(133, 117, 4, shadow).frame;
        frame.components.truncate(1);
        assert!(find_evidence(&frame).is_some());
        // A precise grayscale scan can still use coarse steps for texture.
        let table = &mut frame.components[0].quantization_table;
        for i in SURFACE_TERMS { table[i] = 2; }
        assert!(find_evidence(&frame).is_none());
    }

    #[test]
    fn a_faint_pattern_that_repeats_is_not_shading() {
        let cell = |v: f64, size: f64| (v / size) as usize;
        let grid = |x: f64, y: f64| if x % 7. < 2. || y % 7. < 2. { 0. } else { 2. };
        let check = |size: f64| move |x: f64, y: f64| if (cell(x, size) + cell(y, size)) % 2 == 0 { 2. } else { 0. };
        // Strands pass over and under each other, with a dark gap beside each.
        let weave = |x: f64, y: f64| {
            let over = (cell(x, 12.) + cell(y, 12.)) % 2 == 0;
            if (if over { y } else { x }) % 12. < 4. { 0. } else if over { 1. } else { 2. }
        };
        let (small, large) = (check(12.), check(20.));
        let drawings: [(&str, usize, &dyn Fn(f64, f64) -> f64); 4] =
            [("grid", 7, &grid), ("small check", 24, &small), ("large check", 40, &large), ("weave", 24, &weave)];
        let mut mistaken = vec![];
        for coarser in [5, 8] {
            for (name, period, paint) in drawings {
                // Paints a whole number of steps from gray reach the encoder
                // unrounded, so all of the damage below comes from the JPEG
                // or from its restoration.
                let art = sample(152, 128, coarser, |x, y| [128. + f64::from(coarser) * (1. + paint(x, y)); 3]);
                let covariance = |a: &[u8], b: &[u8], dx: usize, dy: usize| {
                    let (mut n, mut sums) = (0., [0.; 3]);
                    for y in 0..art.height - dy {
                        for x in 0..art.width - dx {
                            let (a, b) = (f64::from(a[4 * (y * art.width + x) + 1]), f64::from(b[4 * ((y + dy) * art.width + x + dx) + 1]));
                            n += 1.;
                            for (sum, v) in sums.iter_mut().zip([a, b, a * b]) { *sum += v; }
                        }
                    }
                    sums[2] / n - sums[0] / n * (sums[1] / n)
                };
                // How much of the drawing's own contrast a picture still has.
                let contrast = |pixels: &[u8]| covariance(&art.original, pixels, 0, 0) / covariance(&art.original, &art.original, 0, 0);

                // One block alone could be a soft slope, but the file still
                // shows the pattern: it repeats along both axes.
                let luma = &art.frame.components[0];
                assert!(super::super::blocks(luma).all(is_smooth), "{name} at {coarser}: a block has fine detail");
                let same = covariance(&art.decoded, &art.decoded, 0, 0);
                let repeats = [(period, 0), (0, period)].map(|(dx, dy)| covariance(&art.decoded, &art.decoded, dx, dy) / same);
                let kept = contrast(&art.decoded);
                assert!(repeats.iter().all(|r| *r > 0.6) && kept > 0.45, "{name} at {coarser}: repeats {repeats:.2?}, contrast {kept:.2}");

                if let Some(restored) = art.restore() {
                    mistaken.push(format!(
                        "{name} at {coarser}: error {:.2} became {:.2}, contrast {kept:.2} became {:.2}",
                        art.error(&art.decoded), art.error(&restored), contrast(&restored),
                    ));
                }
            }
            // Light that also rises and falls, but never repeats, is shading.
            let lamp = |x: f64, y: f64, size: f64| (-(x * x + y * y) / (size * size)).exp();
            let light = sample(152, 128, coarser, |x, y| {
                [120. + 90. * lamp(x - 38., y - 40., 34.) + 60. * lamp(x - 112., y - 82., 46.); 3]
            });
            let restored = light.restore().expect("soft light is shading");
            let (before, after) = (light.error(&light.decoded), light.error(&restored));
            assert!(after < 0.8 * before, "light at {coarser}: error {before} became {after}");
        }
        assert!(mistaken.is_empty(), "taken for shading:\n{}", mistaken.join("\n"));
    }

    #[test]
    fn only_a_supported_outline_continues_across_uncertain_detail() {
        use Detail::*;
        // Two ambiguous units on a gently rising line bracketed by clear edges.
        let mut map = [Quiet; 7 * 7];
        let a = 2 * 7 + 2;
        let b = a + 8;
        map[a - 1] = Edge;
        map[a] = PossibleEdge;
        map[b] = PossibleEdge;
        map[b + 1] = Edge;
        assert!(keep_active(&map, 7, a) && keep_active(&map, 7, b));
        // A step back in the other direction no longer supports that line.
        map[b + 1] = Quiet;
        map[b - 6] = Edge;
        assert!(!keep_active(&map, 7, a) && !keep_active(&map, 7, b));
        map[b + 1] = Edge;
        map[b] = Texture;
        assert!(!keep_active(&map, 7, a) && !keep_active(&map, 7, b));
    }

    #[test]
    fn a_precise_pattern_inside_a_dark_frame_keeps_its_shading() {
        // The middle block holds a printed check the JPEG represents
        // accurately. The frame around it needs edge recovery.
        let pattern = |x: f64, y: f64| {
            let d = (x - 59.5).abs().max((y - 51.5).abs());
            let wave = |t: f64| ((t + 0.5) * std::f64::consts::FRAC_PI_4).cos();
            let shade = if d < 4. { 128. + 48. * wave(x) * wave(y) } else if d < 10. { 32. } else { 236. - x / 4. };
            [shade; 3]
        };
        for coarser in [1, 2] {
            let mut art = sample(128, 112, coarser, pattern);
            for grayscale in [false, true] {
                if grayscale { art.discard_neutral_chroma(); }
                let restored = art.restore().expect("restore the surrounding border");
                for y in 48..56 {
                    for x in 56..64 {
                        let i = 4 * (y * art.width + x);
                        assert!(art.decoded[i].abs_diff(art.original[i]) <= 1);
                        assert!(restored[i].abs_diff(art.original[i]) <= 1,
                            "ink changed at {x},{y}, quantizer scale {coarser}, grayscale {grayscale}");
                    }
                }
            }
        }
    }

    #[test]
    fn both_edges_of_a_curved_stripe_recover_at_full_resolution() {
        // The middle stripe can be two blocks from the paper. Keep the
        // brightness samples and drop the neutral chroma to model a gray scan.
        for rise in [-0.125, 0., 0.125] {
            let distance = |x: f64, y: f64| (y - 60. - rise * (x - 80.) - 5. * (x / 20.).sin()).abs();
            let mut art = sample(160, 128, 3, |x, y| {
                let d = distance(x, y);
                [if d < 3. { 36. } else if d < 12. { 230. } else { 102. + y / 4. }; 3]
            });
            art.discard_neutral_chroma();
            let error = |pixels: &[u8]| {
                pixels.chunks_exact(4).enumerate()
                    .filter(|(i, _)| distance((i % art.width) as f64, (i / art.width) as f64) < 7.)
                    .map(|(i, p)| f64::from(p[0].abs_diff(art.original[4 * i])).powi(2))
                    .sum::<f64>().sqrt()
            };
            let (before, after) = (error(&art.decoded), error(&art.restore().unwrap()));
            assert!(after < 0.8 * before, "rise {rise}, stripe error {before} became {after}");
        }
    }

    #[test]
    fn curved_outlines_do_not_keep_isolated_blocks_of_noise() {
        let art = sample(160, 144, 2, |x, y| {
            let r = (x - 79.).hypot(y - 71.);
            if r > 55. { return [240.; 3]; }
            if r > 51. { return [60., 35., 112.]; }
            if r > 41. { return [70. + x / 2., 80. + y / 3., 208.]; }
            if r > 38. { return [221., 237., 229.]; }
            if r > 32. { return [64., 42., 89.]; }
            [111., 153. + y / 2., 234.]
        });
        // A single missed patch along the trim hardly changes the whole
        // picture's score. Compare the worst unit at this sampling scale.
        let worst = |pixels: &[u8]| {
            let mut max = 0f64;
            for y in (0..art.height).step_by(16) {
                for x in (0..art.width).step_by(16) {
                    let mut squares = 0.;
                    for row in y..y + 16 {
                        let at = 4 * (row * art.width + x);
                        let errors = pixels[at..at + 64].iter().zip(&art.original[at..]);
                        squares += errors.map(|(a, b)| f64::from(a.abs_diff(*b)).powi(2)).sum::<f64>();
                    }
                    max = max.max(squares);
                }
            }
            (max / (3. * 16. * 16.)).sqrt()
        };
        let (before, after) = (worst(&art.decoded), worst(&art.restore().unwrap()));
        assert!(after < 0.75 * before, "worst unit error {before} became {after}");
    }
}
