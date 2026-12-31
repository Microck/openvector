//! Find one smooth surface, such as a page with a cast shadow, that a JPEG shows in many pieces.
//!
//! `region_tree` describes shading with straight ramps. A soft shadow is no straight ramp, and
//! each block of a JPEG has its own rounding error, so the tree cuts such a surface into patches.
//! Two facts tell a cut from a drawn edge. A cut leaves no step in color, and one paint predicts
//! both sides of it. The paint here is a ramp along the radius of an ellipse, in any direction,
//! from one color to another. A straight ramp is the same paint with a distant center.

/// The ramp is free between even steps in radius. Far corners of a page lie many times the
/// size of its shadow away, so few steps would leave only two or three inside the shadow.
const NODES: usize = 24;
/// Enough samples to place an ellipse. The ramp itself uses all of them.
const PLACED: usize = 1000;
/// Estimated samples visited when refining both placements of an ellipse.
pub(crate) const FIT_WORK: usize = 2 * 100 * PLACED;

#[derive(Clone, Copy)]
pub(crate) struct Sample {
    pub p: [f64; 2],
    pub rgb: [f64; 3],
    /// One over the expected variance of a channel.
    pub weight: f64,
}

/// The radius of a point is the length of `[[a, b], [0, c]] * (p - center)`.
#[derive(Clone, Copy)]
struct Ellipse {
    center: [f64; 2],
    a: f64,
    b: f64,
    c: f64,
}

impl Ellipse {
    /// When another object hides the light, its visible center of mass can
    /// be far from the center of the gradient. A quadratic in x and y has
    /// elliptical level sets if its two curvatures have the same sign.
    fn from_tone(samples: &[Sample], tone: &[f64], origin: [f64; 2]) -> Option<Self> {
        let (mut gram, mut rhs) = ([[0.; 6]; 6], [0.; 6]);
        for (s, &z) in samples.iter().zip(tone) {
            let (x, y) = (s.p[0] - origin[0], s.p[1] - origin[1]);
            let row = [x * x, 2. * x * y, y * y, x, y, 1.];
            for i in 0..6 {
                rhs[i] += s.weight * row[i] * z;
                for j in 0..6 {
                    gram[i][j] += s.weight * row[i] * row[j];
                }
            }
        }
        crate::fitting::solve_normal_equations(&mut gram, &mut rhs);
        let [xx, xy, yy, u, v, _] = rhs;
        let det = xx * yy - xy * xy;
        if det <= 0. || !det.is_finite() {
            return None;
        }
        let center = [origin[0] + (xy * v - yy * u) / (2. * det), origin[1] + (xy * u - xx * v) / (2. * det)];
        // Factor the quadratic and put the samples at unit RMS radius so
        // the size of an optimizer step is independent of the contrast.
        let a = xx.abs().sqrt();
        let b = xx.signum() * xy / a;
        let c = det.sqrt() / a;
        let shape = Self { center, a, b, c };
        let power = samples.iter().map(|s| shape.radius_squared(s.p)).sum::<f64>();
        let radius = (power / samples.len() as f64).sqrt();
        (radius > 0. && radius.is_finite()).then(|| Self { center, a: a / radius, b: b / radius, c: c / radius })
    }

    fn radius_squared(&self, [x, y]: [f64; 2]) -> f64 {
        let (x, y) = (x - self.center[0], y - self.center[1]);
        let (u, v) = (self.a * x + self.b * y, self.c * y);
        u * u + v * v
    }

    fn radius(&self, point: [f64; 2]) -> f64 {
        self.radius_squared(point).sqrt()
    }

    /// Move by steps that do not depend on the size, place or direction of the ellipse: the
    /// center in radii, then the logarithm of the aspect, then the shear. The overall size has
    /// no step, because the ramp follows it.
    fn moved(&self, [x, y, aspect, shear]: [f64; 4]) -> Self {
        let Self { center, a, b, c } = *self;
        let (wide, tall) = (libm::exp(aspect), libm::exp(-aspect));
        Self {
            center: [center[0] + (x - b * y / c) / a, center[1] + y / c],
            a: wide * a,
            b: wide * b + shear * c,
            c: tall * c,
        }
    }
}

