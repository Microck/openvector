//! Estimate a local paint dictionary and its active shared boundaries together.
use crate::region_data::{Raster, palette_from_byte_colors};
use std::collections::BTreeMap;
#[path = "jpeg-edges.rs"]
pub(crate) mod jpeg_edges;

type Ink = [u8; 4];
type Vector = [f64; 4];

#[derive(Default)]
struct Region {
    diagonal: f64,
    source: Vector,
    gram: BTreeMap<usize, f64>,
    border: BTreeMap<usize, usize>,
    /// Error that sharing an ink with each neighbor adds along their border.
    losses: BTreeMap<usize, f64>,
}

fn inner(a: Vector, b: Vector) -> f64 {
    (0..3)
        .map(|c| a[c] * b[c] + (a[c] - a[3]) * (b[c] - b[3]))
        .sum()
}
fn residual(a: Vector, b: Vector) -> Vector {
    std::array::from_fn(|i| a[i] - b[i])
}
fn quantize(p: Vector) -> Ink {
    let alpha = p[3].round().clamp(0., 255.);
    std::array::from_fn(|i| {
        if i == 3 {
            alpha as u8
        } else {
            p[i].round().clamp(0., alpha) as u8
        }
    })
}
/// Whether a sample in a thin place is a blend of its neighbors and not a mark. The
/// color turns back beyond a mark. Beyond a blend it keeps going, so the sample
/// shows coverage and not a paint. A change of one level is only rounding.
pub(crate) fn is_blend(r: Raster<'_>, p: usize) -> bool {
    let color = |p: usize| -> Vector { std::array::from_fn(|c| f64::from(r.bgra[4 * p + c])) };
    let rounding = inner([1., 1., 1., 0.], [1., 1., 1., 0.]);
    [(1, p % r.width, r.width), (r.width, p / r.width, r.height)].into_iter().any(|(stride, at, end)| {
        if at == 0 || at + 1 == end {
            return false;
        }
        let steps = [residual(color(p), color(p - stride)), residual(color(p + stride), color(p))];
        inner(steps[0], steps[1]) > 0. && steps.iter().all(|&s| inner(s, s) > rounding)
    })
}
/// Whether a pixel's four edge-neighbors all belong to its own region.
fn is_interior(r: Raster<'_>, labels: &[i32], p: usize) -> bool {
    let (x, y) = (p % r.width, p / r.width);
    let label = labels[p];
    (x == 0 || labels[p - 1] == label)
        && (x + 1 == r.width || labels[p + 1] == label)
        && (y == 0 || labels[p - r.width] == label)
        && (y + 1 == r.height || labels[p + r.width] == label)
}
/// Fit neighboring area fractions in units of 1/256, conserving total coverage.
fn observed_fractions(terms: &mut [(usize, f64)], centers: &[Vector], target: Vector, noise: f64) {
    if terms.len() == 1 {
        return;
    }
    let mut prior = [0.; 9];
    let mut error = target.map(|x| -x);
    for (i, &(k, w)) in terms.iter().enumerate() {
        prior[i] = w;
        for c in 0..4 {
            error[c] += w * centers[k][c];
        }
    }
    let mut previous_loss = inner(error, error);
    loop {
        let mut best = (0., 0, 0, 0.);
        for i in 0..terms.len() - 1 {
            let (a, wa) = terms[i];
            for j in i + 1..terms.len() {
                let (b, wb) = terms[j];
                let direction = residual(centers[a], centers[b]);
                let slope = inner(direction, error)
                    + noise * ((wa - prior[i]) / prior[i] - (wb - prior[j]) / prior[j]);
                let curvature =
                    inner(direction, direction) + noise * (1. / prior[i] + 1. / prior[j]);
                let step = ((-256. * slope / curvature).round() / 256.).clamp(-wa, wb);
                let gain = -step * (2. * slope + step * curvature);
                if gain > best.0 && step != 0. {
                    best = (gain, i, j, step);
                }
            }
        }
        let (_, i, j, step) = best;
        if step == 0. {
            break;
        }
        terms[i].1 += step;
        terms[j].1 -= step;
        if terms.len() == 2 {
            break;
        }
        // Recompute the objective from the discrete state. Rounded half-step
        // ties must not oscillate between equivalent area assignments.
        error = target.map(|v| -v);
        let mut penalty = 0.;
        for (k, &(face, w)) in terms.iter().enumerate() {
            penalty += noise * (w - prior[k]).powi(2) / prior[k];
            for c in 0..4 {
                error[c] += w * centers[face][c];
            }
        }
        let loss = inner(error, error) + penalty;
        if loss >= previous_loss {
            terms[i].1 -= step;
            terms[j].1 += step;
            break;
        }
        previous_loss = loss;
    }
}

/// Position and color moments of the samples that show one paint.
#[derive(Clone, Copy, Default)]
struct Ramp {
    n: f64,
    position: [f64; 2],
    color: Vector,
    /// Summed squares about the mean position: xx, xy and yy.
    spread: [f64; 3],
    slope: [Vector; 2],
    scatter: f64,
}

impl Ramp {
    fn join(self, other: Self) -> Self {
        if self.n == 0. || other.n == 0. {
            return if self.n == 0. { other } else { self };
        }
        let n = self.n + other.n;
        let weight = self.n * other.n / n;
        let [dx, dy] = std::array::from_fn(|i| other.position[i] - self.position[i]);
        let color = residual(other.color, self.color);
        let spread = [dx * dx, dx * dy, dy * dy];
        Self {
            n,
            position: [self.position[0] + dx * other.n / n, self.position[1] + dy * other.n / n],
            color: std::array::from_fn(|c| self.color[c] + color[c] * other.n / n),
            spread: std::array::from_fn(|i| self.spread[i] + other.spread[i] + weight * spread[i]),
            slope: [(0, dx), (1, dy)].map(|(i, d)| {
                std::array::from_fn(|c| self.slope[i][c] + other.slope[i][c] + weight * d * color[c])
            }),
            scatter: self.scatter + other.scatter + weight * inner(color, color),
        }
    }

    fn plane_determinant(&self) -> Option<f64> {
        let [xx, xy, yy] = self.spread;
        let determinant = xx * yy - xy * xy;
        (determinant > xx * yy * 1e-9).then_some(determinant)
    }

    /// Samples along a single line cannot predict the paint off that line.
    fn plane(&self) -> Option<impl Fn([f64; 2]) -> Vector> {
        let determinant = self.plane_determinant()?;
        let [xx, xy, yy] = self.spread;
        let [u, v] = self.slope;
        Some(move |[x, y]: [f64; 2]| {
            let (x, y) = (x - self.position[0], y - self.position[1]);
            std::array::from_fn(|k| {
                self.color[k] + ((yy * x - xy * y) * u[k] + (xx * y - xy * x) * v[k]) / determinant
            })
        })
    }

    /// The squared error that the best linear ramp leaves.
    fn error(&self) -> f64 {
        let [xx, xy, yy] = self.spread;
        let [u, v] = self.slope;
        let explained = if let Some(determinant) = self.plane_determinant() {
            (yy * inner(u, u) - 2. * xy * inner(u, v) + xx * inner(v, v)) / determinant
        } else if xx + yy > 0. {
            // All samples lie on one line.
            (inner(u, u) + inner(v, v)) / (xx + yy)
        } else {
            0.
        };
        (self.scatter - explained).max(0.)
    }
}

/// Estimate the error that sharing one ink would add for each pair of neighbors.
/// They would become one region with one ramp. Two ramps can share a mean color
/// and still run in different directions or meet at a step.
fn ramp_losses(
    r: Raster<'_>,
    labels: &[i32],
    interior: &[bool],
    counts: &[usize],
) -> BTreeMap<(usize, usize), f64> {
    let color = |p: usize| -> Vector { std::array::from_fn(|c| f64::from(r.bgra[4 * p + c])) };
    let mut ramps = vec![Ramp::default(); counts.len()];
    let mut losses = BTreeMap::new();
    for (p, &label) in labels.iter().enumerate() {
        let k = label as usize;
        let (x, y) = (p % r.width, p / r.width);
        for (stride, inside) in [(1, x + 1 < r.width), (r.width, y + 1 < r.height)] {
            if inside && labels[p + stride] != label {
                let other = labels[p + stride] as usize;
                losses.insert((k.min(other), k.max(other)), 0.);
            }
        }
        if interior[p] || counts[k] == 0 && !is_blend(r, p) {
            let sample = Ramp { n: 1., position: [x as f64, y as f64], color: color(p), ..Default::default() };
            ramps[k] = ramps[k].join(sample);
        }
    }
    for (&(a, b), lost) in &mut losses {
        let (a, b) = (ramps[a], ramps[b]);
        if a.n == 0. || b.n == 0. {
            continue;
        }
        let both = a.join(b);
        let means = residual(b.color, a.color);
        // The ink error already charges a difference in mean color.
        let charged = a.n * b.n / both.n * inner(means, means);
        *lost = (both.error() - a.error() - b.error() - charged).max(0.);
    }
    losses
}

pub(super) fn fit(
    r: Raster<'_>,
    labels: &[i32],
    lines: &BTreeMap<usize, Vector>,
    seeds: Option<&[f32]>,
    noise_limit: Option<f64>,
) -> (Vec<f32>, Vec<i32>) {
    let n = labels.iter().copied().max().unwrap_or(0) as usize + 1;
    let mut regions: Vec<Region> = (0..n).map(|_| Region::default()).collect();
    // Estimate observation noise on pixels whose four edge-neighbors agree.
    // This variance weights the footprint prior when neighboring paints overlap.
    let interior: Vec<bool> = (0..labels.len()).map(|p| is_interior(r, labels, p)).collect();
    let mut counts = vec![0usize; n];
    let mut centers = vec![[0.; 4]; n];
    let mut all_count = vec![0usize; n];
    let mut all = vec![[0.; 4]; n];
    let mut squares = 0.;
    for (p, &label) in labels.iter().enumerate() {
        let k = label as usize;
        let v = std::array::from_fn(|c| f64::from(r.bgra[p * 4 + c]));
        all_count[k] += 1;
        for c in 0..4 {
            all[k][c] += v[c];
        }
        if interior[p] {
            counts[k] += 1;
            squares += inner(v, v);
            for c in 0..4 {
                centers[k][c] += v[c];
            }
        }
    }
    let mut samples = 0;
    for k in 0..n {
        if counts[k] > 0 {
            centers[k] = centers[k].map(|c| c / counts[k] as f64);
            squares -= counts[k] as f64 * inner(centers[k], centers[k]);
            samples += counts[k] - 1;
        } else if all_count[k] > 0 {
            centers[k] = lines.get(&k).copied().unwrap_or_else(|| all[k].map(|c| c / all_count[k] as f64));
        }
    }
    let noise = squares.max(0.) / samples.max(1) as f64 + 6. / 12.;
    let mut power = 0.;
    let mut information = 0.;
    for (pixel, &id) in labels.iter().enumerate() {
        let x = pixel % r.width;
        let y = pixel / r.width;
        let id = id as usize;
        let target: Vector = std::array::from_fn(|c| r.bgra[4 * pixel + c] as f64);

        for next in [
            (x + 1 < r.width).then_some(pixel + 1),
            (y + 1 < r.height).then_some(pixel + r.width),
        ]
        .into_iter()
        .flatten()
        {
            let other = labels[next] as usize;
            if id != other {
                *regions[id].border.entry(other).or_default() += 1;
                *regions[other].border.entry(id).or_default() += 1;
            }
        }
        let mut terms = [(id, 0.); 9];
        let mut len = 1;
        // Integrate the bilinear indicator of each region over the pixel.
        // A single set of weights describes both paints on a shared edge.
        for (dy, wy) in [(-1, 1.), (0, 6.), (1, 1.)] {
            let row = y.saturating_add_signed(dy).min(r.height - 1) * r.width;
            for (dx, wx) in [(-1, 1.), (0, 6.), (1, 1.)] {
                let other = labels[row + x.saturating_add_signed(dx).min(r.width - 1)] as usize;
                let j = terms[..len]
                    .iter()
                    .position(|(k, _)| *k == other)
                    .unwrap_or(len);
                if j == len {
                    terms[j] = (other, 0.);
                    len += 1;
                }
                terms[j].1 += wx * wy / 64.;
            }
        }
        observed_fractions(&mut terms[..len], &centers, target, noise);
        information += 1.;
        power += inner(target, target);
        for &(a, wa) in &terms[..len] {
            let region = &mut regions[a];
            region.diagonal += wa * wa;
            for c in 0..4 {
                region.source[c] += wa * target[c];
            }
            for &(b, wb) in &terms[..len] {
                if a != b {
                    *region.gram.entry(b).or_default() += wa * wb;
                }
            }
        }
    }
    for ((a, b), lost) in ramp_losses(r, labels, &interior, &counts) {
        regions[a].losses.insert(b, lost);
        regions[b].losses.insert(a, lost);
    }
    let seeds = seeds
        .unwrap_or_default()
        .chunks_exact(4)
        .map(|c| quantize(std::array::from_fn(|j| 255. * f64::from(c[j]))))
        .collect::<Vec<_>>();
    let mut inks: Vec<Ink> = regions
        .iter()
        .map(|r| {
            let norm = r.diagonal + r.gram.values().sum::<f64>();
            if norm == 0. {
                [0; 4]
            } else {
                quantize(r.source.map(|v| v / norm))
            }
        })
        .collect();
    let mut refs = BTreeMap::<Ink, usize>::new();
    for (i, r) in regions.iter().enumerate() {
        if r.diagonal > 0. {
            *refs.entry(inks[i]).or_default() += 1;
        }
    }
    let conditional = |i: usize, inks: &[Ink]| {
        let r = &regions[i];
        let mut rhs = r.source;
        for (&j, &gram) in &r.gram {
            for c in 0..4 {
                rhs[c] -= gram * f64::from(inks[j][c]);
            }
        }
        rhs.map(|v| v / r.diagonal)
    };
    let mut error = power;
    for (i, r) in regions.iter().enumerate() {
        if r.diagonal == 0. {
            continue;
        }
        let ink = inks[i].map(f64::from);
        let rhs = conditional(i, &inks);
        error += r.diagonal * inner(ink, ink)
            - inner(
                ink,
                std::array::from_fn(|c| r.source[c] + r.diagonal * rhs[c]),
            );
    }
    // A single ink cannot show a gradient. Counting the whole slope as
    // noise would make it too cheap to erase narrow marks elsewhere.
    let variance = error.max(0.) / (6. * information);
    let variance = noise_limit.map_or(variance, |limit| variance.min(limit));
    // Likelihood cost of an extra bit under the measured reconstruction noise.
    let bit_cost = 2. * std::f64::consts::LN_2 * (variance + 1. / 12.);
    loop {
        let mut changes = 0;
        for (i, r) in regions.iter().enumerate() {
            if r.diagonal == 0. {
                continue;
            }
            let old = inks[i];
            let desired = conditional(i, &inks);
            let mut borders_by_ink = BTreeMap::<Ink, (usize, f64)>::new();
            for (&neighbor, &length) in &r.border {
                let (border, lost) = borders_by_ink.entry(inks[neighbor]).or_default();
                *border += length;
                *lost += r.losses[&neighbor];
            }
            let border_length = borders_by_ink.values().map(|(length, _)| length).sum::<usize>();
            let cost = |ink: Ink| {
                let v = residual(ink.map(f64::from), desired);
                let uses = refs.get(&ink).copied().unwrap_or_default() - usize::from(ink == old);
                let (joined, lost) = borders_by_ink.get(&ink).copied().unwrap_or_default();
                let outline = border_length - joined;
                // A new BGRA paint is four bytes. A grid boundary step has four directions.
                r.diagonal * inner(v, v) + lost
                    + bit_cost * (32 * usize::from(uses == 0) + 2 * outline) as f64
            };
            let mut best = (cost(old), old);
            // Two paints of one mean color need two inks, so also try the next blue levels.
            let beside = |blue: f64| quantize([desired[0] + blue, desired[1], desired[2], desired[3]]);
            for candidate in [0., 1., -1.]
                .map(beside)
                .into_iter()
                .chain(r.border.keys().map(|&j| inks[j]))
                .chain(seeds.iter().copied())
            {
                if candidate == old {
                    continue;
                }
                let loss = cost(candidate);
                if loss < best.0 {
                    best = (loss, candidate);
                }
            }
            if best.1 != old {
                let uses = refs.get_mut(&old).unwrap();
                *uses -= 1;
                if *uses == 0 {
                    refs.remove(&old);
                }
                *refs.entry(best.1).or_default() += 1;
                inks[i] = best.1;
                changes += 1;
            }
        }
        if changes == 0 {
            break;
        }
    }
    let (palette, ids) = palette_from_byte_colors(&inks);
    (palette, labels.iter().map(|&i| ids[i as usize]).collect())
}

/// How far a sample is from the mixtures that hold some of all three paints, and how
/// much of each paint the nearest one holds.
fn blend(v: Vector, [a, b, c]: [Vector; 3]) -> (f64, [f64; 3]) {
    let (ab, ac, off) = (residual(b, a), residual(c, a), residual(v, a));
    let (bb, bc, cc) = (inner(ab, ab), inner(ab, ac), inner(ac, ac));
    let (vb, vc) = (inner(off, ab), inner(off, ac));
    let area = bb * cc - bc * bc;
    let (s, t) = ((vb * cc - vc * bc) / area, (vc * bb - vb * bc) / area);
    // Paints of one line have no area. The mixtures of two cover them, and the sides.
    if !(s > 0. && t > 0. && s + t < 1.) {
        return (f64::INFINITY, [0.; 3]);
    }
    let rem = std::array::from_fn(|i| off[i] - s * ab[i] - t * ac[i]);
    (inner(rem, rem), [1. - s - t, s, t])
}

