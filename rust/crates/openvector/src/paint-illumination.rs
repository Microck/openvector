//! Broad illumination belongs to the material it lights. Infer gradients
//! on unmixed samples before measuring any of the enclosing contours.
use super::{
    light::{Cone, Sample, dips, fit_surface, possible},
    tones::neighbors,
};
use crate::{fitting::solve_normal_equations, region_gradient::spatial_fold};
use std::sync::atomic::{AtomicBool, Ordering};

#[path = "paint-glaze.rs"]
pub(super) mod glaze;
type Point = [f64; 2];
pub(super) fn position(i: usize, w: usize) -> Point {
    [(i % w) as f64 + 0.5, (i / w) as f64 + 0.5]
}

#[derive(Clone, Copy, Debug)]
struct Glow([f64; 3]);

pub(super) fn take_component<I: IntoIterator<Item = usize>>(
    pending: &mut [bool],
    seed: usize,
    near: impl Fn(usize) -> I,
) -> Vec<usize> {
    pending[seed] = false;
    let mut group = vec![seed];
    let mut k = 0;
    while k < group.len() {
        for j in near(group[k]) {
            if pending[j] {
                pending[j] = false;
                group.push(j);
            }
        }
        k += 1;
    }
    group
}

pub(super) fn components(mask: &[bool], w: usize) -> Vec<Vec<usize>> {
    let mut groups = Vec::new();
    let mut pending = mask.to_vec();
    for i in 0..mask.len() {
        if pending[i] {
            groups.push(take_component(&mut pending, i, |j| neighbors(j, w, mask.len())));
        }
    }
    groups.sort_by_key(|g| std::cmp::Reverse(g.len()));
    groups
}

// Six parameters describe a general ellipse with a radial intensity falloff.
// Its algebraic initialization solves for seven coefficients including the
// constant. Require independent spatial evidence for the entire fit.
pub(super) const COEFFICIENTS: usize = 7;
// Two units of second difference from rounding plus one byte of dither.
pub(super) const BEND: f64 = 3.;
fn cores(f: &[f64], w: usize, area: &[usize]) -> Vec<Vec<usize>> {
    let n = f.len();
    let mut smooth = vec![false; n];
    for &i in area {
        let near = neighbors(i, w, n);
        let [a, b, c, d] = std::array::from_fn(|k| neighbors(near[k], w, n)[k]);
        // Keep only exposed samples. The second difference eliminates a
        // linear ramp. Measure across the mixed rim using the next cell on
        // each side. Rounding contributes two units and dither one more.
        let exposed = |j| 0. < f[j] && f[j] < 255.;
        smooth[i] = near.into_iter().all(exposed)
            && (f[a] + f[b] - 2. * f[i]).abs().max((f[c] + f[d] - 2. * f[i]).abs()) <= BEND;
    }
    let mut interior = vec![false; n];
    for &i in area {
        let around = neighbors(i, w, n);
        if smooth[i] && around.iter().all(|&j| smooth[j]) {
            interior[i] = true;
            for j in around {
                interior[j] = true;
            }
        }
    }
    components(&interior, w).into_iter().filter(|v| v.len() >= 2 * COEFFICIENTS).collect()
}