pub(crate) struct Surface {
    shape: Ellipse,
    from: f64,
    step: f64,
    ramp: [[f64; 3]; NODES],
}

/// The node below a radius and the share of the next one.
fn place(radius: f64, from: f64, step: f64) -> (usize, f64) {
    let t = ((radius - from) / step).clamp(0., (NODES - 1) as f64);
    let k = (t as usize).min(NODES - 2);
    (k, t - k as f64)
}

/// Fit a ramp to (radius, weight, tone) triples. The first pass finds its extent.
fn ramp(samples: impl Iterator<Item = (f64, f64, f64)> + Clone) -> (f64, f64, [f64; NODES]) {
    let (from, to) = samples.clone().fold((f64::INFINITY, 0_f64), |(a, b), (r, _, _)| (a.min(r), b.max(r)));
    let step = ((to - from) / (NODES - 1) as f64).max(f64::MIN_POSITIVE);
    let (mut gram, mut rhs) = ([[0.; NODES]; NODES], [0.; NODES]);
    let mut total = 0.;
    for (r, weight, z) in samples {
        let (k, t) = place(r, from, step);
        for (i, u) in [(k, 1. - t), (k + 1, t)] {
            gram[i][k] += weight * u * (1. - t);
            gram[i][k + 1] += weight * u * t;
            rhs[i] += weight * u * z;
        }
        total += weight;
    }
    // An object can hide all samples of a node. Let such a node continue its neighbors.
    let faint = 1e-4 * total / NODES as f64;
    for k in 1..NODES - 1 {
        for (i, u) in [(k - 1, 1.), (k, -2.), (k + 1, 1.)] {
            for (j, v) in [(k - 1, 1.), (k, -2.), (k + 1, 1.)] {
                gram[i][j] += faint * u * v;
            }
        }
    }
    crate::fitting::solve_normal_equations(&mut gram, &mut rhs);
    (from, step, rhs)
}

fn misses(shape: &Ellipse, samples: &[Sample], tone: &[f64]) -> Vec<f64> {
    let radii: Vec<_> = samples.iter().map(|s| shape.radius(s.p)).collect();
    let observed = samples.iter().zip(tone).zip(&radii).map(|((s, &z), &r)| (r, s.weight, z));
    let (from, step, nodes) = ramp(observed.clone());
    observed
        .map(|(r, weight, z)| {
            let (k, t) = place(r, from, step);
            weight.sqrt() * (z - nodes[k] - t * (nodes[k + 1] - nodes[k]))
        })
        .collect()
}

fn refine(mut shape: Ellipse, samples: &[Sample], tone: &[f64]) -> (Ellipse, f64) {
    let square = |v: &[f64]| v.iter().map(|e| e * e).sum::<f64>();
    let mut miss = misses(&shape, samples, tone);
    let mut loss = square(&miss);
    for _ in 0..40 {
        const PROBE: f64 = 1e-3;
        let slopes: [Vec<f64>; 4] = std::array::from_fn(|k| {
            let mut by = [0.; 4];
            by[k] = PROBE;
            misses(&shape.moved(by), samples, tone).iter().zip(&miss).map(|(a, b)| (a - b) / PROBE).collect()
        });
        let dot = |a: &[f64], b: &[f64]| a.iter().zip(b).map(|(a, b)| a * b).sum::<f64>();
        let mut gram: [[f64; 4]; 4] = std::array::from_fn(|i| std::array::from_fn(|j| dot(&slopes[i], &slopes[j])));
        let mut by: [f64; 4] = std::array::from_fn(|i| -dot(&slopes[i], &miss));
        for (k, row) in gram.iter_mut().enumerate() {
            row[k] = row[k] * (1. + 1e-6) + f64::MIN_POSITIVE;
        }
        crate::fitting::solve_normal_equations(&mut gram, &mut by);
        // The center of a nearly straight ramp can lie anywhere far away. Go there in steps.
        let length = square(&by).sqrt();
        let mut share = if length > 1. { 1. / length } else { 1. };
        let before = loss;
        while share > 1e-3 {
            let trial = shape.moved(by.map(|v| share * v));
            let trial_miss = misses(&trial, samples, tone);
            let trial_loss = square(&trial_miss);
            if trial_loss < loss {
                (shape, miss, loss) = (trial, trial_miss, trial_loss);
                break;
            }
            share *= 0.5;
        }
        if before - loss <= 1e-4 * before {
            break;
        }
    }
    (shape, loss)
}

