//! Under white light and a black shadow, paints of one hue stay in a
//! plane. The minimum channel measures white and the difference between
//! extreme channels measures the pigment, even where the layers overlap.
use super::super::{
    spectrum::{Color, color},
    tones::bgra,
};
use super::{
    Axis, BEND, BLACK, Glow, Gradient, Overlay, Point, Shade, ShadePaint, adjacent, canvas, components, contour,
    extend_edge, neutral, position, solve_normal_equations, spatial_fold,
};
use crate::image_resize::OwnedImage;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, Debug)]
struct Observation {
    p: Point,
    span: f64,
    level: f64,
}

// A cancelled fit returns its last step. Recover checks before using it.
fn regress<const N: usize>(
    observations: &[Observation],
    mut q: [f64; N],
    predict: impl Fn([f64; N], Point) -> (f64, [f64; N]),
    admissible: impl Fn([f64; N]) -> bool,
    clamp: bool,
    cancel: &AtomicBool,
) -> [f64; N] {
    // One byte is the size of one observation step. Smooth absolute
    // error keeps mixed samples from pulling the solution off the ramp.
    let loss = |q: [f64; N]| {
        observations
            .iter()
            .map(|s| {
                let (value, _) = predict(q, s.p);
                let d = if clamp { value.clamp(0., 1.) } else { value };
                libm::hypot(d * s.span - s.level, 1.)
            })
            .sum::<f64>()
    };
    let mut best = loss(q);
    loop {
        let mut gram = [[0.; N]; N];
        let mut rhs = [0.; N];
        for &Observation { p, span, level } in observations {
            let (v, row) = predict(q, p);
            if clamp && !(0.0..=1.0).contains(&v) {
                continue;
            }
            let e = level - v * span;
            let scale = span / libm::hypot(e, 1.);
            for j in 0..N {
                rhs[j] += row[j] * e * scale;
                for k in 0..N {
                    gram[j][k] += row[j] * row[k] * scale * span;
                }
            }
        }
        solve_normal_equations(&mut gram, &mut rhs);
        let mut step = 1.;
        loop {
            if step < 1. / 255. || cancel.load(Ordering::Relaxed) {
                return q;
            }
            let trial = std::array::from_fn(|k| q[k] + step * rhs[k]);
            if trial.iter().all(|v| v.is_finite()) && admissible(trial) {
                let next = loss(trial);
                if next < best {
                    if best - next < 1. / 12. {
                        return trial;
                    }
                    q = trial;
                    best = next;
                    break;
                }
            }
            step *= 0.5;
        }
    }
}

fn linear([u, v, c]: [f64; 3], [x, y]: Point) -> (f64, [f64; 3]) {
    (u * x + v * y + c, [x, y, 1.])
}
fn ellipse([x, y, a, b, c, k]: [f64; 6], [px, py]: Point) -> (f64, [f64; 6]) {
    let (u, v) = (px - x, py - y);
    let (s, t) = (u * a + v * b, v * c);
    let r = libm::hypot(s, t);
    let (s, t) = if r > 0. { (s / r, t / r) } else { (0., 0.) };
    (r - k, [-a * s, -b * s - c * t, s * u, s * v, t * v, -1.])
}

