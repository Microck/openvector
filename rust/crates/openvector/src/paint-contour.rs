//! Recover one continuous boundary from sampled cell areas. A tone level
//! uses the same contour fitter, but its values locate crossings, not areas.
use super::Ring;
use crate::curve_coverage::PATH_UNITS;
#[path = "paint-corner.rs"]
mod corner;
#[path = "paint-tip.rs"]
mod tip;
type Pt = [f64; 2];
fn mix(a: Pt, b: Pt, t: f64) -> Pt {
    [a[0] + t * (b[0] - a[0]), a[1] + t * (b[1] - a[1])]
}
fn dist(a: Pt, b: Pt) -> f64 {
    libm::hypot(a[0] - b[0], a[1] - b[1])
}
fn solve<const N: usize>(mut a: [[f64; N]; N], mut b: [f64; N]) -> Option<[f64; N]> {
    crate::fitting::solve_normal_equations(&mut a, &mut b);
    b.iter().all(|v| v.is_finite()).then_some(b)
}

// Near a vertex width increases linearly with depth. At a smooth cap its
// square increases linearly. Compare both in units of measured width, even
// when the samples on the two arms are not aligned with the pixel grid.
fn linear_opening(n: usize, sample: impl Fn(usize) -> (f64, f64)) -> bool {
    let count = n as f64;
    let center = (0..n).map(|i| sample(i).0).sum::<f64>() / count;
    let mut total = [0.; 2];
    let mut prod = [0.; 2];
    let mut variance = 0.;
    for i in 0..n {
        let (x, y) = sample(i);
        let u = x - center;
        variance += u * u;
        for (k, v) in [y, y * y].into_iter().enumerate() {
            total[k] += v;
            prod[k] += u * v;
        }
    }
    if prod[0] <= 0. {
        return false;
    }
    let mut error = [0.; 2];
    for i in 0..n {
        let (x, y) = sample(i);
        let line = total[0] / count + (x - center) * prod[0] / variance;
        let parabolic = (total[1] / count + (x - center) * prod[1] / variance).max(0.).sqrt();
        error[0] += (y - line).powi(2);
        error[1] += (y - parabolic).powi(2);
    }
    // A width subtracts two positions. Rounding each contributes a
    // variance of one grid interval squared divided by twelve.
    error[0] + 2. * count / (12. * PATH_UNITS.powi(2)) < error[1]
}

fn span_fit(p: &[Pt], i: usize, j: usize, tolerance: &[f64], sharp: &[bool]) -> Option<[Pt; 3]> {
    let n = p.len();
    let a = p[i % n];
    let b = p[j % n];
    let d = |k: usize, outgoing: bool| {
        let u = p[(k + n - 1) % n];
        let v = p[(k + 1) % n];
        if sharp[k % n] {
            let q = p[k % n];
            return if outgoing { [v[0] - q[0], v[1] - q[1]] } else { [q[0] - u[0], q[1] - u[1]] };
        }
        [(v[0] - u[0]) * 0.5, (v[1] - u[1]) * 0.5]
    };
    let (u, v) = (d(i, true), d(j, false));
    let span = (j - i) as f64;
    // A crossing measures displacement across a contour. Its spacing
    // along the contour is arbitrary. Fit the two handle lengths using
    // only the components perpendicular to each local tangent.
    let mut aa = 0.;
    let mut ab = 0.;
    let mut bb = 0.;
    let mut ax = 0.;
    let mut bx = 0.;
    for k in i + 1..j {
        let t = (k - i) as f64 / span;
        let q = 1. - t;
        let tangent = sub(p[(k + 1) % n], p[(k - 1) % n]);
        let length2 = dot(tangent, tangent);
        if length2 == 0. {
            continue;
        }
        let delta = sub(p[k % n], mix(a, b, t * t * (1. + 2. * q)));
        let l = 3. * q * q * t * cross(tangent, u);
        let m = -3. * q * t * t * cross(tangent, v);
        let r = cross(tangent, delta);
        aa += l * l / length2;
        ab += l * m / length2;
        bb += m * m / length2;
        ax += r * l / length2;
        bx += r * m / length2;
    }
    let det = aa * bb - ab * ab;
    let (l, r) = if det > f64::EPSILON * aa * bb {
        ((ax * bb - ab * bx) / det, (bx * aa - ab * ax) / det)
    } else {
        (span / 3., span / 3.)
    };
    let handle = |x: f64| x.clamp(span / 6., span / 2.);
    let c = [a[0] + u[0] * handle(l), a[1] + u[1] * handle(l)];
    let d = [b[0] - v[0] * handle(r), b[1] - v[1] * handle(r)];
    // Require an ordered witness on the actual curve within every
    // sample's positional uncertainty. Stop as soon as projection stalls.
    let mut prev = 0.0_f64;
    for k in i + 1..j {
        let tol = tolerance[k % n];
        let mut t = ((k - i) as f64 / span).max(prev);
        let mut last = f64::INFINITY;
        loop {
            let m = mix(c, d, t);
            let left = mix(mix(a, c, t), m, t);
            let right = mix(m, mix(d, b, t), t);
            let delta = sub(p[k % n], mix(left, right, t));
            let error = dot(delta, delta);
            if error <= tol * tol {
                break;
            }
            let velocity = sub(right, left);
            let speed = 3. * dot(velocity, velocity);
            if error >= last || speed == 0. {
                return None;
            }
            last = error;
            t = (t + dot(delta, velocity) / speed).clamp(prev, 1.);
        }
        prev = t;
    }
    Some([c, d, b])
}
fn cubic(arcs: &mut Vec<(usize, [Pt; 3])>, p: &[Pt], i: usize, j: usize, tolerance: &[f64], sharp: &[bool]) {
    if let Some(points) = span_fit(p, i, j, tolerance, sharp) {
        arcs.push((i, points));
    } else {
        let mid = (i + j) / 2;
        cubic(arcs, p, i, mid, tolerance, sharp);
        cubic(arcs, p, mid, j, tolerance, sharp);
    }
}
fn smooth(points: &[Pt], sigma: f64, coverage: bool) -> Vec<Pt> {
    let n = points.len();
    let mut lengths = vec![0.];
    for i in 0..n {
        lengths.push(lengths[i] + dist(points[i], points[(i + 1) % n]));
    }
    let length = lengths[n];
    if length < 1. {
        return Vec::new();
    }
    // Sample at half a pixel or closer. The smallest loop, a cell
    // with four sides, also needs two samples per side.
    let m = (length * 2.).ceil().max(8.) as usize;
    let mut j = 0;
    let mut p: Vec<_> = (0..m)
        .map(|i| {
            let t = i as f64 * length / m as f64;
            while lengths[j + 1] <= t {
                j += 1
            }
            mix(points[j], points[(j + 1) % n], (t - lengths[j]) / (lengths[j + 1] - lengths[j]))
        })
        .collect();
    // At half-pixel spacing [1, 2, 1]/4 adds 1/8 px² of variance per step.
    let passes = (8. * sigma * sigma).round() as usize;
    let diffuse = |p: &mut [Pt]| {
        for _ in 0..passes {
            let mut prev = p[m - 1];
            let first = p[0];
            for i in 0..m {
                let next = if i + 1 == m { first } else { p[i + 1] };
                let q = mix(p[i], mix(prev, next, 0.5), 0.5);
                prev = p[i];
                p[i] = q;
            }
        }
    };
    diffuse(&mut p);
    if !coverage {
        // Cancel the leading curvature displacement of the heat kernel.
        // The coverage path instead uses measured area residuals below.
        let mut twice = p.clone();
        diffuse(&mut twice);
        for i in 0..m {
            p[i] = mix(p[i], twice[i], -1.);
        }
    }
    p
}