impl Glow {
    fn at(self, [x, y]: Point) -> f64 {
        let [a, b, c] = self.0;
        (a * x + b * y + c).clamp(0., 1.)
    }
    fn fit(samples: impl Iterator<Item = (Point, f64, f64)>) -> Option<Self> {
        let mut mat = [[0.; 3]; 3];
        let mut rhs = [0.; 3];
        for ([x, y], amp, delta) in samples {
            let row = [x * amp, y * amp, amp];
            for j in 0..3 {
                rhs[j] += row[j] * delta;
                for k in 0..3 {
                    mat[j][k] += row[j] * row[k]
                }
            }
        }
        solve_normal_equations(&mut mat, &mut rhs);
        (rhs.into_iter().all(f64::is_finite) && (rhs[0] != 0. || rhs[1] != 0.)).then_some(Self(rhs))
    }
}
#[derive(Clone, Copy, Debug)]
enum Overlay {
    Light(Glow),
    Shadow(f64),
}
impl Overlay {
    fn fit(samples: impl Iterator<Item = (Point, f64, f64)> + Clone) -> Option<Self> {
        let mut absorbed = 0.;
        let mut flux = 0.;
        for (_, base, delta) in samples.clone() {
            absorbed -= base * delta;
            flux += base * base;
        }
        if absorbed > 0. {
            return (absorbed < flux).then_some(Self::Shadow(absorbed / flux));
        }
        Glow::fit(samples.map(|(p, base, delta)| (p, 255. - base, delta))).map(Self::Light)
    }
    fn gain(self, p: Point, base: f64) -> f64 {
        match self {
            Self::Light(q) => q.at(p) * (255. - base),
            Self::Shadow(a) => -a * base,
        }
    }
    fn shade(self, rings: Vec<Ring>) -> Shade {
        match self {
            Self::Light(q) => Shade::gradient(rings, q.gradient()),
            Self::Shadow(a) => Shade::solid(rings, [0, 0, 0, (255. * a).round() as u8]),
        }
    }
}
#[derive(Clone, Copy, Debug)]
struct Lights {
    base: Cone,
    parent: Option<Cone>,
    glow: Option<Overlay>,
}

fn over(parent: Option<Cone>, base: Cone, p: Point) -> f64 {
    let z = parent.map_or(0., |c| c.value(p));
    z + base.value(p) * (1. - z / 255.)
}

// Light the parent leaves for the surface above it, from zero to one.
fn remaining(parent: Option<Cone>, p: Point) -> f64 {
    1. - parent.map_or(0., |q| q.value(p)) / 255.
}

// Express the cells in the units of the surface above the parent.
fn observe(f: &[f64], w: usize, parent: Option<Cone>, cells: impl Iterator<Item = usize>) -> Vec<Sample> {
    cells
        .filter_map(|i| {
            let p = position(i, w);
            let back = parent.map_or(0., |q| q.value(p));
            let z = 255. * (f[i] - back) / (255. - back);
            z.is_finite().then_some(Sample { p, z })
        })
        .collect()
}

fn trained(i: usize, w: usize) -> bool {
    spatial_fold(i % w, i / w) < 2
}

/// The least error any single light can leave on the trained cells, with
/// or without one group. One pass over the area serves every group, so a
/// hopeless highlight costs no fit.
struct Bound {
    total: [f64; 2],
    // Error of the triples that use a cell of this group.
    group: Vec<[f64; 2]>,
    budget: f64,
}
impl Bound {
    fn new(f: &[f64], w: usize, groups: &[Vec<usize>], parent: Option<Cone>) -> Self {
        let mut samples = Vec::new();
        let mut owner = Vec::new();
        for (j, core) in groups.iter().enumerate() {
            samples.extend(observe(f, w, parent, core.iter().copied().filter(|&i| trained(i, w))));
            owner.resize(samples.len(), j);
        }
        let mut out = Self { total: [0.; 2], group: vec![[0.; 2]; groups.len()], budget: budget(groups, w) };
        dips(&samples, |p| remaining(parent, p), |d, ids, loss| {
            out.total[d] += loss;
            let [a, b, c] = ids.map(|i| owner[i]);
            out.group[a][d] += loss;
            if b != a {
                out.group[b][d] += loss;
            }
            if c != a && c != b {
                out.group[c][d] += loss;
            }
            true
        });
        out
    }

    fn allows(&self, highlight: Option<usize>) -> bool {
        let spared = highlight.map_or([0.; 2], |j| self.group[j]);
        (0..2).all(|d| self.total[d] - spared[d] <= self.budget)
    }
}

// The final check allows one unit of squared error for each cell that is
// not withheld, whether or not a highlight covers it.
fn budget(groups: &[Vec<usize>], w: usize) -> f64 {
    groups.iter().flatten().filter(|&&i| spatial_fold(i % w, i / w) != 2).count() as f64
}

