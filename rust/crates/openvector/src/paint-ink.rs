//! A narrow mark made by overpainting has a nonlinear relation between
//! pixel area and darkness. Fit its two sides together, with the local
//! color of the substrate and an independently supported printing depth.
use super::{
    Axis, Gradient, Ring, Shade, ShadePaint,
    illumination::take_component,
    spectrum::{Color, STEP, color, sub},
    tones::{adjacent, bgra, neighbors},
};
use crate::{curve_coverage::PATH_UNITS, fitting::solve_normal_equations, image_resize::OwnedImage};
use std::sync::atomic::{AtomicBool, Ordering};

/// A covered sample can reach each flank through an adjacent mixed cell.
const RADIUS: usize = 2;
const HALF: usize = RADIUS + 1;
const ROWS: usize = 2 * HALF + 1;
const SAMPLES: usize = PATH_UNITS as usize / 2;
type Params = [f64; 13];

fn basis(t: f64) -> [f64; 4] {
    let s = 1. - t;
    [s * s * s, 3. * s * s * t, 3. * s * t * t, t * t * t]
}
fn sum<const N: usize>(a: [f64; N], b: &[f64]) -> f64 {
    (0..N).map(|k| a[k] * b[k]).sum()
}
fn nearest(v: &[f64]) -> f64 {
    let mut copy = v.to_vec();
    let m = v.len() / 2;
    *copy.select_nth_unstable_by(m, |a, b| a.total_cmp(b)).1
}
fn fit<const N: usize>(obs: &[f64], at: impl Fn(usize) -> [f64; N]) -> [f64; N] {
    let mut mat = [[0.; N]; N];
    let mut rhs = [0.; N];
    for (i, &v) in obs.iter().enumerate() {
        let row = at(i);
        for j in 0..N {
            rhs[j] += row[j] * v;
            for k in 0..N {
                mat[j][k] += row[j] * row[k]
            }
        }
    }
    solve_normal_equations(&mut mat, &mut rhs);
    rhs
}

// If each application increases pigment by the same increment, a covered
// area a transmits (1-a)^k of the kth increment. Average those transmissions.
// Return the amount deposited and its two partial derivatives.
fn exposure(area: f64, passes: f64) -> [f64; 3] {
    if area <= 0. {
        return [0., (passes + 1.) / 2., 0.];
    }
    if area >= 1. {
        return [1., 1. / passes, 0.];
    }
    let clear = 1. - area;
    let log = libm::log1p(-area);
    let loss = -libm::expm1(log * passes);
    let transmitted = loss / (passes * area);
    [
        1. - clear * transmitted,
        (transmitted - (1. - loss)) / area,
        clear * (transmitted + (1. - loss) * log / area) / passes,
    ]
}

struct Column {
    first: f64,
    paper: f64,
    center: [f64; 4],
    interval: [[f64; 4]; SAMPLES],
    signal: [f64; ROWS],
}

impl Column {
    fn new(index: usize, size: f64, mid: f64, paper: f64) -> Self {
        let x = index as f64;
        Self {
            first: mid.floor() - HALF as f64,
            paper,
            center: basis(x / size),
            interval: std::array::from_fn(|k| basis((x - 0.5 + (k as f64 + 0.5) / SAMPLES as f64) / size)),
            signal: [0.; ROWS],
        }
    }

    fn observe(&mut self, y: usize, strength: f64) -> Option<()> {
        let k = usize::try_from((y as f64 - self.first) as isize).ok()?;
        *self.signal.get_mut(k)? = strength;
        Some(())
    }
}

struct Loss {
    matrix: [[f64; 13]; 13],
    rhs: Params,
    halves: [f64; 2],
}

// A soft print can have several coincident or progressively narrower
// deposits. Full pigment lies on the centerline in both cases.
fn width_scale(k: usize, n: f64, variation: f64) -> f64 {
    1. + variation * (n + 1. - 2. * k as f64) / n
}

fn deposits(col: &Column, params: &Params, variation: f64) -> ([f64; ROWS], [[f64; 8]; ROWS], [f64; ROWS]) {
    let count = params[12];
    let mut pigment = [0.; ROWS];
    let mut normal = [[0.; 8]; ROWS];
    let mut depth = [0.; ROWS];
    let layers = if variation == 0. { 1 } else { count as usize };
    for k in 1..=layers {
        let width = width_scale(k, count, variation);
        let mut area = [0.; ROWS];
        let mut deriv = [[0.; 8]; ROWS];
        for &b in &col.interval {
            let center = sum(b, params);
            let half = sum(b, &params[4..]) * width / 2.;
            let (lo, hi) = (center - half, center + half);
            for j in 0..ROWS {
                let a = col.first + j as f64;
                let len = hi.min(a + 1.) - lo.max(a);
                if len <= 0. {
                    continue;
                }
                area[j] += len / SAMPLES as f64;
                let h = f64::from(hi < a + 1.);
                let l = f64::from(lo > a);
                for i in 0..4 {
                    deriv[j][i] += (h - l) * b[i] / SAMPLES as f64;
                    deriv[j][i + 4] += (h + l) * b[i] * width / (2 * SAMPLES) as f64;
                }
            }
        }
        for j in 0..ROWS {
            if variation == 0. {
                let [paint, a, d] = exposure(area[j], count);
                pigment[j] = paint;
                depth[j] = d;
                normal[j] = deriv[j].map(|x| a * x);
            } else {
                let diff = k as f64 / count - pigment[j];
                pigment[j] += diff * area[j];
                for i in 0..8 {
                    normal[j][i] = normal[j][i] * (1. - area[j]) + diff * deriv[j][i];
                }
            }
        }
    }
    (pigment, normal, depth)
}

// The spacing between coats is not observed directly. Average over all
// positive final widths using the evidence of each fit. Composite Simpson
// integration spans the two halves of the admissible interval.
fn pressure(shaft: &[Column], start: Params, taper: bool) -> (Params, f64) {
    let fits = [0., 0.25, 0.5, 0.75, 1.].map(|u| {
        let (p, loss) = refine(shaft, start, false, u, taper);
        (p, loss.total().max(1. / 12.), u)
    });
    let best = fits.iter().map(|x| x.1).fold(f64::INFINITY, f64::min);
    let mut weight = 0.;
    let mut average = [0.; 13];
    let mut spread = 0.;
    for ((p, loss, u), w) in fits.into_iter().zip([1., 4., 2., 4., 1.]) {
        let s = w * libm::pow(best / loss, shaft.len() as f64 / 2.);
        spread += s * u;
        weight += s;
        for i in 0..12 {
            average[i] += s * p[i];
        }
    }
    let mut average = average.map(|x| x / weight);
    average[12] = start[12];
    (average, spread / weight)
}

impl Loss {
    fn total(&self) -> f64 {
        self.halves[0] + self.halves[1]
    }
    fn measure(cols: &[Column], params: &Params, free: bool, variation: f64, taper: bool) -> Self {
        let mut out = Self { matrix: [[0.; 13]; 13], rhs: [0.; 13], halves: [0.; 2] };
        for (i, col) in cols.iter().enumerate() {
            let (deposited, deriv, depth) = deposits(col, params, variation);
            let strength = (col.paper - sum(col.center, &params[8..])).max(0.);
            for k in 0..ROWS {
                let mut row = [0.; 13];
                if deposited[k] == 0. && col.signal[k] == 0. {
                    continue;
                }
                let paint = deposited[k];
                let residual = col.signal[k] - strength * paint;
                out.halves[(i + k + col.first as usize) % 2] += residual * residual;
                for j in 0..8 {
                    row[j] = strength * deriv[k][j];
                }
                if taper {
                    row[4] += (2. * row[5] + row[6]) / 3.;
                    row[7] += (row[5] + 2. * row[6]) / 3.;
                    row[5] = 0.;
                    row[6] = 0.;
                }
                if free {
                    row[12] = strength * depth[k];
                }
                if strength > 0. {
                    for j in 0..4 {
                        row[j + 8] = -paint * col.center[j];
                    }
                }
                for j in 0..13 {
                    out.rhs[j] += residual * row[j];
                    for l in 0..13 {
                        out.matrix[j][l] += row[j] * row[l]
                    }
                }
            }
        }
        out
    }
}