/// The nearest mixture of two or three paints to a sample: its error, and how much it
/// holds of each. The last number of each paint is the most that a sample can hold of it.
fn nearest_mixture(v: Vector, paints: &[(usize, Vector, f64)]) -> (f64, Vec<(usize, f64)>) {
    let mut best = (f64::INFINITY, [(0, 0.); 3], 0);
    for (i, a) in paints.iter().enumerate() {
        for (j, b) in paints.iter().enumerate().skip(i + 1) {
            let axis = residual(b.1, a.1);
            if inner(axis, axis) > 0. && a.2 + b.2 >= 1. {
                let share = pair_share(v, b.1, a.1).min(b.2).max(1. - a.2);
                let off = residual(v, a.1);
                let rem = std::array::from_fn(|c| off[c] - share * axis[c]);
                let e = inner(rem, rem);
                if e < best.0 {
                    best = (e, [(a.0, 1. - share), (b.0, share), (0, 0.)], 2);
                }
            }
            for c in &paints[j + 1..] {
                let (e, shares) = blend(v, [a.1, b.1, c.1]);
                if e < best.0 && shares.iter().zip([a, b, c]).all(|(&s, n)| s <= n.2) {
                    best = (e, [(a.0, shares[0]), (b.0, shares[1]), (c.0, shares[2])], 3);
                }
            }
        }
    }
    let (error, shares, count) = best;
    (error, shares[..count].to_vec())
}

/// What the samples miss, without a shift of up to one level that `size` of them share.
/// Paints and samples are bytes, and a partly clear sample is rounded once more when its
/// alpha is applied. So that much is no sign of another paint.
fn beyond_rounding(error: f64, missed: Vector, size: f64) -> f64 {
    let mean = missed.map(|v| v / size.max(1.));
    let shift = mean.map(|v| v.clamp(-1., 1.));
    (error + size * (inner(shift, shift) - 2. * inner(mean, shift))).max(0.)
}

/// Whether the regions along the sides of one sample show just these paints there. Each
/// must show its paint beside the sample and still go on behind that. A soft edge covers
/// part of the next sample too, so there a near match to a mixture is no rounded coverage.
fn is_between(r: Raster<'_>, labels: &[i32], p: usize, inks: &[Vector]) -> bool {
    let shows = |q: usize, ink: &Vector| {
        (0..4).all(|c| (f64::from(r.bgra[4 * q + c]) - ink[c]).abs() <= 1.)
    };
    beside_edges(p, r.width, labels.len()).filter(|&q| labels[q] != labels[p]).all(|q| {
        // Two samples on, in the same direction, unless the image ends there.
        let next = beside_edges(q, r.width, labels.len()).find(|&n| n + p == 2 * q);
        inks.iter().any(|ink| shows(q, ink)) && next.is_none_or(|n| labels[n] == labels[q])
    })
}

/// How much of the paint `of` the nearest mixture with `with` holds.
fn pair_share(v: Vector, of: Vector, with: Vector) -> f64 {
    let axis = residual(of, with);
    (inner(residual(v, with), axis) / inner(axis, axis)).clamp(0., 1.)
}

/// The paint that a sample inside a region shows. A dot of one sample is not the region's
/// paint: it is further from each sample around it than those are from each other, corners
/// included. Their middle value is the paint then, as one or two of them can lie on an edge.
/// Along a thin line the next sample is just like it, so a line keeps its paint.
fn shown_paint(r: Raster<'_>, p: usize) -> Vector {
    let color = |p: usize| -> Vector { std::array::from_fn(|c| f64::from(r.bgra[4 * p + c])) };
    let (x, y, own) = (p % r.width, p / r.width, color(p));
    let (mut ring, mut count, mut nearest) = ([[0.; 8]; 4], 0, f64::INFINITY);
    let (mut low, mut high) = ([255.; 4], [0.; 4]);
    for row in y.saturating_sub(1)..=(y + 1).min(r.height - 1) {
        for col in x.saturating_sub(1)..=(x + 1).min(r.width - 1) {
            if (col, row) != (x, y) {
                let v = color(row * r.width + col);
                if v == own {
                    return own;
                }
                let apart = residual(v, own);
                nearest = nearest.min(inner(apart, apart));
                for c in 0..4 {
                    ring[c][count] = v[c];
                    low[c] = v[c].min(low[c]);
                    high[c] = v[c].max(high[c]);
                }
                count += 1;
            }
        }
    }
    let spread = residual(high, low);
    if count == 0 || nearest <= inner(spread, spread) {
        return own;
    }
    ring.map(|mut values| {
        values[..count].sort_unstable_by(f64::total_cmp);
        values[count / 2]
    })
}

/// A region's samples beside a pixel that no other region touches.
fn interior_beside<'a>(
    r: Raster<'a>,
    interior: &'a [Option<usize>],
    k: usize,
    p: usize,
) -> impl Iterator<Item = Vector> + 'a {
    let (x, y) = (p % r.width, p / r.width);
    // A region next to the pixel has its first interior sample two steps away.
    (y.saturating_sub(2)..=(y + 2).min(r.height - 1))
        .flat_map(move |row| {
            (x.saturating_sub(2)..=(x + 2).min(r.width - 1)).map(move |col| row * r.width + col)
        })
        .filter(move |&q| interior[q] == Some(k))
        .map(move |q| shown_paint(r, q))
}

/// The paint of a region beside a pixel. A ramp's mean can be far from its color there.
fn paint_beside(r: Raster<'_>, interior: &[Option<usize>], mean: Vector, k: usize, p: usize) -> Vector {
    let mut total = [0.; 4];
    let mut count = 0.;
    for v in interior_beside(r, interior, k, p) {
        for c in 0..4 {
            total[c] += v[c];
        }
        count += 1.;
    }
    if count > 0. { total.map(|v| v / count) } else { mean }
}

/// The up to four samples that share a side with one.
fn beside_edges(p: usize, width: usize, len: usize) -> impl Iterator<Item = usize> {
    let x = p % width;
    [
        (x > 0).then(|| p - 1),
        (x + 1 < width).then(|| p + 1),
        (p >= width).then(|| p - width),
        (p + width < len).then(|| p + width),
    ]
    .into_iter()
    .flatten()
}

/// The samples of a set from which no path of equal labels leads over shared sides to a
/// sample outside it.
fn loose_samples(samples: &[usize], labels: &[i32], width: usize) -> Vec<usize> {
    let mut left: std::collections::BTreeSet<usize> = samples.iter().copied().collect();
    let same = |p: usize| beside_edges(p, width, labels.len()).filter(move |&q| labels[q] == labels[p]);
    let mut joined: Vec<usize> =
        samples.iter().copied().filter(|&p| same(p).any(|q| !left.contains(&q))).collect();
    joined.iter().for_each(|p| {
        left.remove(p);
    });
    while let Some(p) = joined.pop() {
        joined.extend(same(p).filter(|q| left.remove(q)));
    }
    left.into_iter().collect()
}

/// Cut the plain edge off other regions. The samples of an edge between two other paints can
/// look like the partly covered samples of a thin outline that starts there, and then both
/// are one region, too mixed to be an edge and tinted by it.
#[allow(clippy::too_many_arguments)]
fn cut_edges(
    r: Raster<'_>,
    labels: &mut [i32],
    pts: &mut [Vec<usize>],
    interior: &[Option<usize>],
    mean: &mut [Vector],
    lines: &Inks,
    held: &mut BTreeMap<usize, Vec<(usize, f64)>>,
    sides: &mut BTreeMap<usize, [Vector; 2]>,
) {
    let color = |p: usize| -> Vector { std::array::from_fn(|c| f64::from(r.bgra[4 * p + c])) };
    // The paints of the drawing: colors that fill a sample and the four beside it. A partly
    // covered sample next to four more of its exact color is rare.
    let ink = |p: usize| &r.bgra[4 * p..4 * p + 4];
    let solid: std::collections::BTreeSet<&[u8]> = (0..labels.len())
        .filter(|&p| beside_edges(p, r.width, labels.len()).all(|q| ink(q) == ink(p)))
        .map(ink)
        .collect();
    for k in 0..pts.len() {
        if pts[k].is_empty() || lines.contains_key(&k) {
            continue;
        }
        // Two other regions lie on opposite sides of an edge sample, and it is a mixture of
        // the samples there, but for rounding. Both must show a paint of the drawing, or a
        // stripe with soft sides would count. The first is the one it holds most of.
        let mixture = |p: usize, [a, b]: [usize; 2]| {
            let (v, from, to) = (color(p), color(a), color(b));
            let share = pair_share(v, to, from);
            let near = (0..4).all(|c| (v[c] - from[c] - share * (to[c] - from[c])).abs() <= 1.);
            (near && share > 0. && share < 1.).then_some(if share < 0.5 { [a, b] } else { [b, a] })
        };
        let mut edge = BTreeMap::<usize, [usize; 2]>::new();
        for step in [1, r.width] {
            let outside = |p: usize| labels[p] as usize != k;
            let beside = |p: usize| {
                let inside = if step == 1 {
                    !p.is_multiple_of(r.width) && !(p + 1).is_multiple_of(r.width)
                } else {
                    p >= step && p + step < labels.len()
                };
                inside.then(|| [p - step, p + step])
            };
            let mut queue = Vec::new();
            for &p in &pts[k] {
                let pair = beside(p)
                    .filter(|&[a, b]| outside(a) && outside(b) && labels[a] != labels[b])
                    .filter(|pair| pair.iter().all(|&q| solid.contains(ink(q))))
                    .and_then(|pair| mixture(p, pair));
                if let Some(pair) = pair {
                    edge.entry(p).or_insert(pair);
                    queue.push(p);
                }
            }
            // The edge goes on where the rest of the region lies on one side of it, as long
            // as the other side stays the same. A sample inside the region shows its paint, so
            // what lies beside that one is the region's own edge.
            while let Some(p) = queue.pop() {
                let along = beside_edges(p, r.width, labels.len()).filter(|q| q.abs_diff(p) != step);
                for q in along.filter(|&q| !outside(q)) {
                    let goes_on = beside(p).zip(beside(q)).is_some_and(|(from, to)| {
                        let same = [0, 1].map(|i| outside(to[i]) && labels[from[i]] == labels[to[i]]);
                        let own = |i: usize| !outside(to[i]) && interior[to[i]].is_none();
                        same[0] && (same[1] || own(1)) || same[1] && own(0)
                    });
                    if let Some(pair) = mixture(q, edge[&p]).filter(|_| goes_on && !edge.contains_key(&q)) {
                        edge.insert(q, pair);
                        queue.push(q);
                    }
                }
            }
        }
        if edge.is_empty() {
            continue;
        }
        // An outline that is itself a mixture of the paints beside it shows that color
        // elsewhere too. The edge must differ from the rest by more than its outline costs, or
        // from one flat color if there is no rest.
        let left: Vec<usize> = pts[k].iter().copied().filter(|p| !edge.contains_key(p)).collect();
        // A sample that is itself a mixture does not show its paint.
        let average = |samples: &mut dyn Iterator<Item = usize>, held: &BTreeMap<_, _>| {
            let (mut sum, mut count) = ([0.; 4], 0.);
            for v in samples.filter(|p| !held.contains_key(p)).map(color) {
                sum = std::array::from_fn(|c| sum[c] + v[c]);
                count += 1.;
            }
            (count > 0.).then(|| sum.map(|v| v / count))
        };
        let rest_paint = average(&mut left.iter().copied(), held).unwrap_or(mean[k]);
        let size = edge.len() as f64;
        // One level is only rounding, as between the steps of a slow ramp.
        let apart: f64 = edge
            .keys()
            .map(|&p| residual(color(p), paint_beside(r, interior, rest_paint, k, p)))
            .map(|off| off.map(|v| (v.abs() - 1.).max(0.)))
            .map(|off| inner(off, off))
            .sum();
        let border = edge
            .keys()
            .flat_map(|&p| beside_edges(p, r.width, labels.len()))
            .filter(|q| !edge.contains_key(q))
            .count();
        if 3. * size * libm::log2(2. * apart / size + 1.) <= 32. + border as f64 {
            continue;
        }
        // An outline shows more of its paint than an edge does. If the rest is the paler part,
        // the edge holds the best samples of a thin stroke, and the stroke must keep them.
        let paler = |(&p, &[a, b]): (&usize, &[usize; 2])| {
            let mixed = |v: Vector| {
                let [a, b] = [a, b].map(|q| residual(v, color(q))).map(|d| inner(d, d));
                a.min(b)
            };
            let between = self::rest(rest_paint, color(a), color(b)).0 <= 4.;
            (if between { mixed(rest_paint) } else { 0. }) - mixed(color(p))
        };
        if !left.is_empty() && edge.iter().map(paler).sum::<f64>() >= 0. {
            continue;
        }
        // A cut across a line would break it.
        if pieces(&left, r.width, labels.len()) > pieces(&pts[k], r.width, labels.len()) {
            continue;
        }
        for (p, [near, far]) in edge {
            let [j, other] = [near, far].map(|q| labels[q] as usize);
            let share = pair_share(color(p), color(near), color(far));
            labels[p] = j as i32;
            pts[j].push(p);
            sides.insert(p, [color(near), color(far)]);
            held.insert(p, vec![(j, share), (other, 1. - share)]);
        }
        if let Some(paint) = average(&mut left.iter().copied(), held) {
            mean[k] = paint;
        }
        pts[k] = left;
    }
}

/// How many pieces a set of samples falls into, over shared sides.
fn pieces(samples: &[usize], width: usize, len: usize) -> usize {
    let mut left: std::collections::BTreeSet<usize> = samples.iter().copied().collect();
    let mut count = 0;
    while let Some(p) = left.pop_first() {
        count += 1;
        let mut queue = vec![p];
        while let Some(p) = queue.pop() {
            queue.extend(beside_edges(p, width, len).filter(|q| left.remove(q)));
        }
    }
    count
}