#[derive(Clone, Copy, Debug)]
enum Ramp {
    Linear(Glow),
    Radial([f64; 6]),
}
fn plane(samples: &[Observation], cancel: &AtomicBool) -> Option<Glow> {
    let guess = Glow::fit(samples.iter().map(|s| (s.p, s.span, s.level)))?;
    Some(Glow(regress(samples, guess.0, linear, |_| true, false, cancel)))
}
impl Ramp {
    fn at(self, p: Point) -> f64 {
        match self {
            Self::Linear(line) => line.at(p),
            Self::Radial(q) => ellipse(q, p).0.clamp(0., 1.),
        }
    }
    fn gradient(self, [start, end]: [Color; 2]) -> Gradient {
        let (axis, t) = match self {
            Self::Linear(q) => (q.gradient().axis, 0.),
            Self::Radial([x, y, a, b, c, k]) => {
                let h = k + 1.;
                (Axis::Radial([h / a, 0., -b * h / (a * c), h / c, x, y]), k / h)
            }
        };
        Gradient { axis, stops: vec![(t, bgra(start, 1.)), (1., bgra(end, 1.))] }
    }
    fn fit(samples: &[Observation], cancel: &AtomicBool) -> Option<Self> {
        let active: Vec<_> = samples.iter().copied().filter(|s| s.level > 1. && s.level < s.span - 1.).collect();
        if active.len() < 2 * 6 {
            return None;
        }
        let p = plane(&active, cancel)?;
        let line = Self::Linear(Glow(regress(samples, p.0, linear, |_| true, true, cancel)));
        let mse = |q: Self| {
            samples.iter().map(|s| (q.at(s.p) * s.span - s.level).powi(2)).sum::<f64>() / samples.len() as f64
        };
        if mse(line) <= 1. {
            return Some(line);
        }
        // Estimate an off-center focus a diagonal away, along the
        // direction in which the unclamped tone becomes lighter.
        let mut lo = [f64::INFINITY; 2];
        let mut hi = [f64::NEG_INFINITY; 2];
        let mut center = [0.; 2];
        for s in samples {
            for d in 0..2 {
                lo[d] = lo[d].min(s.p[d]);
                hi[d] = hi[d].max(s.p[d]);
                center[d] += s.p[d];
            }
        }
        let extent = libm::hypot(hi[0] - lo[0], hi[1] - lo[1]);
        let [u, v, _] = p.0;
        let slope = libm::hypot(u, v);
        if slope == 0. {
            return None;
        }
        let [x, y] = center.map(|v| v / samples.len() as f64);
        let q = [x - extent * u / slope, y - extent * v / slope, slope, 0., slope, (slope * extent - 0.5).max(0.)];
        let valid = |q: [f64; 6]| q[2] > 0. && q[4] > 0. && q[5] >= 0.;
        let q = regress(&active, q, ellipse, valid, false, cancel);
        let radial = Self::Radial(regress(samples, q, ellipse, valid, true, cancel));
        Some(if mse(radial) < mse(line) { radial } else { line })
    }
}

#[derive(Clone, Copy)]
struct Pixel {
    color: Color,
    high: f64,
    low: f64,
}

#[derive(Clone, Copy, Debug)]
struct Pigment {
    ends: [Color; 2],
    dark: f64,
    light: f64,
}

impl Pigment {
    fn fit(samples: impl Iterator<Item = Pixel>) -> Option<Self> {
        let mut dark = [0; 256];
        let mut bright = [0; 256];
        let mut hue = [0.; 3];
        let mut norm = 0.;
        for Pixel { color, high, low } in samples {
            let d = high - low;
            norm += d * d;
            for k in 0..3 {
                hue[k] += (color[k] - low) * d;
            }
            if low == 0. {
                dark[high as usize] += 1;
            }
            if high == 255. {
                bright[low as usize] += 1;
            }
        }
        let mode = |hist: [usize; 256]| {
            let k = (0..256).max_by_key(|&i| hist[i])?;
            (hist[k] > 0 && k < 255).then_some(k as f64)
        };
        let dark = mode(dark)?;
        let light = mode(bright)?;
        let hue = hue.map(|v| v / norm);
        let ends = [hue.map(|v| light + (255. - light) * v), hue.map(|v| dark * v)];
        Some(Self { ends, dark, light })
    }

    fn fit_light(self, pixels: &[Pixel], w: usize, ids: &[usize], cancel: &AtomicBool) -> Option<(Glow, Ramp)> {
        let d = 255. - self.dark;
        let e = self.light;
        // Remove the unknown tint position along the pigment line.
        // White reflection is the signed excursion away from that line.
        let m = e / d;
        let signal = |p: Pixel| p.low - m * (p.high - self.dark);
        let span = 255. - e;
        let mut exposure = Vec::new();
        for &i in ids {
            let p = pixels[i];
            if (p.low - p.high * e / 255.).abs() <= 2. || p.high < self.dark {
                continue;
            }
            let level = signal(p);
            if level > 2. * (1. + m) {
                exposure.push(Observation { p: position(i, w), span, level });
            }
        }
        let mut glow = plane(&exposure, cancel)?;
        // A sharp reflection boundary contributes mixed samples. Only
        // samples consistent with the estimated full exposure constrain it.
        loop {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let n = exposure.len();
            exposure.retain(|s| (s.level - s.span * glow.at(s.p)).abs() <= BEND * (1. + m));
            if exposure.len() < 2 * 3 {
                return None;
            }
            if exposure.len() == n {
                break;
            }
            glow = plane(&exposure, cancel)?;
        }
        let mut ramp = Vec::new();
        let length = libm::hypot(d, e);
        for &i in ids {
            let p = position(i, w);
            let a = glow.at(p);
            let px = pixels[i];
            if a >= 1. || (signal(px) - span * a).abs() > BEND {
                continue;
            }
            // Project onto the pigment line after removing the white
            // contribution. Its available contrast shrinks with exposure.
            let level = (d * (255. - px.high) + e * (e + span * a - px.low)) / length;
            ramp.push(Observation { p, level, span: length * (1. - a) });
        }
        Some((glow, Ramp::fit(&ramp, cancel)?))
    }
    fn at(self, t: f64) -> Color {
        let [a, b] = self.ends;
        std::array::from_fn(|k| a[k] + (b[k] - a[k]) * t)
    }
}