fn linearize_width(p: &mut Params) {
    p[5] = (p[7] + 2. * p[4]) / 3.;
    p[6] = (2. * p[7] + p[4]) / 3.;
}

fn refine(cols: &[Column], start: Params, free: bool, variation: f64, taper: bool) -> (Params, Loss) {
    let mut p = start;
    let mut best = Loss::measure(cols, &p, free, variation, taper);
    let mut damping = 1. / 255.;
    // Propagate the finite precision of the observed ink. Further gains less
    // than one byte's quantization variance do not distinguish two solutions.
    loop {
        let mut mat = best.matrix;
        let mut delta = best.rhs;
        for (k, row) in mat.iter_mut().enumerate() {
            row[k] += damping * row[k].max(1.);
        }
        solve_normal_equations(&mut mat, &mut delta);
        let mut trial = [0.; 13];
        for i in 0..13 {
            trial[i] = match i {
                0..8 => (p[i] + delta[i]).clamp(start[i] - 1., start[i] + 1.),
                8..12 => (p[i] + delta[i]).clamp(0., 255.),
                _ => (p[i] + delta[i]).clamp(1., 255.),
            }
        }
        if taper {
            linearize_width(&mut trial);
        }
        let score = Loss::measure(cols, &trial, free, variation, taper);
        if score.total() < best.total() {
            let gain = best.total() - score.total();
            p = trial;
            best = score;
            if gain < 1. / 12. {
                break;
            }
            damping *= 0.5;
        } else {
            if damping >= 255. {
                break;
            }
            damping *= 2.;
        }
    }
    (p, best)
}

#[derive(Clone, Copy)]
struct Span {
    vertical: bool,
    offset: usize,
    count: usize,
}
impl Span {
    fn axes(ids: &[usize], w: usize) -> [Self; 2] {
        let mut min = [usize::MAX; 2];
        let mut max = [0; 2];
        for &i in ids {
            for (j, a) in [i % w, i / w].into_iter().enumerate() {
                min[j] = min[j].min(a);
                max[j] = max[j].max(a)
            }
        }
        std::array::from_fn(|j| Self { vertical: j == 1, offset: min[j], count: max[j] - min[j] + 1 })
    }

    fn new(ids: &[usize], w: usize) -> Self {
        let [x, y] = Self::axes(ids, w);
        if y.count > x.count { y } else { x }
    }

    // Rounding can move a mixed sample onto the substrate. Include a
    // cell on each flank without extending the mark or changing its axis.
    fn footprint(self, ids: &[usize], w: usize, n: usize, include: impl Fn(usize) -> bool) -> Vec<usize> {
        let mut cells = Vec::with_capacity(ids.len() * 3);
        for &i in ids {
            let [l, r, a, b] = neighbors(i, w, n);
            cells.push(i);
            cells.extend((if self.vertical { [l, r] } else { [a, b] }).into_iter().filter(|&j| include(j)));
        }
        cells.sort_unstable();
        cells.dedup();
        cells
    }

    // A convex stroke has a unimodal area as a unit strip slides along
    // either axis. Only a dip below both lower bounds proves a break.
    fn sections(self, ids: &[usize], w: usize, n: usize, bounds: impl Fn(usize) -> [f64; 2]) -> impl Fn(usize) -> bool {
        let mut area = vec![[0.; 2]; self.count];
        for i in self.footprint(ids, w, n, |_| true) {
            let j = self.at(i, w).0;
            let [lo, hi] = bounds(i);
            area[j][0] += lo;
            area[j][1] += hi;
        }
        let mut left = 0_f64;
        let mut intact = Vec::with_capacity(self.count);
        for &[lo, hi] in &area {
            intact.push(left <= hi);
            left = left.max(lo);
        }
        let mut right = 0_f64;
        for (keep, [lo, hi]) in intact.iter_mut().zip(area).rev() {
            *keep |= right <= hi;
            right = right.max(lo);
        }
        move |i| {
            let j = if self.vertical { i / w } else { i % w };
            (self.offset..self.offset + self.count).contains(&j) && intact[j - self.offset]
        }
    }

    fn at(self, i: usize, w: usize) -> (usize, usize) {
        let (x, y) = (i % w, i / w);
        if self.vertical { (y - self.offset, x) } else { (x - self.offset, y) }
    }
}

// Fit a change of pigment at fixed area, before altering either flank.
// For one side of the change, predict the observed darkness by
// (paper - intercept - slope * t) * exposure. All splits share the sums.
fn pigment_change(cols: &[Column], p: &Params, trim: usize, base: f64) -> Option<(f64, [f64; 4])> {
    let sample = |j: usize| {
        let c = &cols[j];
        let t = j as f64 / (cols.len() - 1) as f64;
        let mut stats = [0.; 6];
        for (k, &signal) in c.signal.iter().enumerate() {
            let y = c.first + k as f64;
            let area = c
                .interval
                .iter()
                .map(|&b| {
                    let v = sum(b, p) - y;
                    let half = sum(b, &p[4..]) / 2.;
                    ((v + half).min(1.) - (v - half).max(0.)).max(0.)
                })
                .sum::<f64>()
                / SAMPLES as f64;
            let paint = exposure(area, p[12])[0];
            let y = paint * c.paper - signal;
            let a = paint * paint;
            for (stat, value) in stats.iter_mut().zip([a, a * t, a * t * t, paint * y, paint * y * t, y * y]) {
                *stat += value;
            }
        }
        stats
    };
    let line = |[w, x, xx, y, xy, yy]: [f64; 6], lo: f64, hi: f64| {
        let det = w * xx - x * x;
        let b = (xy * w - y * x) / det;
        let a = (y - b * x) / w;
        let colors = [lo, hi].map(|u| (a + b * u).clamp(0., 255.));
        let m = (colors[1] - colors[0]) / (hi - lo);
        let c = colors[0] - m * lo;
        (colors, (yy + 2. * (c * m * x - c * y - m * xy) + w * c * c + xx * m * m).max(0.))
    };
    let mut prefix = vec![[0.; 6]; cols.len() + 1];
    let last = cols.len() - trim;
    for j in trim..last {
        let v = sample(j);
        prefix[j + 1] = std::array::from_fn(|k| prefix[j][k] + v[k]);
    }
    let mut best = None;
    let mut error = base;
    // Two samples determine a line. Each side needs independent support too.
    for j in trim + 3..=last - 3 {
        let t = (j as f64 - 0.5) / (cols.len() - 1) as f64;
        let ([a, b], l) = line(prefix[j], 0., t);
        let ([c, d], r) = line(std::array::from_fn(|k| prefix[last][k] - prefix[j][k]), t, 1.);
        if l + r < error {
            error = l + r;
            best = Some((t, [a, b, c, d]));
        }
    }
    let n = (last - trim) as f64;
    // The pair of lines uses the same four colors as the cubic. Charge
    // for the extra search among the possible locations of the step.
    best.filter(|_| n * libm::log(base / error) > 2. * libm::log(n))
}

fn dye_basis(t: f64, knot: Option<f64>) -> [f64; 4] {
    match knot {
        None => basis(t),
        Some(u) if t < u => [1. - t / u, t / u, 0., 0.],
        Some(u) => [0., 0., (1. - t) / (1. - u), (t - u) / (1. - u)],
    }
}

