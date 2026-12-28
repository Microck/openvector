//! Recover a continuous radial paint from its visible arc. A hidden center
//! is common in cast shadows, so the darkest sample need not be the pole.
use super::spectrum::STEP;
use crate::fitting::solve_normal_equations;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, Debug)]
pub(super) struct Cone(pub(super) [f64; 6]);
#[derive(Clone, Copy)]
pub(super) struct Sample {
    pub p: [f64; 2],
    pub z: f64,
}

impl Cone {
    pub(super) fn value(self, [x, y]: [f64; 2]) -> f64 {
        let [cx, cy, a, b, c, h] = self.0;
        (h - libm::hypot(a * (x - cx) + b * (y - cy), c * (y - cy))).max(0.)
    }
    pub(super) fn gradient(self, mut color: [u8; 4]) -> super::Gradient {
        let [x, y, a, shear, c, h] = self.0;
        let axis = super::Axis::Radial([h / a, 0., -shear * h / (a * c), h / c, x, y]);
        color[3] = h.round() as u8;
        let start = color;
        color[3] = 0;
        super::Gradient { axis, stops: vec![(0., start), (1., color)] }
    }
    fn valid(self) -> bool {
        let [_, _, a, _, c, h] = self.0;
        self.0.iter().all(|v| v.is_finite()) && a > 0. && c > 0. && h > 0. && h <= 255.
    }
}

pub(super) fn compose(cones: &[Cone], p: [f64; 2]) -> f64 {
    cones.iter().fold(0., |old, s| old + s.value(p) * (1. - old / 255.))
}

fn mean(samples: &[Sample]) -> [f64; 2] {
    std::array::from_fn(|i| samples.iter().map(|t| t.p[i]).sum::<f64>() / samples.len() as f64)
}

fn cone(samples: &[Sample]) -> Option<Cone> {
    if samples.len() < 7 {
        return None;
    }
    // For z=h-sqrt((p-c)'Q(p-c)), z² is affine in z and quadratic in p.
    let [u, v] = mean(samples);
    let mut gram = [[0.; 7]; 7];
    let mut rhs = [0.; 7];
    for &Sample { p: [x, y], z } in samples {
        let (x, y) = (x - u, y - v);
        let row = [x * x, 2. * x * y, y * y, 2. * x, 2. * y, 1., 2. * z];
        for i in 0..7 {
            for j in 0..7 {
                gram[i][j] += row[i] * row[j];
            }
            rhs[i] += row[i] * z * z;
        }
    }
    solve_normal_equations(&mut gram, &mut rhs);
    let [a, b, c, d, e, _, h] = rhs;
    let det = a * c - b * b;
    if !(a > 0. && det > 0.) {
        return None;
    }
    let estimate =
        Cone([u + (b * e - c * d) / det, v + (b * d - a * e) / det, a.sqrt(), b / a.sqrt(), (det / a).sqrt(), h]);
    estimate.valid().then_some(estimate)
}

/// The transmission of two overlaid inks multiplies. Fit the supports
/// together wherever they overlap, without treating either rim as a seam.
/// A cancelled search keeps its last step, so the caller must check too.
fn refine<const N: usize>(cones: &mut [Cone], samples: &[Sample], cancel: &AtomicBool) {
    let loss = |field: &[Cone]| samples.iter().map(|s| (s.z - compose(field, s.p)).powi(2)).sum::<f64>();
    let mut best = loss(cones);
    let mut trial = cones.to_vec();
    'optimize: loop {
        let mut gram = [[0.; N]; N];
        let mut rhs = [0.; N];
        for &Sample { p: [x, y], z } in samples {
            let mut row = [0.; N];
            let mut estimate = 0.;
            for (i, &Cone([cx, cy, a, b, c, h])) in cones.iter().enumerate() {
                let (u, v) = (x - cx, y - cy);
                let (s, t) = (u * a + v * b, v * c);
                let r = libm::hypot(s, t);
                if r >= h {
                    continue;
                }
                let f = h - r;
                let tx = 1. - estimate / 255.;
                let (s, t) = if r > 0. { (s / r, t / r) } else { (0., 0.) };
                for v in &mut row[..6 * i] {
                    *v *= 1. - f / 255.;
                }
                row[6 * i..6 * (i + 1)]
                    .copy_from_slice(&[a * s, b * s + c * t, -u * s, -v * s, -v * t, 1.].map(|v| tx * v));
                estimate += tx * f;
            }
            for i in 0..N {
                if row[i] == 0. {
                    continue;
                }
                for j in 0..N {
                    gram[i][j] += row[i] * row[j]
                }
                rhs[i] += row[i] * (z - estimate);
            }
        }
        solve_normal_equations(&mut gram, &mut rhs);
        let mut step = 1.;
        while step >= 1. / 255. {
            for (i, c) in cones.iter().enumerate() {
                trial[i] = Cone(std::array::from_fn(|j| c.0[j] + step * rhs[6 * i + j]));
            }
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            if trial.iter().all(|c| c.valid()) {
                let score = loss(&trial);
                if score < best {
                    let gain = best - score;
                    best = score;
                    cones.copy_from_slice(&trial);
                    // Stop once the total improvement falls below the
                    // variance of one rounded sample, in byte units.
                    if gain < 1. / 12. {
                        return;
                    }
                    continue 'optimize;
                }
            }
            step *= 0.5;
        }
        return;
    }
}