/// The mean color of the samples and the direction in which their colors differ most.
fn pigment(samples: impl Iterator<Item = Sample> + Clone) -> ([f64; 3], [f64; 3]) {
    let (mut total, mut sum) = (0., [0.; 3]);
    for s in samples.clone() {
        total += s.weight;
        for (v, channel) in sum.iter_mut().zip(s.rgb) {
            *v += s.weight * channel;
        }
    }
    let mean = sum.map(|v| v / total);
    let mut spread = [[0.; 3]; 3];
    for s in samples {
        for i in 0..3 {
            for j in 0..3 {
                spread[i][j] += s.weight * (s.rgb[i] - mean[i]) * (s.rgb[j] - mean[j]) / total;
            }
        }
    }
    let most = (0..3).max_by(|&i, &j| spread[i][i].total_cmp(&spread[j][j])).unwrap();
    let mut axis = spread[most];
    for _ in 0..32 {
        let length = axis.iter().map(|v| v * v).sum::<f64>().sqrt();
        if length == 0. {
            break;
        }
        axis = axis.map(|v| v / length);
        axis = spread.map(|row| (0..3).map(|c| row[c] * axis[c]).sum());
    }
    let length = axis.iter().map(|v| v * v).sum::<f64>().sqrt();
    (mean, axis.map(|v| if length > 0. { v / length } else { 0. }))
}

impl Surface {
    /// Pixels must come in scan order so an even sample covers the surface.
    /// Keep only those samples in memory. The final ramp still uses every pixel.
    pub(crate) fn fit(pixels: &[usize], sample: impl Fn(usize) -> Sample) -> Option<Self> {
        let count = pixels.len().min(PLACED);
        if count < NODES {
            return None;
        }
        let all = pixels.iter().copied().map(&sample);
        let (mean, mut axis) = pigment(all.clone());
        let tone_of = |s: &Sample, axis: [f64; 3]| (0..3).map(|c| axis[c] * (s.rgb[c] - mean[c])).sum::<f64>();
        let last = (pixels.len() - 1) as u64;
        let few: Vec<_> = (0..count as u64).map(|j| sample(pixels[(j * last / (count as u64 - 1)) as usize])).collect();
        let mut tone: Vec<_> = few.iter().map(|s| tone_of(s, axis)).collect();
        // Most of a surface shows its plain color. The light or shadow lies far on one side of it.
        let mut sorted = tone.clone();
        let plain = *sorted.select_nth_unstable_by(count / 2, f64::total_cmp).1;
        let (low, high) = tone.iter().fold((plain, plain), |(a, b), &z| (a.min(z), b.max(z)));
        let sign = if plain - low > high - plain { -1. } else { 1. };
        axis = axis.map(|v| sign * v);
        let (mut signal, mut opposite) = (0., 0.);
        for z in &mut tone {
            *z *= sign;
            let d = *z - sign * plain;
            signal += d.max(0.).powi(2);
            opposite += d.min(0.).powi(2);
        }
        // When one side of the median has four times the RMS contrast of
        // the other, weight by energy so page noise cannot pull a small shadow
        // off center. A broad slope needs the full span of its lighter half.
        let localized = signal > 16. * opposite;
        let light: Vec<_> = few
            .iter()
            .zip(&tone)
            .map(|(s, z)| {
                let d = (z - sign * plain).max(0.);
                s.weight * if localized { d * d } else { d }
            })
            .collect();
        let total = light.iter().sum::<f64>();
        if total == 0. {
            return None;
        }
        let center = [0, 1].map(|k| few.iter().zip(&light).map(|(s, w)| w * s.p[k]).sum::<f64>() / total);
        let moment = |i: usize, j: usize| {
            few.iter().zip(&light).map(|(s, w)| w * (s.p[i] - center[i]) * (s.p[j] - center[j])).sum::<f64>() / total
        };
        let (xx, xy, yy) = (moment(0, 0), moment(0, 1), moment(1, 1));
        let area = xx * yy - xy * xy;
        if area <= 1e-3 {
            return None;
        }
        // Factor the inverse of [[xx, xy], [xy, yy]].
        let a = (yy / area).sqrt();
        let initial = Ellipse { center, a, b: -xy / (area * a), c: yy.sqrt().recip() };

        // A better starting point can still converge to a worse fit.
        let (mut shape, loss) = refine(initial, &few, &tone);
        if let Some(other) = Ellipse::from_tone(&few, &tone, center) {
            let (other, other_loss) = refine(other, &few, &tone);
            if other_loss < loss {
                shape = other;
            }
        }
        let (from, step, nodes) = ramp(all.map(|s| (shape.radius(s.p), s.weight, tone_of(&s, axis))));
        let ramp = nodes.map(|z| [0, 1, 2].map(|c| (mean[c] + z * axis[c]).clamp(0., 255.)));
        ramp.iter().flatten().all(|v| v.is_finite()).then_some(Self { shape, from, step, ramp })
    }