fn profile(
    span: Span,
    ids: &[usize],
    w: usize,
    paper: &[f64],
    field: &[f64],
    cancel: &AtomicBool,
) -> Option<(Params, [End; 2], Option<f64>, f64)> {
    let n = span.count;
    // The projected center and width of each column give two measurements.
    // Two cubic boundaries need eight coefficients, plus the varying ink.
    if n <= 8 {
        return None;
    }
    let mut high = vec![0_f64; n];
    let mut low = vec![255_f64; n];
    let mut mass = vec![0.; n];
    let mut center = vec![0.; n];
    for &i in ids {
        let (j, y) = span.at(i, w);
        let v = paper[i] - field[i];
        high[j] = high[j].max(paper[i]);
        low[j] = low[j].min(field[i]);
        mass[j] += v;
        center[j] += (y as f64 + 0.5) * v;
    }
    let base = nearest(&high);
    if high.iter().filter(|&&v| v == base).count() * 2 <= n {
        return None;
    }
    let mut widths = mass.clone();
    for j in 0..n {
        center[j] /= mass[j];
        widths[j] /= high[j] - low[j];
    }
    let size = (n - 1) as f64;
    let at = |i: usize| basis(i as f64 / size);
    let mut params = [0.; 13];
    params[0..4].copy_from_slice(&fit(&center, at));
    params[4..8].copy_from_slice(&fit(&widths, at));
    params[8..12].copy_from_slice(&fit(&low, at).map(|v| v.clamp(0., 255.)));
    params[12] = 1.;
    let mut cubic = 0.;
    let mut radius = 0_f64;
    let mut columns = Vec::new();
    for i in 0..n {
        let mid = sum(at(i), &params);
        let width = sum(at(i), &params[4..]);
        // A center quantized to a cell may move by half a pixel. A width
        // is the difference of two edges, each with this uncertainty.
        if (center[i] - mid).abs() > 0.5 || width <= 0. || (widths[i] - width).abs() > 1. {
            return None;
        }
        cubic += (center[i] - mid).powi(2);
        radius = radius.max(width / 2.);
        columns.push(Column::new(i, size, mid, high[i]));
    }
    let trim = radius.ceil() as usize;
    if n <= 2 * trim + 8 {
        return None;
    }
    // A continuous hinge with a free break costs as much as a cubic.
    // Reject a smooth proposal if the observed centers support a corner.
    for j in 1..n - 1 {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let row = |i: usize| [1., i as f64, i.saturating_sub(j) as f64];
        let model = fit(&center, row);
        let broken = (0..n).map(|i| (center[i] - sum(row(i), &model)).powi(2)).sum::<f64>();
        if broken <= cubic {
            return None;
        }
    }
    for &i in ids {
        let (j, y) = span.at(i, w);
        columns[j].observe(y, paper[i] - field[i])?;
    }
    let shaft = &columns[trim..n - trim];
    let (_, one) = refine(shaft, params, false, 0., false);
    params[12] = 2.;
    let (_, two) = refine(shaft, params, false, 0., false);
    let (mut trial, _) = refine(shaft, params, true, 0., false);
    trial[12] = trial[12].round();
    if trial[12] <= 2. {
        return None;
    }
    let (trial, loss) = refine(shaft, trial, false, 0., false);
    if !loss.total().is_finite() || (0..n).any(|i| sum(at(i), &trial[4..]) <= 0.) {
        return None;
    }
    let count = shaft.len() as f64;
    let better = |s: &Loss| count * libm::log(s.total() / loss.total()) > libm::log(count);
    if !better(&one) || !better(&two) || (0..2).any(|k| loss.halves[k] >= one.halves[k]) {
        return None;
    }
    let mut trial = trial;
    let mut knot = None;
    if let Some((u, colors)) = pigment_change(&columns, &trial, trim, loss.total()) {
        knot = Some(u);
        for (i, col) in columns.iter_mut().enumerate() {
            col.center = dye_basis(i as f64 / size, knot);
        }
        trial[8..12].copy_from_slice(&colors);
        let shaft = &columns[trim..n - trim];
        let (mut candidate, _) = refine(shaft, trial, true, 0., false);
        candidate[12] = candidate[12].round();
        if candidate[12] <= 2. {
            return None;
        }
        trial = refine(shaft, candidate, false, 0., false).0;
        if (0..n).any(|i| sum(at(i), &trial[4..]) <= 0.) {
            return None;
        }
    }
    // Independent cubic widths spend two extra degrees of freedom.
    // In a narrow mark the material may explain the change of darkness
    // just as well as a bulge or constriction in the contour.
    let shaft = &columns[trim..n - trim];
    let full = Loss::measure(shaft, &trial, false, 0., false).total();
    let mut line = trial;
    let widths: Vec<_> = (0..n).map(|i| sum(at(i), &trial[4..])).collect();
    let [a, b] = fit(&widths, |i| {
        let t = i as f64 / size;
        [1. - t, t]
    });
    line[4] = a;
    line[7] = b;
    linearize_width(&mut line);
    let (mut simple, _) = refine(shaft, line, true, 0., true);
    simple[12] = simple[12].round();
    let (simple, fit) = refine(shaft, simple, false, 0., true);
    let taper = simple[12] > 2.
        && simple[4] > 0.
        && simple[7] > 0.
        && count * libm::log(fit.total() / full) <= 2. * libm::log(count);
    if taper {
        trial = simple
    }
    let ends = std::array::from_fn(|i| {
        let (simple, tilt) = terminal(&columns, &trial, i);
        tilt.unwrap_or(simple)
    });
    let (trial, variation) = pressure(shaft, trial, taper);
    if !variation.is_finite() || (0..n).any(|i| sum(at(i), &trial[4..]) <= 0.) {
        return None;
    }
    Some((trial, ends, knot, variation))
}

type Point = [f64; 2];
type Arc = [Point; 4];
#[derive(Clone, Copy, Debug)]
struct End {
    // Inward distances of the two ends from the terminal sample center.
    cuts: Point,
    round: bool,
}

fn rim(p: &Params, t: f64, side: usize) -> f64 {
    let b = basis(t);
    sum(b, p) + (side as f64 - 0.5) * sum(b, &p[4..])
}
fn tangent(t: f64, p: &[f64]) -> f64 {
    let s = 1. - t;
    (p[1] - p[0]) * s * s + 2. * (p[2] - p[1]) * s * t + (p[3] - p[2]) * t * t
}
fn cap(a: Point, b: Point, round: bool) -> Arc {
    if !round {
        return [a, a, b, b];
    }
    let turn = [(a[1] - b[1]) * 2. / 3., (b[0] - a[0]) * 2. / 3.];
    let handle = |[x, y]: Point| [x + turn[0], y + turn[1]];
    [a, handle(a), handle(b), b]
}

// Integrate clamp(y..z, 0, 1) and its two endpoint derivatives.
// Only the part between the cell edges responds to moving an endpoint.
fn band(y: f64, z: f64) -> [f64; 3] {
    if y.max(z) <= 0. {
        return [0.; 3];
    }
    if y.min(z) >= 1. {
        return [1., 0., 0.];
    }
    let clipped = |a: f64, b: f64| if (0. ..=1.).contains(&a) { 0. } else { (a - a.clamp(0., 1.)) / (a - b) };
    let l = clipped(y, z);
    let r = clipped(z, y);
    let active = 1. - l - r;
    let u = l + active * 0.5;
    let v = r + active * 0.5;
    [u * y.clamp(0., 1.) + v * z.clamp(0., 1.), active * v, active * u]
}

// Two affine sides enclose the ink in this column. For each pixel
// accumulate the two center derivatives, the width derivative and area.
fn linear_section(range: Point, first: f64, x: [f64; 4], widths: &[f64; 4]) -> Option<[[f64; 4]; ROWS]> {
    let mut cells = [[0.; 4]; ROWS];
    for sign in [-1., 1.] {
        let [a, b] = range.map(|t| [1. - t, t, sign * ((1. - t) * widths[0] + t * widths[3]) * 0.5]);
        let [l, r] = [a, b].map(|p| sum(p, &x) - first);
        // Both flanks must remain observable. Otherwise a wide strip
        // can reduce the residual by hiding a side outside the scan.
        if l.min(r) < 0. || l.max(r) > ROWS as f64 {
            return None;
        }
        for (k, c) in cells.iter_mut().enumerate() {
            let [area, dl, dr] = band(l - k as f64, r - k as f64);
            for j in 0..3 {
                c[j] += sign * (dl * a[j] + dr * b[j]);
            }
            c[3] += sign * area;
        }
    }
    Some(cells)
}