struct Layers {
    ramp: Ramp,
    glow: Glow,
    depth: f64,
    light: Vec<f64>,
    shadow: Vec<f64>,
    coverage: Vec<f64>,
    visible: Vec<bool>,
}

fn recover(
    pixels: &[Pixel],
    w: usize,
    area: &[usize],
    inside: &[bool],
    pigment: Pigment,
    refit: bool,
    cancel: &AtomicBool,
) -> Option<Layers> {
    let n = pixels.len();
    let train = |i: usize| refit || spatial_fold(i % w, i / w) < 2;
    let ids: Vec<_> = area.iter().copied().filter(|&i| inside[i] && train(i)).collect();
    let (glow, ramp) = pigment.fit_light(pixels, w, &ids, cancel)?;
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    let mut covered = Vec::new();
    let mut light = vec![0.; n];
    let mut coverage = vec![0.; n];
    let mut visible = vec![false; n];
    for &i in area {
        let p = position(i, w);
        let t = ramp.at(p);
        let high = 255. - t * (255. - pigment.dark);
        let low = pigment.light * (1. - t);
        let px = pixels[i];
        let dye = (px.high - px.low) / (high - low);
        let white = (px.high - dye * high) / 255.;
        let transmittance = dye + white;
        let a = glow.at(p);
        visible[i] = a * transmittance * (255. - low) > BEND;
        if a * transmittance > 0. {
            light[i] = (white / (a * transmittance)).clamp(0., 1.);
        }
        coverage[i] = transmittance;
        if inside[i] && train(i) && (1. - transmittance) * high > BEND {
            covered.push(transmittance);
        }
    }
    let depth = if covered.is_empty() {
        0.
    } else {
        let mid = covered.len() / 2;
        let transmission = *covered.select_nth_unstable_by(mid, |a, b| a.total_cmp(b)).1;
        if !(0.0..1.0).contains(&transmission) {
            return None;
        }
        1. - transmission
    };
    let mut shadow = vec![0.; n];
    let mut mixed = [vec![false; n], vec![false; n]];
    let mut loss = 0.;
    let mut count = 0;
    for &i in area {
        if depth > 0. && inside[i] {
            shadow[i] = ((1. - coverage[i]) / depth).clamp(0., 1.);
        }
        if !inside[i] || depth > 0. {
            continue;
        }
        let p = position(i, w);
        let a = glow.at(p);
        if a == 0. {
            continue;
        }
        // With no shadow, all three channels measure the same reflection.
        let base = pigment.at(ramp.at(p));
        let (mut gain, mut energy) = (0., 0.);
        for (c, v) in base.into_iter().zip(pixels[i].color) {
            let span = (255. - c) * a;
            gain += span * (v - c);
            energy += span * span;
        }
        light[i] = (gain / energy).clamp(0., 1.);
    }
    for &i in area {
        if !inside[i] {
            continue;
        }
        let p = position(i, w);
        let t = ramp.at(p);
        let base = pigment.at(t);
        let a = glow.at(p);
        let mut weights = [light[i], shadow[i]];
        let spans = [
            a * (255. - pigment.light * (1. - t)) * (1. - depth * shadow[i]),
            depth * (255. - (255. - pigment.dark) * t),
        ];
        for j in 0..2 {
            let v = weights[j];
            mixed[j][i] = v.min(1. - v) * spans[j] > BEND;
            // Make a pure prediction wherever rounding alone could
            // explain the residual. Keep the recovered partial amount
            // only in the one-pixel fringe tested below.
            if v.min(1. - v) * spans[j] <= 1. {
                weights[j] = v.round();
            }
        }
        if !refit && spatial_fold(i % w, i / w) != 2 {
            continue;
        }
        for (c, v) in base.into_iter().zip(pixels[i].color) {
            let prediction = (c + weights[0] * a * (255. - c)) * (1. - weights[1] * depth);
            let diff = prediction - v;
            if diff.abs() > BEND {
                return None;
            }
            loss += diff * diff;
            count += 1;
        }
    }
    // A continuous patch of intermediate opacity is a different paint.
    // Fractional area is only justified on an unresolved edge.
    if count == 0 || loss > count as f64 {
        return None;
    }
    for blend in &mixed {
        if area.iter().any(|&i| blend[i] && super::neighbors(i, w, n).into_iter().all(|j| blend[j])) {
            return None;
        }
    }
    Some(Layers { ramp, glow, depth, coverage, light, shadow, visible })
}