fn binary(data: &[f64], w: usize, x: usize, y: usize) -> bool {
    (y.saturating_sub(1)..=(y + 1).min(data.len() / w - 1))
        .all(|v| (x.saturating_sub(1)..=(x + 1).min(w - 1)).all(|u| matches!(data[v * w + u], 0. | 1.)))
}
// A bend that moves a contour by less than a grid unit over the
// measurement footprint is indistinguishable from a line there.
fn fair(p: &mut [Pt], data: &[f64], w: usize) {
    let n = p.len();
    let mut normal = Vec::with_capacity(n);
    let mut bend = Vec::with_capacity(n);
    let mut bound = Vec::with_capacity(n);
    for i in 0..n {
        let (a, b) = (p[(i + n - 1) % n], p[(i + 1) % n]);
        let [x, y] = unit(sub(b, a));
        normal.push([-y, x]);
        bend.push(2. * dot(normal[i], sub(mix(a, b, 0.5), p[i])));
        let q = p[i];
        bound.push(if binary(data, w, q[0] as usize, q[1] as usize) { 0.5 } else { 1. / PATH_UNITS });
    }
    let second = |s: &[f64], i: usize| s[(i + n - 1) % n] + s[(i + 1) % n] - 2. * s[i];
    let mut current = vec![0.; n];
    let mut previous = vec![0.; n];
    let mut curve = vec![0.; n];
    // For samples spaced at half a pixel, the sagitta over one
    // pixel each way is twice the second difference.
    let limit = 0.5 / PATH_UNITS;
    // The clipped curvature is the derivative of Huber's loss.
    // ||D²|| <= 4, so the gradient has Lipschitz bound 16.
    // From a half-pixel bound, the accelerated loss gap per sample
    // is bounded by 2 * 16 * 0.5² / (step + 1)². Take it down to the
    // Huber loss at the grid limit, limit² / 2.
    for step in 0..8 * PATH_UNITS as usize {
        let momentum = step as f64 / (step as f64 + 3.);
        for i in 0..n {
            let value = current[i];
            current[i] += momentum * (value - previous[i]);
            previous[i] = value;
        }
        for i in 0..n {
            curve[i] = (bend[i] + second(&current, i)).clamp(-limit, limit)
        }
        for i in 0..n {
            current[i] = (current[i] - second(&curve, i) / 16.).clamp(-bound[i], bound[i]);
        }
    }
    for i in 0..n {
        for r in 0..2 {
            p[i][r] += current[i] * normal[i][r]
        }
    }
}
fn sub(a: Pt, b: Pt) -> Pt {
    [a[0] - b[0], a[1] - b[1]]
}
fn dot(a: Pt, b: Pt) -> f64 {
    a[0] * b[0] + a[1] * b[1]
}
fn cross(a: Pt, b: Pt) -> f64 {
    a[0] * b[1] - a[1] * b[0]
}
fn unit(a: Pt) -> Pt {
    let l = dot(a, a).sqrt();
    if l == 0. { a } else { [a[0] / l, a[1] / l] }
}

/// Fit an ellipse by area moments. Require one turn in order about its center.
/// Map the unit circle by [a, 0] and [b, c] as the two rows of the transform.
pub(crate) fn ellipse(p: &[Pt]) -> Option<(Pt, [f64; 3])> {
    let pairs = || p.iter().copied().zip(p.iter().copied().cycle().skip(1));
    let mut twice = 0.;
    let mut center = [0.; 2];
    let mut moment = [0.; 3];
    for (a, b) in pairs() {
        let a = sub(a, p[0]);
        let b = sub(b, p[0]);
        let z = cross(a, b);
        twice += z;
        let s = [a[0] + b[0], a[1] + b[1]];
        for k in 0..2 {
            center[k] += s[k] * z;
        }
        for [x, y] in [a, b, s] {
            moment[0] += z * x * x;
            moment[1] += z * x * y;
            moment[2] += z * y * y;
        }
    }
    if twice == 0. {
        return None;
    }
    let [x, y] = center.map(|v| v / (3. * twice));
    let origin = [x + p[0][0], y + p[0][1]];
    // Four times the covariance of a filled unit disk is the identity.
    let [xx, xy, yy] = moment.map(|v| v / (3. * twice));
    let a = (xx - 4. * x * x).sqrt();
    let b = (xy - 4. * x * y) / a;
    let c = (yy - 4. * y * y - b * b).sqrt().copysign(twice);
    if !a.is_finite() || !c.is_finite() || a == 0. || c == 0. {
        return None;
    }
    let mut turns = 0;
    for (start, end) in pairs() {
        let u = sub(start, origin);
        let v = sub(end, origin);
        if cross(u, v) * c <= 0. {
            return None;
        }
        turns += usize::from(u[1] <= 0. && v[1] > 0.);
    }
    (turns == 1).then_some((origin, [a, b, c]))
}

// One turn in order with radial error within the same grid unit as the cubic fit.
fn orbit(p: &[Pt], data: &[f64], w: usize) -> Option<Vec<[Pt; 3]>> {
    for &a in p {
        // A center-only sample is free to move within its cell. It must
        // not supply a subpixel area moment just because it was smoothed.
        if binary(data, w, a[0] as usize, a[1] as usize) {
            return None;
        }
    }
    let (origin, [a, b, c]) = ellipse(p)?;
    let mut cost = 0.;
    let budget = p.len() as f64 / (PATH_UNITS * PATH_UNITS);
    for &start in p {
        let u = sub(start, origin);
        let t = u[0] / a;
        let r = libm::hypot(t, (u[1] - b * t) / c);
        let shift = dot(u, u) * (1. - 1. / r).powi(2);
        cost += shift;
        if shift > 0.25 || cost > budget {
            return None;
        }
    }
    let scale = (a * a + b * b + c * c).sqrt();
    let mut n = 4;
    let k = loop {
        let half = std::f64::consts::PI / n as f64;
        let t = libm::tan(half / 2.);
        // For a midpoint-exact arc, |B(u)|²-1 = d²[u(u-.5)(u-1)]².
        // Its maximum is d²/432. Spend at most half an output grid unit.
        let d = 4. * libm::sin(half) * t * t;
        if scale * d * d * PATH_UNITS <= 432. {
            break 4. * t / 3.;
        }
        n *= 2;
    };
    let point = |i: usize| {
        let angle = std::f64::consts::TAU * (i % n) as f64 / n as f64;
        let (u, v) = (libm::cos(angle), libm::sin(angle));
        ([origin[0] + u * a, origin[1] + u * b + v * c], [-v * a, u * c - v * b])
    };
    let mut prev = point(0);
    Some(
        (1..=n)
            .map(|i| {
                let (p, u) = prev;
                let (q, v) = point(i);
                prev = (q, v);
                [[p[0] + k * u[0], p[1] + k * u[1]], [q[0] - k * v[0], q[1] - k * v[1]], q]
            })
            .collect(),
    )
}

struct Samples {
    p: Vec<Pt>,
    sharp: Vec<bool>,
    original: Vec<Pt>,
}
struct Outline<'a> {
    // An ellipse fits the whole loop at once. Only a sampled span has
    // an interior point where it can be split.
    samples: Option<&'a Samples>,
    tolerance: Vec<f64>,
    arcs: Vec<(usize, [Pt; 3])>,
}

impl Outline<'_> {
    fn divide(&mut self, i: usize) -> bool {
        let Some(samples) = self.samples else { return false };
        let p = &samples.p;
        let n = p.len();
        let start = self.arcs[i].0 % n;
        let mut end = self.arcs[(i + 1) % self.arcs.len()].0 % n;
        if end <= start {
            end += n;
        }
        if end == start + 1 {
            let b = p[end % n];
            let line = [p[start], b, b];
            if self.arcs[i].1 == line {
                return false;
            }
            self.arcs[i].1 = line;
        } else {
            let mid = (start + end) / 2;
            let mut pieces = Vec::new();
            for (a, b) in [(start, mid), (mid, end)] {
                cubic(&mut pieces, p, a, b, &self.tolerance, &samples.sharp);
            }
            self.arcs.splice(i..=i, pieces);
        }
        true
    }
}