fn terminal(cols: &[Column], p: &Params, end: usize) -> (End, Option<End>) {
    const SIZE: usize = 2 * RADIUS + 1;
    let length = (cols.len() - 1) as f64;
    let dir = 1. - 2. * end as f64;
    let time = |x: f64| end as f64 + dir * x / length;
    let at = |i: usize| &cols[if end == 0 { i } else { cols.len() - 1 - i }];
    let samples = (0..=RADIUS).flat_map(|j| at(j).signal).filter(|&x| x > 0.).count().max(2) as f64;
    let layer = |x: f64, side: usize| [x, rim(p, time(x), side)];
    let edge = RADIUS as f64 + 0.5;
    let cost = |e: End| {
        let [l, r] = e.cuts;
        if l.abs() >= edge || r.abs() >= edge {
            return f64::INFINITY;
        }
        let mut area = [[0.; ROWS]; SIZE];
        let first = |j: usize| at(j.saturating_sub(RADIUS)).first;
        let mut line = |[x, y]: Point, [u, v]: Point| {
            if x == u {
                return;
            }
            let start = (x.min(u) + edge).floor().max(0.) as usize;
            let stop = ((x.max(u) + edge).ceil() as usize).min(SIZE);
            for (j, column) in area.iter_mut().enumerate().take(stop).skip(start) {
                let base = j as f64 - edge;
                let lo = x.min(u).max(base);
                let hi = x.max(u).min(base + 1.);
                let value = |at: f64| y + (v - y) * ((at - x) / (u - x)) - first(j);
                let (a, b) = (value(lo), value(hi));
                for (k, cell) in column.iter_mut().enumerate() {
                    *cell += (hi - lo) * (u - x).signum() * band(a - k as f64, b - k as f64)[0];
                }
            }
        };
        // Integrate the two smooth flanks separately. Close the section
        // inside the shaft with a vertical edge, whose dx is zero.
        for (k, x) in e.cuts.into_iter().enumerate() {
            let mut last = layer(x, k);
            for j in 1..=SAMPLES {
                let b = layer(x + (edge - x) * j as f64 / SAMPLES as f64, k);
                if k == 0 {
                    line(b, last)
                } else {
                    line(last, b)
                }
                last = b;
            }
        }
        let arc = cap(layer(l, 0), layer(r, 1), e.round);
        if e.round {
            let mut last = arc[0];
            for j in 1..=SAMPLES {
                let b = basis(j as f64 / SAMPLES as f64);
                let next = std::array::from_fn(|k| sum(b, &arc.map(|q| q[k])));
                line(last, next);
                last = next;
            }
        } else {
            line(arc[0], arc[3])
        }
        let mut sse = 0.;
        for (j, a) in area.iter().enumerate() {
            let col = at(j.saturating_sub(RADIUS));
            let ink = (col.paper - sum(col.center, &p[8..])).max(0.);
            for (&v, signal) in a.iter().zip(col.signal) {
                let target = if j < RADIUS { 0. } else { signal };
                sse += (target - ink * exposure(v, p[12])[0]).powi(2);
            }
        }
        sse
    };
    let rounded = |x: f64| {
        let t = time(x);
        let m = dir * 3. * tangent(t, p) / length;
        let d = m * sum(basis(t), &p[4..]) / (2. * (1. + m * m));
        End { cuts: [x + d, x - d], round: true }
    };
    let optimize = |round: bool, tilt: bool| {
        let mut center = [0.; 2];
        let mut best = if round { rounded(0.) } else { End { cuts: center, round } };
        let mut error = cost(best);
        let mut step = 1.;
        while step * PATH_UNITS >= 1. {
            let [x, y] = center;
            for dx in [-step, 0., step] {
                for dy in [-step, 0., step] {
                    if !tilt && dy != 0. {
                        continue;
                    }
                    let pair = [x + dx, if tilt { y + dy } else { x + dx }];
                    let e = if round { rounded(pair[0]) } else { End { cuts: pair, round } };
                    let sse = cost(e);
                    if sse < error {
                        error = sse;
                        center = pair;
                        best = e;
                    }
                }
            }
            step *= 0.5;
        }
        (best, error)
    };
    // A disk needs one axial position. A straight cut also needs the
    // tilt. Charge its extra degree of freedom on the terminal samples.
    let mut simple = optimize(false, false);
    let arc = optimize(true, false);
    if arc.1 < simple.1 {
        simple = arc;
    }
    let (cut, c) = optimize(false, true);
    let tilt = (samples * libm::log(simple.1 / c) > libm::log(samples)).then_some(cut);
    (simple.0, tilt)
}

// A terminal window includes the empty columns just outside the mark.
// Extend the sampling position of the nearest flank, with zero signal.
fn window(cols: &[Column], row: usize) -> (&Column, &[f64; ROWS]) {
    let c = &cols[row.saturating_sub(RADIUS).min(cols.len() - 1)];
    (c, if (RADIUS..cols.len() + RADIUS).contains(&row) { &c.signal } else { &[0.; ROWS] })
}

// A rounded point may collapse two incident vertices. Reversing
// a turn or erasing the enclosed area invalidates the printed outline.
fn stamp(vertices: [Point; 4], rounded: [bool; 4]) -> Option<Ring> {
    let mut ring = Vec::with_capacity(4);
    let mut has_area = false;
    for i in 0..4 {
        let u = vertices[i];
        let v = vertices[(i + 1) % 4];
        let z = vertices[(i + 2) % 4];
        let turn = (v[0] - u[0]) * (z[1] - v[1]) - (v[1] - u[1]) * (z[0] - v[0]);
        if turn > 0. {
            return None;
        }
        has_area |= turn < 0.;
        if u != v {
            let [_, [a, b], [c, d], [x, y]] = cap(u, v, rounded[i]);
            ring.push([a, b, c, d, x, y].map(|x| x.round() as i64));
        }
    }
    has_area.then_some(ring)
}

// Fit on the path grid, in the coordinates of the measured columns.
// Only the transverse coordinates remain free after measuring the cuts.
fn straight_film(
    cols: &[Column],
    p: &Params,
    fixed: [Option<End>; 2],
    span: Span,
    opacity: u8,
    size: [usize; 2],
    contrast: impl Fn(usize) -> f64,
) -> Option<Ring> {
    let n = cols.len();
    let samples = cols.iter().flat_map(|c| c.signal).filter(|&v| v > 0.).count().max(2) as f64;
    let [a, b] = std::array::from_fn(|i| match fixed[i] {
        Some(tip) => (tip, None),
        None => terminal(cols, p, i),
    });
    let [w, h] = size;
    let score = |ring: &Ring| -> Option<f64> {
        let (cover, clipped) =
            super::contour::row_coverage(std::slice::from_ref(ring), ROWS, n + 2 * RADIUS, |j| window(cols, j).0.first);
        if clipped {
            return None;
        }
        let mut sse = 0.;
        for (j, row) in cover.as_chunks::<ROWS>().0.iter().enumerate() {
            let (col, signals) = window(cols, j);
            for (k, (&v, &signal)) in row.iter().zip(signals).enumerate() {
                let diff = v.abs() * f64::from(opacity) - signal;
                sse += diff * diff;
                let err = (diff.abs() - f64::from(opacity) / PATH_UNITS) / 255.;
                if err <= 0. {
                    continue;
                }
                let Some(u) = (span.offset + j).checked_sub(RADIUS) else { continue };
                let v = (col.first + k as f64) as isize as usize;
                let (x, y) = if span.vertical { (v, u) } else { (u, v) };
                if x < w && y < h && err * contrast(y * w + x) > super::illumination::BEND {
                    return None;
                }
            }
        }
        Some(sse)
    };
    let point = |u: f64, side: usize| {
        let v = rim(p, u / (n - 1) as f64, side);
        [v * PATH_UNITS, ((RADIUS as f64 + 0.5 + u) * PATH_UNITS).round()]
    };
    let mut best = None;
    let mut cost = f64::INFINITY;
    for (i, l) in std::iter::once(a.0).chain(a.1).enumerate() {
        for (j, r) in std::iter::once(b.0).chain(b.1).enumerate() {
            let d = (n - 1) as f64;
            let points = [point(l.cuts[0], 0), point(d - r.cuts[0], 0), point(d - r.cuts[1], 1), point(l.cuts[1], 1)];
            let rounded = [false, r.round, false, l.round];
            // The incident edges of a point share a vertex. There is also
            // only one grid choice for a coordinate that is already integral.
            let mut fixed_bits = (u8::from(fixed[0].is_some()) << 3) | (u8::from(fixed[1].is_some()) << 2);
            for (i, p) in points.iter().enumerate() {
                if p[0].fract() == 0. {
                    fixed_bits |= 1 << i;
                }
            }
            for bits in (0u8..16).filter(|b| b & fixed_bits == 0) {
                let mut vertices = points;
                for (i, v) in vertices.iter_mut().enumerate() {
                    v[0] = if bits & (1 << i) == 0 { v[0].floor() } else { v[0].ceil() };
                }
                if fixed[0].is_some() {
                    vertices[3] = vertices[0];
                }
                if fixed[1].is_some() {
                    vertices[2] = vertices[1];
                }
                let Some(ring) = stamp(vertices, rounded) else { continue };
                let Some(residual) = score(&ring) else { continue };
                let criterion = samples * libm::log(residual) + (i + j) as f64 * libm::log(samples);
                if criterion < cost {
                    best = Some(ring);
                    cost = criterion;
                }
            }
        }
    }
    let mut ring = best?;
    for q in &mut ring {
        for [u, v] in q.as_chunks_mut::<2>().0 {
            *v += (span.offset as i64 - RADIUS as i64) * PATH_UNITS as i64;
            if !span.vertical {
                std::mem::swap(u, v)
            }
        }
    }
    Some(ring)
}

