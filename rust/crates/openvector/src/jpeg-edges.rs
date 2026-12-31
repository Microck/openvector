//! Recover the paints on the two sides of a JPEG edge. Averaging at the
//! edge and coarse color samples can leave several strips of intermediate
//! colors. A gradient across a face and a mark on that face must stay distinct.
use super::{Raster, beside_edges, cuts, root};
use crate::{
    jpeg_input::shading::{Spread, channels},
    jpeg_partition::BlockNoise,
    smooth_surface::{Sample, Surface},
};
use std::collections::{BTreeMap, BTreeSet};

type Color = [f64; 3];

fn rgb(r: Raster<'_>, p: usize) -> Color {
    [2, 1, 0].map(|c| f64::from(r.bgra[4 * p + c]))
}

fn sub(a: Color, b: Color) -> Color {
    [0, 1, 2].map(|k| a[k] - b[k])
}
fn dot(a: Color, b: Color) -> f64 {
    (0..3).map(|k| a[k] * b[k]).sum()
}
fn square(d: Color) -> f64 {
    dot(d, d)
}

#[derive(Default)]
struct Border {
    length: usize,
    step: Color,
    power: f64,
}

#[derive(Default)]
struct Patch {
    pixels: Vec<usize>,
    mean: Color,
    variance: f64,
    inside: Spread,
    protected: bool,
    borders: BTreeMap<usize, Border>,
}

impl Patch {
    fn graded(&self, minimum: usize) -> bool {
        self.inside.count >= minimum && self.inside.variance() > self.variance
    }
}

/// Exclude diagonally adjacent paints too, since they can tint a color sample.
fn is_enclosed(r: Raster<'_>, labels: &[i32], p: usize) -> bool {
    let (x, y) = (p % r.width, p / r.width);
    (y.saturating_sub(1)..=(y + 1).min(r.height - 1))
        .all(|v| (x.saturating_sub(1)..=(x + 1).min(r.width - 1)).all(|u| labels[v * r.width + u] == labels[p]))
}

fn patches(r: Raster<'_>, labels: &[i32], noise: &BlockNoise, line: &impl Fn(usize) -> bool) -> Vec<Patch> {
    let n = labels.iter().copied().max().unwrap_or(0) as usize + 1;
    let mut parts: Vec<_> = (0..n).map(|_| Patch::default()).collect();
    for (p, &id) in labels.iter().enumerate() {
        let patch = &mut parts[id as usize];
        patch.pixels.push(p);
        let variance = noise.local_variance(p % r.width, p / r.width);
        patch.protected |= variance <= crate::region_tree::BYTE_VARIANCE;
        patch.variance += variance;
        let color = rgb(r, p);
        if is_enclosed(r, labels, p) {
            patch.inside.add(color);
            for (sum, c) in patch.mean.iter_mut().zip(color) {
                *sum += c;
            }
        }
        for q in beside_edges(p, r.width, labels.len()).filter(|&q| labels[q] != id) {
            let border = patch.borders.entry(labels[q] as usize).or_default();
            let d = sub(color, rgb(r, q));
            border.length += 1;
            border.power += square(d);
            for (sum, v) in border.step.iter_mut().zip(d) {
                *sum += v;
            }
        }
    }
    for (i, a) in parts.iter_mut().enumerate().filter(|(_, p)| !p.pixels.is_empty()) {
        a.protected |= line(i);
        a.variance /= a.pixels.len() as f64;
        if a.inside.count > 0 {
            a.mean = a.mean.map(|v| v / a.inside.count as f64);
        } else {
            for &p in &a.pixels {
                for (sum, c) in a.mean.iter_mut().zip(rgb(r, p)) {
                    *sum += c;
                }
            }
            a.mean = a.mean.map(|v| v / a.pixels.len() as f64);
        }
    }
    parts
}

/// Join fragments of the same paint, strongest agreement first. A small
/// difference of means alone says little on a slope. There the border
/// itself must be quiet or a single surface must explain both patches.
fn join_flat(parts: &[Patch], labels: &mut [i32], mean_variance: f64) {
    let mut order = Vec::new();
    for (i, a) in parts.iter().enumerate().filter(|(_, p)| !p.protected) {
        for (&j, edge) in a.borders.range(i + 1..) {
            let b = &parts[j];
            if b.protected {
                continue;
            }
            let length = edge.length as f64;
            let step = (channels(edge.step)[0] / length).powi(2);
            let variance = a.variance + b.variance;
            // Where one side is clean, a consistent brightness step is
            // evidence of a separate stroke even if both means are close.
            if a.variance.min(b.variance) < 4. * mean_variance && step >= variance / 2. {
                continue;
            }
            let d = sub(a.mean, b.mean);
            let signal = channels(d);
            let quiet = edge.power < 3. * length * mean_variance && step < mean_variance;
            let alike = square(signal) < variance && signal[0].powi(2) < (4. * mean_variance).max(variance / 4.);
            if quiet || alike && !a.graded(4) && !b.graded(4) {
                order.push((square(d), i, j));
            }
        }
    }
    order.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    let mut parent: Vec<_> = (0..parts.len()).collect();
    let mut size: Vec<_> = parts.iter().map(|p| p.pixels.len()).collect();
    for (_, i, j) in order {
        let [mut x, mut y] = [i, j].map(|k| root(&mut parent, k));
        if x == y {
            continue;
        }
        if size[x] < size[y] {
            std::mem::swap(&mut x, &mut y);
        }
        // Check against the surviving paints too, so a sequence of
        // small differences cannot erase a large change in color.
        let (a, b) = (&parts[x], &parts[y]);
        let signal = channels(sub(a.mean, b.mean));
        if signal[0].powi(2) <= 2. * mean_variance + a.variance.max(b.variance)
            && square(signal) <= 2. * mean_variance + a.variance + b.variance
        {
            parent[y] = x;
            size[x] += size[y];
        }
    }
    for id in labels {
        *id = root(&mut parent, *id as usize) as i32;
    }
}