/// Remove the thin regions that are the end of a paint. Where three paints meet, a
/// sample can hold all of them. A paint that ends in a thin wedge holds less of each
/// sample the further it is from the region of that paint. So a sample can hold a paint
/// that it touches, or no more of it than its neighbors hold together.
fn remove_wedges(
    r: Raster<'_>,
    labels: &mut [i32],
    pts: &mut [Vec<usize>],
    paint: &impl Fn(usize, usize) -> Vector,
    marks: &BTreeMap<usize, f64>,
    held: &mut BTreeMap<usize, Vec<(usize, f64)>>,
    sides: &mut BTreeMap<usize, [Vector; 2]>,
) {
    let color = |p: usize| -> Vector { std::array::from_fn(|c| f64::from(r.bgra[4 * p + c])) };
    let around = |p: usize| {
        let (x, y) = (p % r.width, p / r.width);
        (y.saturating_sub(1)..=(y + 1).min(r.height - 1)).flat_map(move |row| {
            (x.saturating_sub(1)..=(x + 1).min(r.width - 1))
                .map(move |col| row * r.width + col)
                .filter(move |&q| q != p)
        })
    };
    let mut open: Vec<usize> = (0..pts.len())
        .filter(|&k| !pts[k].is_empty() && pts[k].iter().all(|&p| !is_interior(r, labels, p)))
        .collect();
    open.sort_unstable_by_key(|&k| std::cmp::Reverse((pts[k].len(), k)));
    let mut waiting: std::collections::BTreeSet<usize> = open.iter().copied().collect();
    let thin = waiting.clone();
    // The regions taken for the thin end of another thin one, with those others.
    let mut ends = Vec::<(usize, Vec<usize>, std::collections::BTreeSet<usize>)>::new();
    while let Some(k) = open.pop() {
        waiting.remove(&k);
        // The best mixture found for each sample: its error, and the paints it holds.
        let mut found = BTreeMap::<usize, (f64, Vec<(usize, f64)>)>::new();
        let mut queue: std::collections::VecDeque<usize> = pts[k].iter().copied().collect();
        while let Some(p) = queue.pop_front() {
            let mut near = Vec::<(usize, f64)>::new();
            let mut offer = |j: usize, share: f64| match near.iter_mut().find(|n| n.0 == j) {
                Some(n) => n.1 += share,
                None => near.push((j, share)),
            };
            for q in around(p) {
                let shares = found.get(&q).map(|f| &f.1).or_else(|| held.get(&q));
                if shares.is_none() && labels[q] as usize != k {
                    offer(labels[q] as usize, 1.);
                }
                for &(j, share) in shares.into_iter().flatten() {
                    if j != k && !pts[j].is_empty() {
                        offer(j, share);
                    }
                }
            }
            let near: Vec<_> = near.into_iter().map(|(j, most)| (j, paint(j, p), most)).collect();
            let before = found.get(&p).map_or(f64::INFINITY, |f| f.0);
            let best = nearest_mixture(color(p), &near);
            // A gain far below one level of rounding is no reason to look again.
            if best.0 < before - 1e-3 {
                found.insert(p, best);
                queue.extend(around(p).filter(|&q| labels[q] as usize == k));
            }
        }
        if found.len() != pts[k].len() {
            continue;
        }
        let size = pts[k].len() as f64;
        // The region as it is: samples of its own paint, and mixtures that hold some of it.
        let as_is: f64 = pts[k]
            .iter()
            .map(|&p| {
                let mut rem = color(p);
                match held.get(&p) {
                    None => rem = residual(rem, paint(k, p)),
                    Some(shares) => {
                        for &(j, share) in shares {
                            let ink = paint(j, p);
                            rem = std::array::from_fn(|c| rem[c] - share * ink[c]);
                        }
                    }
                }
                inner(rem, rem)
            })
            .sum();
        let error: f64 = found.values().map(|f| f.0).sum();
        if marks.get(&k).is_some_and(|&limit| error >= limit) {
            continue;
        }
        // An edge is one sample wide, so each sample of it touches the paints on both
        // sides. A wider strip is a line or a shadow, even if its colors lie between those
        // paints. A sample that is itself a mixture does not show its paint.
        let seen: BTreeMap<_, std::collections::BTreeSet<_>> = pts[k]
            .iter()
            .map(|&p| {
                let solid = around(p).filter(|q| !held.contains_key(q)).map(|q| labels[q] as usize);
                (p, solid.filter(|&j| j != k).collect())
            })
            .collect();
        // Where a paint thins out along an edge, the last samples meet it only through the
        // sample before them. That holds along a strip one sample wide, never across one,
        // and only if most of the strip meets its paints directly. A rim may fade for a
        // long way from the one sample where it meets a paint like its own. The samples
        // must show the paint too: one level can be rounding, and a band of a slow fade
        // differs from the bands beside it by no more.
        let shows_more = |p: usize| {
            let paints: Vec<_> = seen[&p].iter().map(|&j| (j, paint(j, p), 1.)).collect();
            let shares = match paints[..] {
                [(j, ..)] => vec![(j, 1.)],
                _ => nearest_mixture(color(p), &paints).1,
            };
            (0..4).any(|c| {
                let drawn: f64 = shares.iter().map(|&(j, share)| share * paint(j, p)[c]).sum();
                (color(p)[c] - drawn).abs() > 1.
            })
        };
        let open_to: std::collections::BTreeSet<usize> = pts[k]
            .iter()
            .copied()
            .filter(|&p| !is_wide(labels, p, r) && shows_more(p))
            .collect();
        // With the same paint on two opposite sides, a sample lies on a line, not an edge.
        let on_line = |p: usize| {
            let (x, y) = (p % r.width, p / r.width);
            let across = |step: usize| {
                let [low, high] = [color(p - 2 * step), color(p + 2 * step)];
                let [between, apart] = [residual(low, high), residual(low, color(p))];
                16. * inner(between, between) < inner(apart, apart)
            };
            (x > 1 && x + 2 < r.width && across(1)) || (y > 1 && y + 2 < r.height && across(r.width))
        };
        let mut touched = seen.clone();
        let mut queue = pts[k].clone();
        while let Some(p) = queue.pop() {
            for q in around(p).filter(|q| open_to.contains(q)) {
                let mut reached = touched[&p].clone();
                reached.retain(|j| found[&q].1.iter().any(|(i, _)| i == j));
                let beside = touched.get_mut(&q).expect("a sample of this region");
                if !reached.is_subset(beside) {
                    beside.extend(reached);
                    queue.push(q);
                }
            }
        }
        if 2 * pts[k].iter().filter(|p| touched[p] != seen[p]).count() > pts[k].len() {
            touched.clone_from(&seen);
        }
        // A curve cannot draw a paint that the sample does not touch, so what is drawn is a
        // mixture of the paints it does touch.
        let mut drawn = 0.;
        let mut missed = [0.; 4];
        let mut plain = 0.;
        let mut edge = true;
        for &p in &pts[k] {
            let beside = &touched[&p];
            edge &= beside.len() > 1;
            let paints: Vec<_> = beside.iter().map(|&j| (j, paint(j, p), 1.)).collect();
            let (error, shares) = nearest_mixture(color(p), &paints);
            drawn += error;
            let inks: Vec<_> = shares.iter().map(|&(j, _)| paint(j, p)).collect();
            if is_between(r, labels, p, &inks) {
                plain += 1.;
                for (c, (sum, v)) in missed.iter_mut().zip(color(p)).enumerate() {
                    *sum += v - shares.iter().zip(&inks).map(|(s, ink)| s.1 * ink[c]).sum::<f64>();
                }
            }
        }
        if !edge {
            continue;
        }
        let drawn = beyond_rounding(drawn, missed, plain);
        // The region's paint, and its outline. Each step of that goes one of three ways.
        let border = pts[k]
            .iter()
            .flat_map(|&p| beside_edges(p, r.width, labels.len()))
            .filter(|&q| labels[q] as usize != k)
            .count();
        let cost = |border: usize| 32. + border as f64 * libm::log2(3.);
        let variance = |e: f64| e / (6. * size) + 1. / 12.;
        // A sample is a mark of its own if no mixture comes close enough to pay for that.
        // Where the soft edges of two shapes meet, up to a quarter of the sample stays
        // clear, half of the half that the first shape leaves. That is no mark.
        let mark = found.iter().any(|(&p, (_, shares))| {
            let mut paints: Vec<_> = shares.iter().map(|&(j, _)| (j, paint(j, p), 1.)).collect();
            paints.push((k, [0.; 4], 0.25));
            3. * libm::log2(2. * nearest_mixture(color(p), &paints).0 + 1.) > cost(4)
        });
        if mark {
            continue;
        }
        // The picture without the region must keep close enough to the samples.
        if 3. * size * libm::log2(variance(drawn) / variance(as_is)) > cost(border) {
            continue;
        }
        // Each sample joins the paint it holds most of.
        for &p in &pts[k] {
            let shares = &mut found.get_mut(&p).expect("each sample has a mixture").1;
            shares.sort_by(|a, b| b.1.total_cmp(&a.1));
            labels[p] = shares[0].0 as i32;
        }
        // Samples that then meet their paint only at a corner are cut off from it. One is
        // the tip of a wedge. More of them are what is left of a line or a patch.
        let loose = loose_samples(&pts[k], labels, r.width);
        if loose.len() > 1 {
            pts[k].iter().for_each(|&p| labels[p] = k as i32);
            continue;
        }
        for p in loose {
            let shares = found.get_mut(&p).expect("each sample has a mixture").1.as_mut_slice();
            let beside = |j: usize| beside_edges(p, r.width, labels.len()).any(|q| labels[q] as usize == j);
            if let Some(i) = shares.iter().position(|&(j, _)| beside(j)) {
                shares[..=i].rotate_right(1);
                labels[p] = shares[0].0 as i32;
            }
        }
        // The end of a line covers part of one more sample, or fades over several. What goes
        // on for two or more and stays as strong is a stroke that starts there.
        let share_of = |j: usize, p: usize| found[&p].1.iter().find(|s| s.0 == j).map_or(0., |s| s.1);
        let goes_on = |j: usize, p: usize| {
            let strongest = pts[k].iter().filter(|q| seen[q].contains(&j)).map(|&q| share_of(j, q)).fold(0., f64::max);
            !around(p).any(|q| seen.get(&q).is_some_and(|s| s.contains(&j))) && share_of(j, p) > strongest - 0.01
        };
        let sources: std::collections::BTreeSet<usize> = pts[k]
            .iter()
            .filter(|&&p| on_line(p))
            .flat_map(|p| touched[p].difference(&seen[p]).map(move |&j| (j, *p)))
            .filter(|&(j, p)| thin.contains(&j) && goes_on(j, p))
            .map(|(j, _)| j)
            .collect();
        if !sources.is_empty() {
            ends.push((k, pts[k].clone(), sources));
        }
        let mut beside = Vec::new();
        for p in std::mem::take(&mut pts[k]) {
            beside.extend(around(p).map(|q| labels[q] as usize).filter(|&j| j != k));
            let shares = found.remove(&p).expect("each sample has a mixture").1;
            pts[shares[0].0].push(p);
            sides.insert(p, [paint(shares[0].0, p), paint(shares[1].0, p)]);
            held.insert(p, shares);
        }
        // What these samples hold can now explain the thin regions beside them.
        for j in beside {
            if thin.contains(&j) && !pts[j].is_empty() && waiting.insert(j) {
                open.push(j);
            }
        }
    }
    // The other one can be the tip of a wide shape, and then it is gone by now. One that is
    // still there is a line of its own, and what leaves its end is a tick and not its end.
    for (k, samples, sources) in ends {
        if sources.iter().all(|&j| pts[j].is_empty()) {
            continue;
        }
        for p in samples {
            pts[labels[p] as usize].retain(|&q| q != p);
            pts[k].push(p);
            labels[p] = k as i32;
            sides.remove(&p);
        }
    }
}

fn root(parent: &mut [usize], mut i: usize) -> usize {
    while i != parent[i] {
        parent[i] = parent[parent[i]];
        i = parent[i];
    }
    i
}

/// Join samples of one paint that meet only at a corner. A region needs shared sides, so
/// a line one sample wide would fall apart into dots along a diagonal. Where two separate
/// pieces meet, a sample beside the corner that holds some of that paint joins them. The curve fit then finds the
/// true width from the samples, so the line gets no wider.
pub(super) fn join_corners(r: Raster<'_>, labels: &mut [i32], colors: &[f32]) {
    // A line half a sample wide through the corner covers a triangle of 1/16 of the sample
    // beside it, and sqrt(1/2) - 1/8 of each sample on it. Two shapes that only touch at
    // the corner leave the sample beside it clear.
    let least = 0.0625 / (std::f64::consts::FRAC_1_SQRT_2 - 0.125);
    let paint = |k: i32| -> Vector {
        std::array::from_fn(|c| (f64::from(colors[4 * k as usize + c]) * 255.).round())
    };
    let color = |p: usize| -> Vector { std::array::from_fn(|c| f64::from(r.bgra[4 * p + c])) };
    // Which piece each sample belongs to, and which pieces hold together.
    let mut piece: Vec<usize> = (0..labels.len()).collect();
    let mut parent = piece.clone();
    let unite = |parent: &mut [usize], labels: &[i32], piece: &[usize], p: usize| {
        for q in beside_edges(p, r.width, labels.len()).filter(|&q| labels[q] == labels[p]) {
            let (a, b) = (root(parent, piece[p]), root(parent, piece[q]));
            parent[a] = b;
        }
    };
    for p in 0..labels.len() {
        unite(&mut parent, labels, &piece, p);
    }
    for y in 1..r.height {
        for x in 1..r.width {
            let p = y * r.width + x;
            let falling = [p - r.width - 1, p];
            let rising = [p - r.width, p - 1];
            // Two wide shapes that meet at a corner have a thin line between them. Only a
            // region that is one sample wide on some side of the corner is a line itself.
            let mut meets = |[a, b]: [usize; 2]| {
                labels[a] == labels[b]
                    && !(is_wide(labels, a, r) && is_wide(labels, b, r))
                    && root(&mut parent, piece[a]) != root(&mut parent, piece[b])
            };
            let apart = |a: usize| rising.iter().all(|&q| labels[q] != labels[a]);
            let (line, beside) = match (meets(falling), meets(rising)) {
                _ if !apart(p) || !apart(falling[0]) => continue,
                (true, false) => (falling, rising),
                (false, true) => (rising, falling),
                (false, false) => continue,
                // Either paint could pass. The one that all four samples hold more of does.
                (true, true) => {
                    let share: f64 = falling
                        .iter()
                        .chain(&rising)
                        .map(|&q| pair_share(color(q), paint(labels[p]), paint(labels[p - 1])))
                        .sum();
                    if share > 2. { (falling, rising) } else { (rising, falling) }
                }
            };
            let k = labels[line[0]];
            let joined = beside
                .into_iter()
                .map(|q| (pair_share(color(q), paint(k), paint(labels[q])), q))
                .filter(|&(share, q)| share >= least && !cuts(labels, q, r))
                .max_by(|a, b| a.0.total_cmp(&b.0));
            if let Some((_, q)) = joined {
                labels[q] = k;
                piece[q] = piece[line[0]];
                unite(&mut parent, labels, &piece, q);
            }
        }
    }
}

/// Whether a sample lies in a square of four samples of its own region.
fn is_wide(labels: &[i32], p: usize, r: Raster<'_>) -> bool {
    let (x, y) = (p % r.width, p / r.width);
    (y.max(1)..=(y + 1).min(r.height - 1)).any(|row| {
        (x.max(1)..=(x + 1).min(r.width - 1)).any(|col| {
            let q = row * r.width + col;
            [q, q - 1, q - r.width, q - r.width - 1].iter().all(|&q| labels[q] == labels[p])
        })
    })
}

/// Whether its own region would fall apart around a sample that leaves it.
fn cuts(labels: &[i32], p: usize, r: Raster<'_>) -> bool {
    let (x, y) = ((p % r.width) as i64, (p / r.width) as i64);
    let own = |(dx, dy): (i64, i64)| {
        let (x, y) = (x + dx, y + dy);
        x >= 0 && y >= 0 && x < r.width as i64 && y < r.height as i64
            && labels[y as usize * r.width + x as usize] == labels[p]
    };
    let ring = [(0, -1), (1, -1), (1, 0), (1, 1), (0, 1), (-1, 1), (-1, 0), (-1, -1)].map(own);
    // Sides are at even places. Two in a row hold together through the corner between them.
    let sides = (0..4).filter(|&i| ring[2 * i]).count();
    let links = (0..4).filter(|&i| ring[2 * i] && ring[2 * i + 1] && ring[(2 * i + 2) % 8]).count();
    sides == 0 || sides > links + 1
}

/// Paints by region, each with a squared distance that its samples may differ by.
type Inks = BTreeMap<usize, (Vector, f64)>;

/// A thin line that `follow_lines` found.
struct Line {
    region: usize,
    /// Its samples, each with the paints beside it.
    samples: Vec<(usize, Inks)>,
    paint: Vector,
    /// How far a sample may differ from its paint.
    limit: f64,
}

/// Fewest samples of a thin line.
const SHORTEST_LINE: usize = 16;

/// A run of samples that no mixture of the paints beside it explains.
struct Misfit {
    /// Each sample, with the paints beside it.
    samples: Vec<(Vector, Inks)>,
    /// The error of the nearest mixture, and what it misses.
    missed: Vec<(f64, Vector)>,
    limit: f64,
}