fn stroke(span: Span, p: &Params, ends: [End; 2], offset: [usize; 2]) -> Ring {
    let x0 = span.offset as f64 + 0.5;
    let length = (span.count - 1) as f64;
    let flank = |side: usize| {
        let l = ends[0].cuts[side] / length;
        let r = 1. - ends[1].cuts[side] / length;
        let delta = |t: f64| tangent(t, p) + (side as f64 - 0.5) * tangent(t, &p[4..]);
        let (a, b) = (rim(p, l, side), rim(p, r, side));
        let ys = [a, a + delta(l) * (r - l), b - delta(r) * (r - l), b];
        std::array::from_fn::<_, 4, _>(|i| [x0 + length * (l + (r - l) * (i as f64 / 3.)), ys[i]])
    };
    let a = flank(0);
    let b = flank(1);
    let encode = |arc: Arc| {
        std::array::from_fn(|i| {
            let axis = i % 2;
            let x = arc[1 + i / 2][axis ^ usize::from(span.vertical)];
            ((x + offset[axis] as f64) * PATH_UNITS).round() as i64
        })
    };
    // Orient both ends so the control points of the semicircle extend
    // away from the ink. The upper flank runs from left to right.
    let backward = |[a, b, c, d]: Arc| [d, c, b, a];
    vec![
        encode(a),
        encode(backward(cap(b[3], a[3], ends[1].round))),
        encode(backward(b)),
        encode(backward(cap(a[0], b[0], ends[0].round))),
    ]
}

fn ridges(field: &[f64], w: usize) -> (Vec<f64>, Vec<Vec<usize>>) {
    let n = field.len();
    let mut support = field.to_vec();
    let mut pass = vec![0.; n];
    // A square rank filter is a horizontal pass and a vertical pass.
    // The vertical pass operates on entire rows in memory order.
    fn sweep(src: &[f64], dst: &mut [f64], stride: usize, op: impl Fn(f64, f64) -> f64) {
        dst.copy_from_slice(src);
        for d in 1..=RADIUS {
            let offset = d * stride;
            for k in offset..src.len() {
                dst[k - offset] = op(dst[k - offset], src[k]);
                dst[k] = op(dst[k], src[k - offset]);
            }
        }
    }
    for dilate in [true, false] {
        let op = |x: f64, y: f64| if dilate { x.max(y) } else { x.min(y) };
        for (src, dst) in support.chunks_exact(w).zip(pass.chunks_exact_mut(w)) {
            sweep(src, dst, 1, op);
        }
        sweep(&pass, &mut support, w, op);
    }

    let mut marked: Vec<_> = (0..n).map(|i| field[i].is_finite() && support[i] - field[i] > STEP).collect();
    let mut output = Vec::new();
    for i in 0..n {
        if !marked[i] {
            continue;
        }
        let points = take_component(&mut marked, i, |j| adjacent(j, w, n));
        let span = Span::new(&points, w);
        if span.count > 8 && points.len() <= (2 * RADIUS + 1) * span.count {
            output.push(points)
        }
    }
    (support, output)
}

fn unit(v: Color) -> Color {
    let size = sum(v, &v).sqrt();
    v.map(|c| c / size)
}
fn pigment(c: &[Color], ids: &[usize], paper: Color) -> Option<Color> {
    let mut m = [[0.; 3]; 3];
    let mut v = [0.; 3];
    for &i in ids {
        let d = sub(c[i], paper);
        for j in 0..3 {
            v[j] += d[j];
            for k in 0..3 {
                m[j][k] += d[j] * d[k]
            }
        }
    }
    let mut dir = unit(v);
    for _ in 0..crate::curve_coverage::FIT_PASSES {
        dir = unit(m.map(|u| sum(u, &dir)));
    }
    let mut extent = f64::INFINITY;
    for i in 0..3 {
        if dir[i] > 0. {
            extent = extent.min((255. - paper[i]) / dir[i])
        }
        if dir[i] < 0. {
            extent = extent.min(-paper[i] / dir[i])
        }
    }
    if !(1.0..f64::INFINITY).contains(&extent) {
        return None;
    }
    Some(dir.map(|x| x * extent))
}
fn local(colors: &[Color], w: usize, ids: &[usize], occupied: &mut [bool], out: &mut OwnedImage, cancel: &AtomicBool) -> Option<Shade> {
    let n = colors.len();
    let mut lo = [w, n / w];
    let mut hi = [0; 2];
    let span = Span::new(ids, w);
    for &i in ids {
        if occupied[i] {
            return None;
        }
        for (k, v) in [i % w, i / w].into_iter().enumerate() {
            lo[k] = lo[k].min(v);
            hi[k] = hi[k].max(v);
        }
    }
    // A closing reads two radii beyond its value. Leave another complete
    // stencil to check that the projected pigment does not stop at the crop.
    let offset = lo.map(|x| x.saturating_sub(4 * RADIUS));
    let end = [(hi[0] + 4 * RADIUS + 1).min(w), (hi[1] + 4 * RADIUS + 1).min(n / w)];
    let width = end[0] - offset[0];
    let count = width * (end[1] - offset[1]);
    let global = |j: usize| (j / width + offset[1]) * w + offset[0] + j % width;
    // A ridge needs visible substrate on both sides. A silhouette
    // against the image border has no opposing observation.
    let minor = usize::from(!span.vertical);
    if lo[minor] == 0 || hi[minor] + 1 == [w, n / w][minor] {
        return None;
    }
    let mut contact = vec![false; count];
    for &i in ids {
        contact[(i / w - offset[1]) * width + i % w - offset[0]] = true;
    }
    let mut outside = std::collections::BTreeMap::new();
    for i in 0..count {
        if !contact[i] && neighbors(i, width, count).iter().any(|&j| contact[j]) {
            *outside.entry(colors[global(i)].map(|v| v as u8)).or_insert(0usize) += 1;
        }
    }
    let (substrate, hits) = outside.into_iter().max_by_key(|&(_, v)| v)?;
    if 2 * hits <= span.count {
        return None;
    }
    let paper = substrate.map(f64::from);
    let dye = pigment(colors, ids, paper)?;
    let color_at = |u: f64| std::array::from_fn(|k| paper[k] + dye[k] * (1. - u / 255.));
    let mut projection = vec![f64::NEG_INFINITY; count];
    let mut agree = 0;
    for i in 0..count {
        let d = sub(colors[global(i)], paper);
        let t = sum(d, &dye) / sum(dye, &dye);
        let residual = sub(d, dye.map(|u| u * t));
        let error = sum(residual, &residual);
        if error <= STEP * STEP || contact[i] {
            projection[i] = 255. * (1. - t.clamp(0., 1.))
        }
        if contact[i] && error <= STEP * STEP / 12. {
            agree += 1;
        }
    }
    if 2 * agree < ids.len() {
        return None;
    }
    let (level, pieces) = ridges(&projection, width);
    for points in pieces {
        if 2 * points.iter().filter(|&&i| contact[i]).count() <= ids.len() {
            continue;
        }
        let mut crosses = false;
        for &i in &points {
            let [x, y] = [i % width, i / width];
            crosses |= occupied[global(i)]
                || offset[0] > 0 && x < 2 * RADIUS
                || end[0] < w && x + 2 * RADIUS >= width
                || offset[1] > 0 && y < 2 * RADIUS
                || end[1] < n / w && y + 2 * RADIUS >= count / width;
        }
        if crosses {
            continue;
        }
        let axis = Span::new(&points, width);
        let Some((params, ends, knot, variation)) = profile(axis, &points, width, &level, &projection, cancel) else {
            continue;
        };
        let station = |u: f64| {
            let x = (axis.offset + offset[usize::from(axis.vertical)]) as f64 + 0.5 + (axis.count - 1) as f64 * u;
            if axis.vertical { [0., x] } else { [x, 0.] }
        };
        let count = params[12] as usize;
        let rings = (1..=count)
            .map(|k| {
                let mut q = params;
                for x in &mut q[4..8] {
                    *x *= width_scale(k, params[12], variation);
                }
                stroke(axis, &q, ends, offset)
            })
            .collect();
        let stops = (0..4)
            .map(|j| {
                let (t, v) = if let Some(u) = knot {
                    ([0., u, u, 1.][j], params[8 + j])
                } else {
                    let t = j as f64 / 3.;
                    (t, sum(basis(t), &params[8..]))
                };
                (t, bgra(color_at(v), 1.))
            })
            .collect();
        let axis = Axis::Linear([station(0.), station(1.)]);
        let paint = ShadePaint::Overprint(Gradient { axis, stops });
        for &i in &points {
            let j = global(i);
            occupied[j] = true;
            out.bgra[4 * j..4 * j + 4].copy_from_slice(&bgra(color_at(level[i]), 1.));
        }
        return Some(Shade { rings, paint });
    }
    None
}

