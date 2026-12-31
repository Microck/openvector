//! Separate abrupt overlaid edges from variation within a paint.
use super::{
    Ring, Shade, ShadePaint, contour,
    spectrum::{Color, Field, STEP},
};
use crate::curve_coverage::PATH_UNITS;
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) fn neighbors(i: usize, w: usize, n: usize) -> [usize; 4] {
    [
        if !i.is_multiple_of(w) { i - 1 } else { i },
        if i % w + 1 < w { i + 1 } else { i },
        if i >= w { i - w } else { i },
        if i + w < n { i + w } else { i },
    ]
}
pub(super) fn distance(a: Color, b: Color) -> f64 {
    (0..3).map(|k| (a[k] - b[k]).abs()).fold(0., f64::max)
}
pub(super) fn spread(f: &mut [f64], w: usize, known: impl Fn(usize) -> bool) -> Vec<usize> {
    let n = f.len();
    let mut dist = vec![usize::MAX; n];
    let mut order = Vec::with_capacity(n);
    for (i, d) in dist.iter_mut().enumerate() {
        if known(i) {
            *d = 0;
            order.push(i)
        }
    }
    let mut k = 0;
    while k < order.len() {
        let i = order[k];
        k += 1;
        for j in neighbors(i, w, n) {
            if dist[j] == usize::MAX {
                dist[j] = dist[i] + 1;
                f[j] = f[i];
                order.push(j);
            }
        }
    }
    dist
}
fn root(parent: &mut [usize], mut i: usize) -> usize {
    while i != parent[i] {
        parent[i] = parent[parent[i]];
        i = parent[i]
    }
    i
}
/// Join neighbors in order of increasing contrast. A single abrupt
/// transition can be a boundary even in the middle of a tonal range.
fn basins(f: &Field, w: usize) -> Vec<bool> {
    let n = f.tone.len();
    let end = f.palette.len() - 1;
    let mut parent: Vec<_> = (0..n + 2).collect();
    let mut edges: [Vec<(usize, usize)>; 256] = std::array::from_fn(|_| Vec::new());
    let at = |i: usize| f.palette[f.tone[i].round() as usize];
    for (i, link) in parent[..n].iter_mut().enumerate() {
        if f.coverage[i] <= 0.5 {
            continue;
        }
        let c = at(i);
        if distance(c, f.palette[0]) < STEP {
            *link = n
        } else if distance(c, f.palette[end]) < STEP {
            *link = n + 1
        }
        let [left, _, above, _] = neighbors(i, w, n);
        for j in [left, above] {
            if j < i && f.coverage[j] > 0.5 {
                edges[distance(c, at(j)).round() as usize].push((i, j))
            }
        }
    }
    for (a, b) in edges.into_iter().flatten() {
        let i = root(&mut parent, a);
        let j = root(&mut parent, b);
        let lo = i.min(j);
        if lo < n {
            parent[lo] = i.max(j)
        }
    }
    let mut side = vec![f64::NAN; n];
    for (i, v) in side.iter_mut().enumerate() {
        match root(&mut parent, i) {
            j if j == n => *v = 1.,
            j if j == n + 1 => *v = 0.,
            _ => {}
        }
    }
    let defined: Vec<_> = side.iter().map(|t| t.is_finite()).collect();
    spread(&mut side, w, |i| defined[i]);
    side.into_iter().map(|v| v > 0.5).collect()
}
pub(super) fn adjacent(i: usize, w: usize, n: usize) -> impl Iterator<Item = usize> {
    let x = i % w;
    let y = i / w;
    (y.saturating_sub(1)..=(y + 1).min(n / w - 1))
        .flat_map(move |r| (x.saturating_sub(1)..=(x + 1).min(w - 1)).map(move |c| r * w + c))
}

/// Estimate reflected light or a cast shadow on either side of an edge.
/// The neighboring areas predict first-order diffusion. Include the
/// chord length as a separate degree of freedom, since moving the edge
/// through the cell can otherwise appear to darken the paper.
fn contact(f: &mut Field, dark: &mut [f64], alpha: &mut [f64], tone: &[f64], w: usize) {
    let n = alpha.len();
    let hard = contour::coverage(&contour::outline(alpha, w), w, n / w);
    let load = |i: usize| neighbors(i, w, n).map(|p| hard[p]).into_iter().sum::<f64>();
    // Continue the slope along the more transverse grid axis.
    // Taking extrema across a square would mix unrelated positions
    // of a gradient that changes along the edge.
    let ambient = |i: usize| {
        let [x, y, p, q] = neighbors(i, w, n).map(|k| hard[k]);
        let axis = if (x - y).abs() > (p - q).abs() { usize::from(x < y) } else { 2 + usize::from(p < q) };
        let side = |axis: usize| {
            let j = neighbors(i, w, n)[axis];
            let k = neighbors(j, w, n)[axis];
            let l = neighbors(k, w, n)[axis];
            3. * tone[k] - 2. * tone[l]
        };
        [side(axis).clamp(0., tone[i]), side(axis ^ 1).clamp(tone[i], (f.palette.len() - 1) as f64)]
    };
    for i in 0..n {
        if alpha[i] == 0. || alpha[i] == 1. || f.coverage[i] <= 0.5 {
            continue;
        }
        let mut gram = [[0.; 3]; 3];
        let mut rhs = [0.; 3];
        let mut pure = [(0., 0., 0usize); 2];
        for j in adjacent(i, w, n) {
            if f.coverage[j] <= 0.5 {
                continue;
            }
            let a = hard[j].clamp(0., 1.);
            let [x, y, p, q] = neighbors(j, w, n).map(|k| hard[k]);
            let (dx, dy) = ((x - y).abs(), (p - q).abs());
            let slope = dx.min(dy) / dx.max(dy).max(f64::EPSILON);
            let chord = if a == 0. || a == 1. {
                0.
            } else {
                ((1. + slope * slope) * (2. * a.min(1. - a) / slope).min(1.)).sqrt()
            };
            let v = x + y + p + q;
            let row = [(1. - a) * v, -a * (4. - v), chord];
            if row == [0.; 3] {
                continue;
            }
            let [l, h] = ambient(j);
            let residual = h - tone[j] - a * (h - l);
            if a == 0. || a == 1. {
                let side = a as usize;
                let (dot, norm, count) = &mut pure[side];
                *dot += row[side] * residual;
                *norm += row[side] * row[side];
                *count += 1;
            }
            for k in 0..3 {
                rhs[k] += row[k] * residual;
                for u in 0..3 {
                    gram[k][u] += row[k] * row[u];
                }
            }
        }
        if pure[0].0 <= 0. && pure[1].0 <= 0. {
            continue;
        }
        for (j, row) in gram.iter_mut().enumerate() {
            row[j] += 1. / (12. * PATH_UNITS * PATH_UNITS);
        }
        crate::fitting::solve_normal_equations(&mut gram, &mut rhs);
        let [l, h] = ambient(i);
        let q = load(i);
        let mut hi = f.tone[i];
        let mut lo = dark[i];
        // Only a gain on independently exposed cells justifies
        // changing their paint. The measurement combines three
        // rounded samples with coefficients (3, -2, -1).
        for side in 0..2 {
            let change = rhs[side].clamp(0., (h - l) / 4.);
            let (dot, norm, count) = pure[side];
            if change * (2. * dot - change * norm) <= 14. * count as f64 / 12. {
                continue;
            }
            if side == 0 {
                hi = hi.min(h - change * q).max(tone[i]);
            } else {
                lo = lo.max(l + change * (4. - q)).min(tone[i]);
            }
        }
        if lo < hi {
            f.tone[i] = hi;
            dark[i] = lo;
            alpha[i] = (hi - tone[i]) / (hi - lo);
        }
    }
}