// A curve can visit all the samples in order and still fold back
// between them, especially under opaque paint. Refine in reverse
// index order so a split leaves all the remaining indices valid.
fn separate(outlines: &mut [Outline<'_>]) -> (Vec<Ring>, Vec<(usize, usize)>) {
    loop {
        let rings: Vec<_> = outlines.iter().map(|o| pack(o.arcs.iter().map(|&(_, points)| points))).collect();
        let hits = crate::curve_topology::crossing_arcs(&rings);
        let mut changed = false;
        for &(r, i) in hits.iter().rev() {
            changed |= outlines[r].divide(i);
        }
        if !changed {
            return (rings, hits);
        }
    }
}

fn emit(shapes: &mut [Samples], level_slack: Option<&[f64]>, w: usize, data: &[f64]) -> Vec<Ring> {
    loop {
        let mut outlines: Vec<_> = shapes.iter().filter_map(|s| fit(s, level_slack, w, data)).collect();
        let (rings, hits) = separate(&mut outlines);
        if hits.is_empty() || level_slack.is_some() {
            return rings;
        }
        // Now only the endpoints can move. Restrict the measured
        // displacements at a contact, leaving the rest of the curve alone.
        let mut affected = Vec::new();
        for (r, i) in hits {
            let o = &outlines[r];
            if let Some(s) = o.samples {
                for j in [i, (i + 1) % o.arcs.len()] {
                    affected.push((r, o.arcs[j].0 % s.p.len()));
                }
            } else {
                affected.extend((0..shapes[r].p.len()).map(|i| (r, i)));
            }
        }
        affected.sort_unstable();
        affected.dedup();
        let mut changed = false;
        for (r, i) in affected {
            let o = &mut shapes[r];
            let p = &mut o.p[i];
            let a = o.original[i];
            if dist(*p, a) * PATH_UNITS > 0.5 {
                *p = mix(a, *p, 0.5);
                changed = true;
            }
        }
        if !changed {
            return rings;
        }
    }
}

fn fit<'a>(samples: &'a Samples, level_slack: Option<&[f64]>, w: usize, data: &[f64]) -> Option<Outline<'a>> {
    let Samples { p, sharp, .. } = samples;
    let m = p.len();
    let tolerance = if let Some(slack) = level_slack {
        let h = slack.len() / w;
        let mut low = [usize::MAX; 2];
        let mut high = [0; 2];
        let tolerance = p
            .iter()
            .map(|&[x, y]| {
                let cell = [(x as usize).min(w - 1), (y as usize).min(h - 1)];
                for r in 0..2 {
                    low[r] = low[r].min(cell[r]);
                    high[r] = high[r].max(cell[r]);
                }
                slack[cell[1] * w + cell[0]]
            })
            .collect();
        if (low[1]..=high[1]).all(|y| slack[y * w + low[0]..=y * w + high[0]].iter().all(|v| *v > 0.5)) {
            return None;
        }
        tolerance
    } else {
        // A corner inferred from the flanks can fall beyond the page.
        // Coverage has the same precision everywhere. Indexing the
        // padded grid here would discard the visible part of that loop.
        if !sharp.iter().any(|&v| v)
            && let Some(arcs) = orbit(p, data, w)
        {
            return Some(Outline {
                samples: None,
                tolerance: Vec::new(),
                arcs: arcs.into_iter().enumerate().collect(),
            });
        }
        vec![1. / PATH_UNITS; m]
    };
    let mut split: Vec<_> = (0..m).filter(|&i| sharp[i]).collect();
    if split.is_empty() {
        split.push(0)
    }
    let first = split[0];
    if split.len() == 1 {
        split.push(first + m / 2)
    }
    split.push(first + m);
    let mut arcs = Vec::new();
    for pair in split.windows(2) {
        cubic(&mut arcs, p, pair[0], pair[1], &tolerance, sharp);
    }
    if level_slack.is_some() {
        // Midpoint subdivision can split a shallow bend across two branches.
        // Test the join of adjacent leaves, including the closing seam.
        let mut i = 0;
        while arcs.len() > 2 && i < arcs.len() {
            let j = (i + 1) % arcs.len();
            let a = arcs[i].0;
            let b = arcs[(i + 2) % arcs.len()].0;
            if let Some(points) = span_fit(p, a, if b < a { b + m } else { b }, &tolerance, sharp) {
                arcs[i].1 = points;
                arcs.remove(j);
            } else {
                i += 1
            }
        }
    }
    Some(Outline { samples: Some(samples), tolerance, arcs })
}
fn pack(arcs: impl Iterator<Item = [Pt; 3]>) -> Ring {
    let coord = |v: f64| ((v - 1.) * PATH_UNITS).round() as i64;
    arcs.map(|[[a, b], [c, d], [x, y]]| [a, b, c, d, x, y].map(coord)).collect()
}
pub(super) fn coverage(rings: &[Ring], w: usize, h: usize) -> Vec<f64> {
    row_coverage(rings, w, h, |_| 0.).0
}

// The same signed area integral can also be measured in a narrow strip.
// An integer origin per row preserves subpixel phase. Report a clipped
// outline so a narrow measurement cannot certify an unseen part of a mark.
pub(super) fn row_coverage(rings: &[Ring], w: usize, h: usize, left: impl Fn(usize) -> f64) -> (Vec<f64>, bool) {
    let mut page = Areas::new(w, h);
    let clipped = page.measure(&flatten(rings), left);
    (page.area, clipped)
}

fn flatten(rings: &[Ring]) -> Vec<Vec<Pt>> {
    let point = |x: i64, y: i64| [x as f64 / PATH_UNITS, y as f64 / PATH_UNITS];
    let mut lines = Vec::new();
    for ring in rings {
        let Some(&[_, _, _, _, x, y]) = ring.last() else { continue };
        let mut p = point(x, y);
        let mut line = Vec::with_capacity(ring.len() * PATH_UNITS as usize);
        for &[a, b, c, d, e, f] in ring {
            let (q, r, s) = (point(a, b), point(c, d), point(e, f));
            for i in 0..PATH_UNITS as usize {
                let t = i as f64 / PATH_UNITS;
                let mid = mix(q, r, t);
                line.push(mix(mix(mix(p, q, t), mid, t), mix(mid, mix(r, s, t), t), t));
            }
            p = s;
        }
        lines.push(line);
    }
    lines
}

// Distribute a signed boundary contribution between the two cells
// whose suffix sums straddle this sample. The right edge clips the row.
fn add_area(row: &mut [f64], x: f64, dy: f64) -> usize {
    let col = (x as usize).min(row.len() - 1);
    let local = (x - col as f64).min(1.);
    row[col] += dy * local;
    if col > 0 {
        row[col - 1] += dy * (1. - local);
    }
    col
}

// Within one pixel, the integral of x dy is exact at the midpoint of
// each line piece. All columns to its left receive its full signed dy.
// Accumulate the differences first, then sum each row from the right.
fn integrals(loops: &[Vec<Pt>], w: usize, h: usize) -> (Vec<f64>, Vec<f64>) {
    let mut page = Areas::new(w, h);
    page.measure(loops, |_| 0.);
    (page.area, page.length)
}