// On a short arc, rounding the observations can make the quadratic
// estimate indefinite. The steepest visible point also gives a physical
// circular start. Fit its slope in the original (unsquared) byte domain.
fn peak(src: &[Sample]) -> Option<Cone> {
    let &Sample { p: [x, y], z: h } = src.iter().max_by(|a, b| a.z.total_cmp(&b.z))?;
    let (mut drop, mut spread) = (0., 0.);
    for s in src {
        let r = libm::hypot(s.p[0] - x, s.p[1] - y);
        drop += r * (h - s.z);
        spread += r * r;
    }
    let slope = drop / spread;
    let q = Cone([x, y, slope, 0., slope, h]);
    q.valid().then_some(q)
}

pub(super) fn fit_surface(src: &[Sample], seed: Option<Cone>, cancel: &AtomicBool) -> Option<Cone> {
    if src.len() < 7 {
        return None;
    }
    let mut best = None;
    let mut error = f64::INFINITY;
    for start in seed.or_else(|| cone(src)).into_iter().chain(peak(src)) {
        let mut field = [start];
        refine::<6>(&mut field, src, cancel);
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let loss = src.iter().map(|s| (s.z - field[0].value(s.p)).powi(2)).sum::<f64>();
        if loss < error {
            best = Some(field[0]);
            error = loss;
        }
        if error <= src.len() as f64 / 12. {
            break;
        }
    }
    best
}

// On any chord between two lit samples a cone is concave. A dark
// middle therefore costs at least its squared distance to that half
// space, unless an endpoint is unlit. Report disjoint triples in each
// direction so a bound never charges one observation twice. A weight
// scales the error of one sample. Stop when the caller says so.
pub(super) fn dips(
    src: &[Sample],
    weight: impl Fn([f64; 2]) -> f64,
    mut charge: impl FnMut(usize, [usize; 3], f64) -> bool,
) {
    for d in 0..2 {
        let mut lines = vec![Vec::new(); 1 + src.iter().map(|s| s.p[d] as usize).max().unwrap_or(0)];
        for (i, s) in src.iter().enumerate() {
            lines[s.p[d] as usize].push((s.p[1 - d], i));
        }
        for mut line in lines {
            line.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
            let k = line.len() / 3;
            for j in 0..k {
                let ends = [line[j], line[j + k], line[j + 2 * k]];
                let [x, y, z] = ends.map(|e| e.0);
                let ids = ends.map(|e| e.1);
                let [a, b, c] = ids.map(|i| src[i].z);
                let [p, q, r] = ids.map(|i| weight(src[i].p).powi(2));
                let t = (y - x) / (z - x);
                let u = 1. - t;
                let dip = (u * a + t * c - b).max(0.);
                let loss = (dip * dip / (1. / q + u * u / p + t * t / r)).min(p * a * a).min(r * c * c);
                if loss > 0. && !charge(d, ids, loss) {
                    return;
                }
            }
        }
    }
}

pub(super) fn possible(src: &[Sample], budget: f64, weight: impl Fn([f64; 2]) -> f64) -> bool {
    let mut loss = [0.; 2];
    dips(src, weight, |d, _, dip| {
        loss[d] += dip;
        loss[d] <= budget
    });
    loss[0].max(loss[1]) <= budget
}