fn histogram(f: &Field) -> Vec<usize> {
    let mut counts = vec![0; f.palette.len()];
    for (&tone, &coverage) in f.tone.iter().zip(&f.coverage) {
        if coverage > 0.5 {
            counts[tone.round() as usize] += 1;
        }
    }
    counts
}

fn split(f: &mut Field, w: usize) -> Option<(Field, Vec<f64>)> {
    let n = f.tone.len();
    let end = f.palette.len() - 1;
    // Both endpoints need area support. A strip of edge samples alone
    // grows like the square root of the number of visible pixels.
    let counts = histogram(f);
    let area = counts.iter().sum::<usize>();
    if counts[0].min(counts[end]) as f64 <= (area as f64).sqrt() || distance(f.palette[0], f.palette[end]) <= 2. * STEP
    {
        return None;
    }
    let side = basins(f, w);
    let mut tone = f.tone.clone();
    spread(&mut tone, w, |i| f.coverage[i] > 0.5);
    let mut low = tone.clone();
    let mut high = tone.clone();
    for i in 0..n {
        for j in neighbors(i, w, n) {
            low[i] = low[i].min(tone[j]);
            high[i] = high[i].max(tone[j]);
        }
    }
    let mut coverage = vec![0.; n];
    let mut dark = tone.clone();
    let mut highlights = Vec::new();
    let mut sharp = 0.;
    let mut contrast = 0.;
    for i in 0..n {
        coverage[i] = if side[i] { 1. } else { 0. };
        if !adjacent(i, w, n).any(|j| side[j] != side[i]) {
            continue;
        }
        // A cell can meet the opposite paint at a corner only. If
        // both ends of the progression are visible they fix the entire
        // range. An obscured neighbor cannot vouch for either end.
        let (mut first, mut last) = (low[i], high[i]);
        if f.coverage[i] > 0.5 {
            let mut lo = false;
            let mut hi = false;
            for j in adjacent(i, w, n) {
                if f.coverage[j] > 0.5 {
                    lo |= tone[j] == 0.;
                    hi |= tone[j] == end as f64;
                }
            }
            if lo && hi {
                first = 0.;
                last = end as f64;
            }
        }
        let range = last - first;
        if range == 0. {
            continue;
        }
        let (mut a, mut b) = (first, last);
        for j in neighbors(i, w, n) {
            a = a.min(low[j]);
            b = b.max(high[j]);
        }
        // A linear ramp doubles its range when the stencil doubles.
        // Count actual contrast, since an oblique crossing can include
        // several observations of very different strength.
        let step = (2. * range - (b - a)).max(0.);
        if f.coverage[i] > 0.5 {
            sharp += step;
            contrast += range;
        }
        if 2. * step <= range {
            continue;
        }
        // Follow each exposed side along the ray that actually
        // measured it. A change along the tangent is not a slope
        // through the edge.
        let along = |v: f64, sign: f64| {
            let mut delta = f64::INFINITY;
            for (axis, j) in neighbors(i, w, n).into_iter().enumerate() {
                if tone[j] != v {
                    continue;
                }
                let k = neighbors(j, w, n)[axis];
                let l = neighbors(k, w, n)[axis];
                delta = delta.min((sign * (tone[k] - v)).min(sign * (tone[l] - tone[k])));
            }
            if delta.is_finite() { v - sign * delta.max(0.) } else { v }
        };
        let lo = along(first, -1.);
        let hi = along(last, 1.);
        if lo <= tone[i] && tone[i] <= hi {
            coverage[i] = (hi - tone[i]) / (hi - lo);
            dark[i] = lo;
            if f.tone[i] != hi {
                highlights.push((i, hi));
            }
        }
    }
    if 2. * sharp <= contrast {
        return None;
    }
    for (i, t) in highlights {
        f.tone[i] = t;
    }
    contact(f, &mut dark, &mut coverage, &tone, w);
    let mut exposed = vec![0.; n];
    for i in 0..n {
        // Once the two paints are known, even a fractional cover
        // gives a sample of each. The actual outline uses the
        // unmodified continuous mask.
        exposed[i] = coverage[i] * f.coverage[i];
        if coverage[i] == 1. {
            f.coverage[i] = 0.;
        }
    }
    Some((Field { palette: f.palette.clone(), tone: dark, coverage: exposed }, coverage))
}

pub(crate) fn canvas(w: usize, h: usize) -> Ring {
    let w = w as i64 * PATH_UNITS as i64;
    let h = h as i64 * PATH_UNITS as i64;
    vec![[0, 0, w, 0, w, 0], [w, 0, w, h, w, h], [w, h, 0, h, 0, h], [0, h, 0, 0, 0, 0]]
}

pub(super) fn bgra(c: Color, alpha: f64) -> [u8; 4] {
    [c[0].round() as u8, c[1].round() as u8, c[2].round() as u8, (255. * alpha).round() as u8]
}
/// Extend the observed slope through missing cells near a boundary.
pub(super) fn continue_tone(tone: &mut [f64], w: usize, dist: &[usize]) {
    relax(tone, w, 1., |i| dist[i] == 0);
}