    pub(crate) fn rgb_at(&self, p: [f64; 2]) -> [f64; 3] {
        let (k, t) = place(self.shape.radius(p), self.from, self.step);
        [0, 1, 2].map(|c| self.ramp[k][c] + t * (self.ramp[k + 1][c] - self.ramp[k][c]))
    }

    /// The same paint for a file: a unit disk mapped by an affine transform, and few stops.
    pub(crate) fn paint(&self) -> crate::region_gradient::RegionPaint {
        let Ellipse { center: [x, y], a, b, c } = self.shape;
        let outer = self.from + self.step * (NODES - 1) as f64;
        let bytes = self.ramp.map(|rgb| rgb.map(|v| v.round_ties_even() as u8));
        // Keep a node only where a straight line between the kept ones misses it by a level.
        let mut kept = vec![0, NODES - 1];
        let mut parts = vec![(0, NODES - 1)];
        while let Some((i, j)) = parts.pop() {
            let miss = |k: usize| {
                let t = (k - i) as f64 / (j - i) as f64;
                (0..3)
                    .map(|c| {
                        let [from, to] = [i, j].map(|n| f64::from(bytes[n][c]));
                        (self.ramp[k][c] - from - t * (to - from)).abs()
                    })
                    .fold(0., f64::max)
            };
            if let Some(k) = (i + 1..j).max_by(|&a, &b| miss(a).total_cmp(&miss(b)))
                && miss(k) > 1.
            {
                kept.push(k);
                parts.extend([(i, k), (k, j)]);
            }
        }
        kept.sort_unstable();
        let offset = |k: usize| (self.from + self.step * k as f64) / outer;
        let mut stops: Vec<_> = kept.iter().map(|&k| (offset(k), bytes[k])).collect();
        // The first and last colors belong to the center and the unit circle.
        stops.pop();
        if self.from <= 1e-6 * outer {
            stops.remove(0);
        }
        crate::region_gradient::RegionPaint {
            geometry: crate::region_gradient::GradientGeometry::Oval {
                disk: [outer / a, 0., -b * outer / (a * c), outer / c, x, y],
            },
            colors: [bytes[0], bytes[NODES - 1]],
            middle: stops,
        }
    }
}