// A section measures width times opacity. Keep it constant if the
// projection bounds allow a common value across all sections.
fn relative_widths(sections: &[f64], size: f64, weakest: f64) -> Option<[f64; 4]> {
    let uncertainty = ROWS as f64 * super::illumination::BEND / weakest;
    let (lo, hi) = sections.iter().fold((f64::INFINITY, 0_f64), |(lo, hi), &v| (lo.min(v), hi.max(v)));
    if lo + uncertainty >= hi - uncertainty {
        return Some([1.; 4]);
    }
    let [mean, rise] = fit(sections, |i| [1., 2. * (i + RADIUS) as f64 / size - 1.]);
    // Dividing by the mean cancels opacity. Width must stay positive
    // through the shaft, from the first cell edge to the last.
    let slope = rise / mean;
    let half_span = 1. - 2. * (RADIUS as f64 - 0.5) / size;
    if slope.abs() * half_span >= 1. {
        return None;
    }
    Some([1. - slope, 1. - slope / 3., 1. + slope / 3., 1. + slope])
}

// Support in just one corner is enough to complete a taper, but not
// enough to merge two strokes with independently measured ends.
pub(super) fn separate<T>(
    mask: &mut [bool],
    w: usize,
    bounds: impl Fn(usize) -> [f64; 2],
    required: impl Fn(&[usize]) -> bool,
    measure: impl Fn(&[usize]) -> Option<T>,
) -> Option<Vec<(Vec<usize>, T)>> {
    let n = mask.len();
    let mut measured = Vec::new();
    for seed in 0..n {
        if !mask[seed] {
            continue;
        }
        let cloud = take_component(mask, seed, |i| adjacent(i, w, n));
        let [x, y] = Span::axes(&cloud, w);
        let cols = x.sections(&cloud, w, n, &bounds);
        let rows = y.sections(&cloud, w, n, &bounds);
        // Only cut across the long axis. A single cut can reduce the
        // signal on the other axis too, splitting one end down the middle.
        let vertical = y.count > x.count;
        let across = |i: usize, j: usize| {
            if i % w == j % w { !vertical || rows(i) || rows(j) } else { vertical || cols(i) || cols(j) }
        };
        // A dip can come from the raster sample pattern. It can only
        // separate adjacent ends if the pieces fit independently.
        let touching =
            |i: usize, j: usize| i % w == j % w || i / w == j / w || (cols(i) && cols(j) && rows(i) && rows(j));
        for &i in &cloud {
            mask[i] = true;
        }
        for &i in &cloud {
            if !mask[i] {
                continue;
            }
            let band = take_component(mask, i, |k| adjacent(k, w, n).filter(move |&j| touching(k, j)));
            let first = measured.len();
            for &j in &band {
                mask[j] = true;
            }
            let mut unresolved = false;
            for &j in &band {
                if !mask[j] {
                    continue;
                }
                let cells = take_component(mask, j, |k| neighbors(k, w, n).into_iter().filter(move |&u| across(k, u)));
                if let Some(record) = measure(&cells) {
                    measured.push((cells, record));
                } else if required(&cells) {
                    if cells.len() == band.len() {
                        return None;
                    }
                    unresolved = true;
                }
            }
            if unresolved {
                measured.truncate(first);
                let record = measure(&band)?;
                measured.push((band, record));
            }
        }
    }
    measured.sort_by_key(|(ids, _)| (std::cmp::Reverse(ids.len()), *ids.iter().min().unwrap()));
    Some(measured)
}