fn relax(tone: &mut [f64], w: usize, scale: f64, fixed: impl Fn(usize) -> bool) {
    let n = tone.len();
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    let mut free = Vec::new();
    for (i, &sample) in tone.iter().enumerate() {
        if fixed(i) {
            lo = lo.min(sample);
            hi = hi.max(sample);
        } else {
            free.push(i)
        }
    }
    if free.is_empty() || lo == hi {
        return;
    }
    // Only the first ring around a free sample enters the second Laplacian.
    let affected: Vec<_> = (0..n).filter(|&i| !fixed(i) || neighbors(i, w, n).into_iter().any(|j| !fixed(j))).collect();
    let mut lap = vec![0.; n];
    let mut trial = tone.to_vec();
    let mut prev = tone.to_vec();
    // The squared five-point Laplacian has spectral radius 8².
    let laplace = |v: &[f64], i: usize| {
        let [a, b, c, d] = neighbors(i, w, n);
        v[a] + v[b] + v[c] + v[d] - 4. * v[i]
    };
    for pass in 0..2 * PATH_UNITS as usize {
        for &i in &free {
            trial[i] = tone[i] + (tone[i] - prev[i]) * pass as f64 / (pass + 3) as f64
        }
        for &i in &affected {
            lap[i] = laplace(&trial, i)
        }
        let mut change: f64 = 0.;
        for &i in &free {
            prev[i] = tone[i];
            tone[i] = (trial[i] - laplace(&lap, i) / 64.).clamp(lo, hi);
            change = change.max((tone[i] - prev[i]).abs());
        }
        // A tint is an opacity. Measure its change on the same scale
        // as a level crossing before comparing with rounding precision.
        if change * scale < 0.5 {
            break;
        }
    }
}
// A rounded intensity profile can look like a solid spot with a noisy
// edge. Fit one diffusion step to each checkerboard half of the residual
// and ask whether it predicts the other half better than the hard outline.
fn soft(mask: &[f64], rings: &[Ring], w: usize, perimeter: f64) -> bool {
    let hard = contour::coverage(rings, w, mask.len() / w);
    let mut dot = [0.; 2];
    let mut norm = [0.; 2];
    for (i, &sample) in mask.iter().enumerate() {
        let d = neighbors(i, w, mask.len()).map(|j| hard[j]).iter().sum::<f64>() - 4. * hard[i];
        let k = (i % w + i / w) % 2;
        dot[k] += d * (sample - hard[i]);
        norm[k] += d * d;
    }
    if dot.iter().any(|&v| v <= 0.) {
        return false;
    }
    let gain = [0, 1].map(|i| {
        let step = dot[1 - i] / norm[1 - i];
        step * (2. * dot[i] - step * norm[i])
    });
    // Uniform rounding at the path precision adds variance h²/12 per axis.
    gain.iter().all(|&v| v > 0.) && gain[0] + gain[1] > 2. * perimeter / (12. * PATH_UNITS * PATH_UNITS)
}

// A linear ramp of width d integrates alpha*(1-alpha) to d/6.
// A unit square cannot project wider than its diagonal. For intervals,
// concavity bounds the integral below and opposing endpoints bound the
// perimeter above. Equal bounds give the measured perimeter itself.
fn sharp_perimeter(lo: &[f64], hi: &[f64], w: usize) -> Option<f64> {
    let jump = |a: usize, b: usize| (hi[a] - lo[b]).max(hi[b] - lo[a]);
    let variance = |a: f64| a * (1. - a);
    let mut fringe = 0.;
    let mut perimeter = 0.;
    for i in 0..lo.len() {
        let [a, b, c, d] = neighbors(i, w, lo.len());
        perimeter += libm::hypot(jump(a, b), jump(c, d)) * 0.5;
        fringe += variance(lo[i]).min(variance(hi[i]));
    }
    (perimeter > 0. && 6. * fringe <= std::f64::consts::SQRT_2 * perimeter).then_some(perimeter)
}

fn mark_outline(w: usize, area: &[usize], tone: &[usize], peak: usize, bg: &mut [f64]) -> Option<Vec<Ring>> {
    let n = tone.len();
    let (mut x, mut y, mut right, mut bottom) = (w, n / w, 0, 0);
    for &j in area {
        x = x.min(j % w);
        y = y.min(j / w);
        right = right.max(j % w);
        bottom = bottom.max(j / w);
    }
    let width = right - x + 3;
    let index = |j: usize| (j / w - y + 1) * width + (j % w - x + 1);
    let opacity = |j: usize, t: f64| ((tone[j] as f64 - t) / (peak as f64 - t).max(1.)).clamp(0., 1.);
    let mut mask = vec![0.; width * (bottom - y + 3)];
    {
        // Before relaxation a pixel is at its observed tone or the
        // highest pass to the rim, at least as high as its neighbors.
        // Each update can only lower it and preserves that direction
        // for later sweeps. The minimum over the area and rim is fixed.
        let floor = area
            .iter()
            .flat_map(|&j| neighbors(j, w, n).into_iter().chain([j]))
            .map(|i| bg[i])
            .fold(f64::INFINITY, f64::min);
        let mut upper = vec![0.; mask.len()];
        for &j in area {
            mask[index(j)] = opacity(j, bg[j]);
            upper[index(j)] = opacity(j, floor);
        }
        sharp_perimeter(&mask, &upper, width)?;
    }
    // Harmonic continuation keeps a linear slope exact and cannot
    // overshoot an observed brightness beside another stroke.
    loop {
        let mut change = 0.0_f64;
        for &j in area {
            let sum = neighbors(j, w, n).into_iter().map(|k| bg[k]).sum::<f64>();
            let value = (sum / 4.).min(tone[j] as f64);
            change = change.max((value - bg[j]).abs());
            bg[j] = value;
        }
        if change < 0.5 / PATH_UNITS {
            break;
        }
    }
    for &j in area {
        mask[index(j)] = opacity(j, bg[j]);
    }
    let perimeter = sharp_perimeter(&mask, &mask, width)?;
    let mut rings = contour::outline(&mask, width);
    if rings.is_empty() || soft(&mask, &rings, width, perimeter) {
        return None;
    }
    for p in rings.iter_mut().flatten() {
        for xy in p.as_chunks_mut::<2>().0 {
            xy[0] += (x as i64 - 1) * PATH_UNITS as i64;
            xy[1] += (y as i64 - 1) * PATH_UNITS as i64;
        }
    }
    Some(rings)
}