fn fit(
    f: &[f64],
    w: usize,
    groups: &[Vec<usize>],
    parent: Option<Cone>,
    highlight: Option<usize>,
    seed: Option<Cone>,
    cancel: &AtomicBool,
) -> Option<Lights> {
    let use_sample = |i: usize| seed.is_some() || trained(i, w);
    let others = groups.iter().enumerate().filter(|&(j, _)| highlight != Some(j)).flat_map(|(_, core)| core);
    let samples = observe(f, w, parent, others.copied().filter(|&i| use_sample(i)));
    // The error left on these cells also counts in the final check.
    if seed.is_none() && !possible(&samples, budget(groups, w), |p| remaining(parent, p)) {
        return None;
    }
    let base = fit_surface(&samples, seed, cancel)?;
    let glow = if let Some(j) = highlight {
        Some(Overlay::fit(groups[j].iter().copied().filter(|&i| use_sample(i)).map(|i| {
            let p = position(i, w);
            let b = over(parent, base, p);
            (p, b, f[i] - b)
        }))?)
    } else {
        None
    };
    let mut sse = [0.; 2];
    let mut count = [0usize; 2];
    for (j, core) in groups.iter().enumerate() {
        for &i in core {
            let p = position(i, w);
            let mut value = over(parent, base, p);
            if highlight == Some(j) {
                value += glow.unwrap().gain(p, value);
            }
            let k = usize::from(spatial_fold(i % w, i / w) == 2);
            sse[k] += (value - f[i]).powi(2);
            count[k] += 1;
        }
    }
    if (0..2).any(|k| count[k] < COEFFICIENTS || sse[k] > count[k] as f64) {
        return None;
    }
    Some(Lights { base, glow, parent })
}

struct Surface {
    area: Vec<usize>,
    lights: Lights,
}

fn solve(f: &[f64], w: usize, cancel: &AtomicBool) -> Option<Vec<Surface>> {
    let mixed: Vec<_> = f.iter().map(|&v| v > 0. && v < 255.).collect();
    let mut surfaces: Vec<Surface> = Vec::new();
    for area in components(&mixed, w) {
        if area.len() < 2 * COEFFICIENTS {
            break;
        }
        // Each search for cores reads the whole image.
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let mut groups = cores(f, w, &area);
        if groups.is_empty() {
            continue;
        }
        groups.sort_by_cached_key(|g| {
            let mean = g.iter().map(|&i| f[i] as usize).sum::<usize>() / g.len();
            std::cmp::Reverse(mean)
        });
        // A parent that lights no cell of this area repeats the search
        // without a parent, which has failed by then.
        let touches = |c: &Cone| groups.iter().flatten().any(|&i| c.value(position(i, w)) > 0.);
        let bases = surfaces.iter().map(|s| s.lights.base).filter(touches).map(Some);
        let running = || !cancel.load(Ordering::Relaxed);
        let mut parents = std::iter::once(None).chain(bases).take_while(|_| running());
        let lights = parents.find_map(|parent| {
            let bound = Bound::new(f, w, &groups, parent);
            let count = if groups.len() == 1 { 0 } else { groups.len() };
            (0..=count).take_while(|_| running()).find_map(|k| {
                let top = k.checked_sub(1);
                if !bound.allows(top) {
                    return None;
                }
                let probe = fit(f, w, &groups, parent, top, None, cancel)?;
                fit(f, w, &groups, parent, top, Some(probe.base), cancel)
            })
        })?;
        surfaces.push(Surface { area, lights });
    }
    (!surfaces.is_empty()).then_some(surfaces)
}

use super::{
    Axis, Gradient, Ring, Shade, ShadePaint, contour,
    tones::{adjacent, canvas, spread},
};

const WHITE: [u8; 4] = [255; 4];
const BLACK: [u8; 4] = [0, 0, 0, 255];
fn fraction(v: f64, contrast: f64) -> f64 {
    (v / contrast.max(1.)).clamp(0., 1.)
}
impl Glow {
    fn gradient(self) -> Gradient {
        let [a, b, c] = self.0;
        let endpoint = |level: f64| {
            let t = (level - c) / (a * a + b * b);
            [a * t, b * t]
        };
        Gradient {
            axis: Axis::Linear([endpoint(0.), endpoint(1.)]),
            stops: vec![(0., [255, 255, 255, 0]), (1., WHITE)],
        }
    }
}
impl Glow {
    // At a shared edge the last fully covered samples still have the
    // lit color. An inset stroke exposes the underpaint before the edge.
    fn shared(self, f: &[f64], w: usize, area: &[usize], inside: &[bool], base: &[f64]) -> bool {
        let n = f.len();
        let delta = |i: usize| self.at(position(i, w)) * (255. - base[i]);
        let bright = |i: usize| inside[i] && delta(i) > BEND && (f[i] - base[i] - delta(i)).abs() <= 2.;
        let mut vote = 0;
        for &i in area {
            let around = || adjacent(i, w, n);
            if delta(i) <= BEND || around().all(|j| inside[j]) || around().any(|j| f[j] == 255.) {
                continue;
            }
            if around().any(bright) {
                vote += i32::from(bright(i)) - i32::from((f[i] - base[i]).abs() <= 2.);
            }
        }
        vote > 0
    }