// On a graded paper, the projection onto two measured paints gives
// area times opacity. Only use the strip if both can be measured.
pub(super) fn film(
    core: &[usize],
    w: usize,
    h: usize,
    paper: impl Fn(usize) -> bool,
    weight: impl Fn(usize) -> f64,
    contrast: impl Fn(usize) -> f64,
) -> Option<(Ring, u8)> {
    let span = Span::new(core, w);
    let n = span.count;
    // Two terminal windows, then four parameters and an independent column.
    if n <= 2 * RADIUS + 4 {
        return None;
    }
    let cells = span.footprint(core, w, w * h, &paper);
    // Center at a sample before taking moments. Roundoff in an
    // absolute page coordinate can otherwise move an aligned side into
    // a neighboring cell and make a rank-deficient width look measured.
    let origin = core.iter().map(|&i| span.at(i, w).1).min()? as f64 + 0.5;
    let observations: Vec<_> = cells.into_iter().map(|i| (i, weight(i))).collect();
    let mut mass = vec![0.; n];
    let mut center = vec![0.; n];
    for &(i, t) in &observations {
        let (j, y) = span.at(i, w);
        mass[j] += t;
        center[j] += (y as f64 + 0.5 - origin) * t;
    }
    let size = (n - 1) as f64;
    let mut cols = Vec::with_capacity(n);
    for j in 0..n {
        center[j] /= mass[j];
        cols.push(Column::new(j, size, origin + center[j], 255.));
    }
    // Projected area is measured in units of full paint contrast.
    // The strongest channel bounds projection noise from above. Use
    // the weakest contrast along the band for the variance bound.
    let mut weakest = 255_f64;
    for &(i, t) in &observations {
        let (j, y) = span.at(i, w);
        // A plain sample beyond the stencil already agrees with zero
        // coverage. Every pixel of the mark itself must be observable.
        if cols[j].observe(y, 255. * t).is_none() {
            if !paper(i) {
                return None;
            }
            continue;
        }
        weakest = weakest.min(contrast(i));
    }
    let variance = (255. / weakest).powi(2) / 12.;
    let [l, r] = fit(&center, |j| {
        let t = j as f64 / size;
        [1. - t, t]
    });
    let shaft = &cols[RADIUS..n - RADIUS];
    let sections = &mass[RADIUS..n - RADIUS];
    let widths = relative_widths(sections, size, weakest)?;
    let measure = |x: [f64; 4]| {
        let mut m = [[0.; 4]; 4];
        let mut rhs = [0.; 4];
        let mut score = 0.;
        for (i, c) in shaft.iter().enumerate() {
            let u = (i + RADIUS) as f64;
            let cells = linear_section([(u - 0.5) / size, (u + 0.5) / size], c.first - origin, x, &widths)?;
            for ([a, b, d, area], signal) in cells.into_iter().zip(c.signal) {
                let v = signal - area * x[3];
                let row = [a * x[3], b * x[3], d * x[3], area];
                for j in 0..4 {
                    rhs[j] += row[j] * v;
                    for l in 0..4 {
                        m[j][l] += row[j] * row[l]
                    }
                }
                score += v * v;
            }
        }
        Some((score, m, rhs))
    };
    let a = nearest(sections);
    let mut x = [l, r, a.max(1.), 255. * a.min(1.)];
    let (mut loss, mut m, mut g) = measure(x)?;
    loop {
        solve_normal_equations(&mut m, &mut g);
        if g.iter().any(|u| !u.is_finite()) {
            return None;
        }
        let mut step = 1.;
        let previous = loss;
        loop {
            let mut probe = std::array::from_fn(|j| x[j] + step * g[j]);
            probe[3] = probe[3].min(255.);
            if step <= f64::EPSILON || x == probe {
                break;
            }
            if probe[2] > 0.
                && probe[3] > 0.
                && let Some(test) = measure(probe)
                && test.0 < loss
            {
                (loss, m, g) = test;
                x = probe;
                break;
            }
            step *= 0.5;
        }
        if previous - loss < 1. / 12. {
            break;
        }
    }
    // Invert the width and opacity columns separately. Reject a singular
    // fit or one whose uncertainty includes a zero width or zero opacity.
    let (_, normal, _) = measure(x)?;
    for j in [2, 3] {
        let mut m = normal;
        let mut unit = [0.; 4];
        unit[j] = 1.;
        solve_normal_equations(&mut m, &mut unit);
        if !unit[j].is_finite() || unit[j] <= 0. || unit[j] * variance >= x[j] * x[j] {
            return None;
        }
    }
    let [l, r, width, ink] = x;
    let (l, r) = (l + origin, r + origin);
    let mut p = [0.; 13];
    p[..4].copy_from_slice(&[l, (2. * l + r) / 3., (l + 2. * r) / 3., r]);
    p[4..8].copy_from_slice(&widths.map(|r| r * width));
    p[8..12].fill(255. - ink);
    p[12] = 1.;
    let fixed = std::array::from_fn(|i| {
        let [start, other] = if i == 0 { [widths[0], widths[3]] } else { [widths[3], widths[0]] };
        if start < other {
            // If the sides meet inside the terminal stencil, there is
            // only one vertex. Verify its position on the output grid.
            let cut = size * start / (start - other);
            if cut.abs() < RADIUS as f64 + 0.5 {
                return Some(End { cuts: [cut; 2], round: false });
            }
        }
        None
    });
    let opacity = x[3].round() as u8;
    let ring = straight_film(&cols, &p, fixed, span, opacity, [w, h], contrast)?;
    Some((ring, opacity))
}

/// Once cancelled, the marks found so far are incomplete. The caller
/// must check the flag before using them.
pub(super) fn lift(im: &mut OwnedImage, cancel: &AtomicBool) -> Vec<Shade> {
    let colors: Vec<Color> = im.bgra.as_chunks::<4>().0.iter().map(|p| color(p)).collect();
    let mut occupied = vec![false; colors.len()];
    let mut found = Vec::new();
    for sign in [1., -1.] {
        let field: Vec<_> =
            colors.iter().map(|c| c.iter().map(|v| v * sign).fold(f64::NEG_INFINITY, f64::max)).collect();
        let (_, groups) = ridges(&field, im.width);
        for ids in groups {
            if cancel.load(Ordering::Relaxed) {
                return found;
            }
            if let Some(mark) = local(&colors, im.width, &ids, &mut occupied, im, cancel) {
                found.push(mark)
            }
        }
    }
    found
}
#[cfg(test)]
mod tests {
    use super::*;
    fn draw(n: usize, corner: bool, vertical: bool) -> OwnedImage {
        print(n, corner, vertical, None)
    }
    fn print(n: usize, corner: bool, vertical: bool, spread: Option<f64>) -> OwnedImage {
        let w = 88;
        let mut bgra = Vec::new();
        for row in 0..w {
            for col in 0..w {
                let (x, y) = if vertical { (row, col) } else { (col, row) };
                let mut paint = 0.;
                for k in 1..=n {
                    let mut area = 0.;
                    if (12..76).contains(&x) {
                        for i in 0..32 {
                            let t = (x as f64 + (i as f64 + 0.5) / 32. - 12.) / 64.;
                            let c =
                                if corner { 36.45 + 17. * (t - 0.5).abs() } else { 36.45 + 28. * (t - 0.5).powi(2) };
                            let y = y as f64;
                            let r = (0.28 + t * 0.26)
                                * (1. + spread.unwrap_or(0.) * ((n + 1) as f64 - 2. * k as f64) / n as f64);
                            area += ((c + r).min(y + 1.) - (c - r).max(y)).max(0.) / 32.;
                        }
                    }
                    let ink = if spread.is_some() { k as f64 / n as f64 } else { 1. };
                    paint += area * (ink - paint);
                }
                for (a, b) in [(220., 27.), (201., 11.), (194., 33.)] {
                    bgra.push((a + (b - a) * paint).round() as u8)
                }
                bgra.push(255);
            }
        }
        OwnedImage { width: w, height: w, bgra }
    }
    #[test]
    fn translating_a_mixed_row_cannot_reveal_its_width_and_opacity() {
        let w = 64;
        for vertical in [false, true] {
            for y in 0..w {
                let (u, v) = if vertical { (w, 1) } else { (1, w) };
                let cells: Vec<_> = (6..38).map(|x| y * v + x * u).collect();
                let pigment = |i: usize| 172. - ((i / u) % w) as f64;
                let signal = |i: usize| if i / v % w == y { (pigment(i) / 4.).floor() / pigment(i) } else { 0. };
                assert!(
                    film(&cells, w, w, |i| signal(i) == 0., signal, pigment).is_none(),
                    "line {y}, vertical {vertical}"
                );
            }
        }
    }
    #[test]
    fn sloping_ink_preserves_both_triangular_slivers() {
        // A unit strip moves across two grid lines at 1/3 of the column.
        // Each derivative integrates a linear basis on the covered interval.
        let cells = linear_section([0., 1.], 0., [2.25, 3., 1., 255.], &[1.; 4]).unwrap();
        let lower = [-5. / 18., -1. / 18., 1. / 6., 1. / 24.];
        let upper = [2. / 9., 4. / 9., 1. / 3., 1. / 6.];
        for (row, want) in [(1, lower), (3, upper)] {
            for (a, b) in cells[row].into_iter().zip(want) {
                assert!((a - b).abs() <= ROWS as f64 * f64::EPSILON, "got {a}, expected {b}");
            }
        }
        let total: f64 = cells.iter().map(|row| row[3]).sum();
        assert!((total - 1.).abs() <= ROWS as f64 * f64::EPSILON);
    }
    #[test]
    fn curved_ink_cannot_be_a_line_with_one_unobserved_side() {
        let w = 64;
        let mut observed = vec![0.; w * w];
        let mut ids = Vec::new();
        // A widening parabola winds up horizontal. A straight strip can
        // fit one edge and send the other arbitrarily far off the paper.
        for x in 0..32 {
            let t = (x as f64 + 0.5) / 32.;
            let center = 20. + 24. * t * (2. - t);
            let half = 0.25 + 1.5 * t;
            for y in 0..w {
                let area = (center + half).min(y as f64 + 1.) - (center - half).max(y as f64);
                let ink = (128. * area).round();
                if ink > super::super::illumination::BEND {
                    let i = y * w + x;
                    ids.push(i);
                    observed[i] = ink / 255.;
                }
            }
        }
        assert!(film(&ids, w, w, |i| observed[i] == 0., |i| observed[i], |_| 255.).is_none());
    }