/// Find lines thinner than a sample, and give each one region. Such a line shows only
/// through partial coverage, so the partition cuts it into short runs that step along the
/// line, and each run alone looks like a mixture of the paints beside it. Its paint is the
/// sample that best explains the others as mixtures with the paints beside them. From there,
/// the line goes on through each sample beside it that it passes through.
///
/// Only a long line between two flat paints counts, at least half a sample wide. Letters,
/// fades and marks stay as they are. `without` holds the labels that result when no line is
/// followed. Returns the paint of each line, by region.
fn follow_lines(
    r: Raster<'_>,
    labels: &mut [i32],
    pts: &mut [Vec<usize>],
    interior: &[Option<usize>],
    touching: &[std::collections::BTreeSet<usize>],
    without: &[i32],
) -> Inks {
    let color = |p: usize| -> Vector { std::array::from_fn(|c| f64::from(r.bgra[4 * p + c])) };
    // The samples that show their paint: those that no other region touches, and four of one
    // color in a square or a row, since a narrow strip has no such sample.
    let mut shown = interior.to_vec();
    for p in 0..labels.len() {
        let (x, y) = (p % r.width, p / r.width);
        for (dx, dy, four) in
            [(1, 1, [0, 1, r.width, r.width + 1]), (3, 0, [0, 1, 2, 3]), (0, 3, [0, r.width, 2 * r.width, 3 * r.width])]
        {
            if x + dx >= r.width || y + dy >= r.height {
                continue;
            }
            let four = four.map(|step| p + step);
            let flat = |c: usize| {
                let level = four.map(|q| r.bgra[4 * q + c]);
                level.iter().max().unwrap() - level.iter().min().unwrap() <= 2
            };
            if four.iter().all(|&q| labels[q] == labels[p]) && (0..4).all(flat) {
                four.iter().for_each(|&q| shown[q] = Some(labels[q] as usize));
            }
        }
    }
    // Along a straight upright or level line, each sample is covered alike, so a strip of one
    // color can still be a mixture. It is one if the paints that touch it, or that lie as near
    // as those beside a line, make that exact color. A shaded strip is not covered alike,
    // and with less than an eighth of a second paint, a strip could as well be a step of a fade.
    let mut full = BTreeMap::<usize, (Vector, f64)>::new();
    for (p, k) in interior.iter().enumerate().filter_map(|(p, k)| Some((p, (*k)?))) {
        let (sum, count) = full.entry(k).or_insert(([0.; 4], 0.));
        *sum = std::array::from_fn(|c| sum[c] + color(p)[c]);
        *count += 1.;
    }
    let mut mixed = BTreeMap::new();
    let mut straight = std::collections::BTreeSet::<usize>::new();
    for p in 0..labels.len() {
        let Some(k) = shown[p].filter(|k| !full.contains_key(k)) else { continue };
        let (x, y) = (p % r.width, p / r.width);
        let mut near = touching[k].clone();
        for row in y.saturating_sub(3)..=(y + 3).min(r.height - 1) {
            let line = &interior[row * r.width..][..r.width];
            near.extend(line[x.saturating_sub(3)..=(x + 3).min(r.width - 1)].iter().flatten());
        }
        let ink: [u8; 4] = std::array::from_fn(|c| r.bgra[4 * p + c]);
        let is_mixed = *mixed.entry((k, ink, near)).or_insert_with_key(|(_, _, near)| {
            let alike = pts[k].iter().filter(|&&q| (0..4).all(|c| r.bgra[4 * q + c].abs_diff(ink[c]) <= 1)).count();
            if 2 * alike < pts[k].len() {
                return false;
            }
            let paints: Vec<_> = near.iter().map(|j| (*j, full[j].0.map(|sum| sum / full[j].1), 1.)).collect();
            let (error, shares) = nearest_mixture(color(p), &paints);
            error <= 3. && shares.iter().filter(|s| s.1 >= 0.125).count() > 1
        });
        if is_mixed {
            shown[p] = None;
            straight.insert(k);
        }
    }
    let square = |a: Vector, b: Vector| {
        let d = residual(a, b);
        inner(d, d)
    };
    let around = |p: usize| {
        let (x, y) = (p % r.width, p / r.width);
        (y.saturating_sub(1)..=(y + 1).min(r.height - 1)).flat_map(move |row| {
            (x.saturating_sub(1)..=(x + 1).min(r.width - 1))
                .map(move |col| row * r.width + col)
                .filter(move |&q| q != p)
        })
    };
    // The paints that a sample could mix, with how far the samples of each reach from their
    // mean. A line can lie in two samples, and the first interior sample of the region
    // beside it is then three away.
    let paints = |p: usize| -> Inks {
        let (x, y) = (p % r.width, p / r.width);
        let mut beside = [(0, 0); 49];
        let mut count = 0;
        for row in y.saturating_sub(3)..=(y + 3).min(r.height - 1) {
            for q in row * r.width + x.saturating_sub(3)..=row * r.width + (x + 3).min(r.width - 1) {
                if let Some(k) = shown[q] {
                    beside[count] = (k, q);
                    count += 1;
                }
            }
        }
        beside[..count].sort_unstable();
        beside[..count]
            .chunk_by(|a, b| a.0 == b.0)
            .map(|seen| {
                let sum = |c: usize| seen.iter().map(|&(_, q)| f64::from(r.bgra[4 * q + c])).sum::<f64>();
                let mean: Vector = std::array::from_fn(|c| sum(c) / seen.len() as f64);
                (seen[0].0, (mean, seen.iter().map(|&(_, q)| square(color(q), mean)).fold(0., f64::max)))
            })
            .collect()
    };
    // Many regions can have one color, and trying each again adds nothing but time.
    let colors = |inks: &Inks| {
        let mut colors: Vec<Vector> = Vec::new();
        for (ink, _) in inks.values() {
            if !colors.contains(ink) {
                colors.push(*ink);
            }
        }
        colors
    };
    // The lowest and highest level of each paint along a line, and whether it is still one.
    let widen = |range: &mut BTreeMap<usize, (Vector, Vector)>, inks: &Inks| {
        for (&k, &(ink, _)) in inks {
            let entry = range.entry(k).or_insert((ink, ink));
            for c in 0..4 {
                entry.0[c] = entry.0[c].min(ink[c]);
                entry.1[c] = entry.1[c].max(ink[c]);
            }
        }
    };
    let changes = |(low, high): &(Vector, Vector)| (0..4).any(|c| high[c] - low[c] > 4.);
    // The nearest mixture of any two of those paints: what the sample misses.
    let plain = |v: Vector, inks: &Inks| {
        let inks = colors(inks);
        let mut best = (f64::INFINITY, [0.; 4]);
        for (i, a) in inks.iter().enumerate() {
            for b in &inks[i..] {
                let rem = rest(v, *a, *b).1;
                if inner(rem, rem) < best.0 {
                    best = (inner(rem, rem), rem);
                }
            }
        }
        best
    };
    // The nearest mixture with the paint of a line, and how much of that it holds. A line
    // thinner than a sample can lie inside one, with a paint on either side.
    let with = |v: Vector, inks: &Inks, own: Vector| -> (f64, f64) {
        let paints: Vec<_> =
            [(usize::MAX, own, 1.)].into_iter().chain(colors(inks).into_iter().map(|ink| (0, ink, 1.))).collect();
        let (error, shares) = nearest_mixture(v, &paints);
        (error, shares.iter().find(|s| s.0 == usize::MAX).map_or(0., |s| s.1))
    };
    let thin: Vec<bool> = pts.iter().map(|v| !v.is_empty() && v.iter().all(|&p| shown[p].is_none())).collect();
    // How much of its paint a sample holds, if it is a sign of the line at all.
    let share = |p: usize, inks: &Inks, own: Vector| -> f64 {
        if shown[p].is_some() {
            return 0.;
        }
        let v = color(p);
        let (without, _) = plain(v, inks);
        let reach = inks
            .values()
            .map(|ink| (square(v, ink.0), ink.1))
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map_or(0., |n| n.1);
        let (e, held) = with(v, inks, own);
        if without > reach.max(3.) && 16. * (e - 3.) < without { held } else { 0. }
    };
    let is_same = |a: &Vector, b: &Vector| (0..4).all(|c| (a[c] - b[c]).abs() <= 12.);
    // A line shows all along. Where a rim fades out, its last samples hold almost none of
    // its first paint, and it is no line of that paint. Where a straight one runs into a region
    // of its own paint, that is no paint beside it.
    let shows = |k: usize, inks: &Inks, own: Vector| {
        pts[k].iter().all(|&p| {
            let mut inks = inks.clone();
            inks.extend(paints(p));
            inks.retain(|_, (ink, _)| !(straight.contains(&k) && is_same(ink, &own)));
            around(p).chain([p]).any(|q| share(q, &inks, own) > 0.25)
        })
    };
    // What mixtures of the paints beside a run miss in each of its samples, and the error that a
    // line's paint must stay below. `None` if they explain the run well enough.
    let explain = |k: usize| -> Option<Misfit> {
        let size = pts[k].len() as f64;
        let samples: Vec<_> = pts[k].iter().map(|&p| (color(p), paints(p))).collect();
        if samples.iter().any(|(_, inks)| inks.is_empty()) {
            return None;
        }
        let missed: Vec<_> = samples.iter().map(|(v, inks)| plain(*v, inks)).collect();
        let total: f64 = missed.iter().map(|m| m.0).sum();
        let border = pts[k]
            .iter()
            .flat_map(|&p| beside_edges(p, r.width, labels.len()))
            .filter(|&q| labels[q] as usize != k)
            .count();
        let cost = 32. + border as f64;
        // One level that all samples share is rounding.
        let mean: Vector = std::array::from_fn(|c| missed.iter().map(|m| m.1[c]).sum::<f64>() / size);
        let shift = mean.map(|v| v.clamp(-1., 1.));
        let seen = total + size * (inner(shift, shift) - 2. * inner(mean, shift));
        let variance = |e: f64| e / (6. * size) + 1. / 12.;
        let limit = 6. * size * (variance(seen) / libm::exp2(cost / (3. * size)) - 1. / 12.);
        if limit <= 0. {
            return None;
        }
        Some(Misfit { samples, missed, limit })
    };
    // The paint of the line that starts from a run.
    let paint_of = |k: usize, misfit: &Misfit, taken: &[bool]| -> Option<Vector> {
        let Misfit { samples, missed, limit } = misfit;
        let (size, limit) = (samples.len() as f64, *limit);
        let total: f64 = missed.iter().map(|m| m.0).sum();
        // The purest sample can lie just beside the run, in a region that is mostly another paint.
        let mut candidates: Vec<usize> =
            pts[k].iter().flat_map(|&p| around(p).chain([p])).filter(|&q| shown[q].is_none() && !taken[q]).collect();
        candidates.sort_unstable();
        candidates.dedup();
        let mut candidates: Vec<(f64, usize)> = candidates
            .into_iter()
            .filter_map(|q| {
                let inks = paints(q);
                let own = color(q);
                let gap = inks.values().map(|ink| square(own, ink.0)).reduce(f64::min)?;
                // Beside shaded paints, the sample must stand out far more than their shades do.
                let reach = 16. * inks.values().map(|ink| ink.1).fold(0., f64::max);
                let mixed = plain(own, &inks).0;
                (gap < 2. * mixed && gap > reach).then_some((mixed, q))
            })
            .collect();
        candidates.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
        let explained = |own: Vector| -> f64 {
            samples.iter().zip(missed).map(|((v, inks), m)| with(*v, inks, own).0.min(m.0)).sum()
        };
        // The first that explains the run is the purest. Inside a line thinner than a sample,
        // no sample shows its paint alone. So also try paints further from the nearest one, up
        // to a line half a sample wide, and take the first that leaves only rounding.
        let enough = limit.min(3. * size + total / 16.);
        let found = candidates.iter().take(8).find_map(|&(_, q)| {
            let seen = color(q);
            let near =
                paints(q).into_values().map(|n| n.0).min_by(|a, b| square(*a, seen).total_cmp(&square(*b, seen)))?;
            let mut best = (enough, None);
            for step in [0., 0.25, 0.5, 0.75, 1.] {
                let own: Vector = std::array::from_fn(|c| (seen[c] + step * (seen[c] - near[c])).clamp(0., 255.));
                let error = explained(own);
                if error < best.0 {
                    best = (error, Some(own));
                }
                if error < size {
                    break;
                }
            }
            best.1
        });
        let own = found?;
        shows(k, &samples[0].1, own).then_some(own)
    };
    // Black from an outline explains most of a gray dash that touches it. But the dash is a mark
    // of its own if one of its samples leaves half the error that the line's paint does, and is
    // further from that paint than from the paint along most of the dash. Error that both paints
    // leave does not count: where the two meet, a sample can hold a third paint.
    let is_other_mark = |k: usize, misfit: &Misfit, own: Vector| -> bool {
        let Misfit { samples, missed, .. } = misfit;
        let errors = |ink: Vector| samples.iter().zip(missed).map(move |((v, inks), m)| with(*v, inks, ink).0.min(m.0));
        let mut along = BTreeMap::<usize, (usize, Vector)>::new();
        for (&beside, &(ink, _)) in samples.iter().flat_map(|(_, inks)| inks) {
            along.entry(beside).or_insert((0, ink)).0 += 1;
        }
        along.retain(|_, (count, _)| 2 * *count > samples.len());
        let mut purest: Vec<_> = (0..samples.len()).collect();
        purest.sort_unstable_by(|&a, &b| missed[b].0.total_cmp(&missed[a].0).then(pts[k][a].cmp(&pts[k][b])));
        let left: Vec<f64> = errors(own).collect();
        let rounding = 3. * samples.len() as f64;
        purest.iter().take(8).any(|&i| {
            let seen = samples[i].0;
            along.values().any(|(_, ink)| square(*ink, seen) < square(own, seen)) && {
                let (more, less) = errors(seen).zip(&left).fold((0., 0.), |(more, less), (error, left)| {
                    (more + (error - left).max(0.), less + (left - error).max(0.))
                });
                more < less / 2. - rounding
            }
        })
    };
    // Start where a line shows its paint best. The rest of it is then a mixture with that.
    let runs: Vec<usize> = (0..pts.len()).filter(|&k| thin[k] && pts[k].len() > 2).collect();
    let mut taken = vec![false; labels.len()];
    let starts = crate::curve_coverage::in_order(runs.len(), |i| {
        let misfit = explain(runs[i])?;
        let worst = misfit.missed.iter().map(|m| m.0).fold(0., f64::max);
        Some((worst, runs[i], misfit.limit, paint_of(runs[i], &misfit, &taken)))
    });
    let mut order: Vec<_> = starts.into_iter().flatten().collect();
    order.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    let mut lines: Vec<Line> = Vec::new();
    for (_, k, limit, own) in order {
        if pts[k].iter().any(|&p| taken[p]) {
            continue;
        }
        // The paint can come from a sample beside the run that another line has taken since.
        let own = if pts[k].iter().any(|&p| around(p).any(|q| taken[q])) {
            explain(k).and_then(|misfit| paint_of(k, &misfit, &taken))
        } else {
            own
        };
        let Some(own) = own else { continue };
        let size = pts[k].len() as f64;
        // Halfway between two samples, the line holds less than half of each. It passes
        // through the one that holds more than the samples on two opposite sides, as long as
        // it is a quarter of a sample wide there.
        let holds = |p: usize, inks: &Inks, own: Vector| {
            let own_share = share(p, inks, own);
            let (x, y) = (p % r.width, p / r.width);
            let ridge = |low: bool, high: bool, step: usize| {
                let low = if low { share(p - step, inks, own) } else { 0. };
                let high = if high { share(p + step, inks, own) } else { 0. };
                low <= own_share && high < own_share && own_share + low.max(high) > 0.25
            };
            own_share > 0.5 || ridge(x > 0, x + 1 < r.width, 1) || ridge(y > 0, y + 1 < r.height, r.width)
        };
        // The samples of the line, with the paints beside each. A line has two paints beside it
        // that stay the same, and can run into a region of its own paint. The checks below see
        // to that. They cannot pass with a third paint, other than that of the region `home`, or
        // with two that change, so the line ends where the next sample would bring those.
        let follow = |own: Vector, home: Option<usize>| -> Option<(Vec<(usize, Inks)>, usize)> {
            let mut met: Vec<Vector> = Vec::new();
            let mut range = BTreeMap::<usize, (Vector, Vector)>::new();
            let mut strays = |inks: &Inks| {
                let is_met = |met: &[Vector], ink: &Vector| straight.contains(&k) && is_same(ink, &own) || met.iter().any(|m| is_same(m, ink));
                // Most samples have the same paints beside them as the one before.
                if inks.iter().all(|(k, (ink, _))| {
                    range.get(k).is_some_and(|(low, high)| (0..4).all(|c| low[c] <= ink[c] && ink[c] <= high[c]))
                        && (Some(*k) == home || is_met(&met, ink))
                }) {
                    return false;
                }
                let (before, seen) = (range.clone(), met.len());
                widen(&mut range, inks);
                for (_, (ink, _)) in inks.iter().filter(|(k, _)| Some(**k) != home) {
                    if !is_met(&met, ink) {
                        met.push(*ink);
                    }
                }
                let strays = met.len() > if home.is_some() { 2 } else { 3 } || range.values().filter(|range| changes(range)).count() > 1;
                if strays {
                    range = before;
                    met.truncate(seen);
                }
                strays
            };
            let mut goes_on = BTreeMap::<usize, bool>::new();
            // Where the shape beside the line narrows to a tip, it no longer shows its paint.
            // The line still has the paint beside it that it had one sample before.
            let mut line: Vec<_> = pts[k].iter().map(|&p| (p, paints(p))).collect();
            // A run that already meets a third paint does not show the paint of the line alone.
            // A straight line can be one run from end to end, and there it meets others only
            // at its ends, so what lies between those is still enough for a line.
            if straight.contains(&k) {
                line.sort_by_key(|(_, inks)| inks.len());
            }
            line.retain(|(_, inks)| !strays(inks));
            if line.len() < if straight.contains(&k) { SHORTEST_LINE } else { pts[k].len() } {
                return None;
            }
            let mut on: std::collections::BTreeSet<usize> = line.iter().map(|s| s.0).collect();
            // The samples that the line would go on to, if they did not bring a third paint.
            let mut beyond = std::collections::BTreeSet::<usize>::new();
            let mut i = 0;
            while i < line.len() {
                for q in around(line[i].0) {
                    if taken[q] || on.contains(&q) || shown[q].is_some() {
                        continue;
                    }
                    let mut inks = line[i].1.clone();
                    inks.extend(paints(q));
                    if !holds(q, &inks, own) {
                        continue;
                    }
                    let run = labels[q] as usize;
                    if thin[run] && !*goes_on.entry(run).or_insert_with(|| shows(run, &inks, own)) {
                        continue;
                    }
                    if strays(&inks) {
                        beyond.insert(q);
                        continue;
                    }
                    on.insert(q);
                    line.push((q, inks));
                }
                i += 1;
            }
            // A line has two ends. What a third paint cuts off in more places is no line, but a
            // step from one line to another.
            let mut ends = 0;
            while let Some(q) = beyond.pop_first() {
                ends += 1;
                let mut next = vec![q];
                while let Some(q) = next.pop() {
                    next.extend(around(q).filter(|q| beyond.remove(q)));
                }
            }
            (ends <= 2).then_some((line, met.len()))
        };
        let Some((line, beside)) = follow(own, None) else { continue };
        // Where the line widens, a region can already show its paint. The line is part of
        // that, and its exact paint can lead further.
        let total: f64 = line.iter().map(|(p, inks)| plain(color(*p), inks).0).sum();
        let beyond: std::collections::BTreeSet<usize> =
            line.iter().flat_map(|&(p, _)| around(p)).map(|q| labels[q] as usize).filter(|&k| !thin[k]).collect();
        let home = beyond.into_iter().filter_map(|k| {
            let seen: Vec<Vector> = pts[k].iter().filter(|&&p| shown[p].is_some()).map(|&p| color(p)).collect();
            let ink: Vector = std::array::from_fn(|c| seen.iter().map(|v| v[c]).sum::<f64>() / seen.len() as f64);
            let error: f64 = line.iter().map(|(p, inks)| with(color(*p), inks, ink).0).sum();
            (16. * (error - 3. * line.len() as f64) < total).then_some((error, k, ink))
        });
        let (home, own, line) = match home.min_by(|a, b| a.0.total_cmp(&b.0)) {
            Some((_, home, ink)) => (home, ink, None),
            // Nothing changes on a second walk if the first met only two paints.
            None => (k, own, (beside <= 2 || line.len() < SHORTEST_LINE).then_some(line)),
        };
        let Some(line) = line.or_else(|| Some(follow(own, Some(home))?.0)) else { continue };
        // A line is long for its width of up to two samples. Shorter ones are marks.
        if line.len() < SHORTEST_LINE {
            continue;
        }
        if explain(k).is_some_and(|misfit| is_other_mark(k, &misfit, own)) {
            continue;
        }
        let on: std::collections::BTreeSet<usize> = line.iter().map(|s| s.0).collect();
        // Beside a shaded paint, a line looks like more of the shading. Both paints must stay
        // the same along the whole line, to within two levels of each channel.
        let mut range = BTreeMap::<usize, (Vector, Vector)>::new();
        line.iter().for_each(|(_, inks)| widen(&mut range, inks));
        range.remove(&home);
        if range.values().any(changes) {
            continue;
        }
        // Where three paints meet, a sample can hold them all, and that looks like one more.
        let mut sides: Vec<Vector> = Vec::new();
        for (low, _) in range.values() {
            if sides.iter().all(|side| (0..4).any(|c| (side[c] - low[c]).abs() > 4.)) {
                sides.push(*low);
            }
        }
        if sides.len() != 2 {
            continue;
        }
        let seen: Vec<Vector> = line.iter().map(|s| color(s.0)).collect();
        // Two shapes with one edge can look like a line there. That is so if they explain the
        // samples better than the line does.
        let rounding = 3. * line.len() as f64;
        let error: f64 = line.iter().map(|(p, inks)| with(color(*p), inks, own).0).sum();
        let stacked = || stacked_edges(&seen, sides[0], sides[1]).min(stacked_edges(&seen, sides[1], sides[0]));
        if error > rounding && stacked() < error {
            continue;
        }
        // A line lies between its two paints, so those and the line explain the samples along
        // its sides. A band of a fade has the next band beside it, on one side or both.
        let (mut flanks, mut strange) = (0, 0);
        for (p, inks) in &line {
            for q in beside_edges(*p, r.width, labels.len()).filter(|q| !on.contains(q)) {
                let v = color(q);
                let mut inks = inks.clone();
                inks.extend(paints(q));
                let error = with(v, &inks, own).0.min(plain(v, &inks).0);
                flanks += 1;
                strange += usize::from(shown[q].is_none() && error > limit / size);
            }
        }
        if 4 * strange > flanks {
            continue;
        }
        let steps = line.iter().filter(|(p, inks)| holds(*p, inks, own)).count();
        // Two shapes that meet can leave a seam where the page shows. That is no line of a
        // pale paint, but a much thinner line of the clear page.
        let seam: f64 = line.iter().map(|(p, inks)| with(color(*p), inks, [0.; 4]).0).sum();
        let own = if 16. * (seam - 3. * line.len() as f64) < total { [0.; 4] } else { own };
        // How wide the line is: what it fills of the samples across it, for each step along it.
        let mut filled = 0.;
        let mut seen = std::collections::BTreeSet::new();
        for (p, inks) in &line {
            for q in beside_edges(*p, r.width, labels.len()).chain([*p]) {
                if shown[q].is_none() && seen.insert(q) {
                    let mut inks = inks.clone();
                    inks.extend(paints(q));
                    filled += with(color(q), &inks, own).1;
                }
            }
        }
        let width = filled / steps.max(1) as f64;
        // A stroke of a letter has the same paint on both sides, with other strokes nearby. A
        // line has one paint on one side and the other across from it, for most of its length.
        let between = line.iter().filter(|&&(p, _)| {
            let (x, y) = (p % r.width, p / r.width);
            // Which way each of the two paints lies.
            let mut way = [[0.; 2]; 2];
            for row in y.saturating_sub(3)..=(y + 3).min(r.height - 1) {
                for col in x.saturating_sub(3)..=(x + 3).min(r.width - 1) {
                    let Some((ink, _)) = shown[row * r.width + col].and_then(|k| range.get(&k)) else { continue };
                    let side = usize::from(square(*ink, sides[1]) < square(*ink, sides[0]));
                    way[side][0] += col as f64 - x as f64;
                    way[side][1] += row as f64 - y as f64;
                }
            }
            way[0][0] * way[1][0] + way[0][1] * way[1][1] < 0.
        });
        if 2 * between.count() < line.len() {
            continue;
        }
        // Most thin strips are drawn well as they are, and a shaded one has more than one
        // paint. Only a line that would lose a good part of its length needs this: samples
        // that no paints left beside them explain, those of the thin strips that stay included.
        // A line that has the exact paint of a wider region is part of it, so it always joins.
        let lost = line
            .iter()
            .filter(|&&(p, ref inks)| {
                let (x, y) = (p % r.width, p / r.width);
                let mut left: Vec<_> = inks.iter().map(|(&k, ink)| (k, ink.0, 1.)).collect();
                for row in y.saturating_sub(2)..=(y + 2).min(r.height - 1) {
                    for q in row * r.width + x.saturating_sub(2)..=row * r.width + (x + 2).min(r.width - 1) {
                        if thin[without[q] as usize] {
                            left.push((pts.len() + q, color(q), 1.));
                        }
                    }
                }
                let v = color(p);
                left.len() < 2 || 16. * (nearest_mixture(v, &left).0 - 3.) >= plain(v, inks).0
            })
            .count();
        let error: f64 = line.iter().map(|(p, inks)| with(color(*p), inks, own).0).sum();
        let belongs = home != k && error <= 3. * line.len() as f64;
        if !belongs && 4 * lost < line.len() {
            continue;
        }
        on.iter().for_each(|&p| taken[p] = true);
        // Curves cannot hold a narrower line. It would come out as a row of beads, and so
        // would any part of it that starts from another run.
        if width < 0.5 {
            continue;
        }
        lines.push(Line { region: home, samples: line, paint: own, limit });
    }
    // A line leaves scraps of the regions that it went through. Each such sample is a mixture of
    // the line and the paints beside it, so it goes to the one that it holds most of.
    let crossed: std::collections::BTreeSet<usize> =
        lines.iter().flat_map(|l| &l.samples).map(|&(p, _)| labels[p] as usize).collect();
    let mut moves: Vec<(usize, usize)> = Vec::new();
    for line in &lines {
        moves.extend(line.samples.iter().map(|&(p, _)| (p, line.region)));
        for (p, inks) in &line.samples {
            for q in around(*p) {
                if taken[q] || !crossed.contains(&(labels[q] as usize)) {
                    continue;
                }
                let mut inks = inks.clone();
                inks.extend(paints(q));
                let mixed: Vec<_> = [(line.region, line.paint, 1.)]
                    .into_iter()
                    .chain(inks.iter().map(|(&k, ink)| (k, ink.0, 1.)))
                    .collect();
                let (error, shares) = nearest_mixture(color(q), &mixed);
                // The paint of the line can be a few levels off, and that shows in every share.
                let explained = 16. * (error - 3.) < plain(color(q), &inks).0;
                if let Some(most) = shares.iter().max_by(|a, b| a.1.total_cmp(&b.1)).filter(|_| explained) {
                    taken[q] = true;
                    moves.push((q, most.0));
                }
            }
        }
    }
    let mut relabel = |labels: &mut [i32], moves: Vec<(usize, usize)>| {
        for (p, k) in moves {
            let old = labels[p] as usize;
            if old != k {
                pts[old].retain(|&q| q != p);
                pts[k].push(p);
                labels[p] = k as i32;
            }
        }
    };
    relabel(labels, moves);
    // Where the paints lie in a row, such as three grays, the edge of a line can look like the
    // paint on its far side. The line cuts such a sample off, so it goes to what surrounds it.
    let mut cut_off: Vec<(usize, usize)> = Vec::new();
    for line in &lines {
        for q in line.samples.iter().flat_map(|&(p, _)| beside_edges(p, r.width, labels.len())) {
            let beside: Vec<usize> = beside_edges(q, r.width, labels.len()).map(|q| labels[q] as usize).collect();
            let along = beside.iter().filter(|&&b| b == line.region).count();
            if shown[q].is_none() && 2 * along > beside.len() && !beside.contains(&(labels[q] as usize)) {
                cut_off.push((q, line.region));
            }
        }
    }
    relabel(labels, cut_off);
    lines.into_iter().map(|l| (l.region, (l.paint, l.limit))).collect()
}