fn match_ink(src: &[Sample], count: usize, cancel: &AtomicBool) -> Option<Vec<Cone>> {
    let mut nonzero: Vec<_> = src.iter().filter(|t| t.z > 0.).copied().collect();
    if nonzero.len() < 7 * count {
        return None;
    }
    if count == 1 && !possible(src, src.len() as f64 * STEP * STEP / 12., |_| 1.) {
        return None;
    }
    if count > 1 {
        let [x, y] = mean(&nonzero);
        let (mut diff, mut cross) = (0., 0.);
        for s in &nonzero {
            let (a, b) = (s.p[0] - x, s.p[1] - y);
            diff += a * a - b * b;
            cross += 2. * a * b;
        }
        let angle = libm::atan2(cross, diff) / 2.;
        let (s, c) = (libm::sin(angle), libm::cos(angle));
        let axis = |p: &Sample| p.p[0] * c + p.p[1] * s;
        nonzero.sort_by(|a, b| axis(a).total_cmp(&axis(b)));
    }
    let mut fields = (0..count)
        .map(|k| cone(&nonzero[k * nonzero.len() / count..(k + 1) * nonzero.len() / count]))
        .collect::<Option<Vec<_>>>()?;
    if count == 1 {
        refine::<6>(&mut fields, src, cancel)
    } else {
        refine::<12>(&mut fields, src, cancel)
    }
    Some(fields)
}

pub(super) fn infer(samples: &[Sample], cancel: &AtomicBool) -> Option<Vec<Cone>> {
    // One withheld cell per 2x2 stencil. The model must recover the
    // exposed tones on each set at least as well as color quantization.
    let (test, train): (Vec<_>, Vec<_>) =
        samples.iter().copied().partition(|s| s.p.into_iter().all(|v| (v as usize).is_multiple_of(2)));
    let fits = |field: &[Cone], src: &[Sample]| {
        let mut n = 0;
        let mut loss = 0.;
        for s in src {
            let value = compose(field, s.p);
            if value > 0. || s.z > 0. {
                n += 1;
                loss += (s.z - value).powi(2);
            }
        }
        n > 6 * field.len() && loss <= n as f64 * STEP * STEP / 12.
    };
    for count in [1, 2] {
        if let Some(model) = match_ink(&train, count, cancel)
            && fits(&model, &train)
            && fits(&model, &test)
            && let Some(field) = match_ink(samples, count, cancel)
            && fits(&field, samples)
        {
            return Some(field);
        }
    }
    None
}

use super::{
    Shade, contour,
    spectrum::Field,
    tones::{adjacent, bgra, canvas, neighbors, spread},
};