    #[test]
    fn section_width_separates_a_taper_from_a_narrow_cut() {
        let w = 64;
        for radius in [0., 0.25] {
            let mut observed = vec![0.; w * w];
            let mut ids = Vec::new();
            for y in 0..w {
                for x in 8..56 {
                    // Integrate the two sloping edges through each cell.
                    let edge = |side: f64| {
                        let at = |j: usize| {
                            let t = (j as f64 - 8.) / 48.;
                            8.5 + 4. * t + side * (1.25 * (1. - t) + radius * t) - y as f64
                        };
                        band(at(x), at(x + 1))[0]
                    };
                    let i = y * w + x;
                    let level = (204. * (edge(1.) - edge(-1.))).round();
                    if level > super::super::illumination::BEND {
                        ids.push(i);
                        observed[i] = level / 255.;
                    }
                }
            }
            let (ring, opacity) =
                film(&ids, w, w, |i| observed[i] == 0., |i| observed[i], |_| 255.).expect("measured narrow print");
            assert!(opacity.abs_diff(204) <= 1);
            // The point and both corners of the square cut are actual
            // vertices, including when the last column has no full pixel.
            for side in [-1., 1.] {
                let x = 56. * PATH_UNITS;
                let y = (12.5 + side * radius) * PATH_UNITS;
                assert!(
                    ring.iter().any(|q| (q[4] as f64 - x).abs() <= 1. && (q[5] as f64 - y).abs() <= 1.),
                    "{ring:?}"
                );
            }
        }
    }

    #[test]
    fn linearly_widening_ink_does_not_need_extra_turns() {
        let mut im = print(8, false, false, Some(0.));
        let marks = lift(&mut im, &AtomicBool::new(false));
        let ring = &marks.last().unwrap().rings[0];
        let thickness =
            [ring[2][5] - ring[3][5], ring[2][3] - ring[0][1], ring[2][1] - ring[0][3], ring[1][5] - ring[0][5]];
        for k in 1..3 {
            let linear = thickness[0] + (thickness[3] - thickness[0]) * k as i64 / 3;
            assert!(thickness[k].abs_diff(linear) <= 2, "two rounded flanks {thickness:?}");
        }
    }

    #[test]
    fn averaged_ink_keeps_the_same_axis_but_separates_the_printed_outlines() {
        let mut im = print(8, false, false, Some(0.5));
        let fills = lift(&mut im, &AtomicBool::new(false));
        let layers = &fills[0].rings;
        let (first, last) = (layers.first().unwrap(), layers.last().unwrap());
        assert_ne!(first, last);
        let span = |s: &Ring| s[0][3] - s[2][1];
        assert!(span(first) < span(last));
        assert!(matches!(fills[0].paint, ShadePaint::Overprint(_)));
    }

    #[test]
    fn dye_boundary_does_not_get_smoothed_into_the_width() {
        let mut im = draw(6, false, false);
        for (i, p) in im.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            if i % im.width >= 41 {
                continue;
            }
            for (v, w) in p.iter_mut().zip([220., 201., 194.]) {
                *v = (w + 0.6 * (*v as f64 - w)).round() as u8;
            }
        }
        let fills = lift(&mut im, &AtomicBool::new(false));
        let ShadePaint::Overprint(Gradient { axis: Axis::Linear(axis), stops }) = &fills.last().unwrap().paint else {
            panic!("missing the color step");
        };
        let pair = stops.windows(2).find(|s| s[0].0 == s[1].0).expect("no measured change of pigment");
        let u = pair[0].0;
        assert!(((1. - u) * axis[0][0] + u * axis[1][0] - 41.).abs() <= 0.5);
        assert!(pair[0].1[1] > pair[1].1[1] + 40);
    }

    #[test]
    fn cut_ends_stay_on_the_measured_terminal_gridlines() {
        for vertical in [true, false] {
            let mut im = draw(6, false, vertical);
            let fills = lift(&mut im, &AtomicBool::new(false));
            let ring = &fills.last().unwrap().rings[0];
            let axis = usize::from(vertical);
            for span in ring {
                let x = span[4 + axis] as f64 / PATH_UNITS;
                let err = (x - 12.).abs().min((x - 76.).abs());
                assert!(err < 0.25, "endpoint {x} falls outside its pixel quadrant");
            }
        }
    }

    #[test]
    fn a_cancelled_lift_stops_before_the_first_mark() {
        let mut im = draw(6, false, false);
        let original = im.bgra.clone();
        assert!(lift(&mut im, &AtomicBool::new(true)).is_empty());
        assert_eq!(im.bgra, original);
        assert!(!lift(&mut im, &AtomicBool::new(false)).is_empty());
    }

    #[test]
    fn print_law_matches_sequential_application() {
        for count in [1, 2, 7, 23] {
            for i in 0..=16 {
                let area = i as f64 / 16.;
                let n = count as f64;
                let [expected, dc, dn] = exposure(area, n);
                let mut deposited = 0.;
                for layer in 1..=count {
                    deposited += area * (layer as f64 / n - deposited);
                }
                assert!((deposited - expected).abs() < 1e-12);
                if area > 0. && area < 1. {
                    let step = 1e-6;
                    let approx = |a, b| (a - b) / (2. * step);
                    assert!((dc - approx(exposure(area + step, n)[0], exposure(area - step, n)[0])).abs() < 1e-7);
                    assert!((dn - approx(exposure(area, n + step)[0], exposure(area, n - step)[0])).abs() < 1e-7);
                }
            }
        }
    }

    #[test]
    fn shaft_keeps_the_direction_of_the_printed_ramp() {
        let mut im = draw(8, false, false);
        for (i, p) in im.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let strength = 0.5 + (i % im.width) as f64 / (2. * im.width as f64);
            for (v, w) in p.iter_mut().zip([220., 201., 194.]) {
                *v = (w + strength * (*v as f64 - w)).round() as u8;
            }
        }
        let marks = lift(&mut im, &AtomicBool::new(false));
        let ShadePaint::Overprint(Gradient { axis: Axis::Linear(axis), stops }) = &marks.last().unwrap().paint else {
            panic!("lost the fitted ink gradient");
        };
        assert!(axis[0][0] < axis[1][0]);
        assert!(stops[0].1[0] > stops.last().unwrap().1[0]);
    }
    #[test]
    fn thin_arc_is_supported_in_both_directions() {
        for vertical in [false, true] {
            let mut im = draw(6, false, vertical);
            let fills = lift(&mut im, &AtomicBool::new(false));
            assert!(!fills.is_empty());
            assert!(fills.iter().all(|s| s.rings[0].len() <= 6));
            let ink = im.bgra.as_chunks::<4>().0.iter().filter(|p| p[0] < 200).count();
            assert!(ink < 4, "{} unrecovered", ink);
        }
    }
    #[test]
    fn neither_a_sharp_turn_nor_a_single_pass_is_a_repeated_arc() {
        for (n, v) in [(1, false), (1, true), (6, true)] {
            let mut im = draw(n, v, false);
            let original = im.clone();
            assert!(lift(&mut im, &AtomicBool::new(false)).is_empty());
            assert_eq!(im, original);
        }
    }
    #[test]
    fn a_sliver_at_the_paper_boundary_has_no_opposing_support() {
        let mut im = draw(6, false, false);
        for x in 0..im.width {
            let i = (36 * im.width + x) * 4;
            for k in 0..4 {
                im.bgra[4 * x + k] = im.bgra[i + k];
            }
        }
        im.bgra[im.width * 4..].fill(255);
        let same = im.clone();
        assert!(lift(&mut im, &AtomicBool::new(false)).is_empty());
        assert_eq!(im, same);
    }
    #[test]
    fn ridge_envelope_matches_the_square_footprint_at_the_border() {
        for w in 1..=9 {
            for h in 1..=9 {
                let field: Vec<_> = (0..w * h)
                    .map(|i| if i % 7 == 0 { f64::NEG_INFINITY } else { ((i * 37 + i / 3) % 251) as f64 })
                    .collect();
                let mut reference = field.clone();
                for op in [f64::max as fn(f64, f64) -> f64, f64::min] {
                    for _ in 0..RADIUS {
                        reference = (0..field.len())
                            .map(|i| adjacent(i, w, field.len()).map(|j| reference[j]).fold(reference[i], op))
                            .collect();
                    }
                }
                assert_eq!(ridges(&field, w).0, reference);
            }
        }
    }
}