enum PaintSource {
    Patches,
    JoinedSurfaces,
}

/// A joined gradient's mean can be far from its color beside a highlight.
/// Sample its interior within the same two pixels used to measure coverage.
fn nearby_color(r: Raster<'_>, labels: &[i32], patch: &Patch, id: usize) -> Option<Color> {
    let (mut sum, mut count) = ([0.; 3], 0);
    for &p in &patch.pixels {
        let (x, y) = (p % r.width, p / r.width);
        for row in y.saturating_sub(2)..=(y + 2).min(r.height - 1) {
            for col in x.saturating_sub(2)..=(x + 2).min(r.width - 1) {
                let q = row * r.width + col;
                if labels[q] == id as i32 && is_enclosed(r, labels, q) {
                    for (s, v) in sum.iter_mut().zip(rgb(r, q)) {
                        *s += v;
                    }
                    count += 1;
                }
            }
        }
    }
    (count > 0).then(|| sum.map(|v| v / count as f64))
}

/// A mixed patch can be explained by partial coverage of two larger
/// neighbors only where the two actually meet. A genuine stripe interrupts
/// the contact or has a color the two paints cannot give it.
fn dissolve(
    r: Raster<'_>,
    parts: &[Patch],
    labels: &mut [i32],
    noise: &BlockNoise,
    line: &impl Fn(usize) -> bool,
    source: PaintSource,
) -> bool {
    let (w, h) = (r.width, r.height);
    let mut changed = false;
    let mut order: Vec<_> = parts
        .iter()
        .filter(|p| {
            !p.protected
                && match source {
                    PaintSource::Patches => p.borders.len() >= 2,
                    PaintSource::JoinedSurfaces => p.borders.len() == 2,
                }
        })
        .collect();
    order.sort_by_key(|p| p.pixels.len());
    for patch in order {
        let n = patch.pixels.len();
        let mut near: Vec<_> = patch.borders.iter().map(|(&id, b)| (id, b.length)).collect();
        near.sort_by_key(|&(_, length)| std::cmp::Reverse(length));
        let (j, k) = (near[0].0, near[1].0);
        if !parts[j].borders.contains_key(&k)
            || parts[j].pixels.len().min(parts[k].pixels.len()) <= n
            || line(j)
            || line(k)
        {
            continue;
        }
        let [a, b] = match source {
            PaintSource::Patches => [parts[j].mean, parts[k].mean],
            PaintSource::JoinedSurfaces => {
                if !parts[j].graded(64) && !parts[k].graded(64) {
                    continue;
                }
                let color = |id: usize| {
                    if parts[id].graded(64) { nearby_color(r, labels, patch, id) } else { Some(parts[id].mean) }
                };
                let [Some(a), Some(b)] = [j, k].map(color) else {
                    continue;
                };
                [a, b]
            }
        };
        let d = sub(b, a);
        let whole = square(d);
        if whole <= 6. * noise.mean_variance {
            continue;
        }
        let luma = channels(d)[0];
        let strong = luma.abs() > 2. * noise.mean_variance.sqrt();
        // Compare squared residuals in units of pixel noise with the cost
        // of a separate 32-bit paint and one bit per edge sample.
        let perimeter: usize = near.iter().map(|p| p.1).sum();
        let cost = 2. * std::f64::consts::LN_2 * (32 + perimeter) as f64;
        let (mut error, mut flat, mut missing, mut share) = (0., 0., 0., 0.);
        let mut chosen = Vec::with_capacity(n);
        for &p in &patch.pixels {
            let (x, y) = (p % w, p / w);
            let ink = rgb(r, p);
            let v = sub(ink, a);
            let t = if strong { channels(v)[0] / luma } else { dot(v, d) / whole };
            let weight = noise.local_variance(x, y).recip();
            error += weight * square(channels(sub(v, d.map(|c| c * t.clamp(0., 1.)))));
            flat += weight * square(sub(ink, patch.mean));
            share += t;
            // One neighbor may extend outside a cropped image.
            if x.min(y).min(w - 1 - x).min(h - 1 - y) >= 2 {
                let present =
                    |id| (y - 2..=y + 2).any(|v| labels[v * w + x - 2..=v * w + x + 2].contains(&(id as i32)));
                if !present(j) {
                    missing += weight * (1. - t).powi(2) * whole;
                }
                if !present(k) {
                    missing += weight * t.powi(2) * whole;
                }
            }
            chosen.push(if t < 0.5 { j } else { k });
        }
        if share > 0. && share < n as f64 && error + missing < flat + cost && error < 3. * n as f64 + cost {
            changed = true;
            for (&p, id) in patch.pixels.iter().zip(chosen) {
                labels[p] = id as i32;
            }
        }
    }
    changed
}