/// Flood from the visible rim in tonal order. The highest pass out of
/// a closed peak is the local substrate, even when that substrate slopes.
fn marks(f: &mut Field, w: usize) -> Vec<Shade> {
    let n = f.tone.len();
    let last = f.palette.len() - 1;
    let visible = |i: usize| f.coverage[i] > 0.5;
    let mut output = Vec::new();
    if last == 0 {
        return output;
    }
    for raised in [false, true] {
        let rank = |j| if raised { j } else { last - j };
        let tone: Vec<_> = f.tone.iter().map(|t| rank(t.round() as usize)).collect();
        let mut pass = vec![usize::MAX; n];
        let mut queue = vec![Vec::new(); last + 1];
        for i in 0..n {
            if !visible(i) {
                continue;
            }
            if i % w == 0 || i % w + 1 == w || i < w || i + w >= n || adjacent(i, w, n).any(|k| !visible(k)) {
                pass[i] = tone[i];
                queue[tone[i]].push(i);
            }
        }
        for k in (0..=last).rev() {
            while let Some(i) = queue[k].pop() {
                for j in adjacent(i, w, n) {
                    if pass[j] == usize::MAX && visible(j) {
                        pass[j] = k.min(tone[j]);
                        queue[pass[j]].push(j);
                    }
                }
            }
        }
        let mut relief: Vec<_> = (0..n).map(|i| tone[i] > pass[i].saturating_add(1)).collect();
        let mut bg: Vec<_> = (0..n).map(|i| tone[i].min(pass[i]) as f64).collect();
        let mut seen = vec![false; n];
        for i in 0..n {
            if !relief[i] {
                continue;
            }
            let mut ids = vec![i];
            relief[i] = false;
            let mut k = 0;
            while k < ids.len() {
                let u = ids[k];
                k += 1;
                for j in adjacent(u, w, n) {
                    if relief[j] {
                        ids.push(j);
                        relief[j] = false;
                    }
                }
            }
            let peak = ids.iter().map(|&j| tone[j]).max().unwrap();
            let pigment = f.palette[rank(peak)];
            if !ids.iter().any(|&j| distance(pigment, f.palette[rank(pass[j])]) >= STEP) {
                continue;
            }
            // The samples must span at least the cell stencil used to
            // establish this palette. The coverage fit tests the whole mark.
            if ids.len() < 2 * 2 {
                continue;
            }
            let mut area = Vec::new();
            for &j in &ids {
                for v in neighbors(j, w, n).into_iter().chain([j]) {
                    if !seen[v] && visible(v) {
                        area.push(v);
                        seen[v] = true;
                    }
                }
            }
            for &j in &area {
                seen[j] = false;
            }
            if area.iter().any(|&j| tone[j] > peak) {
                continue;
            }
            // Adjacent marks can share samples in their one-cell border.
            // Only a real mark removes ink from the substrate.
            let before: Vec<_> = area.iter().map(|&j| bg[j]).collect();
            let Some(rings) = mark_outline(w, &area, &tone, peak, &mut bg) else {
                for (j, prior) in area.into_iter().zip(before) {
                    bg[j] = prior;
                }
                continue;
            };
            for j in area {
                f.tone[j] = if raised { bg[j] } else { last as f64 - bg[j] };
            }
            output.push(Shade::solid(rings, bgra(pigment, 1.)));
        }
    }
    output
}

// Reject paint that varies too fast to trace. Otherwise return the mean
// number of tone steps beyond the first at a crossing, measured before
// the writer chooses how many contours to draw.
fn excess_levels(f: &Field, w: usize, base: Option<&[f64]>) -> Option<f64> {
    let color = |k: f64| f.palette[k.round() as usize];
    let at = |i: usize| {
        let p = color(f.tone[i]);
        if let Some(pred) = base {
            let g = color(pred[i]);
            std::array::from_fn(|r| p[r] - g[r])
        } else {
            p
        }
    };
    let mut measurements = 0usize;
    let mut variation = 0.;
    let mut squared = 0.;
    for (i, &alpha) in f.coverage.iter().enumerate() {
        if alpha <= 0.5 {
            continue;
        }
        let [left, _, above, _] = neighbors(i, w, f.tone.len());
        let p = at(i);
        for j in [left, above] {
            if j < i && f.coverage[j] > 0.5 {
                measurements += 1;
                let step = distance(p, at(j));
                variation += step;
                squared += step * step;
            }
        }
    }
    if variation > STEP * measurements as f64 {
        return None;
    }
    // Weight each color change by its size so flat paper cannot dilute
    // a crowded edge. The weighted mean is sum(d²) / sum(d) in byte values.
    let covered = STEP * variation;
    Some(if squared > covered { squared / covered - 1. } else { 0. })
}

// Handles can extend past a one-pixel loop and move when a curve is split.
fn fits_one_pixel(ring: &[[i64; 6]]) -> bool {
    use lyon_geom::{Box2D, CubicBezierSegment, point};
    let Some(&[.., x, y]) = ring.last() else { return false };
    let mut from = point(x as f64, y as f64);
    let mut bounds = Box2D::new(from, from);
    for segment in ring {
        let [a, b, c, d, x, y] = segment.map(|q| q as f64);
        let curve = CubicBezierSegment { from, ctrl1: point(a, b), ctrl2: point(c, d), to: point(x, y) };
        bounds = crate::curve_topology::hull(bounds, curve.bounding_box());
        if bounds.width() > PATH_UNITS || bounds.height() > PATH_UNITS {
            return false;
        }
        from = curve.to;
    }
    true
}

fn tints<'a>(values: &'a mut [f64], w: usize, dist: &[usize], ground: f64, scale: f64) -> contour::Levels<'a> {
    // A crossing reads two cells beyond the edge. The squared Laplacian
    // needs two more to continue its slope. Beyond that support, start at
    // the backing paint so unrelated patches do not share long contours.
    const SUPPORT: usize = 2 + 2;
    for (v, &d) in values.iter_mut().zip(dist) {
        if d > SUPPORT {
            *v = ground;
        }
    }
    relax(values, w, scale, |i| dist[i] <= SUPPORT);
    contour::Levels::new(values, w, dist, scale)
}