/// How far samples along an edge are from what two shapes with that same edge leave there.
/// Where the upper shape covers a part `a` of a sample, the lower one shows in `a (1 - a)`
/// of it. That is a trace of its paint along the edge, at most a quarter of a sample, and
/// no line. The paint is unknown, so this takes the one that fits all samples best. `over`
/// is the paint of the upper shape, and `page` the one on the other side of the edge.
fn stacked_edges(samples: &[Vector], over: Vector, page: Vector) -> f64 {
    let axis = residual(over, page);
    let miss = |v: Vector, a: f64, extra: Vector| -> f64 {
        let rem = std::array::from_fn(|c| v[c] - page[c] - a * axis[c] - a * (1. - a) * extra[c]);
        inner(rem, rem)
    };
    let mut covers: Vec<f64> = samples.iter().map(|&v| pair_share(v, over, page)).collect();
    let mut extra = [0.; 4];
    // The paint and the coverages each settle the other, slowly at first.
    for _ in 0..64 {
        let weight: f64 = covers.iter().map(|a| (a * (1. - a)).powi(2)).sum();
        if weight == 0. {
            break;
        }
        extra = std::array::from_fn(|c| {
            let sum = |(v, a): (&Vector, &f64)| a * (1. - a) * (v[c] - page[c] - a * axis[c]);
            let under = page[c] + samples.iter().zip(&covers).map(sum).sum::<f64>() / weight;
            under.clamp(0., 255.) - page[c]
        });
        for (v, a) in samples.iter().zip(&mut covers) {
            *a = best_cover(|a| miss(*v, a, extra));
        }
    }
    samples.iter().zip(&covers).map(|(&v, &a)| miss(v, a, extra)).sum()
}

/// The cover between 0 and 1 with the least error.
fn best_cover(miss: impl Fn(f64) -> f64) -> f64 {
    // The best of 17 places, then halve the step between them.
    let near = |x: &f64, y: &f64| miss(*x).total_cmp(&miss(*y));
    let mut a = (0..=16).map(|i| f64::from(i) / 16.).min_by(near).expect("17 places");
    let mut step = 1. / 16.;
    for _ in 0..10 {
        step /= 2.;
        a = [a, (a - step).max(0.), (a + step).min(1.)].into_iter().min_by(near).expect("three places");
    }
    a
}

/// The paint that a sample of an edge joins, the one across that edge, and the two colors.
type Side = (usize, usize, [Vector; 2]);

/// Explain a short run along an edge by a third paint that shows through, as in `stacked_edges`.
/// A run is too short to tell that paint, but where it is not covered, it touches the upper shape.
/// `beside` holds the color of each sample and the regions around it with their paints, and
/// `lower` the regions that touch one, with their paints. Returns the sides if the error stays
/// below `limit`.
fn traces(beside: &[(Vector, Vec<(usize, Vector)>)], lower: &[Vec<(usize, Vector)>], limit: f64) -> Option<Vec<Side>> {
    let mut under: Vec<(usize, Vector)> =
        beside.iter().flat_map(|(_, around)| around).flat_map(|&(over, _)| lower[over].iter().copied()).collect();
    under.sort_unstable_by_key(|c| c.0);
    under.dedup_by_key(|c| c.0);
    // What the edge alone leaves unexplained. A trace must bring the samples at least twice as near,
    // or a dark line along the edge would pass for one.
    let plain: f64 = beside
        .iter()
        .map(|(v, around)| {
            let pairs = around.iter().enumerate().flat_map(|(n, a)| around[n + 1..].iter().map(move |b| (a.1, b.1)));
            pairs.map(|(a, b)| rest(*v, a, b).0).fold(f64::INFINITY, f64::min)
        })
        .sum();
    let mut best = (limit.min(plain / 4.), None);
    for (c, extra) in under {
        let mut error = 0.;
        let mut sides = Vec::new();
        for (v, around) in beside {
            let mut least = (f64::INFINITY, None);
            for &(i, over) in around.iter().filter(|(i, _)| lower[*i].iter().any(|l| l.0 == c)) {
                for &(j, page) in around.iter().filter(|&&(j, _)| j != i && j != c) {
                    // A trace is at most a quarter of its paint. Between two paints that are
                    // closer to each other than that, the run is a faint line and no edge.
                    let [step, full] = [over, extra].map(|ink| residual(ink, page));
                    if 16. * inner(step, step) <= inner(full, full) {
                        continue;
                    }
                    let miss = |a: f64| {
                        let rem = std::array::from_fn(|k| {
                            v[k] - page[k] - a * (over[k] - page[k]) - a * (1. - a) * (extra[k] - page[k])
                        });
                        inner(rem, rem)
                    };
                    let a = best_cover(miss);
                    if miss(a) < least.0 {
                        let side = if a < 0.5 { (j, i, [page, over]) } else { (i, j, [over, page]) };
                        least = (miss(a), Some(side));
                    }
                }
            }
            error += least.0;
            sides.extend(least.1);
        }
        if error < best.0 {
            best = (error, Some(sides));
        }
    }
    best.1
}

/// How far a sample is from the nearest mixture of two paints, and what it misses.
fn rest(v: Vector, from: Vector, to: Vector) -> (f64, Vector) {
    let axis = residual(to, from);
    let off = residual(v, from);
    let len = inner(axis, axis);
    let t = if len > 0. { (inner(off, axis) / len).clamp(0., 1.) } else { 0. };
    let rem = std::array::from_fn(|c| off[c] - t * axis[c]);
    (inner(rem, rem), rem)
}

/// Remove a region if every sample is compatible with coverage by the two
/// adjacent paints. Only paints inside the reconstruction footprint can
/// explain it. The shared curve will fit each resulting half-coverage crossing.
pub(super) fn remove_mixtures(r: Raster<'_>, labels: &mut [i32]) -> BTreeMap<usize, Vector> {
    let mut without = labels.to_vec();
    dissolve(r, &mut without, None);
    let lines = dissolve(r, labels, Some(&without));
    if lines.is_empty() {
        labels.copy_from_slice(&without);
    }
    lines
}