// Measure each color in document coordinates. A transposed strip has
// the same mathematical area but can round differently at a half byte.
pub(super) struct Areas {
    width: usize,
    area: Vec<f64>,
    length: Vec<f64>,
    rows: Vec<(usize, usize)>,
}
impl Areas {
    pub(super) fn new(w: usize, h: usize) -> Self {
        Self { width: w, area: vec![0.; w * h], length: vec![0.; w * h], rows: vec![(usize::MAX, 0); h] }
    }

    pub(super) fn cells(&mut self, rings: &[Ring]) -> impl Iterator<Item = (usize, f64)> {
        self.measure(&flatten(rings), |_| 0.);
        self.rows.iter().flat_map(|&(l, r)| l..r).map(|i| (i, self.area[i]))
    }

    fn measure(&mut self, loops: &[Vec<Pt>], left: impl Fn(usize) -> f64) -> bool {
        let w = self.width;
        let h = self.rows.len();
        for (l, r) in &mut self.rows {
            if *l < *r {
                self.area[*l..*r].fill(0.);
                self.length[*l..*r].fill(0.);
                (*l, *r) = (usize::MAX, 0);
            }
        }
        let mut clipped = false;
        for points in loops {
            let mut a = *points.last().unwrap();
            for &b in points {
                let span = dist(a, b);
                crate::curve_coverage::visit_cells(a, b, |x, y, _, fraction| {
                    if y < 0 || y as usize >= h {
                        clipped = true;
                        return;
                    }
                    let x = x - left(y as usize);
                    clipped |= x < 0. || x > w as f64;
                    if x < 0. {
                        return;
                    }
                    let dy = fraction * (b[1] - a[1]);
                    let start = y as usize * w;
                    let col = add_area(&mut self.area[start..start + w], x, dy);
                    let (l, r) = &mut self.rows[y as usize];
                    *l = (*l).min(start + col.saturating_sub(1));
                    *r = (*r).max(start + col + 1);
                    if x < w as f64 {
                        self.length[start + col] += span * fraction;
                    }
                });
                a = b;
            }
        }
        for (y, (l, r)) in self.rows.iter_mut().enumerate() {
            if *l >= *r {
                continue;
            }
            let row = &mut self.area[*l..*r];
            let edge = &self.length[*l..*r];
            let mut winding = 0.;
            for (a, &l) in row.iter_mut().zip(edge).rev() {
                winding += *a;
                // A cell with no boundary contains an integer winding.
                // Keep summation roundoff out of unbroken runs of paint.
                if l == 0. {
                    winding = winding.round();
                }
                *a = winding;
            }
            // A clipped shape may fill the rest of the row to its left.
            if winding.round() != 0. && *l > y * w {
                self.area[y * w..*l].fill(winding.round());
                *l = y * w;
            }
        }
        clipped
    }
}

fn correct(loops: &mut [Vec<Pt>], data: &[f64], w: usize, h: usize, sigma: f64, refine: bool) {
    let (mut residual, length) = integrals(loops, w, h);
    for (v, &expected) in residual.iter_mut().zip(data) {
        *v = expected - *v;
    }
    // In a binary neighborhood a center on the right side is already
    // consistent. Only refine violations, not the staircase itself.
    if refine {
        for (k, v) in residual.iter_mut().enumerate() {
            if *v != 0. {
                let (x, y) = (k % w, k / w);
                if binary(data, w, x, y) {
                    *v -= v.clamp(-0.5, 0.5);
                }
            }
        }
    }
    // The change in covered area per unit displacement is the length
    // of boundary in that cell. A narrow gap can have two moving sides
    // in the same footprint, so each sees only its share of the residual.
    let radius = (3. * sigma).ceil() as usize;
    for p in loops {
        let n = p.len();
        let original = p.clone();
        for (i, q) in p.iter_mut().enumerate() {
            let a = original[(i + n - 1) % n];
            let b = original[(i + 1) % n];
            let len = dist(a, b);
            if len == 0. {
                continue;
            }
            let normal = [(a[1] - b[1]) / len, (b[0] - a[0]) / len];
            let mut gain = 0.;
            let mut support = 0.;
            for y in (q[1] as usize).saturating_sub(radius)..=(q[1] as usize + radius).min(h - 1) {
                for x in (q[0] as usize).saturating_sub(radius)..=(q[0] as usize + radius).min(w - 1) {
                    let u = x as f64 + 0.5 - q[0];
                    let v = y as f64 + 0.5 - q[1];
                    let weight = libm::exp(-(u * u + v * v) / (2. * sigma * sigma));
                    gain += weight * residual[y * w + x];
                    support += weight * length[y * w + x];
                }
            }
            // The walk always puts the filled side along this normal.
            // Nearby marks and clipped neighborhoods can invert the
            // local color slope, but they cannot change the winding.
            if support == 0. {
                continue;
            }
            let shift = -(gain / support).clamp(-0.5, 0.5);
            for r in 0..2 {
                q[r] += normal[r] * shift;
            }
        }
    }
}
// Two disconnected caps interrupt an otherwise continuous band. In
// either axial projection the mass of a filled column measures width.
fn interrupted(field: &[f64], w: usize, h: usize, x: usize, y: usize, light: bool) -> bool {
    if x < 2 || y < 2 || x + 3 >= w || y + 3 >= h {
        return false;
    }
    [false, true].into_iter().any(|swapped| {
        let (u, v, du, dv, n) = if swapped { (y, x, w, 1, w) } else { (x, y, 1, w, h) };
        if v < 3 || v + 4 >= n {
            return false;
        }
        let mut widths = [0.; 6];
        let mut sums = [0.; 6];
        for i in 0..6 {
            for j in 0..8 {
                let f = field[(u + i - 2) * du + (v + j - 3) * dv];
                let a = if light { f } else { 1. - f };
                if (1..=4).contains(&i) && (j == 0 || j == 7) && a > 0.5 {
                    return false;
                }
                widths[i] += a;
                sums[i] += a * j as f64;
            }
        }
        let [d, l, a, b, r, t] = widths;
        if d.min(t).min(l).min(r) <= 0. || (sums[4] / r - sums[1] / l).abs() > 3. {
            return false;
        }
        let loss = (d - l).abs() + (r - t).abs();
        // Four sums of eight byte coverages, at most half a code each.
        let noise = 4. * 8. * 0.5 / 255.;
        loss <= noise && l + r - a - b > noise + loss.max((d - t).abs())
    })
}

// At a four-way crossing, xy is the symmetric saddle. Fit its central
// offset and isotropic curvature from the area of each neighboring cut.
fn saddle(data: &[f64], w: usize, h: usize, x: usize, y: usize) -> bool {
    let sign = if data[y * w + x] > 0.5 { 1. } else { -1. };
    let (mut second, mut fourth, mut value, mut moment) = (0., 0., 0., 0.);
    for j in y.saturating_sub(1)..=(y + 2).min(h - 1) {
        for i in x.saturating_sub(1)..=(x + 2).min(w - 1) {
            let u = i as f64 - x as f64 - 0.5;
            let v = j as f64 - y as f64 - 0.5;
            let p = data[j * w + i];
            // Project a unit square on the normal (v,u). Its density is trapezoidal.
            let a = u.abs().min(v.abs());
            let b = u.abs().max(v.abs());
            let t = p.min(1. - p);
            let d = if b * t >= a * 0.5 { b * (0.5 - t) } else { (a + b) * 0.5 - (2. * a * b * t).sqrt() };
            let residual = d.copysign(p - 0.5) - sign * u * v;
            if t == 0. && residual * (p - 0.5) <= 0. {
                continue;
            }
            let r2 = u * u + v * v;
            // Expected squared normal over a unit square adds two variances of 1/12.
            let weight = 1. / (r2 + 1. / 6.);
            second += weight * r2;
            fourth += weight * r2 * r2;
            value += weight * residual;
            moment += weight * r2 * residual;
        }
    }
    let light = value * (fourth + (0.5_f64 / 255.).powi(2)) > moment * second;
    if interrupted(data, w, h, x, y, light) { !light } else { light }
}