pub(super) fn expose(f: &mut Field, w: usize, ground: usize, shades: &mut Vec<Shade>, cancel: &AtomicBool) {
    let last = f.palette.len() - 1;
    if last == 0 || ground != 0 && ground != last {
        return;
    }
    let paper = f.palette[ground];
    let pigment = f.palette[last - ground];
    let d: [f64; 3] = std::array::from_fn(|i| pigment[i] - paper[i]);
    let length2 = d.iter().map(|t| t * t).sum::<f64>();
    if length2 == 0. {
        return;
    }
    let mut gain = Vec::new();
    for &p in &f.palette {
        let t = (0..3).map(|k| d[k] * (p[k] - paper[k])).sum::<f64>() / length2;
        if (0..3).any(|k| (p[k] - paper[k] - d[k] * t).abs() > 1.) {
            return;
        }
        gain.push((255. * t).clamp(0., 255.));
    }
    let n = f.tone.len();
    let exposed = |i: usize| f.coverage[i] > 0.5;
    let pos = |i| super::illumination::position(i, w);
    let level: Vec<_> = f.tone.iter().map(|&t| gain[t.round() as usize]).collect();
    let mut surface = vec![usize::MAX; n];
    let mut region = Vec::new();
    for i in 0..n {
        if !exposed(i) || surface[i] != usize::MAX {
            continue;
        }
        surface[i] = i;
        region.push(i);
        while let Some(k) = region.pop() {
            for j in neighbors(k, w, n) {
                if exposed(j) && surface[j] == usize::MAX {
                    surface[j] = i;
                    region.push(j)
                }
            }
        }
    }
    let mut id = vec![usize::MAX; n];
    let mut rim = vec![usize::MAX; n];
    for i in 0..n {
        if !exposed(i) || level[i] == 0. || id[i] != usize::MAX {
            continue;
        }
        let mut points = vec![i];
        let mut border = Vec::new();
        id[i] = i;
        let mut k = 0;
        while k < points.len() {
            let u = points[k];
            k += 1;
            for j in adjacent(u, w, n) {
                if !exposed(j) {
                    continue;
                }
                if level[j] == 0. {
                    if rim[j] != i {
                        border.push(j);
                        rim[j] = i
                    }
                } else if id[j] == usize::MAX {
                    points.push(j);
                    id[j] = i;
                }
            }
        }
        let samples: Vec<_> = points.iter().chain(&border).map(|&j| Sample { p: pos(j), z: level[j] }).collect();
        if samples.len() < 2 * 7 {
            continue;
        }
        let cones = infer(&samples, cancel);
        // An interrupted fit can still return its last estimate.
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let Some(cones) = cones else { continue };
        let on: std::collections::BTreeSet<_> = points.iter().map(|&v| surface[v]).collect();
        let same = |j: usize| on.contains(&surface[j]);
        let mut spill = false;
        let mut crosses = false;
        for (j, &owner) in id.iter().enumerate() {
            if !exposed(j) || owner == i || compose(&cones, pos(j)) <= STEP / 2. {
                continue;
            }
            if same(j) {
                spill = true;
                break;
            }
            crosses = true;
        }
        if spill {
            continue;
        }
        // Continue through hidden cells only. If the light would also
        // fall onto another exposed surface, stop it within the gap.
        let rings = if crosses {
            let mut field: Vec<_> = (0..n).map(|j| if exposed(j) && same(j) { 1. } else { -1. }).collect();
            let dist = spread(&mut field, w, exposed);
            contour::Levels::new(&field, w, &dist, 1.).level(0., true)
        } else {
            vec![canvas(w, n / w)]
        };
        if rings.is_empty() {
            continue;
        }
        for j in points {
            f.tone[j] = ground as f64
        }
        for model in cones {
            shades.push(Shade::gradient(rings.clone(), model.gradient(bgra(pigment, 1.))));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    static RUN: AtomicBool = AtomicBool::new(false);
    fn field(shapes: &[Cone]) -> Vec<Sample> {
        let mut samples = Vec::new();
        for j in 0..96 {
            for i in 0..128 {
                let [x, y] = [i as f64 + 0.5, j as f64 + 0.5];
                if (x - 55.).hypot(y - 36.) < 26. {
                    continue;
                }
                let z = shapes.iter().fold(0., |old, s| {
                    let a = s.value([x, y]);
                    old + a * (1. - old / 255.)
                });
                samples.push(Sample { p: [x, y], z: z.round() });
            }
        }
        samples
    }
    #[test]
    fn rim_of_a_light_exposes_only_a_narrow_arc() {
        let paint = Cone([68., 21., 1.4, -0.5, 1.9, 147.]);
        let samples: Vec<_> =
            field(&[paint]).into_iter().filter(|s| s.p[0] < 38. && s.p[1] < 27. && s.z > 0.).collect();
        let recovered = fit_surface(&samples, None, &RUN).expect("a quantized arc constrains the light");
        let sse = samples.iter().map(|t| (t.z - recovered.value(t.p)).powi(2)).sum::<f64>();
        assert!(sse < samples.len() as f64);
    }
    #[test]
    fn missing_center_of_a_tilted_radial_paint() {
        let src = field(&[Cone([55., 36., 2.7, -0.65, 4.2, 138.])]);
        let recipe = infer(&src, &RUN).unwrap();
        assert_eq!(recipe.len(), 1);
        let q = recipe[0].0;
        assert!((q[0] - 55.).hypot(q[1] - 36.) < 0.1);
        assert!((q[5] - 138.).abs() < 0.5);
    }
    #[test]
    fn source_over_keeps_the_overlap_of_two_lights() {
        let src = field(&[Cone([37., 49., 3., 0.35, 5., 122.]), Cone([95., 53., 3.2, -0.1, 4.7, 119.])]);
        let recipe = infer(&src, &RUN).unwrap();
        assert_eq!(recipe.len(), 2);
        let center = [66., 50.];
        assert!(
            (compose(&recipe, center)
                - compose(&[Cone([37., 49., 3., 0.35, 5., 122.]), Cone([95., 53., 3.2, -0.1, 4.7, 119.])], center))
            .abs()
                < 1.
        );
    }
    #[test]
    fn a_flat_step_is_not_a_light() {
        let mut src = field(&[Cone([76., 54., 3.1, -1.23, 2.4, 110.])]);
        for s in &mut src {
            if s.z > 0. {
                s.z = 88.;
            }
        }
        assert!(infer(&src, &RUN).is_none());
    }
    #[test]
    fn one_light_cannot_dip_between_two_bright_samples() {
        let line = |levels: [f64; 3]| {
            levels.into_iter().zip([2.5, 4.5, 10.5]).map(|(z, x)| Sample { p: [x, 0.5], z }).collect::<Vec<_>>()
        };
        let peak = line([200., 130., 40.]);
        // The middle observation needs 160. The minimum joint squared
        // change is 30² / (1 + 0.75² + 0.25²).
        assert!(!possible(&peak, 553., |_| 1.));
        assert!(possible(&peak, 554., |_| 1.));
        // A true endpoint can lie outside the cone for one unit of loss.
        assert!(possible(&line([200., 0., 1.]), 1., |_| 1.));
        let src = field(&[Cone([76., 54., 3.1, -1.23, 2.4, 110.])]);
        assert!(possible(&src, src.len() as f64 / 4., |_| 1.));
    }
}