/// Join patches only when a single fitted surface predicts each of them.
/// Count work in samples so every platform stops at the same place on a
/// page of many small marks. Try the largest patches first.
fn join_surfaces(
    r: Raster<'_>,
    noise: &BlockNoise,
    labels: &mut [i32],
    mut parts: Vec<Patch>,
    line: &impl Fn(usize) -> bool,
    mut checkpoint: impl FnMut() -> Result<(), String>,
) -> Result<(), String> {
    use crate::smooth_surface::FIT_WORK;
    let count = parts.len();
    let mut level = vec![vec![]; count];
    let size: Vec<_> = parts.iter().map(|p| p.pixels.len()).collect();
    for (i, p) in parts.iter_mut().enumerate() {
        if line(i) {
            continue;
        }
        for (&j, edge) in &p.borders {
            let step = edge.step.map(|v| v / edge.length as f64);
            if square(channels(step)) <= noise.mean_variance && !line(j) {
                level[i].push(j);
            }
        }
        // Judge all the interior samples. Subsampling a thin patch can
        // change its classification when it lies near the noise limit.
        if p.inside.count >= 4 {
            p.pixels.retain(|&q| is_enclosed(r, labels, q));
        }
    }
    let sample = |i: usize| {
        let (x, y) = (i % r.width, i / r.width);
        Sample {
            p: [x as f64 + 0.5, y as f64 + 0.5],
            rgb: rgb(r, i),
            weight: noise.relative_precision(x, y) / noise.variance,
        }
    };
    let work = std::cell::Cell::new(64 * FIT_WORK as u64 + 200_u64 * labels.len() as u64);
    let spend = |amount: usize| work.set(work.get().saturating_sub(amount as u64));
    let pixels = |set: &BTreeSet<usize>| set.iter().map(|&a| size[a]).sum::<usize>();
    let error = |surface: &Surface, s: Sample| square(channels(sub(s.rgb, surface.rgb_at(s.p))));
    let fit = |set: &BTreeSet<usize>| {
        if work.get() == 0 {
            return None;
        }
        let mut pixels: Vec<_> = set.iter().flat_map(|&a| parts[a].pixels.iter().copied()).collect();
        spend(FIT_WORK + pixels.len());
        pixels.sort_unstable();
        let surface = Surface::fit(&pixels, sample)?;
        // A ramp with enough stops can also fit a blurred step. When the only
        // evidence is two nearly flat fills, require better interior colors than
        // their separate means, giving the same weight to each pixel as Spread.
        if set.len() == 2
            && set.iter().all(|&a| {
                let inside = &parts[a].inside;
                inside.count >= 4 && inside.variance() <= noise.mean_variance
            })
        {
            spend(pixels.len());
            let flat = set.iter().map(|&a| parts[a].inside.variance() * parts[a].inside.count as f64).sum::<f64>();
            let ramp = pixels.iter().map(|&i| error(&surface, sample(i))).sum::<f64>();
            if ramp >= flat {
                return None;
            }
        }
        Some(surface)
    };
    // Judge each region on its own. In a total, a large page would hide the loss of a small mark.
    let explains = |surface: &Surface, a: usize| {
        spend(parts[a].pixels.len());
        let miss = parts[a]
            .pixels
            .iter()
            .map(|&i| {
                let s = sample(i);
                s.weight * error(surface, s)
            })
            .sum::<f64>();
        miss <= parts[a].pixels.len() as f64
    };

    // A pool is a connected group of patches with no visible step between them.
    let mut pool = vec![None; count];
    let mut pools: Vec<Vec<usize>> = Vec::new();
    let split = |set: Vec<usize>, pool: &mut [Option<usize>], pools: &mut Vec<Vec<usize>>| {
        spend(set.len());
        set.iter().for_each(|&a| pool[a] = None);
        for a in set {
            if pool[a].is_some() {
                continue;
            }
            pool[a] = Some(pools.len());
            let mut found = vec![a];
            let mut next = 0;
            while next < found.len() {
                for &b in &level[found[next]] {
                    if pool[b].is_none() {
                        pool[b] = Some(pools.len());
                        found.push(b);
                    }
                }
                next += 1;
            }
            pools.push(found);
        }
    };
    let mut order: Vec<_> = (0..count).filter(|&a| size[a] > 0).collect();
    split(order.clone(), &mut pool, &mut pools);
    order.sort_by_key(|&a| std::cmp::Reverse(size[a]));
    let mut tried = vec![false; pools.len()];
    let mut joined: Vec<_> = (0..count as i32).collect();
    let mut free = vec![true; count];
    for seed in order {
        if work.get() == 0 {
            break;
        }
        if !free[seed] {
            continue;
        }
        let home = pool[seed].unwrap();
        // Try a whole pool once, then only the surroundings of each region. Two lights that
        // overlap need two surfaces, and no single one starts near either of them.
        let whole = if !tried[home] {
            tried[home] = true;
            pools[home].iter().copied().collect()
        } else {
            BTreeSet::new()
        };
        let around: BTreeSet<_> = level[seed].iter().copied().filter(|&b| free[b]).chain([seed]).collect();
        let same = whole == around;
        let mut best = BTreeSet::new();
        for mut set in [whole, around] {
            let mut most = 0;
            for _ in 0..12 {
                if set.len() < 2 {
                    break;
                }
                checkpoint()?;
                let Some(surface) = fit(&set).filter(|surface| explains(surface, seed)) else { break };
                let mut next = BTreeSet::from([seed]);
                let mut refused = BTreeSet::new();
                let mut todo = vec![seed];
                while let Some(a) = todo.pop() {
                    for &b in parts[a].borders.keys() {
                        if free[b] && pool[b] == pool[seed] && !next.contains(&b) && !refused.contains(&b) {
                            if explains(&surface, b) {
                                next.insert(b);
                                todo.push(b);
                            } else {
                                refused.insert(b);
                            }
                        }
                    }
                }
                let complete = set.is_subset(&next);
                let found = pixels(&next);
                if complete && pixels(&set) > pixels(&best) {
                    best = set.clone();
                }
                if next == set || found <= most && !complete {
                    break;
                }
                most = most.max(found);
                set = next;
            }
            if same || best.len() > 1 {
                break;
            }
        }
        if best.len() > 1 {
            for a in best {
                free[a] = false;
                joined[a] = seed as i32;
            }
            // What a group leaves of its pool can be a surface too, such as the shadow on a page.
            let rest = std::mem::take(&mut pools[home]).into_iter().filter(|&a| free[a]).collect();
            split(rest, &mut pool, &mut pools);
            tried.resize(pools.len(), false);
        }
    }
    labels.iter_mut().for_each(|label| *label = joined[*label as usize]);
    Ok(())
}