// The samples are cell means. A centered linear ramp has the correct
// mean but cannot slope into an adjacent flat region. Limit each half-cell
// to the shallower of its two slopes and put any jump on the cell face.
fn crossing(data: &[f64], i: usize, j: usize) -> f64 {
    let step = j - i;
    // A clipped edge has no measured exterior tone. Cover the
    // boundary pixel instead of blending it with the padding.
    if data[i] == OUTSIDE {
        return 0.;
    }
    if data[j] == OUTSIDE {
        return 1.;
    }
    let d = data[j] - data[i];
    let t = -data[i] / d;
    let slope = |outer: f64, delta: f64| {
        if outer == OUTSIDE { 1. } else { (delta / d).clamp(0., 1.) }
    };
    let a = slope(data[i - step], data[i] - data[i - step]);
    let b = slope(data[j + step], data[j + step] - data[j]);
    if t < 0.5 * a {
        t / a
    } else if t > 1. - 0.5 * b {
        1. - (1. - t) / b
    } else {
        0.5
    }
}
const OUTSIDE: f64 = f64::NEG_INFINITY;

fn paths(data: &[f64], w: usize, t: f64, level_slack: Option<&[f64]>) -> Vec<Ring> {
    let h = data.len() / w;
    let sigma = 1.;
    let coverage = level_slack.is_none();
    let mut pts = Vec::new();
    let mut loops = Vec::new();

    // Padding closes every loop. Its first vertical crossing in row
    // order must leave the cell on its left through the bottom, since
    // a crossing on the top or left would have been seen already.
    let mut seen = vec![false; data.len() - w];
    for start in 0..seen.len() {
        if seen[start] || (data[start] > t) == (data[start + w] > t) {
            continue;
        }
        let mut cell = start - 1;
        let mut side = 1usize; // top, right, bottom, left
        pts.clear();
        loop {
            let i = cell + [0, 1, w, 0][side];
            let vertical = side % 2 == 1;
            if vertical {
                if seen[i] {
                    debug_assert_eq!(i, start);
                    break;
                }
                seen[i] = true;
            }
            let j = i + if vertical { w } else { 1 };
            let f = if coverage { (t - data[i]) / (data[j] - data[i]) } else { crossing(data, i, j) };
            pts.push([
                (i % w) as f64 + if vertical { 0. } else { f } + 0.5,
                (i / w) as f64 + if vertical { f } else { 0. } + 0.5,
            ]);
            let v = [data[cell], data[cell + 1], data[cell + w + 1], data[cell + w]];
            let inside = v.map(|v| v > t);
            let prev = (side + 3) % 4;
            let next = (side + 1) % 4;
            let a = inside[side] != inside[prev];
            let b = inside[next] != inside[side ^ 2];
            let exit = match (a, b) {
                (false, false) => side ^ 2,
                (true, false) => prev,
                (false, true) => next,
                (true, true) => {
                    let middle =
                        if coverage { saddle(data, w, h, cell % w, cell / w) } else { v.iter().sum::<f64>() > 4. * t };
                    if inside[side] == middle { next } else { prev }
                }
            };
            cell = match exit {
                0 => cell - w,
                1 => cell + 1,
                2 => cell + w,
                _ => cell - 1,
            };
            side = exit ^ 2;
        }
        // The first step goes left at the vertical crossing. Orient
        // the loop so its positive normal points into the filled cells,
        // even when a crossing coincides with the next one.
        if data[start + w] > t {
            pts.reverse();
        }
        let p = smooth(&pts, sigma, coverage);
        if !p.is_empty() {
            loops.push(p);
        }
    }
    if loops.is_empty() {
        return Vec::new();
    }
    let mut original = if coverage { loops.clone() } else { Vec::new() }.into_iter();
    if coverage {
        correct(&mut loops, data, w, h, sigma, false);
        correct(&mut loops, data, w, h, sigma, true);
        for p in &mut loops {
            fair(p, data, w);
        }
    }
    let smooth_areas = coverage.then(|| integrals(&loops, w, h).0);
    let mut shapes: Vec<_> = loops
        .into_iter()
        .map(|mut p| {
            let sharp = if let Some(smooth) = smooth_areas.as_deref() {
                corner::corners(&mut p, data, smooth, w, h)
            } else {
                vec![false; p.len()]
            };
            Samples { p, sharp, original: original.next().unwrap_or_default() }
        })
        .collect();
    if coverage {
        tip::tapertips(&mut shapes, data, w, h);
    }
    emit(&mut shapes, level_slack, w, data)
}

pub(super) struct Levels<'a> {
    samples: &'a [f64],
    width: usize,
    scale: f64,
    visible: [f64; 2],
    field: Vec<f64>,
    slack: Vec<f64>,
}

impl<'a> Levels<'a> {
    // Subtracting a level changes neither the local contrast nor the
    // distance to exposed paint. Measure both once per material.
    pub(super) fn new(samples: &'a [f64], width: usize, dist: &[usize], scale: f64) -> Self {
        let (w, h) = (width + 4, samples.len() / width + 4);
        let mut slack = vec![0.5; w * h];
        let mut visible = [f64::INFINITY, f64::NEG_INFINITY];
        for (i, &v) in samples.iter().enumerate() {
            let j = (i / width + 2) * w + (i % width + 2);
            if dist[i] == 0 {
                visible[0] = visible[0].min(v);
                visible[1] = visible[1].max(v);
            }
            slack[j] = if dist[i] <= 2 {
                let [left, right, up, down] = super::tones::neighbors(i, width, samples.len()).map(|k| samples[k]);
                // A displacement of half a tone interval is visible on a steep
                // ramp long before half a pixel. Stop at grid precision.
                let contrast = scale * libm::hypot(right - left, down - up) / 2.;
                0.5 * (super::spectrum::STEP / contrast).clamp(1. / PATH_UNITS, 1.)
            } else {
                // Keep both cells of the crossing stencil. Outside it,
                // four-neighbor distance / sqrt(2) bounds the distance
                // to visible paint from below.
                0.5 + std::f64::consts::FRAC_1_SQRT_2 * (dist[i] - 2) as f64
            };
        }
        Self { samples, width, scale, visible, field: vec![OUTSIDE; w * h], slack }
    }

    pub(super) fn level(&mut self, t: f64, ascending: bool) -> Vec<Ring> {
        if (ascending && self.visible[1] <= t) || (!ascending && self.visible[0] >= t) {
            return Vec::new();
        }
        let slope = if ascending { self.scale } else { -self.scale };
        closed(self.samples, self.width, &mut self.field, |v| (v - t) * slope, 0., Some(&self.slack))
    }
}

// Continue the visible samples one cell beyond the viewport. The
// artificial bend that closes each path belongs outside the page.
fn closed(
    samples: &[f64],
    width: usize,
    field: &mut [f64],
    value: impl Fn(f64) -> f64,
    t: f64,
    slack: Option<&[f64]>,
) -> Vec<Ring> {
    let w = width + 4;
    let h = field.len() / w;
    for (row, values) in field.chunks_exact_mut(w).skip(2).zip(samples.chunks_exact(width)) {
        for (p, &v) in row[2..w - 2].iter_mut().zip(values) {
            *p = value(v);
        }
        row[1] = row[2];
        row[w - 2] = row[w - 3];
    }
    field.copy_within(2 * w..3 * w, w);
    field.copy_within((h - 3) * w..(h - 2) * w, (h - 2) * w);
    let mut rings = paths(field, w, t, slack);
    for v in rings.iter_mut().flatten().flatten() {
        *v -= PATH_UNITS as i64;
    }
    rings
}