// A fully opaque tint replaces the paint underneath it. Its least-squares
// color is the mean in the final opacity bin. A single extreme pixel can
// locate the end of the palette but should not color the whole band.
fn opaque_colors(f: &Field, delta: &[f64], bins: usize) -> [Color; 2] {
    let mut means = [([0.; 3], 0.); 2];
    for (i, &v) in delta.iter().enumerate() {
        if f.coverage[i] > 0.5 && v.abs() * bins as f64 >= bins as f64 - 0.5 {
            let (sum, n) = &mut means[usize::from(v > 0.)];
            let c = f.palette[f.tone[i].round() as usize];
            for j in 0..3 {
                sum[j] += c[j];
            }
            *n += 1.;
        }
    }
    std::array::from_fn(|i| {
        let (sum, n) = means[i];
        if n > 0. { sum.map(|v| v / n) } else { f.palette[i * (f.palette.len() - 1)] }
    })
}

fn coat(mut f: Field, w: usize, matte: Option<&[f64]>, shades: &mut Vec<Shade>, cancel: &AtomicBool) -> Option<f64> {
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    let n = f.tone.len();
    let p = &f.palette;
    let counts = histogram(&f);
    let mode = counts.iter().enumerate().max_by_key(|&(_, &k)| k).unwrap().0;
    if counts[mode] == 0 {
        return Some(0.);
    }
    let back = matte.is_none();
    let coverage = matte.unwrap_or(&f.coverage);
    let mut rim = Vec::new();
    if !back {
        for i in 0..n {
            if f.coverage[i] > 0.5 && adjacent(i, w, n).any(|j| coverage[j] <= 0.5) {
                rim.push(f.tone[i].round() as usize)
            }
        }
    }
    let ground = if rim.is_empty() {
        mode
    } else {
        let k = rim.len() / 2;
        *rim.select_nth_unstable(k).1
    };
    let rings = if back { vec![canvas(w, n / w)] } else { contour::outline(coverage, w) };
    if rings.is_empty() {
        return Some(0.);
    }
    let mut layers = vec![Shade::solid(vec![canvas(w, n / w)], bgra(p[ground], 1.))];
    if back {
        super::light::expose(&mut f, w, ground, &mut layers, cancel);
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
    }
    let details = marks(&mut f, w);
    let p = &f.palette;
    let mut bounds = vec![0, mode, ground, p.len() - 1];
    let area = counts.iter().sum::<usize>() as f64;
    for (i, &freq) in counts.iter().enumerate() {
        if freq as f64 > area.sqrt()
            && freq >= counts[i.saturating_sub(1)]
            && freq >= counts[(i + 1).min(counts.len() - 1)]
        {
            bounds.push(i)
        }
    }
    bounds.sort_unstable();
    bounds.dedup();
    let mut stops = vec![0];
    for ab in bounds.windows(2) {
        let [a, b] = [ab[0], ab[1]];
        // A step is half a coordinate unit across this material's
        // measured range, in the same units as its scalar tone field.
        let steps = 2 * PATH_UNITS as usize;
        let pieces = ((b - a) * steps).div_ceil(p.len() - 1).min(b - a);
        for i in 1..=pieces {
            stops.push(a + ((b - a) * i + pieces / 2) / pieces);
        }
    }
    stops.dedup();
    let dist = spread(&mut f.tone, w, |i| f.coverage[i] > 0.5);
    continue_tone(&mut f.tone, w, &dist);
    let base = if layers.len() == 1 {
        super::ramp::underpaint(&f, w, cancel).map(|(gradient, values, alpha)| {
            layers[0].paint = ShadePaint::Gradient(gradient);
            (values, alpha)
        })
    } else {
        None
    };
    let excess = excess_levels(&f, w, base.as_ref().map(|(values, _)| values.as_slice()))?;
    let first_tint = layers.len();
    if let Some((_, mut delta)) = base {
        let count = (distance(p[0], p[p.len() - 1]) / STEP).ceil() as usize;
        let opaque = opaque_colors(&f, &delta, count);
        let mut cuts = tints(&mut delta, w, &dist, 0., count as f64 * STEP);
        for ascending in [false, true] {
            let end = if ascending { p.len() - 1 } else { 0 };
            for level in 0..count {
                if cancel.load(Ordering::Relaxed) {
                    return None;
                }
                let t = (level as f64 + 0.5) / count as f64;
                let rings = cuts.level(if ascending { t } else { -t }, ascending);
                if !rings.is_empty() {
                    let color = if level + 1 == count { opaque[usize::from(ascending)] } else { p[end] };
                    layers.push(Shade::solid(rings, bgra(color, 1. / (count - level) as f64)));
                }
            }
        }
    } else {
        let mut cuts = tints(&mut f.tone, w, &dist, ground as f64, 1.);
        let anchor = stops.iter().position(|&s| s == ground).unwrap();
        let lower = stops[..=anchor].windows(2).rev().map(|ab| (ab[1], ab[0]));
        let higher = stops[anchor..].windows(2).map(|ab| (ab[0], ab[1]));
        for (a, b) in lower.chain(higher) {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let rings = cuts.level((a + b) as f64 / 2., b > a);
            if !rings.is_empty() {
                layers.push(Shade::solid(rings, bgra(p[b], 1.)));
            }
        }
    }
    // Count only the specks made by slicing this paint into tints.
    // The mask, underlying light and independently fitted marks are separate.
    let weighted_specks = if excess > 0. {
        let tint_rings = layers[first_tint..].iter().flat_map(|s| &s.rings);
        excess * tint_rings.filter(|r| fits_one_pixel(r)).count() as f64
    } else {
        0.
    };
    layers.extend(details);
    if back {
        shades.extend(layers);
    } else if layers.len() == 1 {
        shades.push(Shade { rings, paint: layers.pop().unwrap().paint });
    } else {
        shades.push(Shade { rings, paint: ShadePaint::Mask(layers) });
    }
    Some(weighted_specks)
}