/// See `remove_mixtures`. `without` holds the labels that result when no line is followed.
fn dissolve(r: Raster<'_>, labels: &mut [i32], without: Option<&[i32]>) -> BTreeMap<usize, Vector> {
    let n = labels.iter().copied().max().unwrap_or(0) as usize + 1;
    let mut pts = vec![Vec::new(); n];
    let mut sums = vec![[0.; 4]; n];
    for (p, &i) in labels.iter().enumerate() {
        let k = i as usize;
        pts[k].push(p);
        for c in 0..4 {
            sums[k][c] += f64::from(r.bgra[4 * p + c]);
        }
    }
    let mut mean: Vec<_> = sums
        .iter()
        .zip(&pts)
        .map(|(s, v)| s.map(|x| x / v.len().max(1) as f64))
        .collect();
    let interior: Vec<Option<usize>> = (0..labels.len())
        .map(|p| is_interior(r, labels, p).then_some(labels[p] as usize))
        .collect();
    let paint = |k: usize, p: usize| paint_beside(r, &interior, mean[k], k, p);
    // The regions that touch each one and show their paint in full somewhere.
    let mut touching = vec![std::collections::BTreeSet::new(); n];
    let full: std::collections::BTreeSet<usize> = interior.iter().flatten().copied().collect();
    for p in 0..labels.len() {
        for q in beside_edges(p, r.width, labels.len()) {
            let [i, j] = [p, q].map(|p| labels[p] as usize);
            if i != j && full.contains(&j) {
                touching[i].insert(j);
            }
        }
    }
    let lower: Vec<Vec<_>> = touching.iter().map(|t| t.iter().map(|&j| (j, mean[j])).collect()).collect();
    let distance = |a: Vector, b: Vector| {
        let d = residual(a, b);
        inner(d, d)
    };
    let lines = match without {
        Some(without) => follow_lines(r, labels, &mut pts, &interior, &touching, without),
        None => BTreeMap::new(),
    };
    if without.is_some() && lines.is_empty() {
        return BTreeMap::new();
    }
    let mut order: Vec<_> = (0..n).collect();
    order.sort_unstable_by_key(|&k| (pts[k].len(), k));
    // The paint each dissolved sample joined, and the one across its edge.
    let mut sides = BTreeMap::<usize, [Vector; 2]>::new();
    // How much of which paint each dissolved sample holds.
    let mut held = BTreeMap::<usize, Vec<(usize, f64)>>::new();
    // The error that any other account of a mark must stay below.
    let mut marks: BTreeMap<usize, f64> = lines.iter().map(|(&k, line)| (k, line.1)).collect();
    for k in order {
        if pts[k].is_empty() || lines.contains_key(&k) {
            continue;
        }
        let mut assignment = Vec::new();
        let mut beside = Vec::new();
        let mut error = 0.;
        let mut missed = [0.; 4];
        let mut rounded = [0.; 4];
        let mut plain = 0.;
        let mut flat = 0.;
        let mut border = 0;
        for &p in &pts[k] {
            let x = p % r.width;
            let y = p / r.width;
            let v = std::array::from_fn(|c| f64::from(r.bgra[4 * p + c]));
            let d = residual(v, mean[k]);
            flat += inner(d, d);
            let mut neighbors = [0usize; 8];
            let mut count = 0;
            for row in y.saturating_sub(1)..=(y + 1).min(r.height - 1) {
                for col in x.saturating_sub(1)..=(x + 1).min(r.width - 1) {
                    let j = labels[row * r.width + col] as usize;
                    if j != k {
                        if row == y || col == x {
                            border += 1;
                        }
                        if !neighbors[..count].contains(&j) {
                            neighbors[count] = j;
                            count += 1;
                        }
                    }
                }
            }
            let mut inks = [[0.; 4]; 8];
            for (ink, &j) in inks.iter_mut().zip(&neighbors[..count]) {
                *ink = paint(j, p);
            }
            let mut proposal = None;
            let mut best = f64::INFINITY;
            for i in 0..count {
                for j in i + 1..count {
                    let axis = residual(inks[j], inks[i]);
                    let len = inner(axis, axis);
                    if len == 0. {
                        continue;
                    }
                    let off = residual(v, inks[i]);
                    let t = inner(off, axis) / len;
                    if !(0. ..=1.).contains(&t) {
                        continue;
                    }
                    let rem: Vector = std::array::from_fn(|c| off[c] - t * axis[c]);
                    let e = inner(rem, rem);
                    if e < best {
                        best = e;
                        proposal = Some((if t < 0.5 { (i, j) } else { (j, i) }, rem));
                    }
                }
            }
            if let Some(((near, far), rem)) = proposal {
                assignment.push((neighbors[near], neighbors[far], [inks[near], inks[far]]));
                error += best;
                // Premultiplied colors are rounded down, by up to a level where little is covered.
                let on_page = v[3] < 255. && [near, far].iter().any(|&i| inks[i] == [0.; 4]);
                let between = on_page || is_between(r, labels, p, &[inks[near], inks[far]]);
                plain += f64::from(between);
                for c in 0..4 {
                    missed[c] += rem[c];
                    rounded[c] += if between { rem[c] } else { 0. };
                }
                beside.push((p, v, neighbors, inks, count, best));
            }
        }
        // A second account of a run one sample wide.
        let trace = |limit: f64| {
            // `follow_lines` tells a long line from an edge.
            if pts[k].len() >= SHORTEST_LINE || pts[k].iter().any(|&p| is_wide(labels, p, r)) {
                return None;
            }
            let samples: Vec<_> = pts[k].iter().map(|&p| {
                let (x, y) = (p % r.width, p / r.width);
                let mut around: Vec<(usize, Vector)> = Vec::new();
                for row in y.saturating_sub(1)..=(y + 1).min(r.height - 1) {
                    for col in x.saturating_sub(1)..=(x + 1).min(r.width - 1) {
                        let j = labels[row * r.width + col] as usize;
                        if j != k && around.iter().all(|a| a.0 != j) {
                            around.push((j, paint(j, p)));
                        }
                    }
                }
                (std::array::from_fn(|c| f64::from(r.bgra[4 * p + c])), around)
            }).collect();
            traces(&samples, &lower, limit)
        };
        let size = pts[k].len() as f64;
        let complete = assignment.len() == pts[k].len();
        let mut traced = false;
        // The mixture coefficient is determined by the shared curve, whose
        // chain also replaces one of the old outlines.
        let cost = 32. + border as f64;
        let variance = |e: f64| e / (6. * size) + 1. / 12.;
        let seen = beyond_rounding(error, rounded, plain);
        // The most that an account may miss before the region is worth a paint of its own.
        let most = 6. * size * (variance(flat) * libm::exp2(cost / (3. * size)) - 1. / 12.);
        if !complete || 3. * size * libm::log2(variance(seen) / variance(flat)) > cost {
            let Some(sides) = trace(most) else { continue };
            assignment = sides;
            traced = true;
        }
        // A thin mark shows its own paint only through partial coverage, so one flat
        // color fits it badly too. Look for a sample that explains the others when each
        // may also mix it with one neighbor. Neighbor paints that are a little off move
        // all mixtures alike, so what the samples miss in common is no sign of a mark.
        // The sample must also differ from the nearest paint more by what it misses than
        // by the mixture, since along a plain edge a sample is mostly mixture. It must
        // lie outside the colors which that paint itself shows here.
        let shifted = error - inner(missed, missed) / size;
        let limit = 6. * size * (variance(shifted) / libm::exp2(cost / (3. * size)) - 1. / 12.);
        // How far a sample is from the nearest mixture of one paint with another.
        let miss = |v: Vector, from: Vector, to: Vector| {
            let axis = residual(to, from);
            let off = residual(v, from);
            let len = inner(axis, axis);
            let t = if len > 0. { (inner(off, axis) / len).clamp(0., 1.) } else { 0. };
            let rem = std::array::from_fn(|c| off[c] - t * axis[c]);
            inner(rem, rem)
        };
        let marked = !traced && limit > 0.
            && beside.iter().any(|&(p, own, ref neighbors, ref inks, count, mixed)| {
                let (gap, j) = (0..count)
                    .map(|i| (distance(own, inks[i]), i))
                    .min_by(|a, b| a.0.total_cmp(&b.0))
                    .expect("a mixture has two paints");
                let within = interior_beside(r, &interior, neighbors[j], p)
                    .map(|v| distance(v, inks[j]))
                    .reduce(f64::max);
                if gap >= 2. * mixed || within.is_none_or(|reach| gap <= reach) {
                    return false;
                }
                let mut left = limit;
                beside.iter().all(|(_, v, _, inks, count, mixed)| {
                    left -= inks[..*count]
                        .iter()
                        .fold(*mixed, |least, &ink| least.min(miss(*v, ink, own)));
                    left > 0.
                })
            });
        if marked {
            let Some(sides) = trace(limit.min(most)) else {
                marks.insert(k, limit);
                continue;
            };
            assignment = sides;
        }
        for (p, (j, k, pair)) in std::mem::take(&mut pts[k]).into_iter().zip(assignment) {
            let v = std::array::from_fn(|c| f64::from(r.bgra[4 * p + c]));
            let share = pair_share(v, pair[0], pair[1]);
            labels[p] = j as i32;
            pts[j].push(p);
            sides.insert(p, pair);
            held.insert(p, vec![(j, share), (k, 1. - share)]);
        }
    }
    remove_wedges(r, labels, &mut pts, &paint, &marks, &mut held, &mut sides);
    cut_edges(r, labels, &mut pts, &interior, &mut mean, &lines, &mut held, &mut sides);
    let paint = |k: usize, p: usize| paint_beside(r, &interior, mean[k], k, p);
    // A sample that meets its paint only at a corner is a separate one-pixel region.
    // Its outline notches the edge, and its tiny spans block the fit of the long
    // curves beside it. Give it to a paint along one of its sides, if that paint and
    // its own are closer to each other than either is to the paint across the edge.
    for (p, [near, far]) in sides {
        let beside: Vec<i32> = beside_edges(p, r.width, labels.len()).map(|q| labels[q]).collect();
        if beside.contains(&labels[p]) {
            continue;
        }
        let closest = beside
            .into_iter()
            .map(|j| (j, paint(j as usize, p)))
            .filter(|&(_, ink)| distance(ink, near) < distance(ink, far).min(distance(near, far)))
            .min_by(|a, b| distance(a.1, near).total_cmp(&distance(b.1, near)));
        if let Some((j, _)) = closest {
            labels[p] = j;
        }
    }
    lines.into_iter().map(|(k, line)| (k, line.0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equally_colored_neighbors_settle_at_minimum_loss() {
        // A captured engraving pixel oscillated between two byte assignments.
        let gray = |v| [v, v, v, 255.];
        let colors = [gray(36.44186046511628), gray(255.), gray(255.)];
        let mut areas = [(0, 56. / 64.), (1, 7. / 64.), (2, 1. / 64.)];
        observed_fractions(&mut areas, &colors, gray(83.), 4424.596521791142);
        // Independently enumerated all legal triples summing to 256.
        assert_eq!(areas.map(|(_, fraction)| fraction * 256.), [204., 46., 6.]);
    }

    /// Opaque gray samples from a function of the pixel position.
    fn gray(width: usize, height: usize, shade: impl Fn(usize, usize) -> u8) -> Vec<u8> {
        (0..width * height)
            .flat_map(|p| {
                let v = shade(p % width, p / width);
                [v, v, v, 255]
            })
            .collect()
    }

    #[test]
    fn a_diagonal_strip_does_not_predict_color_across_a_gap() {
        // The missing sample makes the determinant slightly positive by rounding.
        let mut ramp = Ramp::default();
        for n in (0..67).filter(|&n| n != 5) {
            let x = f64::from(n);
            ramp = ramp.join(Ramp { n: 1., position: [x, 3. * x], color: [x; 4], ..Default::default() });
        }
        assert!(ramp.plane().is_none());
    }

    #[test]
    fn ramps_that_meet_at_a_step_keep_their_border() {
        // Both halves rise from 60 to 165, so their mean colors are equal.
        let bgra = gray(32, 16, |x, _| 60 + 7 * (x % 16) as u8);
        let labels: Vec<i32> = (0..32 * 16).map(|p| i32::from(p % 32 >= 16)).collect();
        let raster = Raster { bgra: &bgra, width: 32, height: 16 };
        let (_, fitted) = fit(raster, &labels, &BTreeMap::new(), None, None);
        assert_ne!(fitted[15], fitted[16]);
    }

    /// What sharing one ink costs a flat shade of 118 and the given columns beside it.
    fn loss_beside_flat(beyond: u8, columns: std::ops::Range<usize>, shade: impl Fn(usize) -> u8) -> f64 {
        let bgra = gray(12, 32, |x, y| match x {
            _ if columns.contains(&x) => shade(y),
            0..=3 => 118,
            _ => beyond,
        });
        let label = |x: usize| if columns.contains(&x) { 1 } else if x < 4 { 0 } else { 2 };
        let labels: Vec<i32> = (0..12 * 32).map(|p| label(p % 12)).collect();
        let raster = Raster { bgra: &bgra, width: 12, height: 32 };
        let interior: Vec<_> = (0..labels.len()).map(|p| is_interior(raster, &labels, p)).collect();
        let mut counts = vec![0; 3];
        for (&label, _) in labels.iter().zip(&interior).filter(|(_, inside)| **inside) {
            counts[label as usize] += 1;
        }
        ramp_losses(raster, &labels, &interior, &counts)[&(0, 1)]
    }

    #[test]
    fn only_two_paints_lose_a_ramp_by_sharing_an_ink() {
        let ramp = |y: usize| 60 + 4 * y as u8;
        assert!(loss_beside_flat(118, 4..12, ramp) > 0.);
        // A single column between two paints that share its shades is a mark.
        assert!(loss_beside_flat(118, 4..5, ramp) > 0.);
        // Coverage that varies along the edge toward a lighter paint is a blend.
        let coverage = |y: usize| 120 + 4 * y as u8;
        assert_eq!(loss_beside_flat(250, 4..5, coverage), 0.);
        // One flat shade cut in two loses nothing.
        assert_eq!(loss_beside_flat(118, 4..12, |_| 118), 0.);
    }

    #[test]
    fn ramps_that_run_in_different_directions_stay_apart() {
        // One half rises down the page and the other falls. Both average 124.
        let shade = |x: usize, y: usize| if x < 16 { 64 + 8 * y as u8 } else { 184 - 8 * y as u8 };
        let bgra = gray(32, 16, shade);
        let labels: Vec<i32> = (0..32 * 16).map(|p| i32::from(p % 32 >= 16)).collect();
        let raster = Raster { bgra: &bgra, width: 32, height: 16 };
        let (_, fitted) = fit(raster, &labels, &BTreeMap::new(), None, None);
        assert_ne!(fitted[15], fitted[16]);
    }

    #[test]
    fn an_edge_sample_mixes_the_paint_beside_it() {
        // A ramp ends at 200 against white, with one column between them.
        let shade = |x: usize, _| match x {
            0..=20 => 40 + 8 * x as u8,
            21 => 214,
            _ => 255,
        };
        let bgra = gray(32, 16, shade);
        let mut labels: Vec<i32> = (0..32 * 16)
            .map(|p| match p % 32 {
                0..=20 => 0,
                21 => 1,
                _ => 2,
            })
            .collect();
        let raster = Raster { bgra: &bgra, width: 32, height: 16 };
        remove_mixtures(raster, &mut labels);
        // 214 is nearer the end of the ramp than white. The ramp's mean of 120
        // would have put it on the white side.
        assert!(labels.chunks(32).all(|row| row[21] == 0 && row[22] == 2));
    }

    #[test]
    fn a_flat_edge_row_that_rounding_moves_leaves_no_strip() {
        // A captured hem: every sample of row 4 has the same color, one level per channel
        // away from a mixture of the orange above and the empty paper below.
        let row = |y: usize| match y {
            0..4 => [58, 210, 253, 255],
            4 => [43, 157, 189, 192],
            _ => [0; 4],
        };
        let bgra: Vec<u8> = (0..24 * 9).flat_map(|p| row(p / 24)).collect();
        let mut labels: Vec<i32> = (0..24 * 9)
            .map(|p| match p / 24 {
                0..4 => 0,
                4 => 1,
                _ => 2,
            })
            .collect();
        remove_mixtures(Raster { bgra: &bgra, width: 24, height: 9 }, &mut labels);
        assert!(!labels.contains(&1), "{labels:?}");
    }

    #[test]
    fn an_edge_that_runs_into_a_soft_corner_leaves_no_strip() {
        // Brown on black, with a quarter of brown in the row between them. On the right
        // the brown thins out, so there only a brown and clear mixture lies above the row.
        let brown = [47., 70., 106.];
        let mut bgra = Vec::new();
        for p in 0..24 * 10 {
            let (x, y) = (p % 24, p / 24);
            let top = [1., 0.85, 0.6, 0.4, 0.2][(x as usize).saturating_sub(15).min(4)];
            let (cover, alpha) = match y {
                0..=2 => (1., if x < 16 { 1. } else { 0. }),
                3 => (1., if x < 16 { 1. } else if x < 20 { top } else { 0. }),
                4 => (0.25, if x < 20 { 1. } else { 0. }),
                _ => (0., if x < 20 { 1. } else { 0. }),
            };
            bgra.extend(brown.map(|v: f64| (v * cover * alpha).round() as u8));
            bgra.push((255. * alpha).round() as u8);
        }
        let mut labels: Vec<i32> = (0..24 * 10)
            .map(|p| match (p % 24, p / 24) {
                (20.., _) => 0,
                (16.., 0..=2) => 0,
                (16.., 3) => 3,
                (_, 0..=3) => 1,
                (_, 4) => 4,
                _ => 2,
            })
            .collect();
        remove_mixtures(Raster { bgra: &bgra, width: 24, height: 10 }, &mut labels);
        assert!(labels.iter().all(|&k| k < 3), "{labels:?}");
    }

    #[test]
    fn a_faint_edge_on_a_clear_page_leaves_no_strip() {
        // A captured edge: page, a column that a brown line covers by 18 of 255, the line, blue.
        // Its premultiplied colors are rounded down, and all samples alike, so they fit one
        // flat color better than a mixture.
        let row = [[0; 4], [0; 4], [0; 4], [0; 4], [0, 4, 5, 18], [0, 66, 82, 255], [224, 104, 24, 255], [224, 104, 24, 255], [224, 104, 24, 255], [224, 104, 24, 255]];
        let label = [0, 0, 0, 0, 1, 2, 3, 3, 3, 3];
        let bgra: Vec<u8> = (0..60).flat_map(|_| row.into_iter().flatten()).collect();
        let mut labels: Vec<i32> = (0..60).flat_map(|_| label).collect();
        remove_mixtures(Raster { bgra: &bgra, width: 10, height: 60 }, &mut labels);
        assert!(!labels.contains(&1), "{:?}", &labels[..10]);
    }

    #[test]
    fn a_band_of_a_slow_fade_stays() {
        // Bands one level apart. The thin one runs on past the end of the darker one, and
        // there it could as well be the lighter one after rounding.
        let mut labels: Vec<i32> = (0..24 * 9)
            .map(|p| match (p % 24, p / 24) {
                (_, 4) => 2,
                (0..20, 5..) => 1,
                _ => 0,
            })
            .collect();
        let bgra: Vec<u8> = labels
            .iter()
            .flat_map(|&k| {
                let v = [120, 118, 119][k as usize];
                [v, v, v, 255]
            })
            .collect();
        let before = labels.clone();
        remove_mixtures(Raster { bgra: &bgra, width: 24, height: 9 }, &mut labels);
        assert_eq!(labels, before);
    }

    #[test]
    fn a_thin_line_beside_a_soft_edge_is_no_edge() {
        // A captured bar: dark, a soft edge, a gray line of 192, then a light face. The line
        // is within a level of a mixture of dark and light, but the edge is already drawn.
        let dark = [52, 52, 52, 255];
        let light = [220, 219, 218, 255];
        let row = [dark, dark, dark, dark, [86, 86, 86, 255], [193, 193, 192, 255], light, light, light, light];
        let bgra: Vec<u8> = (0..400).flat_map(|p| row[p % 10]).collect();
        let mut labels: Vec<i32> = (0..400)
            .map(|p| match p % 10 {
                0..=3 => 0,
                4 => 1,
                5 => 2,
                _ => 3,
            })
            .collect();
        remove_mixtures(Raster { bgra: &bgra, width: 10, height: 40 }, &mut labels);
        assert!(labels.contains(&2), "{labels:?}");
    }

    /// Samples of the last paint and the parts they form through shared sides, once
    /// corners are joined. `cover` is how much of each sample it fills, on white.
    fn joined_parts(cover: impl Fn(usize, usize) -> f64) -> (usize, usize) {
        let (paper, ink) = ([255.; 3], [40., 120., 240.]);
        let bgra: Vec<u8> = (0..144)
            .flat_map(|p| {
                let share = cover(p % 12, p / 12);
                let mix = |c: usize| ((1. - share) * paper[c] + share * ink[c]).round() as u8;
                [mix(0), mix(1), mix(2), 255]
            })
            .collect();
        let mut labels: Vec<i32> = (0..144).map(|p| i32::from(cover(p % 12, p / 12) > 0.5)).collect();
        let colors = [1., 1., 1., 1., 40. / 255., 120. / 255., 240. / 255., 1.];
        join_corners(Raster { bgra: &bgra, width: 12, height: 12 }, &mut labels, &colors);
        let size = labels.iter().filter(|&&k| k == 1).count();
        let mut parts = 0;
        while let Some(start) = labels.iter().position(|&k| k == 1) {
            parts += 1;
            let mut open = vec![start];
            while let Some(p) = open.pop() {
                if std::mem::replace(&mut labels[p], 2) == 1 {
                    open.extend(beside_edges(p, 12, 144).filter(|&q| labels[q] == 1));
                }
            }
        }
        (size, parts)
    }

    #[test]
    fn a_thin_diagonal_line_stays_in_one_piece() {
        let on = |x: usize, y: usize| (2..10).contains(&x) && (2..10).contains(&y);
        // Eight samples, and one more at each of the seven corners between them.
        let falling = |x: usize, y: usize| match x.abs_diff(y) {
            0 if on(x, y) => 0.9,
            1 if on(x, y) => 0.2,
            _ => 0.,
        };
        assert_eq!(joined_parts(falling), (15, 1));
        assert_eq!(joined_parts(|x, y| falling(11 - x, y)), (15, 1));
        // Dots on a diagonal leave the samples beside their corners clear.
        assert_eq!(joined_parts(|x, y| f64::from(x == y && on(x, y))), (8, 8));
        // Two squares meet at a corner, across a pale line that holds some of their paint.
        let squares = |x: usize, y: usize| match (x, y) {
            (0..=5, 0..=5) | (6.., 6..) => 1.,
            (6, 5) | (5, 6) => 0.4,
            _ => 0.,
        };
        assert_eq!(joined_parts(squares), (72, 2));
        // The ends of a loop meet at a corner, but the loop already holds together.
        let ring = |x: usize, y: usize| match (x, y) {
            (3, 3) => 0.,
            (2, 2) => 0.4,
            (2..=4, 2..=4) => 1.,
            _ => 0.,
        };
        assert_eq!(joined_parts(ring), (7, 1));
    }

    #[test]
    fn a_thin_shadow_keeps_its_region() {
        // White on the left, nothing on the right, and one column between them that
        // white leaves row by row. A shadow of 20% black fills some of the rest of it.
        let keeps_column = |shadow: fn(f64) -> f64| {
            let sample = |x: usize, y: usize| {
                let white = if x == 5 { 0.9 - 0.1 * y as f64 } else { f64::from(x < 5) };
                let dark = if x == 5 { shadow(white) } else { 0. };
                let color = (255. * white).round() as u8;
                [color, color, color, (255. * white + 51. * dark).round() as u8]
            };
            let bgra: Vec<u8> = (0..120).flat_map(|p| sample(p % 12, p / 12)).collect();
            let label = |x: usize| i32::from(x >= 5) + i32::from(x > 5);
            let mut labels: Vec<i32> = (0..120).map(|p| label(p % 12)).collect();
            remove_mixtures(Raster { bgra: &bgra, width: 12, height: 10 }, &mut labels);
            labels.contains(&1)
        };
        assert!(keeps_column(|white| 0.9 * (1. - white)));
        // Without the shadow, the column is the edge of the white shape.
        assert!(!keeps_column(|_| 0.));
        // A dark fill that shows through the soft edge is no mark either. It is
        // strongest halfway across and gone where white is.
        assert!(!keeps_column(|white| 0.9 * white * (1. - white)));
    }

    #[test]
    fn a_highlight_that_ends_on_a_corner_leaves_no_sliver() {
        // A light strip lies above a dark fill, and nothing is on the right. The column
        // between them holds the end of the strip, also beside the dark fill.
        let (light, dark) = ([94., 87., 73.], [76., 69., 53.]);
        let cover = [0., 0., 0.33, 0.65, 0.82, 0.94, 1., 1., 1., 1.];
        let share = [1., 1., 1., 1., 1., 1., 0.65, 0.35, 0.15, 0.];
        let sample = |x: usize, y: usize| {
            let (cover, share) = match x {
                0..5 => (1., if y < 4 { 1. } else { 0. }),
                5 => (cover[y], share[y]),
                _ => (0., 0.),
            };
            let ink = |c: usize| (cover * (share * light[c] + (1. - share) * dark[c])) as f64;
            [ink(0), ink(1), ink(2), 255. * cover].map(|v| v.round() as u8)
        };
        let bgra: Vec<u8> = (0..120).flat_map(|p| sample(p % 12, p / 12)).collect();
        let mut labels: Vec<i32> = (0..120)
            .map(|p| match (p % 12, p / 12) {
                (0..5, 0..4) => 0,
                (0..5, _) => 1,
                (5, 2..) => 2,
                _ => 3,
            })
            .collect();
        remove_mixtures(Raster { bgra: &bgra, width: 12, height: 10 }, &mut labels);
        assert!(!labels.contains(&2), "{labels:?}");
    }

    #[test]
    fn a_corner_of_three_paints_leaves_no_patch() {
        // The top of a black shape on white, under a red one. One sample holds all three.
        let (white, black, red) = ([255.; 3], [44.; 3], [59., 60., 224.]);
        let sample = |x: usize, y: usize| {
            let [w, b, r] = match (x, y) {
                (4, 4) => [0.45, 0.51, 0.04],
                (5, 4) => [0.24, 0.44, 0.32],
                (4, 5) => [0.37, 0.63, 0.],
                (4, 6) => [0.25, 0.75, 0.],
                (4, 7) => [0.13, 0.87, 0.],
                (_, 0..=4) if x > 5 || y < 4 => [0., 0., 1.],
                (0..=3, _) => [1., 0., 0.],
                _ => [0., 1., 0.],
            };
            let ink = |c: usize| (w * white[c] + b * black[c] + r * red[c]) as f64;
            [ink(0), ink(1), ink(2), 255.].map(|v| v.round() as u8)
        };
        let bgra: Vec<u8> = (0..120).flat_map(|p| sample(p % 12, p / 12)).collect();
        let mut labels: Vec<i32> = (0..120)
            .map(|p| match (p % 12, p / 12) {
                (4, 4..=7) | (5, 4) => 3,
                (x, 0..=4) if x > 5 || p / 12 < 4 => 2,
                (0..=3, _) => 0,
                _ => 1,
            })
            .collect();
        remove_mixtures(Raster { bgra: &bgra, width: 12, height: 10 }, &mut labels);
        assert!(!labels.contains(&3), "{labels:?}");
    }

    #[test]
    fn a_paint_that_shows_through_an_edge_leaves_no_dots() {
        // A black ring on a yellow disc with the same outer edge, on a clear page.
        let size = 48;
        let regions = |shift: f64| {
            let bgra: Vec<u8> = (0..size * size)
                .flat_map(|p| {
                    let disc = |radius: f64| {
                        let inside = (0..256).filter(|i| {
                            let x = (p % size) as f64 + (f64::from(i % 16) + 0.5) / 16. - 24. - shift;
                            let y = (p / size) as f64 + (f64::from(i / 16) + 0.5) / 16. - 24.;
                            x * x + y * y < radius * radius
                        });
                        inside.count() as f64 / 256.
                    };
                    let ring = disc(20.) - disc(16.);
                    let yellow = disc(20.) * (1. - ring);
                    [43. * yellow, 234. * yellow, 252. * yellow, 255. * (ring + yellow)].map(|v| v.round() as u8)
                })
                .collect();
            let raster = Raster { bgra: &bgra, width: size, height: size };
            let mut labels = crate::region_tree::partition(raster, &mut |_, _| Ok(())).unwrap();
            remove_mixtures(raster, &mut labels);
            labels.into_iter().collect::<std::collections::BTreeSet<_>>().len()
        };
        assert_eq!([0., 0.2, 0.4].map(regions), [3; 3]);
    }

    #[test]
    fn a_dark_mark_on_an_edge_is_no_trace() {
        // Gray under a darker bar, on white. A trace of the bar gets the mark no darker than 142.
        let (width, height) = (24, 24);
        let grid = |bar, gray, mark, white| -> Vec<i32> {
            (0..width * height)
                .map(|p| match (p % width, p / width) {
                    (_, 0..=5) => bar,
                    (12, 14) => mark,
                    (0..=11, _) => gray,
                    _ => white,
                })
                .collect()
        };
        let bgra: Vec<u8> = grid(75, 150, 125, 255).into_iter().flat_map(|v| [v as u8, v as u8, v as u8, 255]).collect();
        let mut labels = grid(0, 1, 2, 3);
        remove_mixtures(Raster { bgra: &bgra, width, height }, &mut labels);
        assert!(labels.contains(&2));
    }

    #[test]
    fn a_short_faint_line_is_no_trace_of_the_shape_it_touches() {
        // Pale blue and white meet under a black bar, with a gray line on that edge.
        let (width, height) = (24, 24);
        let color = |p: usize| match (p % width, p / width) {
            (_, 0..=9) => [0, 0, 0, 255],
            (0..=11, _) => [255, 245, 235, 255],
            // As dark as a trace of the black can get.
            (12, _) => [191, 186, 181, 255],
            _ => [255, 255, 255, 255],
        };
        let bgra: Vec<u8> = (0..width * height).flat_map(color).collect();
        let mut labels: Vec<i32> = (0..width * height)
            .map(|p| match (p % width, p / width) {
                (_, 0..=9) => 0,
                (0..=11, _) => 1,
                (12, _) => 2,
                _ => 3,
            })
            .collect();
        remove_mixtures(Raster { bgra: &bgra, width, height }, &mut labels);
        assert!(labels.contains(&2));
    }

    #[test]
    fn two_shapes_with_one_edge_leave_no_line() {
        // A red stroke with a round end on top of the same stroke in black, on a clear page.
        let (width, height) = (32, 40);
        let lines = |x: f64, lean: f64| {
            let bgra: Vec<u8> = (0..width * height)
                .flat_map(|p| {
                    let inside = (0..256).filter(|i| {
                        let across = (p % width) as f64 + (f64::from(i % 16) + 0.5) / 16. - x;
                        let down = (p / width) as f64 + (f64::from(i / 16) + 0.5) / 16. - 30.;
                        // The nearest point of the middle line of the stroke.
                        let along = ((across * lean - down) / (1. + lean * lean)).max(0.);
                        (across - lean * along).powi(2) + (down + along).powi(2) < 16.
                    });
                    let cover = inside.count() as f64 / 256.;
                    let alpha = cover + (1. - cover) * cover;
                    [39. * cover, 47. * cover, 210. * cover, 255. * alpha].map(|v| v.round() as u8)
                })
                .collect();
            let raster = Raster { bgra: &bgra, width, height };
            let mut labels = crate::region_tree::partition(raster, &mut |_, _| Ok(())).unwrap();
            remove_mixtures(raster, &mut labels).len()
        };
        assert_eq!([8., 8.33, 8.67].map(|x| lines(x, 0.04)), [0; 3]);
    }

    #[test]
    fn a_tick_at_the_end_of_a_thin_line_stays() {
        // Both are thinner than a sample, so the tick is not the soft end of the line.
        let (width, height) = (24, 14);
        let sample = |x: usize, y: usize| match (x, y) {
            (2..=15, 9) => (191, 1),
            (16, 9) => (193, 2),
            (17, 9) => (195, 2),
            (18, 9) => (198, 2),
            (19, 9) => (51, 3),
            (18, 6..=8) => (94, 3),
            (19, 8) => (50, 3),
            (19, 6..=7) => (50, 0),
            (18, 5) => (47, 0),
            (19, 5) => (25, 0),
            (20, 6..=7) => (2, 0),
            _ => (0, 0),
        };
        let samples: Vec<_> = (0..width * height).map(|p| sample(p % width, p / width)).collect();
        let bgra: Vec<u8> = samples.iter().flat_map(|s| [0, 0, 0, s.0]).collect();
        let mut labels: Vec<i32> = samples.iter().map(|s| s.1).collect();
        remove_mixtures(Raster { bgra: &bgra, width, height }, &mut labels);
        assert!((6..9).all(|y| labels[y * width + 18] == 3), "{labels:?}");
    }

    /// Two paints meet along a side that moves `slope` to the right with each row, with a line
    /// of a third paint between them. In the last ten rows the right side has the paint
    /// `below`. Gives the regions of the line's
    /// paint, by how many rows each reaches, and how many regions there are in all.
    fn line_regions([left, line, right]: [[f64; 4]; 3], below: [f64; 4], slope: f64, wide: fn(f64) -> f64) -> (Vec<usize>, usize) {
        let (width, height) = (32, 40);
        let sample = |x: usize, y: usize| {
            let mut sum = [0_f64; 4];
            for i in 0..256 {
                let across = x as f64 + (f64::from(i % 16) + 0.5) / 16.;
                let down = y as f64 + (f64::from(i / 16) + 0.5) / 16.;
                let side = 10. + slope * down;
                let paint = if across < side {
                    left
                } else if across < side + wide(down) {
                    line
                } else if y + 10 < height {
                    right
                } else {
                    below
                };
                (0..4).for_each(|c| sum[c] += paint[c] / 256.);
            }
            sum.map(|v| v.round() as u8)
        };
        let bgra: Vec<u8> = (0..width * height).flat_map(|p| sample(p % width, p / width)).collect();
        let raster = Raster { bgra: &bgra, width, height };
        let mut labels = crate::region_tree::partition(raster, &mut |_, _| Ok(())).unwrap();
        let lines = remove_mixtures(raster, &mut labels);
        let (colors, labels) = fit(raster, &labels, &lines, None, None);
        let rows = |k: i32| labels.chunks(width).filter(|row| row.contains(&k)).count();
        let near = |k: usize| (0..4).all(|c| (255. * f64::from(colors[4 * k + c]) - line[c]).abs() <= 6.);
        let all = labels.iter().collect::<std::collections::BTreeSet<_>>().len();
        let found = (0..colors.len() / 4).filter(|&k| near(k)).map(|k| rows(k as i32)).filter(|&n| n > 0);
        (found.collect(), all)
    }

    #[test]
    fn a_slanted_line_thinner_than_a_sample_is_one_region() {
        let regions = |paints: [[f64; 4]; 3], wide| line_regions(paints, paints[2], 0.2, wide);
        // The darker edge of a coral blade on dark ground. No sample shows it alone.
        let blade = [[87., 87., 218., 255.], [63., 63., 63., 255.], [79., 79., 79., 255.]];
        assert_eq!(regions(blade, |_| 0.8), (vec![40], 3));
        // The wide end shows its paint, and the thin end is part of it.
        assert_eq!(regions(blade, |down| 0.6 + 0.035 * down), (vec![40], 3));
        // The page shows through a seam between two shapes. Curves cannot hold a line this thin.
        let seam = [[0., 0., 0., 255.], [0.; 4], [39., 47., 209., 255.]];
        assert_eq!(regions(seam, |_| 0.25), (vec![], 2));
    }

    #[test]
    fn a_thin_line_ends_where_a_third_paint_begins() {
        // The shadow along a blue card on light gray paper, which ends above the page.
        let paints = [[253., 151., 52., 255.], [182., 182., 182., 255.], [228., 228., 228., 255.]];
        let (rows, _) = line_regions(paints, [80., 200., 90., 255.], 0.125, |_| 0.55);
        assert!(matches!(rows[..], [27..=30]), "{rows:?}");
    }

    /// The regions of a drawing on the clear page, from the paint at each place of it.
    fn drawn_regions(width: usize, height: usize, paint: impl Fn(f64, f64) -> [f64; 4]) -> Vec<i32> {
        let sample = |p: usize| {
            let mut sum = [0_f64; 4];
            for i in 0..256 {
                let x = (p % width) as f64 + (f64::from(i % 16) + 0.5) / 16.;
                let y = (p / width) as f64 + (f64::from(i / 16) + 0.5) / 16.;
                let v = paint(x, y);
                (0..4).for_each(|c| sum[c] += v[c] / 256.);
            }
            sum.map(|v| v.round() as u8)
        };
        let bgra: Vec<u8> = (0..width * height).flat_map(sample).collect();
        let raster = Raster { bgra: &bgra, width, height };
        let mut labels = crate::region_tree::partition(raster, &mut |_, _| Ok(())).unwrap();
        let lines = remove_mixtures(raster, &mut labels);
        fit(raster, &labels, &lines, None, None).1
    }

    #[test]
    fn a_line_leaves_no_scraps_beside_it() {
        // The outline under a ribbon, which touches the bottom of the image where it is lowest.
        // Its soft side lies flat there and looks like a paint of its own.
        let labels = drawn_regions(160, 30, |x, y| {
            let low = 29.8 - (x - 80.).powi(2) / 200.;
            if y < low - 0.8 { [204., 213., 215., 255.] } else if y < low { [0., 0., 0., 255.] } else { [0.; 4] }
        });
        // The ribbon, the line and the page are all that a column shows.
        for x in 0..160 {
            let column: std::collections::BTreeSet<i32> = (0..30).map(|y| labels[y * 160 + x]).collect();
            assert!(column.len() <= 3, "column {x}: {column:?}");
        }
    }

    #[test]
    fn an_upright_line_between_two_paints_is_one_region() {
        // The right side of a lavender box on the clear page. Its outline is 1.4 samples wide and
        // lies in two of them, so no sample along it is black. A pink shape ends near its top.
        let black = [0., 0., 0., 255.];
        let labels = drawn_regions(30, 50, |x, y| {
            if y < 5. && x < 11. {
                [178., 178., 255., 255.]
            } else if (5. ..9.).contains(&y) || (20.42..21.84).contains(&x) && y > 5. {
                black
            } else if x < 21. && y > 5. {
                [255., 217., 217., 255.]
            } else {
                [0.; 4]
            }
        });
        let bar = labels[7 * 30 + 15];
        for y in 9..50 {
            assert_eq!(labels[y * 30 + 20..][..2], [bar; 2], "row {y}");
        }
    }

    #[test]
    fn a_dot_inside_a_thin_outline_does_not_tint_its_edge() {
        // A small knob on a post, with a hole smaller than a sample. The hole is all that lies
        // near the edge and touches no other region. Further down it would spill over a second
        // sample, and that still tints the edge.
        for i in 0..12 {
            let (cx, cy) = (6. + f64::from(i % 4) / 4., 7. + f64::from(i / 4) / 4.);
            let labels = drawn_regions(20, 16, |x, y| {
                let far = (x - cx).hypot(y - cy);
                let black = far < 2.05 || x > cx + 0.8 && y > cy;
                if far < 0.4 { [0., 215., 255., 255.] } else if black { [0., 0., 0., 255.] } else { [255.; 4] }
            });
            // Only one region meets the page.
            let beside: std::collections::BTreeSet<i32> = (0..labels.len())
                .filter(|&p| labels[p] == labels[0])
                .flat_map(|p| beside_edges(p, 20, labels.len()))
                .map(|q| labels[q])
                .filter(|&k| k != labels[0])
                .collect();
            assert_eq!(beside.len(), 1, "knob at {cx}, {cy}");
        }
    }

    /// The labels of a 12 by 12 drawing in shares of one ink over black, after the cleanup.
    fn cleaned(ink: [f64; 3], sample: impl Fn(usize, usize) -> (f64, i32)) -> impl Fn(usize, usize) -> i32 {
        let samples: Vec<_> = (0..144).map(|p| sample(p % 12, p / 12)).collect();
        let bgra: Vec<u8> = samples
            .iter()
            .flat_map(|&(share, _)| [ink[0] * share, ink[1] * share, ink[2] * share, 255.].map(|v| v.round() as u8))
            .collect();
        let mut labels: Vec<i32> = samples.iter().map(|s| s.1).collect();
        remove_mixtures(Raster { bgra: &bgra, width: 12, height: 12 }, &mut labels);
        move |x, y| labels[12 * y + x]
    }

    #[test]
    fn an_edge_that_meets_an_outline_is_cut_off_it() {
        // Black meets yellow at column 4, and a thin black bar starts at that edge.
        let label = cleaned([0., 215., 255.], |x, y| match (x, y) {
            (0..=3, _) => (0., 0),
            (4..=9, 6..=7) => (0., 2),
            (4, _) => (0.45, 2),
            (_, 0..=5) => (1., 1),
            _ => (1., 3),
        });
        assert!((0..12).filter(|y| !(6..=7).contains(y)).all(|y| label(4, y) != 2));
        assert!((5..=9).all(|x| label(x, 6) == 2 && label(x, 7) == 2));
    }

    #[test]
    fn a_thin_line_that_goes_on_from_an_edge_stays() {
        // A red shape narrows to a line thinner than a sample, with black on both sides.
        let label = cleaned([0., 0., 238.], |x, y| match (x, y) {
            (0..=3, _) => (0., 0),
            (4, 0..=3) => (0.5, 2),
            (4, _) => (0.25, 2),
            (_, 0..=3) => (1., 1),
            _ => (0., 3),
        });
        assert!((0..4).all(|y| label(4, y) != 2));
        assert!((5..12).all(|y| label(4, y) == 2));
    }

    #[test]
    fn no_line_steps_across_from_one_line_to_another() {
        // Two black lines cross from a gray panel to the clear page. The edge of the panel is a
        // soft line that touches both. Premultiplied gray and opacity of each sample, from a
        // drawing.
        let rows = [
            "b0ff 94ff 55ff 2dff d8ff deff deff deff deff deff 405d 0000 0000 0000 00a8 0098 0000 0000 0000 0000",
            "bcff b0ff adff b0ff dbff deff deff deff deff deff 405d 0000 0000 002b 00f1 0016 0000 0000 0000 0000",
            "ffff efff c1ff b0ff c1ff deff deff deff deff deff 405d 0000 0000 00b8 0078 0000 0000 0000 0000 0000",
            "ffff ffff ffff c3ff b0ff d0ff deff deff deff deff 405d 0000 0048 00df 0008 0000 0000 0000 0000 0002",
            "ffff ffff ffff f5ff b2ff bbff deff deff deff deff 405d 0003 00d4 0060 0000 0000 0000 0000 0000 0088",
            "ffff ffff ffff ffff c3ff b2ff deff deff deff deff 405d 0068 00d4 0003 0000 0000 0000 0000 0061 00f1",
            "ffff ffff ffff ffff d2ff b0ff d7ff deff deff deff 3c65 00e9 0048 0000 0000 0000 0000 0045 00f5 0045",
            "ffff ffff ffff ffff cbff b0ff daff deff deff deff 1eb3 00b8 0000 0000 0000 0000 0025 00f1 0061 0000",
            "ffff ffff ffff ffff bbff b6ff deff deff deff caff 03f8 002b 0000 0000 0000 0014 00da 0080 0000 0000",
            "ffff ffff ffff ebff b0ff beff deff deff deff 5aff 1abd 0000 0000 0000 0009 00c6 00ac 0000 0000 0000",
            "ffff ffff f9ff b9ff afff d2ff deff deff b8ff 0aff 3a6b 0000 0000 0000 00ac 00c6 0009 0000 0000 0000",
            "ffff ebff b8ff b0ff c7ff deff deff deff 3eff 68ff 405d 0000 0000 0080 00da 0014 0000 0000 0000 0000",
            "b6ff b0ff b2ff cbff deff deff deff 9fff 13ff d1ff 405d 0000 0061 00f1 0025 0000 0000 0000 0000 0000",
            "bbff c4ff d9ff deff deff deff dbff 26ff 83ff deff 405d 0039 00f5 0045 0000 0000 0000 0000 0000 0000",
            "deff deff deff deff deff deff 8aff 26ff dbff deff 3674 00eb 0061 0000 0000 0000 0000 0000 0000 0000",
            "deff deff deff deff deff d7ff 1cff 9fff deff ccff 09e7 0088 0000 0000 0000 0000 0000 0000 0000 0000",
            "deff deff deff deff deff 75ff 37ff deff d9ff 32ff 15ca 0002 0000 0000 0000 0000 0000 0000 0000 0000",
            "deff deff deff deff caff 0dff acff deff 54ff 32ff 3d62 0000 0000 0000 0000 0000 0000 0000 0000 0000",
            "deff deff deff deff 5aff 4cff deff 6fff 19ff ccff 405d 0000 0000 0000 0000 0000 0000 0000 0000 0000",
            "deff deff deff b8ff 0aff c2ff 89ff 0dff b6ff deff 405d 0000 0000 0000 0000 0000 0000 0000 0000 0000",
            "deff deff deff 45ff 68ff acff 09ff a2ff deff deff 405d 0000 0000 0000 0000 0000 0000 0000 0000 0000",
            "a9ff d3ff acff 13ff b2ff 12ff 83ff deff deff deff 405d 0000 0000 0000 0000 0000 0000 0000 0000 0000",
            "00ff 03ff 16ff 74ff 20ff 61ff deff deff deff deff 405d 0000 0000 0000 0000 0000 0000 0000 0000 0000",
            "58ff 12ff 00ff 06ff 3dff dcff deff deff deff deff 405d 0000 0000 0000 0000 0000 0000 0000 0000 0000",
        ];
        let (width, height) = (20, rows.len());
        let bgra: Vec<u8> = rows
            .iter()
            .flat_map(|row| row.split(' '))
            .flat_map(|sample| {
                let v = u16::from_str_radix(sample, 16).unwrap();
                let gray = (v >> 8) as u8;
                [gray, gray, gray, v as u8]
            })
            .collect();
        let raster = Raster { bgra: &bgra, width, height };
        let mut labels = crate::region_tree::partition(raster, &mut |_, _| Ok(())).unwrap();
        remove_mixtures(raster, &mut labels);
        // One sample of each line, well above where they meet.
        assert_ne!(labels[9 * width + 9], labels[9 * width + 15], "{labels:?}");
    }

    #[test]
    fn a_dash_that_touches_an_outline_keeps_its_paint() {
        // A gray dash starts at the black outline of a green disc on a white page. Black
        // explains most of the dash too, but gray explains all of it.
        let (width, height) = (32, 32);
        for shift in (0..16).map(|i| f64::from(i) / 16.) {
            let sample = |p: usize| {
                let mut sum = [0_f64; 3];
                for i in 0..256 {
                    let x = (p % width) as f64 + (f64::from(i % 16) + 0.5) / 16. - 10. - shift;
                    let y = (p / width) as f64 + (f64::from(i / 16) + 0.5) / 16. - 12.;
                    // Along the dash, which runs 30 degrees down toward the middle of the disc.
                    let (along, across) = (0.866 * x + 0.5 * y, 0.866 * y - 0.5 * x);
                    let inside = 100. - (along - 100.).hypot(across);
                    let paint = match inside {
                        ..0. => [252.; 3],
                        ..1.5 => [0.; 3],
                        _ if along < 11. && across.abs() < 0.67 => [128.; 3],
                        _ => [178., 255., 178.],
                    };
                    (0..3).for_each(|c| sum[c] += paint[c] / 256.);
                }
                let [b, g, r] = sum.map(|v| v.round() as u8);
                [b, g, r, 255]
            };
            let bgra: Vec<u8> = (0..width * height).flat_map(sample).collect();
            let raster = Raster { bgra: &bgra, width, height };
            let mut labels = crate::region_tree::partition(raster, &mut |_, _| Ok(())).unwrap();
            let lines = remove_mixtures(raster, &mut labels);
            let (colors, labels) = fit(raster, &labels, &lines, None, None);
            // The middle of the dash, five pixels from the outline.
            let k = labels[15 * width + (10. + shift + 6. * 0.866) as usize] as usize;
            let paint = [0, 1, 2].map(|c| 255. * colors[4 * k + c]);
            assert!(paint.iter().all(|v| (v - 128.).abs() < 24.), "{shift} {paint:?}");
        }
    }

    #[test]
    fn a_fade_does_not_dissolve_band_by_band() {
        // Nine rows between two flat paints. Each is an exact mixture of its neighbors.
        let row = |y: usize| y.clamp(3, 13) - 3;
        let bgra = gray(12, 17, |_, y| 50 + 20 * row(y) as u8);
        let mut labels: Vec<i32> = (0..12 * 17).map(|p| row(p / 12) as i32).collect();
        remove_mixtures(Raster { bgra: &bgra, width: 12, height: 17 }, &mut labels);
        let bands: std::collections::BTreeSet<i32> = labels.iter().copied().collect();
        assert!(bands.len() >= 6, "{bands:?}");
    }

    #[test]
    fn a_thin_ring_does_not_dissolve_into_beads() {
        // A captured corner of a dark panel in a light ring in a half clear dark ring.
        // Paint 2 is the turn of the clear ring. Its samples are exact mixtures, but most of
        // them would meet the paint of the ring's straight parts only at a corner.
        #[rustfmt::skip]
        let samples: [[(u8, u8); 12]; 9] = [
            [(0, 0); 12],
            [(0, 128), (0, 128), (0, 126), (0, 108), (0, 88), (0, 59), (0, 5), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0)],
            [(135, 249), (142, 249), (144, 248), (117, 248), (88, 229), (40, 176), (0, 112), (0, 34), (0, 0), (0, 0), (0, 0), (0, 0)],
            [(0, 239), (0, 239), (0, 239), (2, 239), (73, 244), (167, 250), (132, 234), (7, 134), (0, 30), (0, 0), (0, 0), (0, 0)],
            [(0, 239), (0, 239), (0, 239), (0, 239), (0, 239), (11, 240), (164, 250), (136, 234), (0, 109), (0, 2), (0, 0), (0, 0)],
            [(0, 239), (0, 239), (0, 239), (0, 239), (0, 239), (0, 239), (17, 240), (209, 252), (38, 180), (0, 46), (0, 0), (0, 0)],
            [(0, 239), (0, 239), (0, 239), (0, 239), (0, 239), (0, 239), (0, 239), (138, 248), (120, 230), (0, 83), (0, 0), (0, 0)],
            [(0, 239), (0, 239), (0, 239), (0, 239), (0, 239), (0, 239), (0, 239), (66, 243), (174, 246), (0, 109), (0, 0), (0, 0)],
            [(0, 239), (0, 239), (0, 239), (0, 239), (0, 239), (0, 239), (0, 239), (20, 240), (202, 251), (0, 126), (0, 0), (0, 0)],
        ];
        let bgra: Vec<u8> = samples.iter().flatten().flat_map(|&(v, a)| [v, v, v, a]).collect();
        #[rustfmt::skip]
        let mut labels = vec![
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            1, 1, 1, 2, 2, 2, 0, 0, 0, 0, 0, 0,
            3, 3, 3, 4, 4, 2, 2, 2, 0, 0, 0, 0,
            5, 5, 5, 5, 4, 4, 4, 2, 2, 0, 0, 0,
            5, 5, 5, 5, 5, 5, 4, 4, 2, 0, 0, 0,
            5, 5, 5, 5, 5, 5, 5, 4, 2, 2, 0, 0,
            5, 5, 5, 5, 5, 5, 5, 4, 4, 2, 0, 0,
            5, 5, 5, 5, 5, 5, 5, 4, 4, 2, 0, 0,
            5, 5, 5, 5, 5, 5, 5, 4, 6, 7, 0, 0,
        ];
        let ring = |labels: &[i32]| labels.iter().map(|&k| k == 2).collect::<Vec<_>>();
        let before = ring(&labels);
        remove_mixtures(Raster { bgra: &bgra, width: 12, height: 9 }, &mut labels);
        assert_eq!(ring(&labels), before, "{labels:?}");
    }

    #[test]
    fn a_rim_that_fades_along_a_panel_stays() {
        // A light rim, one sample wide, between a half clear edge and a dark panel. Its lower
        // part could pass for a very long wedge of its upper part.
        let rim = |y: usize| if y < 15 { 128 - 4 * y } else { 68 - 62 * (y - 15) / 87 };
        let sample = |x: usize, y: usize| match (x, y) {
            (0..=1, _) => [0; 4],
            (2, _) => [0, 0, 0, 128],
            (3, ..103) => {
                let v = rim(y) as u8;
                [v, v, v, 229 + v / 10]
            }
            _ => [0, 0, 0, 229],
        };
        let bgra: Vec<u8> = (0..8 * 110).flat_map(|p| sample(p % 8, p / 8)).collect();
        let mut labels: Vec<i32> = (0..8 * 110)
            .map(|p| match (p % 8, p / 8) {
                (0..=1, _) => 0,
                (2, _) => 1,
                (3, ..15) => 2,
                (3, 15..103) => 3,
                _ => 4,
            })
            .collect();
        remove_mixtures(Raster { bgra: &bgra, width: 8, height: 110 }, &mut labels);
        assert_eq!(labels.iter().filter(|&&k| k == 3).count(), 88, "{labels:?}");
    }

    #[test]
    fn a_small_mark_on_an_edge_stays_but_a_seam_does_not() {
        // One column between two paints, as captured. Its samples are region 2.
        let kept = |left: [u8; 4], right: [u8; 4], column: &[[u8; 4]]| {
            let h = column.len() + 4;
            let row = |p: usize| (p / 12).clamp(2, h - 3) - 2;
            let bgra: Vec<u8> = (0..12 * h)
                .flat_map(|p| match p % 12 {
                    0..5 => left,
                    5 if (2..h - 2).contains(&(p / 12)) => column[row(p)],
                    _ => right,
                })
                .collect();
            let mut labels: Vec<i32> = (0..12 * h)
                .map(|p| match p % 12 {
                    0..5 => 0,
                    5 if (2..h - 2).contains(&(p / 12)) => 2,
                    _ => 1,
                })
                .collect();
            remove_mixtures(Raster { bgra: &bgra, width: 12, height: h }, &mut labels);
            labels.contains(&2)
        };
        // The end of a purple mark between gray and blue.
        let purple = [
            [220, 185, 175, 255],
            [185, 88, 74, 255],
            [203, 142, 133, 255],
            [221, 200, 197, 255],
        ];
        assert!(kept([229, 229, 229, 255], [244, 160, 62, 255], &purple));
        // A renderer drew black over red. Both edges are soft, so the paper shows through.
        let seam = [
            [27, 33, 150, 222],
            [21, 25, 117, 206],
            [16, 20, 92, 197],
            [16, 20, 91, 197],
            [16, 19, 88, 197],
            [15, 19, 87, 195],
            [13, 16, 77, 193],
            [8, 11, 54, 191],
        ];
        assert!(!kept([0, 0, 0, 255], [39, 47, 210, 255], &seam));
    }

    #[test]
    fn the_last_sample_of_a_wedge_is_no_dot() {
        // A captured fingertip: tan under a black nail. The sample at (4, 4) holds more
        // tan than anything else, but the tan region touches it only at a corner.
        let ink = |tan: f64, black: f64| {
            let part = |c: f64| (tan * c).round() as u8;
            [part(144.), part(187.), part(222.), (255. * (tan + black)).round() as u8]
        };
        let sample = |x: usize, y: usize| match (x, y) {
            (4, 4) => ink(0.40, 0.29),
            (5, 5) => ink(0.69, 0.10),
            (6, 5) => ink(0.57, 0.43),
            (7, 5) => ink(0.51, 0.49),
            (8, 5) => ink(0.91, 0.09),
            (4, 5) => ink(0.03, 0.),
            (5, 6) => ink(0.04, 0.),
            (6, 6) => ink(0.60, 0.),
            (9, 4) => ink(0.66, 0.34),
            (0..4, _) | (_, 6) if x < 6 => [0; 4],
            (_, 0..=4) if x < 9 => ink(0., 1.),
            (_, 0..=3) => ink(0., 1.),
            (_, 4..=8) if x > 6 => ink(1., 0.),
            _ => [0; 4],
        };
        let label = |x: usize, y: usize| match (x, y) {
            (4, 4) => 3,
            (5..=7, 5) | (6, 6) => 4,
            (0..=4, 5) | (0..4, _) | (0..=5, 6) => 0,
            (_, 0..=3) => 1,
            (0..9, 4) => 1,
            (0..=6, _) | (_, 9..) => 0,
            _ => 2,
        };
        let bgra: Vec<u8> = (0..144).flat_map(|p| sample(p % 12, p / 12)).collect();
        let mut labels: Vec<i32> = (0..144).map(|p| label(p % 12, p / 12)).collect();
        remove_mixtures(Raster { bgra: &bgra, width: 12, height: 12 }, &mut labels);
        // Black and nothing both share a side with it.
        assert!(labels[4 * 12 + 4] < 2, "{labels:?}");
        assert_eq!(labels[5 * 12 + 5], 2, "{labels:?}");
    }

    #[test]
    fn an_edge_sample_joins_a_paint_that_shares_its_side() {
        // Paint 0 meets the sample at (6, 6) only at a corner, paint 1 lies to its
        // left and below, and white lies above and to its right.
        let label = |x: usize, y: usize| match (x, y) {
            (6, 6) => 3,
            (0..=5, 0..=5) => 0,
            (_, 0..=5) | (7.., 6) => 2,
            _ => 1,
        };
        let owner = |beside: [u8; 3]| {
            let mut labels: Vec<i32> = (0..144).map(|p| label(p % 12, p / 12)).collect();
            let paints = [[140; 3], beside, [255; 3], [170; 3]];
            let bgra: Vec<u8> = labels
                .iter()
                .flat_map(|&k| {
                    let [b, g, r] = paints[k as usize];
                    [b, g, r, 255]
                })
                .collect();
            remove_mixtures(Raster { bgra: &bgra, width: 12, height: 12 }, &mut labels);
            labels[6 * 12 + 6]
        };
        // The sample mixes paint 0 with white exactly. A near match beside it still
        // takes it, so no one-pixel region is left on the edge.
        assert_eq!(owner([148, 140, 140]), 1);
        // A paint from the far side of the edge does not.
        assert_eq!(owner([250, 240, 240]), 0);
        // Nor does one that differs from paint 0 by more than the edge itself.
        assert_eq!(owner([0, 0, 60]), 0);
    }
}