    // A light above a dark outline can extend across an opening in
    // the base paint. Separate its reflected color before tracing either
    // side. Restrict this operation to connected evidence at the opening.
    fn inset(
        self,
        f: &[f64],
        w: usize,
        area: &[usize],
        inside: &[bool],
        base: &[f64],
        [alpha, white]: [&mut [f64]; 2],
    ) -> Vec<Ring> {
        let n = f.len();
        let strength = |i| self.at(position(i, w));
        let near_white = |i| adjacent(i, w, n).any(|j| f[j] == 255.);
        let reflected = |i| inside[i] && strength(i) > 0. && (f[i] - 255. * strength(i)).abs() <= 2.;
        let mut rim = vec![false; n];
        let mut front = Vec::new();
        for &i in area {
            if reflected(i) && near_white(i) {
                rim[i] = true;
                front.push(i)
            }
        }
        while let Some(i) = front.pop() {
            for j in adjacent(i, w, n) {
                if !rim[j] && reflected(j) {
                    rim[j] = true;
                    front.push(j)
                }
            }
        }
        let mut shine = vec![0.; n];
        let near_rim = |i| adjacent(i, w, n).any(|j| rim[j]);
        for &i in area {
            let a = strength(i);
            let across = near_rim(i);
            // At a pointed cusp both edge cells can be partially covered.
            // Look past the second sample for the exposed dark contour.
            let lit = across || near_white(i) && adjacent(i, w, n).any(near_rim);
            if near_white(i) && (lit || adjacent(i, w, n).any(|j| f[j] == 0.)) {
                let light = if lit { a } else { 0. };
                white[i] = fraction(f[i] - 255. * light, 255. * (1. - light));
                alpha[i] = 0.;
                if lit {
                    shine[i] = 1.;
                    for j in adjacent(i, w, n) {
                        if f[j] == 255. {
                            shine[j] = 1.;
                        }
                    }
                }
            } else if across {
                alpha[i] = fraction(f[i] - 255. * a, base[i] * (1. - a));
                shine[i] = 1.;
            } else if a > 0. {
                shine[i] = fraction(f[i] - base[i], (255. - base[i]) * a);
            }
        }
        contour::outline(&shine, w)
    }
}
/// Continue a coverage edge across another layer's sampling footprint.
/// Fit signed distance rather than opacity. Fully exposed or fully hidden
/// cells give one-sided constraints, so an oblique edge stays oblique.
pub(super) fn extend_edge(field: &mut [f64], w: usize, known: &[bool]) {
    use crate::curve_coverage::{FIT_PASSES, PATH_UNITS};
    let n = field.len();
    let dist = spread(field, w, |i| known[i]);
    let mut nearest = vec![f64::INFINITY; n];
    // Two samples locate a crossing. A second pair estimates the tangent.
    const R: usize = 4;
    for i in 0..n {
        if !known[i] {
            continue;
        }
        let (x, y) = (i % w, i / w);
        let window = || {
            (y.saturating_sub(R)..=(y + R).min(n / w - 1))
                .flat_map(|v| (x.saturating_sub(R)..=(x + R).min(w - 1)).map(move |u| v * w + u))
        };
        for (axis, j) in [neighbors(i, w, n)[1], neighbors(i, w, n)[3]].into_iter().enumerate() {
            if !known[j] || (field[i] > 0.5) == (field[j] > 0.5) {
                continue;
            }
            let mut center = position(i, w);
            center[axis] += (0.5 - field[i]) / (field[j] - field[i]);
            let basis = |u| {
                let [x, y] = position(u, w);
                [x - center[0], y - center[1], 1.]
            };
            let radius2 = |[x, y, _]: [f64; 3]| x * x + y * y;
            let wanted = |u: usize| !known[u] && dist[u] <= R && radius2(basis(u)) < nearest[u].min((R * R) as f64);
            if !window().any(wanted) {
                continue;
            }
            let mut points = Vec::new();
            let mut coeff = [0.; 3];
            for u in window() {
                let row = basis(u);
                if !known[u] || radius2(row) > (R * R) as f64 {
                    continue;
                }
                let [l, r, t, b] = neighbors(u, w, n);
                let d = |k: usize| if known[k] { field[k] - field[u] } else { 0. };
                coeff[0] += d(r) - d(l);
                coeff[1] += d(b) - d(t);
                points.push((row, field[u] - 0.5));
            }
            let dot = |q: [f64; 3], s: [f64; 3]| q[0] * s[0] + q[1] * s[1] + q[2];
            let length = libm::hypot(coeff[0], coeff[1]);
            if length == 0. {
                continue;
            }
            coeff[0] /= length;
            coeff[1] /= length;
            for _ in 0..FIT_PASSES {
                let mut mat = [[0.; 3]; 3];
                let mut rhs = [0.; 3];
                // Unit damping retains the estimated normal where a
                // straight or fully binary edge leaves the fit singular.
                for (k, row) in mat.iter_mut().enumerate() {
                    row[k] = 1.;
                }
                for &(row, v) in &points {
                    let d = dot(coeff, row);
                    // Once the prediction is saturated, a same-sided
                    // quantization residual contains no position information.
                    if d.abs() >= 0.5 && d * v > 0. {
                        continue;
                    }
                    for a in 0..3 {
                        for b in 0..3 {
                            mat[a][b] += row[a] * row[b];
                        }
                        rhs[a] += row[a] * (v - d);
                    }
                }
                solve_normal_equations(&mut mat, &mut rhs);
                for k in 0..3 {
                    coeff[k] += rhs[k];
                }
                let scale = libm::hypot(coeff[0], coeff[1]);
                if scale > 0. {
                    for c in &mut coeff {
                        *c /= scale;
                    }
                }
                if rhs.iter().all(|v| v.abs() < 0.5 / (PATH_UNITS * R as f64)) {
                    break;
                }
            }
            if points.iter().any(|&(r, v)| v.abs() == 0.5 && dot(coeff, r) * v < 0.) {
                continue;
            }
            for u in window() {
                let row = basis(u);
                if !known[u] && dist[u] <= R && radius2(row) < nearest[u].min((R * R) as f64) {
                    nearest[u] = radius2(row);
                    field[u] = (0.5 + dot(coeff, row)).clamp(0., 1.);
                }
            }
        }
    }
    for i in 0..n {
        if dist[i] > R {
            field[i] = 0.;
        }
    }
}