pub(crate) fn render(im: &OwnedImage, cancel: &AtomicBool) -> Option<Vec<Shade>> {
    let w = im.width;
    let n = w * im.height;
    let mut mask = Vec::with_capacity(n);
    let mut gray = Vec::with_capacity(n);
    let mut pixels = Vec::with_capacity(n);
    for px in im.bgra.as_chunks::<4>().0 {
        if px[3] != 255 {
            return None;
        }
        let color = color(px);
        let high = color.into_iter().fold(0., f64::max);
        let low = color.into_iter().fold(255., f64::min);
        mask.push(high != low);
        gray.push(if high == low { high } else { 0. });
        pixels.push(Pixel { color, low, high });
    }
    if mask.iter().all(|&b| !b) {
        return neutral(&gray, w, cancel);
    }
    let mut inside = vec![false; n];
    for i in 0..n {
        if !mask[i] {
            continue;
        }
        if adjacent(i, w, n).any(|j| gray[j] != 0.) {
            return None;
        }
        inside[i] = adjacent(i, w, n).all(|j| mask[j]);
    }
    let sheet = || vec![canvas(w, im.height)];
    let mut out = if gray.iter().all(|&v| v == 0.) { vec![Shade::solid(sheet(), BLACK)] } else { neutral(&gray, w, cancel)? };
    let learn = |full: bool| {
        Pigment::fit((0..n).filter(|&i| inside[i] && (full || spatial_fold(i % w, i / w) < 2)).map(|i| pixels[i]))
    };
    let sample = learn(false)?;
    let all = learn(true)?;
    for area in components(&mask, w) {
        recover(&pixels, w, &area, &inside, sample, false, cancel)?;
        let Layers { ramp, glow, depth, mut coverage, mut light, mut shadow, visible } =
            recover(&pixels, w, &area, &inside, all, true, cancel)?;
        extend_edge(&mut light, w, &visible);
        let mut layers = vec![Shade::gradient(sheet(), ramp.gradient(all.ends))];
        let rings = contour::outline(&light, w);
        if rings.is_empty() {
            return None;
        }
        layers.push(Shade::gradient(rings, glow.gradient()));
        if depth > 0. {
            extend_edge(&mut shadow, w, &inside);
            for &i in &area {
                coverage[i] /= 1. - shadow[i] * depth;
            }
            let rings = contour::outline(&shadow, w);
            if rings.is_empty() {
                return None;
            }
            layers.push(Overlay::Shadow(depth).shade(rings));
        }
        for &i in &area {
            coverage[i] = coverage[i].clamp(0., 1.);
        }
        let rings = contour::outline(&coverage, w);
        if rings.is_empty() {
            return None;
        }
        out.push(Shade { rings, paint: ShadePaint::Mask(layers) });
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn panel(radial: bool, stripe: bool) -> OwnedImage {
        let mut bgra = Vec::new();
        for j in 0..96 {
            for i in 0..112 {
                let [x, y] = [i as f64 + 0.5, j as f64 + 0.5];
                let t = if radial {
                    libm::hypot((x - 19.) / 52. + (y - 45.) / 110., (y - 45.) / 69.) - 0.25
                } else {
                    (x + 0.25 * y - 42.) / 58.
                }
                .clamp(0., 1.);
                let mut color = [40. * (1. - t), 126. - 58. * t, 255. - 70. * t];
                // Constant hue from a blue fraction of zero to a red fraction of one.
                color[1] = 0.6 * color[0] + 0.4 * color[2];
                if libm::hypot(x - 51., y - 46.) < 28. {
                    color = color.map(|v| v + (255. - v) * (0.88 - y / 118.));
                }
                if stripe && (55.0..69.).contains(&x) {
                    color = [0., 74., 185.];
                }
                if libm::hypot(x - 54., y - 46.) > 44. {
                    color = [0.; 3];
                }
                bgra.extend(color.map(|v| v.round() as u8));
                bgra.push(255);
            }
        }
        OwnedImage { width: 112, height: 96, bgra }
    }
    #[test]
    fn recover_the_pigment_beneath_a_white_glaze() {
        for radial in [false, true] {
            let shades = render(&panel(radial, false), &AtomicBool::new(false)).expect("an exposed paint and a reflection");
            assert!(shades.iter().any(|s| matches!(s.paint, ShadePaint::Mask(_))));
        }
    }
    #[test]
    fn a_cancelled_glaze_gives_no_scene() {
        for radial in [false, true] {
            assert!(render(&panel(radial, false), &AtomicBool::new(true)).is_none());
        }
    }
    #[test]
    fn an_opaque_stripe_breaks_the_compositing_model() {
        assert!(render(&panel(false, true), &AtomicBool::new(false)).is_none());
    }
}