// The uncovered area from a bare end to a fully covered cell locates a
// straight boundary at the row center. Measure each end independently so
// that the two sides of a band cannot cancel each other.
fn straight_boundary(samples: &[f64], w: usize) -> Option<Ring> {
    fn crossing(n: usize, at: impl Fn(usize) -> f64) -> Option<f64> {
        if at(0) != 0. {
            return None;
        }
        let mut area = 0.;
        for i in 1..n {
            let v = at(i);
            if v == 1. {
                return Some(i as f64 - area);
            }
            area += v;
        }
        None
    }

    let h = samples.len() / w;
    let sides = |rows: usize, cols: usize, dx: usize, dy: usize| {
        let mut lines = [([[0.; 2]; 2], [0.; 2]); 2];
        let mut count = 0;
        for j in 0..rows {
            let at = |i| samples[j * dy + i * dx];
            let y = j as f64 + 0.5;
            let left = crossing(cols, at);
            let right = crossing(cols, |i| at(cols - 1 - i)).map(|d| cols as f64 - d);
            for ((gram, rhs), x) in lines.iter_mut().zip([left, right]) {
                let Some(x) = x else { continue };
                gram[0][0] += 1.;
                gram[0][1] += y;
                gram[1][1] += y * y;
                rhs[0] += x;
                rhs[1] += x * y;
                count += 1;
            }
        }
        (count, lines)
    };
    // Fit over the axis with more complete crossings, then clip the page.
    let across = sides(h, w, 1, w);
    let down = sides(w, h, w, 1);
    let (a, (count, lines)) = if across.0 >= down.0 { (0, across) } else { (1, down) };
    if count == 0 {
        return None;
    }
    let mut frame = vec![[0., 0.], [w as f64, 0.], [w as f64, h as f64], [0., h as f64]];
    for (end, (mut gram, rhs)) in lines.into_iter().enumerate() {
        if gram[0][0] == 0. {
            continue;
        }
        if gram[0][0] < 2. {
            return None;
        }
        gram[1][0] = gram[0][1];
        let [base, slope] = solve(gram, rhs)?;
        let value = |p: Pt| {
            let d = p[a] - (base + p[1 - a] * slope);
            if end == 0 { d } else { -d }
        };
        let mut p = *frame.last()?;
        let mut clipped = Vec::new();
        for q in frame {
            let (u, v) = (value(p), value(q));
            if (u > 0.) != (v > 0.) {
                clipped.push(mix(p, q, u / (u - v)))
            }
            if v > 0. {
                clipped.push(q)
            }
            p = q;
        }
        frame = clipped;
    }
    // Accept the quantized shape only if it explains every measured cell.
    let mut corners = frame.into_iter().map(|p| p.map(|x| (x * PATH_UNITS).round() as i64)).collect::<Vec<_>>();
    corners.dedup();
    if corners.first() == corners.last() {
        corners.pop();
    }
    if corners.len() < 3 {
        return None;
    }
    let mut last = *corners.last()?;
    let ring = corners
        .into_iter()
        .map(|pos| {
            let [a, b] = last;
            let [x, y] = pos;
            last = pos;
            [a, b, x, y, x, y]
        })
        .collect();
    let measured = coverage(std::slice::from_ref(&ring), w, h);
    samples.iter().zip(measured).all(|(v, s)| (v - s).abs() <= 1. / PATH_UNITS).then_some(ring)
}