/// A partially hidden rim supplies unordered boundary samples, unlike the
/// complete closed paths used by the final curve fit. Fit the implicit
/// ellipse xx*x² + 2*xy*x*y + yy*y² + u*x + v*y = 1 around a local origin.
#[derive(Default)]
struct Rim {
    origin: [f64; 2],
    terms: [f64; 5],
}

impl Rim {
    fn residual(&self, x: f64, y: f64) -> (f64, [f64; 2]) {
        let [a, b, c, u, v] = self.terms;
        let error = x * (a * x + 2. * b * y + u) + y * (c * y + v) - 1.;
        (error, [2. * (a * x + b * y) + u, 2. * (b * x + c * y) + v])
    }

    fn distance(&self, [x, y]: [f64; 2]) -> f64 {
        let (error, [dx, dy]) = self.residual(x - self.origin[0], y - self.origin[1]);
        error / (dx * dx + dy * dy).sqrt()
    }

    /// Across a square pixel the linear term varies by half the sum of the
    /// absolute slopes. The ellipse's quadratic term can only add to it.
    fn pixel_side(&self, [x, y]: [f64; 2]) -> Option<f64> {
        let (error, [dx, dy]) = self.residual(x - self.origin[0], y - self.origin[1]);
        let reach = 0.5 * (dx.abs() + dy.abs());
        let [a, b, c, _, _] = self.terms;
        if error > reach {
            Some(1.)
        } else if error + reach + 0.25 * (a + 2. * b.abs() + c) < 0. {
            Some(-1.)
        } else {
            None
        }
    }

    fn fit(points: &[[f64; 2]]) -> Option<Self> {
        if points.len() <= 5 {
            return None;
        }
        let origin = [0, 1].map(|k| {
            let (lo, hi) =
                points.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), p| (lo.min(p[k]), hi.max(p[k])));
            (lo + hi) * 0.5
        });
        let mut rim = Self { origin, ..Self::default() };
        for iteration in 0..6 {
            let (mut gram, mut rhs) = ([[0.; 5]; 5], [0.; 5]);
            for &[x, y] in points {
                let (x, y) = (x - origin[0], y - origin[1]);
                let row = [x * x, 2. * x * y, y * y, x, y];
                // Divide by the squared slope for distance in pixels.
                // Downweight departures beyond half a sample on later fits.
                let weight = if iteration == 0 {
                    1.
                } else {
                    let (error, [dx, dy]) = rim.residual(x, y);
                    (dx * dx + dy * dy + 4. * error * error).recip()
                };
                for i in 0..5 {
                    rhs[i] += weight * row[i];
                    for j in 0..5 {
                        gram[i][j] += weight * row[i] * row[j];
                    }
                }
            }
            crate::fitting::solve_normal_equations(&mut gram, &mut rhs);
            rim.terms = rhs;
        }
        let [a, b, c, u, v] = rim.terms;
        let det = a * c - b * b;
        if !(a > 0. && det > 0.) {
            return None;
        }
        // A complete ellipse crosses twice its width plus twice its height
        // in grid edges. Require a majority to agree within one pixel.
        let scale = ((1. + (u * u * c - 2. * u * v * b + v * v * a) / (4. * det)) / det).sqrt();
        let hits = points.iter().filter(|&&p| rim.distance(p).abs() <= 1.).count();
        (hits as f64 > 2. * scale * (a.sqrt() + c.sqrt())).then_some(rim)
    }
}

