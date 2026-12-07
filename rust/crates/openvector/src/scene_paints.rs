//! Estimate a local paint dictionary and its active shared boundaries together.
use crate::region_data::{Raster, palette_from_byte_colors};
use std::collections::BTreeMap;
type Ink = [u8; 4];
type Vector = [f64; 4];

#[derive(Default)]
struct Region {
    diagonal: f64,
    source: Vector,
    gram: BTreeMap<usize, f64>,
    border: BTreeMap<usize, usize>,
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

pub(super) fn fit(r: Raster<'_>, labels: &[i32], seeds: Option<&[f32]>) -> (Vec<f32>, Vec<i32>) {
    let n = labels.iter().copied().max().unwrap_or(0) as usize + 1;
    let mut regions: Vec<Region> = (0..n).map(|_| Region::default()).collect();
    // Estimate observation noise on pixels whose four edge-neighbors agree.
    // This variance weights the footprint prior when neighboring paints overlap.
    let mut counts = vec![0usize; n];
    let mut centers = vec![[0.; 4]; n];
    let mut all_count = vec![0usize; n];
    let mut all = vec![[0.; 4]; n];
    let mut squares = 0.;
    for (p, &label) in labels.iter().enumerate() {
        let k = label as usize;
        let x = p % r.width;
        let y = p / r.width;
        let v = std::array::from_fn(|c| f64::from(r.bgra[p * 4 + c]));
        all_count[k] += 1;
        for c in 0..4 {
            all[k][c] += v[c];
        }
        let interior = (x == 0 || labels[p - 1] == label)
            && (x + 1 == r.width || labels[p + 1] == label)
            && (y == 0 || labels[p - r.width] == label)
            && (y + 1 == r.height || labels[p + r.width] == label);
        if interior {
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
            centers[k] = all[k].map(|c| c / all_count[k] as f64);
        }
    }
    let noise = squares.max(0.) / samples.max(1) as f64 + 6. / 12.;
    let mut power = 0.;
    let mut information = 0.;
    for (pixel, &id) in labels.iter().enumerate() {
        let x = pixel % r.width;
        let y = pixel / r.width;
        let id = id as usize;
        let target = std::array::from_fn(|c| r.bgra[4 * pixel + c] as f64);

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
    // Likelihood cost of an extra bit under the measured reconstruction noise.
    let bit_cost = 2. * std::f64::consts::LN_2 * (error.max(0.) / (6. * information) + 1. / 12.);
    loop {
        let mut changes = 0;
        for (i, r) in regions.iter().enumerate() {
            if r.diagonal == 0. {
                continue;
            }
            let old = inks[i];
            let desired = conditional(i, &inks);
            let mut borders_by_ink = BTreeMap::<Ink, usize>::new();
            for (&neighbor, &length) in &r.border {
                *borders_by_ink.entry(inks[neighbor]).or_default() += length;
            }
            let border_length = borders_by_ink.values().sum::<usize>();
            let cost = |ink: Ink| {
                let v = residual(ink.map(f64::from), desired);
                let uses = refs.get(&ink).copied().unwrap_or_default() - usize::from(ink == old);
                let outline = border_length - borders_by_ink.get(&ink).copied().unwrap_or(0);
                // A new BGRA paint is four bytes. A grid boundary step has four directions.
                r.diagonal * inner(v, v)
                    + bit_cost * (32 * usize::from(uses == 0) + 2 * outline) as f64
            };
            let mut best = (cost(old), old);
            for candidate in std::iter::once(quantize(desired))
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

/// Remove a region if every sample is compatible with coverage by the two
/// adjacent paints. Only paints inside the reconstruction footprint can
/// explain it. The shared curve will fit each resulting half-coverage crossing.
pub(super) fn remove_mixtures(r: Raster<'_>, labels: &mut [i32]) {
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
    let mean: Vec<_> = sums
        .iter()
        .zip(&pts)
        .map(|(s, v)| s.map(|x| x / v.len().max(1) as f64))
        .collect();
    let mut order: Vec<_> = (0..n).collect();
    order.sort_unstable_by_key(|&k| (pts[k].len(), k));
    for k in order {
        if pts[k].is_empty() {
            continue;
        }
        let mut assignment = Vec::new();
        let mut error = 0.;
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
            let mut proposal = None;
            let mut best = f64::INFINITY;
            for (i, &a) in neighbors[..count].iter().enumerate() {
                for &b in &neighbors[i + 1..count] {
                    let axis = residual(mean[b], mean[a]);
                    let len = inner(axis, axis);
                    if len == 0. {
                        continue;
                    }
                    let off = residual(v, mean[a]);
                    let t = inner(off, axis) / len;
                    if !(0. ..=1.).contains(&t) {
                        continue;
                    }
                    let rem = std::array::from_fn(|c| off[c] - t * axis[c]);
                    let e = inner(rem, rem);
                    if e < best {
                        best = e;
                        proposal = Some(if t < 0.5 { a } else { b });
                    }
                }
            }
            if let Some(j) = proposal {
                assignment.push(j);
                error += best;
            } else {
                break;
            }
        }
        if assignment.len() != pts[k].len() {
            continue;
        }
        let size = assignment.len() as f64;
        // The mixture coefficient is determined by the shared curve, whose
        // chain also replaces one of the old outlines.
        let increase =
            3. * size * ((error / (6. * size) + 1. / 12.) / (flat / (6. * size) + 1. / 12.)).log2();
        if increase <= 32. + border as f64 {
            for (p, j) in std::mem::take(&mut pts[k]).into_iter().zip(assignment) {
                labels[p] = j as i32;
                pts[j].push(p);
            }
        }
    }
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
}