pub(super) fn outline(coverage: &[f64], width: usize) -> Vec<Ring> {
    if let Some(line) = straight_boundary(coverage, width) {
        return vec![line];
    }
    let mut field = vec![0.; (width + 4) * (coverage.len() / width + 4)];
    closed(coverage, width, &mut field, |v| v, 0.5, None)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn optical_spread_keeps_the_total_ink_across_a_taper() {
        let w = 64;
        let mut observed = vec![0.; w * 32];
        for i in 8..56 {
            let r = (i as f64 + 0.5 - 8.) / 20.;
            for j in 1..31 {
                let v = j as f64 - 16.;
                let area = ((v + 1.).min(r) - v.max(-r)).max(0.);
                // One quarter of each row's ink spreads equally to the
                // two adjacent cells. No ink is added past the point.
                observed[j * w + i] += area * 0.75;
                observed[(j - 1) * w + i] += area / 8.;
                observed[(j + 1) * w + i] += area / 8.;
            }
        }
        let paths = outline(&observed, w);
        assert_eq!(paths.len(), 1);
        assert!(paths[0].iter().any(|q| { (q[4] - 8 * 16).abs() <= 8 && (q[5] - 16 * 16).abs() <= 8 }));
    }

    #[test]
    fn rounded_joins_survive_between_two_straight_sides() {
        let w = 48;
        for radius in [0., 1., 2.] {
            let field: Vec<_> = (0..w * w)
                .map(|p| {
                    let mut count = 0;
                    for i in 0..16 * 16 {
                        let x = (p % w) as f64 + ((i % 16) as f64 + 0.5) / 16. - 24.2;
                        let y = (p / w) as f64 + ((i / 16) as f64 + 0.5) / 16. - 23.8;
                        let u = ((0.8 * x - 0.6 * y).abs() - 14. + radius).max(0.);
                        let v = ((0.6 * x + 0.8 * y).abs() - 10. + radius).max(0.);
                        count += usize::from(u * u + v * v <= radius * radius);
                    }
                    count as f64 / 256.
                })
                .collect();
            let paths = outline(&field, w);
            assert_eq!(paths.len(), 1);
            // Distinguish a right angle from a smooth join after rounding.
            let ring = &paths[0];
            let bends = ring
                .iter()
                .zip(ring.iter().cycle().skip(1))
                .filter(|(p, q)| {
                    let before = unit([(p[4] - p[2]) as f64, (p[5] - p[3]) as f64]);
                    let after = unit([(q[0] - p[4]) as f64, (q[1] - p[5]) as f64]);
                    dot(before, after) < std::f64::consts::FRAC_1_SQRT_2
                })
                .count();
            assert_eq!(bends, if radius == 0. { 4 } else { 0 }, "radius {radius}");
        }
    }

    #[test]
    fn a_tone_that_reaches_the_frame_covers_the_last_pixel() {
        let w = 32;
        let mut f = vec![0.5; w * w];
        for i in 0..w * w {
            if i % w >= 8 && i % w < 24 && i / w >= 8 && i / w < 24 {
                f[i] = -0.5
            }
        }
        let paths = Levels::new(&f, w, &vec![0; f.len()], 1.).level(0., true);
        let painted = coverage(&paths, w, w);
        for i in 0..w * w {
            if i % w == 0 || i % w == w - 1 || i / w == 0 || i / w == w - 1 {
                assert!(painted[i] >= 1. - 0.5 / 255., "{i} {}", painted[i]);
            }
        }
        assert_eq!(painted[16 * w + 16], 0.);
    }

    #[test]
    fn level_crossings_respect_uniform_steps_and_linear_ramps() {
        // A signed tint can reach a full negative step range. It is
        // still a measured interior sample, not the frame.
        assert_eq!(crossing(&[-256., -256., 256., 256.], 1, 2), 0.5);
        for value in 1..255 {
            let v = value as f64;
            assert_eq!(crossing(&[-v, -v, 255. - v, 255. - v], 1, 2), 0.5);
            let ramp = [-255. - v, -v, 255. - v, 510. - v];
            assert!((crossing(&ramp, 1, 2) - v / 255.).abs() < 1e-14);
        }
    }

    #[test]
    fn reusing_row_areas_preserves_ties_and_clipped_interiors() {
        let w = 64;
        let mut page = Areas::new(w, w);
        let ring = |v: &[[i64; 2]]| {
            let mut last = *v.last().unwrap();
            v.iter()
                .map(|&[x, y]| {
                    let [a, b] = last;
                    last = [x, y];
                    [a, b, x, y, x, y]
                })
                .collect::<Ring>()
        };
        // At (15,8) the area times 255 is half way between two bytes.
        // Measuring across the opposite axis changes the rounded result.
        let line = ring(&[[896, 196], [896, 204], [128, 156], [128, 116]]);
        let clipped = ring(&[[-16, 32], [1200, 32], [1200, 160], [-16, 160]]);
        let square = ring(&[[288, 96], [288, 128], [320, 128], [320, 96]]);
        let layer = vec![clipped.clone(), square.clone()];
        for shape in [vec![line.clone()], vec![clipped], layer, vec![square], vec![], vec![line]] {
            let expected = coverage(&shape, w, w);
            let mut seen = vec![0.; w * w];
            for (i, c) in page.cells(&shape) {
                seen[i] = c;
            }
            assert_eq!(seen, expected);
            if shape.len() == 2 {
                assert_eq!(seen[7 * w].abs(), 1.);
                assert_eq!(seen[7 * w + 18], 0.);
                assert_eq!(seen[7 * w + w - 1].abs(), 1.);
            }
            if shape.len() == 1 && shape[0][0][4] == 896 {
                assert_eq!((seen[8 * w + 15].abs() * 255.).round(), 246.);
            }
        }
    }

    #[test]
    fn coverage_preserves_the_two_orientations_of_a_ring() {
        let mut field = vec![0.; 32 * 32];
        for i in 0..32 * 32 {
            let d = (i % 32) as f64 - 15.5;
            let e = (i / 32) as f64 - 15.5;
            let r = d.hypot(e);
            field[i] = (r - 4.5).clamp(0., 1.).min((11.5 - r).clamp(0., 1.));
        }
        let paths = outline(&field, 32);
        assert_eq!(paths.len(), 2);
        let area = |ring: &Ring| {
            ring.iter().zip(ring.iter().cycle().skip(1)).map(|(p, q)| p[4] * q[5] - p[5] * q[4]).sum::<i64>()
        };
        assert!(area(&paths[0]) * area(&paths[1]) < 0);
        let covered = coverage(&paths, 32, 32);
        for x in [0, 8, 16, 24, 31] {
            assert_eq!(covered[16 * 32 + x], field[16 * 32 + x]);
        }
    }
    #[test]
    fn shifted_cell_rows_distinguish_a_crop_from_the_whole_mark() {
        let w = 32;
        let mut field = vec![0.; w * w];
        for y in 4..28 {
            let start = y * w + 4 + y / 2;
            field[start..start + 3].copy_from_slice(&[0.75, 1., 0.25]);
        }
        let paths = outline(&field, w);
        let full = coverage(&paths, w, w);
        let left = |y| 2 + y / 2;
        let (strip, clipped) = row_coverage(&paths, 7, w, |y| left(y) as f64);
        assert!(!clipped);
        for (y, row) in strip.chunks_exact(7).enumerate() {
            let i = y * w + left(y);
            for (a, b) in row.iter().zip(&full[i..]) {
                assert!((a - b).abs() <= f64::EPSILON);
            }
        }
        assert!(row_coverage(&paths, 7, w, |_| 0.).1);
        assert!(row_coverage(&paths, 7, w, |_| 25.).1);
        assert!(row_coverage(&paths, w, w / 2, |_| 0.).1);
    }
    #[test]
    fn tapered_ink_reaches_the_measured_tip() {
        let mut field = vec![0.; 64 * 32];
        for j in 0..32 {
            for i in 0..64 {
                let u = i as f64 + 0.5 - 6.;
                if u > 0. && u < 49. {
                    let a = j as f64 - 16.;
                    let w = u / 16.;
                    field[j * 64 + i] = ((a + 1.).min(w) - a.max(-w)).max(0.);
                }
            }
        }
        let paths = outline(&field, 64);
        assert_eq!(paths.len(), 1);
        assert!(paths[0].iter().any(|q| (q[4] - 6 * 16).abs() <= 8 && (q[5] - 16 * 16).abs() <= 8));
    }

    #[test]
    fn taper_survives_subgrid_ink_beyond_the_point() {
        let w = 64;
        let mut field = vec![0.; w * 32];
        for i in 8..48 {
            let r = (i as f64 + 0.5 - 8.) / 8.;
            for j in 0..32 {
                let v = j as f64 - 16.;
                field[j * w + i] = ((v + 1.).min(r) - v.max(-r)).max(0.);
            }
        }
        // Two quantized samples from the filter's footprint beyond the apex.
        field[15 * w + 6] = 1. / 255.;
        field[15 * w + 7] = 4. / 255.;
        let paths = outline(&field, w);
        assert_eq!(paths.len(), 1);
        assert!(paths[0].iter().any(|q| { (q[4] - 8 * 16).abs() <= 8 && (q[5] - 16 * 16).abs() <= 8 }));
    }

    #[test]
    fn one_smooth_loop_rounds_as_a_whole() {
        let w = 48;
        let mut field = vec![0.; w * w];
        for (i, pixel) in field.iter_mut().enumerate() {
            // One projected turn sampled through the same unit cells as
            // any other silhouette, with a noninteger center and shear.
            for j in 0..32 * 32 {
                let u = (i % w) as f64 + ((j % 32) as f64 + 0.5) / 32. - 23.3;
                let v = (i / w) as f64 + ((j / 32) as f64 + 0.5) / 32. - 24.2;
                if (u / 16.).powi(2) + ((v - u / 4.) / 9.).powi(2) <= 1. {
                    *pixel += 1. / 1024.;
                }
            }
        }
        let paths = outline(&field, w);
        assert_eq!(paths.len(), 1);
        assert_eq!(paths[0].len(), 4);
        for (i, arc) in paths[0].iter().enumerate() {
            let next = paths[0][(i + 1) % paths[0].len()];
            for k in 0..2 {
                // Opposite, equal tangents up to rounding of the controls.
                assert!((arc[2 + k] + next[k] - 2 * arc[4 + k]).abs() <= 2);
            }
        }
    }

    #[test]
    fn center_samples_alone_do_not_measure_the_areas_of_an_oval() {
        let w = 24;
        let points: Vec<_> = (0..64)
            .map(|i| {
                let t = std::f64::consts::TAU * f64::from(i) / 64.;
                [12. + 6. * t.cos(), 12. + 3. * t.sin()]
            })
            .collect();
        let data: Vec<_> = (0..w * w)
            .map(|i| {
                let x = (i % w) as f64 - 11.5;
                let y = (i / w) as f64 - 11.5;
                if x * x + 4. * y * y < 36. { 1. } else { 0. }
            })
            .collect();
        assert!(orbit(&points, &data, w).is_none());
    }
    #[test]
    fn clipped_diagonals_do_not_lose_their_visible_loop() {
        let w = 48;
        let mut mask: Vec<_> = (0..w * w)
            .map(|p| {
                let (x, y) = (p % w, p / w);
                if 12 * (2 * y + 1) + 22 * x < 23 * (w - 1) { 1. } else { 0. }
            })
            .collect();
        for _ in 0..4 {
            let rings = outline(&mask, w);
            assert_eq!(rings.len(), 1);
            let ink = coverage(&rings, w, w);
            for (p, &a) in ink.iter().enumerate() {
                if (p / w).abs_diff(w / 2) < w / 4 && (p % w).abs_diff(w / 2) < w / 4 {
                    let i = mask[p];
                    if [p - 1, p + 1, p - w, p + w].into_iter().all(|q| mask[q] == i) {
                        assert_eq!(a, i);
                    }
                }
            }
            mask = (0..w * w).map(|p| mask[(w - 1 - p % w) * w + p / w]).collect();
        }
    }
    #[test]
    fn quantized_slope_remains_a_straight_edge() {
        let w = 48;
        let mut field = Vec::new();
        // Cover a 1:4 line, quantized to thirds as in sparse multisampling.
        for y in 0..w {
            for x in 0..w {
                let h = 16. + (x as f64 + 0.5) / 4.;
                field.push(((h - y as f64).clamp(0., 1.) * 3.).round() / 3.);
            }
        }
        let area = coverage(&outline(&field, w), w, w);
        let y = |x: usize| area.iter().skip(x).step_by(w).sum::<f64>();
        for x in 9..w - 9 {
            // The observed height repeats every four columns. A resolved
            // line has no periodic changes of slope above path precision.
            let bend = y(x + 1) + y(x - 1) - 2. * y(x);
            assert!(bend.abs() <= 1. / PATH_UNITS, "bend at {x} was {bend}");
        }
    }

    #[test]
    fn shades_respect_the_contact_between_two_islands() {
        let field = [1., 0.5, 1., 0., 0.5, 0., 0., 0., 0.];
        let rings = outline(&field, 3);
        assert_eq!(rings.len(), 2);
        assert!(crate::curve_topology::crossing_arcs(&rings).is_empty());
    }

    #[test]
    fn coverage_correction_uses_the_same_inside_at_the_frame() {
        let w = 3;
        for i in 0..w * w {
            let mut field = vec![0.; w * w];
            field[i] = 1.;
            let rings = outline(&field, w);
            assert_eq!(rings.len(), 1);
            assert!(crate::curve_topology::crossing_arcs(&rings).is_empty(), "point {i}");
            assert!(coverage(&rings, w, w)[i] > 0.5, "point {i}");
        }
    }

    #[test]
    fn partially_hidden_light_keeps_simple_level_curves() {
        let w = 96;
        for radial in [false, true] {
            let mut field = (0..w * w)
                .map(|i| {
                    let x = ((i % w) as f64 + 0.5) / w as f64 - 0.5;
                    let y = ((i / w) as f64 + 0.5) / w as f64 - 0.5;
                    if radial {
                        128. + 120. * libm::cos(35. * libm::hypot(x, y))
                    } else {
                        128. + 100. * libm::cos(34. * y + 18. * x) + 18. * libm::cos(40. * x)
                    }
                })
                .collect::<Vec<_>>();
            // Project the same levels behind a vertical strip of opaque paint.
            let distances = super::super::tones::spread(&mut field, w, |i| i % w <= w / 4 || i % w >= 3 * w / 4);
            super::super::tones::continue_tone(&mut field, w, &distances);
            let mut levels = Levels::new(&field, w, &distances, 1.);
            for t in (16..256).step_by(32) {
                let rings = levels.level(t as f64, true);
                assert!(!rings.is_empty());
                assert_eq!(crate::curve_topology::crossing_arcs(&rings), Vec::new(), "level {t}, radial {radial}");
            }
        }
    }

    #[test]
    fn two_edges_share_one_cell_of_contrast() {
        let w = 48;
        let mut field = vec![0.; w * w];
        for row in field.chunks_exact_mut(w).take(40).skip(8) {
            row[21..26].copy_from_slice(&[0.75, 1., 0.5, 1., 0.75]);
        }
        let rings = outline(&field, w);
        assert_eq!(rings.len(), 2);
        let actual = coverage(&rings, w, w);
        let middle = actual[(w / 2) * w + 23];
        assert!((middle - 0.5).abs() <= 1. / PATH_UNITS, "middle cell coverage {middle}");
    }

    #[test]
    fn moving_a_horizontal_edge_changes_area_between_grid_lines() {
        let w = 5;
        let delta = 0.125 / PATH_UNITS;
        let footprint = |y| integrals(&[vec![[1., 1.], [4., 1.], [4., y], [1., y]]], w, w);
        let (a, length) = footprint(2.5);
        let (b, _) = footprint(2.5 + delta);
        let i = 2 * w + 2;
        assert_eq!(b[i] - a[i], delta);
        assert_eq!(length[i], 1.);
    }
    #[test]
    fn curved_arms_keep_their_measured_join() {
        let w = 48;
        let tip = [24.25, 16.375];
        for rounded in [false, true] {
            let field: Vec<_> = (0..w * w)
                .map(|p| {
                    let mut count = 0;
                    for i in 0..256 {
                        let x = (p % w) as f64 + ((i % 16) as f64 + 0.5) / 16. - tip[0];
                        let y = (p / w) as f64 + ((i / 16) as f64 + 0.5) / 16. - tip[1];
                        let side = if rounded { (x * x + 1.).sqrt() - 1. } else { x.abs() };
                        count += usize::from(y >= side * 0.5 + x * x / 48.);
                    }
                    count as f64 / 256.
                })
                .collect();
            let rings = outline(&field, w);
            let mut found = false;
            for ring in rings {
                for (a, b) in ring.iter().zip(ring.iter().cycle().skip(1)) {
                    let vertex = [a[4] as f64 / PATH_UNITS, a[5] as f64 / PATH_UNITS];
                    if dist(vertex, tip) > 2. / PATH_UNITS {
                        continue;
                    }
                    let left = unit([(a[4] - a[2]) as f64, (a[5] - a[3]) as f64]);
                    let right = unit([(b[0] - a[4]) as f64, (b[1] - a[5]) as f64]);
                    // A unit step along each tangent rises by half a cell.
                    found |= cross(left, right).abs() > 0.5;
                }
            }
            assert_eq!(found, !rounded);
        }
    }
    #[test]
    fn clipped_background_reaches_the_corners_of_the_page() {
        // An opaque stripe continues beyond the page. Rounding off its
        // artificial closure would let the paint below it show through.
        let w = 24;
        for side in 0..4 {
            let field: Vec<_> = (0..w * w)
                .map(|p| {
                    let k = [p % w, p / w, w - 1 - p % w, w - 1 - p / w][side];
                    (3.25 - k as f64).clamp(0., 1.)
                })
                .collect();
            let rings = outline(&field, w);
            let area = coverage(&rings, w, w);
            for j in [0, w - 1, w * (w - 1), w * w - 1] {
                assert_eq!(area[j], field[j], "corner {j} on side {side}");
            }
        }
    }
    #[test]
    fn both_sides_of_a_clipped_band_stay_straight() {
        let w = 64;
        for slope in [0., 0.125, -0.125, 0.5, -0.5] {
            for transpose in [false, true] {
                let ink = (0..w * w)
                    .map(|p| {
                        let x = (p % w) as f64 + 0.5 - 32.;
                        let y = (p / w) as f64 + 0.5 - 32.;
                        let d = if transpose { y - slope * x } else { x - slope * y };
                        (16.5 - d.abs()).clamp(0., 1.)
                    })
                    .collect::<Vec<_>>();
                let paths = outline(&ink, w);
                assert_eq!(paths.len(), 1);
                assert_eq!(paths[0].len(), 4);
                assert!(paths[0].iter().all(|q| q[2..4] == q[4..6]));
                let cells = coverage(&paths, w, w);
                assert!(ink.iter().zip(cells).all(|(p, q)| (p - q).abs() <= 1. / PATH_UNITS));
            }
        }
    }

    #[test]
    fn area_across_the_page_keeps_the_same_straight_slope() {
        let w = 48;
        for slope in [0., 0.25, -0.25] {
            let ink = (0..w * w)
                .map(|p| {
                    let x = (p % w) as f64 + 0.5;
                    (24. + slope * x - (p / w) as f64).clamp(0., 1.)
                })
                .collect::<Vec<_>>();
            let rings = outline(&ink, w);
            let cells = coverage(&rings, w, w);
            for (p, &q) in ink.iter().zip(&cells) {
                assert!((p - q).abs() <= 1. / PATH_UNITS);
            }
        }
    }
}