/// A gradient can approach the color of its rim closely enough to lose
/// part of the border. Compare the predicted colors on that part, away
/// from the mixed pixels along either edge. A real gap favors the face.
fn continue_rim(r: Raster<'_>, labels: &mut [i32], [i, j]: [usize; 2], parts: &[Patch], noise: &BlockNoise) -> bool {
    let (face, edge) = (&parts[i], &parts[j]);
    const BLOCK: f64 = 8.;
    let (w, h) = (r.width, r.height);
    let at = |p: usize| [(p % w) as f64, (p / w) as f64];
    let mut points = Vec::with_capacity(face.borders[&j].length);
    for &p in &face.pixels {
        for q in beside_edges(p, w, labels.len()).filter(|&q| labels[q] == j as i32) {
            points.push([((p % w) + (q % w)) as f64 * 0.5, ((p / w) + (q / w)) as f64 * 0.5]);
        }
    }
    let Some(rim) = Rim::fit(&points) else {
        return false;
    };
    let mut change = Vec::new();
    for &p in face.pixels.iter().chain(&edge.pixels) {
        let d = rim.distance(at(p));
        let to = if d > 0. { j as i32 } else { i as i32 };
        if labels[p] == to {
            continue;
        }
        if d.abs() > BLOCK {
            return false;
        }
        change.push((p, to));
    }
    if change.len() <= rim.terms.len() {
        return false;
    }
    let mut ramp = super::Ramp::default();
    for &p in &face.pixels {
        if is_enclosed(r, labels, p) {
            let [a, b, c] = channels(rgb(r, p));
            ramp = ramp.join(super::Ramp { n: 1., position: at(p), color: [a, b, c, 0.], ..Default::default() });
        }
    }
    let Some(predict) = ramp.plane() else {
        return false;
    };
    let outer = channels(edge.mean);
    let (mut count, mut loss, mut excess) = (0, 0., 0.);
    for &(p, _) in &change {
        let Some(side) = rim.pixel_side(at(p)) else { continue };
        let (x, y) = (p % w, p / w);
        if x == 0 || y == 0 || x + 1 == w || y + 1 == h {
            continue;
        }
        if (y - 1..=y + 1)
            .any(|v| labels[v * w + x - 1..=v * w + x + 1].iter().any(|&id| id != i as i32 && id != j as i32))
        {
            continue;
        }
        let [a, b, c, _] = predict(at(p));
        let seen = channels(rgb(r, p));
        let penalty = (square(sub(outer, seen)) - square(sub([a, b, c], seen))) * side;
        loss += penalty;
        excess += penalty.max(0.);
        count += 1;
    }
    // More independent samples than fitted parameters, a net gain and
    // no extra error beyond what the flat paint and JPEG already show.
    if count > rim.terms.len() && loss < 0. && excess <= count as f64 * (edge.inside.variance() + noise.mean_variance) {
        move_edge(r, labels, change);
        return true;
    }
    false
}