/// Extend light under the occluder. Take the silhouette's coverage only
/// once, after compositing the light with the unlit color.
fn highlight(
    f: &[f64],
    w: usize,
    area: &[usize],
    inside: &[bool],
    base: &[f64],
    glow: Overlay,
    coverage: &mut [f64],
) -> Vec<Ring> {
    let n = f.len();
    let mut reliable = vec![false; n];
    let mut shine = vec![0.; n];
    let gain = |i: usize| glow.gain(position(i, w), base[i]);
    for &i in area {
        let span = gain(i);
        let full = adjacent(i, w, n).all(|j| inside[j]);
        shine[i] = fraction((f[i] - base[i]) * span.signum(), span.abs());
        if (f[i] - base[i]).abs() <= 2. {
            shine[i] = 0.
        }
        if (f[i] - base[i] - span).abs() <= 2. {
            shine[i] = 1.
        }
        reliable[i] = span.abs() > BEND && (full || span > 0. && f[i] >= base[i] + span - 2.);
    }
    extend_edge(&mut shine, w, &reliable);
    for &i in area {
        coverage[i] = fraction(f[i], base[i] + shine[i] * gain(i));
    }

    contour::outline(&shine, w)
}
fn outer(white: &[f64], w: usize) -> Vec<Ring> {
    let h = white.len() / w;
    let mut edges = Vec::new();
    for (i, &v) in white.iter().enumerate() {
        if i % w == 0 || i % w + 1 == w || i / w == 0 || i / w + 1 == h {
            edges.push(v)
        }
    }
    let mid = edges.len() / 2;
    let background = *edges.select_nth_unstable_by(mid, |a, b| a.total_cmp(b)).1;
    if background == 0. {
        return contour::outline(white, w);
    }
    let invert: Vec<_> = white.iter().map(|&v| 1. - v).collect();
    let mut rings = vec![canvas(w, h)];
    rings.extend(contour::outline(&invert, w));
    rings
}
pub(super) fn neutral(f: &[f64], w: usize, cancel: &AtomicBool) -> Option<Vec<Shade>> {
    let surfaces = solve(f, w, cancel)?;
    let n = f.len();
    let sheet = || vec![canvas(w, n / w)];
    let mut shades = vec![Shade::solid(sheet(), BLACK)];
    let mut white: Vec<_> = f.iter().map(|x| x / 255.).collect();
    for Surface { area, lights } in surfaces {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let mut inside = vec![false; n];
        let mut base = vec![0.; n];
        let mut alpha = vec![0.; n];
        for &i in &area {
            inside[i] = true;
            white[i] = 0.;
            base[i] = over(lights.parent, lights.base, position(i, w));
            alpha[i] = fraction(f[i], base[i]);
        }
        let mut layers = Vec::new();
        if let Some(q) = lights.parent {
            layers.push(Shade::gradient(sheet(), q.gradient(WHITE)))
        }
        layers.push(Shade::gradient(sheet(), lights.base.gradient(WHITE)));
        let mut overprint = None;
        if let Some(glow) = lights.glow {
            if let Overlay::Light(q) = glow
                && !q.shared(f, w, &area, &inside, &base)
            {
                let rings = q.inset(f, w, &area, &inside, &base, [&mut alpha, &mut white]);
                if rings.is_empty() {
                    return None;
                }
                overprint = Some(glow.shade(rings));
            } else {
                let rings = highlight(f, w, &area, &inside, &base, glow, &mut alpha);
                if rings.is_empty() {
                    return None;
                }
                layers.push(glow.shade(rings));
            }
        }
        let rings = contour::outline(&alpha, w);
        if rings.is_empty() {
            return None;
        }
        if layers.len() == 1 {
            let mut fill = layers.remove(0);
            fill.rings = rings;
            shades.push(fill);
        } else {
            shades.push(Shade { rings, paint: ShadePaint::Mask(layers) });
        }
        shades.extend(overprint);
    }
    let rings = outer(&white, w);
    if !rings.is_empty() {
        shades.push(Shade::solid(rings, WHITE))
    }
    Some(shades)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn panel(highlight: bool, sharp: bool) -> Vec<f64> {
        let mut f = vec![0.; 80 * 80];
        for (i, c) in f.iter_mut().enumerate() {
            let [x, y] = position(i, 80);
            if libm::hypot(x - 39., y - 40.) > 35. {
                continue;
            }
            let base = Cone([25.5, 31., 1.4, -0.5, 1.9, 138.]).value([x, y]);
            let glaze = if highlight && libm::hypot(x - 42., y - 36.) < 20. {
                (0.65 - y / 120. + x / 360.).max(0.)
            } else {
                0.
            };
            *c = (base + (255. - base) * glaze).round();
            if sharp && (33.0..46.).contains(&y) {
                *c = 88.
            }
        }
        f
    }
    #[test]
    fn curved_illumination_recovers_a_highlight_without_color_bands() {
        for highlight in [false, true] {
            let f = panel(highlight, false);
            let scene = solve(&f, 80, &AtomicBool::new(false)).expect("a tilted light fills the measured disk");
            assert_eq!(scene.len(), 1);
            let surface = &scene[0].lights;
            assert_eq!(surface.glow.is_some(), highlight);
            let [x, y, _, _, _, h] = surface.base.0;
            assert!(libm::hypot(x - 25.5, y - 31.) < 0.5 && (h - 138.).abs() < 1., "{:?}", surface.base);
        }
    }
    #[test]
    fn only_a_shared_silhouette_reaches_the_lit_color_at_the_rim() {
        let w = 30;
        let area: Vec<_> = (0..w * w).filter(|i| i % w > 1 && i % w < w - 2).collect();
        let mut inside = vec![false; w * w];
        for &i in &area {
            inside[i] = true
        }
        let field = vec![85.; w * w];
        let q = Glow([0., 0., 0.5]);
        for inset in [true, false] {
            let mut f = vec![0.; w * w];
            for &i in &area {
                f[i] = if inset && [2, w - 3].contains(&(i % w)) { 85. } else { 170. };
            }
            assert_eq!(q.shared(&f, w, &area, &inside, &field), !inset);
        }
    }
    #[test]
    fn continue_an_oblique_edge_under_an_occluder() {
        let w = 26;
        let edge = |i: usize| {
            let [x, y] = position(i, w);
            (0.5 + 0.6 * (x - 13.) + 0.8 * (y - 12.)).clamp(0., 1.)
        };
        let observed: Vec<_> = (0..w * w).map(|i| i % w < 13).collect();
        let mut f: Vec<_> = (0..w * w).map(|i| if observed[i] { edge(i) } else { 0. }).collect();
        extend_edge(&mut f, w, &observed);
        for y in 7..17 {
            for x in 13..15 {
                let i = y * w + x;
                assert!((edge(i) - f[i]).abs() < 0.125, "{x} {y} requested {} got {}", edge(i), f[i]);
            }
        }
    }
    #[test]
    fn uniform_attenuation_follows_the_underlying_paint() {
        let mut f = panel(false, false);
        for (i, c) in f.iter_mut().enumerate() {
            let [x, y] = position(i, 80);
            if libm::hypot(x - 41., y - 36.) < 16. {
                *c = (*c * 0.625).round();
            }
        }
        let scene = solve(&f, 80, &AtomicBool::new(false)).expect("constant transmission can only lower the illumination");
        let Some(Overlay::Shadow(a)) = scene[0].lights.glow else { panic!("missing shadow") };
        assert!((a - 0.375).abs() <= 1. / 255.);
    }
    #[test]
    fn a_cancelled_light_search_gives_no_surface() {
        let f = panel(true, false);
        assert!(solve(&f, 80, &AtomicBool::new(false)).is_some());
        assert!(solve(&f, 80, &AtomicBool::new(true)).is_none());
        assert!(neutral(&f, 80, &AtomicBool::new(true)).is_none());
    }
    #[test]
    fn the_shared_bound_never_exceeds_the_error_of_a_real_light() {
        let w = 80;
        let below = Cone([20., 60., 1.1, 0.2, 1.3, 90.]);
        let lit = Cone([25.5, 31., 1.4, -0.5, 1.9, 138.]);
        for parent in [None, Some(below)] {
            let f: Vec<_> = (0..w * w).map(|i| over(parent, lit, position(i, w)).round()).collect();
            // Paint two bars over the light. Only leaving out both would do.
            let bar = |i: usize| match i / w {
                20..26 => 1,
                44..50 => 2,
                _ => 0,
            };
            let mut groups = vec![Vec::new(); 3];
            let mut g = f.clone();
            for i in 0..w * w {
                groups[bar(i)].push(i);
                if bar(i) == 1 {
                    g[i] = 3.;
                }
            }
            for (f, crossed) in [(&f, false), (&g, true)] {
                let bound = Bound::new(f, w, &groups, parent);
                for top in [None, Some(0), Some(1), Some(2)] {
                    let error = (0..w * w)
                        .filter(|&i| trained(i, w) && top != Some(bar(i)))
                        .map(|i| (over(parent, lit, position(i, w)) - f[i]).powi(2))
                        .sum::<f64>();
                    let spared = top.map_or([0.; 2], |j| bound.group[j]);
                    assert!((0..2).all(|d| bound.total[d] - spared[d] <= error + 1e-6), "{top:?}");
                    if top == Some(1) || !crossed {
                        assert!(bound.allows(top));
                    }
                }
                assert_eq!(bound.allows(Some(2)), !crossed);
            }
        }
    }
    #[test]
    fn an_opaque_crossbar_is_not_a_light() {
        assert!(solve(&panel(true, true), 80, &AtomicBool::new(false)).is_none());
    }
}