pub(super) fn render(mut fields: Vec<Field>, width: usize, cancel: &AtomicBool) -> Option<(Vec<Shade>, f64)> {
    let mut shades = Vec::new();
    let dark = split(&mut fields[0], width);
    let mut weighted_specks = coat(fields.remove(0), width, None, &mut shades, cancel)?;
    if let Some((over, mask)) = dark {
        weighted_specks += coat(over, width, Some(&mask), &mut shades, cancel)?;
    }
    for f in fields {
        let mask = f.coverage.clone();
        weighted_specks += coat(f, width, Some(&mask), &mut shades, cancel)?;
    }
    Some((shades, weighted_specks))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn gray(tone: Vec<f64>) -> Field {
        Field { palette: (0..=255).map(|i| [i as f64; 3]).collect(), coverage: vec![1.; tone.len()], tone }
    }
    #[test]
    fn splitting_a_tint_curve_does_not_change_its_size() {
        // The arch reaches 15 grid units at its midpoint. Its handles reach 20.
        let close = [16, 0, 0, 0, 0, 0];
        let whole = [[0, 20, 16, 20, 16, 0], close];
        let split = [[0, 10, 4, 15, 8, 15], [12, 15, 16, 10, 16, 0], close];
        assert!(fits_one_pixel(&whole));
        assert!(fits_one_pixel(&split));
        assert!(!fits_one_pixel(&[[0, 24, 16, 24, 16, 0], close]));
    }

    #[test]
    fn cancelled_tone_pass_keeps_the_existing_paint_stack() {
        let f = gray((0..32 * 32).map(|i| (i % 32) as f64).collect());
        let mut stack = vec![Shade::solid(vec![canvas(32, 32)], [125; 4])];
        let before = stack.clone();
        assert!(coat(f, 32, None, &mut stack, &AtomicBool::new(true)).is_none());
        assert_eq!(stack, before);
    }
    #[test]
    fn both_resolved_paints_contribute_to_a_partial_cell() {
        let w = 48;
        let mut f = gray(
            (0..w * w)
                .map(|p| match p % w {
                    0..=15 => 0.,
                    16 => 0.25 * (255. - 2.5 * 32.),
                    17 => 255. - 0.75 * 32.,
                    _ => 255.,
                })
                .collect(),
        );
        let (_, alpha) = split(&mut f, w).expect("a shadow under a dark edge");
        let i = 16 * w + 16;
        assert!(alpha[i] > 0.5);
        let dist = spread(&mut f.tone, w, |i| f.coverage[i] > 0.5);
        continue_tone(&mut f.tone, w, &dist);
        assert!((f.tone[i] - 175.).abs() <= STEP, "{}", f.tone[i]);
    }

    #[test]
    fn separate_a_contact_shadow_from_the_shape_that_casts_it() {
        let w = 48;
        // A straight half-covered boundary darkens the paper in proportion
        // to the ink in its four neighboring pixels. Ink stays black.
        let mut f = gray(
            (0..w * w)
                .map(|p| match p % w {
                    0..=15 => 0.,
                    16 => 0.5 * (255. - 2. * 32.),
                    17 => 255. - 0.5 * 32.,
                    _ => 255.,
                })
                .collect(),
        );
        let (_, alpha) = split(&mut f, w).expect("a shadow under a hard step");
        let i = 16 * w + 16;
        assert!((alpha[i] - 0.5).abs() <= 0.5 / PATH_UNITS, "{}", alpha[i]);
        assert!((f.tone[i] - 191.).abs() <= STEP, "{}", f.tone[i]);
    }

    #[test]
    fn a_tangential_gradient_does_not_move_a_straight_edge() {
        let w = 48;
        let mut f = gray(
            (0..w * w)
                .map(|p| {
                    let h = (120. + (p / w) as f64 * 6.).min(255.);
                    match p % w {
                        0..=15 => 0.,
                        16 => h / 2.,
                        _ => h,
                    }
                })
                .collect(),
        );
        let (_, alpha) = split(&mut f, w).expect("a straight edge shaded along its tangent");
        for y in 4..18 {
            let i = y * w + 16;
            assert_eq!(alpha[i], 0.5, "y={y}");
        }
    }

    #[test]
    fn estimate_both_colors_at_the_crossing() {
        let w = 48;
        let mut f = gray(
            (0..w * w)
                .map(|p| {
                    let x = p % w;
                    if x < 16 {
                        0.
                    } else if x == 16 {
                        96.
                    } else {
                        (192. + 8. * (x - 16) as f64).min(255.)
                    }
                })
                .collect(),
        );
        let (_, alpha) = split(&mut f, w).expect("a dark edge against a ramp");
        for y in 1..w - 1 {
            let i = y * w + 16;
            assert_eq!(alpha[i], 0.5);
            assert_eq!(f.tone[i], 192.);
        }
    }

    #[test]
    fn the_entire_diagonal_aperture_contributes_to_the_edge() {
        let w = 48;
        // Exact cell integrals of a white plane cut by y = x + phase.
        for phase in [0., 0.25, 0.5, 0.75] {
            let mut field = gray(
                (0..w * w)
                    .map(|i| {
                        let d = (i / w) as f64 - (i % w) as f64 - phase;
                        let corner = (1. - d.abs()).max(0.).powi(2) / 2.;
                        (255. * if d >= 0. { 1. - corner } else { corner }).round()
                    })
                    .collect(),
            );
            let intensity = field.tone.clone();
            let (_, alpha) = split(&mut field, w).expect("a single hard step");
            for i in 0..w * w {
                if i % w == 0 || i % w == w - 1 || i / w == 0 || i / w == w - 1 {
                    continue;
                }
                assert!(((1. - alpha[i]) * 255. - intensity[i]).abs() < 1e-6, "phase {phase} at {i}: {:?}", alpha[i]);
            }
        }
    }
    #[test]
    fn separate_a_flat_mark_from_a_sloping_field() {
        let mut f = gray(
            (0..40 * 40)
                .map(|i| {
                    let x = (i % 40) as f64;
                    let y = (i / 40) as f64;
                    if libm::hypot(x - 24., y - 17.) < 5. { 50. } else { 120. + 2. * x }
                })
                .collect(),
        );
        let marks = marks(&mut f, 40);
        assert_eq!(marks.len(), 1);
        assert!((f.tone[17 * 40 + 24] - 168.).abs() < 1.);
    }
    #[test]
    fn a_soft_change_is_not_a_flat_mark() {
        let mut f = gray(
            (0..40 * 40)
                .map(|i| {
                    let d = libm::hypot((i % 40) as f64 - 20., (i / 40) as f64 - 20.);
                    90. + (d * 6.).min(60.)
                })
                .collect(),
        );
        assert!(marks(&mut f, 40).is_empty());
    }

    #[test]
    fn declining_a_soft_peak_cannot_change_a_nearby_hard_mark() {
        let w = 27;
        let sample = |soft: bool| {
            let mut field = gray(
                (0..w * 16)
                    .map(|i| {
                        let (x, y) = (i % w, i / w);
                        if (15..25).contains(&x) && (2..14).contains(&y) {
                            220.
                        } else if (x == 0 || x == w - 1 || y == 0 || y == 15) && x != 13 {
                            90.
                        } else if soft {
                            let d = libm::hypot(x as f64 - 7., y as f64 - 7.);
                            100. + (120. - 20. * d).max(0.)
                        } else {
                            100.
                        }
                    })
                    .collect(),
            );
            let found = marks(&mut field, w);
            assert_eq!(found.len(), 1);
            field.tone[7 * w + 15]
        };
        assert_eq!(sample(false), sample(true));
    }

    #[test]
    fn retain_the_soft_edge_of_an_extremum() {
        let w = 32;
        // A sharp disk and the same disk with a small isotropic spread.
        let disk: Vec<_> = (0..w * w)
            .map(|p| {
                let mut inside = 0;
                for x in 0..16 {
                    for y in 0..16 {
                        let u = (p % w) as f64 + (x as f64 + 0.5) / 16. - 16.;
                        let v = (p / w) as f64 + (y as f64 + 0.5) / 16. - 16.;
                        inside += usize::from(u * u + v * v < 25.);
                    }
                }
                inside as f64 / 256.
            })
            .collect();
        let mut hard = gray(disk.iter().map(|a| (200. - 160. * a).round()).collect());
        let mut soft = gray(
            disk.iter()
                .enumerate()
                .map(|(i, a)| {
                    let sum = neighbors(i, w, disk.len()).map(|j| disk[j]).iter().sum::<f64>();
                    (200. - 160. * (a + (sum - 4. * a) / 32.)).round()
                })
                .collect(),
        );
        assert_eq!(marks(&mut hard, w).len(), 1);
        assert!(marks(&mut soft, w).is_empty());
    }
    #[test]
    fn all_tints_share_the_measured_silhouette() {
        let mut f = gray((0..32 * 32).map(|i| (i % 32 * 8) as f64).collect());
        for i in 0..32 * 32 {
            f.coverage[i] = if i / 32 < 10 {
                0.
            } else if i / 32 == 10 {
                0.25
            } else {
                1.
            };
        }
        let edge = contour::outline(&f.coverage, 32);
        let mut scene = Vec::new();
        let mask = f.coverage.clone();
        coat(f, 32, Some(&mask), &mut scene, &AtomicBool::new(false)).unwrap();
        assert_eq!(scene.len(), 1);
        assert_eq!(scene[0].rings, edge);
        let super::super::ShadePaint::Gradient(paint) = &scene[0].paint else {
            panic!("one continuous fill over the same silhouette")
        };
        assert_eq!(paint.stops, vec![(0., [0, 0, 0, 255]), (1., [248, 248, 248, 255])]);

        let mut f =
            gray((0..32 * 32).map(|i| if i / 32 == 18 || i / 32 == 19 { 50. } else { (i % 32 * 8) as f64 }).collect());
        f.coverage = mask.clone();
        let mut scene = Vec::new();
        coat(f, 32, Some(&mask), &mut scene, &AtomicBool::new(false)).unwrap();
        assert_eq!(scene.len(), 1);
        assert_eq!(scene[0].rings, edge);
        assert!(matches!(&scene[0].paint,super::super::ShadePaint::Mask(s) if s.len()>1));
    }
    #[test]
    fn separate_patches_do_not_share_a_distant_shading_contour() {
        let w = 144;
        let h = 64;
        let mut f = gray(
            (0..w * h)
                .map(|i| {
                    let x = i % w % 80;
                    let y = i / w;
                    4. * x.clamp(16, 47) as f64 + (y as f64 - 32.).abs()
                })
                .collect(),
        );
        for (i, a) in f.coverage.iter_mut().enumerate() {
            *a = if (16..48).contains(&(i % w % 80)) && (16..48).contains(&(i / w)) { 1. } else { 0. };
        }
        let mut scene = Vec::new();
        let mask = f.coverage.clone();
        coat(f, w, Some(&mask), &mut scene, &AtomicBool::new(false)).unwrap();
        let ShadePaint::Mask(tones) = &scene[0].paint else { panic!("two shaded swatches") };
        // The backing covers the paper. Each additional tint belongs to a swatch.
        let mid = (w / 2) as i64 * PATH_UNITS as i64;
        for ring in tones.iter().skip(1).flat_map(|shade| &shade.rings) {
            let left = ring[0][4] < mid;
            assert!(ring.iter().flatten().step_by(2).all(|&x| (x < mid) == left));
        }
        let paper = super::super::Surface(scene).render(w as i64, h as i64, 1., [0.; 2]).unwrap();
        for left in [16, 96] {
            for x in [left + 5, left + 26] {
                let i = 32 * w + x;
                assert!((paper.bgra[4 * i] as f64 - 4. * (x % 80) as f64).abs() <= STEP);
            }
        }
    }

    #[test]
    fn separate_shaded_ink_from_paper_without_thresholding_away_coverage() {
        let mut f = gray(
            (0..32 * 32)
                .map(|i| match i % 32 {
                    0..=14 => 255.,
                    15 => 191.,
                    16..=23 => 0.,
                    _ => ((i % 32 - 23) * 8) as f64,
                })
                .collect(),
        );
        let (top, _) = split(&mut f, 32).unwrap();
        for row in top.coverage.chunks_exact(32) {
            assert_eq!(row[14], 0.);
            assert!((row[15] - 64. / 255.).abs() < 1e-6);
            assert_eq!(row[16], 1.);
            assert_eq!(row[31], 1.);
        }
        assert_eq!(top.tone[31], 64.);
        assert_eq!(f.tone[15], 255.);
    }
    #[test]
    fn a_gradual_fill_should_remain_one_paint() {
        let mut f = gray((0..64 * 64).map(|i| ((i % 64) as f64 - 16.).clamp(0., 32.) * 255. / 32.).collect());
        assert!(split(&mut f, 64).is_none());
    }
    #[test]
    fn one_ramp_cannot_justify_stacking_contours_for_unresolved_texture() {
        let w = 32;
        let f = gray(
            (0..w * w)
                .map(|i| {
                    let (x, y) = (i % w, i / w);
                    if y < w / 2 { (x * 8) as f64 } else { ((x * 13 + y * 23) % 29 * 8) as f64 }
                })
                .collect(),
        );
        assert!(render(vec![f], w, &AtomicBool::new(false)).is_none());
    }
    #[test]
    fn continuous_tints_do_not_cut_holes_in_an_opaque_canvas() {
        let f = gray((0..32 * 32).map(|i| (i % 32 * 8) as f64).collect());
        let (shades, _) = render(vec![f], 32, &AtomicBool::new(false)).unwrap();
        assert_eq!(shades.len(), 1);
        assert_eq!(shades[0].rings, vec![canvas(32, 32)]);
        let super::super::ShadePaint::Gradient(paint) = &shades[0].paint else { panic!("opaque gradient") };
        assert_eq!(paint.stops, vec![(0., [0, 0, 0, 255]), (1., [248, 248, 248, 255])]);
    }
    #[test]
    fn a_shaded_plate_continues_under_a_crossing_mark() {
        let w = 64;
        let f = gray(
            (0..w * w)
                .map(|i| {
                    let (x, y) = (i % w, i / w);
                    if x + 2 * y >= 90 && x + 2 * y < 96 { 20. } else { 60. + 3. * y as f64 }
                })
                .collect(),
        );
        let (shades, _) = render(vec![f], w, &AtomicBool::new(false)).unwrap();
        let base = shades
            .iter()
            .find_map(|s| match &s.paint {
                super::super::ShadePaint::Gradient(g) if s.rings == [canvas(w, w)] => Some(g),
                _ => None,
            })
            .expect("one continuous gradient under the mark");
        assert!(matches!(base.axis, super::super::Axis::Linear(_)));
        assert_eq!(base.stops.len(), 2);
        let mut endpoints = base.stops.iter().map(|(_, c)| c[0]).collect::<Vec<_>>();
        endpoints.sort_unstable();
        assert!(endpoints[0] <= 60 && endpoints[1] >= 249);
        let mut ink = vec![0.; w * w];
        for s in &shades {
            if let super::super::ShadePaint::Solid([v, _, _, opacity]) = s.paint
                && v <= 20 + STEP as u8
            {
                let a = contour::coverage(&s.rings, w, w);
                for (u, p) in ink.iter_mut().zip(a) {
                    *u += p * (1. - *u) * opacity as f64 / 255.;
                }
            }
        }
        assert!(ink[32 * w + 29] > 0.5 && ink[32 * w + 41] < 0.5);
    }
    #[test]
    fn a_partial_contrast_relief_keeps_its_tonal_resolution() {
        let w = 64;
        let count = |increment: usize| {
            let field = Field {
                palette: (0..=64).map(|i| [(i * increment) as f64; 3]).collect(),
                tone: (0..w * w)
                    .map(|i| {
                        let x = (i % w) as f64 - 31.5;
                        let y = (i / w) as f64 - 31.5;
                        (64. - 2. * libm::hypot(x, y)).max(0.).round()
                    })
                    .collect(),
                coverage: vec![1.; w * w],
            };
            let mut scene = Vec::new();
            let mask = field.coverage.clone();
            coat(field, w, Some(&mask), &mut scene, &AtomicBool::new(false)).unwrap();
            let super::super::ShadePaint::Mask(tones) = &scene[0].paint else { panic!("nested contours") };
            tones.len()
        };
        assert_eq!(count(1), count(3));
    }
    #[test]
    fn declining_a_split_preserves_the_sampled_tones() {
        let w = 48;
        let mut f = gray(
            (0..w * 192)
                .map(|i| {
                    let x = (i % w) as f64;
                    if i / w == 0 { if x < 24. { 0. } else { 255. } } else { ((x - 8.) * 8.).clamp(0., 255.) }
                })
                .collect(),
        );
        f.coverage[w..3 * w].fill(0.);
        let original = f.tone.clone();
        let coverage = f.coverage.clone();
        assert!(split(&mut f, w).is_none());
        for i in 0..original.len() {
            assert_eq!(f.tone[i], original[i], "paint at pixel {i}");
            assert_eq!(f.coverage[i], coverage[i], "coverage at pixel {i}");
        }
    }

    #[test]
    fn one_extreme_pixel_cannot_recolor_an_opaque_band() {
        let w = 64;
        for mirror in [false, true] {
            let code = |v| if mirror { 255. - v } else { v };
            let f = gray(
                (0..w * w)
                    .map(|i| {
                        code(if i == 0 {
                            0.
                        } else if i / w < 16 {
                            2.
                        } else {
                            180. + (i % w) as f64
                        })
                    })
                    .collect(),
            );
            let (shades, _) = render(vec![f], w, &AtomicBool::new(false)).unwrap();
            assert!(matches!(shades[0].paint, ShadePaint::Gradient(_)));
            let opaque = shades.iter().rev().find_map(|v| {
                let ShadePaint::Solid([r, _, _, 255]) = v.paint else { return None };
                (contour::coverage(&v.rings, w, w)[w * 8 + 32] > 0.5).then_some(r)
            });
            assert_eq!(opaque, Some(code(2.) as u8));
        }
    }
    #[test]
    fn a_median_tie_cannot_hide_a_ramp_when_its_colors_are_inverted() {
        let w = 64;
        for mirror in [false, true] {
            let code = |v| if mirror { 255. - v } else { v };
            let field = gray(
                (0..w * w)
                    .map(|i| {
                        let ground = 128. + 2. * (i % w) as f64;
                        code(if i / w < w / 4 { ground / 2. } else { ground })
                    })
                    .collect(),
            );
            let mut shades = Vec::new();
            let mask = field.coverage.clone();
            coat(field, w, Some(&mask), &mut shades, &AtomicBool::new(false)).unwrap();
            let ShadePaint::Mask(tones) = &shades[0].paint else { panic!("shaded plate") };
            assert!(matches!(tones[0].paint, ShadePaint::Gradient(_)));
            let paint =
                super::super::Surface::try_from(shades).unwrap().render(w as i64, w as i64, 1., [0.; 2]).unwrap();
            for x in 0..w {
                let v = paint.bgra[4 * (w * 8 + x)];
                assert!(v.abs_diff(code((64 + x) as f64) as u8) <= (STEP * 0.5) as u8, "{mirror} {x} {v}");
            }
        }
    }
}