/// Move uncertain boundary pixels toward the nearer paint, keeping
/// topology intact. Require a block of interior evidence on each side.
fn align(r: Raster<'_>, parts: &[Patch], labels: &mut [i32], noise: &BlockNoise) {
    let usable = |p: &Patch| !p.protected && p.inside.count >= 64;
    let known: Vec<_> =
        parts.iter().map(|p| (usable(p) && p.inside.variance() <= p.variance).then(|| channels(p.mean))).collect();
    let mut moved = BTreeSet::new();
    for (i, face) in parts.iter().enumerate() {
        if !usable(face) || known[i].is_some() {
            continue;
        }
        let Some((&j, _)) = face.borders.iter().max_by_key(|(_, edge)| edge.length) else {
            continue;
        };
        if known[j].is_some()
            && parts[j].pixels.len() < face.pixels.len()
            && !moved.contains(&j)
            && continue_rim(r, labels, [i, j], parts, noise)
        {
            moved.insert(j);
        }
    }

    let adjacent = |p| beside_edges(p, r.width, r.width * r.height);
    let mut front: Vec<_> = labels
        .iter()
        .enumerate()
        .filter_map(|(p, &i)| {
            (known[i as usize].is_some() && adjacent(p).any(|q| labels[q] != i && known[labels[q] as usize].is_some()))
                .then_some(p)
        })
        .collect();
    let mean_variance = noise.mean_variance;
    let clear = 2. * mean_variance.sqrt();
    for _ in 0..8 {
        if front.is_empty() {
            break;
        }
        let mut next = Vec::new();
        for p in front {
            let i = labels[p] as usize;
            let Some(left) = known[i] else { continue };
            if cuts(labels, p, r) {
                continue;
            }
            let seen = channels(rgb(r, p));
            let from = sub(seen, left);
            let mut best = square(from);
            let mut dest = i;
            for q in adjacent(p) {
                let j = labels[q] as usize;
                if j == i {
                    continue;
                }
                let Some(right) = known[j] else { continue };
                let d = sub(right, left);
                if square(d) <= mean_variance {
                    continue;
                }
                // A strong brightness step locates the edge more precisely
                // than the color channels, which can bleed across it.
                if d[0].abs() > clear && from[0] / d[0] <= 0.5 {
                    continue;
                }
                let price = square(sub(seen, right));
                if price < best {
                    dest = j;
                    best = price;
                }
            }
            if dest != i {
                labels[p] = dest as i32;
                next.extend(adjacent(p).filter(|&q| labels[q] != labels[p]));
            }
        }
        next.sort_unstable();
        next.dedup();
        front = next;
    }

    // At a junction the third paint can spoil the samples of the weaker
    // edge for a few pixels. Locate it just outside that fringe instead.
    let mut contacts = Vec::new();
    for y in 1..r.height {
        for x in 1..r.width {
            let p = y * r.width + x;
            let [a, b, c, d] = [p - 1, p, p - r.width, p - r.width - 1].map(|q| labels[q] as usize);
            let Some(b) = [b, c, d].into_iter().find(|&v| v != a) else { continue };
            let Some(c) = [c, d].into_iter().find(|&v| v != a && v != b) else { continue };
            if d != a && d != b && d != c {
                continue;
            }
            let flat = |k: usize| usable(&parts[k]) && parts[k].inside.variance() <= mean_variance;
            let pair = [(a, b, c), (b, c, a), (c, a, b)]
                .into_iter()
                .filter_map(|(i, j, k)| {
                    if !flat(i) || !flat(j) {
                        return None;
                    }
                    let [a, b, c] = [i, j, k].map(|id| channels(parts[id].mean));
                    let gap = square(sub(a, b));
                    (gap > mean_variance && gap <= square(sub(a, c)).max(square(sub(b, c)))).then_some((gap, i, j))
                })
                .min_by(|p, q| p.0.total_cmp(&q.0));
            if let Some((_, i, j)) = pair {
                contacts.push((x, y, i, j));
            }
        }
    }
    for (x, y, i, j) in contacts {
        extend_edge(r, labels, noise, [x, y], [i, j], [i, j].map(|k| channels(parts[k].mean)));
    }
}

fn extend_edge(
    r: Raster<'_>,
    labels: &mut [i32],
    noise: &BlockNoise,
    [x, y]: [usize; 2],
    [i, j]: [usize; 2],
    [a, b]: [Color; 2],
) {
    const RADIUS: usize = 16;
    const GUARD: usize = 3;
    const REACH: usize = RADIUS - GUARD - 1;
    let (w, h) = (r.width, r.height);
    let own = |k| k == i as i32 || k == j as i32;
    let d = sub(b, a);
    let contrast = square(d);
    let coverage = |p| dot(sub(channels(rgb(r, p)), a), d) / contrast - 0.5;
    let clear = |p: usize| {
        let (x, y) = (p % w, p / w);
        (y.saturating_sub(GUARD)..=(y + GUARD).min(h - 1))
            .all(|v| (x.saturating_sub(GUARD)..=(x + GUARD).min(w - 1)).all(|u| own(labels[v * w + u])))
    };
    // Fit a line through half-coverage crossings. Record which way the
    // paint changes so the normal always points toward the second color.
    let mut points = Vec::new();
    let mut vote = [0.; 2];
    for v in y.saturating_sub(RADIUS)..(y + RADIUS).min(h - 1) {
        for u in x.saturating_sub(RADIUS)..(x + RADIUS).min(w - 1) {
            let p = v * w + u;
            if !own(labels[p]) {
                continue;
            }
            let left = coverage(p);
            if left.abs() > 0.8 {
                continue;
            }
            for (k, q) in [(0, p + 1), (1, p + w)] {
                if !own(labels[q]) {
                    continue;
                }
                let right = coverage(q);
                if right.abs() > 0.8 || (left < 0.) == (right < 0.) || !clear(p) || !clear(q) {
                    continue;
                }
                let mut pos = [u as f64 + 0.5, v as f64 + 0.5];
                pos[k] += left / (left - right);
                points.push(pos);
                vote[k] += if right > left { 1. } else { -1. };
            }
        }
    }
    let count = points.len() as f64;
    if count < 8. {
        return;
    }
    let center = [0, 1].map(|k| points.iter().map(|p| p[k]).sum::<f64>() / count);
    let (mut xx, mut xy, mut yy) = (0., 0., 0.);
    for [u, v] in points {
        let (a, b) = (u - center[0], v - center[1]);
        xx += a * a;
        xy += a * b;
        yy += b * b;
    }
    // The smaller eigenvalue is the squared error perpendicular to the
    // line. Do not extrapolate when the RMS miss exceeds one pixel.
    let small = (xx + yy - libm::hypot(xx - yy, 2. * xy)) * 0.5;
    let normal = if xx > yy { [-xy, xx - small] } else { [yy - small, -xy] };
    let along = normal[0] * vote[0] + normal[1] * vote[1];
    if along == 0. || small > count {
        return;
    }
    let scale = along.signum() / libm::hypot(normal[0], normal[1]);
    let normal = normal.map(|d| d * scale);
    let mut change = Vec::new();
    for v in y.saturating_sub(REACH)..(y + REACH).min(h) {
        for u in x.saturating_sub(REACH)..(x + REACH).min(w) {
            let p = v * w + u;
            if !own(labels[p]) || clear(p) {
                continue;
            }
            let dist = (u as f64 + 0.5 - center[0]) * normal[0] + (v as f64 + 0.5 - center[1]) * normal[1];
            let best = if dist > 0. { j } else { i } as i32;
            if best == labels[p] {
                continue;
            }
            if coverage(p).powi(2) * contrast > 9. * noise.local_variance(u, v)
                && beside_edges(p, w, labels.len()).all(|q| own(labels[q]))
            {
                continue;
            }
            change.push((p, best));
        }
    }
    move_edge(r, labels, change);
}

/// Grow from the destination paint and never disconnect the one that shrinks.
fn move_edge(r: Raster<'_>, labels: &mut [i32], mut change: Vec<(usize, i32)>) {
    while !change.is_empty() {
        let n = change.len();
        change.retain(|&(p, key)| {
            if beside_edges(p, r.width, labels.len()).any(|q| labels[q] == key) && !cuts(labels, p, r) {
                labels[p] = key;
                false
            } else {
                true
            }
        });
        if n == change.len() {
            break;
        }
        // A long thin gap can fill from either end. Scan toward both.
        change.reverse();
    }
}

pub(crate) fn resolve(
    r: Raster<'_>,
    labels: &mut [i32],
    noise: &BlockNoise,
    line: impl Fn(usize) -> bool,
    mut checkpoint: impl FnMut() -> Result<(), String>,
) -> Result<(), String> {
    let read = |labels: &[i32]| patches(r, labels, noise, &line);
    // Removing mixed strips brings the paints behind them into contact.
    // Rebuild their statistics before testing the newly shared borders.
    checkpoint()?;
    join_flat(&read(labels), labels, noise.mean_variance);
    checkpoint()?;
    dissolve(r, &read(labels), labels, noise, &line, PaintSource::Patches);
    checkpoint()?;
    join_flat(&read(labels), labels, noise.mean_variance);
    checkpoint()?;
    let parts = read(labels);
    join_surfaces(r, noise, labels, parts, &line, &mut checkpoint)?;
    checkpoint()?;
    let mut parts = read(labels);
    if dissolve(r, &parts, labels, noise, &line, PaintSource::JoinedSurfaces) {
        parts = read(labels);
    }
    align(r, &parts, labels, noise);
    checkpoint()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_soft_edge_between_flat_fills_is_not_a_gradient() {
        let (width, height) = (128, 64);
        let noise = BlockNoise::uniform(width, height, 7.3, 1.5, 0.1);
        let (mut bgra, mut labels) = (vec![], vec![]);
        for i in 0..width * height {
            let x = i % width;
            // The two mixed columns differ by less than the rounding error.
            let v = match x {
                0..63 => 160,
                63 => 169,
                64 => 171,
                _ => 180,
            };
            bgra.extend([v, v, v, 255]);
            labels.push(i32::from(x >= 64));
        }
        let r = Raster { width, height, bgra: &bgra };
        resolve(r, &mut labels, &noise, |_| false, || Ok(())).unwrap();
        assert_ne!(labels[63], labels[64]);
    }

    #[test]
    fn a_shallow_ramp_can_look_flat_on_each_side_of_a_cut() {
        let (width, height) = (128, 64);
        let noise = BlockNoise::uniform(width, height, 7.3, 1.5, 0.1);
        let (mut bgra, mut labels) = (vec![], vec![]);
        for i in 0..width * height {
            let x = i % width;
            let v = 160 + (x / 8) as u8;
            bgra.extend([v, v, v, 255]);
            labels.push(i32::from(x >= 64));
        }
        let r = Raster { width, height, bgra: &bgra };
        resolve(r, &mut labels, &noise, |_| false, || Ok(())).unwrap();
        assert_eq!(labels[63], labels[64]);
    }

    #[test]
    fn a_narrow_shadow_keeps_its_position_on_a_noisy_page() {
        let (width, height) = (192, 144);
        let pixels: Vec<_> = (0..width * height).collect();
        let center = [127., 129.];
        let page = Surface::fit(&pixels, |i| {
            let (x, y) = (i % width, i / width);
            let p = [x as f64 + 0.5, y as f64 + 0.5];
            let d = ((p[0] - center[0]) / 46.).powi(2) + ((p[1] - center[1]) / 7.).powi(2);
            let block = (x / 8 + 3 * (y / 8)) % 5;
            let v = 240. + block as f64 - 2. - 32. * libm::exp(-d);
            Sample { p, rgb: [v; 3], weight: 1. }
        })
        .unwrap();
        let dark = page.rgb_at(center)[0];
        let light = page.rgb_at([127., 107.])[0];
        assert!((dark - 208.).abs() < 5. && (light - 240.).abs() < 5., "{dark}, {light}");
    }

    #[test]
    fn a_highlight_mixes_with_the_near_end_of_a_gradient() {
        let (width, height) = (128, 48);
        let noise = BlockNoise::uniform(width, height, 3., 12., 0.2);
        let (mut bgra, mut labels) = (vec![], vec![]);
        for y in 0..height {
            for x in 0..width {
                let base = [120., 185., 30. + 2. * x as f64];
                let (id, paint) = match (x, y) {
                    // Quarter and three-quarter coverage by the white highlight.
                    (79..=80, 8..24) => {
                        let t = if x == 79 { 0.25 } else { 0.75 };
                        (2, base.map(|c| c + t * (250. - c)))
                    }
                    // A distinct stripe on the same border.
                    (79..=80, 28..44) => (3, [150., 80., 225.]),
                    _ if x < 80 => (0, base),
                    _ => (1, [250.; 3]),
                };
                labels.push(id);
                bgra.extend(paint.map(|v| v.round() as u8));
                bgra.push(255);
            }
        }
        let r = Raster { width, height, bgra: &bgra };
        resolve(r, &mut labels, &noise, |_| false, || Ok(())).unwrap();
        for y in 8..24 {
            assert_eq!(labels[y * width + 79..=y * width + 80], [0, 1]);
            assert_eq!(labels[(y + 20) * width + 79..=(y + 20) * width + 80], [3, 3]);
        }
    }

    #[test]
    fn pixels_cut_across_a_corner_cannot_decide_whether_to_continue_a_rim() {
        let rim = Rim { origin: [0., 0.], terms: [0.01, 0., 0.01, 0., 0.] };
        // The circle of radius ten cuts both pixels, one center outside and one inside.
        assert_eq!(rim.pixel_side([7.5, 7.5]), None);
        assert_eq!(rim.pixel_side([6.65, 6.65]), None);
        // At the same distance along an axis, the entire pixel has one paint.
        assert_eq!(rim.pixel_side([10.6, 0.]), Some(1.));
        assert_eq!(rim.pixel_side([0., 9.4]), Some(-1.));
    }

    #[test]
    fn a_missing_arc_and_a_drawn_opening_have_the_same_initial_outline() {
        let (width, height) = (112, 96);
        let noise = BlockNoise::uniform(width, height, 5., 16., 0.2);
        for opening in [true, false] {
            let (mut bgra, mut labels, mut check) = (vec![], vec![], vec![]);
            for p in 0..width * height {
                let (x, y) = ((p % width) as f64 - 54.2, (p / width) as f64 - 46.7);
                let distance = (0.8 * x + 0.6 * y).hypot(1.25 * (0.8 * y - 0.6 * x)) - 36.;
                let gap = x > 0. && y.abs() < 9.;
                let label = if distance > 5. {
                    0
                } else if distance < 0. || gap {
                    2
                } else {
                    1
                };
                labels.push(label);
                let v = if label == 0 {
                    234
                } else if distance >= 0. && !(gap && opening) {
                    55
                } else {
                    (97. - 0.8 * x).round() as u8
                };
                bgra.extend([v, v, v, 255]);
                if gap && (1.0..4.).contains(&distance) {
                    check.push(p);
                }
            }
            let r = Raster { width, height, bgra: &bgra };
            let parts = patches(r, &labels, &noise, &|_| false);
            align(r, &parts, &mut labels, &noise);
            let expected = if opening { 2 } else { 1 };
            let wrong = check.iter().filter(|&&p| labels[p] != expected).count();
            assert_eq!(wrong, 0, "opening {opening}, {} pixels in the gap", check.len());
        }
    }

    /// A page ramp with one soft shadow in 8 px patches, each off by a rounding error. The page
    /// takes the patches at the edge of the shadow. The rest must still become one surface.
    #[test]
    fn the_shadow_still_joins_after_the_page_is_fitted() {
        let (width, height) = (128, 96);
        let (mut bgra, mut labels) = (vec![], vec![]);
        for i in 0..width * height {
            let (x, y) = ((i % width) as f64 + 0.5, (i / width) as f64 + 0.5);
            let cell = (i / width / 8 * (width / 8) + i % width / 8) as u32;
            let off = f64::from(cell.wrapping_mul(2654435761) >> 16) / 65536. - 0.5;
            let shadow = 40. * libm::exp(-((x - 64.) / 20.).powi(2) - ((y - 60.) * 3. / 20.).powi(2));
            let v = (200. + 0.1 * x - shadow + 3. * off).round() as u8;
            labels.push(cell as i32);
            bgra.extend([v, v, v, 255]);
        }
        let noise = BlockNoise::uniform(width, height, 7.3, 1.5, 0.2);
        let r = Raster { width, height, bgra: &bgra };
        let parts = patches(r, &labels, &noise, &|_| false);
        join_surfaces(r, &noise, &mut labels, parts, &|_| false, || Ok(())).unwrap();
        let mut size = BTreeMap::new();
        labels.iter().for_each(|&label| *size.entry(label).or_insert(0) += 1);
        assert!(size.len() <= 4, "{size:?}");
    }
}
